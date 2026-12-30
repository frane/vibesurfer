//! Synchronous client for the daemon wire protocol.
//!
//! The CLI is short-lived; one connection per invocation, no async.
//! [`Client`] sends one request line and reads the response up to and
//! including the blank-line terminator, then exposes the parsed
//! warnings + envelope + body to the caller.
//!
//! Two transports:
//!
//! - the daemon's local socket (AF_UNIX on Unix, a named pipe on
//!   Windows, both via [`interprocess`]), as always;
//! - **direct**: a function in this process that answers the request.
//!   `vs serve --http` runs MCP tools and `/v1/tools` through the same
//!   command code the CLI uses, with the daemon's remote gate as that
//!   function (see [`with_direct`]).

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use interprocess::local_socket::{prelude::*, Stream};
use vs_protocol::{Envelope, Request, ResponseHead, Warning};

/// Answers one wire request with the wire reply text.
pub type Direct = Arc<dyn Fn(&Request) -> String + Send + Sync>;

thread_local! {
    static DIRECT: RefCell<Option<Direct>> = const { RefCell::new(None) };
}

/// Run `body` with every [`Client`] this thread connects answered by
/// `direct` instead of the daemon socket. Caller-keyed session files
/// and `VS_SESSION` are ignored meanwhile: the session comes from the
/// command alone.
pub fn with_direct<R>(direct: Direct, body: impl FnOnce() -> R) -> R {
    struct Reset(Option<Direct>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let prev = self.0.take();
            DIRECT.with(|d| *d.borrow_mut() = prev);
        }
    }
    let prev = DIRECT.with(|d| d.borrow_mut().replace(direct));
    let _reset = Reset(prev);
    body()
}

/// The direct transport of this thread, if [`with_direct`] set one.
#[must_use]
pub fn direct() -> Option<Direct> {
    DIRECT.with(|d| d.borrow().clone())
}

enum Conn {
    Local(BufReader<Stream>),
    Direct(Direct),
    Remote(Box<crate::remote::Remote>),
}

/// One CLI ↔ daemon connection.
pub struct Client {
    socket: PathBuf,
    conn: Conn,
}

impl Client {
    /// Connect to the daemon at `socket`. Returns the connected client
    /// or an error if the socket is missing / unreachable.
    pub fn connect(socket: impl Into<PathBuf>) -> Result<Self> {
        let socket = socket.into();
        let name = vs_daemon::transport::path_to_name(&socket)
            .with_context(|| format!("derive ipc name for {}", socket.display()))?;
        let stream =
            Stream::connect(name).with_context(|| format!("connect {}", socket.display()))?;
        Ok(Self {
            socket,
            conn: Conn::Local(BufReader::new(stream)),
        })
    }

    /// A client for a daemon over HTTP (`VS_REMOTE`).
    #[must_use]
    pub fn remote(remote: crate::remote::Remote) -> Self {
        Self {
            socket: PathBuf::new(),
            conn: Conn::Remote(Box::new(remote)),
        }
    }

    /// A client answered by `direct` (see [`with_direct`]).
    #[must_use]
    pub fn direct(direct: Direct) -> Self {
        Self {
            socket: PathBuf::new(),
            conn: Conn::Direct(direct),
        }
    }

    /// Connect, retrying for `timeout` if the socket is missing —
    /// useful immediately after spawning the daemon.
    pub fn connect_with_retry(socket: impl AsRef<Path>, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        let mut last_err = anyhow::anyhow!("connect: socket missing");
        loop {
            match Self::connect(socket.as_ref()) {
                Ok(c) => return Ok(c),
                Err(e) => {
                    last_err = e;
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        Err(last_err)
    }

    /// Send `req` and read one full response.
    pub fn call(&mut self, req: &Request) -> Result<Response> {
        match &mut self.conn {
            Conn::Direct(f) => parse_wire(&f(req)),
            Conn::Remote(r) => r.call(req),
            Conn::Local(stream) => {
                let line = req.encode();
                stream
                    .get_mut()
                    .write_all(line.as_bytes())
                    .context("write request")?;
                stream.get_mut().flush().context("flush request")?;
                parse_response(&mut || {
                    let mut buf = String::new();
                    let n = stream.read_line(&mut buf).context("read line")?;
                    if n == 0 {
                        anyhow::bail!("daemon closed connection");
                    }
                    // Strip trailing \n (or \r\n defensively).
                    if buf.ends_with('\n') {
                        buf.pop();
                        if buf.ends_with('\r') {
                            buf.pop();
                        }
                    }
                    Ok(buf)
                })
            }
        }
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

/// Read one response from `next_line` (each call yields one line
/// without its newline): warnings, envelope, body, blank terminator.
pub fn parse_response(next_line: &mut dyn FnMut() -> Result<String>) -> Result<Response> {
    let mut warnings: Vec<Warning> = Vec::new();
    let mut envelope: Option<Envelope> = None;
    let mut body_lines: Vec<String> = Vec::new();
    loop {
        let buf = next_line()?;
        if buf.is_empty() {
            if envelope.is_some() {
                break;
            }
            continue;
        }
        if envelope.is_none() {
            if buf.starts_with('?') {
                warnings.push(Warning::parse(&buf)?);
                continue;
            }
            if buf.starts_with('@') || buf.starts_with('!') {
                envelope = Some(Envelope::parse(&buf)?);
                continue;
            }
            anyhow::bail!("expected ?/@/! envelope, got: {buf}");
        }
        body_lines.push(buf);
    }
    Ok(Response {
        warnings,
        envelope: envelope.expect("breaks only after envelope"),
        body: body_lines,
    })
}

/// Parse a whole wire reply held in memory.
pub fn parse_wire(wire: &str) -> Result<Response> {
    let mut lines = wire.lines();
    let mut done = false;
    parse_response(&mut || match lines.next() {
        Some(l) => Ok(l.trim_end_matches('\r').to_string()),
        None if !done => {
            done = true;
            Ok(String::new())
        }
        None => anyhow::bail!("reply ended before its envelope"),
    })
}

/// One full response: warnings + envelope + body lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub warnings: Vec<Warning>,
    pub envelope: Envelope,
    pub body: Vec<String>,
}

impl Response {
    /// Return the response head, useful when the body is irrelevant
    /// (e.g. for re-encoding to print to the user).
    #[must_use]
    pub fn head(&self) -> ResponseHead {
        ResponseHead {
            warnings: self.warnings.clone(),
            envelope: self.envelope.clone(),
        }
    }

    /// True if the envelope is a success.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self.envelope, Envelope::Success(_))
    }

    /// Re-emit the response in canonical wire form, including the
    /// trailing blank line. Used by `--json=off` (the default) to
    /// stream the daemon's response to stdout verbatim.
    #[must_use]
    pub fn render_wire(&self) -> String {
        let mut out = self.head().encode();
        for line in &self.body {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        out
    }
}

//! `vs serve` — host the daemon in this process.
//!
//! Folded into the `vs` binary so the project ships exactly one CLI
//! surface; the M0 `vibesurferd` binary is gone. Auto-spawn re-execs
//! `vs serve` instead.
//!
//! # Threading model
//!
//! On **macOS**, `WKWebView` is hard-pinned to the Cocoa main thread.
//! [`run`] therefore stays on the OS main thread, initializes
//! `NSApplication`, constructs the `WkBackend` here, and spawns a
//! worker thread that runs the tokio runtime + the daemon. Engine calls
//! issued by the daemon (on tokio workers) flow through an mpsc
//! channel back to main, where they're drained between NSRunLoop
//! ticks. See [`vs_engine_webkit::runtime::MainThreadDispatcher`].
//!
//! On **Linux**, the same shape applies with a GLib main context and
//! WebKitGTK 6. On **Windows**, with a Win32 message pump and
//! WebView2.

pub mod http;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod sandbox;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod xvfb;

use anyhow::{Context as _, Result};
use vs_daemon::config::Paths as DaemonPaths;

/// Args specific to `vs serve`. `paths` is the resolved daemon home.
pub struct ServeArgs {
    pub paths: DaemonPaths,
    /// If true, do not start a daemon — instead, read the PID file,
    /// send SIGTERM, and wait for the socket to disappear.
    pub stop: bool,
    /// The rest of `vs serve`'s flags (HTTP, sandbox, limits).
    pub opts: crate::commands::ServeOpts,
}

/// What `run` settles before the platform starts the engine: the
/// sandbox mode, and the remote configuration when `--http` is set.
#[derive(Clone)]
pub struct Prepared {
    pub sandbox: &'static str,
    remote: Option<(
        vs_daemon::remote::RemoteConfig,
        std::sync::Arc<http::HttpConfig>,
    )>,
}

impl Prepared {
    /// Serve remote callers when `--http` asked for it. Before any clone
    /// of the daemon.
    #[must_use]
    pub fn attach(&self, daemon: vs_daemon::Daemon) -> vs_daemon::Daemon {
        match &self.remote {
            Some((cfg, _)) => daemon.with_remote(cfg.clone()),
            None => daemon,
        }
    }

    fn http(&self) -> Option<std::sync::Arc<http::HttpConfig>> {
        self.remote.as_ref().map(|(_, h)| h.clone())
    }
}

/// Check everything `--http` needs before the engine starts, so a bad
/// token file or address fails `vs serve` at once.
fn prepare(args: &ServeArgs, sandbox: &'static str) -> Result<Prepared> {
    use std::sync::Arc;
    let o = &args.opts;
    let Some(addr) = &o.http else {
        return Ok(Prepared {
            sandbox,
            remote: None,
        });
    };
    let addr: std::net::SocketAddr = addr
        .parse()
        .with_context(|| format!("--http {addr:?}: expected ADDR:PORT, e.g. 0.0.0.0:8080"))?;
    let source = match (&o.token_file, std::env::var("VS_TOKEN").ok()) {
        (Some(f), _) => http::TokenSource::File(f.clone()),
        (None, Some(t)) if !t.trim().is_empty() => http::TokenSource::Env(t.trim().to_string()),
        _ => anyhow::bail!(
            "--http needs tokens: --token-file FILE (name:secret per line) or VS_TOKEN in the environment"
        ),
    };
    let tokens = Arc::new(http::Tokens::new(source)?);
    let tls = match (&o.tls_cert, &o.tls_key) {
        (Some(c), Some(k)) => Some((c.clone(), k.clone())),
        (None, None) => None,
        _ => anyhow::bail!("--tls-cert and --tls-key go together"),
    };
    let mut egress = vs_daemon::net::egress::Policy::default();
    for a in &o.egress_allow {
        egress.allow_entry(a);
    }
    for d in &o.egress_deny {
        egress.deny(
            vs_daemon::net::egress::Cidr::parse(d)
                .map_err(|e| anyhow::anyhow!("--egress-deny: {e}"))?,
        );
    }
    let limits = vs_daemon::remote::Limits {
        sessions_per_principal: o.max_sessions,
        pages_per_principal: o.max_pages,
        pages_total: o.max_pages_total,
        session_lifetime: std::time::Duration::from_secs(o.session_lifetime),
        concurrent_per_principal: o.max_concurrent,
        file_quota: o.file_quota_mb * 1024 * 1024,
    };
    let cfg = vs_daemon::remote::RemoteConfig {
        egress,
        limits,
        files_root: args.paths.root.join("remote"),
        debug: o.debug_remote,
    };
    let http_cfg = http::HttpConfig {
        addr,
        tokens,
        tls,
        allow_origins: o.allow_origin.clone(),
        allow_hosts: o.allow_host.clone(),
        sandbox,
    };
    Ok(Prepared {
        sandbox,
        remote: Some((cfg, Arc::new(http_cfg))),
    })
}

/// `vs serve`: settle the sandbox and the network configuration, then
/// hand over to the platform's run loop.
pub fn run(args: &ServeArgs) -> Result<()> {
    if args.stop {
        return platform_run(
            args,
            &Prepared {
                sandbox: "engine",
                remote: None,
            },
        );
    }
    init_tracing();
    let sandbox = sandbox::apply(&args.opts.sandbox)?;
    let prepared = prepare(args, sandbox)?;
    platform_run(args, &prepared)
}

/// Serve the local socket, and HTTP when configured, until shutdown.
/// An HTTP listener that fails (its address taken) ends the daemon.
pub async fn serve_all(
    daemon: vs_daemon::Daemon,
    socket: std::path::PathBuf,
    prepared: &Prepared,
    shutdown: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<()> {
    let Some(cfg) = prepared.http() else {
        return vs_daemon::server::serve(daemon, socket, shutdown).await;
    };
    let (stop_http, http_stopped) = tokio::sync::watch::channel(false);
    let mut http_task = tokio::spawn(http::run(daemon.clone(), cfg, http_stopped));
    let mut socket_task =
        tokio::spawn(async move { vs_daemon::server::serve(daemon, socket, shutdown).await });
    tokio::select! {
        r = &mut socket_task => {
            let _ = stop_http.send(true);
            let _ = http_task.await;
            r.unwrap_or_else(|e| Err(std::io::Error::other(e)))
        }
        r = &mut http_task => {
            let msg = match r {
                Ok(Ok(())) => "HTTP listener stopped".to_string(),
                Ok(Err(e)) => format!("HTTP listener failed: {e:#}"),
                Err(e) => format!("HTTP listener panicked: {e}"),
            };
            tracing::error!("{msg}");
            socket_task.abort();
            Err(std::io::Error::other(msg))
        }
    }
}

/// `vs serve --stop`. Reads the daemon PID file, sends SIGTERM (Unix)
/// or TerminateProcess (Windows), and waits up to 5s for the socket
/// file to disappear. Stale PID files for processes that already exit
/// are cleaned up.
pub fn run_stop(paths: &DaemonPaths) -> Result<()> {
    let pid_file = paths.pid_file();
    let pid_str = match std::fs::read_to_string(&pid_file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("no daemon running (no PID file at {})", pid_file.display());
            return Ok(());
        }
        Err(e) => return Err(e).context("read pid file"),
    };
    let pid: i32 = pid_str
        .trim()
        .parse()
        .with_context(|| format!("malformed PID file: {pid_str:?}"))?;
    #[cfg(unix)]
    {
        let r = unsafe { libc::kill(pid, libc::SIGTERM) };
        if r != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ESRCH) {
                let _ = std::fs::remove_file(&pid_file);
                eprintln!("no daemon running (cleaned stale PID file for pid {pid})");
                return Ok(());
            }
            return Err(anyhow::anyhow!("kill({pid}, SIGTERM) failed: {e}"));
        }
    }
    #[cfg(windows)]
    {
        use ::windows::Win32::Foundation::CloseHandle;
        use ::windows::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        let pid_u32 =
            u32::try_from(pid).with_context(|| format!("PID {pid} out of range for a DWORD"))?;
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, false, pid_u32)
                .map_err(|e| anyhow::anyhow!("OpenProcess({pid}): {e}"))?;
            let r = TerminateProcess(h, 0);
            let _ = CloseHandle(h);
            r.map_err(|e| anyhow::anyhow!("TerminateProcess({pid}): {e}"))?;
        }
    }
    // Gone means the process too: until it exits it holds the instance
    // lock, and a daemon started meanwhile would give way to it.
    let socket = paths.socket();
    #[cfg(unix)]
    let alive = || unsafe { libc::kill(pid, 0) } == 0;
    #[cfg(windows)]
    let alive = || false;
    // A daemon with many live pages takes a while to tear them down.
    for _ in 0..300 {
        if !socket.exists() && !alive() {
            eprintln!("daemon stopped (pid {pid})");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(anyhow::anyhow!(
        "daemon (pid {pid}) did not exit within 30s; socket still present at {}",
        socket.display()
    ))
}

/// Hold the daemon's instance lock, a file next to the socket, for as
/// long as the returned handle lives. `None` means another daemon holds
/// it. Parallel callers (test runners start many `vs` at once) each
/// auto-spawn a daemon; without the lock a second one replaced the
/// first one's socket, and clients that had connected in between kept
/// talking to a daemon nobody else could reach.
fn claim_instance(paths: &DaemonPaths) -> Result<Option<std::fs::File>> {
    let path = paths.socket().with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("lock {}", path.display()))
        }
    }
}

/// [`claim_instance`] for `run`: the lock, or `None` after telling the
/// caller a daemon is already up (an exit that is not an error: the
/// spawning CLI connects to that one).
fn instance_or_exit(paths: &DaemonPaths) -> Result<Option<std::fs::File>> {
    let lock = claim_instance(paths)?;
    if lock.is_none() {
        eprintln!(
            "a vibesurfer daemon is already running for {}",
            paths.socket().display()
        );
    }
    Ok(lock)
}

/// Resolve the daemon master key: OS keyring first, then the fallback
/// file at `~/.vibesurfer/key` (32 raw bytes, 64 hex chars, or base64
/// of 32 bytes). If neither exists, generate a fresh key and persist
/// it to the fallback file (mode 0600) so `vs auth save|load` works
/// out of the box. Returns `None` — with the cause logged — only when
/// the file is present but unusable, or generation/persist fails.
fn resolve_master_key(paths: &DaemonPaths) -> Option<vs_store::MasterKey> {
    use vs_store::MasterKey;
    if let Ok(k) = MasterKey::from_keyring() {
        return Some(k);
    }
    let key_path = paths.key_file();
    if key_path.exists() {
        match MasterKey::from_file(&key_path) {
            Ok(k) => Some(k),
            Err(e) => {
                tracing::warn!(
                    "master key file {} exists but is unusable ({e}); \
                     vs_auth save|load will fail",
                    key_path.display()
                );
                None
            }
        }
    } else {
        match MasterKey::generate().and_then(|k| k.write_to_file(&key_path).map(|()| k)) {
            Ok(k) => {
                tracing::info!(
                    "no master key found; generated one at {} (keyring entry absent)",
                    key_path.display()
                );
                Some(k)
            }
            Err(e) => {
                tracing::warn!(
                    "no master key, and generating one at {} failed ({e}); \
                     vs_auth save|load will fail",
                    key_path.display()
                );
                None
            }
        }
    }
}

/// Future that resolves on SIGTERM (Unix) or never (other platforms).
/// Lets the server loop treat SIGTERM equivalently to ctrl-c.
#[cfg(unix)]
pub async fn wait_terminate() {
    if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        s.recv().await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(not(unix))]
pub async fn wait_terminate() {
    std::future::pending::<()>().await;
}

#[cfg(target_os = "linux")]
use linux::run as platform_run;
#[cfg(target_os = "macos")]
use macos::run as platform_run;
#[cfg(target_os = "windows")]
use windows::run as platform_run;

fn init_tracing() {
    if tracing::dispatcher::has_been_set() {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("vs_daemon=info,info")),
        )
        .with_writer(std::io::stderr)
        .try_init();
}

/// Install a panic hook that logs the panic via tracing::error
/// before the default hook prints to stderr. The default hook
/// already writes to stderr, but on Windows a panic on a non-main
/// thread can sometimes terminate the process before stderr is
/// flushed; routing through tracing first guarantees the panic
/// reaches the daemon log file the test harness captures.
fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "<unknown>".to_string(), ToString::to_string);
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<no message>");
        tracing::error!(at = %location, "PANIC: {msg}");
        prev(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_daemon_does_not_get_the_instance() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DaemonPaths::at(dir.path());
        let first = claim_instance(&paths).unwrap();
        assert!(first.is_some());
        assert!(claim_instance(&paths).unwrap().is_none());
        drop(first);
        assert!(
            claim_instance(&paths).unwrap().is_some(),
            "free again once the first daemon exits"
        );
    }
}

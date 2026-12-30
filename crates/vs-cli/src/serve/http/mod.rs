//! `vs serve --http`: the daemon over the network.
//!
//! One listener, several doors, one gate. Every door turns a request
//! into wire requests and hands them to [`Daemon::dispatch_remote`],
//! which enforces ownership, the primitive allowlist, file confinement
//! and limits (see `vs_daemon::remote`). This module adds what is
//! specific to HTTP: bearer tokens, Origin and Host checks, body limits,
//! timeouts.
//!
//! | Path | Door |
//! | --- | --- |
//! | `GET /health` | liveness, the only path without a token |
//! | `GET /v1/info` | version, sandbox, limits, counts |
//! | `POST /v1/render` | one-shot render of a URL ([`render`]) |
//! | `GET /v1/tools`, `POST /v1/tools/{name}` | MCP tools as plain HTTP ([`tools`]) |
//! | `POST /v1/wire` | one wire request line (remote CLI) |
//! | `/v1/sessions/{sid}/files[/{name}]` | session files |
//! | `POST /mcp` | MCP over streamable HTTP ([`mcp`]) |

mod auth;
mod mcp;
mod render;
mod tools;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use vs_daemon::remote::{Caller, Delivery, FileError};
use vs_daemon::Daemon;

pub use auth::{Source as TokenSource, Tokens};

/// Request bodies above this are refused (`413`), except file uploads,
/// which the session quota bounds.
const BODY_LIMIT: usize = 1024 * 1024;
/// A wire request through `/v1/wire` or `/v1/tools` gets this long.
const REQUEST_TIME: Duration = Duration::from_secs(120);
/// Time for a client to send its request head.
const HEADER_TIME: Duration = Duration::from_secs(10);

/// What `vs serve --http` was started with.
pub struct HttpConfig {
    pub addr: SocketAddr,
    pub tokens: Arc<Tokens>,
    /// PEM certificate chain and key; plain HTTP without.
    pub tls: Option<(PathBuf, PathBuf)>,
    /// Origins allowed to call (`--allow-origin`); requests with any
    /// other `Origin` header are refused.
    pub allow_origins: Vec<String>,
    /// `Host` values accepted (`--allow-host`); empty accepts any.
    pub allow_hosts: Vec<String>,
    /// `webkit` or `container`, as the sandbox probe found.
    pub sandbox: &'static str,
}

struct Ctx {
    daemon: Daemon,
    cfg: Arc<HttpConfig>,
    mcp: mcp::Sessions,
    inflight: AtomicUsize,
}

type Resp = Response<Full<Bytes>>;

fn respond(status: StatusCode, content_type: &str, body: impl Into<Bytes>) -> Resp {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("text/plain")),
    );
    r.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    r.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn json_resp(status: StatusCode, v: &Value) -> Resp {
    respond(status, "application/json", v.to_string())
}

fn error(status: StatusCode, msg: &str) -> Resp {
    json_resp(status, &json!({ "error": msg }))
}

/// A caller of `principal` whose replies name files by bare name.
fn caller(principal: &str) -> Caller {
    Caller::new(principal, Delivery::Name)
}

/// Run `f` on a blocking thread, at most `limit`.
async fn blocking<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Resp> {
    match tokio::time::timeout(limit, tokio::task::spawn_blocking(f)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("handler failed: {e}"),
        )),
        Err(_) => Err(error(StatusCode::GATEWAY_TIMEOUT, "request took too long")),
    }
}

async fn read_body(body: Incoming, limit: usize) -> Result<Bytes, Resp> {
    match Limited::new(body, limit).collect().await {
        Ok(c) => Ok(c.to_bytes()),
        Err(e) => {
            if e.downcast_ref::<http_body_util::LengthLimitError>()
                .is_some()
            {
                Err(error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body too large",
                ))
            } else {
                Err(error(
                    StatusCode::BAD_REQUEST,
                    "could not read request body",
                ))
            }
        }
    }
}

async fn read_json(body: Incoming) -> Result<Value, Resp> {
    let bytes = read_body(body, BODY_LIMIT).await?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| error(StatusCode::BAD_REQUEST, &format!("bad JSON: {e}")))
}

/// Serve until `shutdown` turns true, then stop accepting and give
/// requests in flight up to 10 s.
pub async fn run(
    daemon: Daemon,
    cfg: Arc<HttpConfig>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(cfg.addr)
        .await
        .with_context(|| format!("bind {}", cfg.addr))?;
    let tls = match &cfg.tls {
        Some((cert, key)) => Some(tls_acceptor(cert, key)?),
        None => None,
    };
    tracing::info!(
        addr = %cfg.addr,
        tls = tls.is_some(),
        tokens = cfg.tokens.count(),
        sandbox = cfg.sandbox,
        "vibesurfer HTTP listening"
    );
    if tls.is_none() && !cfg.addr.ip().is_loopback() {
        tracing::warn!(
            "HTTP without TLS on a non-loopback address: terminate TLS in front of it (ingress, mesh) or pass --tls-cert/--tls-key"
        );
    }
    let ctx = Arc::new(Ctx {
        daemon: daemon.clone(),
        cfg,
        mcp: mcp::Sessions::default(),
        inflight: AtomicUsize::new(0),
    });
    spawn_sweeper(&ctx);
    #[cfg(unix)]
    spawn_reload(&ctx);

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((sock, peer)) = accepted else { continue };
                let _ = sock.set_nodelay(true);
                let ctx = ctx.clone();
                let tls = tls.clone();
                tokio::spawn(async move {
                    match tls {
                        Some(acc) => {
                            if let Ok(Ok(s)) = tokio::time::timeout(HEADER_TIME, acc.accept(sock)).await {
                                serve_conn(ctx, s, peer).await;
                            } else {
                                tracing::debug!(%peer, "TLS handshake failed");
                            }
                        }
                        None => serve_conn(ctx, sock, peer).await,
                    }
                });
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while ctx.inflight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

async fn serve_conn<S>(ctx: Arc<Ctx>, io: S, peer: SocketAddr)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = hyper::service::service_fn(move |req| {
        let ctx = ctx.clone();
        async move { Ok::<_, Infallible>(handle(ctx, req, peer).await) }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(HEADER_TIME)
        .max_buf_size(64 * 1024);
    if let Err(e) = builder
        .serve_connection(hyper_util::rt::TokioIo::new(io), svc)
        .await
    {
        tracing::debug!(%peer, error = %e, "HTTP connection ended");
    }
}

fn tls_acceptor(
    cert: &std::path::Path,
    key: &std::path::Path,
) -> Result<tokio_rustls::TlsAcceptor> {
    use rustls_pki_types::pem::PemObject as _;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .with_context(|| format!("read {}", cert.display()))?
        .collect::<Result<_, _>>()
        .with_context(|| format!("parse {}", cert.display()))?;
    let key =
        PrivateKeyDer::from_pem_file(key).with_context(|| format!("read {}", key.display()))?;
    // ring, as the daemon's intercept proxy uses (see vs-daemon's
    // `net::tls::provider`): aws-lc-rs would need a C toolchain and
    // CMake for every build.
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("TLS versions")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("TLS certificate")?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

/// Close remote sessions past their lifetime, drop stale MCP sessions
/// and orphaned session directories, once a minute.
fn spawn_sweeper(ctx: &Arc<Ctx>) {
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let d = ctx.daemon.clone();
            let _ = tokio::task::spawn_blocking(move || d.remote_sweep()).await;
            ctx.mcp.sweep(&ctx.daemon);
        }
    });
}

#[cfg(unix)]
fn spawn_reload(ctx: &Arc<Ctx>) {
    let tokens = ctx.cfg.tokens.clone();
    tokio::spawn(async move {
        let Ok(mut hup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        else {
            return;
        };
        while hup.recv().await.is_some() {
            tokens.reload();
        }
    });
}

struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn handle(ctx: Arc<Ctx>, req: Request<Incoming>, peer: SocketAddr) -> Resp {
    ctx.inflight.fetch_add(1, Ordering::SeqCst);
    let _inflight = InFlight(&ctx.inflight);
    let started = Instant::now();
    let method = req.method().clone();
    // The path only: a query string can carry a token someone put there.
    let path = req.uri().path().to_string();
    let (resp, principal) = route(&ctx, req).await;
    tracing::info!(
        %peer,
        %method,
        path = %path,
        principal = principal.as_deref().unwrap_or("-"),
        status = resp.status().as_u16(),
        ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "http"
    );
    resp
}

async fn route(ctx: &Arc<Ctx>, req: Request<Incoming>) -> (Resp, Option<String>) {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if !ctx.cfg.allow_hosts.is_empty() {
        let host = req
            .headers()
            .get(HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        let bare = host.rsplit_once(':').map_or(host, |(h, _)| h);
        if !ctx
            .cfg
            .allow_hosts
            .iter()
            .any(|a| a.eq_ignore_ascii_case(host) || a.eq_ignore_ascii_case(bare))
        {
            return (error(StatusCode::FORBIDDEN, "host not allowed"), None);
        }
    }

    if method == Method::GET && path == "/health" {
        return (health(ctx).await, None);
    }

    if let Some(origin) = req.headers().get(ORIGIN) {
        let origin = origin.to_str().unwrap_or("");
        if !ctx.cfg.allow_origins.iter().any(|o| o == origin) {
            return (error(StatusCode::FORBIDDEN, "origin not allowed"), None);
        }
    }
    if let Some(q) = req.uri().query() {
        let lower = q.to_ascii_lowercase();
        if lower.contains("token=") || lower.contains("access_token=") {
            return (
                error(
                    StatusCode::BAD_REQUEST,
                    "send the token in the Authorization header, never in the URL",
                ),
                None,
            );
        }
    }
    let auth = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|h| h.to_str().ok());
    let Some(principal) = ctx.cfg.tokens.principal(auth) else {
        let mut r = error(StatusCode::UNAUTHORIZED, "missing or unknown bearer token");
        r.headers_mut()
            .insert("www-authenticate", HeaderValue::from_static("Bearer"));
        return (r, None);
    };

    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let resp = match (&method, parts.as_slice()) {
        (&Method::GET, ["v1", "info"]) => info(ctx, &principal),
        (&Method::POST, ["v1", "render"]) => match read_json(req.into_body()).await {
            Ok(v) => render::handle(ctx.daemon.clone(), &principal, v).await,
            Err(r) => r,
        },
        (&Method::GET, ["v1", "tools"]) => tools::list(),
        (&Method::POST, ["v1", "tools", name]) => {
            let session = req
                .headers()
                .get("vs-session")
                .and_then(|h| h.to_str().ok())
                .map(str::to_string);
            let name = (*name).to_string();
            match read_json(req.into_body()).await {
                Ok(v) => tools::call(ctx.daemon.clone(), &principal, &name, v, session).await,
                Err(r) => r,
            }
        }
        (&Method::POST, ["v1", "wire"]) => wire(ctx, &principal, req.into_body()).await,
        (_, ["v1", "sessions", sid, "files"]) if method == Method::GET => {
            files_list(ctx, &principal, sid)
        }
        (_, ["v1", "sessions", sid, "files", name]) => {
            let (sid, name) = ((*sid).to_string(), (*name).to_string());
            files(ctx, &principal, &method, &sid, &name, req.into_body()).await
        }
        (_, ["mcp"]) => mcp::handle(ctx, &principal, req).await,
        _ => error(StatusCode::NOT_FOUND, "no such endpoint"),
    };
    (resp, Some(principal))
}

async fn health(ctx: &Arc<Ctx>) -> Resp {
    let d = ctx.daemon.clone();
    let alive = blocking(Duration::from_secs(5), move || d.engine_alive())
        .await
        .unwrap_or(false);
    let status = if alive {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_resp(
        status,
        &json!({
            "status": if alive { "ok" } else { "engine_unresponsive" },
            "sandbox": ctx.cfg.sandbox,
        }),
    )
}

fn info(ctx: &Arc<Ctx>, principal: &str) -> Resp {
    let (sessions, pages, pages_total) = ctx.daemon.remote_counts(principal);
    let limits = ctx
        .daemon
        .remote_config()
        .map(|c| c.limits.clone())
        .unwrap_or_default();
    json_resp(
        StatusCode::OK,
        &json!({
            "version": vs_daemon::version(),
            "proto": 1,
            "sandbox": ctx.cfg.sandbox,
            "principal": principal,
            "sessions": sessions,
            "pages": pages,
            "pages_total": pages_total,
            "limits": {
                "sessions_per_principal": limits.sessions_per_principal,
                "pages_per_principal": limits.pages_per_principal,
                "pages_total": limits.pages_total,
                "session_lifetime_s": limits.session_lifetime.as_secs(),
                "concurrent_per_principal": limits.concurrent_per_principal,
                "file_quota_bytes": limits.file_quota,
            },
        }),
    )
}

/// `POST /v1/wire`: one wire request line in, the wire reply out, as
/// on the local socket.
async fn wire(ctx: &Arc<Ctx>, principal: &str, body: Incoming) -> Resp {
    let bytes = match read_body(body, BODY_LIMIT).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "request line is not UTF-8");
    };
    let line = text.trim_end_matches(['\r', '\n']);
    if line.contains('\n') {
        return error(StatusCode::BAD_REQUEST, "one request line per call");
    }
    let reply = match vs_protocol::Request::parse(line) {
        Ok(req) => {
            let d = ctx.daemon.clone();
            let c = caller(principal);
            match blocking(REQUEST_TIME, move || d.dispatch_remote(&c, &req)).await {
                Ok(r) => r,
                Err(r) => return r,
            }
        }
        Err(e) => vs_protocol::Envelope::Error {
            code: vs_protocol::ErrorCode::BadRequest,
            args: vec![e.to_string()],
        }
        .encode(),
    };
    respond(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        format!("{reply}\n"),
    )
}

fn file_error(e: &FileError) -> Resp {
    match e {
        FileError::NotFound => error(StatusCode::NOT_FOUND, "not found"),
        FileError::BadName(_) => error(StatusCode::BAD_REQUEST, &e.to_string()),
        FileError::Quota => error(StatusCode::INSUFFICIENT_STORAGE, &e.to_string()),
        FileError::Io(_) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn files_list(ctx: &Arc<Ctx>, principal: &str, sid: &str) -> Resp {
    match ctx.daemon.remote_file_list(&caller(principal), sid) {
        Ok(list) => json_resp(
            StatusCode::OK,
            &json!({
                "files": list
                    .into_iter()
                    .map(|(name, size)| json!({ "name": name, "size": size }))
                    .collect::<Vec<_>>(),
            }),
        ),
        Err(e) => file_error(&e),
    }
}

async fn files(
    ctx: &Arc<Ctx>,
    principal: &str,
    method: &Method,
    sid: &str,
    name: &str,
    body: Incoming,
) -> Resp {
    let c = caller(principal);
    let d = &ctx.daemon;
    match *method {
        Method::GET => match d.remote_file_get(&c, sid, name) {
            Ok(bytes) => respond(StatusCode::OK, "application/octet-stream", bytes),
            Err(e) => file_error(&e),
        },
        Method::PUT => {
            let quota = d
                .remote_config()
                .map_or(BODY_LIMIT as u64, |r| r.limits.file_quota);
            let limit = usize::try_from(quota).unwrap_or(usize::MAX);
            let bytes = match read_body(body, limit).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            match d.remote_file_put(&c, sid, name, &bytes) {
                Ok(()) => json_resp(
                    StatusCode::CREATED,
                    &json!({ "name": name, "size": bytes.len() }),
                ),
                Err(e) => file_error(&e),
            }
        }
        Method::DELETE => match d.remote_file_delete(&c, sid, name) {
            Ok(()) => respond(StatusCode::NO_CONTENT, "text/plain", ""),
            Err(e) => file_error(&e),
        },
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "GET, PUT or DELETE"),
    }
}

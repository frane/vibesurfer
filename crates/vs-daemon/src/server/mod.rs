//! Cross-platform local-socket server: accept connections, dispatch
//! wire requests, write wire responses.
//!
//! Uses [`interprocess`] to abstract the platform IPC primitive:
//! AF_UNIX socket files on Unix, named pipes on Windows. Each
//! connection is a separate Tokio task. Per-primitive handlers live
//! in submodules; this file owns the listener loop, the
//! per-connection reader, and the dispatch table.

mod aria_ops;
mod engine_ops;
mod helpers;
mod human_ops;
mod inspect_ops;
mod lifecycle;
mod locate_ops;
mod net_ops;
mod page_ops;
mod request_ops;
mod store_ops;

use std::path::Path;
use std::sync::Arc;

use interprocess::local_socket::tokio::{prelude::*, Listener, Stream};
use interprocess::local_socket::ListenerOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use vs_protocol::{ErrorCode, Request};

use crate::daemon::Daemon;
use helpers::format_error;

/// Bind a local socket at `path` and serve `daemon` on it. On Unix
/// `path` is the AF_UNIX socket file; on Windows it's used to derive
/// a stable namespaced pipe name (see [`crate::transport::path_to_name`]).
/// Loops until `shutdown` resolves.
pub async fn serve(
    daemon: Daemon,
    path: impl AsRef<Path>,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<()> {
    let path = path.as_ref();
    // On Unix, a stale socket file blocks bind. Best-effort cleanup,
    // but never of a live daemon's socket: removing it would strand
    // that daemon's clients.
    #[cfg(unix)]
    if path.exists() {
        if crate::transport::is_listening(path) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("a daemon is already listening on {}", path.display()),
            ));
        }
        let _ = std::fs::remove_file(path);
    }
    let name = crate::transport::path_to_name(path).map_err(|e| {
        tracing::error!(?path, error = %e, "could not derive ipc name from socket path");
        e
    })?;
    let listener: Listener = ListenerOptions::new()
        .name(name)
        .create_tokio()
        .map_err(|e| {
            // On Unix, AF_UNIX sun_path is 104 bytes — paths beyond
            // that fail with ENAMETOOLONG. Log the path + the OS
            // error so callers can see why the socket never
            // appeared instead of the daemon dying silently.
            tracing::error!(
                ?path,
                len = path.as_os_str().len(),
                error = %e,
                "failed to bind local socket"
            );
            e
        })?;
    // Only the owning user may talk to the daemon: the socket carries
    // cookie/auth state and drives a real browser. The parent dir is
    // 0700 (see `Paths::ensure_root`), but the socket itself may live
    // under a custom path, so tighten it explicitly too.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(?path, error = %e, "could not restrict socket permissions");
        }
    }
    tracing::info!(?path, "vibesurfer daemon listening");

    // Callers die without closing anything — a crashed or killed agent
    // never reaches `vs_session_close` — so the daemon reaps what they
    // leave behind. See `daemon::reaper`.
    crate::daemon::reaper::spawn(&daemon);
    crate::daemon::popups::spawn(&daemon);
    crate::daemon::events::spawn(&daemon);

    let daemon = Arc::new(daemon);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => {
                tracing::info!("shutdown requested");
                break;
            }
            accept = listener.accept() => {
                let stream = accept?;
                let daemon = daemon.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(daemon, stream).await {
                        tracing::warn!(error = %e, "connection ended");
                    }
                });
            }
        }
    }

    #[cfg(unix)]
    let _ = std::fs::remove_file(path);
    Ok(())
}

/// Drive one client connection: read lines, dispatch, write responses.
async fn handle_connection(daemon: Arc<Daemon>, stream: Stream) -> std::io::Result<()> {
    // `&Stream` is both AsyncRead and AsyncWrite; `split()` is
    // deprecated in newer interprocess releases.
    let mut reader = BufReader::new(&stream).lines();
    let mut write = &stream;
    while let Some(line) = reader.next_line().await? {
        if line.is_empty() {
            continue;
        }
        let resp_text = match Request::parse(&line) {
            Ok(req) => {
                tracing::info!(primitive = %req.primitive, "dispatch start");
                let primitive = req.primitive.clone();
                let daemon = daemon.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let mut outcomes = daemon.dispatch(&[req]);
                    outcomes.pop().map_or_else(String::new, |o| o.wire)
                })
                .await;
                // `ok` is the reply's envelope, and an error names its
                // code: logging only that the task ran hid every `!` reply.
                let error = result
                    .as_ref()
                    .ok()
                    .and_then(|w| w.lines().find(|l| !l.starts_with('?')))
                    .and_then(|l| l.strip_prefix('!'))
                    .map(str::trim);
                match error {
                    Some(e) => {
                        tracing::info!(primitive = %primitive, ok = false, error = %e, "dispatch end");
                    }
                    None => {
                        tracing::info!(primitive = %primitive, ok = result.is_ok(), "dispatch end");
                    }
                }
                result.unwrap_or_else(|join_err| {
                    tracing::error!(primitive = %primitive, error = %join_err, "dispatch panic");
                    format_error(
                        ErrorCode::EngineCrash,
                        vec![format!("dispatch panic: {join_err}")],
                    )
                })
            }
            Err(parse_err) => format_error(ErrorCode::BadRequest, vec![format!("{parse_err}")]),
        };
        write.write_all(resp_text.as_bytes()).await?;
        write.write_all(b"\n").await?;
    }
    Ok(())
}

/// Translate a parsed [`Request`] into a wire response (warnings +
/// envelope + body, terminated by `\n` per the protocol spec — the
/// caller adds the final blank line).
#[must_use]
pub fn dispatch(daemon: &Daemon, req: &Request) -> String {
    match req.primitive.as_str() {
        "vs_session_open" => lifecycle::handle_session_open(daemon, req),
        "vs_session_close" => lifecycle::handle_session_close(daemon, req),
        "vs_open" => lifecycle::handle_open(daemon, req),
        "vs_goto" => lifecycle::handle_goto(daemon, req),
        "vs_init_script" => lifecycle::handle_init_script(daemon, req),
        "vs_close" => lifecycle::handle_close(daemon, req),
        "vs_view" => page_ops::handle_view(daemon, req),
        "vs_read" => page_ops::handle_read(daemon, req),
        "vs_act" => page_ops::handle_act(daemon, req),
        "vs_find" => page_ops::handle_find(daemon, req),
        "vs_wait" => page_ops::handle_wait(daemon, req),
        "vs_status" => page_ops::handle_status(daemon, req),
        "vs_extract" => store_ops::handle_extract(daemon, req),
        "vs_mark" => store_ops::handle_mark(daemon, req),
        "vs_annotate" => store_ops::handle_annotate(daemon, req),
        "vs_log" => store_ops::handle_log(daemon, req),
        "vs_skill" => engine_ops::handle_skill(daemon, req),
        "vs_capture" => engine_ops::handle_capture(daemon, req),
        "vs_download" => engine_ops::handle_download(daemon, req),
        "vs_viewport" => engine_ops::handle_viewport(daemon, req),
        "vs_layout" => engine_ops::handle_layout(daemon, req),
        "vs_auth" => engine_ops::handle_auth(daemon, req),
        "vs_inspect" => inspect_ops::handle_inspect(daemon, req),
        "vs_engine" => locate_ops::handle_engine(daemon, req),
        "vs_events" => lifecycle::handle_events(daemon, req),
        "vs_emulate" => lifecycle::handle_emulate(daemon, req),
        "vs_request" => request_ops::handle_request(daemon, req),
        "vs_clock" => lifecycle::handle_clock(daemon, req),
        "vs_aria" => aria_ops::handle_aria(daemon, req),
        "vs_trace" => lifecycle::handle_trace(daemon, req),
        "vs_locate" => locate_ops::handle_locate(daemon, req),
        "vs_move_to" => engine_ops::handle_cursor(daemon, req, "move_to"),
        "vs_click_at" => engine_ops::handle_cursor(daemon, req, "click_at"),
        "vs_hover_at" => engine_ops::handle_cursor(daemon, req, "hover_at"),
        "vs_wheel" => engine_ops::handle_cursor(daemon, req, "wheel"),
        "vs_cookies" => engine_ops::handle_cookies(daemon, req),
        "vs_drop" => engine_ops::handle_drop(daemon, req),
        "vs_debug_crash" => engine_ops::handle_debug_crash(daemon, req),
        "vs_drag" => engine_ops::handle_cursor(daemon, req, "drag"),
        "vs_mouse_down" => engine_ops::handle_cursor(daemon, req, "mouse_down"),
        "vs_mouse_up" => engine_ops::handle_cursor(daemon, req, "mouse_up"),
        "vs_type" => engine_ops::handle_type(daemon, req),
        "vs_prompt_input_queue" => human_ops::handle_prompt_input_queue(daemon, req),
        "vs_prompt_form" => human_ops::handle_prompt_form(daemon, req),
        "vs_prompt_form_wait" => human_ops::handle_prompt_form_wait(daemon, req),
        "vs_pending_url" => human_ops::handle_pending_url(daemon, req),
        "vs_watch" => human_ops::handle_watch(daemon, req),
        "vs_record" => human_ops::handle_record(daemon, req),
        "vs_frame" => human_ops::handle_frame(daemon, req),
        "vs_pending_list" => human_ops::handle_pending_list(daemon, req),
        "vs_pending_fulfill" => human_ops::handle_pending_fulfill(daemon, req),
        "vs_pending_cancel" => human_ops::handle_pending_cancel(daemon, req),
        "vs_pending_peek" => human_ops::handle_pending_peek(daemon, req),
        "vs_net_poll" => net_ops::handle_poll(daemon, req),
        "vs_net_route" => net_ops::handle_route(daemon, req),
        "vs_net_har" => net_ops::handle_har(daemon, req),
        "vs_net_continue" => net_ops::handle_continue(daemon, req),
        "vs_net_fulfill" => net_ops::handle_fulfill(daemon, req),
        "vs_net_abort" => net_ops::handle_abort(daemon, req),
        "vs_net_dialog" => net_ops::handle_dialog(daemon, req),
        "vs_net_fetch" => net_ops::handle_fetch(daemon, req),
        "vs_net_body" => net_ops::handle_body(daemon, req),
        other => format_error(
            ErrorCode::BadRequest,
            vec![format!("unknown primitive: {other}")],
        ),
    }
}

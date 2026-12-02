//! Wire handlers for session/page lifecycle.

use vs_protocol::{ErrorCode, Request, ResponseHead, StateToken};

use super::helpers::{flag_value, format_daemon_error, format_error, require_session};
use crate::daemon::{
    CloseResponse, Daemon, OpenResponse, SessionCloseResponse, SessionOpenResponse,
};

pub(super) fn handle_session_open(daemon: &Daemon, req: &Request) -> String {
    let policy = flag_value(req, "policy");
    let isolated = req.flags.contains_key("isolated");
    let intercept = req.flags.contains_key("intercept");
    let popups = req.flags.contains_key("popups");
    let insecure = req.flags.contains_key("ignore-https-errors");
    let events = req.flags.contains_key("events");
    let lean = req.flags.contains_key("lean");
    match daemon.session_open_full(policy.as_deref(), isolated, intercept, popups, insecure) {
        Ok(SessionOpenResponse { session_id, token }) => {
            // Page events from the start: the first page gets the shims.
            if events {
                if let Err(e) = daemon.set_events(&session_id, true) {
                    return format_daemon_error(&e);
                }
            }
            if lean {
                if let Err(e) = daemon.session_set_lean(&session_id) {
                    return format_daemon_error(&e);
                }
            }
            let head = ResponseHead::ok(token).encode();
            format!("{head}{session_id}\n")
        }
        Err(e) => format_daemon_error(&e),
    }
}

/// `vs_events on|off --session=S`: page events on the session's stream.
pub(super) fn handle_events(daemon: &Daemon, req: &Request) -> String {
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let on = match req.args.first().map(String::as_str) {
        Some("on") => true,
        Some("off") => false,
        Some("sync") => {
            let Some(token) = req.args.get(1) else {
                return format_error(ErrorCode::BadRequest, vec!["vs_events sync <token>".into()]);
            };
            return match daemon.sync_events(&session, token) {
                Ok(()) => ResponseHead::ok(StateToken::ZERO).encode(),
                Err(e) => format_daemon_error(&e),
            };
        }
        _ => {
            return format_error(
                ErrorCode::BadRequest,
                vec!["vs_events: on|off|sync <token>".into()],
            )
        }
    };
    match daemon.set_events(&session, on) {
        Ok(()) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

/// `vs_emulate <base64 JSON>`: context options for the session (see `daemon::emulate`).
pub(super) fn handle_emulate(daemon: &Daemon, req: &Request) -> String {
    use base64::Engine as _;
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let cfg = req
        .args
        .first()
        .and_then(|a| {
            base64::engine::general_purpose::STANDARD
                .decode(a.trim())
                .ok()
        })
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let Some(serde_json::Value::Object(cfg)) = cfg else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_emulate: <base64 JSON object>".into()],
        );
    };
    let applied = match flag_value(req, "page") {
        Some(page) => daemon.emulate_page(&session, &page, &cfg),
        None => daemon.emulate(&session, &cfg),
    };
    match applied {
        Ok(()) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

/// `vs_trace start [--screenshots] [--title=T] | stop <path> | group <name> | group-end`
/// (see `daemon::trace`).
pub(super) fn handle_trace(daemon: &Daemon, req: &Request) -> String {
    use base64::Engine as _;
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let json_arg = |s: Option<&String>| -> Option<serde_json::Value> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s?.trim())
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    let done = match req.args.first().map(String::as_str) {
        Some("start") => {
            let title = flag_value(req, "title");
            daemon.trace_start(
                &session,
                &crate::daemon::TraceOptions {
                    screenshots: req.flags.contains_key("screenshots"),
                    snapshots: req.flags.contains_key("snapshots"),
                    title: title.as_deref(),
                },
            )
        }
        Some(op @ ("stop" | "chunk")) => match req.args.get(1) {
            Some(p) if op == "stop" => daemon.trace_stop(&session, std::path::Path::new(p)),
            Some(p) => daemon.trace_chunk(&session, std::path::Path::new(p)),
            None => {
                return format_error(
                    ErrorCode::BadRequest,
                    vec![format!("vs_trace {op}: missing path")],
                )
            }
        },
        Some("call") => {
            let Some(spec) = json_arg(req.args.get(1)) else {
                return format_error(
                    ErrorCode::BadRequest,
                    vec!["vs_trace call <base64 JSON>".into()],
                );
            };
            return match daemon.trace_call(&session, &spec) {
                Ok(id) => format!("{}{id}\n", ResponseHead::ok(StateToken::ZERO).encode()),
                Err(e) => format_daemon_error(&e),
            };
        }
        Some("end") => match req.args.get(1) {
            Some(id) => daemon.trace_end(
                &session,
                id,
                json_arg(flag_value(req, "error").as_ref()),
            ),
            None => {
                return format_error(
                    ErrorCode::BadRequest,
                    vec!["vs_trace end: missing call id".into()],
                )
            }
        },
        Some("group") => {
            daemon.trace_group(
                &session,
                Some(req.args.get(1).map_or("group", String::as_str)),
            );
            Ok(())
        }
        Some("group-end") => {
            daemon.trace_group(&session, None);
            Ok(())
        }
        _ => {
            return format_error(
                ErrorCode::BadRequest,
                vec!["vs_trace: start|stop <path>|chunk <path>|group <name>|group-end|call <spec>|end <id>".into()],
            )
        }
    };
    match done {
        Ok(()) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

/// `vs_clock <base64 JSON op> [--page=<id>]` (see `daemon::clock`).
pub(super) fn handle_clock(daemon: &Daemon, req: &Request) -> String {
    use base64::Engine as _;
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let op = req
        .args
        .first()
        .and_then(|a| {
            base64::engine::general_purpose::STANDARD
                .decode(a.trim())
                .ok()
        })
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(serde_json::Value::is_object);
    let Some(op) = op else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_clock: <base64 JSON op>".into()],
        );
    };
    let page = flag_value(req, "page");
    match daemon.clock(&session, page.as_deref(), &op) {
        Ok(()) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

pub(super) fn handle_session_close(daemon: &Daemon, req: &Request) -> String {
    // `--all` / `--idle-for=<dur>` sweep the workspace; a bare id
    // closes one session, as it always has.
    let idle_for = match flag_value(req, "idle-for") {
        Some(raw) => match parse_duration(&raw) {
            Some(d) => Some(Some(d)),
            None => {
                return format_error(
                    ErrorCode::BadRequest,
                    vec![format!(
                        "vs_session_close: bad --idle-for {raw:?} (try 2h, 90m, 30s)"
                    )],
                )
            }
        },
        None => req.flags.contains_key("all").then_some(None),
    };
    if let Some(window) = idle_for {
        return match daemon.session_close_sweep(window) {
            Ok(closed) => {
                let mut body = String::new();
                for id in &closed {
                    body.push_str(id);
                    body.push('\n');
                }
                format!("{}{body}", ResponseHead::ok(StateToken::ZERO).encode())
            }
            Err(e) => format_daemon_error(&e),
        };
    }
    let Some(session_id) = req.args.first().cloned() else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_session_close: missing session id".into()],
        );
    };
    match daemon.session_close(&session_id) {
        Ok(SessionCloseResponse) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

/// `2h` / `90m` / `30s` / a bare number of seconds.
fn parse_duration(raw: &str) -> Option<std::time::Duration> {
    let raw = raw.trim();
    let (digits, mult) = match raw.as_bytes().last()? {
        b'h' => (&raw[..raw.len() - 1], 3600),
        b'm' => (&raw[..raw.len() - 1], 60),
        b's' => (&raw[..raw.len() - 1], 1),
        _ => (raw, 1),
    };
    let n: u64 = digits.trim().parse().ok()?;
    Some(std::time::Duration::from_secs(n * mult))
}

pub(super) fn handle_open(daemon: &Daemon, req: &Request) -> String {
    let session_id = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let Some(url) = req.args.first().cloned() else {
        return format_error(ErrorCode::BadRequest, vec!["vs_open: missing url".into()]);
    };
    match daemon.open(&session_id, &url) {
        Ok(OpenResponse {
            page_id,
            token,
            warnings,
        }) => {
            let mut head = ResponseHead::ok(token);
            head.warnings = warnings;
            let open_wire = format!("{}{page_id}\n", head.encode());

            // M5.5 PR2: `vs_open --view` composite. Append a fresh view
            // of the just-opened page. Page id is resolved
            // automatically from the open response — agents do not pass
            // it. View is never cached; idempotent open + fresh view.
            if req.flags.contains_key("view") {
                let view_req = Request::new("vs_view")
                    .arg(page_id.clone())
                    .flag_value("session", session_id.clone());
                let view_wire = super::page_ops::handle_view(daemon, &view_req);
                return format!("{open_wire}\n{view_wire}");
            }
            open_wire
        }
        Err(e) => format_daemon_error(&e),
    }
}

/// `vs_init_script <page> <source>`: a document-start script for every
/// later document in the page. Body is empty; the envelope carries the
/// page's current token.
pub(super) fn handle_init_script(daemon: &Daemon, req: &Request) -> String {
    let session_id = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let (Some(page_id), Some(source)) = (req.args.first(), req.args.get(1)) else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_init_script: usage <page> <source>".into()],
        );
    };
    match daemon.add_init_script(&session_id, page_id, source) {
        Ok(token) => ResponseHead::ok(token).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

pub(super) fn handle_goto(daemon: &Daemon, req: &Request) -> String {
    let session_id = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let Some(page_id) = req.args.first().cloned() else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_goto: missing page id".into()],
        );
    };
    let Some(url) = req.args.get(1).cloned() else {
        return format_error(ErrorCode::BadRequest, vec!["vs_goto: missing url".into()]);
    };
    // `--html=<base64>`: load that document under `url` instead of fetching it.
    let html = match req.flags.get("html").and_then(|v| v.as_deref()) {
        Some(b64) => {
            use base64::Engine as _;
            match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
                Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                Err(e) => {
                    return format_error(
                        ErrorCode::BadRequest,
                        vec![format!("vs_goto: --html is not base64: {e}")],
                    )
                }
            }
        }
        None => None,
    };
    match daemon.navigate(&session_id, &page_id, &url, html.as_deref()) {
        Ok(OpenResponse {
            page_id,
            token,
            warnings,
        }) => {
            let mut head = ResponseHead::ok(token);
            head.warnings = warnings;
            let goto_wire = format!("{}{page_id}\n", head.encode());
            // `--view` composite: append a fresh full view of the page
            // after navigating, same as `vs_open --view`.
            if req.flags.contains_key("view") {
                let view_req = Request::new("vs_view")
                    .arg(page_id.clone())
                    .flag_value("session", session_id.clone());
                let view_wire = super::page_ops::handle_view(daemon, &view_req);
                return format!("{goto_wire}\n{view_wire}");
            }
            goto_wire
        }
        Err(e) => format_daemon_error(&e),
    }
}

pub(super) fn handle_close(daemon: &Daemon, req: &Request) -> String {
    let session_id = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let Some(page_id) = req.args.first().cloned() else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_close: missing page id".into()],
        );
    };
    match daemon.close(&session_id, &page_id) {
        Ok(CloseResponse) => ResponseHead::ok(StateToken::ZERO).encode(),
        Err(e) => format_daemon_error(&e),
    }
}

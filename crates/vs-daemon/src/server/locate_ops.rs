//! `vs_engine <page> <body> [--frame URL]` and
//! `vs_locate <page> <request-json> [--frame URL] [--timeout MS]`.
//!
//! Both answer `result=<json>`: the engine's reply. These serve test
//! clients rather than agents, so the reply is JSON, as `vs_inspect
//! eval`'s is (docs/decisions/0009-locators-in-the-daemon.md).

use std::time::Duration;

use vs_protocol::{ErrorCode, Request, ResponseHead, StateToken};

use super::helpers::{flag_value, format_daemon_error, format_error, require_session};
use crate::daemon::Daemon;
use crate::locate::LocateRequest;
use crate::page_state::ViewForm;

/// `vs_locate`'s wait when the request sets no `--timeout`.
const DEFAULT_LOCATE_MS: u64 = 30_000;

fn reply(value: &serde_json::Value) -> String {
    format!(
        "{}result={value}\n",
        ResponseHead::ok(StateToken::ZERO).encode()
    )
}

fn page_and_arg<'a>(
    req: &'a Request,
    primitive: &str,
    what: &str,
) -> Result<(String, &'a str, String), String> {
    let session = require_session(req)?;
    let page = req
        .args
        .first()
        .ok_or(format!("{primitive}: missing page id"))?;
    let arg = req
        .args
        .get(1)
        .ok_or(format!("{primitive}: missing {what}"))?;
    Ok((session, page.as_str(), arg.clone()))
}

pub(super) fn handle_engine(daemon: &Daemon, req: &Request) -> String {
    let (session, page, body) = match page_and_arg(req, "vs_engine", "body") {
        Ok(x) => x,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let frame = flag_value(req, "frame");
    match daemon.engine_call(&session, page, frame.as_deref(), &body) {
        Ok(v) => reply(&v),
        Err(e) => format_daemon_error(&e),
    }
}

pub(super) fn handle_locate(daemon: &Daemon, req: &Request) -> String {
    let (session, page, text) = match page_and_arg(req, "vs_locate", "request") {
        Ok(x) => x,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let request = match LocateRequest::parse(&text) {
        Ok(r) => r,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let budget_ms = match flag_value(req, "timeout") {
        None => DEFAULT_LOCATE_MS,
        Some(s) => match s.trim_end_matches("ms").parse() {
            Ok(ms) => ms,
            Err(_) => {
                return format_error(
                    ErrorCode::BadRequest,
                    vec![format!("vs_locate: bad --timeout {s}")],
                )
            }
        },
    };
    let frame = flag_value(req, "frame");
    match daemon.locate(
        &session,
        page,
        frame.as_deref(),
        &request,
        Duration::from_millis(budget_ms),
    ) {
        Ok((v, None)) => reply(&v),
        // A click: the head carries its token, and the tree change
        // follows the result line, as a vs_click_at body does.
        Ok((v, Some((token, form)))) => {
            let change = match form {
                ViewForm::Full(tree) => tree.encode(),
                ViewForm::Delta(ops) => vs_protocol::delta::encode(&ops),
                ViewForm::NoChange => String::new(),
            };
            format!("{}result={v}\n{change}", ResponseHead::ok(token).encode())
        }
        Err(e) => format_daemon_error(&e),
    }
}

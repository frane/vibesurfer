//! `vs_aria <page> [--locate <request JSON>] [--expect <base64 template>] [--timeout=<ms>]`.
//! Body: `found 0|1`, `match 0|1` with a template, `text <base64>`.

use base64::Engine as _;
use vs_protocol::{ErrorCode, Request, ResponseHead, StateToken};

use super::helpers::{flag_value, format_daemon_error, format_error, require_session};
use crate::daemon::Daemon;

pub(super) fn handle_aria(daemon: &Daemon, req: &Request) -> String {
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return format_error(ErrorCode::BadRequest, vec![msg]),
    };
    let Some(page) = req.args.first() else {
        return format_error(
            ErrorCode::BadRequest,
            vec!["vs_aria: <page> [--locate <JSON>] [--expect <base64>]".into()],
        );
    };
    let scope = match flag_value(req, "locate").map(|j| crate::locate::LocateRequest::parse(&j)) {
        Some(Ok(r)) => Some(r),
        Some(Err(msg)) => {
            return format_error(ErrorCode::BadRequest, vec![format!("vs_aria: {msg}")])
        }
        None => None,
    };
    let template = match flag_value(req, "expect") {
        Some(b) => {
            let text = base64::engine::general_purpose::STANDARD
                .decode(b.trim())
                .ok()
                .and_then(|t| String::from_utf8(t).ok());
            match text.map(|t| crate::aria::parse_template(&t)) {
                Some(Ok(t)) => Some(t),
                Some(Err(msg)) => return format_error(ErrorCode::BadRequest, vec![msg]),
                None => {
                    return format_error(
                        ErrorCode::BadRequest,
                        vec!["vs_aria: --expect is base64 text".into()],
                    )
                }
            }
        }
        None => None,
    };
    let timeout = flag_value(req, "timeout")
        .and_then(|t| t.parse::<u64>().ok())
        .unwrap_or(0);
    match daemon.aria(
        &session,
        page,
        scope.as_ref(),
        template.as_deref(),
        std::time::Duration::from_millis(timeout),
    ) {
        Ok(r) => {
            let mut out = ResponseHead::ok(StateToken::ZERO).encode();
            out.push_str(if r.found { "found 1\n" } else { "found 0\n" });
            if let Some(m) = r.matched {
                out.push_str(if m { "match 1\n" } else { "match 0\n" });
            }
            out.push_str("text ");
            out.push_str(&base64::engine::general_purpose::STANDARD.encode(r.text));
            out.push('\n');
            out
        }
        Err(e) => format_daemon_error(&e),
    }
}

//! `GET /v1/tools` and `POST /v1/tools/{name}`: the MCP tools as plain
//! HTTP. Same names, same argument schemas, same command code as `vs
//! mcp`; the reply is the `-j` JSON shape (`{warnings, envelope,
//! body}`). The session comes from a `session` argument or a
//! `Vs-Session` header; open one with `vs_session_open` first.

use std::sync::Arc;
use std::time::Duration;

use hyper::StatusCode;
use serde_json::{json, Value};
use vs_daemon::remote::{Caller, Delivery};
use vs_daemon::Daemon;

use super::{blocking, error, json_resp, respond, Resp, REQUEST_TIME};
use crate::client::{with_direct, Direct};
use crate::commands::Command;

/// The direct transport for `principal`: every wire request goes
/// through the daemon's remote gate. Files are named by path so the
/// command code (which may read a capture back) finds them; doors that
/// reply to a client turn the paths into names ([`names_for_client`]).
pub(super) fn direct(daemon: &Daemon, principal: &str) -> Direct {
    let daemon = daemon.clone();
    let caller = Caller::new(principal, Delivery::Path);
    Arc::new(move |req| daemon.dispatch_remote(&caller, req))
}

/// Replace session-directory paths in `text` with the bare file names
/// the files endpoint serves.
pub(super) fn names_for_client(daemon: &Daemon, principal: &str, text: &str) -> String {
    let Some(root) = daemon.remote_config().map(|c| c.files_root.join(principal)) else {
        return text.to_string();
    };
    let prefix = format!("{}{}", root.display(), std::path::MAIN_SEPARATOR);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&prefix) {
        out.push_str(&rest[..i]);
        let after = &rest[i + prefix.len()..];
        // Skip `<session>/`, keep the name.
        match after.find(std::path::MAIN_SEPARATOR) {
            Some(j) => rest = &after[j + 1..],
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn list() -> Resp {
    let tools: Vec<Value> = crate::mcp::schema::list(false)
        .into_iter()
        .filter(|t| t["name"].as_str().is_some_and(offered))
        .collect();
    json_resp(StatusCode::OK, &json!({ "tools": tools }))
}

/// Tools that make sense over the network. The gate refuses the rest
/// anyway; leaving them out of the list saves a client the try.
pub(super) fn offered(name: &str) -> bool {
    !matches!(
        name,
        "vs_auth"
            | "vs_watch"
            | "vs_prompt_input"
            | "vs_prompt_form"
            | "vs_prompt_confirm"
            | "vs_prompt_scan"
            | "vs_pending"
            | "vs_live_frame"
    ) && !name.starts_with("vs_prompt")
}

pub(super) async fn call(
    daemon: Daemon,
    principal: &str,
    name: &str,
    mut args: Value,
    header_session: Option<String>,
) -> Resp {
    if !offered(name) {
        return error(
            StatusCode::NOT_FOUND,
            &format!("tool {name} is not offered over the network"),
        );
    }
    let session = args
        .as_object_mut()
        .and_then(|o| o.remove("session"))
        .and_then(|v| v.as_str().map(str::to_string))
        .or(header_session);
    let (mut cli, _opts) = match crate::mcp::tools::build_cli(name, &args) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    if cli.command.needs_session()
        && session.is_none()
        && !matches!(cli.command, Command::SessionOpen { .. })
    {
        return error(
            StatusCode::BAD_REQUEST,
            "pass session (a `session` argument or a Vs-Session header); open one with vs_session_open",
        );
    }
    cli.session = session;
    let direct = direct(&daemon, principal);
    let ran = blocking(REQUEST_TIME + Duration::from_secs(5), move || {
        with_direct(direct, || crate::commands::run(&cli))
    })
    .await;
    match ran {
        Ok(Ok(resp)) => {
            let text = crate::commands::render(&resp, true);
            let text = names_for_client(&daemon, principal, &text);
            respond(StatusCode::OK, "application/json", text)
        }
        Ok(Err(e)) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
        Err(r) => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offered_tools() {
        assert!(offered("vs_open"));
        assert!(offered("vs_capture"));
        for no in [
            "vs_auth",
            "vs_watch",
            "vs_prompt_form",
            "vs_prompt_x",
            "vs_live_frame",
        ] {
            assert!(!offered(no), "{no}");
        }
    }
}

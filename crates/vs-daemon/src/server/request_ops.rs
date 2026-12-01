//! `vs_request fetch <base64 JSON>` and `vs_request jar <name> list|set|clear|drop`.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::Value;
use vs_protocol::{ErrorCode, Request, ResponseHead, StateToken};

use super::helpers::{flag_value, format_daemon_error, format_error, require_session};
use crate::daemon::request::{ApiRequest, Jar, JarOp};
use crate::daemon::Daemon;

/// Redirects followed unless the request says otherwise, as Playwright.
const MAX_REDIRECTS: u32 = 20;

fn bad(msg: impl Into<String>) -> String {
    format_error(ErrorCode::BadRequest, vec![msg.into()])
}

/// `{method, url, headers: {name: value} | [[name, value]], body: <base64>, maxRedirects, ignoreHttpsErrors}`.
fn parse(raw: &str) -> Result<ApiRequest, String> {
    let bytes = B64
        .decode(raw.trim())
        .map_err(|e| format!("vs_request: bad base64: {e}"))?;
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("vs_request: bad JSON: {e}"))?;
    let url = v
        .get("url")
        .and_then(Value::as_str)
        .ok_or("vs_request: url is required")?
        .to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "vs_request: {url}: an absolute http(s) URL is required"
        ));
    }
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let headers = match v.get("headers") {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), text(p.get(1)?))))
            .collect(),
        _ => Vec::new(),
    };
    let body = match v.get("body").and_then(Value::as_str) {
        Some(b) => B64
            .decode(b)
            .map_err(|e| format!("vs_request: bad body base64: {e}"))?,
        None => Vec::new(),
    };
    Ok(ApiRequest {
        method: v
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_ascii_uppercase(),
        url,
        headers,
        body,
        max_redirects: v
            .get("maxRedirects")
            .and_then(Value::as_u64)
            .map_or(MAX_REDIRECTS, |n| u32::try_from(n).unwrap_or(MAX_REDIRECTS)),
        ignore_https_errors: v
            .get("ignoreHttpsErrors")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

pub(super) fn handle_request(daemon: &Daemon, req: &Request) -> String {
    match req.args.first().map(String::as_str) {
        Some("fetch") => fetch(daemon, req),
        Some("jar") => jar(daemon, req),
        _ => bad("vs_request: fetch <base64 JSON> | jar <name> list|set|clear|drop"),
    }
}

fn fetch(daemon: &Daemon, req: &Request) -> String {
    let session = match require_session(req) {
        Ok(s) => s,
        Err(msg) => return bad(msg),
    };
    let api = match req
        .args
        .get(1)
        .ok_or_else(|| "vs_request fetch: missing request".to_string())
        .and_then(|r| parse(r))
    {
        Ok(a) => a,
        Err(msg) => return bad(msg),
    };
    let jar = match (flag_value(req, "page"), flag_value(req, "jar")) {
        (Some(p), _) => Jar::Page(p),
        (None, Some(j)) => Jar::Named(j),
        (None, None) => Jar::None,
    };
    match daemon.api_request(&session, &jar, &api) {
        Ok(r) => {
            use std::fmt::Write as _;
            let mut out = ResponseHead::ok(StateToken::ZERO).encode();
            let _ = writeln!(out, "res 0 {} {} {}", r.status, r.url, r.reason);
            for (k, v) in &r.headers {
                let _ = writeln!(out, "h {k}: {}", v.replace(['\r', '\n'], " "));
            }
            let _ = writeln!(out, "body {}", B64.encode(&r.body));
            out
        }
        Err(e) => format_daemon_error(&e),
    }
}

fn jar(daemon: &Daemon, req: &Request) -> String {
    let (Some(name), Some(op)) = (req.args.get(1), req.args.get(2)) else {
        return bad("vs_request jar <name> list|set <base64 JSON>|clear|drop");
    };
    let op = match op.as_str() {
        "list" => JarOp::List,
        "clear" => JarOp::Clear,
        "drop" => JarOp::Drop,
        "set" => {
            let parsed = req
                .args
                .get(3)
                .and_then(|b| B64.decode(b.trim()).ok())
                .and_then(|b| serde_json::from_slice::<Vec<vs_engine_webkit::CookieData>>(&b).ok());
            match parsed {
                Some(list) => JarOp::Set(list),
                None => return bad("vs_request jar set: <base64 JSON cookie list>"),
            }
        }
        other => {
            return bad(format!(
                "vs_request jar: unknown {other:?} (list|set|clear|drop)"
            ))
        }
    };
    let jar = daemon.api_jar(name, op);
    format!(
        "{}{}\n",
        ResponseHead::ok(StateToken::ZERO).encode(),
        serde_json::to_string(&jar).unwrap_or_else(|_| "[]".into())
    )
}

//! `POST /v1/render`: a URL in; HTML, text, tree and a screenshot out.
//!
//! ```json
//! {"url": "https://example.com", "wait": "load|idle|stable|text:<t>",
//!  "timeout_ms": 30000, "viewport": {"w": 1280, "h": 800},
//!  "want": ["html", "text", "tree", "png"], "full_page": false}
//! ```
//!
//! It runs the ordinary primitives through the remote gate, in a
//! session of its own that is closed in every outcome. The reply:
//! `{status, final_url, title, html?, text?, tree?, png?, warnings,
//! truncated?, elapsed_ms}`. A bot challenge the page shows is a
//! warning (`captcha_visible`), as in every other reply.

use std::time::{Duration, Instant};

use base64::Engine as _;
use hyper::StatusCode;
use serde_json::{json, Value};
use vs_daemon::remote::{Caller, Delivery};
use vs_daemon::Daemon;
use vs_protocol::{Envelope, Request};

use super::{blocking, error, json_resp, Resp};
use crate::client::{parse_wire, Response};

/// HTML or text longer than this is cut, and the reply says so.
const MAX_TEXT: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 60_000;

struct Spec {
    url: String,
    wait: String,
    timeout_ms: u64,
    viewport: Option<(u32, u32)>,
    want: Vec<String>,
    full_page: bool,
}

fn spec(v: &Value) -> Result<Spec, String> {
    let url = v
        .get("url")
        .and_then(Value::as_str)
        .ok_or("url is required")?
        .to_string();
    let wait = v
        .get("wait")
        .and_then(Value::as_str)
        .unwrap_or("load")
        .to_string();
    if !(matches!(wait.as_str(), "load" | "idle" | "stable") || wait.starts_with("text:")) {
        return Err(format!("wait {wait:?}: load, idle, stable or text:<text>"));
    }
    let timeout_ms = v
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1, MAX_TIMEOUT_MS);
    let viewport = match v.get("viewport") {
        None | Some(Value::Null) => None,
        Some(vp) => {
            let dim = |k: &str| {
                vp.get(k)
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| (1..=10_000).contains(n))
            };
            Some((
                dim("w").ok_or("viewport.w: 1..10000")?,
                dim("h").ok_or("viewport.h: 1..10000")?,
            ))
        }
    };
    let wanted: Vec<String> = match v.get("want") {
        None | Some(Value::Null) => vec!["html".into()],
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_string).ok_or("want: strings"))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("want: an array of html, text, tree, png".into()),
    };
    if let Some(w) = wanted
        .iter()
        .find(|w| !matches!(w.as_str(), "html" | "text" | "tree" | "png"))
    {
        return Err(format!("want {w:?}: html, text, tree or png"));
    }
    Ok(Spec {
        url,
        wait,
        timeout_ms,
        viewport,
        want: wanted,
        full_page: v.get("full_page").and_then(Value::as_bool).unwrap_or(false),
    })
}

pub(super) async fn handle(daemon: Daemon, principal: &str, body: Value) -> Resp {
    let spec = match spec(&body) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e),
    };
    // Room for the open, the wait and the reads after them.
    let limit = Duration::from_millis(spec.timeout_ms * 2 + 15_000);
    let caller = Caller::new(principal, Delivery::Path);
    match blocking(limit, move || render(&daemon, &caller, &spec)).await {
        Ok(Ok(v)) => json_resp(StatusCode::OK, &v),
        Ok(Err((status, v))) => json_resp(status, &v),
        Err(r) => r,
    }
}

/// One primitive through the gate. Its warnings join `warnings`.
fn call(
    d: &Daemon,
    c: &Caller,
    req: &Request,
    warnings: &mut Vec<Value>,
) -> Result<Response, Value> {
    let resp = parse_wire(&d.dispatch_remote(c, req)).map_err(|e| json!(e.to_string()))?;
    for w in &resp.warnings {
        warnings.push(json!({ "code": w.code.to_string(), "args": w.args }));
    }
    match &resp.envelope {
        Envelope::Success(_) => Ok(resp),
        Envelope::Error { code, args } => Err(json!({ "code": code.to_string(), "args": args })),
    }
}

/// The value of a `vs_inspect eval` of `JSON.stringify(expr)`: the
/// `result=` line holds the JSON text as a string (JSON-quoted only
/// when it has a line break, which `JSON.stringify` never emits).
fn eval_string(resp: &Response) -> Option<String> {
    let raw = resp.body.iter().find_map(|l| l.strip_prefix("result="))?;
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::String(s) => Some(s),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn cut(s: String, truncated: &mut bool) -> String {
    if s.len() <= MAX_TEXT {
        return s;
    }
    *truncated = true;
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

type Failure = (StatusCode, Value);

fn render(d: &Daemon, c: &Caller, s: &Spec) -> Result<Value, Failure> {
    let started = Instant::now();
    let mut warnings: Vec<Value> = Vec::new();
    let open = call(d, c, &Request::new("vs_session_open"), &mut warnings).map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "could not open a session", "detail": e }),
        )
    })?;
    let session = open.body.first().cloned().unwrap_or_default();
    let result = render_in(d, c, s, &session, &mut warnings);
    let _ = call(
        d,
        c,
        &Request::new("vs_session_close").arg(&session),
        &mut Vec::new(),
    );
    let mut v = result?;
    v["warnings"] = Value::Array(warnings);
    v["elapsed_ms"] = json!(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    Ok(v)
}

#[allow(clippy::too_many_lines)]
fn render_in(
    d: &Daemon,
    c: &Caller,
    s: &Spec,
    session: &str,
    warnings: &mut Vec<Value>,
) -> Result<Value, Failure> {
    let fail = |stage: &str, e: Value, w: &Vec<Value>| -> Failure {
        (
            StatusCode::BAD_GATEWAY,
            json!({ "error": format!("{stage} failed"), "detail": e, "warnings": w }),
        )
    };
    let timeout = s.timeout_ms.to_string();
    let open_url = if s.viewport.is_some() {
        "about:blank"
    } else {
        s.url.as_str()
    };
    let opened = call(
        d,
        c,
        &Request::new("vs_open")
            .arg(open_url)
            .flag_value("session", session),
        warnings,
    )
    .map_err(|e| fail("open", e, warnings))?;
    let page = opened
        .body
        .first()
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_default()
        .to_string();
    let on_page = |r: Request| r.flag_value("session", session);
    if let Some((w, h)) = s.viewport {
        call(
            d,
            c,
            &on_page(
                Request::new("vs_viewport")
                    .arg(&page)
                    .arg(format!("{w}x{h}")),
            ),
            warnings,
        )
        .map_err(|e| fail("viewport", e, warnings))?;
        call(
            d,
            c,
            &on_page(Request::new("vs_goto").arg(&page).arg(&s.url)),
            warnings,
        )
        .map_err(|e| fail("open", e, warnings))?;
    }
    let wait = match s.wait.as_str() {
        "idle" => Some(Request::new("vs_wait").arg(&page).arg("net-idle")),
        "stable" => Some(Request::new("vs_wait").arg(&page).arg("stable")),
        w => w
            .strip_prefix("text:")
            .map(|t| Request::new("vs_wait").arg(&page).arg("text").arg(t)),
    };
    if let Some(w) = wait {
        call(d, c, &on_page(w.flag_value("timeout", &timeout)), warnings)
            .map_err(|e| fail("wait", e, warnings))?;
    }

    let mut out = json!({});
    if let Ok(r) = call(
        d,
        c,
        &on_page(Request::new("vs_inspect").arg("response").arg(&page)),
        warnings,
    ) {
        for line in &r.body {
            if let Some(v) = line.strip_prefix("status=") {
                out["status"] = v.parse::<u16>().map_or(Value::Null, |n| json!(n));
            } else if let Some(v) = line.strip_prefix("url=") {
                out["final_url"] = json!(v);
            }
        }
    }
    let eval = |expr: &str, warnings: &mut Vec<Value>| -> Option<String> {
        call(
            d,
            c,
            &on_page(
                Request::new("vs_inspect")
                    .arg("eval")
                    .arg(&page)
                    // One JSON line whatever the value holds.
                    .arg(format!("JSON.stringify({expr}) ?? \"null\""))
                    .flag("full"),
            ),
            warnings,
        )
        .ok()
        .and_then(|r| eval_string(&r))
    };
    out["title"] = eval("document.title", warnings).map_or(Value::Null, Value::String);
    if out.get("final_url").is_none() {
        out["final_url"] = eval("location.href", warnings).map_or(Value::Null, Value::String);
    }
    let mut truncated = false;
    for want in &s.want {
        match want.as_str() {
            "html" => {
                let html = eval("document.documentElement.outerHTML", warnings).unwrap_or_default();
                out["html"] = json!(cut(html, &mut truncated));
            }
            "text" => {
                let text = eval("document.body ? document.body.innerText : ''", warnings)
                    .unwrap_or_default();
                out["text"] = json!(cut(text, &mut truncated));
            }
            "tree" => {
                let r = call(d, c, &on_page(Request::new("vs_view").arg(&page)), warnings)
                    .map_err(|e| fail("view", e, warnings))?;
                out["tree"] = json!(r.body.join("\n"));
            }
            "png" => {
                let mut req = Request::new("vs_capture").arg(&page);
                if s.full_page {
                    req = req.flag("full-page");
                }
                let r = call(d, c, &on_page(req), warnings)
                    .map_err(|e| fail("capture", e, warnings))?;
                let path = r.body.first().cloned().unwrap_or_default();
                let bytes = std::fs::read(&path)
                    .map_err(|e| fail("capture", json!(e.to_string()), warnings))?;
                out["png"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
            }
            _ => {}
        }
    }
    if truncated {
        out["truncated"] = json!(true);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_defaults_and_errors() {
        let s = spec(&json!({"url": "https://a"})).unwrap();
        assert_eq!(s.wait, "load");
        assert_eq!(s.want, vec!["html"]);
        assert_eq!(s.timeout_ms, DEFAULT_TIMEOUT_MS);
        let s = spec(&json!({"url": "https://a", "timeout_ms": 999_999})).unwrap();
        assert_eq!(s.timeout_ms, MAX_TIMEOUT_MS);
        assert!(spec(&json!({})).is_err());
        assert!(spec(&json!({"url": "x", "wait": "forever"})).is_err());
        assert!(spec(&json!({"url": "x", "want": ["pdf"]})).is_err());
        assert!(spec(&json!({"url": "x", "viewport": {"w": 0, "h": 5}})).is_err());
        let s = spec(&json!({"url": "x", "viewport": {"w": 800, "h": 600}, "wait": "text:Hi"}))
            .unwrap();
        assert_eq!(s.viewport, Some((800, 600)));
    }

    #[test]
    fn eval_values() {
        let r = |body: &str| Response {
            warnings: vec![],
            envelope: Envelope::Success(vs_protocol::StateToken::ZERO),
            body: vec![body.to_string()],
        };
        assert_eq!(eval_string(&r("result=\"a\\nb\"")).as_deref(), Some("a\nb"));
        assert_eq!(eval_string(&r("result=null")), None);
        assert_eq!(eval_string(&r("result=3")).as_deref(), Some("3"));
    }
}

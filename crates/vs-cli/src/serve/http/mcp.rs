//! `POST /mcp`: MCP over streamable HTTP.
//!
//! The same tools as `vs mcp` on stdio, run through the same command
//! code, with the daemon's remote gate as transport. Replies are plain
//! JSON (no server-sent events: every call is request and response).
//!
//! `initialize` starts an MCP session and returns its id in the
//! `Mcp-Session-Id` header; later requests carry it. An MCP session
//! belongs to the token that started it, and binds one vibesurfer
//! session, opened on the first tool call that needs one. `DELETE /mcp`
//! ends both. The live panel and action thumbnails are left out: both
//! read frames through `vs_frame`, a local-only primitive.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper::body::Incoming;
use hyper::header::HeaderValue;
use hyper::{Method, Request, StatusCode};
use serde_json::{json, Value};
use vs_daemon::remote::{Caller, Delivery};
use vs_daemon::Daemon;

use super::tools::{direct, names_for_client, offered};
use super::{blocking, error, json_resp, read_json, respond, Ctx, Resp, REQUEST_TIME};
use crate::client::with_direct;
use crate::commands::Command;

const SESSION_HEADER: &str = "mcp-session-id";
/// MCP sessions one token may hold.
const MAX_PER_PRINCIPAL: usize = 32;
/// An MCP session unused this long is dropped, its vibesurfer session
/// closed.
const IDLE: Duration = Duration::from_secs(3600);
/// Protocol revisions with the streamable HTTP transport, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

struct McpSession {
    principal: String,
    vs_session: Option<String>,
    last_used: Instant,
}

#[derive(Default)]
pub(super) struct Sessions {
    map: Mutex<HashMap<String, McpSession>>,
}

fn new_id() -> String {
    use ring::rand::SecureRandom as _;
    use std::fmt::Write as _;
    let mut b = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut b)
        .expect("system random");
    b.iter().fold(String::with_capacity(32), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// No MCP session by that id for this caller.
struct NoSession;

/// What a tool call does to the MCP session's vibesurfer session.
enum Rebind {
    Keep,
    To(String),
    Clear,
}

impl Sessions {
    fn create(&self, principal: &str) -> Option<String> {
        let mut m = self.map.lock().expect("poisoned");
        if m.values().filter(|s| s.principal == principal).count() >= MAX_PER_PRINCIPAL {
            return None;
        }
        let id = new_id();
        m.insert(
            id.clone(),
            McpSession {
                principal: principal.to_string(),
                vs_session: None,
                last_used: Instant::now(),
            },
        );
        Some(id)
    }

    /// The bound vibesurfer session of MCP session `id`, if `principal`
    /// owns that MCP session.
    fn touch(&self, id: &str, principal: &str) -> Result<Option<String>, NoSession> {
        let mut m = self.map.lock().expect("poisoned");
        let s = m
            .get_mut(id)
            .filter(|s| s.principal == principal)
            .ok_or(NoSession)?;
        s.last_used = Instant::now();
        Ok(s.vs_session.clone())
    }

    fn bind(&self, id: &str, vs_session: Option<String>) {
        if let Some(s) = self.map.lock().expect("poisoned").get_mut(id) {
            s.vs_session = vs_session;
        }
    }

    fn remove(&self, id: &str, principal: &str) -> Result<Option<String>, NoSession> {
        let mut m = self.map.lock().expect("poisoned");
        if m.get(id).is_some_and(|s| s.principal == principal) {
            return m.remove(id).map(|s| s.vs_session).ok_or(NoSession);
        }
        Err(NoSession)
    }

    /// Drop idle MCP sessions and close their vibesurfer sessions.
    pub(super) fn sweep(&self, daemon: &Daemon) {
        let gone: Vec<McpSession> = {
            let mut m = self.map.lock().expect("poisoned");
            let ids: Vec<String> = m
                .iter()
                .filter(|(_, s)| s.last_used.elapsed() > IDLE)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| m.remove(&id)).collect()
        };
        for s in gone {
            if let Some(vs) = s.vs_session {
                close_vs(daemon, &s.principal, &vs);
            }
        }
    }
}

fn close_vs(daemon: &Daemon, principal: &str, vs_session: &str) {
    let req = vs_protocol::Request::new("vs_session_close").arg(vs_session);
    let _ = daemon.dispatch_remote(&Caller::new(principal, Delivery::Name), &req);
}

fn session_header(req: &Request<Incoming>) -> Option<String> {
    req.headers()
        .get(SESSION_HEADER)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
}

pub(super) async fn handle(ctx: &Arc<Ctx>, principal: &str, req: Request<Incoming>) -> Resp {
    match *req.method() {
        Method::POST => {}
        Method::DELETE => {
            let Some(id) = session_header(&req) else {
                return error(StatusCode::BAD_REQUEST, "missing Mcp-Session-Id");
            };
            return match ctx.mcp.remove(&id, principal) {
                Ok(vs) => {
                    if let Some(vs) = vs {
                        let (d, p) = (ctx.daemon.clone(), principal.to_string());
                        let _ = blocking(REQUEST_TIME, move || close_vs(&d, &p, &vs)).await;
                    }
                    respond(StatusCode::NO_CONTENT, "text/plain", "")
                }
                Err(NoSession) => error(StatusCode::NOT_FOUND, "no such MCP session"),
            };
        }
        _ => {
            let mut r = error(StatusCode::METHOD_NOT_ALLOWED, "POST or DELETE");
            r.headers_mut()
                .insert("allow", HeaderValue::from_static("POST, DELETE"));
            return r;
        }
    }
    let header = session_header(&req);
    let body = match read_json(req.into_body()).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let messages: Vec<Value> = match body {
        Value::Array(a) => a,
        v => vec![v],
    };
    let initializing = messages
        .iter()
        .any(|m| m.get("method").and_then(Value::as_str) == Some("initialize"));
    let session_id = if initializing {
        match ctx.mcp.create(principal) {
            Some(id) => id,
            None => {
                return error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many MCP sessions for this token",
                )
            }
        }
    } else {
        let Some(id) = header else {
            return error(
                StatusCode::BAD_REQUEST,
                "missing Mcp-Session-Id; send initialize first",
            );
        };
        if ctx.mcp.touch(&id, principal).is_err() {
            return error(
                StatusCode::NOT_FOUND,
                "no such MCP session; initialize again",
            );
        }
        id
    };
    let mut replies = Vec::new();
    for m in &messages {
        if let Some(r) = message(ctx, principal, &session_id, m).await {
            replies.push(r);
        }
    }
    let mut resp = if replies.is_empty() {
        respond(StatusCode::ACCEPTED, "text/plain", "")
    } else if replies.len() == 1 && messages.len() == 1 {
        json_resp(StatusCode::OK, &replies.remove(0))
    } else {
        json_resp(StatusCode::OK, &Value::Array(replies))
    };
    if let Ok(v) = HeaderValue::from_str(&session_id) {
        resp.headers_mut().insert(SESSION_HEADER, v);
    }
    resp
}

/// Answer one JSON-RPC message; `None` for notifications and responses.
async fn message(ctx: &Arc<Ctx>, principal: &str, session_id: &str, m: &Value) -> Option<Value> {
    let id = m.get("id").cloned()?;
    let method = m.get("method").and_then(Value::as_str).unwrap_or("");
    let params = m.get("params").cloned().unwrap_or(Value::Null);
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| VERSIONS.contains(v))
                .unwrap_or(VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "vibesurfer", "version": vs_daemon::version() },
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": crate::mcp::schema::list(false)
                .into_iter()
                .filter(|t| t["name"].as_str().is_some_and(offered))
                .collect::<Vec<_>>(),
        })),
        "tools/call" => Ok(tool_call(ctx, principal, session_id, &params).await),
        "resources/list" => Ok(json!({ "resources": [] })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
        other => Err((-32601, format!("method not found: {other}"))),
    };
    Some(match result {
        Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn tool_error(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

async fn tool_call(ctx: &Arc<Ctx>, principal: &str, session_id: &str, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("missing tool name");
    };
    if !offered(name) {
        return tool_error(&format!("{name} is not offered over the network"));
    }
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let (cli, _opts) = match crate::mcp::tools::build_cli(name, &args) {
        Ok(v) => v,
        Err(e) => return tool_error(&e.to_string()),
    };
    let (daemon, principal_s, sid) = (
        ctx.daemon.clone(),
        principal.to_string(),
        session_id.to_string(),
    );
    let sessions = &ctx.mcp;
    let bound = sessions.touch(&sid, &principal_s).ok().flatten();
    let ran = blocking(REQUEST_TIME + Duration::from_secs(5), move || {
        run_tool(&daemon, &principal_s, cli, bound)
    })
    .await;
    let (text, failed, bind) = match ran {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return tool_error(&format!("{e:#}")),
        Err(_) => return tool_error("the call took too long"),
    };
    match bind {
        Rebind::Keep => {}
        Rebind::To(s) => sessions.bind(&sid, Some(s)),
        Rebind::Clear => sessions.bind(&sid, None),
    }
    let text = names_for_client(&ctx.daemon, principal, &text);
    json!({
        "content": crate::mcp::content::shape(&text, None),
        "isError": failed,
    })
}

/// Run one tool with the MCP session's vibesurfer session, opening one
/// when the command needs it. Returns the reply text, whether it is a
/// failure, and what becomes of the binding.
fn run_tool(
    daemon: &Daemon,
    principal: &str,
    mut cli: crate::commands::Cli,
    bound: Option<String>,
) -> anyhow::Result<(String, bool, Rebind)> {
    let opening = matches!(cli.command, Command::SessionOpen { .. });
    let closing = matches!(cli.command, Command::SessionClose { .. });
    let mut bind = Rebind::Keep;
    let open = || -> anyhow::Result<String> {
        let reply = daemon.dispatch_remote(
            &Caller::new(principal, Delivery::Name),
            &vs_protocol::Request::new("vs_session_open"),
        );
        let resp = crate::client::parse_wire(&reply)?;
        match resp.envelope {
            vs_protocol::Envelope::Success(_) => resp
                .body
                .first()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("session open: no id")),
            vs_protocol::Envelope::Error { code, args } => {
                anyhow::bail!("session open: {code} {}", args.join(" "))
            }
        }
    };
    let mut session = bound;
    if !opening && cli.command.needs_session() && session.is_none() {
        let s = open()?;
        bind = Rebind::To(s.clone());
        session = Some(s);
    }
    cli.session.clone_from(&session);
    let go = |cli: &crate::commands::Cli| {
        with_direct(direct(daemon, principal), || crate::commands::run(cli))
    };
    let mut resp = go(&cli)?;
    // The bound session was closed meanwhile (lifetime, reaper): open a
    // fresh one and try once more.
    if let (Some(s), vs_protocol::Envelope::Error { code, args }) = (&session, &resp.envelope) {
        let gone = *code == vs_protocol::ErrorCode::NotFound
            && args.iter().any(|a| a == &format!("session={s}"));
        if gone && !opening && !closing {
            let fresh = open()?;
            bind = Rebind::To(fresh.clone());
            cli.session = Some(fresh);
            resp = go(&cli)?;
        }
    }
    let ok = matches!(resp.envelope, vs_protocol::Envelope::Success(_));
    if opening && ok {
        if let Some(old) = session.take() {
            close_vs(daemon, principal, &old);
        }
        bind = resp.body.first().cloned().map_or(Rebind::Clear, Rebind::To);
    }
    if closing && ok {
        bind = Rebind::Clear;
    }
    let text = crate::commands::render(&resp, false);
    Ok((text, !ok, bind))
}

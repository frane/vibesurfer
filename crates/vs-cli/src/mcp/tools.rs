#![allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
//! Turning an MCP `tools/call` into a `crate::commands::Cli`, so a call
//! dispatches through the same code path as the CLI binary. No parallel
//! engine logic. The schemas live in [`super::schema`].

use anyhow::{anyhow, Context as _, Result};
use serde_json::Value;

use crate::commands::{Cli, Command};

/// Per-call presentation options that ride alongside the `Cli`.
#[derive(Debug, Default)]
pub struct CallOpts {
    /// Attach a screenshot image block after the call. Set by the
    /// `capture` arg on vs_act / vs_open, or forced by `VS_THUMBS=1`.
    pub thumb: bool,
    /// Page to screenshot. `None` for vs_open — the page id is only
    /// known from the response body.
    pub thumb_page: Option<String>,
}

/// Map a call to a listed (merged) tool onto the per-command tool name
/// and arguments it stands for. Those per-command names are what
/// vibesurfer listed before the merge; `tools/call` still accepts them,
/// unlisted, so existing agents and saved permissions keep working.
pub fn canonical(name: &str, args: &Value) -> Result<(String, Value)> {
    let op = opt_str(args, "op").unwrap_or_default();
    let has = |k: &str| args.get(k).is_some_and(|v| !v.is_null());
    let bad = |tool: &str| anyhow!("{tool}: unknown op `{op}`");
    let mut a = args.clone();
    let legacy = match name {
        "vs_session" => match op.as_str() {
            "" | "open" => "vs_session_open",
            "close" => "vs_session_close",
            _ => return Err(bad(name)),
        },
        "vs_open" if has("page") => "vs_goto",
        "vs_view" if has("schema") => "vs_extract",
        "vs_view" if has("ref") => "vs_read",
        "vs_auth" if opt_str(args, "sub").as_deref() == Some("cookies") => {
            let rest: Vec<Value> = args
                .get("rest")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            a["page"] = rest.first().cloned().unwrap_or(Value::Null);
            a["op"] = rest.get(1).cloned().unwrap_or(Value::Null);
            a["json"] = rest.get(2).cloned().unwrap_or(Value::Null);
            "vs_cookies"
        }
        "vs_pointer" => match op.as_str() {
            "move" => "vs_move_to",
            "click" => "vs_click_at",
            "hover" => "vs_hover_at",
            "wheel" => "vs_wheel",
            "drop" => "vs_drop",
            "down" => "vs_mouse_down",
            "up" => "vs_mouse_up",
            "drag" => {
                a["x1"] = args.get("x").cloned().unwrap_or(Value::Null);
                a["y1"] = args.get("y").cloned().unwrap_or(Value::Null);
                "vs_drag"
            }
            "" => return Err(anyhow!("vs_pointer: missing op")),
            _ => return Err(bad(name)),
        },
        "vs_prompt" => match op.as_str() {
            "form" => "vs_prompt_form",
            "wait" => "vs_prompt_form_wait",
            "input" => "vs_prompt_input",
            "confirm" => "vs_prompt_confirm",
            "pending_url" => "vs_pending_url",
            "" => return Err(anyhow!("vs_prompt: missing op")),
            _ => return Err(bad(name)),
        },
        "vs_record" => match op.as_str() {
            "start" => "vs_record_start",
            "stop" => "vs_record_stop",
            "" => return Err(anyhow!("vs_record: missing op")),
            _ => return Err(bad(name)),
        },
        "vs_inspect" if opt_str(args, "kind").as_deref() == Some("init-script") => {
            a["source"] = args
                .get("args")
                .and_then(|v| v.get(0))
                .cloned()
                .unwrap_or(Value::Null);
            "vs_init_script"
        }
        "vs_viewport" if has("refs") => "vs_layout",
        "vs_mark" if has("target") => "vs_annotate",
        "vs_status" => match op.as_str() {
            "" | "status" => "vs_status",
            "log" => "vs_log",
            "skill" => {
                a["sub"] = Value::from(if has("name") { "show" } else { "list" });
                "vs_skill"
            }
            _ => return Err(bad(name)),
        },
        other => other,
    };
    Ok((legacy.to_string(), a))
}

/// Build a `crate::commands::Cli` from an MCP tool call. Returns an
/// error if the arguments don't match what the primitive needs.
pub fn build_cli(name: &str, args: &Value) -> Result<(Cli, CallOpts)> {
    let (name, args) = canonical(name, args)?;
    let (name, args) = (name.as_str(), &args);
    let thumbs_env = std::env::var("VS_THUMBS").is_ok_and(|v| v == "1");
    let mut opts = CallOpts::default();
    if matches!(name, "vs_act" | "vs_open" | "vs_goto") {
        opts.thumb = opt_bool(args, "capture").unwrap_or(thumbs_env);
        opts.thumb_page = opt_str(args, "page");
    }
    let cmd = match name {
        "vs_session_open" => Command::SessionOpen {
            policy: opt_str(args, "policy"),
            isolated: opt_bool(args, "isolated").unwrap_or(false),
            intercept: opt_bool(args, "intercept").unwrap_or(false),
            popups: opt_bool(args, "popups").unwrap_or(false),
            ignore_https_errors: opt_bool(args, "ignore_https_errors").unwrap_or(false),
            events: opt_bool(args, "events").unwrap_or(false),
            lean: opt_bool(args, "lean").unwrap_or(false),
        },
        "vs_session_close" => Command::SessionClose {
            all: opt_bool(args, "all").unwrap_or(false),
            idle_for: opt_str(args, "idle_for"),
        },
        "vs_open" => Command::Open {
            url: req_str(args, "url")?,
        },
        "vs_goto" => Command::Goto {
            page: req_str(args, "page")?,
            url: req_str(args, "url")?,
            html: None,
        },
        "vs_close" => Command::Close {
            page: req_str(args, "page")?,
        },
        "vs_view" => Command::View {
            page: req_str(args, "page")?,
            full: opt_bool(args, "full").unwrap_or(false),
        },
        "vs_read" => Command::Read {
            page: req_str(args, "page")?,
            r: req_u32(args, "ref")?,
        },
        "vs_act" => Command::Act {
            page: req_str(args, "page")?,
            // Either addressing works; `mark` wins if both are given.
            r: match opt_str(args, "mark") {
                Some(name) => format!("mark:{name}"),
                None => req_u32(args, "ref")?.to_string(),
            },
            op: req_str(args, "op")?,
            value: opt_str(args, "value"),
            token: req_str(args, "token")?,
            group: opt_str(args, "group"),
            mode: opt_str(args, "mode").unwrap_or_else(|| "careful".into()),
        },
        "vs_find" => Command::Find {
            query: req_str(args, "query")?,
        },
        "vs_wait" => Command::Wait {
            page: req_str(args, "page")?,
            cond: req_str(args, "cond")?,
            value: opt_str(args, "value"),
            timeout: opt_u64(args, "timeout").unwrap_or(5000),
        },
        "vs_extract" => Command::Extract {
            page: req_str(args, "page")?,
            schema: req_str(args, "schema")?,
            token: req_str(args, "token")?,
        },
        "vs_mark" => Command::Mark {
            page: req_str(args, "page")?,
            r: req_u32(args, "ref")?,
            name: req_str(args, "name")?,
            token: req_str(args, "token")?,
        },
        "vs_annotate" => Command::Annotate {
            target: req_str(args, "target")?,
            key: req_str(args, "key")?,
            value: opt_str(args, "value"),
        },
        "vs_status" => Command::Status,
        "vs_log" => Command::Log {
            page: opt_str(args, "page"),
            group: opt_str(args, "group"),
            since: opt_i64(args, "since"),
            limit: opt_i64(args, "limit"),
        },
        "vs_skill" => Command::Skill {
            sub: opt_str(args, "sub"),
            name: opt_str(args, "name"),
        },
        "vs_capture" => Command::Capture {
            clean: None,
            page: Some(req_str(args, "page")?),
            r: opt_u32(args, "ref"),
            full_page: opt_bool(args, "full_page").unwrap_or(false),
            // Default base64 ON over MCP — agents need bytes inline.
            base64: opt_bool(args, "base64").unwrap_or(true),
            scale: None,
            clip: None,
        },
        "vs_download" => Command::Download {
            page: req_str(args, "page")?,
            url: opt_str(args, "url"),
            dest: opt_str(args, "dest"),
            list: opt_bool(args, "list").unwrap_or(false),
            id: opt_u64(args, "id"),
            timeout_ms: opt_u64(args, "timeout_ms").unwrap_or(30_000),
        },
        "vs_viewport" => Command::Viewport {
            page: req_str(args, "page")?,
            spec: req_str(args, "spec")?,
            dpr: opt_u32(args, "dpr").unwrap_or(2),
            zoom: args.get("zoom").and_then(Value::as_f64),
        },
        "vs_layout" => {
            let refs_arr = args
                .get("refs")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("vs_layout: missing refs array"))?;
            let refs: Vec<u32> = refs_arr
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| anyhow!("vs_layout: refs must be positive integers"))
                })
                .collect::<Result<_>>()?;
            Command::Layout {
                page: req_str(args, "page")?,
                refs,
            }
        }
        "vs_auth" => {
            let rest = args
                .get("rest")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default();
            Command::Auth {
                sub: req_str(args, "sub")?,
                rest,
            }
        }
        "vs_move_to" => Command::MoveTo {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
        },
        "vs_click_at" => Command::ClickAt {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            token: req_str(args, "token")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
            button: opt_str(args, "button"),
            count: args
                .get("count")
                .and_then(Value::as_u64)
                .and_then(|c| u8::try_from(c).ok()),
            modifiers: opt_str(args, "modifiers"),
            css: false,
        },
        "vs_type" => Command::Type {
            page: req_str(args, "page")?,
            text: req_str(args, "text")?,
            secret: opt_bool(args, "secret").unwrap_or(false),
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
        },
        "vs_hover_at" => Command::HoverAt {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
        },
        "vs_cookies" => Command::Cookies {
            page: req_str(args, "page")?,
            op: req_str(args, "op")?,
            data: opt_str(args, "json"),
        },
        "vs_inspect" => Command::Inspect {
            page: req_str(args, "page")?,
            kind: req_str(args, "kind")?,
            rest: str_list(args, "args"),
            since: opt_str(args, "since"),
            level: opt_str(args, "level"),
            status: opt_str(args, "status"),
            max: opt_str(args, "max"),
            full: opt_bool(args, "full").unwrap_or(false),
            frame: opt_str(args, "frame"),
            unsafe_log: opt_bool(args, "unsafe_log").unwrap_or(false),
        },
        "vs_init_script" => Command::InitScript {
            page: req_str(args, "page")?,
            source: req_str(args, "source")?,
        },
        "vs_net" => Command::Net {
            sub: net_sub(args)?,
        },
        "vs_drop" => Command::Drop {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            files: args
                .get("files")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            data: args
                .get("data")
                .and_then(Value::as_object)
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}")))
                        .collect()
                })
                .unwrap_or_default(),
        },
        "vs_wheel" => Command::Wheel {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            dx: req_f64(args, "dx")?,
            dy: req_f64(args, "dy")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
        },
        "vs_drag" => Command::Drag {
            page: req_str(args, "page")?,
            x1: req_f64(args, "x1")?,
            y1: req_f64(args, "y1")?,
            x2: req_f64(args, "x2")?,
            y2: req_f64(args, "y2")?,
            token: req_str(args, "token")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
            modifiers: opt_str(args, "modifiers"),
        },
        "vs_mouse_down" => Command::MouseDown {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            token: req_str(args, "token")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
            button: opt_str(args, "button"),
            modifiers: opt_str(args, "modifiers"),
        },
        "vs_mouse_up" => Command::MouseUp {
            page: req_str(args, "page")?,
            x: req_f64(args, "x")?,
            y: req_f64(args, "y")?,
            token: req_str(args, "token")?,
            mode: opt_str(args, "mode").unwrap_or_else(|| "human".into()),
            button: opt_str(args, "button"),
            modifiers: opt_str(args, "modifiers"),
        },
        "vs_prompt_input" => Command::PromptInputQueue {
            // MCP route: enqueues a pending entry, blocks until the
            // local user runs `vs pending fulfill`. The MCP subprocess
            // has no tty so the local-CLI tty path won't work.
            page: req_str(args, "page")?,
            r: req_u32(args, "ref")?,
            message: req_str(args, "message")?,
            secret: opt_bool(args, "secret").unwrap_or(false),
            token: req_str(args, "token")?,
            group: opt_str(args, "group"),
            timeout_ms: opt_u32(args, "timeout_ms").map_or(300_000, u64::from),
        },
        "vs_prompt_form" => {
            let fields = args
                .get("fields")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("vs_prompt_form: missing fields array"))?
                .iter()
                .map(|f| {
                    let r = f
                        .get("ref")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| anyhow!("vs_prompt_form: field without ref"))?;
                    let label = f
                        .get("label")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("vs_prompt_form: field without label"))?;
                    let secret = f.get("secret").and_then(Value::as_bool).unwrap_or(false);
                    Ok(format!(
                        "{r}={label}{}",
                        if secret { ",secret" } else { "" }
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            Command::PromptForm {
                page: req_str(args, "page")?,
                fields,
                token: req_str(args, "token")?,
                group: opt_str(args, "group"),
                open: false,
                // MCP is a two-step dance: return the URL now, park in
                // vs_prompt_form_wait after the agent relays it.
                no_wait: true,
                timeout_ms: 300_000,
            }
        }
        "vs_prompt_form_wait" => Command::PromptFormWait {
            form: req_str(args, "form")?,
            timeout_ms: opt_u32(args, "timeout_ms").map_or(300_000, u64::from),
        },
        "vs_watch" => Command::Watch {
            page: req_str(args, "page")?,
            open: false,
        },
        "vs_record_start" => Command::Record {
            sub: crate::commands::RecordSub::Start {
                page: req_str(args, "page")?,
                fps: opt_u32(args, "fps").unwrap_or(24),
                width: opt_u32(args, "width"),
                retina: opt_bool(args, "retina").unwrap_or(false),
                format: opt_str(args, "format"),
            },
        },
        "vs_record_stop" => Command::Record {
            sub: crate::commands::RecordSub::Stop {
                page: req_str(args, "page")?,
            },
        },
        "vs_pending_url" => Command::Pending {
            sub: crate::commands::PendingSub::Url,
        },
        "vs_prompt_confirm" => Command::PromptConfirm {
            page: req_str(args, "page")?,
            message: req_str(args, "message")?,
        },
        other => return Err(anyhow!("unknown tool: {other}")),
    };
    Ok((
        Cli {
            session: None,
            socket: None,
            home: None,
            no_spawn: false,
            json: false,
            command: cmd,
        },
        opts,
    ))
}

/// `vs_net` arguments as the matching `vs net` subcommand.
fn net_sub(args: &Value) -> Result<crate::commands::NetSub> {
    use crate::commands::{NetOverrides, NetSub};
    let id = || opt_u64(args, "id").ok_or_else(|| anyhow!("vs_net: this op needs id"));
    let o = || NetOverrides {
        url: opt_str(args, "url"),
        method: opt_str(args, "method"),
        headers: str_list(args, "headers"),
        body_b64: opt_str(args, "body_b64"),
    };
    Ok(match req_str(args, "op")?.as_str() {
        "poll" => NetSub::Poll {
            wait_ms: opt_u64(args, "wait_ms").unwrap_or(0),
        },
        "route" => NetSub::Route {
            state: req_str(args, "state")?,
        },
        "continue" => NetSub::Continue { id: id()?, o: o() },
        "fetch" => NetSub::Fetch { id: id()?, o: o() },
        "fulfill" => NetSub::Fulfill {
            id: id()?,
            status: opt_u64(args, "status")
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or(200),
            headers: str_list(args, "headers"),
            body_b64: opt_str(args, "body_b64"),
        },
        "abort" => NetSub::Abort {
            id: id()?,
            error: opt_str(args, "error"),
        },
        "body" => NetSub::Body { id: id()? },
        "dialog" => NetSub::Dialog {
            id: id()?,
            action: req_str(args, "action")?,
            text: opt_str(args, "text"),
        },
        other => return Err(anyhow!("vs_net: unknown op {other}")),
    })
}

/// A string array argument; missing or mistyped is empty.
fn str_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// =============================================================================
// Argument extractors
// =============================================================================

fn req_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .with_context(|| format!("missing required string `{key}`"))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

fn req_u32(args: &Value, key: &str) -> Result<u32> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .with_context(|| format!("missing required positive integer `{key}`"))
}

fn req_f64(args: &Value, key: &str) -> Result<f64> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("missing required f64 arg `{key}`"))
}

fn opt_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn opt_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn opt_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::schema::list;
    use serde_json::json;

    /// Regression: every emitted tool schema must be plain JSON
    /// Schema 2020-12. The `*_prop` helpers used to leak a per-property
    /// `required: true` sentinel into the published schema, which the
    /// Anthropic API rejects (`tools.N.custom.input_schema: JSON
    /// schema is invalid`). The `obj` builder now hoists the sentinel
    /// into the parent `required` array and removes it from the
    /// property — this test pins that contract.
    #[test]
    fn no_property_carries_required_sentinel() {
        for tool in list(true) {
            let name = tool["name"].as_str().unwrap_or("?");
            let schema = &tool["inputSchema"];
            let props = schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name}: properties not an object"));
            for (prop_name, prop) in props {
                assert!(
                    prop.get("required").is_none(),
                    "{name}.{prop_name} carries an inline `required` key; \
                     the helpers' sentinel must be stripped by `obj()`",
                );
            }
            // A parent `required`, when present, is a non-empty list
            // (an empty one is left out to save bytes).
            if let Some(req) = schema.get("required") {
                assert!(
                    req.as_array().is_some_and(|a| !a.is_empty()),
                    "{name}: `required` must be a non-empty array when present",
                );
            }
        }
    }

    /// Every listed tool has a builder: a call with no arguments fails on
    /// a missing argument, never as an unknown tool.
    #[test]
    fn every_listed_tool_builds() {
        for tool in list(false) {
            let name = tool["name"].as_str().unwrap_or("?");
            if let Err(e) = build_cli(name, &json!({})) {
                assert!(!e.to_string().contains("unknown tool"), "{name}: {e}");
            }
        }
    }

    /// Every CLI command an agent can use is an MCP tool too. A new
    /// subcommand fails this until it gets one or a reason below.
    #[test]
    fn every_cli_command_is_a_tool() {
        use clap::CommandFactory as _;
        // Not tools: the human side of a prompt (pending fulfill/cancel
        // read the local tty; vs_pending_url is the agent half), daemon
        // plumbing, and flow, which batches CLI calls that MCP makes one
        // tool call each. prompt-scan over MCP is vs_watch plus
        // vs_prompt_confirm. engine and locate serve test libraries
        // (Playwright-style locators); agents address elements by ref.
        let not_tools = [
            "pending",
            "socket",
            "serve",
            "mcp",
            "flow",
            "prompt-scan",
            "help",
            "engine",
            "locate",
            "emulate",
            "request",
            "clock",
            "aria",
            "trace",
            "events",
        ];
        // Commands that share a merged tool.
        let renamed = [
            ("record", "vs_record"),
            ("session-open", "vs_session"),
            ("session-close", "vs_session"),
            ("goto", "vs_open"),
            ("read", "vs_view"),
            ("move-to", "vs_pointer"),
            ("click-at", "vs_pointer"),
            ("hover-at", "vs_pointer"),
            ("drag", "vs_pointer"),
            ("wheel", "vs_pointer"),
            ("drop", "vs_pointer"),
            ("mouse-down", "vs_pointer"),
            ("mouse-up", "vs_pointer"),
            ("prompt-input", "vs_prompt"),
            ("prompt-form", "vs_prompt"),
            ("prompt-form-wait", "vs_prompt"),
            ("prompt-confirm", "vs_prompt"),
            ("init-script", "vs_inspect"),
            ("layout", "vs_viewport"),
            ("annotate", "vs_mark"),
            ("log", "vs_status"),
            ("skill", "vs_status"),
            ("extract", "vs_view"),
            ("cookies", "vs_auth"),
        ];
        let tools: Vec<String> = list(false)
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect();
        for sub in crate::commands::Cli::command().get_subcommands() {
            let cli = sub.get_name();
            if not_tools.contains(&cli) || sub.is_hide_set() {
                continue;
            }
            let want = renamed.iter().find(|(c, _)| *c == cli).map_or_else(
                || format!("vs_{}", cli.replace('-', "_")),
                |(_, t)| (*t).to_string(),
            );
            assert!(tools.contains(&want), "`vs {cli}` has no MCP tool {want}");
        }
    }

    /// The per-command names listed before the merge still build, so
    /// agents and saved tool permissions that use them keep working.
    #[test]
    fn pre_merge_tool_names_still_build() {
        let legacy = [
            "vs_session_open",
            "vs_session_close",
            "vs_goto",
            "vs_read",
            "vs_move_to",
            "vs_click_at",
            "vs_hover_at",
            "vs_drag",
            "vs_wheel",
            "vs_drop",
            "vs_prompt_input",
            "vs_prompt_form",
            "vs_prompt_form_wait",
            "vs_prompt_confirm",
            "vs_pending_url",
            "vs_record_start",
            "vs_record_stop",
            "vs_init_script",
            "vs_layout",
            "vs_annotate",
            "vs_log",
            "vs_skill",
            "vs_extract",
            "vs_cookies",
        ];
        for name in legacy {
            if let Err(e) = build_cli(name, &json!({})) {
                assert!(!e.to_string().contains("unknown tool"), "{name}: {e}");
            }
        }
    }

    /// Each merged op lands on the command the old tool built.
    #[test]
    fn merged_ops_build_the_old_commands() {
        let cmd = |name: &str, args: Value| build_cli(name, &args).unwrap().0.command;
        assert!(matches!(
            cmd(
                "vs_pointer",
                json!({"op": "click", "page": "p", "x": 1, "y": 2, "token": "t"})
            ),
            Command::ClickAt { .. }
        ));
        let Command::Drag {
            x1,
            y1,
            x2,
            y2,
            modifiers,
            ..
        } = cmd(
            "vs_pointer",
            json!({"op": "drag", "page": "p", "x": 1, "y": 2, "x2": 3, "y2": 4, "token": "t", "modifiers": "shift"}),
        )
        else {
            panic!("not a drag");
        };
        assert_eq!((x1, y1, x2, y2), (1.0, 2.0, 3.0, 4.0));
        assert_eq!(modifiers.as_deref(), Some("shift"));
        let Command::MouseDown { button, .. } = cmd(
            "vs_pointer",
            json!({"op": "down", "page": "p", "x": 1, "y": 2, "token": "t", "button": "right"}),
        ) else {
            panic!("not a press");
        };
        assert_eq!(button.as_deref(), Some("right"));
        assert!(matches!(
            cmd(
                "vs_pointer",
                json!({"op": "up", "page": "p", "x": 1, "y": 2, "token": "t"})
            ),
            Command::MouseUp { .. }
        ));
        assert!(matches!(
            cmd("vs_open", json!({"url": "u", "page": "p"})),
            Command::Goto { .. }
        ));
        assert!(matches!(
            cmd("vs_open", json!({"url": "u"})),
            Command::Open { .. }
        ));
        assert!(matches!(
            cmd("vs_view", json!({"page": "p", "ref": 3})),
            Command::Read { .. }
        ));
        assert!(matches!(
            cmd("vs_prompt", json!({"op": "wait", "form": "f"})),
            Command::PromptFormWait { .. }
        ));
        let Command::InitScript { source, .. } = cmd(
            "vs_inspect",
            json!({"page": "p", "kind": "init-script", "args": ["1+1"]}),
        ) else {
            panic!("not an init script");
        };
        assert_eq!(source, "1+1");
        assert!(matches!(
            cmd("vs_viewport", json!({"page": "p", "refs": [1, 2]})),
            Command::Layout { .. }
        ));
        assert!(matches!(
            cmd("vs_mark", json!({"target": "page", "key": "k"})),
            Command::Annotate { .. }
        ));
        let Command::Skill { sub, .. } = cmd("vs_status", json!({"op": "skill", "name": "x"}))
        else {
            panic!("not skill");
        };
        assert_eq!(sub.as_deref(), Some("show"));
        assert!(matches!(
            cmd("vs_session", json!({})),
            Command::SessionOpen { .. }
        ));
        let Command::Cookies { page, op, data } = cmd(
            "vs_auth",
            json!({"sub": "cookies", "rest": ["p", "set", "[]"]}),
        ) else {
            panic!("not cookies");
        };
        assert_eq!(
            (page.as_str(), op.as_str(), data.as_deref()),
            ("p", "set", Some("[]"))
        );
        assert!(matches!(
            cmd(
                "vs_view",
                json!({"page": "p", "schema": "table", "token": "t"})
            ),
            Command::Extract { .. }
        ));
        assert!(build_cli("vs_pointer", &json!({"op": "fly", "page": "p"})).is_err());
    }

    /// The definitions are a per-request token cost; keep them small.
    #[test]
    fn tool_definitions_stay_small() {
        let size = serde_json::to_string(&list(false)).unwrap().len();
        assert!(size < 10_000, "tool definitions grew to {size} chars");
    }

    #[test]
    fn net_dialog_answers_a_prompt() {
        let (cli, _) = build_cli(
            "vs_net",
            &json!({"op": "dialog", "id": 3, "action": "accept", "text": "Ada"}),
        )
        .unwrap();
        let Command::Net {
            sub: crate::commands::NetSub::Dialog { id, action, text },
        } = cli.command
        else {
            panic!("not a dialog: {:?}", cli.command);
        };
        assert_eq!(
            (id, action.as_str(), text.as_deref()),
            (3, "accept", Some("Ada"))
        );
    }
}

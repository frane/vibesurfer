//! `vs_trace`: Playwright traces, recorded in the daemon. While a session
//! traces, every action primitive (locator calls, navigations, input) is
//! a `before`/`after` pair named as Playwright names the call, followed
//! by a screenshot (`--screenshots`); the proxy keeps the exchanges for
//! the network file. `stop <path>` writes the zip the trace viewer opens:
//! `trace.trace`, `trace.network`, `resources/`. Test clients get traces
//! without recording anything themselves; `group`/`group-end` nest calls.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use vs_engine_webkit::CaptureScope;

use super::audit::AuditCtx;
use super::Daemon;
use crate::error::{DaemonError, Result};

/// One session's trace.
pub(crate) struct Trace {
    started: Instant,
    screenshots: bool,
    events: Vec<Value>,
    resources: Vec<(String, Vec<u8>)>,
    calls: u64,
    groups: Vec<String>,
}

/// The primitives a trace records, as Playwright names the calls.
fn method_of(ctx: &AuditCtx) -> Option<String> {
    let first = ctx.args_redacted.split_whitespace().next().unwrap_or("");
    let m = match ctx.primitive {
        "vs_locate" => match first {
            "clickPoint" => "click",
            "" => return None,
            op => op,
        },
        "vs_goto" | "vs_open" => "goto",
        "vs_close" => "close",
        "vs_act" => ctx.args_redacted.split_whitespace().nth(1).unwrap_or("act"),
        "vs_click_at" => "mouse.click",
        "vs_move_to" | "vs_hover_at" => "mouse.move",
        "vs_drag" => "mouse.drag",
        "vs_wheel" => "mouse.wheel",
        "vs_type" => "keyboard.type",
        "vs_key" => "keyboard.press",
        "vs_drop" => "drop",
        "vs_viewport" => "setViewportSize",
        _ => return None,
    };
    Some(m.to_string())
}

/// Width and height from a PNG's header.
fn png_size(png: &[u8]) -> (u32, u32) {
    let n = |i: usize| {
        png.get(i..i + 4)
            .and_then(|b| b.try_into().ok())
            .map_or(0, u32::from_be_bytes)
    };
    (n(16), n(20))
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

impl Trace {
    fn mono(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }
}

impl Daemon {
    /// Start tracing the session (and keeping its exchanges).
    pub fn trace_start(
        &self,
        session_id: &str,
        screenshots: bool,
        title: Option<&str>,
    ) -> Result<()> {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        if traces.contains_key(session_id) {
            return Err(DaemonError::BadRequest(
                "vs_trace: Tracing has been already started".into(),
            ));
        }
        let mut t = Trace {
            started: Instant::now(),
            screenshots,
            events: Vec::new(),
            resources: Vec::new(),
            calls: 0,
            groups: Vec::new(),
        };
        t.events.push(json!({
            "version": 8, "type": "context-options", "origin": "library", "browserName": "webkit",
            "options": {}, "platform": std::env::consts::OS, "wallTime": wall_ms(), "monotonicTime": 0.0,
            "sdkLanguage": "javascript", "title": title, "contextId": format!("context@{session_id}"),
        }));
        traces.insert(session_id.to_string(), t);
        drop(traces);
        if let Ok(net) = self.net_for(session_id) {
            net.trace_network_start();
        }
        Ok(())
    }

    /// Write the trace zip to `path` and stop tracing.
    pub fn trace_stop(&self, session_id: &str, path: &std::path::Path) -> Result<()> {
        let t = self
            .inner
            .traces
            .lock()
            .expect("poisoned")
            .remove(session_id)
            .ok_or_else(|| {
                DaemonError::BadRequest("vs_trace: Must start tracing before stopping".into())
            })?;
        let network: Vec<Value> = self
            .net_for(session_id)
            .map(|n| n.trace_network_stop())
            .unwrap_or_default();
        let lines = |v: &[Value]| {
            v.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes()
        };
        let net_lines: Vec<Value> = network
            .into_iter()
            .map(|e| json!({ "type": "resource-snapshot", "snapshot": e }))
            .collect();
        let mut files = vec![
            ("trace.trace".to_string(), lines(&t.events)),
            ("trace.network".to_string(), lines(&net_lines)),
        ];
        files.extend(
            t.resources
                .into_iter()
                .map(|(n, b)| (format!("resources/{n}"), b)),
        );
        let zip = crate::zip::write(&files).map_err(DaemonError::Io)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(DaemonError::Io)?;
        }
        std::fs::write(path, zip).map_err(DaemonError::Io)
    }

    /// Open (or close, with `None`) a group the next calls nest under.
    pub fn trace_group(&self, session_id: &str, name: Option<&str>) {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let Some(t) = traces.get_mut(session_id) else {
            return;
        };
        match name {
            Some(n) => {
                t.calls += 1;
                let id = format!("call@{}", t.calls);
                let parent = t.groups.last().cloned();
                t.events.push(json!({ "type": "before", "callId": id, "startTime": t.mono(), "title": n, "class": "Tracing", "method": "tracingGroup", "params": {}, "parentId": parent }));
                t.groups.push(id);
            }
            None => {
                if let Some(id) = t.groups.pop() {
                    let end = t.mono();
                    t.events
                        .push(json!({ "type": "after", "callId": id, "endTime": end }));
                }
            }
        }
    }

    /// `audit_call`'s hook before a primitive: a `before` event when the session traces it.
    pub(crate) fn trace_before(&self, ctx: &AuditCtx) -> Option<String> {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let t = traces.get_mut(&ctx.session_id)?;
        let method = method_of(ctx)?;
        t.calls += 1;
        let id = format!("call@{}", t.calls);
        let parent = t.groups.last().cloned();
        let params = json!({ "selector": ctx.args_redacted });
        t.events.push(json!({ "type": "before", "callId": id, "startTime": t.mono(), "class": "Frame", "method": method, "params": params, "pageId": ctx.page_id, "parentId": parent }));
        Some(id)
    }

    /// `audit_call`'s hook after it: a screenshot, then the `after` event.
    pub(crate) fn trace_after(&self, call: Option<String>, ctx: &AuditCtx, error: Option<&str>) {
        let Some(id) = call else { return };
        let shoot = self
            .inner
            .traces
            .lock()
            .expect("poisoned")
            .get(&ctx.session_id)
            .is_some_and(|t| t.screenshots);
        let frame = if shoot { self.trace_frame(ctx) } else { None };
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let Some(t) = traces.get_mut(&ctx.session_id) else {
            return;
        };
        if let Some((name, png)) = frame {
            let (w, h) = png_size(&png);
            let now = t.mono();
            t.events.push(json!({ "type": "screencast-frame", "pageId": ctx.page_id, "sha1": name, "width": w, "height": h, "timestamp": now }));
            t.resources.push((name, png));
        }
        let mut after = json!({ "type": "after", "callId": id, "endTime": t.mono() });
        if let Some(e) = error {
            after["error"] = json!({ "message": e });
        }
        t.events.push(after);
    }

    /// The page as a PNG after an action, named by its content.
    fn trace_frame(&self, ctx: &AuditCtx) -> Option<(String, Vec<u8>)> {
        let page = ctx.page_id.as_deref()?;
        let handle = self.engine_handle_for(&ctx.session_id, page).ok()?;
        let path = self
            .inner
            .engine
            .capture(handle, CaptureScope::Viewport)
            .ok()?;
        let png = std::fs::read(&path).ok()?;
        let _ = std::fs::remove_file(&path);
        Some((
            format!("{:08x}{:x}.png", crc32fast::hash(&png), png.len()),
            png,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_get_playwright_names() {
        let ctx = |p: &'static str, args: &str| {
            AuditCtx::new(p, "s").with_args(args.to_string(), String::new())
        };
        assert_eq!(
            method_of(&ctx("vs_locate", "clickPoint {}")).as_deref(),
            Some("click")
        );
        assert_eq!(
            method_of(&ctx("vs_locate", "expect {}")).as_deref(),
            Some("expect")
        );
        assert_eq!(
            method_of(&ctx("vs_goto", "http://x")).as_deref(),
            Some("goto")
        );
        assert_eq!(method_of(&ctx("vs_net_poll", "")), None);
    }
}

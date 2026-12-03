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

const SNAPSHOT_JS: &str = include_str!("trace_snapshot.js");

/// One session's trace.
pub(crate) struct Trace {
    started: Instant,
    screenshots: bool,
    /// DOM snapshots before and after each client call (`--snapshots`).
    snapshots: bool,
    events: Vec<Value>,
    resources: Vec<(String, Vec<u8>)>,
    calls: u64,
    groups: Vec<String>,
    /// Client calls open (`vs_trace call`), with their pages. While one
    /// is open the primitives it makes are not recorded on their own.
    spans: Vec<(String, Option<String>)>,
}

/// How `trace_start` starts.
#[derive(Default)]
pub struct TraceOptions<'a> {
    pub screenshots: bool,
    pub snapshots: bool,
    pub title: Option<&'a str>,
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
        "vs_mouse_down" => "mouse.down",
        "vs_mouse_up" => "mouse.up",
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

fn not_started() -> DaemonError {
    DaemonError::BadRequest("vs_trace: Must start tracing before stopping".into())
}

/// The zip the trace viewer opens: `trace.trace`, `trace.network`, `resources/`.
fn write_zip(
    path: &std::path::Path,
    events: &[Value],
    network: &[Value],
    resources: Vec<(String, Vec<u8>)>,
) -> Result<()> {
    let lines = |v: &mut dyn Iterator<Item = String>| v.collect::<Vec<_>>().join("\n").into_bytes();
    let mut files = vec![
        (
            "trace.trace".to_string(),
            lines(&mut events.iter().map(Value::to_string)),
        ),
        (
            "trace.network".to_string(),
            lines(
                &mut network
                    .iter()
                    .map(|e| json!({ "type": "resource-snapshot", "snapshot": e }).to_string()),
            ),
        ),
    ];
    files.extend(
        resources
            .into_iter()
            .map(|(n, b)| (format!("resources/{n}"), b)),
    );
    let zip = crate::zip::write(&files).map_err(DaemonError::Io)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(DaemonError::Io)?;
    }
    std::fs::write(path, zip).map_err(DaemonError::Io)
}

impl Trace {
    fn mono(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }
}

impl Daemon {
    /// Start tracing the session (and keeping its exchanges).
    pub fn trace_start(&self, session_id: &str, o: &TraceOptions<'_>) -> Result<()> {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        if traces.contains_key(session_id) {
            return Err(DaemonError::BadRequest(
                "vs_trace: Tracing has been already started".into(),
            ));
        }
        let mut t = Trace {
            started: Instant::now(),
            screenshots: o.screenshots,
            snapshots: o.snapshots,
            events: Vec::new(),
            resources: Vec::new(),
            calls: 0,
            groups: Vec::new(),
            spans: Vec::new(),
        };
        t.events.push(json!({
            "version": 8, "type": "context-options", "origin": "library", "browserName": "webkit",
            "options": {}, "platform": std::env::consts::OS, "wallTime": wall_ms(), "monotonicTime": 0.0,
            "sdkLanguage": "javascript", "title": o.title, "contextId": format!("context@{session_id}"),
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
            .ok_or_else(not_started)?;
        let network = self.trace_network(session_id, false);
        write_zip(path, &t.events, &network, t.resources)
    }

    /// Write what the trace has so far to `path` and go on with a new
    /// chunk (Playwright's `stopChunk`): the events after it start empty.
    pub fn trace_chunk(&self, session_id: &str, path: &std::path::Path) -> Result<()> {
        let (events, resources) = {
            let mut traces = self.inner.traces.lock().expect("poisoned");
            let t = traces.get_mut(session_id).ok_or_else(not_started)?;
            let head = t.events.first().cloned().into_iter().collect();
            (
                std::mem::replace(&mut t.events, head),
                std::mem::take(&mut t.resources),
            )
        };
        let network = self.trace_network(session_id, true);
        write_zip(path, &events, &network, resources)
    }

    /// The exchanges kept for the trace's network file; with `again`, a
    /// new list starts.
    fn trace_network(&self, session_id: &str, again: bool) -> Vec<Value> {
        let Ok(net) = self.net_for(session_id) else {
            return Vec::new();
        };
        let got = net.trace_network_stop();
        if again {
            net.trace_network_start();
        }
        got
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

    /// `vs_trace call <spec>`: a client's API call starts (`class`,
    /// `method`, `params`, `pageId`, optional `title`). Returns its id
    /// for `trace_end`. The primitives it makes are not recorded apart.
    pub fn trace_call(&self, session_id: &str, spec: &Value) -> Result<String> {
        let page = spec
            .get("pageId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let (id, snap) = {
            let mut traces = self.inner.traces.lock().expect("poisoned");
            let t = traces.get_mut(session_id).ok_or_else(not_started)?;
            t.calls += 1;
            let id = format!("call@{}", t.calls);
            t.spans.push((id.clone(), page.clone()));
            (id, t.snapshots && page.is_some())
        };
        let snapshot = page
            .as_deref()
            .filter(|_| snap)
            .and_then(|p| self.trace_snapshot(session_id, p, &id, "before"));
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let t = traces.get_mut(session_id).ok_or_else(not_started)?;
        let mut before = json!({
            "type": "before", "callId": id, "startTime": t.mono(),
            "class": spec.get("class").cloned().unwrap_or_else(|| json!("Frame")),
            "method": spec.get("method").cloned().unwrap_or_else(|| json!("call")),
            "params": spec.get("params").cloned().unwrap_or_else(|| json!({})),
            "pageId": page, "parentId": t.groups.last(),
        });
        if let Some(title) = spec.get("title") {
            before["title"] = title.clone();
        }
        if let Some((name, ev)) = snapshot {
            before["beforeSnapshot"] = json!(name);
            t.events.push(ev);
        }
        t.events.push(before);
        Ok(id)
    }

    /// `vs_trace end <id> [--error=<JSON {message, name}>]`: the client's
    /// call is over. A screenshot (`--screenshots`) and a DOM snapshot
    /// (`--snapshots`) follow it, then the `after` event.
    pub fn trace_end(&self, session_id: &str, id: &str, error: Option<Value>) -> Result<()> {
        let (page, shoot, snap) = {
            let mut traces = self.inner.traces.lock().expect("poisoned");
            let t = traces.get_mut(session_id).ok_or_else(not_started)?;
            let Some(i) = t.spans.iter().position(|(s, _)| s == id) else {
                return Err(DaemonError::BadRequest(format!(
                    "vs_trace end: no call {id}"
                )));
            };
            let (_, page) = t.spans.remove(i);
            (page, t.screenshots, t.snapshots)
        };
        let frames: Vec<(String, (String, Vec<u8>))> = if shoot {
            self.trace_pages(session_id, page.as_deref())
                .into_iter()
                .filter_map(|p| self.trace_frame(session_id, &p).map(|f| (p, f)))
                .collect()
        } else {
            Vec::new()
        };
        let snapshot = page
            .as_deref()
            .filter(|_| snap)
            .and_then(|p| self.trace_snapshot(session_id, p, id, "after"));
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let t = traces.get_mut(session_id).ok_or_else(not_started)?;
        for (p, (name, png)) in frames {
            let (w, h) = png_size(&png);
            let now = t.mono();
            t.events.push(json!({ "type": "screencast-frame", "pageId": p, "sha1": name, "width": w, "height": h, "timestamp": now }));
            t.resources.push((name, png));
        }
        let mut after = json!({ "type": "after", "callId": id, "endTime": t.mono() });
        if let Some((name, ev)) = snapshot {
            after["afterSnapshot"] = json!(name);
            t.events.push(ev);
        }
        if let Some(e) = error {
            after["error"] = e;
        }
        t.events.push(after);
        Ok(())
    }

    /// Console messages the events pump took from a traced session's page.
    pub(crate) fn trace_console(&self, session_id: &str, page_id: &str, events: &[Value]) {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let Some(t) = traces.get_mut(session_id) else {
            return;
        };
        for e in events.iter().filter(|e| e["t"] == "console") {
            let time = t.mono();
            t.events.push(json!({
                "type": "console", "messageType": e["type"], "text": e["text"], "args": [],
                "location": { "url": "", "lineNumber": 0, "columnNumber": 0 },
                "pageId": page_id, "time": time,
            }));
        }
    }

    /// The page a client call names, or every open page of the session.
    fn trace_pages(&self, session_id: &str, page: Option<&str>) -> Vec<String> {
        if let Some(p) = page {
            return vec![p.to_string()];
        }
        let sessions = self.inner.sessions.lock().expect("poisoned");
        sessions
            .get(session_id)
            .map(|s| {
                s.pages
                    .values()
                    .filter(|p| p.engine_handle.is_some())
                    .map(|p| p.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The page's DOM as a `frame-snapshot` event named `<when>@<call>`.
    fn trace_snapshot(
        &self,
        session_id: &str,
        page_id: &str,
        call: &str,
        when: &str,
    ) -> Option<(String, Value)> {
        let handle = self.engine_handle_for(session_id, page_id).ok()?;
        let js = super::emulate::call(SNAPSHOT_JS, &Value::Null);
        let vs_engine_webkit::inspector::EvalResult::Ok { value, .. } =
            self.inner.engine.eval_js(handle, &js).ok()?
        else {
            return None;
        };
        let got: Value = serde_json::from_str(&value).ok()?;
        let got: Value = got
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(got);
        let name = format!("{when}@{call}");
        let now = self
            .inner
            .traces
            .lock()
            .expect("poisoned")
            .get(session_id)
            .map_or(0.0, Trace::mono);
        let ev = json!({
            "type": "frame-snapshot",
            "snapshot": {
                "callId": call, "snapshotName": name, "pageId": page_id,
                "frameId": format!("{page_id}-main"), "frameUrl": got["url"],
                "doctype": got["doctype"], "html": got["html"], "viewport": got["viewport"],
                "timestamp": now, "wallTime": wall_ms(), "collectionTime": 0,
                "resourceOverrides": [], "isMainFrame": true,
            },
        });
        Some((name, ev))
    }

    /// `audit_call`'s hook before a primitive: a `before` event when the session traces it.
    pub(crate) fn trace_before(&self, ctx: &AuditCtx) -> Option<String> {
        let mut traces = self.inner.traces.lock().expect("poisoned");
        let t = traces.get_mut(&ctx.session_id)?;
        if !t.spans.is_empty() {
            return None;
        }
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
        let frame = if shoot {
            ctx.page_id
                .as_deref()
                .and_then(|p| self.trace_frame(&ctx.session_id, p))
        } else {
            None
        };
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
    fn trace_frame(&self, session_id: &str, page_id: &str) -> Option<(String, Vec<u8>)> {
        let handle = self.engine_handle_for(session_id, page_id).ok()?;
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

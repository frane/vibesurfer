//! The page engine and the locator loop that drives it.
//!
//! Test clients (testsurfer and its ports) address elements with
//! Playwright-style locators: chains of CSS, text, role, label and
//! test-id queries with filters and indexes. Most of the DOM never
//! reaches the accessibility tree, so those chains resolve in the page,
//! in the engine bundled from `engine/src` (see `engine/build.mjs`),
//! which the daemon installs in a document the first time it is used.
//!
//! `vs_engine` runs one call into the engine. `vs_locate` runs a
//! locator request and, when asked to wait, retries it here until the
//! element is there and ready, so a client needs one round trip per
//! action instead of one per attempt, and every client language gets
//! the same waiting rules. This module holds the parts that need no
//! browser: the scripts, the request, the cadence and frame hops.

use std::time::Duration;

use serde_json::{json, Value};
use vs_engine_webkit::engine::{CursorOp, InputMode};
use vs_engine_webkit::{ClickOpts, Modifiers, MouseButton};

/// The engine install expression: defines `window.__tse` once per
/// document and yields it.
pub const ENGINE_JS: &str = include_str!("engine.gen.js");

/// The page shims (engine/shims): console messages, page errors, the
/// document lifecycle, bindings, WebSockets, workers and file choosers,
/// queued in `window.__ts` for the event pump (`daemon::events`).
pub const SHIMS_JS: &str = include_str!("shims.gen.js");

/// One call into the engine: `body` is an expression that may use the
/// engine as `E`. With `install` false it only checks the engine is
/// there (`{noengine:1}` when not), which keeps the 70 KB install
/// script off every call.
pub(crate) fn call_script(body: &str, install: bool) -> String {
    let engine = if install {
        ENGINE_JS.trim_end()
    } else {
        "window.__tse"
    };
    format!(
        "(function(){{var E={engine};if(!E)return {{noengine:1}};return E.exec(function(){{return {body};}});}})()"
    )
}

/// The same, for a body that answers in the engine's reply shape
/// itself (`E.loc`), so it is not wrapped in `E.exec`.
pub(crate) fn direct_script(body: &str, install: bool) -> String {
    let engine = if install {
        ENGINE_JS.trim_end()
    } else {
        "window.__tse"
    };
    format!("(function(){{var E={engine};if(!E)return {{noengine:1}};return {body};}})()")
}

/// Collect a parked promise result.
pub(crate) fn take_script(id: u64) -> String {
    format!("(function(){{var E=window.__tse;return E?E.take({id}):{{gone:1}};}})()")
}

/// Pause before polling a pending result again: fast first, then
/// easing off.
pub(crate) fn take_delay(attempt: u32) -> Duration {
    Duration::from_millis(match attempt {
        0..5 => 2,
        5..20 => 10,
        _ => 25,
    })
}

/// Pause before retrying a locator that was not ready, as Playwright's
/// retry cadence.
pub(crate) fn retry_delay(attempt: u32) -> Duration {
    const BACKOFF: [u64; 6] = [0, 20, 50, 100, 100, 250];
    Duration::from_millis(BACKOFF[(attempt as usize).min(BACKOFF.len() - 1)])
}

/// A `vs_locate` request, as the client sends it (one JSON argument).
#[derive(Debug, Clone)]
pub struct LocateRequest {
    /// The engine request: `{ steps, op, args, many, first }`.
    pub engine: Value,
    /// A function source passed to ops that call user code.
    pub func: Option<String>,
    /// Keep retrying until ready, or answer after one attempt.
    pub wait: bool,
    /// Locator chains whose appearance interrupts the wait, so the
    /// client can run its handler (`page.addLocatorHandler`).
    pub handlers: Vec<Value>,
    /// Click the point the request finds (op `clickPoint`).
    pub click: Option<ClickSpec>,
}

/// How to click the located point: `click` in a `vs_locate` request,
/// `{ mode, button, count, modifiers, zoom }`, all optional.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickSpec {
    pub mode: InputMode,
    /// Another button, a multi-click or modifiers; `None` for a plain
    /// left click, the only kind checked for a click lost to a re-render.
    pub opts: Option<ClickOpts>,
    /// The page zoom: points are CSS pixels, input is in view pixels.
    pub zoom: f64,
}

impl ClickSpec {
    fn parse(v: &Value) -> Result<Self, String> {
        let text = |key: &str| v.get(key).and_then(Value::as_str);
        let mode = match text("mode") {
            None => InputMode::Robotic,
            Some(m) => InputMode::parse(m).ok_or(format!("vs_locate: bad click mode {m:?}"))?,
        };
        let button = match text("button") {
            None | Some("left") => MouseButton::Left,
            Some("right") => MouseButton::Right,
            Some("middle") => MouseButton::Middle,
            Some(b) => return Err(format!("vs_locate: bad click button {b:?}")),
        };
        let count = match v.get("count").and_then(Value::as_u64) {
            None => 1,
            Some(n @ 1..=3) => u8::try_from(n).unwrap_or(1),
            Some(n) => return Err(format!("vs_locate: bad click count {n} (1..3)")),
        };
        let modifiers = match text("modifiers") {
            None | Some("") => Modifiers::default(),
            Some(m) => {
                Modifiers::parse(m).ok_or(format!("vs_locate: bad click modifiers {m:?}"))?
            }
        };
        let zoom = v
            .get("zoom")
            .and_then(Value::as_f64)
            .filter(|z| *z > 0.0)
            .unwrap_or(1.0);
        let plain = button == MouseButton::Left && count == 1 && !modifiers.any();
        let opts = (!plain).then_some(ClickOpts {
            button,
            count,
            modifiers,
        });
        Ok(Self { mode, opts, zoom })
    }

    /// The input for a click at CSS point `(x, y)`.
    pub(crate) fn op_at(&self, x: f64, y: f64) -> CursorOp {
        let (x, y) = (x * self.zoom, y * self.zoom);
        match self.opts {
            None => CursorOp::ClickAt { x, y },
            Some(opts) => CursorOp::Click { x, y, opts },
        }
    }
}

/// The `{x, y}` point a `clickPoint` reply carries (serialized).
pub(crate) fn point_of(reply: &Value) -> Option<(f64, f64)> {
    let p = reply.get("v")?.get("v")?;
    Some((p.get("x")?.as_f64()?, p.get("y")?.as_f64()?))
}

/// What a `clickSeen` reply says about the last native click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClickSeen {
    /// A click event fired.
    Clicked,
    /// The release reached the page without a click event.
    ReleasedOnly,
    /// The press arrived, or the window cannot see the click (a frame,
    /// plugin or disabled control under the point): wait for it.
    InFlight,
    /// Nothing of it has reached the page yet.
    Nothing,
}

pub(crate) fn click_seen(reply: &Value) -> Option<ClickSeen> {
    let s = reply.get("v")?.get("v")?;
    let flag = |k: &str| s.get(k).and_then(Value::as_bool);
    Some(if flag("click")? {
        ClickSeen::Clicked
    } else if flag("up")? {
        ClickSeen::ReleasedOnly
    } else if flag("down").unwrap_or(true) || flag("opaque").unwrap_or(false) {
        ClickSeen::InFlight
    } else {
        ClickSeen::Nothing
    })
}

impl LocateRequest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut v: Value =
            serde_json::from_str(text).map_err(|e| format!("vs_locate: bad request json: {e}"))?;
        let obj = v
            .as_object_mut()
            .ok_or("vs_locate: request is not an object")?;
        let func = match obj.remove("fn") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s),
            Some(_) => return Err("vs_locate: fn is not a string".into()),
        };
        let wait = match obj.remove("wait") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => b,
            Some(_) => return Err("vs_locate: wait is not a boolean".into()),
        };
        let handlers = match obj.remove("handlers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a,
            Some(_) => return Err("vs_locate: handlers is not an array".into()),
        };
        let click = match obj.remove("click") {
            None | Some(Value::Null) => None,
            Some(c) => Some(ClickSpec::parse(&c)?),
        };
        if !obj.get("steps").is_some_and(Value::is_array) {
            return Err("vs_locate: steps is not an array".into());
        }
        if !obj.get("op").is_some_and(Value::is_string) {
            return Err("vs_locate: op is not a string".into());
        }
        if click.is_some() && obj.get("op").and_then(Value::as_str) != Some("clickPoint") {
            return Err("vs_locate: click needs op clickPoint".into());
        }
        Ok(Self {
            engine: v,
            func,
            wait,
            handlers,
            click,
        })
    }

    /// The same chain with another one-element op (first match).
    pub(crate) fn with_op(&self, op: &str) -> Value {
        let mut v = self.engine.clone();
        if let Some(o) = v.as_object_mut() {
            o.insert("op".into(), json!(op));
            o.insert("args".into(), json!({}));
            o.insert("first".into(), json!(true));
        }
        v
    }

    /// The `E.loc` call for `engine` (this request, or a slice of it).
    pub(crate) fn loc_body(engine: &Value, func: Option<&str>) -> String {
        match func {
            Some(f) => format!("E.loc({engine},({f}))"),
            None => format!("E.loc({engine})"),
        }
    }

    /// The request that checks whether handler `chain` is visible.
    pub(crate) fn handler_probe(chain: &Value) -> Value {
        json!({ "steps": chain, "op": "visible", "args": {} })
    }
}

/// Where a chain continues after it reached a cross-origin frame: the
/// rest of it runs inside the frame, and points it returns move by the
/// frame's offset in the top viewport.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FrameHop {
    pub url: String,
    pub rest: usize,
    pub x: f64,
    pub y: f64,
}

impl FrameHop {
    /// The hop an engine reply asks for: an `XOFrame` error whose
    /// message is the hop as JSON.
    pub(crate) fn from_reply(reply: &Value) -> Option<Self> {
        let e = reply.get("e")?;
        if e.get("name")?.as_str()? != "XOFrame" {
            return None;
        }
        let hop: Value = serde_json::from_str(e.get("message")?.as_str()?).ok()?;
        Some(Self {
            url: hop.get("url")?.as_str()?.to_string(),
            rest: usize::try_from(hop.get("rest")?.as_u64()?).ok()?,
            x: hop.get("x")?.as_f64()?,
            y: hop.get("y")?.as_f64()?,
        })
    }

    /// `engine` with the steps before the frame removed.
    pub(crate) fn rest_of(&self, engine: &Value) -> Value {
        let mut next = engine.clone();
        if let Some(steps) = next.get_mut("steps").and_then(Value::as_array_mut) {
            let rest = self.rest.min(steps.len());
            steps.drain(..rest);
        }
        next
    }
}

/// Move a point a reply carries (`{x, y}`, serialized) by `dx, dy`.
pub(crate) fn offset_point(reply: &mut Value, dx: f64, dy: f64) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let Some(point) = reply
        .get_mut("v")
        .filter(|v| v.get("$t").and_then(Value::as_str) == Some("o"))
        .and_then(|v| v.get_mut("v"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for (key, d) in [("x", dx), ("y", dy)] {
        if let Some(n) = point.get(key).and_then(Value::as_f64) {
            point.insert(key.into(), json!(n + d));
        }
    }
}

/// What an attempt's reply means for the loop.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Answer the client with this reply.
    Done,
    /// Not there yet, or not ready (`k: none | retry`).
    Again,
}

pub(crate) fn classify(reply: &Value) -> Step {
    match reply.get("k").and_then(Value::as_str) {
        Some("none" | "retry") => Step::Again,
        _ => Step::Done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_is_one_expression() {
        assert!(ENGINE_JS.starts_with("// Generated by engine/build.mjs"));
        assert!(ENGINE_JS.contains("(function () {\nif (window.__tse) return window.__tse;"));
        assert!(ENGINE_JS.trim_end().ends_with("})()"));
    }

    #[test]
    fn requests_take_their_options_out_of_the_engine_request() {
        let r = LocateRequest::parse(
            r#"{"steps":[{"q":{"k":"css","s":"button"}}],"op":"clickPoint","args":{},"wait":true,"fn":"(e)=>e","handlers":[[]]}"#,
        )
        .unwrap();
        assert!(r.wait);
        assert_eq!(r.func.as_deref(), Some("(e)=>e"));
        assert_eq!(r.handlers.len(), 1);
        assert!(
            r.engine.get("wait").is_none()
                && r.engine.get("fn").is_none()
                && r.engine.get("handlers").is_none()
        );
        assert_eq!(
            LocateRequest::loc_body(&r.engine, r.func.as_deref()),
            format!("E.loc({},((e)=>e))", r.engine)
        );
    }

    #[test]
    fn a_click_is_plain_unless_it_says_otherwise() {
        let req = |click: &str| {
            LocateRequest::parse(&format!(
                r#"{{"steps":[],"op":"clickPoint","click":{click}}}"#
            ))
        };
        let plain = req(r#"{"zoom":2}"#).unwrap().click.unwrap();
        assert_eq!(plain.opts, None);
        assert_eq!(plain.mode, InputMode::Robotic);
        // CSS pixels times the zoom.
        assert!(matches!(
            plain.op_at(10.0, 5.0),
            CursorOp::ClickAt { x, y } if (x - 20.0).abs() < 1e-9 && (y - 10.0).abs() < 1e-9
        ));
        let right = req(r#"{"button":"right","count":2,"modifiers":"shift","mode":"human"}"#)
            .unwrap()
            .click
            .unwrap();
        let opts = right.opts.unwrap();
        assert_eq!(
            (opts.button, opts.count, opts.modifiers.shift),
            (MouseButton::Right, 2, true)
        );
        assert_eq!(right.mode, InputMode::Human);
        assert!(req(r#"{"count":4}"#).unwrap_err().contains("count"));
        assert!(
            LocateRequest::parse(r#"{"steps":[],"op":"text","click":{}}"#)
                .unwrap_err()
                .contains("clickPoint")
        );
    }

    #[test]
    fn bad_requests_say_what_is_wrong() {
        assert!(LocateRequest::parse("[]")
            .unwrap_err()
            .contains("not an object"));
        assert!(LocateRequest::parse(r#"{"op":"x"}"#)
            .unwrap_err()
            .contains("steps"));
        assert!(LocateRequest::parse(r#"{"steps":[]}"#)
            .unwrap_err()
            .contains("op"));
        assert!(LocateRequest::parse(r#"{"steps":[],"op":"x","wait":1}"#)
            .unwrap_err()
            .contains("wait"));
    }

    #[test]
    fn a_cross_origin_frame_continues_the_chain_inside_it() {
        let reply = json!({"e": {"name": "XOFrame", "message": r#"{"url":"https://b.test/","rest":2,"x":10,"y":20.5}"#}});
        let hop = FrameHop::from_reply(&reply).unwrap();
        assert_eq!(
            hop,
            FrameHop {
                url: "https://b.test/".into(),
                rest: 2,
                x: 10.0,
                y: 20.5
            }
        );
        let rest = hop.rest_of(&json!({"steps": [1, 2, 3], "op": "x"}));
        assert_eq!(rest, json!({"steps": [3], "op": "x"}));
        assert!(
            FrameHop::from_reply(&json!({"e": {"name": "TypeError", "message": "{}"}})).is_none()
        );
    }

    #[test]
    fn points_from_a_frame_move_by_its_offset() {
        let mut r = json!({"k": "ok", "v": {"$t": "o", "v": {"x": 5, "y": 6}}});
        offset_point(&mut r, 10.0, 20.0);
        assert_eq!(r["v"]["v"], json!({"x": 15.0, "y": 26.0}));
        let mut s = json!({"k": "ok", "v": "text"});
        offset_point(&mut s, 10.0, 20.0);
        assert_eq!(s["v"], json!("text"));
    }

    #[test]
    fn only_missing_and_unready_elements_are_retried() {
        assert_eq!(classify(&json!({"k": "none"})), Step::Again);
        assert_eq!(
            classify(&json!({"k": "retry", "why": "element is not visible"})),
            Step::Again
        );
        assert_eq!(classify(&json!({"k": "strict", "n": 2})), Step::Done);
        assert_eq!(classify(&json!({"k": "ok"})), Step::Done);
        assert_eq!(classify(&json!({"e": {"message": "boom"}})), Step::Done);
    }

    #[test]
    fn cadences_back_off() {
        assert_eq!(retry_delay(0), Duration::ZERO);
        assert_eq!(retry_delay(99), Duration::from_millis(250));
        assert_eq!(take_delay(0), Duration::from_millis(2));
        assert_eq!(take_delay(30), Duration::from_millis(25));
    }

    #[test]
    fn click_seen_tells_a_lost_click_from_one_in_flight() {
        let seen = |v: Value| click_seen(&serde_json::json!({ "v": { "v": v } }));
        let all = |d, u, c, o| serde_json::json!({ "down": d, "up": u, "click": c, "opaque": o });
        assert_eq!(seen(all(true, true, true, false)), Some(ClickSeen::Clicked));
        assert_eq!(
            seen(all(true, true, false, false)),
            Some(ClickSeen::ReleasedOnly)
        );
        assert_eq!(
            seen(all(true, false, false, false)),
            Some(ClickSeen::InFlight)
        );
        // Over a frame the window sees nothing: not lost.
        assert_eq!(
            seen(all(false, false, false, true)),
            Some(ClickSeen::InFlight)
        );
        assert_eq!(
            seen(all(false, false, false, false)),
            Some(ClickSeen::Nothing)
        );
    }
}

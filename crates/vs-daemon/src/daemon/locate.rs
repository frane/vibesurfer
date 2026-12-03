//! `vs_engine` and `vs_locate`: calls into the page engine, and the
//! locator loop that waits for an element to be there and ready. The
//! scripts and request shapes live in `crate::locate`.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::PageHandle;

use super::audit::AuditCtx;
use super::Daemon;
use crate::error::{DaemonError, Result};
use crate::locate::{
    call_script, classify, click_seen, direct_script, offset_point, point_of, retry_delay,
    take_delay, take_script, ClickSeen, ClickSpec, FrameHop, LocateRequest, Step,
};
use crate::page_state::ViewForm;
use vs_protocol::StateToken;

/// How long a call may wait for a promise the page has not settled.
pub const PENDING_BUDGET: Duration = Duration::from_secs(60);

/// A reply meaning the document the call ran in went away (navigation).
fn gone() -> Value {
    json!({ "gone": true })
}

impl Daemon {
    /// One engine call: `body` may use the engine as `E`; its result
    /// comes back in the engine's reply shape (`v`, `e`, `u`, `sw`, `fc`,
    /// or `gone`).
    pub fn engine_call(
        &self,
        session_id: &str,
        page_id: &str,
        frame: Option<&str>,
        body: &str,
    ) -> Result<Value> {
        let shown = crate::redact::redact_string(body);
        let ctx = AuditCtx::new("vs_engine", session_id)
            .with_page(page_id)
            .with_args(
                shown.clone(),
                crate::tokens::args_hash("vs_engine", &[shown]),
            );
        self.audit_call(ctx, |ctx| {
            self.require_session(session_id)?;
            let handle = self.engine_handle_for(session_id, page_id)?;
            // A document rewritten in place (document.open) reports no
            // load; a mobile page's layout is checked before it is read.
            self.mobile_check(session_id, page_id, handle);
            let deadline = Instant::now() + PENDING_BUDGET;
            let r = self.engine_reply(
                handle,
                frame,
                &|install| call_script(body, install),
                deadline,
            )?;
            ctx.after_token = Some(self.current_token(session_id, page_id)?);
            Ok(r)
        })
    }

    /// Run a locator request. With `wait`, retry until the element is
    /// there and ready (`k: ok`), more than one matches (`k: strict`),
    /// the page throws, a handler's locator shows up (`k: handler`), or
    /// `budget` runs out (the last reply, with `timeout: true`).
    ///
    /// With `click`, a ready point is clicked with native input; the
    /// click's token and tree change come back too (see `click_located`).
    pub fn locate(
        &self,
        session_id: &str,
        page_id: &str,
        frame: Option<&str>,
        req: &LocateRequest,
        budget: Duration,
    ) -> Result<(Value, Option<(StateToken, ViewForm)>)> {
        let shown = format!(
            "{} {}",
            req.engine.get("op").and_then(Value::as_str).unwrap_or(""),
            req.engine
        );
        let ctx = AuditCtx::new("vs_locate", session_id)
            .with_page(page_id)
            .with_args(
                shown.clone(),
                crate::tokens::args_hash("vs_locate", &[shown]),
            );
        self.audit_call(ctx, |ctx| {
            self.require_session(session_id)?;
            let handle = self.engine_handle_for(session_id, page_id)?;
            let deadline = Instant::now() + budget;
            let r = self.locate_loop(handle, frame, req, deadline)?;
            let out = match req.click {
                Some(click) if r.get("k").and_then(Value::as_str) == Some("ok") => {
                    let at = (session_id, page_id, handle, frame);
                    let (r, view) = self.click_located(at, req, click, r, deadline)?;
                    (r, Some(view))
                }
                _ => (r, None),
            };
            ctx.after_token = Some(self.current_token(session_id, page_id)?);
            Ok(out)
        })
    }

    /// Click the point `found` holds, as testsurfer clicked before this
    /// moved into the daemon: native input, then focus settles the way
    /// a real press leaves it. A plain left click whose release reached
    /// the page without a click event (the page re-rendered between
    /// press and release, so the two landed on different elements) is
    /// clicked again where the element now is, twice at most. The reply
    /// gains `clicks`; the view is the last click's tree change, which
    /// only stands alone when there was one click.
    fn click_located(
        &self,
        (session_id, page_id, handle, frame): (&str, &str, PageHandle, Option<&str>),
        req: &LocateRequest,
        click: ClickSpec,
        found: Value,
        deadline: Instant,
    ) -> Result<(Value, (StateToken, ViewForm))> {
        let click = self.mobile_click(session_id, page_id, handle, click)?;
        let mut reply = found;
        let mut clicks = 0u32;
        // The page as the click left it (URL, iframes, service worker):
        // the clients' URL and frame list follow these.
        let mut after: Option<Value>;
        let view = loop {
            let (x, y) = point_of(&reply).ok_or_else(|| {
                DaemonError::Other(anyhow::anyhow!("vs_locate: clickPoint gave no point"))
            })?;
            let view = self.cursor_op(session_id, page_id, click.op_at(x, y), click.mode, false)?;
            clicks += 1;
            // Focus moves as after a real press; a failure here is the
            // page navigating away, which the click itself caused.
            after = self
                .locate_once(handle, frame, &req.with_op("settleFocus"), None, deadline)
                .ok();
            if click.opts.is_some() || clicks == 3 || !self.click_lost(handle, frame, req)? {
                break view;
            }
            let again =
                self.locate_once(handle, frame, &req.engine, req.func.as_deref(), deadline)?;
            if again.get("k").and_then(Value::as_str) != Some("ok") {
                break view;
            }
            reply = again;
        };
        if let Some(o) = reply.as_object_mut() {
            o.insert("clicks".into(), json!(clicks));
            for key in ["u", "fc", "sw"] {
                if let Some(v) = after.as_ref().and_then(|a| a.get(key)) {
                    o.insert(key.into(), v.clone());
                }
            }
        }
        Ok((reply, view))
    }

    /// Whether the last native click was lost: its release reached the
    /// page without a click event, or never reached it. The page can
    /// answer before the mouse events arrive (WebKit sends each once the
    /// last is acknowledged), so wait for the release first, up to two
    /// seconds; a busy machine (a CI runner) can drop native input
    /// outright, and a click that never arrives is clicked again.
    fn click_lost(
        &self,
        handle: PageHandle,
        frame: Option<&str>,
        req: &LocateRequest,
    ) -> Result<bool> {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let Ok(r) = self.locate_once(handle, frame, &req.with_op("clickSeen"), None, until)
            else {
                return Ok(false);
            };
            let seen = click_seen(&r);
            match seen {
                None | Some(ClickSeen::Clicked) => return Ok(false),
                Some(ClickSeen::ReleasedOnly) => return Ok(true),
                Some(ClickSeen::InFlight | ClickSeen::Nothing) => {}
            }
            if Instant::now() >= until {
                // Nothing of it arrived where the window could have seen it.
                return Ok(seen == Some(ClickSeen::Nothing));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn locate_loop(
        &self,
        handle: PageHandle,
        frame: Option<&str>,
        req: &LocateRequest,
        deadline: Instant,
    ) -> Result<Value> {
        // Why the element was last not ready, for the timeout message
        // even when the final attempt found nothing at all.
        let mut why: Option<Value> = None;
        for attempt in 0u32.. {
            for (i, chain) in req.handlers.iter().enumerate() {
                let probe = LocateRequest::handler_probe(chain);
                let seen = self.locate_once(handle, frame, &probe, None, deadline)?;
                if seen.get("k").and_then(Value::as_str) == Some("ok") && seen["v"] == json!(true) {
                    return Ok(json!({ "k": "handler", "i": i }));
                }
            }
            let reply =
                self.locate_once(handle, frame, &req.engine, req.func.as_deref(), deadline)?;
            if !req.wait || classify(&reply) == Step::Done {
                return Ok(reply);
            }
            if let Some(w) = reply.get("why") {
                why = Some(w.clone());
            }
            // The last attempt runs at the deadline, not a pause before it.
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let mut last = reply;
                if let Some(o) = last.as_object_mut() {
                    o.insert("timeout".into(), json!(true));
                    if let Some(w) = why {
                        o.entry("why").or_insert(w);
                    }
                }
                return Ok(last);
            }
            std::thread::sleep(retry_delay(attempt).min(left));
        }
        unreachable!("the attempt counter does not run out")
    }

    /// One attempt, following the chain into cross-origin frames.
    fn locate_once(
        &self,
        handle: PageHandle,
        frame: Option<&str>,
        engine: &Value,
        func: Option<&str>,
        deadline: Instant,
    ) -> Result<Value> {
        let mut frame = frame.map(str::to_string);
        let mut engine = engine.clone();
        let (mut dx, mut dy) = (0.0, 0.0);
        loop {
            let body = LocateRequest::loc_body(&engine, func);
            let pending_deadline = deadline.max(Instant::now() + Duration::from_secs(1));
            let mut reply = self.engine_reply(
                handle,
                frame.as_deref(),
                &|install| direct_script(&body, install),
                pending_deadline,
            )?;
            let Some(hop) = FrameHop::from_reply(&reply) else {
                offset_point(&mut reply, dx, dy);
                return Ok(reply);
            };
            engine = hop.rest_of(&engine);
            dx += hop.x;
            dy += hop.y;
            frame = Some(hop.url);
        }
    }

    /// Evaluate `script(install)`, installing the engine when the
    /// document has none yet, then collect a parked promise result.
    fn engine_reply(
        &self,
        handle: PageHandle,
        frame: Option<&str>,
        script: &dyn Fn(bool) -> String,
        deadline: Instant,
    ) -> Result<Value> {
        let mut r = self.engine_eval(handle, frame, &script(false))?;
        if r.get("noengine").is_some() {
            r = self.engine_eval(handle, frame, &script(true))?;
        }
        for attempt in 0u32.. {
            let Some(id) = r.get("p").and_then(Value::as_u64) else {
                break;
            };
            if Instant::now() >= deadline {
                return Err(DaemonError::Engine(
                    vs_engine_webkit::EngineError::Timeout {
                        budget: PENDING_BUDGET,
                        primitive: "engine",
                        detail: "the page did not settle a promise",
                    },
                ));
            }
            std::thread::sleep(take_delay(attempt));
            r = self.engine_eval(handle, frame, &take_script(id))?;
        }
        if r.is_null() || r.get("noengine").is_some() {
            return Ok(gone());
        }
        Ok(r)
    }

    /// Evaluate `script` in the page (or the subframe with URL `frame`)
    /// and parse the JSON value it yields. The engine catches what the
    /// client's code throws, so an error here is in the script itself
    /// (a body that does not parse), answered as the engine answers one.
    fn engine_eval(&self, handle: PageHandle, frame: Option<&str>, script: &str) -> Result<Value> {
        let r = match frame {
            Some(f) => self.inner.engine.eval_js_in_frame(handle, f, script)?,
            None => self.inner.engine.eval_js(handle, script)?,
        };
        Ok(match r {
            EvalResult::Ok { value, .. } => serde_json::from_str(&value).unwrap_or(Value::Null),
            EvalResult::Thrown { kind, message } => {
                json!({ "e": { "name": kind, "message": message } })
            }
            EvalResult::Syntax { message } => {
                json!({ "e": { "name": "SyntaxError", "message": message } })
            }
        })
    }
}

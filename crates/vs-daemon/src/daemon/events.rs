//! Page events for test clients (`vs_events on|off`).
//!
//! An events session's pages carry the page shims (engine/shims): they
//! queue console messages, page errors, the document lifecycle, binding
//! calls, WebSocket, worker and file chooser events in `window.__ts`.
//! A pump thread drains each page's queue and puts what it finds on the
//! session's `vs_net_poll` stream, next to the network events:
//!
//! ```text
//! ev <page> <base64 JSON array of events>
//! rq <page> <base64 JSON array of held fetch/XHR rows>
//! ```
//!
//! so a client reads one stream and never polls a page itself. Answers
//! (a binding's result, a held request's decision) go back as engine
//! calls (`window.__ts.settle(id, d)`).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::PageHandle;

use super::audit::AuditCtx;
use super::Daemon;
use crate::error::{DaemonError, Result};
use crate::locate::SHIMS_JS;
use crate::net::SessionNet;

/// How often the pump drains each events page.
const PUMP_TICK: Duration = Duration::from_millis(15);

const TAKE: &str = "JSON.stringify(window.__ts && window.__ts.take ? window.__ts.take() : null)";

impl Daemon {
    pub(crate) fn session_has_events(&self, session_id: &str) -> bool {
        self.inner
            .sessions
            .lock()
            .expect("poisoned")
            .get(session_id)
            .is_some_and(|s| s.events)
    }

    /// Turn page events on or off for an intercepting session. On
    /// installs the shims in its open pages and every later one.
    pub fn set_events(&self, session_id: &str, on: bool) -> Result<()> {
        let ctx = AuditCtx::new("vs_events", session_id).with_args(
            if on { "on" } else { "off" }.into(),
            crate::tokens::args_hash("vs_events", &[on.to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            let pages: Vec<(String, PageHandle)> = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let s = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
                if !s.intercept {
                    return Err(DaemonError::Other(anyhow::anyhow!(
                        "vs_events: needs an --intercept session"
                    )));
                }
                let was = s.events;
                s.events = on;
                if !on || was {
                    return Ok(());
                }
                s.pages
                    .values_mut()
                    .filter_map(|p| {
                        p.init_scripts.push(SHIMS_JS.to_string());
                        p.engine_handle.map(|h| (p.id.clone(), h))
                    })
                    .collect()
            };
            for (_, handle) in pages {
                self.inner.engine.add_init_script(handle, SHIMS_JS)?;
                // The current document too; the shims skip a second install.
                let _ = self.inner.engine.eval_js(handle, SHIMS_JS);
            }
            Ok(())
        })
    }

    /// One pump pass: drain every events page of every events session.
    fn pump(&self) {
        let targets: Vec<(String, PageHandle, Arc<SessionNet>)> = {
            let sessions = self.inner.sessions.lock().expect("poisoned");
            sessions
                .values()
                .filter(|s| s.events)
                .filter_map(|s| s.net.clone().map(|net| (s, net)))
                .flat_map(|(s, net)| {
                    s.pages.values().filter_map(move |p| {
                        p.engine_handle.map(|h| (p.id.clone(), h, net.clone()))
                    })
                })
                .collect()
        };
        for (page_id, handle, net) in targets {
            let Ok(EvalResult::Ok { value, .. }) = self.inner.engine.eval_js(handle, TAKE) else {
                continue;
            };
            let Ok(Value::Object(got)) = serde_json::from_str::<Value>(&value) else {
                continue;
            };
            for (key, tag) in [("ev", "ev"), ("q", "rq")] {
                if let Some(items) = got
                    .get(key)
                    .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(items.to_string());
                    net.push_line(format!("{tag} {page_id} {b64}\n"));
                }
            }
        }
    }
}

/// Start the pump. Weak, like the reaper, so it never keeps the daemon alive.
pub(crate) fn spawn(daemon: &Daemon) {
    let weak = std::sync::Arc::downgrade(&daemon.inner);
    let _ = std::thread::Builder::new()
        .name("vs-events".into())
        .spawn(move || loop {
            std::thread::sleep(PUMP_TICK);
            let Some(inner) = weak.upgrade() else { break };
            Daemon { inner }.pump();
        });
}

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

use std::collections::{HashMap, HashSet};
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
/// Downloads are checked every this many ticks (about 100 ms).
const DOWNLOAD_EVERY: u64 = 7;

const TAKE: &str = "JSON.stringify(window.__ts && window.__ts.take ? window.__ts.take() : null)";

impl Daemon {
    /// Turn page events on or off for a session. On installs the shims
    /// in its open pages and every later one; a session without the
    /// proxy gets an event stream of its own.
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
                if on {
                    s.event_stream(self)?;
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
    /// With `downloads`, also report the files pages saved since the last look.
    fn pump(&self, downloads: Option<&mut HashMap<String, HashSet<u64>>>) {
        let targets = self.event_pages(None);
        if let Some(seen) = downloads {
            seen.retain(|page, _| targets.iter().any(|(_, p, _, _)| p == page));
            for (_, page_id, handle, net) in &targets {
                self.report_downloads(
                    page_id,
                    *handle,
                    net,
                    seen.entry(page_id.clone()).or_default(),
                );
            }
        }
        let _turn = self.inner.pump.lock().expect("poisoned");
        for (session_id, page_id, handle, net) in targets {
            self.drain_page(&session_id, &page_id, handle, &net);
        }
    }

    /// `vs_events sync <token>`: take every page queue of the session
    /// now, then queue `sync <token>`. A client that has read that line
    /// has read every event its pages had raised when it asked.
    pub fn sync_events(&self, session_id: &str, token: &str) -> Result<()> {
        let net = self.stream_for(session_id)?;
        let _turn = self.inner.pump.lock().expect("poisoned");
        for (sid, page_id, handle, net) in self.event_pages(Some(session_id)) {
            self.drain_page(&sid, &page_id, handle, &net);
        }
        net.push_line(format!("sync {token}\n"));
        Ok(())
    }

    /// The pages of events sessions (of `only`, when given) with their streams.
    fn event_pages(
        &self,
        only: Option<&str>,
    ) -> Vec<(String, String, PageHandle, Arc<SessionNet>)> {
        let sessions = self.inner.sessions.lock().expect("poisoned");
        sessions
            .iter()
            .filter(|(sid, s)| s.events && only.is_none_or(|o| o == sid.as_str()))
            .filter_map(|(sid, s)| s.net.clone().map(|net| (sid, s, net)))
            .flat_map(|(sid, s, net)| {
                s.pages.values().filter_map(move |p| {
                    p.engine_handle
                        .map(|h| (sid.clone(), p.id.clone(), h, net.clone()))
                })
            })
            .collect()
    }

    /// Take one page's queue and put it on the stream.
    fn drain_page(&self, session_id: &str, page_id: &str, handle: PageHandle, net: &SessionNet) {
        let Ok(EvalResult::Ok { value, .. }) = self.inner.engine.eval_js(handle, TAKE) else {
            return;
        };
        let Ok(Value::Object(got)) = serde_json::from_str::<Value>(&value) else {
            return;
        };
        let events = got.get("ev").and_then(Value::as_array);
        if let Some(ev) = events {
            self.trace_console(session_id, page_id, ev);
        }
        let loaded = events.is_some_and(|a| a.iter().any(|e| e["t"] == "domcontentloaded"));
        if loaded {
            self.mobile_document(session_id, page_id, handle);
            if self.emulates_media(session_id, page_id) {
                // Off the pump: it fetches the sheets over the network.
                let d = self.clone();
                let (s, p) = (session_id.to_string(), page_id.to_string());
                let _ = std::thread::Builder::new()
                    .name("vs-sheets".into())
                    .spawn(move || d.adopt_sheets(&s, &p, handle));
            }
        }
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

impl Daemon {
    /// `download <page> <id> <base64 name> <size> <base64 mime> <base64 url> [err=<base64 why>]`
    /// for each finished capture of the page not reported yet.
    fn report_downloads(
        &self,
        page_id: &str,
        handle: PageHandle,
        net: &SessionNet,
        seen: &mut HashSet<u64>,
    ) {
        let Ok(entries) = self.inner.engine.download_list(handle) else {
            return;
        };
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        for e in entries.into_iter().filter(|e| e.done) {
            if !seen.insert(e.id) {
                continue;
            }
            let err = e
                .error
                .as_deref()
                .map(|w| format!(" err={}", b64(w)))
                .unwrap_or_default();
            net.push_line(format!(
                "download {page_id} {} {} {} {} {}{err}\n",
                e.id,
                b64(&e.filename),
                e.size,
                b64(&e.mime),
                b64(&e.url)
            ));
        }
    }
}

/// Start the pump. Weak, like the reaper, so it never keeps the daemon alive.
pub(crate) fn spawn(daemon: &Daemon) {
    let weak = std::sync::Arc::downgrade(&daemon.inner);
    let _ = std::thread::Builder::new()
        .name("vs-events".into())
        .spawn(move || {
            let mut seen: HashMap<String, HashSet<u64>> = HashMap::new();
            for tick in 0u64.. {
                std::thread::sleep(PUMP_TICK);
                let Some(inner) = weak.upgrade() else { break };
                // Downloads every few ticks: a capture list read is the costlier call.
                let downloads = (tick % DOWNLOAD_EVERY == 0).then_some(&mut seen);
                Daemon { inner }.pump(downloads);
            }
        });
}

//! `vs_clock <base64 JSON op>`: Playwright's Clock for test clients.
//! `clock.js` fakes Date, timers, animation frames and performance.now
//! in the page; each op is applied to the open documents, and the ones
//! that set the clock up (`install`, `fixed`, `system`) also run at the
//! start of every later document, so a navigation keeps the clock. For
//! the session's pages, or one page with `--page`.

use serde_json::Value;
use vs_engine_webkit::PageHandle;

use super::audit::AuditCtx;
use super::emulate::call;
use super::Daemon;
use crate::error::{DaemonError, Result};

const CLOCK_JS: &str = include_str!("clock.js");

const KINDS: &[&str] = &[
    "install",
    "fastForward",
    "runFor",
    "pauseAt",
    "resume",
    "fixed",
    "system",
];
/// Ops later documents replay.
const PERSIST: &[&str] = &["install", "fixed", "system"];

/// Whether `scripts` install the clock (an `install` op among them).
fn installs(scripts: &[String]) -> bool {
    scripts
        .iter()
        .any(|s| s.contains(r#"__tsClock"#) && s.contains(r#"({"kind":"install""#))
}

impl Daemon {
    pub fn clock(&self, session_id: &str, page_id: Option<&str>, op: &Value) -> Result<()> {
        let shown = op.to_string();
        let mut ctx = AuditCtx::new("vs_clock", session_id).with_args(
            shown.clone(),
            crate::tokens::args_hash("vs_clock", &[shown]),
        );
        if let Some(p) = page_id {
            ctx = ctx.with_page(p);
        }
        self.audit_call(ctx, |_ctx| {
            let kind = op.get("kind").and_then(Value::as_str).unwrap_or_default();
            if !KINDS.contains(&kind) {
                return Err(DaemonError::BadRequest(format!(
                    "vs_clock: unknown kind {kind:?} ({})",
                    KINDS.join("|")
                )));
            }
            let persist = PERSIST.contains(&kind);
            let script = call(CLOCK_JS, op);
            let pages: Vec<(String, PageHandle)> = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let s = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
                // Pausing a clock nobody installed installs it first, as Playwright does.
                if kind == "pauseAt" {
                    let installed = match page_id {
                        Some(id) => s.pages.get(id).is_some_and(|p| installs(&p.init_scripts)),
                        None => installs(&s.emulation_scripts),
                    };
                    if !installed {
                        drop(sessions);
                        self.clock(
                            session_id,
                            page_id,
                            &serde_json::json!({ "kind": "install" }),
                        )?;
                        return self.clock(session_id, page_id, op);
                    }
                }
                if persist && page_id.is_none() {
                    s.emulation_scripts.push(script.clone());
                }
                let mut out = Vec::new();
                for p in s.pages.values_mut() {
                    if page_id.is_some_and(|id| id != p.id) {
                        continue;
                    }
                    if let Some(h) = p.engine_handle {
                        out.push((p.id.clone(), h));
                    }
                    if persist {
                        p.init_scripts.push(script.clone());
                    }
                }
                if let Some(id) = page_id {
                    if out.is_empty() && !s.pages.contains_key(id) {
                        return Err(DaemonError::UnknownPage(id.to_string()));
                    }
                }
                out
            };
            if persist {
                self.install(session_id, &pages, &[script], false)
            } else {
                for (_, h) in pages {
                    let _ = self.inner.engine.eval_js(h, &script);
                }
                Ok(())
            }
        })
    }
}

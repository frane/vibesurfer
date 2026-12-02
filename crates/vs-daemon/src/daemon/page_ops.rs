//! Page operations: `vs_view`, `vs_read`, `vs_act`, `vs_find`, `vs_wait`,
//! `vs_status`.

use std::time::Duration;

use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::WaitCondition as EngineWait;
use vs_protocol::{Ref, StateToken, Warning, WarningCode};

use super::audit::AuditCtx;
use super::responses::{
    ActCall, ActResponse, FindHit, FindResponse, ReadResponse, StatusResponse, ViewResponse,
    WaitResponse,
};
use super::{cut_labels, render_subtree_text, Daemon, LABEL_CAP};
use crate::error::{DaemonError, Result};
use crate::tokens;

impl Daemon {
    pub fn view(&self, session_id: &str, page_id: &str, force_full: bool) -> Result<ViewResponse> {
        let ctx = AuditCtx::new("vs_view", session_id)
            .with_page(page_id)
            .with_args(String::new(), tokens::args_hash("vs_view", &[]));
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let (tree, console) = self.inner.engine.snapshot_with_console(engine_handle)?;
            // Read the challenge state off the fresh snapshot, before
            // it is diffed away. On a delta view the challenge node is
            // usually unchanged and so absent from the body, but the
            // page is still gated — the warning has to come from the
            // snapshot, not from what we happen to be emitting.
            let challenge = first_challenge(&tree);
            let (token, form) = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                    .pages
                    .get_mut(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                if force_full {
                    page.invalidate_baseline();
                }
                page.apply_snapshot(tree)
            };
            ctx.after_token = Some(token);
            let mut store = self.inner.store.lock().expect("poisoned");
            store.update_page_token(page_id, &token.to_string(), "engine", None)?;
            drop(store);
            // `? captcha_visible <provider> <state>` — reserved in the
            // protocol since M0 and never implemented until now. A
            // page whose bot check did not render looks exactly like a
            // page with a working form: the agent fills it, submits,
            // and the server refuses. Say so out loud instead.
            let mut warnings = Vec::new();
            if let Some((provider, state)) = challenge {
                if state != "solved" {
                    warnings.push(vs_protocol::Warning::with_args(
                        vs_protocol::WarningCode::CaptchaVisible,
                        vec![provider, state],
                    ));
                }
            }
            Ok(ViewResponse {
                token,
                form,
                warnings,
                console,
            })
        })
    }

    pub fn read(&self, session_id: &str, page_id: &str, r: Ref) -> Result<ReadResponse> {
        let ctx = AuditCtx::new("vs_read", session_id)
            .with_page(page_id)
            .with_args(
                r.to_string(),
                tokens::args_hash("vs_read", &[r.to_string()]),
            );
        self.audit_call(ctx, |ctx| {
            let (token, handle, cut) = {
                let sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                    .pages
                    .get(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                let node = page.find_node(r).ok_or(DaemonError::UnknownRef(r.0))?;
                let mut cut = Vec::new();
                cut_labels(node, &mut cut);
                (
                    page.last_token.unwrap_or(StateToken::ZERO),
                    page.engine_handle,
                    cut,
                )
            };
            // The tree caps a label at LABEL_CAP characters; read is
            // the full text, so fetch whatever was cut from the page.
            let full = match handle {
                Some(h) if !cut.is_empty() => self.full_texts(h, &cut),
                _ => std::collections::HashMap::new(),
            };
            let body = {
                let sessions = self.inner.sessions.lock().expect("poisoned");
                let node = sessions
                    .get(session_id)
                    .and_then(|s| s.pages.get(page_id))
                    .and_then(|p| p.find_node(r))
                    .ok_or(DaemonError::UnknownRef(r.0))?;
                render_subtree_text(node, &full)
            };
            ctx.before_token = Some(token);
            ctx.after_token = Some(token);
            Ok(ReadResponse { token, body })
        })
    }

    pub fn act(&self, call: ActCall) -> Result<ActResponse> {
        let ActCall {
            session_id,
            page_id,
            target,
            action,
            before_token,
            args_hash,
            args_redacted,
            group_label,
            mode,
        } = call;
        let ctx = AuditCtx::new("vs_act", &session_id)
            .with_page(&page_id)
            .with_args(args_redacted, args_hash.clone())
            .with_before(before_token)
            .with_group(group_label);
        self.audit_call(ctx, |ctx| {
            // Hold the page's mutation lock across the whole
            // check-then-act window so a concurrent act with the same
            // before_token can't slip between the stale-token check
            // and the engine call.
            let mutate_lock = self.mutate_lock_for(&session_id, &page_id)?;
            let _mutate_guard = mutate_lock.lock().expect("poisoned");
            let engine_handle = self.engine_handle_for(&session_id, &page_id)?;
            let current_token = self.current_token(&session_id, &page_id)?;
            if current_token != before_token {
                return Err(DaemonError::StaleToken {
                    current: current_token,
                    reason: "mutate",
                });
            }
            let now = vs_store::epoch_secs();
            let store = self.inner.store.lock().expect("poisoned");
            let cached = store.lookup_idempotent(
                &page_id,
                &before_token.to_string(),
                &args_hash,
                now,
                vs_store::IDEMPOTENCY_TTL_SECS,
            )?;
            drop(store);

            if let Some(cached) = cached {
                let token = cached
                    .after_token
                    .as_deref()
                    .and_then(|s| s.parse::<StateToken>().ok())
                    .unwrap_or(StateToken::ZERO);
                ctx.idempotency_hit = true;
                ctx.after_token = Some(token);
                ctx.result_summary = Some("idem".into());
                return Ok(ActResponse {
                    token,
                    form: crate::page_state::ViewForm::NoChange,
                    warnings: vec![Warning::new(WarningCode::IdempotentHit)],
                });
            }

            // Acting on a ref the last snapshot marked hidden (0x0 or
            // invisible) usually means the agent picked a dead
            // duplicate — the click still dispatches (JS path), but
            // warn so the agent knows to re-aim if nothing happens.
            let mut warnings = Vec::new();
            let vs_engine_webkit::ActTarget::Ref(r) = &target;
            let hidden = {
                let sessions = self.inner.sessions.lock().expect("poisoned");
                sessions
                    .get(&session_id)
                    .and_then(|s| s.pages.get(&page_id))
                    .and_then(|p| p.find_node(*r))
                    .is_some_and(|n| n.attrs.get("hid").is_some_and(|v| v == "1"))
            };
            if hidden {
                warnings.push(Warning::with_args(
                    WarningCode::HiddenTarget,
                    vec![format!("ref={}", r.0)],
                ));
            }
            let tree = self
                .inner
                .engine
                .act_and_snapshot(engine_handle, target, action, mode)?;
            let (token, form) = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get_mut(&session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.clone()))?
                    .pages
                    .get_mut(&page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.clone()))?;
                page.apply_snapshot(tree)
            };
            ctx.after_token = Some(token);

            let mut store = self.inner.store.lock().expect("poisoned");
            store.update_page_token(&page_id, &token.to_string(), "engine", None)?;
            drop(store);

            Ok(ActResponse {
                token,
                form,
                warnings,
            })
        })
    }

    pub fn find(&self, session_id: &str, query: &str) -> Result<FindResponse> {
        let ctx = AuditCtx::new("vs_find", session_id).with_args(
            query.to_string(),
            tokens::args_hash("vs_find", &[query.to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            let mut hits = Vec::new();
            let sessions = self.inner.sessions.lock().expect("poisoned");
            let s = sessions
                .get(session_id)
                .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
            for (page_id, page) in &s.pages {
                if let Some(tree) = &page.last_tree {
                    for node in tree {
                        if node.label.contains(query) {
                            hits.push(FindHit {
                                page_id: page_id.clone(),
                                r: node.r,
                                role: node.role.to_string(),
                                label: node.label.clone(),
                            });
                        }
                    }
                }
            }
            Ok(FindResponse { hits })
        })
    }

    /// Apply a fresh engine snapshot to the page, advance its delta
    /// baseline, persist the new token, and return (token, delta).
    /// Every returned token is therefore a valid pre-image and every
    /// caller advances the baseline. Shared by wait; act and cursor_op
    /// inline the same steps.
    fn advance_baseline(
        &self,
        session_id: &str,
        page_id: &str,
        tree: vs_protocol::Tree,
    ) -> Result<(StateToken, crate::page_state::ViewForm)> {
        let (token, form) = {
            let mut sessions = self.inner.sessions.lock().expect("poisoned");
            let page = sessions
                .get_mut(session_id)
                .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                .pages
                .get_mut(page_id)
                .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
            page.apply_snapshot(tree)
        };
        let mut store = self.inner.store.lock().expect("poisoned");
        store.update_page_token(page_id, &token.to_string(), "engine", None)?;
        drop(store);
        Ok((token, form))
    }

    pub fn wait(
        &self,
        session_id: &str,
        page_id: &str,
        cond: EngineWait,
        budget: Duration,
    ) -> Result<WaitResponse> {
        let ctx = AuditCtx::new("vs_wait", session_id)
            .with_page(page_id)
            .with_args(String::new(), tokens::args_hash("vs_wait", &[]));
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            // `token-change` is daemon-anchored: it means "the state
            // token differs from the last one this page handed out",
            // not "a mutation fired after this wait started". A JS
            // MutationObserver cannot express that — it misses changes
            // that land between the action and the wait, and its state
            // dies with the document on navigation (the biggest change
            // of all). So poll real snapshots and compare real tokens.
            if matches!(cond, EngineWait::TokenChange) {
                let (baseline, url) = {
                    let sessions = self.inner.sessions.lock().expect("poisoned");
                    let page = sessions
                        .get(session_id)
                        .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                        .pages
                        .get(page_id)
                        .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                    (page.last_token, page.url.clone())
                };
                let deadline = std::time::Instant::now() + budget;
                let poll = Duration::from_millis(250);
                loop {
                    let tree = self.inner.engine.snapshot(engine_handle)?;
                    let token = tokens::compute(&tree, &url, page_id);
                    if baseline != Some(token) {
                        let (token, _form) = self.advance_baseline(session_id, page_id, tree)?;
                        ctx.after_token = Some(token);
                        return Ok(WaitResponse { token });
                    }

                    if std::time::Instant::now() + poll > deadline {
                        return Err(DaemonError::Engine(
                            vs_engine_webkit::EngineError::Timeout {
                                budget,
                                primitive: "wait",
                                detail: "",
                            },
                        ));
                    }
                    std::thread::sleep(poll);
                }
            }
            self.inner.engine.wait(engine_handle, cond, budget)?;
            let tree = self.inner.engine.snapshot(engine_handle)?;
            let (token, _form) = self.advance_baseline(session_id, page_id, tree)?;
            ctx.after_token = Some(token);
            Ok(WaitResponse { token })
        })
    }

    /// Single-block summary: open pages, recent actions, total counts.
    /// `session_id_opt = None` returns a workspace-wide summary.
    pub fn status(&self, session_id_opt: Option<&str>) -> Result<StatusResponse> {
        let ctx = AuditCtx::new("vs_status", session_id_opt.unwrap_or("(none)"))
            .with_args(String::new(), tokens::args_hash("vs_status", &[]));
        self.audit_call(ctx, |_ctx| {
            let body = self.render_status(session_id_opt)?;
            Ok(StatusResponse { body })
        })
    }

    fn render_status(&self, session_id_opt: Option<&str>) -> Result<String> {
        use std::fmt::Write as _;
        if let Some(sid) = session_id_opt {
            self.refresh_urls(sid);
        }
        let mut out = String::new();
        // Daemon identity line: version + protocol level + the
        // capability flags a client can auto-negotiate (so testsurfer
        // et al. can enable actDeltas / clickVia without pinning to a
        // hardcoded daemon version). Always first, both modes.
        writeln!(
            out,
            "daemon\tversion={}\tproto=1\tflags=actDeltas,clickVia,wheel,cookies,clickOptions,zoom,webm,drop,locate,events,emulate,request,clock,aria,har,trace",
            env!("CARGO_PKG_VERSION")
        )
        .ok();
        let sessions = self.inner.sessions.lock().expect("poisoned");
        if let Some(sid) = session_id_opt {
            let s = sessions
                .get(sid)
                .ok_or_else(|| DaemonError::UnknownSession(sid.to_string()))?;
            writeln!(
                out,
                "session\t{sid}\tpages={}\tlive={}{}",
                s.pages.len(),
                live_pages(s),
                isolated_tag(s)
            )
            .ok();
            for (page_id, page) in &s.pages {
                let token = page.last_token.map(|t| t.to_string()).unwrap_or_default();
                writeln!(
                    out,
                    "page\t{page_id}\turl={}\ttoken={token}\tlive={}\tidle={}s",
                    page.url,
                    u8::from(page.engine_handle.is_some()),
                    page.last_touched.elapsed().as_secs()
                )
                .ok();
            }
        } else {
            // `live` is the number that costs: every live page is a web
            // view and its processes. Workspaces reached 48 sessions
            // and 162 pages on a machine nobody could work on, and
            // `sessions=48` on its own read as an ordinary number.
            let pages: usize = sessions.values().map(|s| s.pages.len()).sum();
            let live: usize = sessions.values().map(live_pages).sum();
            writeln!(
                out,
                "workspace\tsessions={}\tpages={pages}\tlive={live}",
                sessions.len()
            )
            .ok();
            for (id, s) in sessions.iter() {
                writeln!(
                    out,
                    "session\t{id}\tpages={}\tlive={}\tidle={}s{}",
                    s.pages.len(),
                    live_pages(s),
                    s.last_touched.elapsed().as_secs(),
                    isolated_tag(s)
                )
                .ok();
            }
        }
        Ok(out)
    }

    /// `vs_init_script`: run `source` at document start in every later
    /// document of the page. Kept on the page so a rebuilt web view
    /// gets it again. The audit row records the size, not the source.
    pub fn add_init_script(
        &self,
        session_id: &str,
        page_id: &str,
        source: &str,
    ) -> Result<StateToken> {
        let summary = format!("{} bytes", source.len());
        let ctx = AuditCtx::new("vs_init_script", session_id)
            .with_page(page_id)
            .with_args(
                summary.clone(),
                crate::tokens::args_hash("vs_init_script", &[summary]),
            );
        self.audit_call(ctx, |ctx| {
            self.require_session(session_id)?;
            let handle = self.engine_handle_for(session_id, page_id)?;
            self.inner.engine.add_init_script(handle, source)?;
            {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                if let Some(page) = sessions
                    .get_mut(session_id)
                    .and_then(|s| s.pages.get_mut(page_id))
                {
                    page.init_scripts.push(source.to_string());
                }
            }
            let token = self.current_token(session_id, page_id)?;
            ctx.after_token = Some(token);
            Ok(token)
        })
    }
}

/// Trailing `\tisolated` / `\tintercept` fields for a session's status
/// row.
fn isolated_tag(s: &crate::daemon::SessionState) -> &'static str {
    match (s.isolated, s.intercept) {
        (false, false) => "",
        (true, false) => "\tisolated",
        (false, true) => "\tintercept",
        (true, true) => "\tisolated\tintercept",
    }
}

/// How many of a session's pages still hold a web view. The rest are
/// dormant: rows the daemon can rebuild on demand, costing nothing.
fn live_pages(s: &crate::daemon::SessionState) -> usize {
    s.pages
        .values()
        .filter(|p| p.engine_handle.is_some())
        .count()
}

/// First bot-challenge node in `tree`, as `(provider, state)`.
///
/// The walker tags challenge widgets with `challenge=<provider>:<state>`
/// (see `snapshot_dom_walker.js`); this just finds one. Depth-first and
/// short-circuiting — a page has at most a couple of these, and we only
/// need to know whether one is outstanding.
fn first_challenge(tree: &vs_protocol::Tree) -> Option<(String, String)> {
    fn walk(node: &vs_protocol::Node) -> Option<(String, String)> {
        if let Some(v) = node.attrs.get("challenge") {
            let (provider, state) = v.split_once(':')?;
            return Some((provider.to_string(), state.to_string()));
        }
        node.children.iter().find_map(walk)
    }
    tree.roots.iter().find_map(walk)
}

/// `vs_read` returns at most this many characters of one node's text.
const READ_CAP: usize = 100_000;

impl Daemon {
    /// The uncut text of each ref in `refs`, from the live page. A ref
    /// whose text no longer starts with its cached label (the page
    /// changed since the last view) keeps the cached label.
    fn full_texts(
        &self,
        handle: vs_engine_webkit::PageHandle,
        refs: &[Ref],
    ) -> std::collections::HashMap<Ref, String> {
        let list = refs
            .iter()
            .map(|r| r.0.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let js = format!(
            "JSON.stringify([{list}].map(function(r){{return window.__vsFullText?window.__vsFullText(r):null}}))"
        );
        let Ok(EvalResult::Ok { value, .. }) = self.inner.engine.eval_js(handle, &js) else {
            return std::collections::HashMap::new();
        };
        let texts: Vec<Option<String>> = serde_json::from_str(&value).unwrap_or_default();
        let sessions = self.inner.sessions.lock().expect("poisoned");
        let labels: std::collections::HashMap<Ref, String> = sessions
            .values()
            .flat_map(|s| s.pages.values())
            .filter(|p| p.engine_handle == Some(handle))
            .flat_map(|p| {
                refs.iter()
                    .filter_map(|r| p.find_node(*r).map(|n| (*r, n.label.clone())))
            })
            .collect();
        drop(sessions);
        refs.iter()
            .zip(texts)
            .filter_map(|(r, t)| {
                let t = t?;
                let cached = labels.get(r)?;
                if t.chars().count() < LABEL_CAP || !t.starts_with(cached.trim_end()) {
                    return None;
                }
                Some((*r, cap_text(&t)))
            })
            .collect()
    }
}

/// Cut `t` at [`READ_CAP`] characters, saying so.
fn cap_text(t: &str) -> String {
    let n = t.chars().count();
    if n <= READ_CAP {
        return t.to_string();
    }
    let head: String = t.chars().take(READ_CAP).collect();
    format!("{head} [cut at {READ_CAP} of {n} characters]")
}

impl Daemon {
    /// Re-read each live page's URL. `page.url` is set by open and
    /// goto; a click that navigates in place leaves it behind, and
    /// status showed the previous document. Dormant pages keep the last
    /// URL they had.
    fn refresh_urls(&self, session_id: &str) {
        let live: Vec<(String, vs_engine_webkit::PageHandle)> = {
            let sessions = self.inner.sessions.lock().expect("poisoned");
            let Some(s) = sessions.get(session_id) else {
                return;
            };
            s.pages
                .iter()
                .filter_map(|(id, p)| p.engine_handle.map(|h| (id.clone(), h)))
                .collect()
        };
        for (page_id, handle) in live {
            let Ok(EvalResult::Ok { value, .. }) = self
                .inner
                .engine
                .eval_js(handle, "JSON.stringify(location.href)")
            else {
                continue;
            };
            let Ok(url) = serde_json::from_str::<String>(&value) else {
                continue;
            };
            if url.is_empty() || url == "about:blank" {
                continue;
            }
            let mut sessions = self.inner.sessions.lock().expect("poisoned");
            if let Some(p) = sessions
                .get_mut(session_id)
                .and_then(|s| s.pages.get_mut(&page_id))
            {
                p.url = url;
            }
        }
    }
}

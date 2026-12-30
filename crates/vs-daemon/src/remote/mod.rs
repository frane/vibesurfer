//! Callers over the network (`vs serve --http`).
//!
//! Every request from a remote caller goes through
//! [`Daemon::dispatch_remote`] before it reaches a handler. Local
//! callers (the socket) never do, and keep today's behaviour. The rules
//! live here, in the daemon, so no HTTP door can skip them:
//!
//! - **Allowlist.** A primitive without a [`Class`] is refused. A test
//!   reads the dispatch table and fails when a primitive has none.
//! - **Ownership.** A session belongs to the principal (token name)
//!   that opened it. Another principal's session or page answers
//!   `NOT_FOUND`, the same as a missing one.
//! - **Isolation and egress.** Remote sessions are always isolated and
//!   their traffic goes through a proxy that enforces the egress policy
//!   (see `crate::net::egress`).
//! - **Files.** Path arguments are bare names inside the session's own
//!   directory; replies that name a file give it from there.
//! - **Limits.** Sessions, pages and concurrent requests per principal.

mod files;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use vs_protocol::{Envelope, ErrorCode, Request, ResponseHead, Warning, WarningCode};

use crate::daemon::Daemon;
use crate::error::DaemonError;
use crate::net::egress::Policy;

pub use files::FileError;

/// Limits for remote callers. `vs serve` flags set them.
#[derive(Debug, Clone)]
pub struct Limits {
    pub sessions_per_principal: usize,
    pub pages_per_principal: usize,
    pub pages_total: usize,
    pub session_lifetime: Duration,
    pub concurrent_per_principal: usize,
    pub file_quota: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sessions_per_principal: 8,
            pages_per_principal: 16,
            pages_total: 32,
            session_lifetime: Duration::from_secs(3600),
            concurrent_per_principal: 8,
            file_quota: 256 * 1024 * 1024,
        }
    }
}

/// How the daemon serves remote callers.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub egress: Policy,
    pub limits: Limits,
    /// Session directories live under `<files_root>/<principal>/<session>`.
    pub files_root: PathBuf,
    /// Allow `vs_debug_crash` (container tests only).
    pub debug: bool,
}

pub(crate) struct RemoteState {
    pub(crate) cfg: RemoteConfig,
    pub(crate) egress: Arc<Policy>,
    inflight: Mutex<HashMap<String, usize>>,
}

impl RemoteState {
    pub(crate) fn new(cfg: RemoteConfig) -> Self {
        Self {
            egress: Arc::new(cfg.egress.clone()),
            cfg,
            inflight: Mutex::new(HashMap::new()),
        }
    }
}

/// How a reply names a file the call wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The bare name; the client fetches it from the files endpoint.
    Name,
    /// The absolute path inside the session directory. For doors that
    /// run in the daemon's process and read the file themselves (MCP
    /// over HTTP inlines images).
    Path,
}

/// A remote caller: the principal its token names.
#[derive(Debug, Clone)]
pub struct Caller {
    pub principal: String,
    pub delivery: Delivery,
}

impl Caller {
    #[must_use]
    pub fn new(principal: impl Into<String>, delivery: Delivery) -> Self {
        Self {
            principal: principal.into(),
            delivery,
        }
    }
}

/// What remote callers may do with a primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// Allowed on the caller's own sessions.
    Owned,
    /// Allowed on own sessions; path arguments and replies are confined
    /// to the session directory.
    Files,
    /// Refused over the network, with the reason in the error.
    Refused(&'static str),
}

/// The remote class of `primitive`; `None` refuses it too.
pub(crate) fn class(primitive: &str) -> Option<Class> {
    use Class::{Files, Owned, Refused};
    Some(match primitive {
        "vs_session_open" | "vs_session_close" | "vs_open" | "vs_goto" | "vs_init_script"
        | "vs_close" | "vs_view" | "vs_read" | "vs_act" | "vs_find" | "vs_wait" | "vs_status"
        | "vs_extract" | "vs_mark" | "vs_annotate" | "vs_log" | "vs_skill" | "vs_viewport"
        | "vs_layout" | "vs_inspect" | "vs_engine" | "vs_locate" | "vs_aria" | "vs_events"
        | "vs_emulate" | "vs_clock" | "vs_move_to" | "vs_click_at" | "vs_hover_at" | "vs_wheel"
        | "vs_drag" | "vs_mouse_down" | "vs_mouse_up" | "vs_type" | "vs_cookies" | "vs_request"
        | "vs_net_poll" | "vs_net_route" | "vs_net_continue" | "vs_net_fulfill"
        | "vs_net_abort" | "vs_net_dialog" | "vs_net_fetch" | "vs_net_body" => Owned,
        "vs_capture" | "vs_download" | "vs_trace" | "vs_net_har" | "vs_drop" | "vs_record" => Files,
        "vs_auth" => Refused("logged-in sessions are not offered over the network yet"),
        "vs_prompt_input_queue"
        | "vs_prompt_form"
        | "vs_prompt_form_wait"
        | "vs_pending_url"
        | "vs_pending_list"
        | "vs_pending_fulfill"
        | "vs_pending_cancel"
        | "vs_pending_peek"
        | "vs_watch"
        | "vs_frame" => Refused("its links point at the daemon's own loopback"),
        "vs_debug_crash" => Refused("debug only"),
        _ => return None,
    })
}

/// URL schemes a remote caller may open or navigate to.
fn scheme_allowed(url: &str) -> bool {
    let scheme = url
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        scheme.as_str(),
        "http" | "https" | "about" | "data" | "blob"
    )
}

fn deny(rule: &str, subject: &str) -> String {
    Envelope::Error {
        code: ErrorCode::PolicyDeny,
        args: vec![rule.to_string(), subject.to_string()],
    }
    .encode()
}

fn not_found(what: &str, id: &str) -> String {
    Envelope::Error {
        code: ErrorCode::NotFound,
        args: vec![format!("{what}={id}")],
    }
    .encode()
}

fn bad(msg: impl Into<String>) -> String {
    Envelope::Error {
        code: ErrorCode::BadRequest,
        args: vec![msg.into()],
    }
    .encode()
}

/// Counts a request against its principal while alive.
struct InFlight<'a> {
    state: &'a RemoteState,
    principal: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let mut m = self.state.inflight.lock().expect("poisoned");
        if let Some(n) = m.get_mut(&self.principal) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.principal);
            }
        }
    }
}

impl Daemon {
    /// Serve remote callers with `cfg`. Must run before the daemon is
    /// cloned.
    #[must_use]
    pub fn with_remote(self, cfg: RemoteConfig) -> Self {
        let mut inner = Arc::try_unwrap(self.inner)
            .map_err(|_| ())
            .expect("Daemon::with_remote must run before any clone of the daemon handle");
        inner.remote = Some(Arc::new(RemoteState::new(cfg)));
        Self {
            inner: Arc::new(inner),
        }
    }

    /// The remote configuration, when the daemon serves remote callers.
    #[must_use]
    pub fn remote_config(&self) -> Option<&RemoteConfig> {
        self.inner.remote.as_deref().map(|r| &r.cfg)
    }

    /// Run one request from a remote caller. Returns the wire reply.
    #[must_use]
    pub fn dispatch_remote(&self, caller: &Caller, req: &Request) -> String {
        let Some(state) = self.inner.remote.clone() else {
            return deny("remote", "not configured");
        };
        let p = req.primitive.as_str();
        let class = match class(p) {
            Some(Class::Refused("debug only")) if state.cfg.debug => Class::Owned,
            Some(c) => c,
            None => return deny("remote", p),
        };
        if let Class::Refused(why) = class {
            return deny("remote", &format!("{p}: {why}"));
        }
        let _guard = {
            let mut m = state.inflight.lock().expect("poisoned");
            let n = m.entry(caller.principal.clone()).or_insert(0);
            if *n >= state.cfg.limits.concurrent_per_principal {
                return deny("limit", "concurrent_requests");
            }
            *n += 1;
            InFlight {
                state: &state,
                principal: caller.principal.clone(),
            }
        };
        if p == "vs_session_open" {
            return self.remote_session_open(&state, caller, req);
        }
        // `vs_session_close` names its session as an argument, and
        // `--all` / `--idle-for` sweep every session of the daemon.
        let close_target = if p == "vs_session_close" {
            if req.flags.contains_key("all") || req.flags.contains_key("idle-for") {
                return deny(
                    "remote",
                    "vs_session_close: --all and --idle-for are local only",
                );
            }
            req.args.first().cloned()
        } else {
            None
        };
        let Some(session) = close_target.or_else(|| req.flags.get("session").cloned().flatten())
        else {
            return bad("missing --session=<id>");
        };
        if !self.owns(&caller.principal, &session) {
            return not_found("session", &session);
        }
        let mut req = if p == "vs_session_close" {
            Request::new("vs_session_close")
                .arg(&session)
                .flag_value("session", &session)
        } else {
            req.clone()
        };
        if let Err(reply) = self.remote_prepare(&state, caller, &session, &mut req) {
            return reply;
        }
        let reply = crate::server::dispatch(self, &req);
        let mut reply = scrub(&reply, &req);
        if class == Class::Files && reply_ok(&reply) {
            reply = match Self::deliver_files(&state, caller, &session, p, &reply) {
                Ok(r) => r,
                Err(e) => bad(format!("{p}: {e}")),
            };
        }
        if p == "vs_session_close" && reply_ok(&reply) {
            files::remove_session_dir(&state.cfg.files_root, &caller.principal, &session);
        }
        self.with_egress_warnings(&session, reply)
    }

    /// True when `session` is open and `principal` opened it.
    pub(crate) fn owns(&self, principal: &str, session: &str) -> bool {
        self.inner
            .sessions
            .lock()
            .expect("poisoned")
            .get(session)
            .is_some_and(|s| s.owner.as_deref() == Some(principal))
    }

    /// The sessions `principal` owns.
    pub(crate) fn owned_sessions(&self, principal: &str) -> Vec<String> {
        self.inner
            .sessions
            .lock()
            .expect("poisoned")
            .iter()
            .filter(|(_, s)| s.owner.as_deref() == Some(principal))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn remote_session_open(&self, state: &RemoteState, caller: &Caller, req: &Request) -> String {
        if self.owned_sessions(&caller.principal).len() >= state.cfg.limits.sessions_per_principal {
            return deny("limit", "sessions");
        }
        let flag = |n: &str| req.flags.contains_key(n);
        let opened = self.session_open_remote(
            &caller.principal,
            state.egress.clone(),
            flag("intercept"),
            flag("popups"),
            flag("ignore-https-errors"),
        );
        let resp = match opened {
            Ok(r) => r,
            Err(e) => {
                let (code, args) = e.wire();
                return Envelope::Error { code, args }.encode();
            }
        };
        if flag("events") {
            if let Err(e) = self.set_events(&resp.session_id, true) {
                let (code, args) = e.wire();
                return Envelope::Error { code, args }.encode();
            }
        }
        if flag("lean") {
            if let Err(e) = self.session_set_lean(&resp.session_id) {
                let (code, args) = e.wire();
                return Envelope::Error { code, args }.encode();
            }
        }
        format!(
            "{}{}\n",
            ResponseHead::ok(resp.token).encode(),
            resp.session_id
        )
    }

    /// Check and rewrite `req` before dispatch: URL schemes, page
    /// limits, jar names, and path arguments.
    fn remote_prepare(
        &self,
        state: &RemoteState,
        caller: &Caller,
        session: &str,
        req: &mut Request,
    ) -> Result<(), String> {
        let p = req.primitive.clone();
        let url_arg = match p.as_str() {
            "vs_open" => req.args.first(),
            "vs_goto" => req.args.get(1),
            _ => None,
        };
        if let Some(url) = url_arg {
            if !scheme_allowed(url) {
                return Err(deny("remote", &format!("{p}: scheme not allowed")));
            }
        }
        if p == "vs_open" {
            let (mine, total) = self.page_counts(&caller.principal);
            if mine >= state.cfg.limits.pages_per_principal {
                return Err(deny("limit", "pages"));
            }
            if total >= state.cfg.limits.pages_total {
                return Err(deny("limit", "pages_total"));
            }
        }
        if p == "vs_request" {
            // Named jars are daemon-wide; each principal gets its own.
            let scoped = |n: &str| format!("{}/{n}", caller.principal);
            if req.args.first().map(String::as_str) == Some("jar") {
                if let Some(name) = req.args.get_mut(1) {
                    *name = scoped(name);
                }
            }
            if let Some(Some(name)) = req.flags.get_mut("jar") {
                *name = scoped(name);
            }
        }
        let dir = || {
            files::session_dir(&state.cfg.files_root, &caller.principal, session)
                .map_err(|e| bad(format!("{p}: {e}")))
        };
        let name_to_path = |name: &str| -> Result<String, String> {
            let d = dir()?;
            files::resolve(&d, name)
                .map(|p| p.display().to_string())
                .map_err(|e| bad(format!("{p}: {e}")))
        };
        match p.as_str() {
            "vs_trace" | "vs_net_har" => {
                let op = req.args.first().map(String::as_str);
                let takes_path = matches!(
                    (p.as_str(), op),
                    ("vs_trace", Some("stop" | "chunk"))
                        | ("vs_net_har", Some("record" | "replay"))
                );
                if takes_path {
                    if let Some(name) = req.args.get_mut(1) {
                        *name = name_to_path(name)?;
                    }
                }
            }
            "vs_download" => {
                if let Some(Some(dest)) = req.flags.get_mut("dest") {
                    *dest = name_to_path(dest)?;
                }
            }
            "vs_drop" => {
                if let Some(raw) = req.args.get_mut(3) {
                    *raw = rewrite_drop_payload(raw, &name_to_path)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Pages open in `principal`'s sessions, and in all sessions.
    fn page_counts(&self, principal: &str) -> (usize, usize) {
        let sessions = self.inner.sessions.lock().expect("poisoned");
        let mut mine = 0;
        let mut total = 0;
        for s in sessions.values() {
            total += s.pages.len();
            if s.owner.as_deref() == Some(principal) {
                mine += s.pages.len();
            }
        }
        (mine, total)
    }

    /// Move the files a reply names into the session directory and name
    /// them as the caller wants.
    fn deliver_files(
        state: &RemoteState,
        caller: &Caller,
        session: &str,
        primitive: &str,
        reply: &str,
    ) -> Result<String, String> {
        let dir = files::session_dir(&state.cfg.files_root, &caller.principal, session)
            .map_err(|e| e.to_string())?;
        let mut out = String::with_capacity(reply.len());
        let mut in_body = false;
        let mut first_body = true;
        for line in reply.split_inclusive('\n') {
            let text = line.trim_end_matches('\n');
            if !in_body {
                out.push_str(line);
                in_body = text.starts_with('@') || text.starts_with('!');
                continue;
            }
            // vs_capture: the path is the first body row on its own.
            let (prefix, value) = match text.strip_prefix("path\t") {
                Some(v) => ("path\t", v),
                None if primitive == "vs_capture" && first_body => ("", text),
                None => {
                    out.push_str(line);
                    first_body = false;
                    continue;
                }
            };
            first_body = false;
            let src = std::path::Path::new(value);
            let name =
                files::adopt(&dir, src, state.cfg.limits.file_quota).map_err(|e| e.to_string())?;
            let shown = match caller.delivery {
                Delivery::Name => name,
                Delivery::Path => dir.join(&name).display().to_string(),
            };
            out.push_str(prefix);
            out.push_str(&shown);
            out.push('\n');
        }
        Ok(out)
    }

    /// Prepend one `egress_blocked` warning per refused connection of
    /// `session` since the last reply.
    fn with_egress_warnings(&self, session: &str, reply: String) -> String {
        let net = self
            .inner
            .sessions
            .lock()
            .expect("poisoned")
            .get(session)
            .and_then(|s| s.net.clone());
        let Some(net) = net else { return reply };
        let blocked = net.take_blocked();
        if blocked.is_empty() {
            return reply;
        }
        let mut out = String::new();
        // A browser retries a refused connection; one line per target.
        let mut seen = std::collections::HashSet::new();
        for b in blocked {
            if !seen.insert((b.class.clone(), b.host.clone(), b.addr)) {
                continue;
            }
            let w = Warning::with_args(
                WarningCode::EgressBlocked,
                vec![b.class, b.host, b.addr.to_string()],
            );
            out.push_str(&w.encode());
        }
        out.push_str(&reply);
        out
    }

    /// Close remote sessions past their lifetime and remove session
    /// directories whose session is gone. The HTTP server runs this
    /// once a minute.
    pub fn remote_sweep(&self) {
        let Some(state) = self.inner.remote.clone() else {
            return;
        };
        let expired: Vec<String> = self
            .inner
            .sessions
            .lock()
            .expect("poisoned")
            .iter()
            .filter(|(_, s)| {
                s.owner.is_some() && s.opened.elapsed() > state.cfg.limits.session_lifetime
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            tracing::info!(session = %id, "remote session past its lifetime; closing");
            let _ = self.session_close(&id);
        }
        let live: std::collections::HashSet<String> = self
            .inner
            .sessions
            .lock()
            .expect("poisoned")
            .keys()
            .cloned()
            .collect();
        files::sweep(&state.cfg.files_root, &live);
    }

    /// Store `bytes` as `name` in `session`'s directory.
    pub fn remote_file_put(
        &self,
        caller: &Caller,
        session: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), FileError> {
        let state = self.remote_state()?;
        if !self.owns(&caller.principal, session) {
            return Err(FileError::NotFound);
        }
        let dir = files::session_dir(&state.cfg.files_root, &caller.principal, session)?;
        files::put(&dir, name, bytes, state.cfg.limits.file_quota)
    }

    /// Read `name` from `session`'s directory.
    pub fn remote_file_get(
        &self,
        caller: &Caller,
        session: &str,
        name: &str,
    ) -> Result<Vec<u8>, FileError> {
        let state = self.remote_state()?;
        if !self.owns(&caller.principal, session) {
            return Err(FileError::NotFound);
        }
        let dir = files::session_dir(&state.cfg.files_root, &caller.principal, session)?;
        files::get(&dir, name)
    }

    /// Delete `name` from `session`'s directory.
    pub fn remote_file_delete(
        &self,
        caller: &Caller,
        session: &str,
        name: &str,
    ) -> Result<(), FileError> {
        let state = self.remote_state()?;
        if !self.owns(&caller.principal, session) {
            return Err(FileError::NotFound);
        }
        let dir = files::session_dir(&state.cfg.files_root, &caller.principal, session)?;
        files::delete(&dir, name)
    }

    /// Names and sizes in `session`'s directory.
    pub fn remote_file_list(
        &self,
        caller: &Caller,
        session: &str,
    ) -> Result<Vec<(String, u64)>, FileError> {
        let state = self.remote_state()?;
        if !self.owns(&caller.principal, session) {
            return Err(FileError::NotFound);
        }
        let dir = files::session_dir(&state.cfg.files_root, &caller.principal, session)?;
        files::list(&dir)
    }

    fn remote_state(&self) -> Result<Arc<RemoteState>, FileError> {
        self.inner.remote.clone().ok_or(FileError::NotFound)
    }

    /// True when the engine thread answers: a round trip through its
    /// run loop. A wedged loop makes `/health` fail, so the container
    /// is restarted.
    #[must_use]
    pub fn engine_alive(&self) -> bool {
        self.inner.engine.capabilities().is_ok()
    }

    /// Counts for `/v1/info`: sessions and pages of `principal`, and
    /// pages in all.
    #[must_use]
    pub fn remote_counts(&self, principal: &str) -> (usize, usize, usize) {
        let sessions = self.owned_sessions(principal).len();
        let (mine, total) = self.page_counts(principal);
        (sessions, mine, total)
    }
}

fn reply_ok(reply: &str) -> bool {
    reply
        .lines()
        .find(|l| !l.starts_with('?'))
        .is_some_and(|l| l.starts_with('@'))
}

/// A remote caller must not learn other sessions' ids: `WRONG_SESSION`
/// names the session a page lives in. It becomes `NOT_FOUND page=<id>`.
fn scrub(reply: &str, req: &Request) -> String {
    let Some(pos) = reply.find("! WRONG_SESSION") else {
        return reply.to_string();
    };
    let line_start = reply[..pos].rfind('\n').map_or(0, |i| i + 1);
    if line_start != pos {
        return reply.to_string();
    }
    let line_end = reply[pos..].find('\n').map_or(reply.len(), |i| pos + i);
    let page = reply[pos..line_end]
        .split_whitespace()
        .find_map(|t| t.strip_prefix("page="))
        .map(str::to_string)
        .or_else(|| req.args.first().cloned())
        .unwrap_or_default();
    let mut out = reply[..pos].to_string();
    out.push_str(&not_found("page", &page));
    if line_end < reply.len() {
        // `not_found` ends with its own newline.
        out.push_str(&reply[line_end + 1..]);
    }
    out
}

/// `vs_drop`'s base64 JSON with every `files` entry turned from a name
/// into its path in the session directory.
fn rewrite_drop_payload(
    raw: &str,
    name_to_path: &dyn Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    let bytes = B64
        .decode(raw.trim())
        .map_err(|e| bad(format!("vs_drop: bad base64: {e}")))?;
    let mut v: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| bad(format!("vs_drop: bad JSON: {e}")))?;
    if let Some(files) = v.get_mut("files").and_then(|f| f.as_array_mut()) {
        for f in files {
            let Some(name) = f.as_str() else {
                return Err(bad("vs_drop: files must be names"));
            };
            *f = serde_json::Value::String(name_to_path(name)?);
        }
    }
    Ok(B64.encode(serde_json::to_vec(&v).map_err(|e| bad(e.to_string()))?))
}

impl From<DaemonError> for FileError {
    fn from(e: DaemonError) -> Self {
        FileError::Io(e.to_string())
    }
}

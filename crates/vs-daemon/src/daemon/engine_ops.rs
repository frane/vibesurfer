//! Engine-backed primitives: `vs_skill`, `vs_capture`, `vs_download`,
//! `vs_viewport`, `vs_layout`, `vs_auth`.

use vs_engine_webkit::{AuthBlob, CaptureScope, DownloadSource, Viewport};
use vs_protocol::{Ref, StateToken, Warning, WarningCode};

use super::audit::AuditCtx;
use super::responses::{
    AuthClearResponse, AuthListResponse, AuthLoadResponse, AuthSaveResponse, CaptureResponse,
    DownloadListResponse, DownloadResponse, LayoutResponse, SkillListResponse, SkillShowResponse,
    ViewportResponse,
};
use super::Daemon;
use crate::error::{DaemonError, Result};
use crate::tokens;

impl Daemon {
    /// List skills available in `skills_dir`. Execution dispatch lands
    /// in M6.
    pub fn skill_list(&self, session_id: &str) -> Result<SkillListResponse> {
        let ctx = AuditCtx::new("vs_skill", session_id).with_args(
            "list".into(),
            tokens::args_hash("vs_skill", &["list".into()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            let mut names = Vec::new();
            let entries = match std::fs::read_dir(&self.inner.skills_dir) {
                Ok(it) => it,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(SkillListResponse { names });
                }
                Err(e) => return Err(DaemonError::Io(e)),
            };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    if let Some(n) = entry.file_name().to_str() {
                        names.push(n.to_string());
                    }
                }
            }
            names.sort();
            Ok(SkillListResponse { names })
        })
    }

    /// Show the SKILL.md for a named skill.
    pub fn skill_show(&self, session_id: &str, name: &str) -> Result<SkillShowResponse> {
        let ctx = AuditCtx::new("vs_skill", session_id).with_args(
            format!("show {name}"),
            tokens::args_hash("vs_skill", &["show".into(), name.to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            // A skill is a directory directly under skills/: `..`, a
            // separator or an absolute name would read SKILL.md files
            // anywhere on the machine.
            let plain = !name.is_empty()
                && name != "."
                && name != ".."
                && !name.contains(['/', '\\'])
                && !std::path::Path::new(name).is_absolute();
            if !plain {
                return Err(DaemonError::BadRequest(format!(
                    "skill name {name:?}: a name from `vs skill list`"
                )));
            }
            let path = self.inner.skills_dir.join(name).join("SKILL.md");
            let body = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DaemonError::BadRequest(format!(
                    "skill not found: {name} (looked in {})",
                    path.display()
                )),
                _ => DaemonError::Io(e),
            })?;
            Ok(SkillShowResponse { body })
        })
    }

    /// Take a screenshot. Returns the on-disk path; bytes are not
    /// inlined per `docs/PROTOCOL.md`.
    pub fn capture(
        &self,
        session_id: &str,
        page_id: &str,
        scope: CaptureScope,
    ) -> Result<CaptureResponse> {
        let scope_label = match &scope {
            CaptureScope::Viewport => "viewport".to_string(),
            CaptureScope::Element(r) => format!("ref:{r}"),
            CaptureScope::FullPage => "full-page".to_string(),
        };
        let ctx = AuditCtx::new("vs_capture", session_id)
            .with_page(page_id)
            .with_args(
                scope_label.clone(),
                tokens::args_hash("vs_capture", &[scope_label]),
            );
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            std::fs::create_dir_all(&self.inner.captures_dir).map_err(DaemonError::Io)?;
            let path = self.inner.engine.capture(engine_handle, scope)?;
            // Auto-cap: keep the captures dir bounded so PNGs don't grow
            // without limit. The file just written is the newest, so the
            // newest-N + max-age policy never deletes it.
            let stats = crate::captures::prune(
                &self.inner.captures_dir,
                &crate::captures::RetentionPolicy::default_cap(),
                std::time::SystemTime::now(),
            );
            if stats.deleted > 0 {
                eprintln!(
                    "vs: auto-pruned {} old capture(s), {} KiB freed ({} kept) in {}",
                    stats.deleted,
                    stats.freed_bytes / 1024,
                    stats.kept,
                    self.inner.captures_dir.display(),
                );
            }
            let token = self
                .current_token(session_id, page_id)
                .unwrap_or(StateToken::ZERO);
            ctx.after_token = Some(token);
            ctx.result_summary = Some(path.display().to_string());
            Ok(CaptureResponse { path, token })
        })
    }

    /// Pull a file out of a page and write it to disk.
    ///
    /// `source` is either a URL — read from inside the page, so session
    /// cookies apply — or a download the page itself started and the
    /// engine's capture shim parked. Returns the path; the bytes never
    /// cross the wire.
    pub fn download(
        &self,
        session_id: &str,
        page_id: &str,
        source: DownloadSource,
        dest: Option<&str>,
        budget: std::time::Duration,
    ) -> Result<DownloadResponse> {
        let label = match &source {
            DownloadSource::Url(u) => u.clone(),
            DownloadSource::Captured { id: Some(id) } => format!("captured:{id}"),
            DownloadSource::Captured { id: None } => "captured:latest".to_string(),
        };
        let ctx = AuditCtx::new("vs_download", session_id)
            .with_page(page_id)
            .with_args(
                label.clone(),
                tokens::args_hash("vs_download", std::slice::from_ref(&label)),
            );
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let file = self.inner.engine.download(engine_handle, source, budget)?;
            let path = self.resolve_download_path(dest, &file.filename)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(DaemonError::Io)?;
            }
            std::fs::write(&path, &file.bytes).map_err(DaemonError::Io)?;
            let token = self
                .current_token(session_id, page_id)
                .unwrap_or(StateToken::ZERO);
            ctx.after_token = Some(token);
            ctx.result_summary = Some(format!("{} ({} bytes)", path.display(), file.bytes.len()));
            Ok(DownloadResponse {
                path,
                size: file.bytes.len() as u64,
                mime: file.mime,
                url: file.url,
                token,
            })
        })
    }

    /// List the download intents the page has produced. Cheap — no
    /// payload is read.
    /// `vs_cookies`: read, add to or empty the cookie jar of `page_id`'s
    /// data store (HttpOnly included). Returns the jar after the
    /// change. Values stay out of the audit row; it records the count.
    pub fn cookies(
        &self,
        session_id: &str,
        page_id: &str,
        op: vs_engine_webkit::CookieOp,
    ) -> Result<Vec<vs_engine_webkit::CookieData>> {
        let label = match &op {
            vs_engine_webkit::CookieOp::List => "list",
            vs_engine_webkit::CookieOp::Set(_) => "set",
            vs_engine_webkit::CookieOp::Clear => "clear",
        };
        let ctx = AuditCtx::new("vs_cookies", session_id)
            .with_page(page_id)
            .with_args(
                label.into(),
                tokens::args_hash("vs_cookies", &[label.into()]),
            );
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let jar = self.inner.engine.cookies(engine_handle, op)?;
            ctx.result_summary = Some(format!("{} cookies", jar.len()));
            Ok(jar)
        })
    }

    /// Drop files and strings onto a page as a native drag from another
    /// application (`vs_drop`). Returns whether the page accepted it.
    pub fn drop_data(
        &self,
        session_id: &str,
        page_id: &str,
        x: f64,
        y: f64,
        data: vs_engine_webkit::DropData,
    ) -> Result<bool> {
        let label = format!(
            "{x},{y} files={} items={}",
            data.files.len(),
            data.items.len()
        );
        let ctx = AuditCtx::new("vs_drop", session_id)
            .with_page(page_id)
            .with_args(label.clone(), tokens::args_hash("vs_drop", &[label]));
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let accepted = self.inner.engine.drop_data(engine_handle, x, y, data)?;
            ctx.result_summary = Some(if accepted { "accepted" } else { "refused" }.into());
            Ok(accepted)
        })
    }

    /// Kill a page's web content process (`vs_debug_crash`).
    pub fn debug_crash(&self, session_id: &str, page_id: &str) -> Result<()> {
        let engine_handle = self.engine_handle_for(session_id, page_id)?;
        self.inner.engine.crash(engine_handle)?;
        Ok(())
    }

    /// Page zoom for `vs_viewport --zoom` (see `Engine::set_zoom`).
    pub fn zoom(&self, session_id: &str, page_id: &str, zoom: f64) -> Result<()> {
        let arg = format!("zoom={zoom}");
        let ctx = AuditCtx::new("vs_viewport", session_id)
            .with_page(page_id)
            .with_args(arg.clone(), tokens::args_hash("vs_viewport", &[arg]));
        self.audit_call(ctx, |_ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            self.inner.engine.set_zoom(engine_handle, zoom)?;
            Ok(())
        })
    }

    pub fn download_list(&self, session_id: &str, page_id: &str) -> Result<DownloadListResponse> {
        let ctx = AuditCtx::new("vs_download", session_id)
            .with_page(page_id)
            .with_args(
                "list".into(),
                tokens::args_hash("vs_download", &["list".into()]),
            );
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let entries = self.inner.engine.download_list(engine_handle)?;
            let token = self
                .current_token(session_id, page_id)
                .unwrap_or(StateToken::ZERO);
            ctx.after_token = Some(token);
            ctx.result_summary = Some(format!("{} pending", entries.len()));
            Ok(DownloadListResponse { entries, token })
        })
    }

    /// Where a downloaded file lands.
    ///
    /// With no `dest`, the page's suggested name is sanitized (see
    /// [`safe_filename`]) and placed in the downloads directory, with a
    /// `-1`, `-2`, … suffix if that name is taken — a second download
    /// must never silently overwrite the first. An absolute `dest` is
    /// honored verbatim; a relative one resolves under the downloads
    /// directory, so a page-supplied `../../` cannot escape it.
    fn resolve_download_path(
        &self,
        dest: Option<&str>,
        suggested: &str,
    ) -> Result<std::path::PathBuf> {
        let dir = &self.inner.downloads_dir;
        if let Some(d) = dest {
            let p = std::path::Path::new(d);
            return Ok(if p.is_absolute() {
                p.to_path_buf()
            } else {
                dir.join(safe_relative(p))
            });
        }
        std::fs::create_dir_all(dir).map_err(DaemonError::Io)?;
        let name = safe_filename(suggested);
        let candidate = dir.join(&name);
        if !candidate.exists() {
            return Ok(candidate);
        }
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (name.clone(), String::new()),
        };
        for n in 1..10_000 {
            let candidate = dir.join(format!("{stem}-{n}{ext}"));
            if !candidate.exists() {
                return Ok(candidate);
            }
        }
        Err(DaemonError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("no free filename for {name:?} in {}", dir.display()),
        )))
    }

    /// Set the page viewport. Triggers a fresh-full re-baseline on the
    /// next `vs_view` (the protocol's `? viewport_changed` warning is
    /// the agent-visible cue).
    pub fn viewport(
        &self,
        session_id: &str,
        page_id: &str,
        viewport: Viewport,
    ) -> Result<ViewportResponse> {
        let arg = format!("{}x{}@{}dpr", viewport.width, viewport.height, viewport.dpr);
        let ctx = AuditCtx::new("vs_viewport", session_id)
            .with_page(page_id)
            .with_args(arg.clone(), tokens::args_hash("vs_viewport", &[arg]));
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            self.inner.engine.set_viewport(engine_handle, viewport)?;
            {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                    .pages
                    .get_mut(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                page.invalidate_baseline();
            }
            let tree = self.inner.engine.snapshot(engine_handle)?;
            let (token, _form) = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                    .pages
                    .get_mut(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                let result = page.apply_snapshot(tree);
                // Leave force_full=true so the *next* vs_view emits a
                // fresh full tree per docs/PROTOCOL.md.
                page.invalidate_baseline();
                result
            };
            ctx.after_token = Some(token);

            let mut store = self.inner.store.lock().expect("poisoned");
            store.update_page_token(page_id, &token.to_string(), "engine", None)?;
            drop(store);
            Ok(ViewportResponse {
                token,
                warnings: vec![Warning::with_args(
                    WarningCode::ViewportChanged,
                    vec![format!("{}x{}", viewport.width, viewport.height)],
                )],
            })
        })
    }

    pub fn layout(
        &self,
        session_id: &str,
        page_id: &str,
        refs: Vec<Ref>,
    ) -> Result<LayoutResponse> {
        let arg_strs: Vec<String> = refs.iter().map(Ref::to_string).collect();
        let ctx = AuditCtx::new("vs_layout", session_id)
            .with_page(page_id)
            .with_args(
                arg_strs.join(" "),
                tokens::args_hash("vs_layout", &arg_strs),
            );
        self.audit_call(ctx, |ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let boxes = self.inner.engine.layout(engine_handle, refs)?;
            let token = self
                .current_token(session_id, page_id)
                .unwrap_or(StateToken::ZERO);
            ctx.after_token = Some(token);
            Ok(LayoutResponse { boxes, token })
        })
    }

    pub fn auth_save(
        &self,
        session_id: &str,
        page_id: &str,
        name: &str,
    ) -> Result<AuthSaveResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id)
            .with_page(page_id)
            .with_args(
                format!("save {name}"),
                tokens::args_hash("vs_auth", &["save".into(), name.to_string()]),
            );
        self.audit_call(ctx, |_ctx| {
            let key = self.require_master_key()?;
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let blob = self.inner.engine.save_auth(engine_handle)?;
            // The engine counts what it could not carry out of
            // IndexedDB (a Blob, a typed array). Read it back off the
            // blob rather than widening the engine's return type.
            let meta = serde_json::from_slice::<serde_json::Value>(&blob.bytes).ok();
            let field = |k: &str| meta.as_ref().and_then(|v| v.get(k).cloned());
            let skipped = field("indexedDbSkipped")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let incomplete = field("indexedDbIncomplete")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut store = self.inner.store.lock().expect("poisoned");
            store.save_auth(name, key, &blob.bytes)?;
            let mut warnings = Vec::new();
            if skipped > 0 {
                warnings.push(Warning::with_args(
                    WarningCode::StoragePartial,
                    vec![format!("indexeddb_records={skipped}")],
                ));
            }
            if incomplete {
                warnings.push(Warning::with_args(
                    WarningCode::StoragePartial,
                    vec!["indexeddb=unfinished".into()],
                ));
            }
            Ok(AuthSaveResponse {
                name: name.to_string(),
                warnings,
            })
        })
    }

    /// Install a virtual WebAuthn authenticator on a page
    /// (`vs auth webauthn`): a JS software authenticator that overrides
    /// `navigator.credentials` so passkey registration and login work
    /// headlessly. This is the primary passkey path — no platform
    /// authenticator, no CDP; `vs auth import` remains the fallback for
    /// sessions captured out of band.
    pub fn enable_webauthn(&self, session_id: &str, page_id: &str) -> Result<AuthSaveResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id)
            .with_page(page_id)
            .with_args(
                "webauthn".into(),
                tokens::args_hash("vs_auth", &["webauthn".into()]),
            );
        self.audit_call(ctx, |_ctx| {
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            self.inner.engine.enable_webauthn(engine_handle)?;
            Ok(AuthSaveResponse {
                name: "webauthn".to_string(),
                warnings: Vec::new(),
            })
        })
    }

    /// Import an externally-captured session (`vs auth import`): store a
    /// human-supplied cookies+storage blob under `name` so a later
    /// `vs auth load` injects it. This is the passkey fallback — when an
    /// origin requires a WebAuthn/passkey login the headless engine
    /// cannot drive, the human logs in in their own browser, exports the
    /// session (cookies + local/session storage as a v2 auth-blob JSON),
    /// and imports it here. No page is touched; it is a pure store write.
    pub fn auth_import(
        &self,
        session_id: &str,
        name: &str,
        blob_json: &[u8],
    ) -> Result<AuthSaveResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id).with_args(
            format!("import {name}"),
            tokens::args_hash("vs_auth", &["import".into(), name.to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            let key = self.require_master_key()?;
            let bytes = vs_engine_webkit::normalize_auth_blob(blob_json)
                .map_err(|e| DaemonError::BadRequest(format!("invalid auth blob: {e}")))?;
            let mut store = self.inner.store.lock().expect("poisoned");
            store.save_auth(name, key, &bytes)?;
            Ok(AuthSaveResponse {
                name: name.to_string(),
                warnings: Vec::new(),
            })
        })
    }

    pub fn auth_load(
        &self,
        session_id: &str,
        page_id: &str,
        name: &str,
    ) -> Result<AuthLoadResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id)
            .with_page(page_id)
            .with_args(
                format!("load {name}"),
                tokens::args_hash("vs_auth", &["load".into(), name.to_string()]),
            );
        self.audit_call(ctx, |ctx| {
            let key = self.require_master_key()?;
            let engine_handle = self.engine_handle_for(session_id, page_id)?;
            let bytes = {
                let mut store = self.inner.store.lock().expect("poisoned");
                store.load_auth(name, key)?
            };
            self.inner
                .engine
                .load_auth(engine_handle, AuthBlob { bytes })?;
            {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let page = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?
                    .pages
                    .get_mut(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                page.invalidate_baseline();
            }
            let token = self
                .current_token(session_id, page_id)
                .unwrap_or(StateToken::ZERO);
            ctx.after_token = Some(token);
            Ok(AuthLoadResponse {
                token,
                warnings: vec![Warning::with_args(
                    WarningCode::AuthLoaded,
                    vec![name.to_string()],
                )],
            })
        })
    }

    pub fn auth_list(&self, session_id: &str) -> Result<AuthListResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id).with_args(
            "list".into(),
            tokens::args_hash("vs_auth", &["list".into()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            let store = self.inner.store.lock().expect("poisoned");
            let entries = store.list_auth()?;
            Ok(AuthListResponse {
                names: entries.into_iter().map(|m| m.name).collect(),
            })
        })
    }

    pub fn auth_clear(&self, session_id: &str, name: &str) -> Result<AuthClearResponse> {
        let ctx = AuditCtx::new("vs_auth", session_id).with_args(
            format!("clear {name}"),
            tokens::args_hash("vs_auth", &["clear".into(), name.to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            self.require_session(session_id)?;
            let mut store = self.inner.store.lock().expect("poisoned");
            store.delete_auth(name)?;
            Ok(AuthClearResponse)
        })
    }
}

/// Reduce a page-supplied filename to a single, harmless path
/// component.
///
/// The name comes from `Content-Disposition` or a `download="..."`
/// attribute — attacker-controlled on any page an agent visits — and
/// the daemon writes to it. Everything up to the last separator is
/// dropped (so `../../.ssh/authorized_keys` becomes
/// `authorized_keys`), reserved and control characters are replaced,
/// and a name that reduces to nothing, to a dot-entry, or to a Windows
/// device name falls back to `download`.
fn safe_filename(suggested: &str) -> String {
    /// Windows device names: a file so called is the device, not a
    /// file, on that platform. Guarded everywhere so a downloads
    /// directory copied between hosts stays sane.
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    // Both separators: a Content-Disposition minted on Windows can
    // carry backslashes even when we're writing on Unix.
    let base = suggested
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(suggested)
        .trim();
    let mut out: String = base
        .chars()
        .map(|c| match c {
            // Path/shell/Windows-reserved and every control char.
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Trailing dots and spaces are stripped by Windows on create,
    // which would silently retarget the write.
    while out.ends_with(['.', ' ']) {
        out.pop();
    }
    if out.is_empty() || out == "." || out == ".." {
        return "download".into();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    // Filesystems cap a component at 255 bytes; truncate on a char
    // boundary so the result stays valid UTF-8.
    while out.len() > 255 {
        out.pop();
    }
    out
}

/// Sanitize a caller-supplied *relative* `--dest` into a path that
/// cannot climb out of the downloads directory: every component is run
/// through [`safe_filename`], and `..` / root components are dropped.
fn safe_relative(p: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        if let Component::Normal(part) = c {
            out.push(safe_filename(&part.to_string_lossy()));
        }
    }
    if out.as_os_str().is_empty() {
        out.push("download");
    }
    out
}

#[cfg(test)]
mod download_path_tests {
    use super::{safe_filename, safe_relative};
    use std::path::Path;

    #[test]
    fn strips_traversal_from_content_disposition() {
        assert_eq!(
            safe_filename("../../.ssh/authorized_keys"),
            "authorized_keys"
        );
        assert_eq!(
            safe_filename("..\\..\\windows\\system32\\cmd.exe"),
            "cmd.exe"
        );
        assert_eq!(safe_filename("/etc/passwd"), "passwd");
    }

    #[test]
    fn degenerate_names_fall_back() {
        for bad in ["", "   ", ".", "..", "/", "///", "..."] {
            assert_eq!(safe_filename(bad), "download", "{bad:?}");
        }
    }

    #[test]
    fn keeps_ordinary_names_intact() {
        assert_eq!(
            safe_filename("Jahresabrechnung 2025.pdf"),
            "Jahresabrechnung 2025.pdf"
        );
        assert_eq!(
            safe_filename("report-v2.final.xlsx"),
            "report-v2.final.xlsx"
        );
    }

    #[test]
    fn replaces_control_and_reserved_chars() {
        assert_eq!(safe_filename("a\nb\tc.txt"), "a_b_c.txt");
        assert_eq!(safe_filename("q?:*.txt"), "q___.txt");
        assert_eq!(safe_filename("nul.txt"), "_nul.txt");
    }

    #[test]
    fn truncation_stays_on_a_char_boundary() {
        let name = "ä".repeat(400);
        let out = safe_filename(&name);
        assert!(out.len() <= 255);
        assert!(out.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn relative_dest_cannot_escape() {
        assert_eq!(
            safe_relative(Path::new("../../etc/passwd")),
            Path::new("etc/passwd")
        );
        assert_eq!(
            safe_relative(Path::new("sub/dir/file.pdf")),
            Path::new("sub/dir/file.pdf")
        );
        assert_eq!(safe_relative(Path::new("..")), Path::new("download"));
    }
}

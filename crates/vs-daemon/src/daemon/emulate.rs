//! `vs_emulate`: context emulation as session options.
//!
//! One JSON object of Playwright's context options. The page side
//! (user agent, locale, time zone, touch, geolocation, permissions,
//! online state) runs as `emulation.js` at the start of every document
//! of the session; the request side (the User-Agent and Accept-Language
//! headers, extra headers, HTTP credentials, offline, JavaScript off,
//! CSP bypass) is done by the session's proxy. A client sets them once
//! and needs no route round trip or script of its own. A session
//! without the proxy gets the page side only, and refuses the options
//! that have none.

use serde_json::{Map, Value};
use vs_engine_webkit::PageHandle;

use super::audit::AuditCtx;
use super::{Daemon, SessionState};
use crate::error::{DaemonError, Result};
use crate::net::emulate::{Credentials, NetEmulation};

const EMULATION_JS: &str = include_str!("emulation.js");
const MEDIA_JS: &str = include_str!("media.js");

/// Fields a context fixes at creation: only before the session has pages.
const FIXED: &[&str] = &[
    "userAgent",
    "locale",
    "timezoneId",
    "hasTouch",
    "javaScriptEnabled",
    "bypassCSP",
    "isMobile",
];
/// Fields the page script reads.
const PAGE: &[&str] = &[
    "userAgent",
    "locale",
    "timezoneId",
    "hasTouch",
    "geolocation",
    "permissions",
    "offline",
];
/// Fields done by the session's proxy alone. Without one they are
/// refused; user agent, locale and offline keep their page side.
const REQUEST_ONLY: &[&str] = &[
    "extraHTTPHeaders",
    "httpCredentials",
    "javaScriptEnabled",
    "bypassCSP",
];
const KNOWN: &[&str] = &[
    "userAgent",
    "locale",
    "timezoneId",
    "hasTouch",
    "javaScriptEnabled",
    "bypassCSP",
    "isMobile",
    "geolocation",
    "permissions",
    "offline",
    "extraHTTPHeaders",
    "httpCredentials",
    "colorScheme",
    "reducedMotion",
    "forcedColors",
    "contrast",
    "media",
];
/// Media features (`page.emulateMedia`): also per page, with `--page`.
const MEDIA: &[&str] = &[
    "colorScheme",
    "reducedMotion",
    "forcedColors",
    "contrast",
    "media",
];

fn bad(msg: impl Into<String>) -> DaemonError {
    DaemonError::BadRequest(format!("vs_emulate: {}", msg.into()))
}

fn only(cfg: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    cfg.iter()
        .filter(|(k, _)| keys.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// `(<script>)(<cfg>)`, without the script's header comment: `eval_js`
/// runs a script as `return <it>`, and a comment line there would end
/// the statement.
pub(super) fn call(script: &str, arg: &Value) -> String {
    let body = script
        .lines()
        .skip_while(|l| l.starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}({arg})", body.trim_end())
}

/// The page script for `cfg`'s page fields, or `None` when it has none.
fn page_script(cfg: &Map<String, Value>) -> Option<String> {
    let part = only(cfg, PAGE);
    (!part.is_empty()).then(|| call(EMULATION_JS, &Value::Object(part)))
}

/// The media script for the merged media features, when `cfg` changes any.
fn media_script(cfg: &Map<String, Value>, merged: &Map<String, Value>) -> Option<String> {
    cfg.keys()
        .any(|k| MEDIA.contains(&k.as_str()))
        .then(|| call(MEDIA_JS, &Value::Object(only(merged, MEDIA))))
}

impl SessionState {
    /// What the proxy does for the session's emulation.
    pub(crate) fn net_emulation(&self) -> NetEmulation {
        let e = &self.emulation;
        let text = |k: &str| e.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
        let mut headers = Vec::new();
        if let Some(ua) = text("userAgent") {
            headers.push(("user-agent".to_string(), ua.to_string()));
        }
        if let Some(l) = text("locale") {
            headers.push(("accept-language".to_string(), l.to_string()));
        }
        if let Some(Value::Object(extra)) = e.get("extraHTTPHeaders") {
            for (k, v) in extra {
                let k = k.to_ascii_lowercase();
                headers.retain(|(n, _)| *n != k);
                headers.push((k, v.as_str().map_or_else(|| v.to_string(), str::to_string)));
            }
        }
        let credentials = e
            .get("httpCredentials")
            .and_then(Value::as_object)
            .map(|c| Credentials {
                username: c
                    .get("username")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                password: c
                    .get("password")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                origin: c.get("origin").and_then(Value::as_str).map(str::to_string),
            });
        NetEmulation {
            headers,
            credentials,
            offline: e.get("offline").and_then(Value::as_bool).unwrap_or(false),
            js_disabled: e.get("javaScriptEnabled").and_then(Value::as_bool) == Some(false),
            bypass_csp: e.get("bypassCSP").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

impl Daemon {
    /// Merge `cfg` into the session's emulation and apply it: to the
    /// proxy, to the documents open now, and to every later document.
    pub fn emulate(&self, session_id: &str, cfg: &Map<String, Value>) -> Result<()> {
        let ctx = AuditCtx::new("vs_emulate", session_id).with_args(
            Value::Object(cfg.clone()).to_string(),
            crate::tokens::args_hash("vs_emulate", &[Value::Object(cfg.clone()).to_string()]),
        );
        self.audit_call(ctx, |_ctx| {
            if let Some(k) = cfg.keys().find(|k| !KNOWN.contains(&k.as_str())) {
                return Err(bad(format!("unknown option {k}")));
            }
            let media = cfg.keys().any(|k| MEDIA.contains(&k.as_str()));
            let (scripts, pages): (Vec<String>, Vec<(String, PageHandle)>) = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let s = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
                if let Some(k) = cfg.keys().find(|k| FIXED.contains(&k.as_str())) {
                    if !s.pages.is_empty() {
                        return Err(bad(format!("{k} is set before the session opens pages")));
                    }
                }
                // The value that asks nothing of the proxy: none, no headers,
                // scripts on, CSP kept.
                let off = |k: &str, v: &Value| {
                    v.is_null()
                        || v.as_object().is_some_and(Map::is_empty)
                        || *v == Value::Bool(k == "javaScriptEnabled")
                };
                let needs_net = cfg
                    .iter()
                    .any(|(k, v)| REQUEST_ONLY.contains(&k.as_str()) && !off(k, v));
                if needs_net && !s.intercept {
                    return Err(bad(
                        "extra headers, credentials and script policy need an --intercept session",
                    ));
                }
                for (k, v) in cfg {
                    s.emulation.insert(k.clone(), v.clone());
                }
                if s.intercept {
                    let e = s.net_emulation();
                    s.running_net(self)?.set_emulation(e);
                }
                let scripts: Vec<String> = page_script(cfg)
                    .into_iter()
                    .chain(media_script(cfg, &s.emulation))
                    .collect();
                if scripts.is_empty() {
                    return Ok(());
                }
                s.emulation_scripts.extend(scripts.iter().cloned());
                let pages = s
                    .pages
                    .values_mut()
                    .filter_map(|p| {
                        p.init_scripts.extend(scripts.iter().cloned());
                        p.engine_handle.map(|h| (p.id.clone(), h))
                    })
                    .collect();
                (scripts, pages)
            };
            self.install(session_id, &pages, &scripts, media)
        })
    }

    /// `page.emulateMedia`: media features for one page, over the session's.
    pub fn emulate_page(
        &self,
        session_id: &str,
        page_id: &str,
        cfg: &Map<String, Value>,
    ) -> Result<()> {
        let ctx = AuditCtx::new("vs_emulate", session_id)
            .with_page(page_id)
            .with_args(
                Value::Object(cfg.clone()).to_string(),
                crate::tokens::args_hash(
                    "vs_emulate",
                    &[page_id.to_string(), Value::Object(cfg.clone()).to_string()],
                ),
            );
        self.audit_call(ctx, |_ctx| {
            if let Some(k) = cfg.keys().find(|k| !MEDIA.contains(&k.as_str())) {
                return Err(bad(format!(
                    "{k} is a context option; --page takes media features"
                )));
            }
            let (script, handle) = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let s = sessions
                    .get_mut(session_id)
                    .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
                let mut merged = only(&s.emulation, MEDIA);
                let p = s
                    .pages
                    .get_mut(page_id)
                    .ok_or_else(|| DaemonError::UnknownPage(page_id.to_string()))?;
                for (k, v) in cfg {
                    p.media.insert(k.clone(), v.clone());
                }
                merged.extend(p.media.clone());
                let Some(script) = media_script(cfg, &merged) else {
                    return Ok(());
                };
                p.init_scripts.push(script.clone());
                (script, p.engine_handle)
            };
            let pages: Vec<(String, PageHandle)> = handle
                .map(|h| (page_id.to_string(), h))
                .into_iter()
                .collect();
            self.install(session_id, &pages, &[script], true)
        })
    }

    /// Add `scripts` to later documents of `pages` and run them in the
    /// open ones; with `media`, adopt their unreadable stylesheets too.
    pub(super) fn install(
        &self,
        session_id: &str,
        pages: &[(String, PageHandle)],
        scripts: &[String],
        media: bool,
    ) -> Result<()> {
        for (page_id, handle) in pages {
            for script in scripts {
                self.inner.engine.add_init_script(*handle, script)?;
                let _ = self.inner.engine.eval_js(*handle, script);
            }
            if media {
                self.adopt_sheets(session_id, page_id, *handle);
            }
        }
        Ok(())
    }

    /// The scripts a new page of the session runs at its first
    /// document's start: the page shims, then the emulation.
    pub(crate) fn start_scripts(&self, session_id: &str) -> Vec<String> {
        let sessions = self.inner.sessions.lock().expect("poisoned");
        let Some(s) = sessions.get(session_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if s.events {
            out.push(crate::locate::SHIMS_JS.to_string());
        }
        out.extend(s.emulation_scripts.iter().cloned());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_script_carries_only_page_fields() {
        let cfg: Map<String, Value> =
            serde_json::from_str(r#"{"locale":"de-DE","extraHTTPHeaders":{"x":"1"}}"#).unwrap();
        let s = page_script(&cfg).unwrap();
        assert!(s.starts_with("(function (cfg) {"), "{}", &s[..40]);
        assert!(
            s.ends_with(r#"})({"locale":"de-DE"})"#),
            "{}",
            &s[s.len() - 40..]
        );
        let none: Map<String, Value> =
            serde_json::from_str(r#"{"extraHTTPHeaders":{"x":"1"}}"#).unwrap();
        assert!(page_script(&none).is_none());
    }

    #[test]
    fn net_emulation_from_the_merged_options() {
        let mut s = SessionState::new(true);
        s.emulation = serde_json::from_str(r#"{"userAgent":"Lab/1","locale":"de-DE","extraHTTPHeaders":{"X-Lab":"ctx","User-Agent":"over"},"javaScriptEnabled":false}"#).unwrap();
        let e = s.net_emulation();
        // Extra headers (in name order) override the emulated ones.
        assert_eq!(
            e.headers,
            vec![
                ("accept-language".into(), "de-DE".into()),
                ("user-agent".into(), "over".into()),
                ("x-lab".into(), "ctx".into())
            ]
        );
        assert!(e.js_disabled && !e.offline && !e.bypass_csp);
    }
}

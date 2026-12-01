//! `vs_emulate`: context emulation as session options.
//!
//! One JSON object of Playwright's context options. The page side
//! (user agent, locale, time zone, touch, geolocation, permissions,
//! online state) runs as `emulation.js` at the start of every document
//! of the session; the request side (the User-Agent and Accept-Language
//! headers, extra headers, HTTP credentials, offline, JavaScript off,
//! CSP bypass) is done by the session's proxy. A client sets them once
//! and needs no route round trip or script of its own.

use serde_json::{Map, Value};
use vs_engine_webkit::PageHandle;

use super::audit::AuditCtx;
use super::{Daemon, SessionState};
use crate::error::{DaemonError, Result};
use crate::net::emulate::{Credentials, NetEmulation};

const EMULATION_JS: &str = include_str!("emulation.js");

/// Fields a context fixes at creation: only before the session has pages.
const FIXED: &[&str] = &[
    "userAgent",
    "locale",
    "timezoneId",
    "hasTouch",
    "javaScriptEnabled",
    "bypassCSP",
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
/// Fields that need the session's proxy.
const NET: &[&str] = &[
    "userAgent",
    "locale",
    "extraHTTPHeaders",
    "httpCredentials",
    "offline",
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
    "geolocation",
    "permissions",
    "offline",
    "extraHTTPHeaders",
    "httpCredentials",
];

fn bad(msg: impl Into<String>) -> DaemonError {
    DaemonError::BadRequest(format!("vs_emulate: {}", msg.into()))
}

/// The page script for `cfg`'s page fields, or `None` when it has none.
fn page_script(cfg: &Map<String, Value>) -> Option<String> {
    let part: Map<String, Value> = cfg
        .iter()
        .filter(|(k, _)| PAGE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Without the header comment: `eval_js` runs a script as `return <it>`,
    // and a comment line there would end the statement.
    let body = EMULATION_JS
        .lines()
        .skip_while(|l| l.starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    (!part.is_empty()).then(|| format!("{}({})", body.trim_end(), Value::Object(part)))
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
            let script = page_script(cfg);
            let pages: Vec<PageHandle> = {
                let mut sessions = self.inner.sessions.lock().expect("poisoned");
                let s = sessions.get_mut(session_id).ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
                if let Some(k) = cfg.keys().find(|k| FIXED.contains(&k.as_str())) {
                    if !s.pages.is_empty() {
                        return Err(bad(format!("{k} is set before the session opens pages")));
                    }
                }
                let needs_net = cfg.iter().any(|(k, v)| NET.contains(&k.as_str()) && !v.is_null() && *v != Value::Bool(false));
                if needs_net && !s.intercept {
                    return Err(bad("headers, credentials, offline and script policy need an --intercept session"));
                }
                for (k, v) in cfg {
                    s.emulation.insert(k.clone(), v.clone());
                }
                if s.intercept {
                    let e = s.net_emulation();
                    s.running_net(self)?.set_emulation(e);
                }
                let Some(script) = &script else { return Ok(()) };
                s.emulation_scripts.push(script.clone());
                s.pages
                    .values_mut()
                    .filter_map(|p| {
                        p.init_scripts.push(script.clone());
                        p.engine_handle
                    })
                    .collect()
            };
            if let Some(script) = &script {
                for handle in pages {
                    self.inner.engine.add_init_script(handle, script)?;
                    // The document open now too.
                    let _ = self.inner.engine.eval_js(handle, script);
                }
            }
            Ok(())
        })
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

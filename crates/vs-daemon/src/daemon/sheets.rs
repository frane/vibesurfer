//! Media emulation for stylesheets the page cannot read. `media.js`
//! rewrites the `@media` rules of every sheet it can reach, but a
//! cross-origin sheet's rules are closed to page scripts. The daemon
//! fetches each such sheet with the session's cookies (`vs_request`'s
//! path), inlines its `@import`s, makes its `url()`s absolute, and puts
//! the copy in a `<style>` after the original, which it disables; the
//! media script then rewrites the copy like any other sheet. Done when
//! media features are set, and on each document load after that.

use serde_json::{json, Value};
use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::PageHandle;

use super::request::{ApiRequest, Jar};
use super::Daemon;
use crate::cookie::join;

/// How deep `@import` chains are inlined; deeper ones are dropped, as a cycle guard.
const MAX_IMPORT_DEPTH: u32 = 4;

/// The hrefs of sheets the page cannot read and has not had adopted.
const UNREADABLE: &str = r"JSON.stringify((function () {
  var out = [];
  for (var i = 0; i < document.styleSheets.length; i++) {
    var s = document.styleSheets[i];
    try { void s.cssRules; } catch (e) {
      if (s.href && s.ownerNode && !s.ownerNode.__vsAdopted && out.indexOf(s.href) < 0) out.push(s.href);
    }
  }
  return out;
})())";

/// Put `css` after the sheet loaded from `href`, and disable the original.
fn adopt_script(href: &str, css: &str) -> String {
    format!(
        r"(function (href, css) {{
  for (var i = 0; i < document.styleSheets.length; i++) {{
    var s = document.styleSheets[i], n = s.ownerNode;
    if (s.href !== href || !n || n.__vsAdopted) continue;
    n.__vsAdopted = true;
    var st = document.createElement('style');
    st.setAttribute('data-vs-sheet', href);
    if (n.media && n.media.mediaText) st.media = n.media.mediaText;
    st.textContent = css;
    n.after(st);
    s.disabled = true;
  }}
  if (window.__tsMediaApply) window.__tsMediaApply();
  return 'ok';
}})({}, {})",
        json!(href),
        json!(css)
    )
}

/// `css` with every relative `url(...)` made absolute against `base`.
fn absolutize(css: &str, base: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(i) = rest.find("url(") {
        out.push_str(&rest[..i + 4]);
        rest = &rest[i + 4..];
        let Some(end) = rest.find(')') else { break };
        let raw = rest[..end].trim();
        let quote = raw.chars().next().filter(|c| *c == '"' || *c == '\'');
        let inner = quote.map_or(raw, |q| raw.trim_matches(q));
        let keep = inner.is_empty()
            || inner.starts_with('#')
            || ["data:", "blob:", "about:"]
                .iter()
                .any(|p| inner.to_ascii_lowercase().starts_with(p));
        if keep {
            out.push_str(&rest[..end]);
        } else {
            let q = quote.map(String::from).unwrap_or_default();
            out.push_str(&q);
            out.push_str(&join(base, inner));
            out.push_str(&q);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// `@import` rules of `css`: the whole rule, its URL (absolute) and its media list.
fn imports(css: &str, base: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = css[from..].find("@import") {
        let start = from + i;
        let Some(semi) = css[start..].find(';') else {
            break;
        };
        let rule = &css[start..=start + semi];
        let body = rule["@import".len()..rule.len() - 1].trim();
        let (target, media) = if let Some(r) = body.strip_prefix("url(") {
            let close = r.find(')').unwrap_or(r.len());
            (
                r[..close].trim().trim_matches(['"', '\'']),
                r.get(close + 1..).unwrap_or("").trim(),
            )
        } else {
            let q = body.chars().next().unwrap_or('"');
            let inner = &body[1..];
            let close = inner.find(q).unwrap_or(inner.len());
            (&inner[..close], inner.get(close + 1..).unwrap_or("").trim())
        };
        if !target.is_empty() {
            out.push((rule.to_string(), join(base, target), media.to_string()));
        }
        from = start + semi + 1;
    }
    out
}

impl Daemon {
    fn fetch_sheet(
        &self,
        session_id: &str,
        page_id: &str,
        href: &str,
        depth: u32,
    ) -> Option<String> {
        let req = ApiRequest {
            method: "GET".into(),
            url: href.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            max_redirects: 20,
            ignore_https_errors: false,
        };
        let res = self
            .api_request(session_id, &Jar::Page(page_id.to_string()), &req)
            .ok()?;
        if !(200..300).contains(&res.status) {
            return None;
        }
        let mut css = absolutize(&String::from_utf8_lossy(&res.body), &res.url);
        if depth < MAX_IMPORT_DEPTH {
            for (rule, url, media) in imports(&css, &res.url) {
                let inner = self
                    .fetch_sheet(session_id, page_id, &url, depth + 1)
                    .unwrap_or_default();
                let with = if media.is_empty() {
                    inner
                } else {
                    format!("@media {media} {{\n{inner}\n}}")
                };
                css = css.replacen(&rule, &with, 1);
            }
        }
        Some(css)
    }

    /// Adopt the page's unreadable stylesheets (see the module docs).
    pub(crate) fn adopt_sheets(&self, session_id: &str, page_id: &str, handle: PageHandle) {
        let Ok(EvalResult::Ok { value, .. }) = self.inner.engine.eval_js(handle, UNREADABLE) else {
            return;
        };
        let hrefs: Vec<String> = serde_json::from_str(&value).unwrap_or_default();
        for href in hrefs {
            if let Some(css) = self.fetch_sheet(session_id, page_id, &href, 0) {
                let _ = self
                    .inner
                    .engine
                    .eval_js(handle, &adopt_script(&href, &css));
            }
        }
    }

    /// Whether the session or the page emulates media features.
    pub(crate) fn emulates_media(&self, session_id: &str, page_id: &str) -> bool {
        const MEDIA: &[&str] = &[
            "colorScheme",
            "reducedMotion",
            "forcedColors",
            "contrast",
            "media",
        ];
        let sessions = self.inner.sessions.lock().expect("poisoned");
        let Some(s) = sessions.get(session_id) else {
            return false;
        };
        let set = |m: &serde_json::Map<String, Value>| {
            MEDIA
                .iter()
                .any(|k| m.get(*k).is_some_and(|v| !v.is_null()))
        };
        set(&s.emulation) || s.pages.get(page_id).is_some_and(|p| set(&p.media))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_become_absolute_and_imports_are_found() {
        let css = "a{background:url(img/a.png)} b{background:url('data:x')} @import url(\"more.css\") print; c{}";
        let out = absolutize(css, "http://h.test/s/main.css");
        assert!(out.contains("url(http://h.test/s/img/a.png)"), "{out}");
        assert!(out.contains("url('data:x')"), "{out}");
        let found = imports(&out, "http://h.test/s/main.css");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, "http://h.test/s/more.css");
        assert_eq!(found[0].2, "print");
    }
}

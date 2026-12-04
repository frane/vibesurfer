//! `vs_emulate {"isMobile": true}`: lay pages out as a phone does. A
//! page is as wide as its viewport meta tag asks (980 CSS px without
//! one, as in mobile Safari) and zoomed to fit the screen. The daemon
//! works the zoom out when a document loads (the events pump sees its
//! `domcontentloaded`) and again before a locator click if the document
//! changed since; the click point scales by it.

use serde_json::Value;
use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::PageHandle;

use super::Daemon;
use crate::error::Result;
use crate::locate::ClickSpec;

/// Layout width of a page without a viewport meta tag.
const DEFAULT_LAYOUT_WIDTH: f64 = 980.0;
/// Zoom bounds, as mobile browsers clamp them.
const MIN_ZOOM: f64 = 0.1;
const MAX_ZOOM: f64 = 10.0;

/// The viewport tag's fields, the current width, and a key that
/// changes with the document or its tag.
const MEASURE: &str = r#"JSON.stringify((function () {
  var m = document.querySelector('meta[name="viewport" i]');
  var c = m ? (m.getAttribute('content') || '') : null;
  var v = null;
  if (c !== null) {
    v = {};
    c.split(/[,;]/).forEach(function (p) {
      var kv = p.split('=').map(function (x) { return (x || '').trim().toLowerCase(); });
      if (kv[0]) v[kv[0]] = kv[1];
    });
  }
  return { w: window.innerWidth, tag: v, key: location.href + '#' + performance.timeOrigin + '#' + (c || '') };
})())"#;

/// The zoom for a page `screen` px wide whose viewport tag is `tag`.
fn zoom_for(screen: f64, tag: Option<&serde_json::Map<String, Value>>) -> f64 {
    let width = match tag {
        None => DEFAULT_LAYOUT_WIDTH,
        Some(v) => {
            let field = |k: &str| v.get(k).and_then(Value::as_str);
            match field("width") {
                Some("device-width") => screen,
                Some(w) => w.parse::<f64>().ok().filter(|w| *w > 0.0).unwrap_or(screen),
                // A scale without a width lays out at screen / scale.
                None => match field("initial-scale")
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|s| *s > 0.0)
                {
                    Some(scale) => screen / scale,
                    None => screen,
                },
            }
        }
    };
    (screen / width.max(1.0)).clamp(MIN_ZOOM, MAX_ZOOM)
}

impl Daemon {
    fn session_is_mobile(&self, session_id: &str) -> bool {
        self.inner
            .sessions
            .lock()
            .expect("poisoned")
            .get(session_id)
            .is_some_and(|s| s.emulation.get("isMobile") == Some(&Value::Bool(true)))
    }

    /// Work the page's zoom out for its current document, unless it was
    /// already for this one (`force` redoes it). Returns the zoom.
    pub(crate) fn mobile_layout(
        &self,
        session_id: &str,
        page_id: &str,
        handle: PageHandle,
        force: bool,
    ) -> Result<f64> {
        // One at a time: the screen width is the measured innerWidth
        // times the stored zoom, so a second run that measured after the
        // first set its zoom, but read the zoom from before, set a wrong
        // one (Go's parallel lab: a 390 px phone laid out 2462 px wide).
        // The document-load pump and a locator click both call this.
        static LAYOUT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = LAYOUT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(EvalResult::Ok { value, .. }) = self.inner.engine.eval_js(handle, MEASURE) else {
            return Ok(self.page_zoom(session_id, page_id));
        };
        let got: Value = serde_json::from_str(&value).unwrap_or_default();
        let key = got
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (zoom, done_for) = {
            let sessions = self.inner.sessions.lock().expect("poisoned");
            let p = sessions.get(session_id).and_then(|s| s.pages.get(page_id));
            (
                p.map_or(1.0, |p| p.zoom),
                p.map(|p| p.zoom_for.clone()).unwrap_or_default(),
            )
        };
        if !force && done_for == key {
            return Ok(zoom);
        }
        // innerWidth is in CSS px of the zoomed page.
        let screen = got
            .get("w")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_LAYOUT_WIDTH)
            * zoom;
        let next = zoom_for(screen, got.get("tag").and_then(Value::as_object));
        if (next - zoom).abs() > 1e-6 {
            self.inner.engine.set_zoom(handle, next)?;
        }
        let mut sessions = self.inner.sessions.lock().expect("poisoned");
        if let Some(p) = sessions
            .get_mut(session_id)
            .and_then(|s| s.pages.get_mut(page_id))
        {
            p.zoom = next;
            p.zoom_for = key;
        }
        Ok(next)
    }

    fn page_zoom(&self, session_id: &str, page_id: &str) -> f64 {
        let sessions = self.inner.sessions.lock().expect("poisoned");
        sessions
            .get(session_id)
            .and_then(|s| s.pages.get(page_id))
            .map_or(1.0, |p| p.zoom)
    }

    /// `click` scaled for a mobile page's zoom (worked out again if the document changed).
    pub(crate) fn mobile_click(
        &self,
        session_id: &str,
        page_id: &str,
        handle: PageHandle,
        mut click: ClickSpec,
    ) -> Result<ClickSpec> {
        if self.session_is_mobile(session_id) {
            click.zoom = self.mobile_layout(session_id, page_id, handle, false)?;
        }
        Ok(click)
    }

    /// View px per CSS px of `page_id`: its mobile zoom, else 1. Cursor
    /// primitives with `--css` take CSS px and scale by it.
    pub fn css_zoom(&self, session_id: &str, page_id: &str) -> Result<f64> {
        if !self.session_is_mobile(session_id) {
            return Ok(1.0);
        }
        let handle = self.engine_handle_for(session_id, page_id)?;
        self.mobile_layout(session_id, page_id, handle, false)
    }

    /// Before a call into a mobile page: lay it out again if its document changed.
    pub(crate) fn mobile_check(&self, session_id: &str, page_id: &str, handle: PageHandle) {
        if self.session_is_mobile(session_id) {
            let _ = self.mobile_layout(session_id, page_id, handle, false);
        }
    }

    /// The pump saw a document load in `page_id`.
    pub(crate) fn mobile_document(&self, session_id: &str, page_id: &str, handle: PageHandle) {
        if self.session_is_mobile(session_id) {
            let _ = self.mobile_layout(session_id, page_id, handle, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(json: &str) -> serde_json::Map<String, Value> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn zoom_follows_the_viewport_tag() {
        assert!((zoom_for(390.0, None) - 390.0 / 980.0).abs() < 1e-9);
        assert!((zoom_for(390.0, Some(&tag(r#"{"width":"device-width"}"#))) - 1.0).abs() < 1e-9);
        assert!((zoom_for(390.0, Some(&tag(r#"{"width":"780"}"#))) - 0.5).abs() < 1e-9);
        assert!((zoom_for(390.0, Some(&tag(r#"{"initial-scale":"2"}"#))) - 2.0).abs() < 1e-9);
    }
}

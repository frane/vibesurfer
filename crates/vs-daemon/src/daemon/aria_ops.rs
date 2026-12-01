//! `vs_aria`: a page's or an element's accessibility subtree as template
//! text, and a template matched against it (see `crate::aria`).

use std::time::{Duration, Instant};

use serde_json::Value;
use vs_protocol::{Node, Ref};

use super::Daemon;
use crate::aria::{self, TemplateNode};
use crate::error::Result;
use crate::locate::LocateRequest;

/// How long one look for the scoped element waits.
const SCOPE_WAIT: Duration = Duration::from_secs(1);
/// Between looks, while a template does not match yet.
const RETRY: Duration = Duration::from_millis(100);

/// What `vs_aria` found.
pub struct AriaResult {
    /// The scope as template text (empty when the element was not found).
    pub text: String,
    pub found: bool,
    /// With a template: whether it matched.
    pub matched: Option<bool>,
}

impl Daemon {
    fn aria_once(
        &self,
        session_id: &str,
        page_id: &str,
        scope: Option<&LocateRequest>,
        template: Option<&[TemplateNode]>,
    ) -> Result<AriaResult> {
        // The walker numbers elements as it snapshots; the engine's `refs` reads those numbers.
        let handle = self.engine_handle_for(session_id, page_id)?;
        let tree = self.inner.engine.snapshot(handle)?;
        let nodes: Vec<&Node> = match scope {
            None => tree.roots.iter().collect(),
            Some(req) => {
                // The same chain, strict, reading the element's refs.
                let mut refs_req = req.clone();
                if let Some(o) = refs_req.engine.as_object_mut() {
                    o.insert("op".into(), serde_json::json!("refs"));
                    o.insert("args".into(), serde_json::json!({}));
                }
                refs_req.wait = true;
                refs_req.click = None;
                let (reply, _) = self.locate(session_id, page_id, None, &refs_req, SCOPE_WAIT)?;
                if reply.get("k").and_then(Value::as_str) != Some("ok") {
                    return Ok(AriaResult {
                        text: String::new(),
                        found: false,
                        matched: template.map(|_| false),
                    });
                }
                let refs: Vec<Ref> = reply
                    .get("v")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .filter_map(|r| u32::try_from(r).ok())
                            .map(Ref)
                            .collect()
                    })
                    .unwrap_or_default();
                aria::find(&tree.roots, &refs)
            }
        };
        Ok(AriaResult {
            text: aria::render(&nodes),
            found: true,
            matched: template.map(|t| aria::matches(&nodes, t)),
        })
    }

    /// The scope (the page, or the element `scope` finds) as text; with a
    /// template, retried until it matches or `timeout` passes.
    pub fn aria(
        &self,
        session_id: &str,
        page_id: &str,
        scope: Option<&LocateRequest>,
        template: Option<&[TemplateNode]>,
        timeout: Duration,
    ) -> Result<AriaResult> {
        let deadline = Instant::now() + timeout;
        loop {
            let got = self.aria_once(session_id, page_id, scope, template)?;
            if got.matched != Some(false) || Instant::now() + RETRY >= deadline {
                return Ok(got);
            }
            std::thread::sleep(RETRY);
        }
    }
}

//! Lean pages: a content rule list that blocks images, fonts and media,
//! so a page read for its text costs a fraction of the memory.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};

use super::eval::run_loop_until;
use crate::engine::{EngineError, EngineResult};

use crate::backend::common::LEAN_RULES as RULES;

/// Filtered stores (sessions opened over the network) on macOS: loads
/// of link-local and `.local` hosts named literally are blocked in the
/// engine. Network.framework sends a top-level load of `169.254.x.x`
/// and mDNS names past the store's proxy, where the egress policy would
/// have refused them (loopback and private addresses do reach the proxy,
/// so `--egress-allow` still decides for those). Names that resolve to
/// link-local addresses go through the proxy and are refused there.
const EGRESS_LOCAL_RULES: &str = r#"[
{"trigger":{"url-filter":"^[a-z]+://([^/@]*@)?169\\.254\\."},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/@]*@)?[^/:]*\\.local[:/]"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/@]*@)?\\[fe[89ab]"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/@]*@)?\\[::ffff:a9fe:"},"action":{"type":"block"}}
]"#;

type Slot = Rc<RefCell<Option<Result<Retained<WKContentRuleList>, String>>>>;

/// Turn off the back/forward cache: it keeps the previous site's
/// content process alive after a navigation, hundreds of MB each. An
/// internal preference key, as `enable_media_devices` uses; a system
/// without it keeps its cache.
pub(super) fn drop_back_forward_cache(web_view: &objc2_web_kit::WKWebView) {
    unsafe {
        let prefs = web_view.configuration().preferences();
        let key = NSString::from_str("usesBackForwardCache");
        let no = objc2_foundation::NSNumber::numberWithBool(false);
        let _ = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
            let _: () = objc2::msg_send![&*prefs, setValue: &*no, forKey: &*key];
        }));
    }
}

/// Compile [`RULES`] once per engine.
pub(super) fn compile(mtm: MainThreadMarker) -> EngineResult<Retained<WKContentRuleList>> {
    compile_rules(mtm, "vs-lean", RULES)
}

/// Compile the filtered stores' egress rules once per engine.
pub(super) fn compile_egress(mtm: MainThreadMarker) -> EngineResult<Retained<WKContentRuleList>> {
    compile_rules(mtm, "vs-egress", EGRESS_LOCAL_RULES)
}

fn compile_rules(
    mtm: MainThreadMarker,
    id: &str,
    rules: &str,
) -> EngineResult<Retained<WKContentRuleList>> {
    let store = unsafe { WKContentRuleListStore::defaultStore(mtm) }
        .ok_or_else(|| EngineError::Other("no content rule list store".into()))?;
    let slot: Slot = Rc::default();
    let done = slot.clone();
    let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
        let result = match unsafe { Retained::retain(list) } {
            Some(list) => Ok(list),
            None => Err(unsafe { err.as_ref() }.map_or_else(
                || "no list".into(),
                |e| e.localizedDescription().to_string(),
            )),
        };
        *done.borrow_mut() = Some(result);
    });
    unsafe {
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str(id)),
            Some(&NSString::from_str(rules)),
            Some(&block),
        );
    }
    let check = slot.clone();
    run_loop_until(move || check.borrow().is_some(), Duration::from_secs(10));
    let result = slot.borrow_mut().take();
    match result {
        Some(Ok(list)) => Ok(list),
        Some(Err(e)) => Err(EngineError::Other(format!("{id} rules: {e}"))),
        None => Err(EngineError::Timeout {
            budget: Duration::from_secs(10),
            primitive: "lean",
            detail: "rule list compile",
        }),
    }
}

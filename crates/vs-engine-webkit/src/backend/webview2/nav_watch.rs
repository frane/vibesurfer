//! Navigations started by input (a link click, Enter, a submit). WebView2
//! has no loading flag to poll, so `arm` subscribes to the start and the
//! end of navigations before the input and `settle` waits on them after.

use std::sync::mpsc;
use std::time::Duration;

use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use webview2_com::{NavigationCompletedEventHandler, NavigationStartingEventHandler};

use super::wait::pump_until;
use crate::engine::{EngineError, EngineResult};

/// Handlers subscribed by `arm`, removed by `settle`.
pub(super) struct NavWatch {
    started: mpsc::Receiver<()>,
    done: mpsc::Receiver<()>,
    tokens: (i64, i64),
}

pub(super) fn arm(web_view: &ICoreWebView2) -> EngineResult<NavWatch> {
    let (stx, started) = mpsc::channel();
    let (dtx, done) = mpsc::channel();
    let starting = NavigationStartingEventHandler::create(Box::new(move |_, _| {
        let _ = stx.send(());
        Ok(())
    }));
    let completed = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
        let _ = dtx.send(());
        Ok(())
    }));
    let (mut st, mut ct) = (0i64, 0i64);
    unsafe { web_view.add_NavigationStarting(&starting, &raw mut st) }
        .map_err(|e| EngineError::Other(format!("add_NavigationStarting: {e}")))?;
    if let Err(e) = unsafe { web_view.add_NavigationCompleted(&completed, &raw mut ct) } {
        let _ = unsafe { web_view.remove_NavigationStarting(st) };
        return Err(EngineError::Other(format!("add_NavigationCompleted: {e}")));
    }
    Ok(NavWatch {
        started,
        done,
        tokens: (st, ct),
    })
}

pub(super) fn settle(
    web_view: &ICoreWebView2,
    watch: &NavWatch,
    grace: Duration,
    budget: Duration,
) {
    if pump_until(&watch.started, grace, "act", "").is_ok() {
        let _ = pump_until(&watch.done, budget, "act", "");
    }
    unsafe {
        let _ = web_view.remove_NavigationStarting(watch.tokens.0);
        let _ = web_view.remove_NavigationCompleted(watch.tokens.1);
    }
}

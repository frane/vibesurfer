//! Navigating a web view and waiting for the load, within the
//! navigation budget every backend uses.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2NavigationCompletedEventArgs2, COREWEBVIEW2_WEB_ERROR_STATUS,
    COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
    COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
};
use webview2_com::{ContentLoadingEventHandler, NavigationCompletedEventHandler};
use windows::core::{Interface, HSTRING, PCWSTR};

use crate::engine::{EngineError, EngineResult};

use super::wait::pump_until;

/// Navigate `web_view` to `url` and wait for `NavigationCompleted`.
///
/// As on macOS, a page whose document has started loading is usable:
/// if the budget runs out after that (a subresource that never
/// finishes), this returns `Ok`. Before it, the navigation times out.
pub(super) fn navigate_and_wait(
    web_view: &ICoreWebView2,
    url: &str,
    primitive: &'static str,
) -> EngineResult<()> {
    let (tx, rx) = mpsc::channel();
    // How the navigation ended: `None` for success, else WebView2's error status.
    let outcome: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let completed = {
        let outcome = outcome.clone();
        NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            if let Some(a) = args {
                let mut ok = windows::core::BOOL::default();
                let _ = unsafe { a.IsSuccess(&raw mut ok) };
                // WebView2 counts an HTTP error page (a 404) and a response
                // that became a download as unsuccessful. A navigation that
                // got a response loaded what the server sent: not a failure.
                let mut http = 0i32;
                if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                    let _ = unsafe { a2.HttpStatusCode(&raw mut http) };
                }
                if !ok.as_bool() && http == 0 {
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    let _ = unsafe { a.WebErrorStatus(&raw mut status) };
                    outcome.set(Some(status.0));
                }
            }
            let _ = tx.send(());
            Ok(())
        }))
    };
    // A navigation that turns into a download ends unsuccessfully too, but
    // the page is unchanged and the file is on its way: not a failure.
    let downloaded = Rc::new(Cell::new(false));
    let (dtx, drx) = mpsc::channel();
    let download_token = watch_downloads(web_view, downloaded.clone(), dtx);
    let committed = Rc::new(Cell::new(false));
    let loading = {
        let committed = committed.clone();
        ContentLoadingEventHandler::create(Box::new(move |_, _| {
            committed.set(true);
            Ok(())
        }))
    };
    let (mut completed_token, mut loading_token) = (0i64, 0i64);
    unsafe { web_view.add_NavigationCompleted(&completed, &raw mut completed_token) }
        .map_err(|e| EngineError::Other(format!("add_NavigationCompleted: {e}")))?;
    if let Err(e) = unsafe { web_view.add_ContentLoading(&loading, &raw mut loading_token) } {
        let _ = unsafe { web_view.remove_NavigationCompleted(completed_token) };
        return Err(EngineError::Other(format!("add_ContentLoading: {e}")));
    }

    let url = HSTRING::from(url);
    let budget = crate::backend::common::nav_budget();
    let waited = unsafe { web_view.Navigate(PCWSTR(url.as_ptr())) }
        .map_err(|e| EngineError::Other(format!("Navigate: {e}")))
        .and_then(
            |()| match pump_until(&rx, budget, primitive, "navigation did not finish") {
                Err(EngineError::Timeout { .. }) if committed.get() => Ok(()),
                other => other,
            },
        );
    // A response that becomes a download ends the navigation as
    // "connection aborted", and `DownloadStarting` may come just after.
    if waited.is_ok()
        && !downloaded.get()
        && outcome.get() == Some(COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0)
        && pump_until(&drx, DOWNLOAD_GRACE, primitive, "").is_ok()
    {
        downloaded.set(true);
    }

    // Unsubscribe whatever happened, so a failed navigation does not
    // leave handlers on the page for every later one.
    unwatch_downloads(web_view, download_token);
    unsafe {
        let _ = web_view.remove_ContentLoading(loading_token);
        web_view.remove_NavigationCompleted(completed_token)
    }
    .map_err(|e| EngineError::Other(format!("remove_NavigationCompleted: {e}")))?;
    waited?;
    // A navigation replaced by another one is cancelled, not failed.
    match outcome.get() {
        Some(status)
            if !downloaded.get()
                && status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 =>
        {
            Err(EngineError::Other(format!(
                "navigation failed: web error status {status}"
            )))
        }
        _ => Ok(()),
    }
}

/// How long an aborted navigation waits for its download to report.
const DOWNLOAD_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// Set `flag` (and send on `tx`) when a download starts on `web_view`.
/// Returns the handler token.
fn watch_downloads(
    web_view: &ICoreWebView2,
    flag: Rc<Cell<bool>>,
    tx: mpsc::Sender<()>,
) -> Option<i64> {
    use webview2_com::DownloadStartingEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_4;
    let v4 = web_view.cast::<ICoreWebView2_4>().ok()?;
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, _| {
        flag.set(true);
        let _ = tx.send(());
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { v4.add_DownloadStarting(&handler, &raw mut token) }.ok()?;
    Some(token)
}

fn unwatch_downloads(web_view: &ICoreWebView2, token: Option<i64>) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_4;
    if let (Some(t), Ok(v4)) = (token, web_view.cast::<ICoreWebView2_4>()) {
        let _ = unsafe { v4.remove_DownloadStarting(t) };
    }
}

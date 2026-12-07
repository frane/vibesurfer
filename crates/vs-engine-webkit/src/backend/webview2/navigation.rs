//! Navigating a web view and waiting for the load, within the
//! navigation budget every backend uses.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2NavigationCompletedEventArgs2, COREWEBVIEW2_WEB_ERROR_STATUS,
    COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
    COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
};
use webview2_com::{
    ContentLoadingEventHandler, NavigationCompletedEventHandler, SourceChangedEventHandler,
};
use windows::core::{Interface, HSTRING, PCWSTR};

use crate::engine::{EngineError, EngineResult};

use super::wait::{pump_for, pump_until};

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
    let mut load = Load::start(web_view, url, primitive)?;
    loop {
        if let Some(result) = load.poll() {
            return result;
        }
        pump_for(load.next_wake());
    }
}

/// A navigation started by [`Load::start`], finished by polling
/// [`Load::poll`]. `open` polls it between engine jobs, so the engine
/// thread serves other pages while a new page loads; `navigate_and_wait`
/// polls it in place.
pub(super) struct Load {
    web_view: ICoreWebView2,
    primitive: &'static str,
    budget: Duration,
    deadline: Instant,
    rx: mpsc::Receiver<()>,
    drx: mpsc::Receiver<()>,
    /// How the navigation ended: `None` for success, else WebView2's
    /// error status.
    outcome: Rc<Cell<Option<i32>>>,
    downloaded: Rc<Cell<bool>>,
    committed: Rc<Cell<bool>>,
    /// Set once the navigation completed as "connection aborted": the
    /// moment its download stops being waited for.
    download_grace: Option<Instant>,
    completed_token: i64,
    loading_token: i64,
    download_token: Option<i64>,
    /// The result, once known. Handlers are unsubscribed then.
    done: bool,
}

impl Load {
    /// Subscribe to the navigation's events and start it.
    pub(super) fn start(
        web_view: &ICoreWebView2,
        url: &str,
        primitive: &'static str,
    ) -> EngineResult<Self> {
        let (tx, rx) = mpsc::channel();
        let outcome: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
        let completed = {
            let outcome = outcome.clone();
            NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    let mut ok = windows::core::BOOL::default();
                    let _ = unsafe { a.IsSuccess(&raw mut ok) };
                    // WebView2 counts an HTTP error page (a 404) and a
                    // response that became a download as unsuccessful.
                    // A navigation that got a response loaded what the
                    // server sent: not a failure.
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
        // A navigation that turns into a download ends unsuccessfully
        // too, but the page is unchanged and the file is on its way: not
        // a failure.
        let downloaded = Rc::new(Cell::new(false));
        let (dtx, drx) = mpsc::channel();
        let committed = Rc::new(Cell::new(false));
        let loading = {
            let committed = committed.clone();
            ContentLoadingEventHandler::create(Box::new(move |_, _| {
                committed.set(true);
                Ok(())
            }))
        };
        let budget = crate::backend::common::nav_budget();
        let mut load = Self {
            web_view: web_view.clone(),
            primitive,
            budget,
            deadline: Instant::now() + budget,
            rx,
            drx,
            outcome,
            downloaded: downloaded.clone(),
            committed,
            download_grace: None,
            completed_token: 0,
            loading_token: 0,
            download_token: watch_downloads(web_view, downloaded, dtx),
            done: false,
        };
        // On any error below, dropping `load` unsubscribes what was
        // subscribed (a token left at 0 is a no-op to remove).
        unsafe { web_view.add_NavigationCompleted(&completed, &raw mut load.completed_token) }
            .map_err(|e| EngineError::Other(format!("add_NavigationCompleted: {e}")))?;
        unsafe { web_view.add_ContentLoading(&loading, &raw mut load.loading_token) }
            .map_err(|e| EngineError::Other(format!("add_ContentLoading: {e}")))?;
        let url = HSTRING::from(url);
        unsafe { web_view.Navigate(PCWSTR(url.as_ptr())) }
            .map_err(|e| EngineError::Other(format!("Navigate: {e}")))?;
        Ok(load)
    }

    /// The result once the navigation is over, `None` while it runs.
    /// Never blocks; the caller pumps messages between polls.
    pub(super) fn poll(&mut self) -> Option<EngineResult<()>> {
        if self.done {
            return Some(Err(EngineError::Other(format!(
                "{}: the load was already reported",
                self.primitive
            ))));
        }
        let now = Instant::now();
        if let Some(grace) = self.download_grace {
            // A response that becomes a download ends the navigation
            // as "connection aborted", and `DownloadStarting` may come
            // just after.
            if self.drx.try_recv().is_ok() {
                self.downloaded.set(true);
            } else if now < grace && !self.downloaded.get() {
                return None;
            }
            return Some(self.finish(Ok(())));
        }
        if self.rx.try_recv().is_ok() {
            if !self.downloaded.get()
                && self.outcome.get() == Some(COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0)
            {
                self.download_grace = Some(now + DOWNLOAD_GRACE);
                return self.poll();
            }
            return Some(self.finish(Ok(())));
        }
        if now < self.deadline {
            return None;
        }
        if self.committed.get() {
            return Some(self.finish(Ok(())));
        }
        Some(self.finish(Err(EngineError::Timeout {
            budget: self.budget,
            primitive: self.primitive,
            detail: "navigation did not finish",
        })))
    }

    /// How long a caller pumping in place may sleep before polling
    /// again: until the next deadline, since events wake the pump.
    fn next_wake(&self) -> Duration {
        let at = self.download_grace.unwrap_or(self.deadline);
        at.saturating_duration_since(Instant::now())
    }

    /// Unsubscribe and turn how the navigation ended into the result.
    fn finish(&mut self, waited: EngineResult<()>) -> EngineResult<()> {
        self.done = true;
        let removed = self.unsubscribe();
        waited?;
        removed?;
        // A navigation replaced by another one is cancelled, not failed.
        match self.outcome.get() {
            Some(status)
                if !self.downloaded.get()
                    && status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 =>
            {
                Err(EngineError::Other(format!(
                    "navigation failed: web error status {status}"
                )))
            }
            _ => Ok(()),
        }
    }

    /// Unsubscribe whatever happened, so a failed navigation does not
    /// leave handlers on the page for every later one.
    fn unsubscribe(&mut self) -> EngineResult<()> {
        unwatch_downloads(&self.web_view, self.download_token.take());
        let (completed, loading) = (
            std::mem::take(&mut self.completed_token),
            std::mem::take(&mut self.loading_token),
        );
        unsafe {
            let _ = self.web_view.remove_ContentLoading(loading);
            self.web_view.remove_NavigationCompleted(completed)
        }
        .map_err(|e| EngineError::Other(format!("remove_NavigationCompleted: {e}")))
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.unsubscribe();
        }
    }
}

/// How long an aborted navigation waits for its download to report.
const DOWNLOAD_GRACE: Duration = Duration::from_secs(1);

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

/// What a navigation to a fragment reported.
enum FragmentEvent {
    /// `SourceChanged` with `IsNewDocument` false: scrolled in place.
    SameDocument,
    /// `ContentLoading`: a new document is loading after all.
    NewDocument,
    /// `NavigationCompleted`.
    Completed,
}

/// Navigate `web_view` to another fragment of its current URL.
///
/// Chromium scrolls in place and loads nothing: `SourceChanged` comes
/// with `IsNewDocument` false and no `ContentLoading`, so the wait in
/// [`navigate_and_wait`] may get no `NavigationCompleted`. Done at the
/// first of those signals, or after `FRAGMENT_GRACE` with no new
/// document. A new document, should one load, is waited for as usual.
pub(super) fn navigate_to_fragment(
    web_view: &ICoreWebView2,
    url: &str,
    primitive: &'static str,
) -> EngineResult<()> {
    use crate::backend::common::FRAGMENT_GRACE;

    let (tx, rx) = mpsc::channel();
    let source = {
        let tx = tx.clone();
        SourceChangedEventHandler::create(Box::new(move |_, args| {
            let mut new_doc = windows::core::BOOL::default();
            if let Some(a) = args {
                let _ = unsafe { a.IsNewDocument(&raw mut new_doc) };
            }
            if !new_doc.as_bool() {
                let _ = tx.send(FragmentEvent::SameDocument);
            }
            Ok(())
        }))
    };
    let loading = {
        let tx = tx.clone();
        ContentLoadingEventHandler::create(Box::new(move |_, _| {
            let _ = tx.send(FragmentEvent::NewDocument);
            Ok(())
        }))
    };
    let completed = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
        let _ = tx.send(FragmentEvent::Completed);
        Ok(())
    }));
    let (mut st, mut lt, mut ct) = (0i64, 0i64, 0i64);
    let subscribed = unsafe { web_view.add_SourceChanged(&source, &raw mut st) }
        .and_then(|()| unsafe { web_view.add_ContentLoading(&loading, &raw mut lt) })
        .and_then(|()| unsafe { web_view.add_NavigationCompleted(&completed, &raw mut ct) })
        .map_err(|e| EngineError::Other(format!("subscribe navigation events: {e}")));

    let url = HSTRING::from(url);
    let waited = subscribed
        .and_then(|()| {
            unsafe { web_view.Navigate(PCWSTR(url.as_ptr())) }
                .map_err(|e| EngineError::Other(format!("Navigate: {e}")))
        })
        .and_then(|()| match pump_until(&rx, FRAGMENT_GRACE, primitive, "") {
            Ok(FragmentEvent::NewDocument) => {
                let budget = crate::backend::common::nav_budget();
                loop {
                    match pump_until(&rx, budget, primitive, "navigation did not finish") {
                        Ok(FragmentEvent::Completed) | Err(EngineError::Timeout { .. }) => {
                            break Ok(())
                        }
                        Ok(_) => {}
                        Err(e) => break Err(e),
                    }
                }
            }
            Ok(_) | Err(EngineError::Timeout { .. }) => Ok(()),
            Err(e) => Err(e),
        });

    // A token left at 0 was never subscribed; removing it is a no-op.
    unsafe {
        let _ = web_view.remove_SourceChanged(st);
        let _ = web_view.remove_ContentLoading(lt);
        let _ = web_view.remove_NavigationCompleted(ct);
    }
    waited
}

//! Bounded waits on WebView2's asynchronous calls.
//!
//! Every WebView2 call that does work (creating the browser process or a
//! controller, running script, a DevTools call, reading cookies, a
//! capture) reports through a completion handler, delivered as a window
//! message. `webview2_com`'s own helpers wait for it by pumping messages
//! with no deadline, so one completion that never came wedged the
//! daemon's main thread and every call queued behind it. These waits
//! pump until the handler reports or the budget runs out; a completion
//! that arrives after that is dropped.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

use crate::engine::{EngineError, EngineResult};

/// Creating a browser process or a controller. A cold start spends
/// seconds before the first completion, as a cold WKWebView does (see
/// the macOS launch budget).
pub(in crate::backend) const SETUP_BUDGET: Duration = Duration::from_secs(45);

/// Any other call: a script, a DevTools call, cookies, a capture.
pub(in crate::backend) const CALL_BUDGET: Duration = Duration::from_secs(30);

/// Pump window messages until `rx` yields a value or `budget` runs out.
pub(in crate::backend) fn pump_until<T>(
    rx: &Receiver<T>,
    budget: Duration,
    primitive: &'static str,
    detail: &'static str,
) -> EngineResult<T> {
    let deadline = Instant::now() + budget;
    let mut msg = MSG::default();
    loop {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(TryRecvError::Disconnected) => {
                return Err(EngineError::Other(format!(
                    "{primitive}: the completion handler was released without reporting"
                )))
            }
            Err(TryRecvError::Empty) => {}
        }
        // SAFETY: standard message pump on the thread that owns the
        // web views.
        let drained = unsafe {
            let mut any = false;
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
                any = true;
            }
            any
        };
        if drained {
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(EngineError::Timeout {
                budget,
                primitive,
                detail,
            });
        }
        let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: waits for a message or the timeout; no handles.
        unsafe {
            MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

/// Dispatch the window messages that are waiting, or, with none, sleep
/// until one arrives or `max` passes. One round of a caller's own poll
/// loop.
pub(in crate::backend) fn pump_for(max: Duration) {
    let mut msg = MSG::default();
    // SAFETY: standard message pump on the thread that owns the web
    // views; the wait takes no handles.
    unsafe {
        let mut any = false;
        while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
            any = true;
        }
        if !any {
            let ms = u32::try_from(max.as_millis()).unwrap_or(u32::MAX).max(1);
            MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

/// Start an asynchronous WebView2 call and wait for its completion.
///
/// `handler` builds the completion handler around the sender it is
/// given; `start` makes the call with it. The handler should send even
/// on error, so the failure comes back instead of the timeout.
pub(in crate::backend) fn run_async<H, T>(
    primitive: &'static str,
    budget: Duration,
    handler: impl FnOnce(Sender<EngineResult<T>>) -> H,
    start: impl FnOnce(&H) -> windows::core::Result<()>,
) -> EngineResult<T> {
    let (tx, rx) = mpsc::channel();
    let h = handler(tx);
    start(&h).map_err(|e| EngineError::Other(format!("{primitive}: {e}")))?;
    pump_until(&rx, budget, primitive, "no completion")?
}

/// An asynchronous WebView2 call started by [`start_async`]: polled
/// without blocking, so the engine thread serves other calls meanwhile.
pub(in crate::backend) struct Pending<T> {
    rx: Receiver<EngineResult<T>>,
    /// The completion handler, kept alive until it reports.
    _handler: Box<dyn std::any::Any>,
    primitive: &'static str,
    budget: Duration,
    deadline: Instant,
}

impl<T> Pending<T> {
    /// The call's result once it reported or its budget ran out; `None`
    /// while it runs.
    pub(in crate::backend) fn poll(&self) -> Option<EngineResult<T>> {
        match self.rx.try_recv() {
            Ok(v) => Some(v),
            Err(TryRecvError::Disconnected) => Some(Err(EngineError::Other(format!(
                "{}: the completion handler was released without reporting",
                self.primitive
            )))),
            Err(TryRecvError::Empty) if Instant::now() >= self.deadline => {
                Some(Err(EngineError::Timeout {
                    budget: self.budget,
                    primitive: self.primitive,
                    detail: "no completion",
                }))
            }
            Err(TryRecvError::Empty) => None,
        }
    }
}

/// Start an asynchronous WebView2 call without waiting for it; see
/// [`run_async`] for `handler` and `start`.
pub(in crate::backend) fn start_async<H: 'static, T>(
    primitive: &'static str,
    budget: Duration,
    handler: impl FnOnce(Sender<EngineResult<T>>) -> H,
    start: impl FnOnce(&H) -> windows::core::Result<()>,
) -> EngineResult<Pending<T>> {
    let (tx, rx) = mpsc::channel();
    let h = handler(tx);
    start(&h).map_err(|e| EngineError::Other(format!("{primitive}: {e}")))?;
    Ok(Pending {
        rx,
        _handler: Box::new(h),
        primitive,
        budget,
        deadline: Instant::now() + budget,
    })
}

/// The error a completion handler reports, named after its call.
pub(in crate::backend) fn failed(primitive: &str, e: &windows::core::Error) -> EngineError {
    EngineError::Other(format!("{primitive}: {e}"))
}

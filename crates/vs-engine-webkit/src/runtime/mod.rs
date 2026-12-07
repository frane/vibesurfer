//! Engine thread + channel bridge.
//!
//! WebKit on either platform must be driven from the thread that owns
//! its run loop (`GMainLoop` on Linux, `CFRunLoop` on macOS). The
//! daemon's Tokio workers can not call WebKit directly. [`EngineRuntime`]
//! owns a dedicated OS thread, lets the platform construct the engine
//! on that thread, and dispatches every call from the daemon over an
//! `mpsc` channel.
//!
//! Every wrapper method on [`EngineRuntime`] (e.g. [`EngineRuntime::open`])
//! is synchronous and blocks until the engine thread replies. The
//! daemon wraps these in `tokio::task::spawn_blocking` to keep them
//! off Tokio's worker threads.

#![allow(clippy::result_unit_err, clippy::must_use_candidate)]

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vs_protocol::{Ref, Tree};

use crate::engine::{
    ActTarget, Action, AuthBlob, CaptureScope, DataStore, Download, DownloadEntry, DownloadSource,
    Engine, EngineCapabilities, EngineError, EngineResult, LayoutBox, OpenStart, PageHandle,
    Viewport, WaitCondition,
};

/// How long after input a navigation may take to start and still be
/// waited for. With navigation policy decided in a few ms, a link's
/// navigation starts well inside this; a click that does not navigate
/// pays it once.
const NAV_GRACE: Duration = Duration::from_millis(150);

/// How long a navigation input started is waited for before the reply
/// goes out with whatever has committed.
const NAV_SETTLE: Duration = Duration::from_secs(5);

/// How long to wait for a navigation to start after input. The input
/// shim marks a click on a link or an uncancelled submit (see
/// `input_shim.js`); then the load is coming, and on a loaded machine
/// it can start well after [`NAV_GRACE`], so it gets the whole
/// [`NAV_SETTLE`]. Without the mark, a click that navigates nothing
/// pays only the short grace.
fn navigation_grace(e: &mut dyn Engine, page: PageHandle) -> Duration {
    let js = "(function(){var s=window.__vsInput;var n=s&&s.nav;if(s)s.nav=0;\
              return !!n&&Date.now()-n<2000})()";
    match e.eval_js(page, js) {
        Ok(crate::inspector::EvalResult::Ok { value, .. }) if value == "true" => NAV_SETTLE,
        _ => NAV_GRACE,
    }
}

/// An engine call that returned before its result was ready. Polled on
/// the engine thread between jobs; returns true once it has replied.
type Waiter = Box<dyn FnMut(&mut dyn Engine) -> bool>;

/// One unit of work for the engine thread. It may leave a [`Waiter`]
/// behind instead of replying at once.
type Job = Box<dyn FnOnce(&mut dyn Engine, &mut Vec<Waiter>) + Send>;

/// Run an engine op, turning a panic into an error. On macOS the op runs
/// on the Cocoa main thread inside an Obj-C run-loop frame, where an
/// unwinding panic is undefined behavior that can take the whole daemon
/// down ("could not connect to the server" on the next request); a
/// message-bearing error is far better than the bare `ENGINE_CRASH` a
/// dropped reply channel would produce.
fn guarded<R>(f: impl FnOnce() -> EngineResult<R>) -> EngineResult<R> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|payload| Err(EngineError::Other(panic_message(&payload))))
}

/// Poll every waiter once, dropping the ones that replied.
fn poll_waiters(engine: &mut dyn Engine, waiters: &mut Vec<Waiter>) {
    waiters.retain_mut(|w| !w(engine));
}

/// Extract a human-readable message from a `catch_unwind` payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string());
    format!("engine panicked: {detail}")
}

/// Owns the engine thread and exposes a synchronous facade.
///
/// Drop semantics: dropping the runtime closes the command channel,
/// which causes the engine thread to exit its loop and drop the
/// engine. The destructor joins the thread.
/// Called after a job is queued, to nudge a host loop that is asleep.
///
/// An `mpsc` send is invisible to a platform run loop, so a
/// [`MainThreadDispatcher`] host cannot block waiting for work — it has
/// to wake periodically and poll, trading idle CPU against how long a
/// queued job sits. With a waker installed the host can sleep properly
/// and be woken the moment a job lands, which removes both costs.
///
/// Must be safe to call from any thread.
pub type Waker = Box<dyn Fn() + Send + Sync>;

pub struct EngineRuntime {
    sender: Option<mpsc::Sender<Job>>,
    handle: Option<JoinHandle<()>>,
    waker: Option<Waker>,
}

impl std::fmt::Debug for EngineRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineRuntime")
            .field("running", &self.sender.is_some())
            .finish_non_exhaustive()
    }
}

impl EngineRuntime {
    /// Spawn the engine thread and construct the engine *on that thread*
    /// via `make`. This is the only correct construction point: the
    /// platform run loop must be initialized on the same thread that
    /// later drives WebKit.
    ///
    /// Returns once the engine thread has signaled it is ready.
    pub fn spawn<F>(make: F) -> EngineResult<Self>
    where
        F: FnOnce() -> EngineResult<Box<dyn Engine>> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<EngineResult<()>>(1);

        let handle = thread::Builder::new()
            .name("vibesurfer-engine".into())
            .spawn(move || {
                let mut engine = match make() {
                    Ok(e) => {
                        let _ = ready_tx.send(Ok(()));
                        e
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };

                let mut waiters: Vec<Waiter> = Vec::new();
                loop {
                    // With calls pending, look in on them between jobs
                    // rather than block on the next job.
                    let job = if waiters.is_empty() {
                        match rx.recv() {
                            Ok(job) => Some(job),
                            Err(_) => break,
                        }
                    } else {
                        match rx.recv_timeout(Duration::from_millis(1)) {
                            Ok(job) => Some(job),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };
                    if let Some(job) = job {
                        job(engine.as_mut(), &mut waiters);
                    }
                    poll_waiters(engine.as_mut(), &mut waiters);
                }
                // Channel closed: drop the engine on this thread and exit.
                drop(engine);
            })
            .map_err(|e| EngineError::Other(format!("spawn engine thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                return Err(EngineError::Crashed);
            }
        }

        Ok(Self {
            sender: Some(tx),
            handle: Some(handle),
            // The spawned-thread runtime blocks on `rx.recv()`, so it is
            // already woken by the send itself.
            waker: None,
        })
    }

    /// Construct a runtime whose engine runs on the *caller'\''s* thread.
    /// No internal thread is spawned. The returned [`MainThreadDispatcher`]
    /// drives the engine: call [`MainThreadDispatcher::tick`] in the
    /// caller'\''s loop to drain one queued job, or [`MainThreadDispatcher::run_until`]
    /// to block until a stop flag fires.
    ///
    /// Use this when the engine is bound to a specific OS thread (e.g.
    /// the macOS Cocoa main thread, where `WKWebView` must run).
    pub fn dispatcher(engine: Box<dyn Engine>) -> (Self, MainThreadDispatcher) {
        let (tx, rx) = mpsc::channel::<Job>();
        let runtime = Self {
            sender: Some(tx),
            handle: None,
            waker: None,
        };
        let dispatcher = MainThreadDispatcher {
            engine,
            rx,
            waiters: Vec::new(),
        };
        (runtime, dispatcher)
    }

    /// Install the [`Waker`] the host loop is woken by.
    ///
    /// Call before the runtime is shared. Without one the host must
    /// poll; with one it can sleep until there is actually work.
    #[must_use]
    pub fn with_waker(mut self, waker: Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    /// Cleanly shut down: close the channel and join the thread.
    /// Idempotent — calling shutdown twice is a no-op.
    pub fn shutdown(&mut self) {
        drop(self.sender.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    fn dispatch<R, F>(&self, f: F) -> EngineResult<R>
    where
        F: FnOnce(&mut dyn Engine) -> EngineResult<R> + Send + 'static,
        R: Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel::<EngineResult<R>>(1);
        self.send(Box::new(move |engine, _| {
            let _ = reply_tx.send(guarded(|| f(engine)));
        }))?;
        reply_rx.recv().map_err(|_| EngineError::Crashed)?
    }

    /// Queue `job` and wake the host loop.
    fn send(&self, job: Job) -> EngineResult<()> {
        let sender = self.sender.as_ref().ok_or(EngineError::Closed)?;
        sender.send(job).map_err(|_| EngineError::Closed)?;
        // Wake the host loop *after* the job is queued, so it cannot
        // wake, find nothing, and go back to sleep past this job.
        if let Some(waker) = &self.waker {
            waker();
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Synchronous facade for every Engine method.
    // -----------------------------------------------------------------

    /// Open a page. The engine thread serves other calls while the
    /// page's first load runs (see [`Engine::open_start`]); this caller
    /// gets its reply when the load is done.
    pub fn open(&self, url: &str, store: &DataStore) -> EngineResult<PageHandle> {
        let url = url.to_string();
        let store = store.clone();
        let (reply_tx, reply_rx) = mpsc::sync_channel::<EngineResult<PageHandle>>(1);
        self.send(Box::new(move |engine, waiters| {
            match guarded(|| engine.open_start(&url, &store)) {
                Ok(OpenStart::Done(page)) => {
                    let _ = reply_tx.send(Ok(page));
                }
                Err(e) => {
                    let _ = reply_tx.send(Err(e));
                }
                Ok(OpenStart::Pending(ticket)) => waiters.push(Box::new(move |engine| {
                    let result = match guarded(|| Ok(engine.open_poll(ticket))) {
                        Ok(None) => return false,
                        Ok(Some(result)) => result,
                        Err(e) => Err(e),
                    };
                    let _ = reply_tx.send(result);
                    true
                })),
            }
        }))?;
        reply_rx.recv().map_err(|_| EngineError::Crashed)?
    }

    pub fn drop_store(&self, key: &str) -> EngineResult<()> {
        let key = key.to_string();
        self.dispatch(move |e| e.drop_store(&key))
    }

    pub fn navigate(&self, page: PageHandle, url: &str) -> EngineResult<()> {
        let url = url.to_string();
        self.dispatch(move |e| e.navigate(page, &url))
    }

    pub fn load_html(&self, page: PageHandle, url: &str, html: &str) -> EngineResult<()> {
        let url = url.to_string();
        let html = html.to_string();
        self.dispatch(move |e| e.load_html(page, &url, &html))
    }

    pub fn close(&self, page: PageHandle) -> EngineResult<()> {
        self.dispatch(move |e| e.close(page))
    }

    pub fn enable_webauthn(&self, page: PageHandle) -> EngineResult<()> {
        self.dispatch(move |e| e.enable_webauthn(page))
    }

    pub fn add_init_script(&self, page: PageHandle, source: &str) -> EngineResult<()> {
        let source = source.to_string();
        self.dispatch(move |e| e.add_init_script(page, &source))
    }

    pub fn block_resources(&self, page: PageHandle) -> EngineResult<()> {
        self.dispatch(move |e| e.block_resources(page))
    }

    pub fn snapshot(&self, page: PageHandle) -> EngineResult<Tree> {
        self.dispatch(move |e| e.snapshot(page))
    }

    /// Snapshot the tree and read the console buffer in a single
    /// main-thread hop. `vs_view` needs both (the tree, plus the
    /// console entries behind its `? console_error` warning); folding
    /// the cheap native console read into the snapshot dispatch avoids
    /// a second round trip on every view. The console read is a buffer
    /// borrow, so it adds no measurable cost.
    pub fn snapshot_with_console(
        &self,
        page: PageHandle,
    ) -> EngineResult<(Tree, Vec<crate::inspector::ConsoleEntry>)> {
        self.dispatch(move |e| {
            let tree = e.snapshot(page)?;
            let console = e.console_entries(page)?;
            Ok((tree, console))
        })
    }

    pub fn act(
        &self,
        page: PageHandle,
        target: ActTarget,
        action: Action,
        mode: crate::engine::InputMode,
    ) -> EngineResult<()> {
        self.dispatch(move |e| e.act(page, target, action, mode))
    }

    /// Perform an action and snapshot the resulting tree in a single
    /// main-thread hop. `vs_act` always snapshots right after acting, so
    /// folding the two into one dispatch removes a full engine round
    /// trip (~10ms) from every action. The backend's `act` already
    /// settles input + flushes rAF before returning, so the snapshot
    /// sees the post-action DOM exactly as the two-call form did.
    pub fn act_and_snapshot(
        &self,
        page: PageHandle,
        target: ActTarget,
        action: Action,
        mode: crate::engine::InputMode,
    ) -> EngineResult<Tree> {
        // A click, a key (Enter) or a submit may navigate: wait for it so
        // the snapshot is of the new document, not the one it is leaving.
        let navigates = matches!(action, Action::Click | Action::Key { .. } | Action::Submit);
        self.dispatch(move |e| {
            if navigates {
                e.arm_navigation_watch(page)?;
            }
            e.act(page, target, action, mode)?;
            if navigates {
                let grace = navigation_grace(e, page);
                let _ = e.settle_navigation(page, grace, NAV_SETTLE);
            }
            e.snapshot(page)
        })
    }

    /// [`Self::cursor_op`], then wait for a navigation the click started
    /// (see [`Engine::settle_navigation`]). For agent clicks; test
    /// clients track navigation themselves.
    pub fn cursor_op_settled(
        &self,
        page: PageHandle,
        op: crate::engine::CursorOp,
        mode: crate::engine::InputMode,
    ) -> EngineResult<()> {
        self.dispatch(move |e| {
            e.arm_navigation_watch(page)?;
            e.cursor_op(page, op, mode)?;
            let grace = navigation_grace(e, page);
            let _ = e.settle_navigation(page, grace, NAV_SETTLE);
            Ok(())
        })
    }

    pub fn wait(
        &self,
        page: PageHandle,
        cond: WaitCondition,
        budget: Duration,
    ) -> EngineResult<()> {
        self.dispatch(move |e| e.wait(page, cond, budget))
    }

    pub fn capture(&self, page: PageHandle, scope: CaptureScope) -> EngineResult<PathBuf> {
        self.dispatch(move |e| e.capture(page, scope))
    }

    pub fn capture_live(&self, page: PageHandle, max_width: u32) -> EngineResult<PathBuf> {
        self.dispatch(move |e| e.capture_live(page, max_width))
    }

    pub fn record_begin(
        &self,
        page: PageHandle,
        tx: std::sync::mpsc::Sender<crate::engine::RecFrame>,
        fps: u32,
        max_width: u32,
    ) -> EngineResult<()> {
        self.dispatch(move |e| e.record_begin(page, tx, fps, max_width))
    }

    pub fn record_end(&self, page: PageHandle) -> EngineResult<()> {
        self.dispatch(move |e| e.record_end(page))
    }

    pub fn layout(&self, page: PageHandle, refs: Vec<Ref>) -> EngineResult<Vec<LayoutBox>> {
        self.dispatch(move |e| e.layout(page, &refs))
    }

    pub fn download(
        &self,
        page: PageHandle,
        source: DownloadSource,
        budget: Duration,
    ) -> EngineResult<Download> {
        self.dispatch(move |e| e.download(page, source, budget))
    }

    pub fn download_list(&self, page: PageHandle) -> EngineResult<Vec<DownloadEntry>> {
        self.dispatch(move |e| e.download_list(page))
    }

    pub fn set_viewport(&self, page: PageHandle, viewport: Viewport) -> EngineResult<()> {
        self.dispatch(move |e| e.set_viewport(page, viewport))
    }

    pub fn save_auth(&self, page: PageHandle) -> EngineResult<AuthBlob> {
        self.dispatch(move |e| e.save_auth(page))
    }

    pub fn load_auth(&self, page: PageHandle, blob: AuthBlob) -> EngineResult<()> {
        self.dispatch(move |e| e.load_auth(page, &blob))
    }

    pub fn console_entries(
        &self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::ConsoleEntry>> {
        self.dispatch(move |e| e.console_entries(page))
    }

    pub fn network_entries(
        &self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::NetworkEntry>> {
        self.dispatch(move |e| e.network_entries(page))
    }

    pub fn request_detail(
        &self,
        page: PageHandle,
        seq: u64,
    ) -> EngineResult<Option<crate::inspector::RequestDetail>> {
        self.dispatch(move |e| e.request_detail(page, seq))
    }

    pub fn eval_js(
        &self,
        page: PageHandle,
        expr: &str,
    ) -> EngineResult<crate::inspector::EvalResult> {
        let expr = expr.to_string();
        self.dispatch(move |e| e.eval_js(page, &expr))
    }

    pub fn eval_js_in_frame(
        &self,
        page: PageHandle,
        frame: &str,
        expr: &str,
    ) -> EngineResult<crate::inspector::EvalResult> {
        let (frame, expr) = (frame.to_string(), expr.to_string());
        self.dispatch(move |e| e.eval_js_in_frame(page, &frame, &expr))
    }

    pub fn storage(
        &self,
        page: PageHandle,
        scope: crate::inspector::StorageScope,
    ) -> EngineResult<Vec<crate::inspector::StorageEntry>> {
        self.dispatch(move |e| e.storage(page, scope))
    }

    pub fn cookie_events(
        &self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::CookieEvent>> {
        self.dispatch(move |e| e.cookie_events(page))
    }

    pub fn type_text(
        &self,
        page: PageHandle,
        text: &str,
        mode: crate::engine::InputMode,
    ) -> EngineResult<()> {
        let text = text.to_string();
        self.dispatch(move |e| e.type_text(page, &text, mode))
    }

    pub fn cursor_op(
        &self,
        page: PageHandle,
        op: crate::engine::CursorOp,
        mode: crate::engine::InputMode,
    ) -> EngineResult<()> {
        self.dispatch(move |e| e.cursor_op(page, op, mode))
    }

    pub fn scripts(&self, page: PageHandle) -> EngineResult<Vec<crate::inspector::ScriptEntry>> {
        self.dispatch(move |e| e.scripts(page))
    }

    pub fn script_source(
        &self,
        page: PageHandle,
        seq: u64,
    ) -> EngineResult<Option<crate::inspector::ScriptSource>> {
        self.dispatch(move |e| e.script_source(page, seq))
    }

    pub fn dom(
        &self,
        page: PageHandle,
        r: vs_protocol::Ref,
        extra_props: Vec<String>,
    ) -> EngineResult<Option<crate::inspector::DomDetail>> {
        self.dispatch(move |e| e.dom(page, r, &extra_props))
    }

    pub fn performance(
        &self,
        page: PageHandle,
    ) -> EngineResult<crate::inspector::PerformanceMetrics> {
        self.dispatch(move |e| e.performance(page))
    }

    pub fn drop_data(
        &self,
        page: PageHandle,
        x: f64,
        y: f64,
        data: crate::engine::DropData,
    ) -> EngineResult<bool> {
        self.dispatch(move |e| e.drop_data(page, x, y, &data))
    }

    pub fn crash(&self, page: PageHandle) -> EngineResult<()> {
        self.dispatch(move |e| e.crash(page))
    }

    pub fn set_zoom(&self, page: PageHandle, zoom: f64) -> EngineResult<()> {
        self.dispatch(move |e| e.set_zoom(page, zoom))
    }

    pub fn cookies(
        &self,
        page: PageHandle,
        op: crate::engine::CookieOp,
    ) -> EngineResult<Vec<crate::engine::CookieData>> {
        self.dispatch(move |e| e.cookies(page, op))
    }

    pub fn main_response(
        &self,
        page: PageHandle,
    ) -> EngineResult<Option<crate::inspector::MainResponse>> {
        self.dispatch(move |e| e.main_response(page))
    }

    pub fn capabilities(&self) -> EngineResult<EngineCapabilities> {
        self.dispatch(|e| Ok(e.capabilities()))
    }

    pub fn set_popups(&self, page: PageHandle, on: bool) -> EngineResult<()> {
        self.dispatch(move |e| e.set_popups(page, on))
    }

    pub fn popup_feed(&self) -> EngineResult<Option<std::sync::Arc<crate::engine::PopupFeed>>> {
        self.dispatch(|e| Ok(e.popup_feed()))
    }
}

impl Drop for EngineRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Drives an engine that lives on the caller'\''s thread (typically the
/// OS main thread on macOS, since `WKWebView` is pinned there). The
/// driver owns the engine and a receiver for jobs sent by the runtime
/// handle that the daemon holds.
pub struct MainThreadDispatcher {
    engine: Box<dyn Engine>,
    rx: mpsc::Receiver<Job>,
    waiters: Vec<Waiter>,
}

impl MainThreadDispatcher {
    /// Look in on pending calls, then drain one job if available.
    /// Returns `Ok(true)` if a job was executed, `Ok(false)` if the
    /// queue is currently empty, `Err(())` if the channel is closed
    /// (the runtime was dropped — the dispatcher should exit its loop).
    /// A pending call finishes on a later tick, once the host loop has
    /// run the engine's events.
    pub fn tick(&mut self) -> Result<bool, ()> {
        poll_waiters(self.engine.as_mut(), &mut self.waiters);
        match self.rx.try_recv() {
            Ok(job) => {
                job(self.engine.as_mut(), &mut self.waiters);
                Ok(true)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(()),
        }
    }

    /// True while a call is pending (see [`Engine::open_start`]): the
    /// host loop should come back soon rather than sleep long, since a
    /// pending call can also finish by running out of time.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.waiters.is_empty()
    }

    /// Block until a job arrives or the channel is closed; execute one
    /// job. Returns `Ok(true)` after running, `Err(())` on closed.
    pub fn tick_blocking(&mut self) -> Result<bool, ()> {
        poll_waiters(self.engine.as_mut(), &mut self.waiters);
        match self.rx.recv() {
            Ok(job) => {
                job(self.engine.as_mut(), &mut self.waiters);
                Ok(true)
            }
            Err(_) => Err(()),
        }
    }
}

#[cfg(test)]
mod tests;

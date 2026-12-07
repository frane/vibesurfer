//! [`Engine`] for [`Webview2Backend`]: each primitive looks up the page
//! and calls into the shared logic in [`crate::backend::common`] or the
//! WebView2 helpers in the sibling modules.

use std::path::PathBuf;
use std::time::Duration;

use vs_protocol::{Ref, Tree};

use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler};
use windows::core::w;
use windows::Win32::Foundation::RECT;

use crate::backend::common::{FragmentNav, SNAPSHOT_DOM_WALKER_JS as SNAPSHOT_JS};
use crate::engine::{
    ActTarget, Action, AuthBlob, CaptureScope, CursorOp, DataStore, Download, DownloadEntry,
    DownloadSource, Engine, EngineCapabilities, EngineError, EngineResult, InputMode, LayoutBox,
    OpenStart, PageHandle, Viewport, WaitCondition,
};

use super::cookies;
use super::host::host_view;
use super::input::{
    cdp_drag, cdp_move_held, input_counts, point_at, wait_released, wv2_move_along_path,
    wv2_press_release, wv2_wheel,
};
use super::navigation::{navigate_and_wait, navigate_to_fragment, Load};
use super::script::{
    add_init_script, call_cdp, cdp_click, cdp_key_events, cdp_mouse, execute_script,
};
use super::wait::{failed, pump_for, run_async, CALL_BUDGET};
use super::{Opening, OpeningStage, ViewOrigin, Webview2Backend};

impl Engine for Webview2Backend {
    fn open(&mut self, url: &str, store: &DataStore) -> EngineResult<PageHandle> {
        let ticket = match self.open_start(url, store)? {
            OpenStart::Done(page) => return Ok(page),
            OpenStart::Pending(ticket) => ticket,
        };
        loop {
            if let Some(result) = self.open_poll(ticket) {
                return result;
            }
            // Completions arrive as messages and end the wait early.
            pump_for(Duration::from_millis(50));
        }
    }

    fn open_start(&mut self, url: &str, store: &DataStore) -> EngineResult<OpenStart> {
        // Environment, then a composition controller on the page's own
        // window, then the view's wiring (`host_view`), then the load.
        // Starting the browser and loading run in other processes, so
        // `open_poll` finishes the open between engine jobs and other
        // pages are served meanwhile.
        let host = super::new_host_hwnd()?;
        let launching = self.launch_start(store, host.hwnd())?;
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.opening.insert(
            ticket,
            Opening {
                url: url.to_string(),
                origin: (
                    store.key().map(str::to_string),
                    matches!(store, DataStore::Proxied { .. }),
                ),
                stage: OpeningStage::Launch(host, launching),
            },
        );
        Ok(OpenStart::Pending(ticket))
    }

    fn open_poll(&mut self, ticket: u64) -> Option<EngineResult<PageHandle>> {
        let Some(mut o) = self.opening.remove(&ticket) else {
            return Some(Err(EngineError::Other("no open is pending".into())));
        };
        loop {
            match o.stage {
                OpeningStage::Launch(host, mut launching) => {
                    let Some(launched) = self.launch_poll(&mut launching) else {
                        o.stage = OpeningStage::Launch(host, launching);
                        break;
                    };
                    let (environment, controller) = match launched {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    let (profile_key, proxied) = o.origin.clone();
                    let origin = ViewOrigin {
                        environment,
                        profile_key,
                        proxied,
                    };
                    let page = match host_view(&origin, host, controller, &self.popups) {
                        Ok(p) => p,
                        Err(e) => return Some(Err(e)),
                    };
                    let load = match Load::start(&page.web_view, &o.url, "open") {
                        Ok(l) => l,
                        Err(e) => return Some(Err(e)),
                    };
                    o.stage = OpeningStage::Load(Box::new(page), load);
                }
                OpeningStage::Load(page, mut load) => {
                    match load.poll() {
                        None => {
                            o.stage = OpeningStage::Load(page, load);
                            break;
                        }
                        Some(Err(e)) => return Some(Err(e)),
                        Some(Ok(())) => {}
                    }
                    let handle = self.alloc_handle();
                    page.me.set(Some(handle));
                    self.pages.insert(handle, *page);
                    return Some(Ok(handle));
                }
            }
        }
        self.opening.insert(ticket, o);
        None
    }

    fn drop_store(&mut self, key: &str) -> EngineResult<()> {
        // An isolated session's InPrivate profile goes with its last
        // page; a proxied one also has its own browser process.
        self.forget_environment(key);
        Ok(())
    }

    fn navigate(&mut self, page: PageHandle, url: &str) -> EngineResult<()> {
        // The document-start scripts survive the navigation, so this
        // only has to navigate and wait.
        let web_view = self.page_mut(page)?.web_view.clone();
        // A fragment of the current URL scrolls in place, with no load.
        let mut current = windows::core::PWSTR(std::ptr::null_mut());
        let current = if unsafe { web_view.Source(&raw mut current) }.is_ok() && !current.is_null()
        {
            webview2_com::take_pwstr(current)
        } else {
            String::new()
        };
        match crate::backend::common::fragment_navigation(&current, url) {
            // Assigned from script: Chromium may treat an API load of
            // the URL a page shows as a reload.
            Some(FragmentNav::Current) => {
                let js = crate::backend::common::assign_location_js(url);
                execute_script(&web_view, &js).map(drop)
            }
            Some(FragmentNav::Other) => navigate_to_fragment(&web_view, url, "navigate"),
            None => navigate_and_wait(&web_view, url, "navigate"),
        }
    }

    fn add_init_script(&mut self, page: PageHandle, source: &str) -> EngineResult<()> {
        let web_view = self.page_mut(page)?.web_view.clone();
        add_init_script(&web_view, source)?;
        Ok(())
    }

    fn arm_navigation_watch(&mut self, page: PageHandle) -> EngineResult<()> {
        let web_view = self.page_mut(page)?.web_view.clone();
        let watch = super::nav_watch::arm(&web_view)?;
        if let Some(old) = self.nav_watches.insert(page, watch) {
            // An earlier watch never settled: unsubscribe it now.
            super::nav_watch::settle(&web_view, &old, Duration::ZERO, Duration::ZERO);
        }
        Ok(())
    }

    fn settle_navigation(
        &mut self,
        page: PageHandle,
        grace: Duration,
        budget: Duration,
    ) -> EngineResult<()> {
        let Some(watch) = self.nav_watches.remove(&page) else {
            return Ok(());
        };
        let web_view = self.page_mut(page)?.web_view.clone();
        super::nav_watch::settle(&web_view, &watch, grace, budget);
        Ok(())
    }

    fn block_resources(&mut self, page: PageHandle) -> EngineResult<()> {
        let web_view = self.page_mut(page)?.web_view.clone();
        super::lean::block_resources(&web_view)
    }

    fn enable_webauthn(&mut self, page: PageHandle) -> EngineResult<()> {
        // Document-start script for later loads, as on macOS, then the
        // document already loaded.
        let web_view = self.page_mut(page)?.web_view.clone();
        add_init_script(&web_view, crate::backend::common::WEBAUTHN_JS)?;
        execute_script(&web_view, crate::backend::common::WEBAUTHN_JS)?;
        Ok(())
    }

    fn close(&mut self, page: PageHandle) -> EngineResult<()> {
        if let Some(p) = self.pages.remove(&page) {
            // Closing the controller releases the WebView2 process
            // entry. Errors here are best-effort.
            let _ = unsafe { p.controller.Close() };
        }
        Ok(())
    }

    fn snapshot(&mut self, page: PageHandle) -> EngineResult<Tree> {
        let p = self.page_mut(page)?;
        let json = execute_script(&p.web_view, SNAPSHOT_JS)?;
        crate::backend::common::parse_snapshot(&json).map_err(EngineError::Other)
    }

    fn act(
        &mut self,
        page: PageHandle,
        target: ActTarget,
        action: Action,
        mode: InputMode,
    ) -> EngineResult<()> {
        self.forget_new_window(page)?;
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        // A click on a ref is a native one (isTrusted), as on macOS.
        if let (ActTarget::Ref(r), Action::Click) = (&target, &action) {
            let at = crate::backend::common::ref_click_point(
                |js, _budget| execute_script(&web_view, js),
                *r,
            )?;
            if let Some((x, y)) = at {
                return self.cursor_op(page, CursorOp::ClickAt { x, y }, mode);
            }
        }
        crate::backend::common::run_act(
            move |js, _budget| execute_script(&web_view, js),
            &target,
            &action,
        )?;
        self.follow_new_window(page, crate::backend::common::may_open_window(&action))
    }

    fn wait(
        &mut self,
        page: PageHandle,
        cond: WaitCondition,
        budget: Duration,
    ) -> EngineResult<()> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_wait(
            |js, _budget| execute_script(&web_view, js),
            &cond,
            budget,
            || {
                // No labeled-break loop here — the wait body polls
                // every 150ms via `Duration::from_millis(150)` slice
                // in `run_wait`. Between polls we need to pump the
                // Win32 message loop so WebView2 callbacks (script
                // completions, etc.) make progress. A short
                // PeekMessage / DispatchMessage loop is enough.
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
                };
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&raw const msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            },
        )
    }

    fn capture(&mut self, page: PageHandle, _scope: CaptureScope) -> EngineResult<PathBuf> {
        let captures_dir = self.captures_dir.clone().unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&captures_dir);
        let path = captures_dir.join(format!("capture-{}.png", page.0));

        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        let stream = unsafe {
            windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal(
                windows::Win32::Foundation::HGLOBAL(std::ptr::null_mut()),
                true,
            )
        }
        .map_err(|e| EngineError::Other(format!("CreateStreamOnHGlobal: {e}")))?;

        run_async(
            "CapturePreview",
            CALL_BUDGET,
            |tx| {
                CapturePreviewCompletedHandler::create(Box::new(move |error| {
                    let _ = tx.send(error.map_err(|e| failed("CapturePreview", &e)));
                    Ok(())
                }))
            },
            |h| unsafe {
                web_view.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, h)
            },
        )?;

        // Read the IStream into bytes and write to disk.
        unsafe {
            stream
                .Seek(0, windows::Win32::System::Com::STREAM_SEEK_SET, None)
                .map_err(|e| EngineError::Other(format!("Stream Seek: {e}")))?;
        }
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let mut read = 0u32;
            let res = unsafe {
                stream.Read(
                    chunk.as_mut_ptr().cast(),
                    u32::try_from(chunk.len()).unwrap_or(u32::MAX),
                    Some(&raw mut read),
                )
            };
            res.ok()
                .map_err(|e| EngineError::Other(format!("Stream Read: {e}")))?;
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read as usize]);
        }
        std::fs::write(&path, &buf)
            .map_err(|e| EngineError::Other(format!("write capture: {e}")))?;
        Ok(path)
    }

    fn layout(&mut self, page: PageHandle, refs: &[Ref]) -> EngineResult<Vec<LayoutBox>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_layout(move |js, _budget| execute_script(&web_view, js), refs)
    }

    fn download(
        &mut self,
        page: PageHandle,
        source: DownloadSource,
        budget: Duration,
    ) -> EngineResult<Download> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        let native = p.downloads.clone();
        crate::backend::common::run_download(
            |js, _budget| execute_script(&web_view, js),
            || {
                // Pump the Win32 message loop between polls so the
                // in-page fetch's script completions make progress —
                // same reasoning as `wait`.
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
                };
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&raw const msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            },
            &source,
            budget,
            &native,
        )
    }

    fn download_list(&mut self, page: PageHandle) -> EngineResult<Vec<DownloadEntry>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        let native = p.downloads.clone();
        crate::backend::common::run_download_list(
            move |js, _budget| execute_script(&web_view, js),
            &native,
        )
    }

    fn set_viewport(&mut self, page: PageHandle, viewport: Viewport) -> EngineResult<()> {
        let p = self.page_mut(page)?;
        unsafe {
            p.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: i32::try_from(viewport.width).unwrap_or(1280),
                bottom: i32::try_from(viewport.height).unwrap_or(800),
            })
        }
        .map_err(|e| EngineError::Other(format!("SetBounds: {e}")))?;
        Ok(())
    }

    fn crash(&mut self, page: PageHandle) -> EngineResult<()> {
        let web_view = self.page_mut(page)?.web_view.clone();
        // Not `call_cdp`: the renderer dies before it answers, so waiting
        // for the reply would pump messages forever. ProcessFailed
        // reports the crash.
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        unsafe { web_view.CallDevToolsProtocolMethod(w!("Page.crash"), w!("{}"), &done) }
            .map_err(|e| EngineError::Other(format!("Page.crash: {e}")))?;
        Ok(())
    }

    fn drop_data(
        &mut self,
        page: PageHandle,
        x: f64,
        y: f64,
        data: &crate::engine::DropData,
    ) -> EngineResult<bool> {
        let (web_view, comp) = {
            let p = self.page_mut(page)?;
            (p.web_view.clone(), p.comp_controller.clone())
        };
        let shim = crate::backend::drop_shim::install_js(data);
        if let Some(js) = &shim {
            execute_script(&web_view, js)?;
        }
        crate::backend::wv2_drop::drop_data(&comp, point_at(vs_humanize::Point { x, y }), data)?;
        // The shim's capture listener takes the pending data on the
        // trusted drop: consumed means the page got `drop`.
        let mut accepted = shim.is_none();
        for _ in 0..10 {
            if accepted {
                break;
            }
            accepted = execute_script(&web_view, crate::backend::drop_shim::CONSUMED_JS)
                .is_ok_and(|r| r.contains("true"));
            std::thread::sleep(Duration::from_millis(50));
        }
        self.follow_new_window(page, false)?;
        Ok(accepted)
    }

    fn set_zoom(&mut self, page: PageHandle, zoom: f64) -> EngineResult<()> {
        let p = self.page_mut(page)?;
        unsafe { p.controller.SetZoomFactor(zoom) }
            .map_err(|e| EngineError::Other(format!("SetZoomFactor: {e}")))
    }

    fn cookies(
        &mut self,
        page: PageHandle,
        op: crate::engine::CookieOp,
    ) -> EngineResult<Vec<crate::engine::CookieData>> {
        let web_view = self.page_mut(page)?.web_view.clone();
        match op {
            crate::engine::CookieOp::List => {}
            crate::engine::CookieOp::Set(list) => cookies::set_cookies(&web_view, &list)?,
            crate::engine::CookieOp::Clear => cookies::delete_all(&web_view)?,
        }
        cookies::get_all_cookies(&web_view)
    }

    fn save_auth(&mut self, page: PageHandle) -> EngineResult<AuthBlob> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        // Cookies: host-side via ICoreWebView2CookieManager so
        // HttpOnly entries are captured. localStorage/sessionStorage:
        // JS shim.
        let cookies = cookies::get_all_cookies(&web_view)?;
        let storage = crate::backend::common::run_save_storage_only(
            move |js, _budget| execute_script(&web_view, js),
            || {
                // Same pump as `run_wait`: WebView2's callbacks only
                // run when this thread dispatches its messages.
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
                };
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&raw const msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            },
        )?;
        let blob = crate::backend::auth::AuthBlobV2 {
            version: 2,
            url: storage.url,
            origin: storage.origin,
            cookies,
            local_storage: storage.local_storage,
            indexed_db: storage.indexed_db,
            indexed_db_skipped: storage.indexed_db_skipped,
            indexed_db_incomplete: storage.indexed_db_incomplete,
            session_storage: storage.session_storage,
        };
        crate::backend::auth::encode(&blob)
    }

    fn load_auth(&mut self, page: PageHandle, blob: &AuthBlob) -> EngineResult<()> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        let parsed = crate::backend::auth::decode(blob)?;
        cookies::set_cookies(&web_view, &parsed.cookies)?;
        crate::backend::common::run_load_storage_only(
            move |js, _budget| execute_script(&web_view, js),
            &parsed.local_storage,
            &parsed.session_storage,
            &parsed.indexed_db,
            || {
                // Same pump as `run_wait`: WebView2's callbacks only
                // run when this thread dispatches its messages.
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
                };
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&raw const msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            },
        )
    }

    fn console_entries(
        &mut self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::ConsoleEntry>> {
        let p = self.page_mut(page)?;
        Ok(p.inspector.console.borrow().snapshot())
    }

    fn network_entries(
        &mut self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::NetworkEntry>> {
        let p = self.page_mut(page)?;
        Ok(p.inspector.network.borrow().snapshot())
    }

    fn request_detail(
        &mut self,
        page: PageHandle,
        seq: u64,
    ) -> EngineResult<Option<crate::inspector::RequestDetail>> {
        let p = self.page_mut(page)?;
        Ok(p.inspector.details.borrow().get(seq).cloned())
    }

    fn eval_js(
        &mut self,
        page: PageHandle,
        expr: &str,
    ) -> EngineResult<crate::inspector::EvalResult> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_eval(move |js, _budget| execute_script(&web_view, js), expr)
    }

    fn eval_js_in_frame(
        &mut self,
        page: PageHandle,
        frame: &str,
        expr: &str,
    ) -> EngineResult<crate::inspector::EvalResult> {
        let frames = self.page_mut(page)?.frames.clone();
        let target =
            crate::backend::webview2_extras::find_frame(&frames, frame).ok_or_else(|| {
                EngineError::NotFound {
                    kind: "frame",
                    id: frame.to_string(),
                }
            })?;
        crate::backend::common::run_eval(
            move |js, _budget| crate::backend::webview2_extras::execute_in_frame(&target, js),
            expr,
        )
    }

    fn set_popups(&mut self, page: PageHandle, on: bool) -> EngineResult<()> {
        self.page_mut(page)?.popups_on.set(on);
        Ok(())
    }

    fn popup_feed(&mut self) -> Option<std::sync::Arc<crate::engine::PopupFeed>> {
        Some(self.popups.borrow().feed.clone())
    }

    fn storage(
        &mut self,
        page: PageHandle,
        scope: crate::inspector::StorageScope,
    ) -> EngineResult<Vec<crate::inspector::StorageEntry>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        if matches!(scope, crate::inspector::StorageScope::Cookies) {
            let cookies = cookies::get_all_cookies(&web_view)?;
            return Ok(cookies
                .iter()
                .map(crate::backend::common::cookie_to_storage_entry)
                .collect());
        }
        crate::backend::common::run_storage(move |js, _budget| execute_script(&web_view, js), scope)
    }

    fn scripts(&mut self, page: PageHandle) -> EngineResult<Vec<crate::inspector::ScriptEntry>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_scripts(move |js, _budget| execute_script(&web_view, js))
    }

    fn script_source(
        &mut self,
        page: PageHandle,
        seq: u64,
    ) -> EngineResult<Option<crate::inspector::ScriptSource>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_script_source(
            move |js, _budget| execute_script(&web_view, js),
            seq,
        )
    }

    fn dom(
        &mut self,
        page: PageHandle,
        r: Ref,
        extra_props: &[String],
    ) -> EngineResult<Option<crate::inspector::DomDetail>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_dom(
            move |js, _budget| execute_script(&web_view, js),
            r,
            extra_props,
        )
    }

    fn performance(
        &mut self,
        page: PageHandle,
    ) -> EngineResult<crate::inspector::PerformanceMetrics> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        crate::backend::common::run_performance(move |js, _budget| execute_script(&web_view, js))
    }

    fn main_response(
        &mut self,
        page: PageHandle,
    ) -> EngineResult<Option<crate::inspector::MainResponse>> {
        Ok(self.page_mut(page)?.responses.borrow().main_response())
    }

    fn cookie_events(
        &mut self,
        page: PageHandle,
    ) -> EngineResult<Vec<crate::inspector::CookieEvent>> {
        let p = self.page_mut(page)?;
        let web_view = p.web_view.clone();
        let current = cookies::get_all_cookies(&web_view)?;
        let previous = p.cookie_baseline.borrow().clone();
        let mut seq = p.cookie_next_seq.borrow_mut();
        let events = crate::backend::common::diff_cookies(previous.as_deref(), &current, &mut seq);
        *p.cookie_baseline.borrow_mut() = Some(current);
        Ok(events)
    }

    fn type_text(&mut self, page: PageHandle, text: &str, mode: InputMode) -> EngineResult<()> {
        self.forget_new_window(page)?;
        let web_view = self.page_mut(page)?.web_view.clone();
        let mut cadence = crate::backend::common::KeyCadence::new(mode.into(), text);
        for ch in text.chars() {
            let (down, up) = cdp_key_events(ch);
            call_cdp(&web_view, "Input.dispatchKeyEvent", &down)?;
            std::thread::sleep(Duration::from_millis(cadence.hold_ms()));
            call_cdp(&web_view, "Input.dispatchKeyEvent", &up)?;
            if let Some(wait) = cadence.next_wait_ms() {
                std::thread::sleep(Duration::from_millis(wait));
            }
        }
        self.follow_new_window(page, false)
    }

    #[allow(clippy::too_many_lines)]
    fn cursor_op(&mut self, page: PageHandle, op: CursorOp, mode: InputMode) -> EngineResult<()> {
        self.forget_new_window(page)?;
        let p = self.page_mut(page)?;
        let comp = p.comp_controller.clone();
        let web_view = p.web_view.clone();
        let humanize_mode = vs_humanize::InputMode::from(mode);
        let start = p.last_mouse.get();
        let held = p.held.get();
        let seed = crate::backend::common::cursor_seed(op);
        // With a button held by `vs_mouse_down`, moves are DevTools drags
        // that keep it (and its keys) pressed.
        let move_to = |from, to| match held {
            Some(h) => cdp_move_held(&web_view, from, to, humanize_mode, seed, h),
            None => wv2_move_along_path(&comp, from, to, humanize_mode, seed),
        };
        let point = |x, y| vs_humanize::Point { x, y };
        let mut now_held = held;
        let landed = match op {
            CursorOp::MoveTo { x, y } | CursorOp::HoverAt { x, y } => move_to(start, point(x, y))?,
            CursorOp::ClickAt { x, y } => {
                let landed = move_to(start, point(x, y))?;
                wv2_press_release(&comp, landed)?;
                landed
            }
            CursorOp::Drag {
                x1,
                y1,
                x2,
                y2,
                modifiers,
            } => {
                let pressed_at = move_to(start, point(x1, y1))?;
                let base = input_counts(&web_view);
                let landed = cdp_drag(
                    &web_view,
                    pressed_at,
                    point(x2, y2),
                    humanize_mode,
                    seed,
                    modifiers,
                )?;
                wait_released(&web_view, base.as_ref());
                landed
            }
            CursorOp::Down {
                x,
                y,
                button,
                modifiers,
            } => {
                let landed = move_to(start, point(x, y))?;
                cdp_mouse(&web_view, "mousePressed", landed, Some(button), modifiers)?;
                now_held = Some((button, modifiers));
                landed
            }
            CursorOp::Up {
                x,
                y,
                button,
                modifiers,
            } => {
                let landed = move_to(start, point(x, y))?;
                let base = input_counts(&web_view);
                cdp_mouse(&web_view, "mouseReleased", landed, Some(button), modifiers)?;
                wait_released(&web_view, base.as_ref());
                now_held = None;
                landed
            }
            CursorOp::Click { x, y, opts } => {
                let landed = move_to(start, point(x, y))?;
                cdp_click(&web_view, landed, opts)?;
                landed
            }
            CursorOp::Wheel { x, y, dx, dy } => {
                let landed = move_to(start, point(x, y))?;
                wv2_wheel(&comp, landed, dx, dy)?;
                landed
            }
        };
        p.last_mouse.set(landed);
        p.held.set(now_held);
        self.follow_new_window(
            page,
            matches!(
                op,
                CursorOp::ClickAt { .. } | CursorOp::Click { .. } | CursorOp::Up { .. }
            ),
        )
    }

    fn capabilities(&self) -> EngineCapabilities {
        let any_inspector = self.pages.values().any(|p| p.inspector_installed);
        EngineCapabilities {
            renders: true,
            honors_viewport: true,
            measures_layout: true,
            persists_auth: true,
            inspector_console: any_inspector,
            inspector_network: any_inspector,
            inspector_cookie_events: true,
            name: "webview2",
            version: "Windows WebView2 (webview2-com 0.39)",
        }
    }
}

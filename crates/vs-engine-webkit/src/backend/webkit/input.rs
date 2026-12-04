//! Trusted mouse-input dispatch on macOS.
//!
//! Calling `el.click()` from injected JS produces a `MouseEvent` with
//! `event.isTrusted = false`. Most sites ignore that flag, but
//! anti-bot pipelines (Google, Cloudflare, hCaptcha) do not — they
//! treat untrusted clicks as automated and block.
//!
//! The fix is to drive the OS event pipeline. We construct an
//! `NSEvent` of type `LeftMouseDown`/`LeftMouseUp` and dispatch it
//! to the webview's `NSResponder` directly via `mouseDown:` /
//! `mouseUp:`. The event flows into WebKit's internal event
//! dispatcher and out as a JS `click` with `event.isTrusted = true`
//! — indistinguishable from a real user click.
//!
//! Why direct-to-responder, not `NSWindow::sendEvent`: our hosting
//! window is offscreen (no `orderFront`), so its windowNumber is 0
//! and the macOS window server filters our synthesized event out
//! before it reaches the responder chain. Hopping the window server
//! by calling `mouseDown:` directly on the webview gets the event
//! into WebKit anyway. The `NSWindow` is still required as a
//! container — without it the webview has no responder context and
//! `mouseDown:` is a no-op.
//!
//! Coordinate quirk: `NSEvent` location is in window-local
//! coordinates with origin bottom-left. Web rects come from JS
//! `getBoundingClientRect()` in client (top-left origin). We flip Y
//! against the webview's height to bridge the two.

// Event timing casts (ms deltas to f64/u32) are deliberate and bounded.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_foundation::NSPoint;
use objc2_web_kit::WKWebView;

use crate::engine::{EngineError, EngineResult, Modifiers, MouseButton};

use super::eval::{eval_js_string, run_loop_until};

/// Axis-aligned bounding box in CSS pixels, top-left origin.
#[derive(Debug, Clone, Copy)]
pub(super) struct ClientRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Resolve the bounding rect of `data-vs-ref="r"` via JS, scrolling
/// the element into view first so the rect is inside the viewport.
/// A real user clicks something they can see; if the element is
/// below the fold, the WebKit input pipeline no-ops the click
/// because hit-testing at the synthesized location finds nothing.
/// Returns `None` if the element isn't in the DOM.
/// Settle waits (ms) after mouseDown and mouseUp, per input mode.
/// Robotic skips the inter-event delays for a fast trusted click;
/// human and careful keep enough for the click to deliver and its
/// handlers to run before the caller reads state.
fn click_settle(mode: vs_humanize::InputMode) -> (u64, u64) {
    match mode {
        vs_humanize::InputMode::Robotic => (2, 6),
        _ => (15, 30),
    }
}

pub(super) fn ref_rect(
    web_view: &Retained<WKWebView>,
    r: vs_protocol::Ref,
) -> EngineResult<Option<ClientRect>> {
    let js = format!(
        r#"(function() {{
            var el = (window.__vsFindRef ? window.__vsFindRef({r}) : null) || document.querySelector('[data-vs-ref="{r}"]');
            if (!el) return 'null';
            // Scroll into the viewport's vertical center if it's
            // off-screen. `instant` keeps the test deterministic
            // (no smooth-scroll animation racing the rect read).
            try {{
                el.scrollIntoView({{behavior: 'instant', block: 'center', inline: 'center'}});
            }} catch (e) {{
                el.scrollIntoView();
            }}
            var b = window.__vsTopRect ? window.__vsTopRect(el) : el.getBoundingClientRect();
            return JSON.stringify({{x: b.x, y: b.y, w: b.width, h: b.height}});
        }})()"#,
        r = r.0,
    );
    let result = eval_js_string(web_view, &js, Duration::from_secs(5))?;
    let unwrapped = serde_json::from_str::<String>(&result).unwrap_or(result);
    if unwrapped == "null" {
        return Ok(None);
    }
    let v: serde_json::Value = serde_json::from_str(&unwrapped)
        .map_err(|e| EngineError::Other(format!("ref_rect parse: {e}")))?;
    Ok(Some(ClientRect {
        x: v["x"].as_f64().unwrap_or(0.0),
        y: v["y"].as_f64().unwrap_or(0.0),
        width: v["w"].as_f64().unwrap_or(0.0),
        height: v["h"].as_f64().unwrap_or(0.0),
    }))
}

/// Dispatch a trusted left-click at the center of `rect`. See module
/// docs for why we route through `WKWebView::mouseDown:` directly
/// instead of `NSWindow::sendEvent:`.
pub(super) fn click_at_rect(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    rect: ClientRect,
    webview_height: f64,
    start: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
) -> EngineResult<vs_humanize::Point> {
    // Target center in client (top-left origin).
    let cx = rect.x + rect.width / 2.0;
    let cy = rect.y + rect.height / 2.0;
    let end = vs_humanize::Point { x: cx, y: cy };
    let window_number = window.windowNumber();

    let make_event = |ty: NSEventType, p: vs_humanize::Point| -> EngineResult<Retained<NSEvent>> {
        // Cocoa is bottom-left origin; flip against view height.
        let loc = NSPoint::new(p.x, webview_height - p.y);
        mouse_event(
            ty,
            loc,
            NSEventModifierFlags::empty(),
            0.0,
            window_number,
            None,
            0,
            1,
            1.0,
        )
        .ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })
    };

    // Humanized lead-in: dispatch a sequence of MouseMoved events along
    // a Bezier path from `start` to `end`. The native dispatch keeps
    // every event's `isTrusted = true`, so the visible mouse motion
    // looks indistinguishable from a real cursor reaching the target
    // before the click. `Robotic` returns an empty path; `Careful` a
    // single move; `Human` a full Bezier with Fitts arrival timing.
    let path = vs_humanize::mouse_path(start, end, mode, seed);
    let mut prev_ms: u128 = 0;
    for step in &path {
        // `Down`/`Up`/`Click` from the humanize sequence are not
        // dispatched here — the trusted click below sends the canonical
        // down/up pair so click-count and pressure stay consistent. The
        // path only contributes the move sequence.
        if step.kind == vs_humanize::MouseStepKind::Move {
            let mv = make_event(NSEventType::MouseMoved, step.point)?;
            deliver_mouse_moved(web_view, &mv);
            let now_ms = step.at.as_millis();
            let delta = now_ms.saturating_sub(prev_ms);
            if delta > 0 {
                let _ = run_loop_until(
                    || false,
                    Duration::from_millis(u64::try_from(delta).unwrap_or(0)),
                );
            }
            prev_ms = now_ms;
        }
    }

    let down = make_event(NSEventType::LeftMouseDown, end)?;
    let up = make_event(NSEventType::LeftMouseUp, end)?;
    let (down_ms, up_ms) = click_settle(mode);
    set_pressed(MouseButton::Left, true);
    web_view.mouseDown(&down);
    let _ = run_loop_until(|| false, Duration::from_millis(down_ms));
    set_pressed(MouseButton::Left, false);
    web_view.mouseUp(&up);
    super::headless_webview::end_suppressed_drag(web_view, up.locationInWindow());
    let _ = run_loop_until(|| false, Duration::from_millis(up_ms));
    Ok(end)
}

/// `NSTrackingAreaOptions::MouseMoved`.
const TRACKING_MOUSE_MOVED: usize = 0x02;

/// Hand a `MouseMoved` event to WebKit the way AppKit would.
///
/// `-[WKWebView mouseMoved:]` does not reach the page. WebKit takes
/// mouse moves from the owner of its own tracking area (a private
/// `WKMouseTrackingObserver`), which AppKit messages for a real cursor.
/// Sent to the view itself the event was dropped: no `mousemove`, no
/// `mouseover`, and `:hover` never matched. Send it to that owner, the
/// same object a hardware move reaches. Falls back to the view if WebKit
/// ever stops installing the tracking area.
fn deliver_mouse_moved(web_view: &WKWebView, event: &NSEvent) {
    use objc2::runtime::AnyObject;
    use objc2::sel;
    let view_ptr: *const AnyObject = std::ptr::from_ref(web_view).cast();
    let owner: Option<Retained<AnyObject>> = unsafe {
        let areas: Retained<AnyObject> = msg_send![web_view, trackingAreas];
        let n: usize = msg_send![&areas, count];
        (0..n).find_map(|i| {
            let area: *mut AnyObject = msg_send![&areas, objectAtIndex: i];
            let opts: usize = msg_send![area, options];
            let owner: Option<Retained<AnyObject>> = msg_send![area, owner];
            owner.filter(|o| {
                opts & TRACKING_MOUSE_MOVED != 0
                    && !std::ptr::eq(Retained::as_ptr(o), view_ptr)
                    && o.class().responds_to(sel!(mouseMoved:))
            })
        })
    };
    match owner {
        Some(o) => unsafe {
            let _: () = msg_send![&o, mouseMoved: event];
        },
        None => web_view.mouseMoved(event),
    }
}

/// Hand a move to WebKit: a drag of the `held` button, or a plain move.
fn deliver_move(web_view: &WKWebView, held: Option<MouseButton>, event: &NSEvent) {
    match held {
        Some(MouseButton::Left) => web_view.mouseDragged(event),
        Some(MouseButton::Right) => web_view.rightMouseDragged(event),
        Some(MouseButton::Middle) => web_view.otherMouseDragged(event),
        None => deliver_mouse_moved(web_view, event),
    }
}

/// The event type of a move with `held` pressed.
fn move_type(held: Option<MouseButton>) -> NSEventType {
    match held {
        Some(MouseButton::Left) => NSEventType::LeftMouseDragged,
        Some(MouseButton::Right) => NSEventType::RightMouseDragged,
        Some(MouseButton::Middle) => NSEventType::OtherMouseDragged,
        None => NSEventType::MouseMoved,
    }
}

/// The buttons our synthesized input holds, as `+[NSEvent
/// pressedMouseButtons]` reports them (bit 0 left, 1 right, 2 middle).
static PRESSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C-unwind" fn pressed_mouse_buttons(
    _cls: *const objc2::runtime::AnyClass,
    _sel: objc2::runtime::Sel,
) -> usize {
    PRESSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where our pointer is, in window coordinates (bottom-left origin), as
/// the bits of two `f64`s. Off every view until the first input.
static POINTER: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new((-1.0_f64).to_bits()),
    std::sync::atomic::AtomicU64::new((-1.0_f64).to_bits()),
];

fn pointer() -> NSPoint {
    use std::sync::atomic::Ordering::Relaxed;
    NSPoint::new(
        f64::from_bits(POINTER[0].load(Relaxed)),
        f64::from_bits(POINTER[1].load(Relaxed)),
    )
}

extern "C-unwind" fn mouse_location(_this: *const AnyObject, _sel: objc2::runtime::Sel) -> NSPoint {
    pointer()
}

/// Answer the class or instance method `sel` of `cls` with `imp`.
unsafe fn replace(
    cls: &objc2::runtime::AnyClass,
    sel: objc2::runtime::Sel,
    imp: objc2::runtime::Imp,
    types: &std::ffi::CStr,
) {
    objc2::ffi::class_replaceMethod(std::ptr::from_ref(cls).cast_mut(), sel, imp, types.as_ptr());
}

/// Make AppKit report our pointer, not the hardware one, to the daemon.
///
/// WebKit fills a mouse event's `buttons` from `+[NSEvent
/// pressedMouseButtons]`, the hardware state, so every synthesized move
/// with a button held read `buttons == 0` and pages that check it
/// (drawing, sliders) saw no drag. And the moves WebKit makes up itself
/// (after a scroll or layout, to update hover) take the hardware cursor's
/// place (`+[NSEvent mouseLocation]`, `-[NSWindow
/// mouseLocationOutsideOfEventStream]`): one made between our press and
/// release jumped the pointer to wherever the user's cursor was, a drag
/// for WebKit, and a click on a link became a drag. All three answer
/// from our own state; nothing else in the daemon reads the real mouse.
pub(super) fn hook_pointer() {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| unsafe {
        type Sel = objc2::runtime::Sel;
        let event = objc2::class!(NSEvent).metaclass();
        let buttons: objc2::runtime::Imp = std::mem::transmute(
            pressed_mouse_buttons
                as extern "C-unwind" fn(*const objc2::runtime::AnyClass, Sel) -> usize,
        );
        replace(event, objc2::sel!(pressedMouseButtons), buttons, c"Q@:");
        let location: objc2::runtime::Imp = std::mem::transmute(
            mouse_location as extern "C-unwind" fn(*const AnyObject, Sel) -> NSPoint,
        );
        replace(
            event,
            objc2::sel!(mouseLocation),
            location,
            c"{CGPoint=dd}@:",
        );
        replace(
            objc2::class!(NSWindow),
            objc2::sel!(mouseLocationOutsideOfEventStream),
            location,
            c"{CGPoint=dd}@:",
        );
    });
}

/// Record that our pointer is at `loc` (window coordinates; the host
/// windows sit at the screen origin, so also screen coordinates).
fn set_pointer(loc: NSPoint) {
    use std::sync::atomic::Ordering::Relaxed;
    hook_pointer();
    POINTER[0].store(loc.x.to_bits(), Relaxed);
    POINTER[1].store(loc.y.to_bits(), Relaxed);
}

/// A mouse event at `loc`, which becomes our pointer's place.
#[allow(clippy::too_many_arguments)]
fn mouse_event(
    ty: NSEventType,
    loc: NSPoint,
    flags: NSEventModifierFlags,
    time: f64,
    window_number: isize,
    context: Option<&objc2_app_kit::NSGraphicsContext>,
    number: isize,
    count: isize,
    pressure: f32,
) -> Option<Retained<NSEvent>> {
    set_pointer(loc);
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        ty, loc, flags, time, window_number, context, number, count, pressure,
    )
}

/// Record that `button` is pressed or released (see [`hook_pointer`]).
fn set_pressed(button: MouseButton, down: bool) {
    hook_pointer();
    let bit = match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    };
    if down {
        PRESSED.fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
    } else {
        PRESSED.fetch_and(!bit, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The `NSEvent` flags of held modifier keys.
fn modifier_flags(m: Modifiers) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    if m.shift {
        flags |= NSEventModifierFlags::Shift;
    }
    if m.ctrl {
        flags |= NSEventModifierFlags::Control;
    }
    if m.alt {
        flags |= NSEventModifierFlags::Option;
    }
    if m.meta {
        flags |= NSEventModifierFlags::Command;
    }
    flags
}

/// Trusted move sequence from `start` to `end` along a Bezier path,
/// dragging when a button is `held` (pressed by `vs_mouse_down`). Used
/// by `cursor_op` (MoveTo / HoverAt) and as the lead-in of clicks.
#[allow(clippy::too_many_arguments)]
pub(super) fn move_along_path(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    webview_height: f64,
    start: vs_humanize::Point,
    end: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    held: Option<MouseButton>,
    rec: Option<(&super::record::RecSink, MainThreadMarker)>,
) -> EngineResult<vs_humanize::Point> {
    let window_number = window.windowNumber();
    let make_event = |ty: NSEventType, p: vs_humanize::Point| -> EngineResult<Retained<NSEvent>> {
        let loc = NSPoint::new(p.x, webview_height - p.y);
        mouse_event(
            ty,
            loc,
            NSEventModifierFlags::empty(),
            0.0,
            window_number,
            None,
            0,
            1,
            if held.is_some() { 1.0 } else { 0.0 },
        )
        .ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })
    };
    let path = vs_humanize::mouse_path(start, end, mode, seed);
    let mut prev_ms: u128 = 0;
    let move_type = move_type(held);
    for step in &path {
        if step.kind == vs_humanize::MouseStepKind::Move {
            let mv = make_event(move_type, step.point)?;
            deliver_move(web_view, held, &mv);
            let now_ms = step.at.as_millis();
            let delta = now_ms.saturating_sub(prev_ms);
            if let Some((sink, mtm)) = rec {
                sink.step(web_view, mtm, step.point.x, step.point.y, delta as f64);
            }
            if delta > 0 {
                let _ = run_loop_until(
                    || false,
                    Duration::from_millis(u64::try_from(delta).unwrap_or(0)),
                );
            }
            prev_ms = now_ms;
        }
    }
    // Final settling move so the cursor ends exactly at `end`.
    let final_mv = make_event(move_type, end)?;
    deliver_move(web_view, held, &final_mv);
    if let Some((sink, mtm)) = rec {
        sink.frame(web_view, mtm, end.x, end.y, 0.0, 16);
    }
    Ok(end)
}

/// Trusted click at exact coordinates. Routes through `move_along_path`
/// for the humanized lead-in, then dispatches the down/up pair at
/// `target`.
#[allow(clippy::too_many_arguments)]
pub(super) fn click_at_xy(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    webview_height: f64,
    start: vs_humanize::Point,
    target: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    rec: Option<(&super::record::RecSink, MainThreadMarker)>,
) -> EngineResult<vs_humanize::Point> {
    let landed = move_along_path(
        web_view,
        window,
        webview_height,
        start,
        target,
        mode,
        seed,
        None,
        rec,
    )?;
    let window_number = window.windowNumber();
    let loc = NSPoint::new(target.x, webview_height - target.y);
    let make = |ty: NSEventType| -> EngineResult<Retained<NSEvent>> {
        mouse_event(
            ty,
            loc,
            NSEventModifierFlags::empty(),
            0.0,
            window_number,
            None,
            0,
            1,
            1.0,
        )
        .ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })
    };
    let (down_ms, up_ms) = click_settle(mode);
    let down = make(NSEventType::LeftMouseDown)?;
    if let Some((sink, mtm)) = rec {
        sink.frame(web_view, mtm, target.x, target.y, 1.0, 60);
    }
    set_pressed(MouseButton::Left, true);
    web_view.mouseDown(&down);
    let _ = run_loop_until(|| false, Duration::from_millis(down_ms));
    if let Some((sink, mtm)) = rec {
        sink.frame(web_view, mtm, target.x, target.y, 0.55, down_ms as u32);
    }
    let up = make(NSEventType::LeftMouseUp)?;
    set_pressed(MouseButton::Left, false);
    web_view.mouseUp(&up);
    super::headless_webview::end_suppressed_drag(web_view, up.locationInWindow());
    let _ = run_loop_until(|| false, Duration::from_millis(up_ms));
    if let Some((sink, mtm)) = rec {
        sink.frame(web_view, mtm, target.x, target.y, 0.2, up_ms as u32);
    }
    Ok(landed)
}

/// Trusted drag from `start` to `target` with `modifiers` held:
/// mouseDown at `start`, dragged moves along [`drag_steps`], mouseUp
/// at `target`. The caller waits for the release to land.
///
/// [`drag_steps`]: crate::backend::common::drag_steps
#[allow(clippy::too_many_arguments)]
pub(super) fn drag_xy(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    webview_height: f64,
    start: vs_humanize::Point,
    target: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    rec: Option<(&super::record::RecSink, MainThreadMarker)>,
    modifiers: Modifiers,
) -> EngineResult<vs_humanize::Point> {
    let window_number = window.windowNumber();
    let flags = modifier_flags(modifiers);
    let make = |ty: NSEventType, p: vs_humanize::Point| -> EngineResult<Retained<NSEvent>> {
        let loc = NSPoint::new(p.x, webview_height - p.y);
        mouse_event(ty, loc, flags, 0.0, window_number, None, 0, 1, 1.0).ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })
    };
    let down = make(NSEventType::LeftMouseDown, start)?;
    set_pressed(MouseButton::Left, true);
    web_view.mouseDown(&down);
    let _ = run_loop_until(|| false, Duration::from_millis(15));
    for step in crate::backend::common::drag_steps(start, target, mode, seed) {
        let mv = make(NSEventType::LeftMouseDragged, step.point)?;
        web_view.mouseDragged(&mv);
        if let Some((sink, mtm)) = rec {
            sink.step(
                web_view,
                mtm,
                step.point.x,
                step.point.y,
                step.wait_ms as f64,
            );
        }
        let _ = run_loop_until(|| false, Duration::from_millis(step.wait_ms));
    }
    let up = make(NSEventType::LeftMouseUp, target)?;
    set_pressed(MouseButton::Left, false);
    web_view.mouseUp(&up);
    super::headless_webview::end_suppressed_drag(web_view, up.locationInWindow());
    Ok(target)
}

/// Press (`down`) or release `button` at `at` with `modifiers`, as
/// `vs_mouse_down` / `vs_mouse_up` do. A release also ends a drag WebKit
/// started and we suppressed.
pub(super) fn press(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    webview_height: f64,
    at: vs_humanize::Point,
    button: MouseButton,
    modifiers: Modifiers,
    down: bool,
) -> EngineResult<()> {
    let flags = modifier_flags(modifiers);
    let ty = match (button, down) {
        (MouseButton::Left, true) => NSEventType::LeftMouseDown,
        (MouseButton::Left, false) => NSEventType::LeftMouseUp,
        (MouseButton::Right, true) => NSEventType::RightMouseDown,
        (MouseButton::Right, false) => NSEventType::RightMouseUp,
        (MouseButton::Middle, true) => NSEventType::OtherMouseDown,
        (MouseButton::Middle, false) => NSEventType::OtherMouseUp,
    };
    let event = if button == MouseButton::Middle {
        middle_event(down, at, webview_height, 1, flags)?
    } else {
        mouse_event(
            ty,
            NSPoint::new(at.x, webview_height - at.y),
            flags,
            0.0,
            window.windowNumber(),
            None,
            0,
            1,
            if down { 1.0 } else { 0.0 },
        )
        .ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })?
    };
    set_pressed(button, down);
    match (button, down) {
        (MouseButton::Left, true) => web_view.mouseDown(&event),
        (MouseButton::Left, false) => {
            web_view.mouseUp(&event);
            super::headless_webview::end_suppressed_drag(web_view, event.locationInWindow());
        }
        (MouseButton::Right, true) => web_view.rightMouseDown(&event),
        (MouseButton::Right, false) => web_view.rightMouseUp(&event),
        (MouseButton::Middle, true) => web_view.otherMouseDown(&event),
        (MouseButton::Middle, false) => web_view.otherMouseUp(&event),
    }
    Ok(())
}

/// The page's input counts now (see `input_shim.js`); `None` without
/// the shim or when the eval fails.
pub(super) fn input_counts(web_view: &WKWebView) -> Option<crate::backend::common::InputCounts> {
    eval_js_string(
        web_view,
        crate::backend::common::INPUT_COUNTS_JS,
        Duration::from_secs(1),
    )
    .ok()
    .and_then(|r| crate::backend::common::InputCounts::parse(&r))
}

/// Wait for `keys` keyups and `ups` mouseups past `base` to reach the
/// page, at most `budget`; without a base (no shim), turn the run loop
/// for `fallback` instead.
pub(super) fn wait_landed(
    web_view: &WKWebView,
    base: Option<&crate::backend::common::InputCounts>,
    keys: u64,
    ups: u64,
    budget: Duration,
    fallback: Duration,
) {
    match base {
        Some(base) => {
            crate::backend::common::wait_input_landed(
                |js| eval_js_string(web_view, js, Duration::from_secs(1)).ok(),
                |d| {
                    let _ = run_loop_until(|| false, d);
                },
                base,
                keys,
                ups,
                budget,
            );
        }
        None => {
            let _ = run_loop_until(|| false, fallback);
        }
    }
}

/// The longest a release waits for the page to see its mouseup.
pub(super) const RELEASE_LAND_BUDGET: Duration = Duration::from_millis(500);

/// The longest typing waits for its last keyup to reach the page.
const KEYS_LAND_BUDGET: Duration = Duration::from_secs(1);

/// Type `text` into the focused element with trusted per-character
/// key events. Each char becomes a KeyDown+KeyUp NSEvent whose
/// `characters` field carries the glyph; WebKit runs its full text
/// insertion pipeline (keydown → beforeinput → input) with
/// isTrusted=true, so DraftJS/ProseMirror/contenteditable and
/// framework-controlled inputs accept it where the prototype-setter
/// `fill` path is ignored. The caller places the caret first.
///
/// `mode` controls inter-keystroke delay so the cadence isn't
/// robotically uniform: Human jitters ~30-90ms, Careful ~120ms,
/// Robotic fires as fast as the run loop drains.
pub(super) fn type_text(
    web_view: &Retained<WKWebView>,
    text: &str,
    mode: vs_humanize::InputMode,
    rec: Option<(&super::record::RecSink, MainThreadMarker)>,
    cursor: vs_humanize::Point,
) -> EngineResult<()> {
    let make_key = |ty: NSEventType, ch: &str| -> EngineResult<Retained<NSEvent>> {
        let chars = objc2_foundation::NSString::from_str(ch);
        // keyCode 0 is fine for text insertion: WebKit inserts from
        // the `characters` string, not the virtual keycode, for the
        // printable path. Modifier flags empty — we type literal
        // glyphs, not chords (chords stay on `vs_act key`).
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            ty,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            &chars,
            &chars,
            false,
            0,
        )
        .ok_or_else(|| EngineError::Other(format!("keyEventWithType returned nil for {ch:?}")))
    };

    let base = eval_js_string(
        web_view,
        crate::backend::common::KEY_COUNTS_JS,
        Duration::from_secs(1),
    )
    .ok()
    .and_then(|r| crate::backend::common::InputCounts::parse(&r));
    let mut cadence = crate::backend::common::KeyCadence::new(mode, text);
    let mut keys = 0_u64;
    for (i, ch) in text.chars().enumerate() {
        keys += 1;
        let s = ch.to_string();
        let down = make_key(NSEventType::KeyDown, &s)?;
        let up = make_key(NSEventType::KeyUp, &s)?;
        web_view.keyDown(&down);
        // Between down and up, and between chars, drain the run loop
        // so WebKit processes the insertion before the next event.
        let hold = cadence.hold_ms();
        let _ = run_loop_until(|| false, Duration::from_millis(hold));
        web_view.keyUp(&up);
        if let Some(wait) = cadence.next_wait_ms() {
            let _ = run_loop_until(|| false, Duration::from_millis(wait));
            if let Some((sink, mtm)) = rec {
                sink.frame(web_view, mtm, cursor.x, cursor.y, 0.0, (hold + wait) as u32);
            }
        } else if i % 8 == 0 {
            // Robotic: still yield occasionally so a long string
            // doesn't starve the main thread.
            let _ = run_loop_until(|| false, Duration::from_millis(1));
        }
    }
    // WebKit queues key events and sends the next only once the web
    // process handled the last, so the final keyUp (and its
    // beforeinput/input) can land well after it was sent; under load CI
    // mac read the field one or two chars short. Wait until the page
    // has seen every keyup. Without the count (focus in a frame, no
    // shim) turn the run loop for the fixed settle this replaced.
    wait_landed(
        web_view,
        base.as_ref(),
        keys,
        0,
        KEYS_LAND_BUDGET,
        Duration::from_millis(150),
    );
    Ok(())
}

/// Wait until the web view has shown its next layer tree. WebKit
/// routes a wheel through the UI process's scrolling tree, which is
/// empty until the page's first layers arrive there: a wheel sent just
/// after a load was dropped about one time in seven. Bounded, so a
/// page that never paints still gets its wheel.
fn wait_for_presentation(web_view: &Retained<WKWebView>) {
    use std::cell::Cell;
    use std::rc::Rc;
    let done = Rc::new(Cell::new(false));
    let flag = done.clone();
    let block = block2::RcBlock::new(move || flag.set(true));
    let sel = objc2::sel!(_doAfterNextPresentationUpdate:);
    let responds: bool = unsafe { objc2::msg_send![&**web_view, respondsToSelector: sel] };
    if !responds {
        return;
    }
    unsafe {
        let _: () = objc2::msg_send![&**web_view, _doAfterNextPresentationUpdate: &*block];
    }
    let _ = run_loop_until(|| done.get(), Duration::from_millis(500));
}

/// Trusted wheel turn of `(dx, dy)` CSS px at `at` (positive `dy`
/// scrolls down). A pixel-unit `CGEvent` scroll, wrapped as an
/// `NSEvent` and handed to the web view as `scrollWheel:`, so the page
/// sees a trusted `wheel` with these deltas and scrolls the element
/// under the point.
///
/// Our window is offscreen with no window number, so the event has no
/// window either and its `locationInWindow` is its screen location.
/// The host window sits at the screen origin, which makes screen and
/// window coordinates the same; the `CGEvent` location is set so that
/// AppKit's flip against the main display lands on `at`.
pub(super) fn wheel(
    web_view: &Retained<WKWebView>,
    webview_height: f64,
    at: vs_humanize::Point,
    dx: f64,
    dy: f64,
) -> EngineResult<()> {
    use objc2_core_graphics::{CGDisplayPixelsHigh, CGEvent, CGMainDisplayID, CGScrollEventUnit};
    use objc2_foundation::NSPoint as CGPoint;
    // Wheel 1 is vertical, wheel 2 horizontal, both positive towards
    // the top-left.
    let ev = CGEvent::new_scroll_wheel_event2(
        None,
        CGScrollEventUnit::Pixel,
        2,
        -(dy.round() as i32),
        -(dx.round() as i32),
        0,
    )
    .ok_or_else(|| EngineError::Other("CGEventCreateScrollWheelEvent2 returned NULL".into()))?;
    let screen_h = CGDisplayPixelsHigh(CGMainDisplayID()) as f64;
    // A point on the view's edge (the pointer's (0, 0) start) is outside
    // WebKit's hit test: keep it half a pixel inside.
    let width = web_view.frame().size.width;
    let x = at.x.clamp(0.5, (width - 0.5).max(0.5));
    let y = at.y.clamp(0.5, (webview_height - 0.5).max(0.5));
    set_pointer(NSPoint::new(x, webview_height - y));
    CGEvent::set_location(
        Some(&ev),
        CGPoint {
            x,
            y: screen_h - (webview_height - y),
        },
    );
    let ns = NSEvent::eventWithCGEvent(&ev)
        .ok_or_else(|| EngineError::Other("NSEvent eventWithCGEvent: nil".into()))?;
    wait_for_presentation(web_view);
    web_view.scrollWheel(&ns);
    let _ = run_loop_until(|| false, Duration::from_millis(16));
    Ok(())
}

/// Trusted click at `target` with `opts`: the button's own down/up
/// events (`rightMouseDown:`, `otherMouseDown:` for the middle one),
/// `count` press-release pairs whose click counts rise 1, 2, 3 (what
/// WebKit turns into `dblclick` and `detail`), and the modifier flags
/// on every event. Arrives with the usual humanized lead-in.
#[allow(clippy::too_many_arguments)]
pub(super) fn click_with(
    web_view: &Retained<WKWebView>,
    window: &Retained<NSWindow>,
    webview_height: f64,
    start: vs_humanize::Point,
    target: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    rec: Option<(&super::record::RecSink, MainThreadMarker)>,
    opts: crate::engine::ClickOpts,
) -> EngineResult<vs_humanize::Point> {
    let landed = move_along_path(
        web_view,
        window,
        webview_height,
        start,
        target,
        mode,
        seed,
        None,
        rec,
    )?;
    let window_number = window.windowNumber();
    let loc = NSPoint::new(target.x, webview_height - target.y);
    let flags = modifier_flags(opts.modifiers);
    let (down_ty, up_ty) = match opts.button {
        MouseButton::Left => (NSEventType::LeftMouseDown, NSEventType::LeftMouseUp),
        MouseButton::Right => (NSEventType::RightMouseDown, NSEventType::RightMouseUp),
        MouseButton::Middle => (NSEventType::OtherMouseDown, NSEventType::OtherMouseUp),
    };
    let make = |ty: NSEventType, count: isize| -> EngineResult<Retained<NSEvent>> {
        if opts.button == MouseButton::Middle {
            return middle_event(
                ty == NSEventType::OtherMouseDown,
                target,
                webview_height,
                count,
                flags,
            );
        }
        mouse_event(ty, loc, flags, 0.0, window_number, None, 0, count, 1.0).ok_or_else(|| {
            EngineError::Other(format!(
                "NSEvent::mouseEventWithType returned nil for {ty:?}"
            ))
        })
    };
    let (down_ms, up_ms) = click_settle(mode);
    for n in 1..=isize::from(opts.count.max(1)) {
        let down = make(down_ty, n)?;
        set_pressed(opts.button, true);
        match opts.button {
            MouseButton::Left => web_view.mouseDown(&down),
            MouseButton::Right => web_view.rightMouseDown(&down),
            MouseButton::Middle => web_view.otherMouseDown(&down),
        }
        let _ = run_loop_until(|| false, Duration::from_millis(down_ms));
        let up = make(up_ty, n)?;
        set_pressed(opts.button, false);
        match opts.button {
            MouseButton::Left => {
                web_view.mouseUp(&up);
                super::headless_webview::end_suppressed_drag(web_view, up.locationInWindow());
            }
            MouseButton::Right => web_view.rightMouseUp(&up),
            MouseButton::Middle => web_view.otherMouseUp(&up),
        }
        let _ = run_loop_until(|| false, Duration::from_millis(up_ms.max(1)));
        if let Some((sink, mtm)) = rec {
            sink.frame(web_view, mtm, target.x, target.y, 0.2, up_ms as u32);
        }
    }
    Ok(landed)
}

/// A middle-button event: `NSEvent`'s constructor has no button number,
/// so it comes from a `CGEvent` for the center button (located as in
/// [`wheel`]).
fn middle_event(
    down: bool,
    at: vs_humanize::Point,
    webview_height: f64,
    count: isize,
    flags: NSEventModifierFlags,
) -> EngineResult<Retained<NSEvent>> {
    use objc2_core_graphics::{
        CGDisplayPixelsHigh, CGEvent, CGEventField, CGEventFlags, CGEventType, CGMainDisplayID,
        CGMouseButton,
    };
    use objc2_foundation::NSPoint as CGPoint;
    set_pointer(NSPoint::new(at.x, webview_height - at.y));
    let screen_h = CGDisplayPixelsHigh(CGMainDisplayID()) as f64;
    let ty = if down {
        CGEventType::OtherMouseDown
    } else {
        CGEventType::OtherMouseUp
    };
    let ev = CGEvent::new_mouse_event(
        None,
        ty,
        CGPoint {
            x: at.x,
            y: screen_h - (webview_height - at.y),
        },
        CGMouseButton::Center,
    )
    .ok_or_else(|| EngineError::Other("CGEventCreateMouseEvent returned NULL".into()))?;
    CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventClickState, count as i64);
    // NSEvent modifier flags share their bit values with CGEventFlags.
    CGEvent::set_flags(Some(&ev), CGEventFlags(flags.bits() as u64));
    NSEvent::eventWithCGEvent(&ev)
        .ok_or_else(|| EngineError::Other("NSEvent eventWithCGEvent: nil".into()))
}

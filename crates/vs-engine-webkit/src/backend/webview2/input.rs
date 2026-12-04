//! Native mouse input through `SendMouseInput` on the composition
//! controller: humanized paths, presses and the wheel.

use std::time::Duration;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2CompositionController, COREWEBVIEW2_MOUSE_EVENT_KIND,
    COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL, COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN,
    COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP, COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE,
    COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE,
};
use windows::Win32::Foundation::POINT;

use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;

use super::script::{cdp_mouse, execute_script};
use crate::engine::{EngineError, EngineResult, Modifiers, MouseButton};

#[allow(clippy::cast_possible_truncation)]
pub(super) fn point_at(p: vs_humanize::Point) -> POINT {
    POINT {
        x: p.x.round() as i32,
        y: p.y.round() as i32,
    }
}

pub(super) fn wv2_send_mouse(
    comp: &ICoreWebView2CompositionController,
    kind: COREWEBVIEW2_MOUSE_EVENT_KIND,
    point: vs_humanize::Point,
) -> EngineResult<()> {
    unsafe {
        comp.SendMouseInput(
            kind,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE,
            0,
            point_at(point),
        )
        .map_err(|e| EngineError::Other(format!("SendMouseInput: {e}")))
    }
}

/// A trusted wheel turn of `(dx, dy)` CSS px at `point`. `mouseData`
/// is in 120ths of a notch, positive away from the user (up) for the
/// vertical wheel and to the right for the horizontal one; Chromium
/// scrolls a notch as 100 px, so one CSS px is 1.2 units.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn wv2_wheel(
    comp: &ICoreWebView2CompositionController,
    point: vs_humanize::Point,
    dx: f64,
    dy: f64,
) -> EngineResult<()> {
    let units = |px: f64| (px * 1.2).round() as i32;
    for (kind, data) in [
        (COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, -units(dy)),
        (COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL, units(dx)),
    ] {
        if data == 0 {
            continue;
        }
        unsafe {
            comp.SendMouseInput(
                kind,
                COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE,
                data as u32,
                point_at(point),
            )
            .map_err(|e| EngineError::Other(format!("SendMouseInput wheel: {e}")))?;
        }
    }
    Ok(())
}

pub(super) fn wv2_move_along_path(
    comp: &ICoreWebView2CompositionController,
    start: vs_humanize::Point,
    end: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
) -> EngineResult<vs_humanize::Point> {
    let path = vs_humanize::mouse_path(start, end, mode, seed);
    let mut prev_ms: u128 = 0;
    for step in &path {
        if step.kind != vs_humanize::MouseStepKind::Move {
            continue;
        }
        wv2_send_mouse(comp, COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, step.point)?;
        let dt = step.at.as_millis().saturating_sub(prev_ms);
        if dt > 0 {
            std::thread::sleep(Duration::from_millis(u64::try_from(dt).unwrap_or(0)));
        }
        prev_ms = step.at.as_millis();
    }
    // Final settling move ending exactly at `end`.
    wv2_send_mouse(comp, COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, end)?;
    Ok(end)
}

pub(super) fn wv2_press_release(
    comp: &ICoreWebView2CompositionController,
    at: vs_humanize::Point,
) -> EngineResult<()> {
    wv2_send_mouse(comp, COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN, at)?;
    std::thread::sleep(Duration::from_millis(15));
    wv2_send_mouse(comp, COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP, at)?;
    std::thread::sleep(Duration::from_millis(30));
    Ok(())
}

/// How long the left button is held at a drag's start before the move,
/// so the page sees a press, not a click.
const DRAG_PRESS_SETTLE: Duration = Duration::from_millis(15);

/// Drag with the left button from `start` to `end` along
/// [`drag_steps`], `modifiers` held throughout, as DevTools mouse events
/// (trusted, and they carry Alt and Meta, which `SendMouseInput` lacks).
///
/// [`drag_steps`]: crate::backend::common::drag_steps
pub(super) fn cdp_drag(
    web_view: &ICoreWebView2,
    start: vs_humanize::Point,
    end: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    modifiers: Modifiers,
) -> EngineResult<vs_humanize::Point> {
    let left = Some(MouseButton::Left);
    cdp_mouse(web_view, "mousePressed", start, left, modifiers)?;
    std::thread::sleep(DRAG_PRESS_SETTLE);
    for step in crate::backend::common::drag_steps(start, end, mode, seed) {
        cdp_mouse(web_view, "mouseMoved", step.point, left, modifiers)?;
        std::thread::sleep(Duration::from_millis(step.wait_ms));
    }
    cdp_mouse(web_view, "mouseReleased", end, left, modifiers)?;
    Ok(end)
}

/// Move from `start` to `end` along the humanized path with `held`
/// pressed (by `vs_mouse_down`), as DevTools drag moves.
pub(super) fn cdp_move_held(
    web_view: &ICoreWebView2,
    start: vs_humanize::Point,
    end: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
    held: (MouseButton, Modifiers),
) -> EngineResult<vs_humanize::Point> {
    let path = vs_humanize::mouse_path(start, end, mode, seed);
    let mut prev_ms: u128 = 0;
    for step in &path {
        if step.kind != vs_humanize::MouseStepKind::Move {
            continue;
        }
        cdp_mouse(web_view, "mouseMoved", step.point, Some(held.0), held.1)?;
        let dt = step.at.as_millis().saturating_sub(prev_ms);
        if dt > 0 {
            std::thread::sleep(Duration::from_millis(u64::try_from(dt).unwrap_or(0)));
        }
        prev_ms = step.at.as_millis();
    }
    cdp_mouse(web_view, "mouseMoved", end, Some(held.0), held.1)?;
    Ok(end)
}

/// The page's input counts now (see `input_shim.js`); `None` without
/// the shim or when the script fails.
pub(super) fn input_counts(
    web_view: &ICoreWebView2,
) -> Option<crate::backend::common::InputCounts> {
    execute_script(web_view, crate::backend::common::INPUT_COUNTS_JS)
        .ok()
        .and_then(|r| crate::backend::common::InputCounts::parse(&r))
}

/// The longest a release waits for the page to see its mouseup.
pub(super) const RELEASE_LAND_BUDGET: Duration = Duration::from_millis(500);

/// Wait for `ups` mouseups past `base` to reach the page, at most
/// [`RELEASE_LAND_BUDGET`]. DevTools input is acknowledged before a
/// renderer that aligns input to frames dispatches it, and a drop runs
/// in the page's mouseup handling.
pub(super) fn wait_released(
    web_view: &ICoreWebView2,
    base: Option<&crate::backend::common::InputCounts>,
) {
    if let Some(base) = base {
        crate::backend::common::wait_input_landed(
            |js| execute_script(web_view, js).ok(),
            std::thread::sleep,
            base,
            0,
            1,
            RELEASE_LAND_BUDGET,
        );
    }
}

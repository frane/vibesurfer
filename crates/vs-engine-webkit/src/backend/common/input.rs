//! Input timing every backend shares: the seed of a cursor primitive's
//! humanized path and the per-key cadence of trusted typing.

use vs_humanize::InputMode;

/// Seed for a cursor primitive's humanized path, from its coordinates:
/// the same op traces the same path on every run. A plain mixer;
/// replays need determinism, not cryptographic spread. macOS keeps its
/// own seed (`webkit::vs_humanize_seed_for_xy`).
#[cfg(not(target_os = "macos"))]
pub(crate) fn cursor_seed(op: crate::engine::CursorOp) -> u64 {
    use crate::engine::CursorOp;
    let (a, b, c, d) = match op {
        CursorOp::MoveTo { x, y }
        | CursorOp::HoverAt { x, y }
        | CursorOp::ClickAt { x, y }
        | CursorOp::Click { x, y, .. }
        | CursorOp::Down { x, y, .. }
        | CursorOp::Up { x, y, .. } => (x, y, 0.0, 0.0),
        CursorOp::Wheel { x, y, dx, dy } => (x, y, dx, dy),
        CursorOp::Drag { x1, y1, x2, y2, .. } => (x1, y1, x2, y2),
    };
    a.to_bits().wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ b.to_bits().wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ c.to_bits().wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ d.to_bits()
}

/// One pointer move of a drag and the wait after it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DragStep {
    pub point: vs_humanize::Point,
    pub wait_ms: u64,
}

/// Milliseconds between the moves of a robotic or careful drag: about a
/// frame, so engines that coalesce moves per frame deliver each one.
const DRAG_STEP_MS: u64 = 16;

/// The moves a drag makes from `start` to `end` with the button held.
/// A drag needs moves along the way, not one jump: engines start an
/// HTML5 drag only after the pointer leaves a few px of the press, and
/// a page sees `dragenter`/`dragover`/`dragleave` for what is under each
/// move. Human mode follows its humanized path; the others go in a
/// straight line, a nudge first, then about one step per 40 px. Every
/// drag ends with two moves on the target (a px apart, so no engine
/// drops the second as unchanged), so the target sees several
/// `dragover`s before the release.
pub(crate) fn drag_steps(
    start: vs_humanize::Point,
    end: vs_humanize::Point,
    mode: vs_humanize::InputMode,
    seed: u64,
) -> Vec<DragStep> {
    let lerp = |t: f64| vs_humanize::Point {
        x: start.x + (end.x - start.x) * t,
        y: start.y + (end.y - start.y) * t,
    };
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let dist = dx.hypot(dy);
    let mut steps = Vec::new();
    if matches!(mode, vs_humanize::InputMode::Human) {
        let mut prev = 0_u128;
        for s in vs_humanize::mouse_path(start, end, mode, seed) {
            if s.kind != vs_humanize::MouseStepKind::Move {
                continue;
            }
            let at = s.at.as_millis();
            if let Some(last) = steps.last_mut() {
                let last: &mut DragStep = last;
                last.wait_ms = u64::try_from(at.saturating_sub(prev)).unwrap_or(0);
            }
            prev = at;
            steps.push(DragStep {
                point: s.point,
                wait_ms: 0,
            });
        }
    } else if dist > 0.0 {
        // The nudge: 6 px towards the end, past every engine's drag
        // threshold for an element (a link's is larger; the steps after
        // pass it).
        let nudge = (6.0 / dist).min(1.0);
        steps.push(DragStep {
            point: lerp(nudge),
            wait_ms: DRAG_STEP_MS,
        });
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = ((dist / 40.0).ceil() as u32).clamp(3, 12);
        // Up to the last step short of the end; the two below finish.
        for i in 1..n {
            steps.push(DragStep {
                point: lerp(f64::from(i) / f64::from(n)),
                wait_ms: DRAG_STEP_MS,
            });
        }
    }
    // Two last moves on the target: one a px short, then the end itself.
    let short = if dist >= 1.0 {
        lerp(1.0 - 1.0 / dist)
    } else {
        vs_humanize::Point {
            x: end.x - 1.0,
            y: end.y,
        }
    };
    for point in [short, end] {
        if let Some(last) = steps.last_mut() {
            last.wait_ms = last.wait_ms.max(DRAG_STEP_MS);
        }
        steps.push(DragStep {
            point,
            wait_ms: DRAG_STEP_MS,
        });
    }
    steps
}

/// The document's trusted keyup and mouseup counts and its id, as
/// `keys,ups,id` (see `input_shim.js`), or `none` without the shim.
pub(crate) const INPUT_COUNTS_JS: &str =
    "(function(){var s=window.__vsInput;return s?s.keys+','+s.ups+','+s.id:'none';})()";

/// [`INPUT_COUNTS_JS`] for typing: `none` when focus is in a frame,
/// whose document counts the keys instead. Windows needs no wait: a
/// DevTools key event returns once the renderer handled it.
#[cfg(not(target_os = "windows"))]
pub(crate) const KEY_COUNTS_JS: &str = "(function(){var a=document.activeElement,s=window.__vsInput;if(!s||(a&&/^I?FRAME$/.test(a.tagName)))return 'none';return s.keys+','+s.ups+','+s.id;})()";

/// What [`INPUT_COUNTS_JS`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputCounts {
    pub keys: u64,
    pub ups: u64,
    pub doc: String,
}

impl InputCounts {
    /// From an eval result (bare or JSON-quoted); `None` without the shim.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let s = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_string());
        let mut parts = s.trim().splitn(3, ',');
        let keys = parts.next()?.parse().ok()?;
        let ups = parts.next()?.parse().ok()?;
        let doc = parts.next()?.to_string();
        Some(Self { keys, ups, doc })
    }
}

/// Wait until the page has seen `keys` more trusted keyups and `ups`
/// more mouseups than `base`, or another document replaced it (a key or
/// release that navigated), polling with `eval` and turning the engine's
/// loop with `pause` in between. Engines queue input to the web process,
/// so the last event may land a while after it was sent; this returns as
/// soon as it has, rather than after a fixed settle. `false` when
/// `budget` ran out first.
pub(crate) fn wait_input_landed(
    mut eval: impl FnMut(&str) -> Option<String>,
    mut pause: impl FnMut(std::time::Duration),
    base: &InputCounts,
    keys: u64,
    ups: u64,
    budget: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        // A read that fails (an eval that timed out on a loaded machine)
        // says nothing; the base read already showed the shim is there,
        // so ask again rather than take it as landed.
        let now = eval(INPUT_COUNTS_JS).and_then(|r| InputCounts::parse(&r));
        let landed = now.is_some_and(|n| {
            n.doc != base.doc || (n.keys >= base.keys + keys && n.ups >= base.ups + ups)
        });
        if landed {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        pause(std::time::Duration::from_millis(2));
    }
}

/// The longest typing waits for its last keyup to reach the page: a
/// second, plus 100 ms a key, at most 10 s. A flat second was short
/// for a long text on a slow runner (CI mac returned five keys early).
#[cfg(not(windows))]
pub(crate) fn keys_land_budget(keys: u64) -> std::time::Duration {
    std::time::Duration::from_millis((1000 + 100 * keys).min(10_000))
}

/// Milliseconds between keys when typing carefully.
const CAREFUL_KEY_MS: u64 = 120;
/// Mean milliseconds between keys when typing like a human.
const HUMAN_KEY_MS: u64 = 45;

/// Per-key timing for trusted typing. Robotic types back to back;
/// careful waits a fixed beat; human varies the wait by up to ±40% of
/// its beat with a xorshift seeded from the text, so typing is not
/// metronomic yet the same text replays identically.
pub(crate) struct KeyCadence {
    beat: u64,
    span: u64,
    jitter: u64,
}

impl KeyCadence {
    #[must_use]
    pub(crate) fn new(mode: InputMode, text: &str) -> Self {
        let beat = match mode {
            InputMode::Robotic => 0,
            InputMode::Careful => CAREFUL_KEY_MS,
            InputMode::Human => HUMAN_KEY_MS,
        };
        let span = if matches!(mode, InputMode::Human) {
            beat * 4 / 10
        } else {
            0
        };
        let seed = text
            .chars()
            .map(u64::from)
            .fold(0x9e37_79b9_u64, |a, c| a.wrapping_mul(31).wrapping_add(c));
        Self {
            beat,
            span,
            jitter: seed | 1,
        }
    }

    /// Milliseconds a key is held down.
    #[must_use]
    pub(crate) fn hold_ms(&self) -> u64 {
        if self.beat == 0 {
            1
        } else {
            self.beat / 3
        }
    }

    /// Milliseconds to wait after a key's release, or `None` when typing
    /// robotically (no wait).
    pub(crate) fn next_wait_ms(&mut self) -> Option<u64> {
        if self.beat == 0 {
            return None;
        }
        self.jitter ^= self.jitter << 13;
        self.jitter ^= self.jitter >> 7;
        self.jitter ^= self.jitter << 17;
        let extra = if self.span == 0 {
            0
        } else {
            self.jitter % (self.span * 2 + 1)
        };
        Some(self.beat.saturating_sub(self.span).saturating_add(extra))
    }
}

#[cfg(test)]
mod tests {
    use super::{drag_steps, InputMode, KeyCadence};

    #[test]
    fn a_robotic_drag_moves_along_the_way_and_twice_on_the_target() {
        let p = |x, y| vs_humanize::Point { x, y };
        let steps = drag_steps(p(100.0, 100.0), p(500.0, 100.0), InputMode::Robotic, 1);
        assert!(steps.len() >= 6, "{steps:?}");
        assert!((steps[0].point.x - 106.0).abs() < 1e-9, "a nudge first");
        let n = steps.len();
        assert_eq!(steps[n - 1].point, p(500.0, 100.0));
        assert!((steps[n - 2].point.x - 499.0).abs() < 1e-9);
        assert!(steps.windows(2).all(|w| w[0].point.x <= w[1].point.x));
        assert!(steps.iter().all(|s| s.wait_ms >= 16));
    }

    #[test]
    fn input_waits_for_its_counts_or_a_new_document() {
        use super::{wait_input_landed, InputCounts};
        use std::time::Duration;
        let base = InputCounts::parse("\"3,1,abc\"").unwrap();
        assert_eq!((base.keys, base.ups, base.doc.as_str()), (3, 1, "abc"));
        assert!(InputCounts::parse("none").is_none());
        let mut seen = vec!["4,1,abc", "5,1,abc"].into_iter();
        let done = wait_input_landed(
            |_| seen.next().map(str::to_string),
            |_| {},
            &base,
            2,
            0,
            Duration::from_secs(1),
        );
        assert!(done);
        let other = wait_input_landed(
            |_| Some("0,0,xyz".into()),
            |_| {},
            &base,
            5,
            0,
            Duration::from_secs(1),
        );
        assert!(other, "a new document ends the wait");
        let never = wait_input_landed(
            |_| Some("3,1,abc".into()),
            |_| {},
            &base,
            1,
            0,
            Duration::from_millis(20),
        );
        assert!(!never);
        // A failed read is not "landed": the wait goes on to the count.
        let mut flaky = vec![None, None, Some("4,1,abc".to_string())].into_iter();
        let mut reads = 0;
        let waited = wait_input_landed(
            |_| {
                reads += 1;
                flaky.next().flatten()
            },
            |_| {},
            &base,
            1,
            0,
            Duration::from_secs(1),
        );
        assert!(waited);
        assert_eq!(reads, 3, "kept reading past the failed reads");
    }

    #[test]
    fn a_human_drag_ends_on_the_target() {
        let p = |x, y| vs_humanize::Point { x, y };
        let steps = drag_steps(p(10.0, 10.0), p(300.0, 200.0), InputMode::Human, 7);
        assert!(steps.len() > 3);
        assert_eq!(steps.last().unwrap().point, p(300.0, 200.0));
    }

    #[test]
    fn robotic_types_back_to_back() {
        let mut c = KeyCadence::new(InputMode::Robotic, "abc");
        assert_eq!(c.hold_ms(), 1);
        assert_eq!(c.next_wait_ms(), None);
    }

    #[test]
    fn careful_waits_a_fixed_beat() {
        let mut c = KeyCadence::new(InputMode::Careful, "abc");
        assert_eq!(c.hold_ms(), 40);
        assert_eq!(c.next_wait_ms(), Some(120));
        assert_eq!(c.next_wait_ms(), Some(120));
    }

    #[test]
    fn human_stays_within_forty_percent_and_replays() {
        let waits = |text| {
            let mut c = KeyCadence::new(InputMode::Human, text);
            (0..50)
                .map(|_| c.next_wait_ms().unwrap())
                .collect::<Vec<_>>()
        };
        let a = waits("hello world");
        assert!(a.iter().all(|w| (27..=63).contains(w)), "{a:?}");
        assert_eq!(a, waits("hello world"));
    }
}

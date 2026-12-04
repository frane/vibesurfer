//! Input cells found by a Capybara driver suite: the HTML5 drag chain,
//! drag modifiers, press and release, file choosers behind labels,
//! custom drop types and typing latency.

use std::time::{Duration, Instant};

use crate::helpers::{eval_js, open_fixture, settle};
use crate::support::{assert_ok, body_first, each_available_backend, token_of, TestContext};

/// The fixture's event log, `type:target:trusted:modifiers` per event.
fn events(ctx: &TestContext, page: &str) -> Vec<String> {
    let raw = eval_js(ctx, page, "JSON.stringify(window.__ev)");
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("event log {raw:?}: {e}"))
}

fn count(ev: &[String], prefix: &str) -> usize {
    ev.iter().filter(|e| e.starts_with(prefix)).count()
}

/// Poll `expr` until it is not `null` (async fixture work).
fn poll(ctx: &TestContext, page: &str, expr: &str) -> String {
    let mut v = String::new();
    for _ in 0..30 {
        v = eval_js(ctx, page, expr);
        if v != "null" {
            break;
        }
        settle(50);
    }
    v
}

fn drag(ctx: &TestContext, page: &str, to: (u32, u32), extra: &[&str]) {
    let r = ctx.vs(&["view", page, "--full"]);
    let token = format!("--token={}", token_of(&r));
    let (x, y) = (to.0.to_string(), to.1.to_string());
    let mut args = vec!["drag", page, "90", "90", &x, &y, &token];
    args.extend_from_slice(extra);
    assert_ok("drag", &ctx.vs(&args));
}

// A drag over a draggable element runs the HTML drag-and-drop model:
// one trusted dragstart (the engine's, not a second synthetic one), one
// DataTransfer for the whole drag that keeps what dragstart set,
// dragenter and several dragovers on the target, drop because its
// dragover was cancelled, dragend with the chosen effect, and no mouse
// events the drag replaced. It used to fire the native dragstart, then
// mouseup, then the whole chain again untrusted, with one dragover and
// a fresh DataTransfer per event.
#[test]
fn cell_html5_drag_follows_the_processing_model() {
    for _ in each_available_backend() {
        for mode in ["robotic", "human"] {
            let ctx = TestContext::start();
            let (_s, page, _t) = open_fixture(&ctx, "/html5-dnd.html");
            drag(&ctx, &page, (290, 90), &["-M", mode]);
            let ev = events(&ctx, &page);
            let all = ev.join(" ");
            assert_eq!(count(&ev, "dragstart:"), 1, "{mode}: one dragstart: {all}");
            assert!(
                ev[0].starts_with("dragstart:src:T"),
                "{mode}: trusted dragstart first: {all}"
            );
            assert_eq!(count(&ev, "dragenter:a:"), 1, "{mode}: {all}");
            assert!(
                count(&ev, "dragover:a:") >= 2,
                "{mode}: several dragovers: {all}"
            );
            assert_eq!(count(&ev, "drop:a:"), 1, "{mode}: {all}");
            assert!(
                ev.last().unwrap().starts_with("dragend:src:"),
                "{mode}: {all}"
            );
            for gone in ["mousemove", "mouseup", "click"] {
                assert_eq!(
                    count(&ev, gone),
                    0,
                    "{mode}: no {gone} during a drag: {all}"
                );
            }
            let drop = eval_js(&ctx, &page, "window.__drop");
            assert!(
                drop.contains("\"text\":\"payload\""),
                "{mode}: getData: {drop}"
            );
            assert!(
                drop.contains("\"custom\":\"c\""),
                "{mode}: custom type: {drop}"
            );
            assert!(
                drop.contains("\"effect\":\"move\""),
                "{mode}: dropEffect: {drop}"
            );
            assert_eq!(
                poll(&ctx, &page, "window.__str"),
                "payload",
                "{mode}: getAsString"
            );
            assert_eq!(eval_js(&ctx, &page, "String(window.__end)"), "move");
            assert_eq!(
                eval_js(&ctx, &page, "String(window.__dts.length)"),
                "1",
                "{mode}: one DataTransfer"
            );
            // Protected while dragging: types show, data does not.
            assert_eq!(eval_js(&ctx, &page, "String(window.__overText)"), "");
            assert_eq!(
                eval_js(&ctx, &page, "String(window.__overTypes)"),
                "text/plain,text/x-custom"
            );
        }
    }
}

// Passing over a target fires dragenter then dragleave on it; a target
// whose dragover is not cancelled gets no drop, but a dragleave at the
// release, and dragend reports no effect.
#[test]
fn cell_html5_drag_leaves_and_skips_a_refusing_target() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/html5-dnd.html");
        drag(&ctx, &page, (490, 90), &["-M", "robotic"]);
        let ev = events(&ctx, &page);
        let all = ev.join(" ");
        let pos = |p: &str| ev.iter().position(|e| e.starts_with(p));
        let (enter_a, leave_a, enter_b) = (
            pos("dragenter:a:"),
            pos("dragleave:a:"),
            pos("dragenter:b:"),
        );
        assert!(
            enter_a.is_some() && leave_a > enter_a && enter_b > leave_a,
            "{all}"
        );
        assert!(count(&ev, "dragover:b:") >= 2, "{all}");
        assert_eq!(
            count(&ev, "drop:"),
            0,
            "no drop on a refusing target: {all}"
        );
        assert_eq!(
            ev[ev.len() - 2].split(':').take(2).collect::<Vec<_>>(),
            ["dragleave", "b"],
            "{all}"
        );
        assert!(ev[ev.len() - 1].starts_with("dragend:src:"), "{all}");
        assert_eq!(eval_js(&ctx, &page, "String(window.__end)"), "none");
    }
}

// `vs drag --modifiers` holds the keys for the whole drag: the drag
// events carry them, so a page can tell a copy from a move.
#[test]
fn cell_drag_holds_its_modifiers() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/html5-dnd.html");
        drag(
            &ctx,
            &page,
            (290, 90),
            &["-M", "robotic", "--modifiers", "shift,alt"],
        );
        let ev = events(&ctx, &page);
        let all = ev.join(" ");
        for e in ["dragstart:src", "dragover:a", "drop:a", "dragend:src"] {
            let hit = ev
                .iter()
                .find(|x| x.starts_with(e))
                .unwrap_or_else(|| panic!("no {e}: {all}"));
            assert!(hit.ends_with(":sa"), "{e} carries shift and alt: {all}");
        }
    }
}

// `vs mouse-down` holds the button until `vs mouse-up`: the page sees
// mousedown, moves with the button held, and mouseup and click only on
// the release. A press, a move and a release over a draggable element
// is a drag like `vs drag`.
#[test]
fn cell_mouse_down_holds_until_mouse_up() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/html5-dnd.html");
        let press = |verb: &str, x: &str, y: &str| {
            let r = ctx.vs(&["view", &page, "--full"]);
            let token = format!("--token={}", token_of(&r));
            assert_ok(verb, &ctx.vs(&[verb, &page, x, y, &token, "-M", "robotic"]));
        };
        press("mouse-down", "100", "260");
        assert_ok(
            "move",
            &ctx.vs(&["move-to", &page, "110", "262", "-M", "robotic"]),
        );
        settle(100);
        let held = events(&ctx, &page);
        assert!(held.iter().any(|e| e == "mousedown:btn:T:"), "{held:?}");
        assert_eq!(count(&held, "mouseup"), 0, "no release yet: {held:?}");
        assert_eq!(count(&held, "click"), 0, "no click yet: {held:?}");
        assert_eq!(
            eval_js(&ctx, &page, "String(window.__btnButtons)"),
            "1",
            "moves are drags"
        );
        press("mouse-up", "110", "262");
        let ev = events(&ctx, &page);
        assert!(ev.iter().any(|e| e == "mouseup:btn:T:"), "{ev:?}");
        assert!(ev.iter().any(|e| e == "click:btn:T:"), "{ev:?}");

        let _ = eval_js(&ctx, &page, "(window.__ev = [], 'ok')");
        press("mouse-down", "90", "90");
        for x in ["150", "220", "280", "290"] {
            assert_ok(
                "move",
                &ctx.vs(&["move-to", &page, x, "90", "-M", "robotic"]),
            );
        }
        press("mouse-up", "290", "90");
        let ev = events(&ctx, &page);
        let all = ev.join(" ");
        assert_eq!(count(&ev, "dragstart:src:"), 1, "{all}");
        assert_eq!(count(&ev, "drop:a:"), 1, "{all}");
        assert!(eval_js(&ctx, &page, "window.__drop").contains("payload"));
    }
}

/// Busy threads on every core until dropped: input under load.
struct Load(
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    Vec<std::thread::JoinHandle<()>>,
);

impl Load {
    fn start() -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let n = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
        let threads = (0..n)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 0_u64;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
                    }
                })
            })
            .collect();
        Self(stop, threads)
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        for t in self.1.drain(..) {
            let _ = t.join();
        }
    }
}

// A click on a link, an image or a draggable element is a click, never
// a drag, also under load and with the button held a while: the pointer
// does not move between press and release. On macOS a move WebKit made
// up itself while the button was down (from the real cursor, far away)
// started a drag of the link, the input shim took it over, and the
// click never came; `vs act click` on a link then left the page where
// it was. A deliberate drag of the same element still drags.
#[test]
fn cell_click_on_draggables_stays_a_click() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/click-draggables.html");
        let load = Load::start();
        let token = |ctx: &TestContext| {
            let r = ctx.vs(&["view", &page, "--full"]);
            format!("--token={}", token_of(&r))
        };
        let r = ctx.vs(&["view", &page, "--full"]);
        let link = crate::helpers::ref_for(&crate::support::body_rest(&r), "lnk", "Link");
        for round in 0..3 {
            // A new text each round: a new token, so the act is not a
            // repeat the daemon answers from its cache.
            let _ = eval_js(
                &ctx,
                &page,
                &format!("(window.__ev = [], document.getElementById('round').textContent = 'round {round}', 'ok')"),
            );
            let t = token(&ctx);
            assert_ok(
                "act click",
                &ctx.vs(&["act", &page, &link.to_string(), "click", &t]),
            );
            assert_ok(
                "click-at drg",
                &ctx.vs(&["click-at", &page, "120", "170", &t]),
            );
            assert_ok(
                "click-at img",
                &ctx.vs(&["click-at", &page, "80", "280", &t]),
            );
            for (x, y) in [("120", "60"), ("120", "170")] {
                assert_ok(
                    "down",
                    &ctx.vs(&["mouse-down", &page, x, y, &t, "-M", "robotic"]),
                );
                settle(300);
                assert_ok(
                    "up",
                    &ctx.vs(&["mouse-up", &page, x, y, &t, "-M", "robotic"]),
                );
            }
            settle(100);
            let ev = events(&ctx, &page);
            let all = ev.join(" ");
            assert_eq!(
                count(&ev, "dragstart"),
                0,
                "round {round}: a click started a drag: {all}"
            );
            assert_eq!(
                count(&ev, "click:lnk"),
                2,
                "round {round}: link clicks: {all}"
            );
            assert_eq!(
                count(&ev, "click:drg"),
                2,
                "round {round}: draggable clicks: {all}"
            );
            assert_eq!(
                count(&ev, "click:img"),
                1,
                "round {round}: image click: {all}"
            );
        }
        drop(load);
        let _ = eval_js(&ctx, &page, "(window.__ev = [], 'ok')");
        let t = token(&ctx);
        assert_ok(
            "drag",
            &ctx.vs(&[
                "drag", &page, "120", "170", "400", "170", &t, "-M", "robotic",
            ]),
        );
        let ev = events(&ctx, &page);
        assert_eq!(count(&ev, "dragstart:drg"), 1, "a drag still drags: {ev:?}");
        assert_eq!(count(&ev, "click"), 0, "a drag is no click: {ev:?}");
    }
}

// A click on the label of a file input must not cancel the label's
// activation: page listeners see the click reach the input, and the
// file chooser is reported. The chooser shim used to preventDefault
// the label's click, so the input never got one.
#[test]
fn cell_file_chooser_through_a_label_reaches_the_input() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--events"]);
        assert_ok("session-open --events", &r);
        let r = ctx.vs(&["open", &ctx.url("/form.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        eval_js(
            &ctx,
            &page,
            "(function(){document.body.innerHTML='<label id=l for=f style=\"position:fixed;left:40px;top:40px;width:160px;height:40px;display:block\">Upload</label><input id=f type=file style=\"position:fixed;left:40px;top:200px\">';window.__clicks=[];document.getElementById('f').addEventListener('click',function(e){window.__clicks.push('input')});document.getElementById('l').addEventListener('click',function(e){window.__clicks.push('label')});return 'ok';})()",
        );
        let r = ctx.vs(&["view", &page, "--full"]);
        let token = format!("--token={}", token_of(&r));
        assert_ok(
            "click label",
            &ctx.vs(&["click-at", &page, "100", "60", &token, "-M", "robotic"]),
        );
        settle(100);
        assert_eq!(
            eval_js(&ctx, &page, "window.__clicks.join(',')"),
            "label,input",
            "the label's click reaches the input"
        );
        assert_eq!(
            eval_js(&ctx, &page, "String(Object.keys(window.__ts.fcEls).length)"),
            "1",
            "the chooser is reported"
        );
    }
}

// vs drop carries any MIME type, not only the ones the OS pasteboard
// has a slot for: `types`, `getData` and `items` (Capybara reads the
// drop through `items` and `getAsString`) all have it, and dragover
// already lists the type.
#[test]
fn cell_drop_carries_custom_mime_types() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/drop.html");
        eval_js(
            &ctx,
            &page,
            "(function(){var z=document.getElementById('zone');window.__items=null;z.addEventListener('dragover',function(e){window.__ot=[].slice.call(e.dataTransfer.types).join(',');});z.addEventListener('drop',function(e){var dt=e.dataTransfer,out=[],n=dt.items.length,left=0;window.__url=dt.getData('text/url');window.__types=[].slice.call(dt.types).join(',');for(var i=0;i<n;i++){var it=dt.items[i];if(it.kind!=='string')continue;left++;(function(t){it.getAsString(function(s){out.push(t+'='+s);if(--left===0)window.__items=out.sort().join(' ');});})(it.type);}});return 'ok';})()",
        );
        let r = ctx.vs(&[
            "drop",
            &page,
            "160",
            "120",
            "--data",
            "text/url=https://example.com/a",
            "--data",
            "text/plain=hi",
        ]);
        assert_ok("drop", &r);
        assert_eq!(body_first(&r), "accepted", "{}", r.stdout);
        let items = poll(&ctx, &page, "window.__items");
        assert_eq!(items, "text/plain=hi text/url=https://example.com/a");
        assert_eq!(
            eval_js(&ctx, &page, "window.__url"),
            "https://example.com/a"
        );
        assert!(
            eval_js(&ctx, &page, "String(window.__ot)").contains("text/url"),
            "dragover lists the type"
        );

        // A custom type alone.
        let _ = eval_js(&ctx, &page, "(window.__items = null, 'ok')");
        let r = ctx.vs(&[
            "drop",
            &page,
            "160",
            "120",
            "--data",
            "text/url=https://example.com/b",
        ]);
        assert_ok("drop", &r);
        assert_eq!(body_first(&r), "accepted", "{}", r.stdout);
        assert_eq!(
            poll(&ctx, &page, "window.__items"),
            "text/url=https://example.com/b"
        );
        assert_eq!(
            eval_js(&ctx, &page, "window.__types"),
            "text/url",
            "only the given type"
        );
    }
}

// vs type returns as soon as its keys have landed: the field holds the
// whole text when it returns, and a short text costs about a round trip,
// not a fixed settle. It used to wait 150 ms after every call (macOS,
// Linux) whatever the length.
#[test]
fn cell_type_returns_once_keys_land() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/form.html");
        eval_js(
            &ctx,
            &page,
            "(function(){document.body.innerHTML='<input id=i style=\"position:fixed;left:10px;top:10px;width:300px;height:30px\">';document.getElementById('i').focus();return 'ok';})()",
        );
        let mut typed = String::new();
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            assert_ok("type", &ctx.vs(&["type", &page, "a", "-M", "robotic"]));
            times.push(t.elapsed());
            typed.push('a');
            assert_eq!(
                eval_js(&ctx, &page, "document.getElementById('i').value"),
                typed,
                "the key landed before vs type returned"
            );
        }
        let long = "the quick brown fox jumps";
        assert_ok("type", &ctx.vs(&["type", &page, long, "-M", "robotic"]));
        typed.push_str(long);
        assert_eq!(
            eval_js(&ctx, &page, "document.getElementById('i').value"),
            typed
        );
        // A no-op round trip through the CLI, for scale.
        let t = Instant::now();
        let _ = eval_js(&ctx, &page, "1");
        let round_trip = t.elapsed();
        times.sort();
        let median = times[2];
        eprintln!("vs type 1 char: median {median:?}, eval round trip {round_trip:?}");
        assert!(
            median < round_trip + Duration::from_millis(100),
            "one key costs {median:?} against a {round_trip:?} round trip"
        );
    }
}

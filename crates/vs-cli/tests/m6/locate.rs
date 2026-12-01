//! Page engine cells: `vs engine` (one engine call) and `vs locate`
//! (locator requests the daemon waits on).

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::helpers::{open_fixture, settle};
use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

/// A CSS locator chain in the engine's wire form.
fn css(selector: &str) -> Value {
    json!([{ "q": { "k": "css", "sel": selector }, "f": [], "i": null }])
}

/// The JSON reply of a `vs engine` / `vs locate` call.
fn reply(label: &str, out: &crate::support::CliOut) -> Value {
    assert_ok(label, out);
    let line = body_first(out);
    let json = line
        .strip_prefix("result=")
        .unwrap_or_else(|| panic!("{label}: no result= line in {:?}", out.stdout));
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{label}: bad json {json}: {e}"))
}

fn locate(ctx: &TestContext, page: &str, request: &Value, timeout_ms: u64) -> Value {
    let out = ctx.vs(&[
        "locate",
        page,
        &request.to_string(),
        &format!("--timeout={timeout_ms}"),
    ]);
    reply("locate", &out)
}

/// The point a clickPoint reply carries (serialized `{x, y}`).
fn point(r: &Value) -> (f64, f64) {
    let p = &r["v"]["v"];
    (p["x"].as_f64().expect("x"), p["y"].as_f64().expect("y"))
}

#[test]
fn cell_locate_clicks_the_point_it_finds() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _before) = open_fixture(&ctx, "/locate.html");
        let request = json!({ "steps": css("#count"), "op": "clickPoint", "args": {}, "wait": true, "click": {} });
        let out = ctx.vs(&["locate", &page, &request.to_string(), "--timeout=5000"]);
        let r = reply("locate click", &out);
        assert_eq!(r["k"], "ok", "{r}");
        assert_eq!(r["clicks"], 1, "one native click, not lost: {r}");
        // The click's token heads the reply, as a vs_click_at's does.
        assert!(!crate::support::token_of(&out).is_empty(), "{}", out.stdout);
        // WebKit delivers native input to the page asynchronously, so
        // wait for the count as a client's assertion would.
        let seen = json!({
            "steps": css("#count"), "op": "expect", "many": true, "wait": true,
            "args": { "read": { "op": "elText" }, "test": { "t": "text", "e": { "s": "1" } } }
        });
        let r = locate(&ctx, &page, &seen, 5000);
        assert_eq!(r["k"], "ok", "the page saw the click: {r}");
        settle(300);
        let text = reply(
            "count",
            &ctx.vs(&[
                "engine",
                &page,
                "document.getElementById('count').textContent",
            ]),
        );
        assert_eq!(text["v"], "1", "and only one: {text}");
    }
}

#[test]
fn cell_locate_waits_until_an_element_is_ready() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/locate.html");
        // Hidden at first: one attempt answers "not visible".
        let once = locate(
            &ctx,
            &page,
            &json!({ "steps": css("#late"), "op": "clickPoint", "args": {} }),
            0,
        );
        if once["k"] != "ok" {
            assert_eq!(once["k"], "retry", "{once}");
            assert_eq!(once["why"], "element is not visible", "{once}");
        }
        // With wait, the daemon retries until it shows.
        let r = locate(
            &ctx,
            &page,
            &json!({ "steps": css("#late"), "op": "clickPoint", "args": {}, "wait": true }),
            5000,
        );
        assert_eq!(r["k"], "ok", "{r}");
        assert_eq!(r["n"], 1, "{r}");
        assert!(r["p"].as_str().unwrap_or("").contains("Late"), "{r}");
        let (x, y) = point(&r);
        assert!(x > 0.0 && y > 0.0, "{r}");
        assert!(
            r["u"].as_str().unwrap_or("").ends_with("/locate.html"),
            "page state rides along: {r}"
        );
    }
}

#[test]
fn cell_locate_reports_strict_mode_and_timeouts() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/locate.html");
        let twins = json!([{ "q": { "k": "role", "role": "button", "o": { "name": { "s": "Twin" } } }, "f": [], "i": null }]);
        let r = locate(
            &ctx,
            &page,
            &json!({ "steps": twins, "op": "clickPoint", "args": {}, "wait": true }),
            5000,
        );
        assert_eq!(r["k"], "strict", "{r}");
        assert_eq!(r["n"], 2, "{r}");
        assert_eq!(r["strict"].as_array().map(Vec::len), Some(2), "{r}");

        let t0 = Instant::now();
        let r = locate(
            &ctx,
            &page,
            &json!({ "steps": css("#absent"), "op": "clickPoint", "args": {}, "wait": true }),
            800,
        );
        let took = t0.elapsed();
        assert_eq!(r["k"], "none", "{r}");
        assert_eq!(r["timeout"], true, "{r}");
        assert!(
            took >= Duration::from_millis(700),
            "waited the budget out, took {took:?}"
        );
    }
}

#[test]
fn cell_locate_continues_into_a_cross_origin_frame() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        // The frame comes from another origin (localhost vs 127.0.0.1).
        let inner = ctx.url_named_host("/locate-frame.html");
        let r = ctx.vs(&["session-open"]);
        assert_ok("session-open", &r);
        let r = ctx.vs(&["open", &format!("{}?xo={inner}", ctx.url("/locate.html"))]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let chain = json!([
            { "q": { "k": "css", "sel": "iframe" }, "f": [], "i": null },
            { "q": { "k": "frame" }, "f": [], "i": null },
            { "q": { "k": "css", "sel": "button" }, "f": [], "i": null }
        ]);
        let r = locate(
            &ctx,
            &page,
            &json!({ "steps": chain, "op": "clickPoint", "args": {}, "wait": true }),
            10_000,
        );
        assert_eq!(r["k"], "ok", "{r}");
        // (60, 35) in the frame, which sits at (200, 150) in the page.
        let (x, y) = point(&r);
        assert!(
            (x - 260.0).abs() < 2.0 && (y - 185.0).abs() < 2.0,
            "point in page coordinates: {r}"
        );
    }
}

#[test]
fn cell_engine_awaits_promises_and_reports_errors() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (_s, page, _t) = open_fixture(&ctx, "/locate.html");
        let r = reply("engine sum", &ctx.vs(&["engine", &page, "1 + 1"]));
        assert_eq!(r["v"], 2, "{r}");
        assert_eq!(r["fc"], 0, "{r}");
        let r = reply(
            "engine promise",
            &ctx.vs(&[
                "engine",
                &page,
                "new Promise((r) => setTimeout(() => r('late'), 150))",
            ]),
        );
        assert_eq!(r["v"], "late", "{r}");
        let r = reply(
            "engine throw",
            &ctx.vs(&[
                "engine",
                &page,
                "(() => { throw new TypeError('boom'); })()",
            ]),
        );
        assert_eq!(r["e"]["name"], "TypeError", "{r}");
        assert_eq!(r["e"]["message"], "boom", "{r}");
    }
}

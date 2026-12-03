//! Navigation cells: goto and open with a `#fragment`, and goto to the
//! URL the page is already at.
//!
//! A new fragment on the current URL scrolls in place and loads
//! nothing, so no load event comes. goto used to wait for one and
//! answered `! TIMEOUT` after the navigation budget.

use std::time::{Duration, Instant};

use crate::helpers::eval_js;
use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

/// Well under the navigation budget (the harness sets 45s): a goto that
/// waits for a load that never comes takes all of it.
const QUICK: Duration = Duration::from_secs(10);

fn goto_quickly(ctx: &TestContext, page: &str, url: &str) {
    let t = Instant::now();
    let r = ctx.vs(&["goto", page, url]);
    assert_ok(&format!("goto {url}"), &r);
    assert!(
        t.elapsed() < QUICK,
        "goto {url} took {:?}: it waited for a load",
        t.elapsed()
    );
}

/// `location.hash`, `scrollY > 0` and the marker a reload would clear.
fn state(ctx: &TestContext, page: &str) -> String {
    eval_js(
        ctx,
        page,
        "location.hash + '|' + (window.scrollY > 0) + '|' + (window.__vsMark || 'none')",
    )
}

fn fragment_gotos(intercept: bool) {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let args: &[&str] = if intercept {
            &["session-open", "--intercept"]
        } else {
            &["session-open"]
        };
        assert_ok("session-open", &ctx.vs(args));
        let url = ctx.url("/anchors.html");
        let r = ctx.vs(&["open", &url]);
        assert_ok("open", &r);
        let page = body_first(&r);
        eval_js(&ctx, &page, "window.__vsMark = 'kept'; 1");

        // A new fragment: scrolls, keeps the document.
        goto_quickly(&ctx, &page, &format!("{url}#bottom"));
        assert_eq!(
            state(&ctx, &page),
            "#bottom|true|kept",
            "intercept={intercept}"
        );

        // Another fragment, from a fragment.
        goto_quickly(&ctx, &page, &format!("{url}#top"));
        let s = state(&ctx, &page);
        assert!(s.starts_with("#top|") && s.ends_with("|kept"), "{s}");

        // The fragment the page is already at: scrolls there again, as
        // in a browser, without a reload.
        goto_quickly(&ctx, &page, &format!("{url}#middle"));
        eval_js(&ctx, &page, "window.scrollTo(0, 0); 1");
        goto_quickly(&ctx, &page, &format!("{url}#middle"));
        assert_eq!(
            state(&ctx, &page),
            "#middle|true|kept",
            "intercept={intercept}"
        );

        // The same URL without a fragment reloads. A real load, so no
        // time limit: the cleared marker shows it reloaded.
        eval_js(&ctx, &page, "window.__vsMark = 'kept'; 1");
        assert_ok("goto reload", &ctx.vs(&["goto", &page, &url]));
        assert_eq!(state(&ctx, &page), "|false|none", "intercept={intercept}");

        // And so does the same URL again.
        eval_js(&ctx, &page, "window.__vsMark = 'kept'; 1");
        assert_ok("goto reload again", &ctx.vs(&["goto", &page, &url]));
        assert_eq!(state(&ctx, &page), "|false|none", "intercept={intercept}");
    }
}

#[test]
fn cell_goto_fragment_scrolls_in_place() {
    fragment_gotos(false);
}

#[test]
fn cell_goto_fragment_scrolls_in_place_intercepted() {
    fragment_gotos(true);
}

// open with a fragment loads the document and scrolls to the target.
#[test]
fn cell_open_with_fragment() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        assert_ok("session-open", &ctx.vs(&["session-open"]));
        let url = format!("{}#bottom", ctx.url("/anchors.html"));
        let t = Instant::now();
        let r = ctx.vs(&["open", &url]);
        assert_ok("open", &r);
        assert!(t.elapsed() < QUICK, "open {url} took {:?}", t.elapsed());
        let page = body_first(&r);
        assert_eq!(state(&ctx, &page), "#bottom|true|none");
    }
}

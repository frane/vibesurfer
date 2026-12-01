//! `vs emulate`: context options as session options. The page sees the
//! user agent, locale and time zone from its first script on; the proxy
//! sends the headers itself and fails requests while offline.

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

use super::harness::{purl, sv};

/// The value of `expr` in the page (awaited when it is a promise).
fn eval(ctx: &TestContext, s: &str, page: &str, expr: &str) -> String {
    let r = sv(ctx, s, &["engine", page, expr]);
    assert_ok(expr, &r);
    let json = r
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("result="))
        .unwrap_or_else(|| panic!("no result for {expr}: {}", r.stdout));
    let reply: serde_json::Value = serde_json::from_str(json).expect("a JSON reply");
    match &reply["v"] {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// `isMobile`: a page without a viewport tag is laid out 980 px wide and
/// zoomed to the screen; `width=device-width` lays it out at the screen.
#[test]
fn cell_emulate_is_mobile_follows_the_viewport_tag() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open --intercept", &r);
        let s = body_first(&r);
        assert_ok(
            "mobile",
            &sv(&ctx, &s, &["emulate", r#"{"isMobile":true}"#]),
        );
        let r = sv(&ctx, &s, &["open", &purl(&ctx, "/echo-headers")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        assert_ok("viewport", &sv(&ctx, &s, &["viewport", &page, "390x664"]));
        assert_ok(
            "reload",
            &sv(&ctx, &s, &["goto", &page, &purl(&ctx, "/echo-headers")]),
        );
        assert_eq!(eval(&ctx, &s, &page, "window.innerWidth"), "980");
        let tagged = "data:text/html,<meta name=viewport content=width=device-width><p>m</p>";
        assert_ok("tagged", &sv(&ctx, &s, &["goto", &page, tagged]));
        assert_eq!(eval(&ctx, &s, &page, "window.innerWidth"), "390");
    }
}

/// Media features reach a stylesheet from another origin, whose rules
/// the page cannot read: the daemon adopts a readable copy.
#[test]
fn cell_emulate_media_reaches_a_cross_origin_sheet() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open --intercept", &r);
        let s = body_first(&r);
        let r = sv(&ctx, &s, &["open", &ctx.url("/media-sheet.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let bg = "getComputedStyle(document.body).backgroundColor";
        let wait_for = |want: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let got = eval(&ctx, &s, &page, bg);
                if got == want || std::time::Instant::now() > deadline {
                    return got;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        };
        assert_eq!(wait_for("rgb(255, 255, 255)"), "rgb(255, 255, 255)");
        assert_ok(
            "dark",
            &sv(
                &ctx,
                &s,
                &["emulate", r#"{"colorScheme":"dark"}"#, "--page", &page],
            ),
        );
        assert_eq!(wait_for("rgb(0, 0, 0)"), "rgb(0, 0, 0)");
    }
}

#[test]
fn cell_emulate_sets_page_and_request_options() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open --intercept", &r);
        let s = body_first(&r);
        let r = sv(
            &ctx,
            &s,
            &[
                "emulate",
                r#"{"userAgent":"LabAgent/1.0","locale":"de-DE","timezoneId":"Asia/Tokyo","extraHTTPHeaders":{"X-Lab":"ctx"}}"#,
            ],
        );
        assert_ok("emulate", &r);
        let r = sv(&ctx, &s, &["open", &purl(&ctx, "/echo-headers")]);
        assert_ok("open", &r);
        let page = body_first(&r);

        // The page side, from the first document on.
        assert_eq!(eval(&ctx, &s, &page, "navigator.userAgent"), "LabAgent/1.0");
        assert_eq!(eval(&ctx, &s, &page, "navigator.language"), "de-DE");
        assert_eq!(
            eval(&ctx, &s, &page, "(1234.5).toLocaleString()"),
            "1.234,5"
        );
        assert_eq!(
            eval(
                &ctx,
                &s,
                &page,
                "String(new Date(Date.UTC(2024, 0, 1)).getHours())"
            ),
            "9"
        );
        // The request side: the document's own request carried the headers.
        let text = eval(&ctx, &s, &page, "document.body.innerText").to_ascii_lowercase();
        assert!(text.contains("user-agent: labagent/1.0"), "{text}");
        assert!(text.contains("accept-language: de-de"), "{text}");
        assert!(text.contains("x-lab: ctx"), "{text}");

        // Media features, for the session, then over it for one page.
        let dark = "String(matchMedia('(prefers-color-scheme: dark)').matches)";
        assert_ok(
            "dark",
            &sv(&ctx, &s, &["emulate", r#"{"colorScheme":"dark"}"#]),
        );
        assert_eq!(eval(&ctx, &s, &page, dark), "true");
        assert_ok(
            "page light",
            &sv(
                &ctx,
                &s,
                &["emulate", r#"{"colorScheme":"light"}"#, "--page", &page],
            ),
        );
        assert_eq!(eval(&ctx, &s, &page, dark), "false");
        let r = sv(
            &ctx,
            &s,
            &["emulate", r#"{"offline":true}"#, "--page", &page],
        );
        assert!(
            r.stdout.contains("BAD_REQUEST"),
            "--page takes media only: {}",
            r.stdout
        );

        // Fixed options wait for the next context.
        let r = sv(&ctx, &s, &["emulate", r#"{"locale":"fr-FR"}"#]);
        assert!(
            r.stdout.contains("BAD_REQUEST"),
            "locale after the first page: {}",
            r.stdout
        );

        // Offline: navigator.onLine and a failing fetch, then back.
        let r = sv(&ctx, &s, &["emulate", r#"{"offline":true}"#]);
        assert_ok("offline", &r);
        assert_eq!(eval(&ctx, &s, &page, "String(navigator.onLine)"), "false");
        let probe = "new Promise(r => fetch('/echo-headers?' + Math.random(), { cache: 'no-store' }).then(() => r('ok'), () => r('failed')))";
        // Same origin: the fetch rejects (no response head reaches it).
        assert_eq!(eval(&ctx, &s, &page, probe), "failed");
        let r = sv(
            &ctx,
            &s,
            &["goto", &page, &purl(&ctx, "/echo-headers?offline")],
        );
        assert!(
            !r.stdout.starts_with('@'),
            "an offline navigation fails: {}",
            r.stdout
        );
        let r = sv(&ctx, &s, &["emulate", r#"{"offline":false}"#]);
        assert_ok("online", &r);
        // The failed navigation may have left an error page (WebView2):
        // back to the fixture before fetching from its origin.
        assert_ok(
            "reload online",
            &sv(&ctx, &s, &["goto", &page, &purl(&ctx, "/echo-headers")]),
        );
        assert_eq!(eval(&ctx, &s, &page, "String(navigator.onLine)"), "true");
        assert_eq!(eval(&ctx, &s, &page, probe), "ok");
    }
}

/// Without the proxy the page side still applies; options that live on
/// the request side alone are refused.
#[test]
fn cell_emulate_without_the_proxy_is_page_side() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--isolated"]);
        assert_ok("session-open --isolated", &r);
        let s = body_first(&r);
        assert_ok(
            "page side",
            &sv(
                &ctx,
                &s,
                &["emulate", r#"{"userAgent":"Lab/2","offline":true}"#],
            ),
        );
        let r = sv(
            &ctx,
            &s,
            &["emulate", r#"{"extraHTTPHeaders":{"x-a":"1"}}"#],
        );
        assert!(
            r.stdout.contains("BAD_REQUEST") && r.stdout.contains("--intercept"),
            "headers refused: {}",
            r.stdout
        );
        let r = sv(&ctx, &s, &["open", "data:text/html,<p>x</p>"]);
        assert_ok("open", &r);
        let page = body_first(&r);
        assert_eq!(eval(&ctx, &s, &page, "navigator.userAgent"), "Lab/2");
        assert_eq!(eval(&ctx, &s, &page, "navigator.onLine"), "false");
    }
}

/// `click-at --css` takes CSS px of a zoomed mobile page: a button at
/// x = 900 of a 980 px layout is hit on a 390 px screen.
#[test]
fn cell_click_at_css_scales_by_the_mobile_zoom() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open --intercept", &r);
        let s = body_first(&r);
        assert_ok(
            "mobile",
            &sv(&ctx, &s, &["emulate", r#"{"isMobile":true}"#]),
        );
        let r = sv(&ctx, &s, &["open", "about:blank"]);
        assert_ok("open", &r);
        let page = body_first(&r);
        assert_ok("viewport", &sv(&ctx, &s, &["viewport", &page, "390x664"]));
        let html = "data:text/html,<body style=margin:0><button style=position:absolute;left:880px;top:0;width:60px;height:40px onclick=document.title='hit'>b</button>";
        assert_ok("goto", &sv(&ctx, &s, &["goto", &page, html]));
        assert_eq!(eval(&ctx, &s, &page, "window.innerWidth"), "980");
        let r = sv(&ctx, &s, &["view", &page, "--full"]);
        let token = crate::support::token_of(&r);
        let r = sv(
            &ctx,
            &s,
            &[
                "click-at",
                &page,
                "905",
                "20",
                "--css",
                "-M",
                "robotic",
                &format!("--token={token}"),
            ],
        );
        assert_ok("click-at --css", &r);
        assert_eq!(eval(&ctx, &s, &page, "document.title"), "hit");
    }
}

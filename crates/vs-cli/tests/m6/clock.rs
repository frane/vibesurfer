//! `vs clock`: fake time in the page, kept across a navigation.

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

fn eval(ctx: &TestContext, page: &str, session: &str, expr: &str) -> String {
    let r = ctx.vs(&["engine", page, expr, session]);
    assert_ok(expr, &r);
    let json = r
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("result="))
        .unwrap_or_else(|| panic!("{}", r.stdout));
    let reply: serde_json::Value = serde_json::from_str(json).expect("JSON");
    match &reply["v"] {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

#[test]
fn cell_clock_drives_date_and_timers() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open"]);
        assert_ok("session-open", &r);
        let s = format!("--session={}", body_first(&r));
        // 2024-02-02T08:00:00Z
        assert_ok(
            "install",
            &ctx.vs(&["clock", r#"{"kind":"install","time":1706860800000}"#, &s]),
        );
        let r = ctx.vs(&["open", &ctx.url("/static.html"), &s]);
        assert_ok("open", &r);
        let page = body_first(&r);
        assert!(eval(&ctx, &page, &s, "new Date().toISOString()").starts_with("2024-02-02T08:00:0"));
        let _ = eval(
            &ctx,
            &page,
            &s,
            "(window.fired = 0, setTimeout(() => { window.fired = 1; }, 5000), 0)",
        );
        assert_ok(
            "runFor",
            &ctx.vs(&["clock", r#"{"kind":"runFor","ms":5100}"#, &s]),
        );
        assert_eq!(eval(&ctx, &page, &s, "window.fired"), "1");
        assert_ok(
            "fastForward",
            &ctx.vs(&["clock", r#"{"kind":"fastForward","ms":3600000}"#, &s]),
        );
        assert!(eval(&ctx, &page, &s, "new Date().toISOString()").starts_with("2024-02-02T09:00:"));
        let r = ctx.vs(&["clock", r#"{"kind":"sideways"}"#, &s]);
        assert!(r.stdout.contains("BAD_REQUEST"), "{}", r.stdout);
    }
}

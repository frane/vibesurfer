//! `vs request`: HTTP from the daemon. `POST /login` sets a cookie and
//! redirects to `/dashboard`, which answers 401 without that cookie, so
//! one exchange shows redirects and the jar together.

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

fn status_of(stdout: &str) -> String {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("res 0 "))
        .and_then(|l| l.split(' ').next())
        .unwrap_or_else(|| panic!("no res line: {stdout}"))
        .to_string()
}

#[test]
fn cell_request_follows_redirects_with_a_jar() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open"]);
        assert_ok("session-open", &r);
        let s = body_first(&r);
        let session = format!("--session={s}");
        let login = format!(r#"{{"method":"POST","url":"{}"}}"#, ctx.url("/login"));

        // No jar: the cookie is not kept, the dashboard refuses.
        let r = ctx.vs(&["request", "fetch", &login, &session]);
        assert_ok("no jar", &r);
        assert_eq!(status_of(&r.stdout), "401", "{}", r.stdout);

        // A named jar keeps it across the redirect and after.
        let r = ctx.vs(&["request", "fetch", &login, "--jar", "j", &session]);
        assert_ok("named jar", &r);
        assert_eq!(status_of(&r.stdout), "200", "{}", r.stdout);
        assert!(
            r.stdout.contains(&format!(" {} ", ctx.url("/dashboard"))),
            "{}",
            r.stdout
        );
        let r = ctx.vs(&["request", "jar", "j", "list"]);
        assert_ok("jar list", &r);
        assert!(r.stdout.contains("session_id"), "{}", r.stdout);
        assert_ok("jar drop", &ctx.vs(&["request", "jar", "j", "drop"]));

        // The session's jar: the page sends what the request got.
        let r = ctx.vs(&["open", &ctx.url("/echo-headers"), &session]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let r = ctx.vs(&["request", "fetch", &login, "--page", &page, &session]);
        assert_ok("page jar", &r);
        assert_eq!(status_of(&r.stdout), "200", "{}", r.stdout);
        assert_ok(
            "reload",
            &ctx.vs(&["goto", &page, &ctx.url("/echo-headers"), &session]),
        );
        let r = ctx.vs(&["engine", &page, "document.body.innerText", &session]);
        assert_ok("page text", &r);
        assert!(
            r.stdout.contains("session_id="),
            "the page sent the cookie: {}",
            r.stdout
        );
    }
}

/// Past `maxRedirects` the request fails, as in Playwright; 0 returns
/// the first response.
#[test]
fn cell_request_redirect_limit() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open"]);
        assert_ok("session-open", &r);
        let session = format!("--session={}", body_first(&r));
        let chain = |max: u32| {
            format!(
                r#"{{"url":"{}","maxRedirects":{max}}}"#,
                ctx.url("/redirect-chain/3")
            )
        };
        let r = ctx.vs(&["request", "fetch", &chain(2), &session]);
        assert!(
            r.stdout.contains("Max redirect count exceeded"),
            "{}",
            r.stdout
        );
        let r = ctx.vs(&["request", "fetch", &chain(3), &session]);
        assert_ok("within the limit", &r);
        assert_eq!(status_of(&r.stdout), "200", "{}", r.stdout);
        let r = ctx.vs(&["request", "fetch", &chain(0), &session]);
        assert_ok("no redirects", &r);
        assert_eq!(status_of(&r.stdout), "302", "{}", r.stdout);
    }
}

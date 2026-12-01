//! `vs aria`: a subtree as template text, and a template matched against it.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;

use crate::helpers::open_fixture;
use crate::support::{assert_ok, each_available_backend, TestContext};

fn field<'a>(stdout: &'a str, key: &str) -> &'a str {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no {key}: {stdout}"))
}

#[test]
fn cell_aria_renders_and_matches() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let (s, page, _t) = open_fixture(&ctx, "/aria.html");
        let session = format!("--session={s}");
        let template = "- button \"Pay\"\n- navigation \"Main\":\n  - link \"Home\"";

        let expect = format!("--expect={template}");
        let r = ctx.vs(&["aria", &page, &expect, &session]);
        assert_ok("page", &r);
        assert_eq!(field(&r.stdout, "match"), "1", "{}", r.stdout);
        let text = String::from_utf8(B64.decode(field(&r.stdout, "text")).unwrap()).unwrap();
        assert!(
            text.contains("- navigation \"Main\":\n  - link \"Home\""),
            "{text}"
        );

        // Scoped to the navigation: the button is outside it.
        let nav =
            r#"{"steps":[{"q":{"k":"css","sel":"nav"},"f":[],"i":null}],"op":"refs","args":{}}"#;
        let r = ctx.vs(&[
            "aria",
            &page,
            "--locate",
            nav,
            "--expect=- button \"Pay\"",
            &session,
        ]);
        assert_ok("scoped", &r);
        assert_eq!(field(&r.stdout, "match"), "0", "{}", r.stdout);
        let r = ctx.vs(&[
            "aria",
            &page,
            "--locate",
            nav,
            "--expect=- link /home/i",
            &session,
        ]);
        assert_eq!(field(&r.stdout, "match"), "1", "{}", r.stdout);

        let r = ctx.vs(&["aria", &page, "--expect=button", &session]);
        assert!(r.stdout.contains("BAD_REQUEST"), "{}", r.stdout);
    }
}

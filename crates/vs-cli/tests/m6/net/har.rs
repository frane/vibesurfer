//! `vs net har`: record a session's exchanges, then answer from the file.

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

use super::harness::{purl, sv};

#[test]
fn cell_har_records_and_replays() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open --intercept", &r);
        let s = body_first(&r);
        let dir = std::env::temp_dir().join(format!("vs-har-cell-{}", std::process::id()));
        let file = dir.join("echo.har");
        let file_s = file.to_string_lossy().to_string();
        assert_ok(
            "record",
            &sv(
                &ctx,
                &s,
                &[
                    "net",
                    "har",
                    "record",
                    &file_s,
                    "--url-filter",
                    "**/echo-headers",
                ],
            ),
        );
        let r = sv(&ctx, &s, &["open", &purl(&ctx, "/echo-headers")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let r = sv(&ctx, &s, &["net", "har", "stop"]);
        assert_ok("stop", &r);
        let mut har: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).expect("the HAR")).expect("JSON");
        let entries = har["log"]["entries"].as_array().expect("entries").clone();
        assert_eq!(entries.len(), 1, "only the filtered URL: {entries:?}");
        let text = entries[0]["response"]["content"]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.to_ascii_lowercase().contains("user-agent:"), "{text}");

        // Change the body and answer the page from the file.
        har["log"]["entries"][0]["response"]["content"]["text"] = "from the har".into();
        std::fs::write(&file, har.to_string()).unwrap();
        assert_ok("replay", &sv(&ctx, &s, &["net", "har", "replay", &file_s]));
        assert_ok(
            "goto",
            &sv(&ctx, &s, &["goto", &page, &purl(&ctx, "/echo-headers")]),
        );
        let r = sv(&ctx, &s, &["engine", &page, "document.body.innerText"]);
        assert!(r.stdout.contains("from the har"), "{}", r.stdout);
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! Page events: an `--events` session's pages carry the page shims, and
//! what they queue reaches `vs net poll` as `ev <page> <base64 JSON>`.

use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::Value;

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

use super::harness::{purl, sv};

#[test]
fn cell_page_events_reach_the_session_stream() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept", "--events"]);
        assert_ok("session-open --intercept --events", &r);
        let s = body_first(&r);
        let r = sv(&ctx, &s, &["open", &purl(&ctx, "/events.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        // The page shims queue the events; the daemon's pump puts them on the stream.
        let mut events: Vec<Value> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !events.iter().any(|e| e["t"] == "pageerror") {
            let r = sv(&ctx, &s, &["net", "poll", "--wait-ms", "1000"]);
            assert_ok("net poll", &r);
            for line in r.stdout.lines() {
                let mut parts = line.split(' ');
                if parts.next() != Some("ev") {
                    continue;
                }
                assert_eq!(
                    parts.next(),
                    Some(page.as_str()),
                    "the event names its page: {line}"
                );
                let json = B64
                    .decode(parts.next().unwrap_or_default())
                    .expect("base64");
                let batch: Vec<Value> = serde_json::from_slice(&json).expect("a JSON array");
                events.extend(batch);
            }
        }
        let console = events
            .iter()
            .find(|e| e["t"] == "console")
            .unwrap_or_else(|| panic!("a console event: {events:?}"));
        assert_eq!(console["type"], "warning");
        assert_eq!(console["text"], "hello 42");
        assert!(
            events.iter().any(|e| e["t"] == "load"),
            "the load event: {events:?}"
        );
        let error = events
            .iter()
            .find(|e| e["t"] == "pageerror")
            .unwrap_or_else(|| panic!("the page error: {events:?}"));
        assert_eq!(error["message"], "boom");
    }
}

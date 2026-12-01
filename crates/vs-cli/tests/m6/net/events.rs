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
    page_events(&["--intercept"]);
}

/// A session without the proxy gets a stream of its own.
#[test]
fn cell_page_events_without_the_proxy() {
    page_events(&[]);
}

fn page_events(open_flags: &[&str]) {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let mut args = vec!["session-open", "--events"];
        args.extend_from_slice(open_flags);
        let r = ctx.vs(&args);
        assert_ok("session-open --events", &r);
        let s = body_first(&r);
        // The fixture's `.localhost` name resolves through the proxy;
        // without it, the loopback address.
        let url = if open_flags.contains(&"--intercept") {
            purl(&ctx, "/events.html")
        } else {
            ctx.url("/events.html")
        };
        let r = sv(&ctx, &s, &["open", &url]);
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

/// A file the page saves reaches the stream as
/// `download <page> <id> <name> <size> <mime> <url>` (base64 text fields),
/// so a client learns of it without polling the capture list.
#[test]
fn cell_page_downloads_reach_the_session_stream() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept", "--events"]);
        assert_ok("session-open --intercept --events", &r);
        let s = body_first(&r);
        let r = sv(&ctx, &s, &["open", &purl(&ctx, "/download.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let r = sv(
            &ctx,
            &s,
            &[
                "inspect",
                &page,
                "eval",
                "document.getElementById('save-blob').click()",
            ],
        );
        assert_ok("click save", &r);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut line = None;
        while Instant::now() < deadline && line.is_none() {
            let r = sv(&ctx, &s, &["net", "poll", "--wait-ms", "1000"]);
            assert_ok("net poll", &r);
            line = r
                .stdout
                .lines()
                .find(|l| l.starts_with("download "))
                .map(str::to_string);
        }
        let line = line.expect("a download line on the stream");
        let parts: Vec<&str> = line.split(' ').collect();
        let text =
            |i: usize| String::from_utf8(B64.decode(parts[i]).expect("base64")).expect("utf-8");
        assert_eq!(parts[1], page, "the line names its page: {line}");
        assert_eq!(text(3), "saved-from-page.txt");
        assert_eq!(parts[4], "20", "the size: {line}");
        assert!(text(5).starts_with("text/plain"), "the mime: {line}");
    }
}

/// `vs events sync <token>` queues `sync <token>` after every event the
/// session's pages had raised: a client that reads the marker has them all.
#[test]
fn cell_events_sync_follows_the_events_before_it() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--events"]);
        assert_ok("session-open --events", &r);
        let s = body_first(&r);
        let r = sv(&ctx, &s, &["open", &ctx.url("/events.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let r = sv(
            &ctx,
            &s,
            &["inspect", &page, "eval", "console.log('marker 7')"],
        );
        assert_ok("log", &r);
        let r = sv(&ctx, &s, &["events", "sync", "t1"]);
        assert_ok("events sync", &r);
        let r = sv(&ctx, &s, &["net", "poll", "--wait-ms", "0"]);
        assert_ok("net poll", &r);
        let lines: Vec<&str> = r.stdout.lines().collect();
        let sync = lines
            .iter()
            .position(|l| *l == "sync t1")
            .unwrap_or_else(|| panic!("the sync line: {lines:?}"));
        let logged = lines[..sync].iter().any(|l| {
            l.strip_prefix("ev ")
                .and_then(|rest| rest.split(' ').nth(1))
                .and_then(|b| B64.decode(b).ok())
                .is_some_and(|j| String::from_utf8_lossy(&j).contains("marker 7"))
        });
        assert!(
            logged,
            "the console event comes before the marker: {lines:?}"
        );
    }
}

//! `vs trace`: a session's actions, screenshots and network as a Playwright trace zip.

use std::io::Read;

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

/// The entries of a zip (stored or deflated), as the trace viewer reads them.
fn unzip(buf: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16le = |at: usize| usize::from(u16::from_le_bytes([buf[at], buf[at + 1]]));
    let u32le =
        |at: usize| u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
    let mut eocd = buf.len() - 22;
    while u32le(eocd) != 0x0605_4b50 {
        eocd -= 1;
    }
    let mut p = u32le(eocd + 16);
    let mut out = Vec::new();
    for _ in 0..u16le(eocd + 10) {
        let (method, size, n, x, c, local) = (
            u16le(p + 10),
            u32le(p + 20),
            u16le(p + 28),
            u16le(p + 30),
            u16le(p + 32),
            u32le(p + 42),
        );
        let name = String::from_utf8_lossy(&buf[p + 46..p + 46 + n]).into_owned();
        let start = local + 30 + u16le(local + 26) + u16le(local + 28);
        let data = &buf[start..start + size];
        let mut bytes = Vec::new();
        if method == 8 {
            flate2::read::DeflateDecoder::new(data)
                .read_to_end(&mut bytes)
                .unwrap();
        } else {
            bytes = data.to_vec();
        }
        out.push((name, bytes));
        p += 46 + n + x + c;
    }
    out
}

#[test]
fn cell_trace_records_actions_screenshots_and_network() {
    for _ in each_available_backend() {
        let ctx = TestContext::start();
        let r = ctx.vs(&["session-open", "--intercept"]);
        assert_ok("session-open", &r);
        let s = format!("--session={}", body_first(&r));
        assert_ok("start", &ctx.vs(&["trace", "start", "--screenshots", &s]));
        let r = ctx.vs(&[
            "open",
            &ctx.url("/locate.html")
                .replace("//127.0.0.1:", "//vs.localhost:"),
            &s,
        ]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let click = r##"{"steps":[{"q":{"k":"css","sel":"#count"},"f":[],"i":null}],"op":"clickPoint","args":{},"wait":true,"click":{}}"##;
        assert_ok("click", &ctx.vs(&["locate", &page, click, &s]));
        let file = std::env::temp_dir().join(format!("vs-trace-{}.zip", std::process::id()));
        assert_ok(
            "stop",
            &ctx.vs(&["trace", "stop", &file.to_string_lossy(), &s]),
        );
        let files = unzip(&std::fs::read(&file).expect("the trace"));
        let get = |n: &str| {
            files
                .iter()
                .find(|(name, _)| name == n)
                .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        };
        let events: Vec<serde_json::Value> = get("trace.trace")
            .lines()
            .map(|l| serde_json::from_str(l).expect("JSON line"))
            .collect();
        assert_eq!(events[0]["type"], "context-options");
        assert!(
            events
                .iter()
                .any(|e| e["type"] == "before" && e["method"] == "click"),
            "{events:?}"
        );
        assert!(events.iter().any(|e| e["type"] == "screencast-frame"));
        assert!(files.iter().any(|(n, _)| n.starts_with("resources/")));
        assert!(
            get("trace.network").contains("/locate.html"),
            "{}",
            get("trace.network")
        );
        let _ = std::fs::remove_file(file);
    }
}

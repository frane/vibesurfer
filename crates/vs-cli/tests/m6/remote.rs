//! `vs serve --http` against the real engine: the token, the render
//! door, the egress policy, and the CLI pointed at the daemon with
//! `VS_REMOTE`. The fixture server is on loopback, which remote sessions
//! may not reach, so the daemon is told to allow exactly 127.0.0.1;
//! 127.0.0.2 stays refused and stands in for the private networks.

use std::process::Command;
use std::time::Duration;

use crate::support::{each_available_backend, TestContext};

const TOKEN: &str = "m6-remote-token-0123456789abcdef0123456789";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}

/// Wait for `/health` to answer; the socket is up before HTTP may be.
fn wait_health(base: &str) {
    let a = agent();
    for _ in 0..100 {
        if let Ok(r) = a.get(&format!("{base}/health")).call() {
            if r.status() == 200 {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("/health never answered at {base}");
}

fn post_json(base: &str, path: &str, body: &serde_json::Value) -> (u16, serde_json::Value) {
    let mut r = agent()
        .post(&format!("{base}{path}"))
        .header("Authorization", &format!("Bearer {TOKEN}"))
        .send(body.to_string().as_bytes())
        .expect("request");
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

/// The first body line of a wire reply (after warnings and envelope).
fn first_body(out: &str) -> String {
    out.lines()
        .find(|l| !l.starts_with('@') && !l.starts_with('?') && !l.is_empty())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// `vs` as a remote client: `VS_REMOTE` and the token, its own home.
fn remote_vs(base: &str, home: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_vs"))
        .arg(format!("--home={}", home.display()))
        .args(args)
        .env("VS_REMOTE", base)
        .env("VS_TOKEN", TOKEN)
        .env("VS_CALLER", "m6-remote")
        .output()
        .expect("run vs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn cell_remote_doors_egress_and_cli() {
    for _ in each_available_backend() {
        let port = free_port();
        let addr = format!("127.0.0.1:{port}");
        let ctx = TestContext::start_with_env(&[
            ("VS_HTTP", &addr),
            ("VS_TOKEN", TOKEN),
            ("VS_EGRESS_ALLOW", "127.0.0.1"),
        ]);
        let base = format!("http://{addr}");
        wait_health(&base);

        // No token, no access; /health needs none.
        let r = agent().get(&format!("{base}/v1/info")).call().unwrap();
        assert_eq!(r.status(), 401);

        // A page the policy allows renders.
        let (status, v) = post_json(
            &base,
            "/v1/render",
            &serde_json::json!({ "url": ctx.url("/static.html"), "want": ["text", "png"] }),
        );
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["status"], 200, "{v}");
        assert!(v["png"].as_str().is_some_and(|p| p.len() > 100), "{v}");

        // Loopback beyond the exception is refused, and said so.
        let blocked = ctx.url("/static.html").replace("127.0.0.1", "127.0.0.2");
        let (_, v) = post_json(
            &base,
            "/v1/render",
            &serde_json::json!({ "url": blocked, "want": ["text"] }),
        );
        let warned = v["warnings"]
            .as_array()
            .is_some_and(|w| w.iter().any(|w| w["code"] == "egress_blocked"));
        assert!(warned, "no egress_blocked warning: {v}");

        // Metadata, from inside an allowed page.
        let page = format!(
            "data:text/html,<img src='http://169.254.169.254/latest/meta-data/'><script>fetch('http://127.0.0.2:{port}/').catch(()=>0)</script>"
        );
        let (_, v) = post_json(
            &base,
            "/v1/render",
            &serde_json::json!({ "url": page, "wait": "idle", "want": [] }),
        );
        let classes: Vec<&str> = v["warnings"]
            .as_array()
            .map(|w| w.iter().filter_map(|w| w["args"][0].as_str()).collect())
            .unwrap_or_default();
        // On macOS the engine itself blocks link-local literals (see
        // the egress rules in the WebKit backend), so the proxy never
        // sees the metadata request there.
        if !cfg!(target_os = "macos") {
            assert!(classes.contains(&"metadata"), "{v}");
        }
        assert!(classes.contains(&"loopback"), "{v}");

        // The CLI through VS_REMOTE: same commands, local paths.
        let home = tempfile::tempdir().unwrap();
        let (code, out) = remote_vs(&base, home.path(), &["open", &ctx.url("/static.html")]);
        assert!(code == 0 || code == 2, "remote open: {out}");
        let page = first_body(&out);
        assert!(page.starts_with("p_"), "remote open: {out}");
        let (code, out) = remote_vs(&base, home.path(), &["capture", &page]);
        assert!(code == 0 || code == 2, "remote capture: {out}");
        let path = first_body(&out);
        assert!(
            std::path::Path::new(&path).starts_with(home.path()),
            "capture not local: {path}"
        );
        assert!(
            std::fs::metadata(&path).is_ok_and(|m| m.len() > 100),
            "{path}"
        );
        // No local daemon was started for it.
        assert!(!home.path().join("daemon.sock").exists());
        // Nor can a remote caller name a local file.
        let (_, out) = remote_vs(&base, home.path(), &["goto", &page, "file:///etc/passwd"]);
        assert!(out.starts_with("! POLICY_DENY"), "file URL: {out}");
    }
}

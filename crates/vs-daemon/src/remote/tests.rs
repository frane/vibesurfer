use std::sync::Arc;

use vs_engine_webkit::{test_support::TestEngine, Engine, EngineRuntime};
use vs_protocol::Request;
use vs_store::Store;

use super::*;

fn daemon(limits: Limits) -> (Daemon, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("state.db")).expect("store");
    let runtime = EngineRuntime::spawn(|| Ok(Box::new(TestEngine::new()) as Box<dyn Engine>))
        .expect("engine");
    let d = Daemon::new(store, Arc::new(runtime))
        .with_captures_dir(dir.path().join("captures"))
        .with_downloads_dir(dir.path().join("downloads"))
        .with_intercept_ca_dir(dir.path().to_path_buf())
        .with_remote(RemoteConfig {
            egress: Policy::default(),
            limits,
            files_root: dir.path().join("remote"),
            debug: false,
        });
    (d, dir)
}

#[allow(clippy::needless_pass_by_value)]
fn call(d: &Daemon, who: &str, req: Request) -> String {
    d.dispatch_remote(&Caller::new(who, Delivery::Name), &req)
}

fn open_session(d: &Daemon, who: &str) -> String {
    let r = call(d, who, Request::new("vs_session_open"));
    assert!(r.starts_with('@'), "{r}");
    r.lines().nth(1).unwrap().to_string()
}

/// Every primitive the wire dispatcher knows has a remote class: a new
/// primitive cannot reach the network unclassified.
#[test]
fn every_dispatch_arm_is_classified() {
    let src = include_str!("../server/mod.rs");
    let table = &src[src.find("pub fn dispatch(").expect("dispatch fn")..];
    let mut seen = 0;
    for line in table.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("\"vs_") else {
            continue;
        };
        let Some(end) = rest.find('"') else { continue };
        if !rest[end..]
            .trim_start_matches('"')
            .trim_start()
            .starts_with("=>")
        {
            continue;
        }
        let name = format!("vs_{}", &rest[..end]);
        assert!(class(&name).is_some(), "{name} has no remote class");
        seen += 1;
    }
    assert!(seen > 50, "parsed only {seen} dispatch arms");
    assert!(class("vs_made_up").is_none());
}

#[test]
fn schemes() {
    for ok in [
        "https://a",
        "HTTP://a",
        "about:blank",
        "data:text/html,x",
        "blob:x",
    ] {
        assert!(scheme_allowed(ok), "{ok}");
    }
    for no in [
        "file:///etc/passwd",
        "javascript:1",
        "ftp://a",
        "view-source:http://a",
        "x",
    ] {
        assert!(!scheme_allowed(no), "{no}");
    }
}

#[test]
fn wrong_session_is_scrubbed() {
    let req = Request::new("vs_view").arg("p_1");
    let wire = "! WRONG_SESSION page=p_1 addressed=s_a page_session=s_b\n";
    let out = scrub(wire, &req);
    assert_eq!(out, "! NOT_FOUND page=p_1\n");
    assert!(!out.contains("s_b"));
    let warned = format!("? nav x\n{wire}");
    assert_eq!(scrub(&warned, &req), "? nav x\n! NOT_FOUND page=p_1\n");
    assert_eq!(scrub("@ 00\nbody\n", &req), "@ 00\nbody\n");
}

#[test]
fn names() {
    for ok in ["a", "shot.png", "x-1_2.har", "A.B.C"] {
        assert!(files::valid_name(ok), "{ok}");
    }
    for no in [
        "",
        ".",
        "..",
        ".hidden",
        "a/b",
        "../x",
        "a\\b",
        "a b",
        &"x".repeat(129),
    ] {
        assert!(!files::valid_name(no), "{no}");
    }
}

#[test]
fn drop_payload_names_become_session_paths() {
    let raw = B64.encode(br#"{"files":["a.txt"],"data":{"text/plain":"x"}}"#);
    let out = rewrite_drop_payload(&raw, &|n| Ok(format!("/sess/{n}"))).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&B64.decode(out).unwrap()).unwrap();
    assert_eq!(v["files"][0], "/sess/a.txt");
    assert_eq!(v["data"]["text/plain"], "x");
    let bad_raw = B64.encode(br#"{"files":[1]}"#);
    assert!(rewrite_drop_payload(&bad_raw, &|n| Ok(n.into())).is_err());
}

#[test]
fn sessions_belong_to_their_principal() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    // Bob cannot see Alice's session, under any primitive.
    let r = call(&d, "bob", Request::new("vs_log").flag_value("session", &a));
    assert!(r.starts_with("! NOT_FOUND"), "{r}");
    let r = call(&d, "bob", Request::new("vs_session_close").arg(&a));
    assert!(r.starts_with("! NOT_FOUND"), "{r}");
    // Naming one's own session in --session does not open another's.
    let b = open_session(&d, "bob");
    let r = call(
        &d,
        "bob",
        Request::new("vs_session_close")
            .arg(&a)
            .flag_value("session", &b),
    );
    assert!(r.starts_with("! NOT_FOUND"), "{r}");
    for sweep in ["all", "idle-for"] {
        let r = call(
            &d,
            "bob",
            Request::new("vs_session_close")
                .flag_value(sweep, "1s")
                .flag_value("session", &b),
        );
        assert!(r.starts_with("! POLICY_DENY"), "{sweep}: {r}");
    }
    assert!(d.owns("alice", &a), "alice's session survived");
    // A local session is not reachable remotely either.
    let local = d.session_open(None).unwrap().session_id;
    let r = call(
        &d,
        "alice",
        Request::new("vs_log").flag_value("session", &local),
    );
    assert!(r.starts_with("! NOT_FOUND"), "{r}");
    // Alice can.
    let r = call(
        &d,
        "alice",
        Request::new("vs_log").flag_value("session", &a),
    );
    assert!(r.starts_with('@'), "{r}");
    // Without a session, owned primitives are refused.
    let r = call(&d, "alice", Request::new("vs_log"));
    assert!(r.starts_with("! BAD_REQUEST"), "{r}");
}

#[test]
fn pages_of_another_principal_are_not_found() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    let b = open_session(&d, "bob");
    let r = call(
        &d,
        "alice",
        Request::new("vs_open")
            .arg("https://example.com/")
            .flag_value("session", &a),
    );
    assert!(r.starts_with('@'), "{r}");
    let page = r
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let r = call(
        &d,
        "bob",
        Request::new("vs_view").arg(&page).flag_value("session", &b),
    );
    assert!(r.starts_with("! NOT_FOUND"), "{r}");
    assert!(!r.contains(&a), "leaked alice's session id: {r}");
}

#[test]
fn remote_sessions_are_isolated_and_filtered() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    let sessions = d.inner.sessions.lock().unwrap();
    let s = sessions.get(&a).unwrap();
    assert!(s.isolated);
    assert!(s.egress.is_some());
    let net = s.net.as_ref().expect("proxy running");
    assert!(net.tunnel);
    assert!(net.port() != 0);
}

#[test]
fn refused_and_unknown_primitives() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    for p in [
        "vs_auth",
        "vs_watch",
        "vs_prompt_form",
        "vs_debug_crash",
        "vs_frame",
    ] {
        let r = call(&d, "alice", Request::new(p).flag_value("session", &a));
        assert!(r.starts_with("! POLICY_DENY remote"), "{p}: {r}");
    }
    let r = call(
        &d,
        "alice",
        Request::new("vs_nope").flag_value("session", &a),
    );
    assert!(r.starts_with("! POLICY_DENY remote vs_nope"), "{r}");
}

#[test]
fn file_urls_are_refused() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    let r = call(
        &d,
        "alice",
        Request::new("vs_open")
            .arg("file:///etc/passwd")
            .flag_value("session", &a),
    );
    assert!(r.starts_with("! POLICY_DENY remote"), "{r}");
}

#[test]
fn limits() {
    let (d, _dir) = daemon(Limits {
        sessions_per_principal: 1,
        pages_per_principal: 1,
        ..Limits::default()
    });
    let a = open_session(&d, "alice");
    let r = call(&d, "alice", Request::new("vs_session_open"));
    assert_eq!(r.trim_end(), "! POLICY_DENY limit sessions");
    // Another principal has its own budget.
    open_session(&d, "bob");
    let open = || {
        call(
            &d,
            "alice",
            Request::new("vs_open")
                .arg("https://example.com/")
                .flag_value("session", &a),
        )
    };
    assert!(open().starts_with('@'));
    assert_eq!(open().trim_end(), "! POLICY_DENY limit pages");
}

#[test]
fn path_arguments_are_names_in_the_session_dir() {
    let (d, dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    for bad_name in ["/etc/passwd", "../x.har", "sub/x.har", ".x"] {
        let r = call(
            &d,
            "alice",
            Request::new("vs_trace")
                .arg("stop")
                .arg(bad_name)
                .flag_value("session", &a),
        );
        assert!(r.starts_with("! BAD_REQUEST"), "{bad_name}: {r}");
    }
    let r = call(
        &d,
        "alice",
        Request::new("vs_download")
            .arg("p_x")
            .flag_value("dest", "/tmp/evil")
            .flag_value("session", &a),
    );
    assert!(r.starts_with("! BAD_REQUEST"), "{r}");
    assert!(dir.path().join("remote/alice").join(&a).is_dir());
    for name in ["../../etc", "/etc", "..", "a/b"] {
        let r = call(
            &d,
            "alice",
            Request::new("vs_skill")
                .arg("show")
                .arg(name)
                .flag_value("session", &a),
        );
        assert!(r.contains("a name from `vs skill list`"), "{name}: {r}");
    }
}

#[test]
fn files_round_trip_and_quota() {
    let (d, _dir) = daemon(Limits {
        file_quota: 10,
        ..Limits::default()
    });
    let a = open_session(&d, "alice");
    let alice = Caller::new("alice", Delivery::Name);
    let bob = Caller::new("bob", Delivery::Name);
    d.remote_file_put(&alice, &a, "x.txt", b"hello").unwrap();
    assert_eq!(d.remote_file_get(&alice, &a, "x.txt").unwrap(), b"hello");
    assert!(matches!(
        d.remote_file_get(&bob, &a, "x.txt"),
        Err(FileError::NotFound)
    ));
    assert!(matches!(
        d.remote_file_put(&alice, &a, "y.txt", b"0123456789"),
        Err(FileError::Quota)
    ));
    // Replacing a file counts only the difference.
    d.remote_file_put(&alice, &a, "x.txt", b"0123456789")
        .unwrap();
    assert!(matches!(
        d.remote_file_put(&alice, &a, "../x", b"1"),
        Err(FileError::BadName(_))
    ));
    assert_eq!(
        d.remote_file_list(&alice, &a).unwrap(),
        vec![("x.txt".into(), 10)]
    );
    // Closing the session removes its files.
    let r = call(&d, "alice", Request::new("vs_session_close").arg(&a));
    assert!(r.starts_with('@'), "{r}");
    assert!(matches!(
        d.remote_file_get(&alice, &a, "x.txt"),
        Err(FileError::NotFound)
    ));
}

#[test]
fn captures_are_delivered_from_the_session_dir() {
    let (d, _dir) = daemon(Limits::default());
    let a = open_session(&d, "alice");
    let r = call(
        &d,
        "alice",
        Request::new("vs_open")
            .arg("https://example.com/")
            .flag_value("session", &a),
    );
    let page = r
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let r = call(
        &d,
        "alice",
        Request::new("vs_capture")
            .arg(&page)
            .flag_value("session", &a),
    );
    assert!(r.starts_with('@'), "{r}");
    let name = r.lines().nth(1).unwrap();
    assert!(files::valid_name(name), "not a bare name: {name}");
    let alice = Caller::new("alice", Delivery::Name);
    assert!(!d.remote_file_get(&alice, &a, name).unwrap().is_empty());
}

#[test]
fn concurrency_limit_releases() {
    let (d, _dir) = daemon(Limits {
        concurrent_per_principal: 1,
        ..Limits::default()
    });
    // Sequential calls never hit a limit of one.
    for _ in 0..3 {
        let a = open_session(&d, "alice");
        call(&d, "alice", Request::new("vs_session_close").arg(&a));
    }
    assert!(d
        .inner
        .remote
        .as_ref()
        .unwrap()
        .inflight
        .lock()
        .unwrap()
        .is_empty());
}

//! Through the intercept proxy a page sees what it sees without it:
//! file uploads keep their bytes, a redirect keeps the URL fragment,
//! an untyped document renders. Each runs against 127.0.0.1 (the
//! macOS loopback scheme handler) and a `*.localhost` name (the proxy
//! proper).

use crate::support::{assert_ok, body_first, each_available_backend, TestContext};

use super::harness::{eval, eventually, hurl, intercept_session, open_blank, sv};

/// A multipart form with a file, posted to `/echo` by a click on a
/// named submit button, and the same body by fetch and XHR.
#[test]
fn cell_intercept_uploads_keep_their_body() {
    for (_, loopback) in each_available_backend().flat_map(|b| [(b, false), (b, true)]) {
        let ctx = TestContext::start();
        let s = intercept_session(&ctx);
        let r = sv(&ctx, &s, &["open", &hurl(&ctx, loopback, "/static.html")]);
        assert_ok("open", &r);
        let page = body_first(&r);
        let setup = "(() => { \
            const f = document.createElement('form'); \
            f.method = 'post'; f.action = '/echo'; f.enctype = 'multipart/form-data'; \
            f.innerHTML = '<input type=file name=up><input name=t value=x><button name=btn value=clicked>go</button>'; \
            document.body.appendChild(f); \
            const dt = new DataTransfer(); \
            dt.items.add(new File(['vs-upload-bytes'], 'a.txt', { type: 'text/plain' })); \
            f.querySelector('input[type=file]').files = dt.files; \
            window.__vsForm = f; window.__vsSent = []; \
            (async () => { \
              const r = await fetch('/echo', { method: 'POST', body: new FormData(f) }); \
              __vsSent.push('fetch ' + await r.text()); \
              const b = await fetch('/echo', { method: 'POST', body: new Blob(['vs-blob-bytes']) }); \
              __vsSent.push('blob ' + await b.text()); \
              const x = new XMLHttpRequest(); x.open('POST', '/echo'); \
              x.onload = () => __vsSent.push('xhr ' + x.responseText); \
              x.send(new FormData(f)); \
            })(); \
            return 1; })()";
        eval(&ctx, &s, &page, setup);
        let sent = eventually(&ctx, &s, &page, "JSON.stringify(__vsSent)", "xhr ");
        assert!(
            sent.matches("vs-upload-bytes").count() == 2 && sent.contains("vs-blob-bytes"),
            "loopback={loopback}: script bodies: {sent}"
        );

        eval(
            &ctx,
            &s,
            &page,
            "__vsForm.querySelector('button').click(), 1",
        );
        // JSON: `eval` reports one line, and the echoed body has many.
        let text = eventually(
            &ctx,
            &s,
            &page,
            "JSON.stringify(document.body.innerText)",
            "vs-upload-bytes",
        );
        assert!(
            text.contains("filename=\\\"a.txt\\\"")
                && text.contains("vs-upload-bytes")
                && text.contains("name=\\\"t\\\"")
                && text.contains("clicked"),
            "loopback={loopback}: the form's body: {text}"
        );
    }
}

/// `/redirect-static#frag` answers 302 to `/static.html`: the page
/// ends on `/static.html#frag`.
#[test]
fn cell_intercept_redirect_keeps_the_fragment() {
    for (_, loopback) in each_available_backend().flat_map(|b| [(b, false), (b, true)]) {
        let ctx = TestContext::start();
        let s = intercept_session(&ctx);
        let page = open_blank(&ctx, &s);
        let url = hurl(&ctx, loopback, "/redirect-static#frag");
        assert_ok("goto", &sv(&ctx, &s, &["goto", &page, &url]));
        let href = eventually(&ctx, &s, &page, "location.href", "/static.html");
        assert!(
            href.ends_with("/static.html#frag"),
            "loopback={loopback}: landed on {href}"
        );
    }
}

/// A document without a Content-Type renders (as text) instead of
/// turning into a download.
#[test]
fn cell_intercept_untyped_document_renders() {
    for (_, loopback) in each_available_backend().flat_map(|b| [(b, false), (b, true)]) {
        let ctx = TestContext::start();
        let s = intercept_session(&ctx);
        let page = open_blank(&ctx, &s);
        let url = hurl(&ctx, loopback, "/untyped");
        // The goto's own result does not matter: the page's is checked.
        let _ = sv(&ctx, &s, &["goto", &page, &url]);
        let text = eventually(
            &ctx,
            &s,
            &page,
            "location.pathname + ' ' + (document.body ? document.body.innerText : '')",
            "plain error page",
        );
        assert!(
            text.starts_with("/untyped") && text.contains("plain error page without a type"),
            "loopback={loopback}: page shows {text}"
        );
    }
}

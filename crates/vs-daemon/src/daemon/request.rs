//! `vs_request`: HTTP from the daemon, for test clients' API requests
//! (Playwright's `page.request`, `context.request`, `request.newContext`).
//! Redirects are followed here, and cookies come from and go back to a
//! jar: the session's own (through one of its pages, so the page and
//! the request share cookies both ways), a named in-memory jar, or none.

use vs_engine_webkit::{CookieData, CookieOp};

use super::audit::AuditCtx;
use super::Daemon;
use crate::cookie;
use crate::error::{DaemonError, Result};
use crate::net::http::Headers;
use crate::net::ProxyRequest;

/// Where a request's cookies come from and go.
pub enum Jar {
    None,
    /// The session's jar, read and written through this page.
    Page(String),
    /// A named in-memory jar (`request.newContext`).
    Named(String),
}

pub struct ApiRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    /// Redirects to follow; 0 returns the first response.
    pub max_redirects: u32,
    pub ignore_https_errors: bool,
}

pub struct ApiResponse {
    pub status: u16,
    pub reason: String,
    /// The URL that answered, after redirects.
    pub url: String,
    pub headers: Headers,
    pub body: Vec<u8>,
}

/// A named jar's operations (`vs_request jar`).
pub enum JarOp {
    List,
    Set(Vec<CookieData>),
    Clear,
    Drop,
}

impl Daemon {
    fn jar_read(&self, session_id: &str, jar: &Jar) -> Result<Vec<CookieData>> {
        match jar {
            Jar::None => Ok(Vec::new()),
            Jar::Page(page) => {
                let h = self.engine_handle_for(session_id, page)?;
                Ok(self.inner.engine.cookies(h, CookieOp::List)?)
            }
            Jar::Named(name) => Ok(self
                .inner
                .api_jars
                .lock()
                .expect("poisoned")
                .get(name)
                .cloned()
                .unwrap_or_default()),
        }
    }

    fn jar_store(&self, session_id: &str, jar: &Jar, got: Vec<CookieData>) -> Result<()> {
        if got.is_empty() {
            return Ok(());
        }
        match jar {
            Jar::None => {}
            Jar::Page(page) => {
                let h = self.engine_handle_for(session_id, page)?;
                self.inner.engine.cookies(h, CookieOp::Set(got))?;
            }
            Jar::Named(name) => {
                let mut jars = self.inner.api_jars.lock().expect("poisoned");
                let j = jars.entry(name.clone()).or_default();
                for c in got {
                    cookie::store(j, c);
                }
            }
        }
        Ok(())
    }

    /// Send `req`, following redirects, with `jar`'s cookies.
    pub fn api_request(
        &self,
        session_id: &str,
        jar: &Jar,
        req: &ApiRequest,
    ) -> Result<ApiResponse> {
        let shown = format!("{} {}", req.method, req.url);
        let ctx = AuditCtx::new("vs_request", session_id).with_args(
            shown.clone(),
            crate::tokens::args_hash("vs_request", &[shown]),
        );
        self.audit_call(ctx, |ctx| {
            self.require_session(session_id)?;
            let mitm = self.mitm()?;
            // A remote session's own requests obey its egress policy,
            // redirects included (each hop connects through it).
            let egress = self.session_egress(session_id);
            let own_cookie = req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("cookie"));
            let (mut method, mut url, mut body) =
                (req.method.clone(), req.url.clone(), req.body.clone());
            let mut given = req.headers.clone();
            let mut hops = 0;
            loop {
                let mut headers = given.clone();
                if !own_cookie {
                    if let Some(c) = cookie::header(&self.jar_read(session_id, jar)?, &url) {
                        headers.push(("Cookie".into(), c));
                    }
                }
                let out = ProxyRequest {
                    method: method.clone(),
                    url: url.clone(),
                    headers,
                    body: body.clone(),
                };
                let (status, reason, headers, got) = crate::net::fetch_direct(
                    &mitm,
                    &out,
                    req.ignore_https_errors,
                    egress.as_deref(),
                )
                .map_err(|e| DaemonError::BadRequest(format!("vs_request: {url}: {e}")))?;
                let set: Vec<CookieData> = headers
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                    .filter_map(|(_, v)| cookie::parse_set_cookie(v, &url))
                    .collect();
                self.jar_store(session_id, jar, set)?;
                let location = crate::net::http::get(&headers, "location").map(str::to_string);
                let redirect = location.is_some() && (300..400).contains(&status) && status != 304;
                // As Playwright: past the limit is an error; a limit of 0
                // returns the first response.
                if redirect && req.max_redirects > 0 && hops >= req.max_redirects {
                    return Err(DaemonError::BadRequest(
                        "vs_request: Max redirect count exceeded".into(),
                    ));
                }
                match location {
                    Some(loc) if redirect && hops < req.max_redirects => {
                        hops += 1;
                        url = cookie::join(&url, &loc);
                        // 303, and 301/302 after a POST, continue as a GET
                        // without a body or the headers that described it.
                        if status == 303
                            || ((status == 301 || status == 302)
                                && method.eq_ignore_ascii_case("POST"))
                        {
                            method = "GET".into();
                            body.clear();
                            given.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
                        }
                    }
                    _ => {
                        ctx.result_summary = Some(format!("{status} after {hops} redirects"));
                        return Ok(ApiResponse {
                            status,
                            reason,
                            url,
                            headers,
                            body: got,
                        });
                    }
                }
            }
        })
    }

    /// Read or change a named jar. Returns its cookies after the change.
    #[must_use]
    pub fn api_jar(&self, name: &str, op: JarOp) -> Vec<CookieData> {
        let mut jars = self.inner.api_jars.lock().expect("poisoned");
        match op {
            JarOp::List => {}
            JarOp::Set(list) => {
                let j = jars.entry(name.to_string()).or_default();
                for c in list {
                    cookie::store(j, c);
                }
            }
            JarOp::Clear => {
                jars.insert(name.to_string(), Vec::new());
            }
            JarOp::Drop => {
                jars.remove(name);
                return Vec::new();
            }
        }
        jars.get(name).cloned().unwrap_or_default()
    }
}

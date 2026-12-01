//! The request side of `vs_emulate`: what the proxy does to every
//! request and document of the session, so a client needs no route
//! round trip for it. Headers set here replace the browser's; offline
//! fails each request at once; JavaScript off and CSP bypass rewrite
//! the document's policy.

use base64::Engine as _;

use super::http::Headers;
use super::ProxyRequest;

/// HTTP credentials sent with each request to `origin` (every origin when unset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetEmulation {
    /// Set on every request, replacing the browser's (lowercase names).
    pub headers: Headers,
    pub credentials: Option<Credentials>,
    pub offline: bool,
    pub js_disabled: bool,
    pub bypass_csp: bool,
}

/// The error an offline request fails with.
pub const OFFLINE_ERROR: &str = "net::ERR_INTERNET_DISCONNECTED";

/// `scheme://host[:port]` of a URL, lowercase.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..end]
        .rsplit_once('@')
        .map_or(&rest[..end], |(_, h)| h);
    Some(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    ))
}

impl NetEmulation {
    /// `req` with the emulated headers and credentials.
    pub(super) fn request(&self, req: &ProxyRequest) -> Option<ProxyRequest> {
        let auth = self.credentials.as_ref().filter(|c| match &c.origin {
            Some(o) => origin_of(o).is_some_and(|o| origin_of(&req.url) == Some(o)),
            None => true,
        });
        if self.headers.is_empty() && auth.is_none() {
            return None;
        }
        let mut out = req.clone();
        let mut set = |name: &str, value: String| {
            out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
            out.headers.push((name.to_string(), value));
        };
        for (k, v) in &self.headers {
            set(k, v.clone());
        }
        if let Some(c) = auth {
            if super::http::get(&req.headers, "authorization").is_none() {
                let token = base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{}", c.username, c.password));
                set("authorization", format!("Basic {token}"));
            }
        }
        Some(out)
    }

    /// A document's response headers under the session's script policy.
    pub(super) fn document(&self, headers: &mut Headers) {
        if self.bypass_csp {
            headers.retain(|(k, _)| {
                !k.to_ascii_lowercase()
                    .starts_with("content-security-policy")
            });
        }
        if self.js_disabled {
            headers.push(("Content-Security-Policy".into(), "script-src 'none'".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(url: &str, headers: &[(&str, &str)]) -> ProxyRequest {
        ProxyRequest {
            method: "GET".into(),
            url: url.into(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            body: Vec::new(),
        }
    }

    #[test]
    fn headers_replace_the_browsers_and_credentials_follow_their_origin() {
        let e = NetEmulation {
            headers: vec![("user-agent".into(), "Lab/1".into())],
            credentials: Some(Credentials {
                username: "u".into(),
                password: "p".into(),
                origin: Some("http://h.test:81".into()),
            }),
            ..NetEmulation::default()
        };
        let out = e
            .request(&req("http://h.test:81/x", &[("User-Agent", "WebKit")]))
            .unwrap();
        assert_eq!(
            super::super::http::get(&out.headers, "user-agent"),
            Some("Lab/1")
        );
        assert_eq!(
            out.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .count(),
            1
        );
        assert_eq!(
            super::super::http::get(&out.headers, "authorization"),
            Some("Basic dTpw")
        );
        let other = e.request(&req("http://other.test/x", &[])).unwrap();
        assert_eq!(
            super::super::http::get(&other.headers, "authorization"),
            None
        );
    }

    #[test]
    fn documents_get_the_script_policy() {
        let mut h: Headers = vec![(
            "content-security-policy".into(),
            "default-src 'self'".into(),
        )];
        NetEmulation {
            bypass_csp: true,
            js_disabled: true,
            ..NetEmulation::default()
        }
        .document(&mut h);
        assert_eq!(
            h,
            vec![(
                "Content-Security-Policy".to_string(),
                "script-src 'none'".to_string()
            )]
        );
    }
}

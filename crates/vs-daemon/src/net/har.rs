//! HAR in the proxy (`vs_net_har`): record a session's exchanges to a
//! HAR file (or a `.zip` with the bodies beside it), and answer requests
//! from one. Playwright's `recordHar` and `routeFromHAR`, done where the
//! traffic is, so a client writes and parses no HAR itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use regex::Regex;
use serde_json::{json, Value};

use super::http::Headers;
use super::ProxyRequest;

/// A Playwright URL glob as a regex: `**` any text, `*` any but `/`,
/// `{a,b}` either; anything else literal.
pub(crate) fn glob(pattern: &str) -> Option<Regex> {
    let mut re = String::from("^");
    let mut chars = pattern.chars().peekable();
    let mut in_group = false;
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                re.push_str(".*");
            }
            '*' => re.push_str("[^/]*"),
            '{' => {
                in_group = true;
                re.push_str("(?:");
            }
            '}' if in_group => {
                in_group = false;
                re.push(')');
            }
            ',' if in_group => re.push('|'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push('$');
    Regex::new(&re).ok()
}

/// What a recorded entry's body becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// In the HAR: text, or base64 for binary bodies.
    Embed,
    /// A file beside the HAR in the `.zip`.
    Attach,
    Omit,
}

struct Pending {
    started: String,
    request: ProxyRequest,
    response: Option<(u16, String, Headers)>,
    body: Vec<u8>,
    done: bool,
}

/// Records one session's exchanges.
pub struct HarRecorder {
    path: PathBuf,
    content: Content,
    filter: Option<Regex>,
    pending: HashMap<u64, Pending>,
    order: Vec<u64>,
}

/// Now as `2026-12-01T10:00:00.000Z`.
fn now_iso() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

fn header_list(h: &Headers) -> Value {
    Value::Array(
        h.iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect(),
    )
}

fn textual(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("text/")
        || m.starts_with("image/svg")
        || ["json", "javascript", "xml", "x-www-form-urlencoded"]
            .iter()
            .any(|t| m.starts_with("application/") && m.contains(t))
}

impl HarRecorder {
    #[must_use]
    pub fn new(path: PathBuf, content: Option<Content>, filter: Option<Regex>) -> Self {
        let zip = path.extension().is_some_and(|e| e == "zip");
        Self {
            content: content.unwrap_or(if zip { Content::Attach } else { Content::Embed }),
            path,
            filter,
            pending: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub(super) fn request(&mut self, id: u64, req: &ProxyRequest) {
        if self.filter.as_ref().is_some_and(|f| !f.is_match(&req.url)) {
            return;
        }
        self.order.push(id);
        self.pending.insert(
            id,
            Pending {
                started: now_iso(),
                request: req.clone(),
                response: None,
                body: Vec::new(),
                done: false,
            },
        );
    }

    pub(super) fn response(&mut self, id: u64, status: u16, reason: &str, headers: &Headers) {
        if let Some(p) = self.pending.get_mut(&id) {
            p.response = Some((status, reason.to_string(), headers.clone()));
        }
    }

    pub(super) fn body(&mut self, id: u64, body: &[u8]) {
        if let Some(p) = self.pending.get_mut(&id) {
            p.body = body.to_vec();
        }
    }

    pub(super) fn finished(&mut self, id: u64) {
        if let Some(p) = self.pending.get_mut(&id) {
            p.done = true;
        }
    }

    fn entry(&self, p: &Pending, files: &mut Vec<(String, Vec<u8>)>) -> Value {
        let (status, reason, headers) =
            p.response.clone().unwrap_or((0, String::new(), Vec::new()));
        let get = |h: &Headers, k: &str| super::http::get(h, k).map(str::to_string);
        let mime = get(&headers, "content-type").unwrap_or_else(|| "x-unknown".into());
        let mut content = json!({ "size": p.body.len(), "mimeType": mime });
        match self.content {
            Content::Embed if textual(&mime) => {
                content["text"] = json!(String::from_utf8_lossy(&p.body));
            }
            Content::Embed => {
                content["text"] = json!(B64.encode(&p.body));
                content["encoding"] = json!("base64");
            }
            Content::Attach if !p.body.is_empty() => {
                let ext = mime
                    .split('/')
                    .nth(1)
                    .and_then(|s| s.split(';').next())
                    .unwrap_or("bin");
                let name = format!("{:08x}{:x}.{ext}", crc32fast::hash(&p.body), p.body.len());
                files.push((name.clone(), p.body.clone()));
                content["_file"] = json!(name);
            }
            _ => {}
        }
        let r = &p.request;
        let query: Vec<Value> = r
            .url
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or(q))
            .into_iter()
            .flat_map(|q| q.split('&'))
            .filter(|kv| !kv.is_empty())
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                json!({ "name": k, "value": v })
            })
            .collect();
        let mut request = json!({
            "method": r.method, "url": r.url, "httpVersion": "HTTP/1.1",
            "headers": header_list(&r.headers), "queryString": query, "cookies": [],
            "headersSize": -1, "bodySize": r.body.len(),
        });
        if !r.body.is_empty() {
            request["postData"] = json!({
                "mimeType": get(&r.headers, "content-type").unwrap_or_else(|| "application/octet-stream".into()),
                "text": String::from_utf8_lossy(&r.body),
            });
        }
        json!({
            "startedDateTime": p.started, "time": 0, "request": request,
            "response": {
                "status": status, "statusText": reason, "httpVersion": "HTTP/1.1",
                "headers": header_list(&headers), "cookies": [], "content": content,
                "redirectURL": get(&headers, "location").unwrap_or_default(),
                "headersSize": -1, "bodySize": p.body.len(),
            },
            "cache": {}, "timings": { "send": 0, "wait": 0, "receive": 0 },
        })
    }

    /// The entries so far, with the attached bodies they name.
    #[must_use]
    pub fn entries(&self) -> (Vec<Value>, Vec<(String, Vec<u8>)>) {
        let mut files = Vec::new();
        let entries = self
            .order
            .iter()
            .filter_map(|id| self.pending.get(id))
            .filter(|p| p.done || p.response.is_some())
            .map(|p| self.entry(p, &mut files))
            .collect();
        (entries, files)
    }

    /// Write the HAR (or the zip with it and the bodies). Returns the path.
    pub fn save(&self) -> std::io::Result<PathBuf> {
        let (entries, mut files) = self.entries();
        let har = json!({ "log": { "version": "1.2", "creator": { "name": "vibesurfer", "version": env!("CARGO_PKG_VERSION") }, "pages": [], "entries": entries } });
        let text = serde_json::to_vec_pretty(&har).map_err(std::io::Error::other)?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if self.path.extension().is_some_and(|e| e == "zip") {
            files.insert(0, ("har.har".to_string(), text));
            std::fs::write(&self.path, crate::zip::write(&files)?)?;
        } else {
            std::fs::write(&self.path, text)?;
        }
        Ok(self.path.clone())
    }
}

/// What to do with a request the HAR has no entry for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFound {
    Abort,
    Fallback,
}

/// Answers requests from a HAR file.
pub struct HarReplay {
    entries: Vec<Value>,
    files: HashMap<String, Vec<u8>>,
    filter: Option<Regex>,
    not_found: NotFound,
}

/// A replay's answer to one request.
pub(super) enum Replayed {
    Fulfill {
        status: u16,
        headers: Headers,
        body: Vec<u8>,
    },
    Abort,
}

impl HarReplay {
    pub fn load(path: &Path, filter: Option<Regex>, not_found: NotFound) -> Result<Self, String> {
        let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (har, files): (Vec<u8>, HashMap<String, Vec<u8>>) =
            if path.extension().is_some_and(|e| e == "zip") {
                let entries = crate::zip::read(&raw)
                    .ok_or_else(|| format!("{}: not a zip", path.display()))?;
                let har = entries
                    .iter()
                    .find(|(n, _)| {
                        std::path::Path::new(n)
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("har"))
                    })
                    .map(|(_, b)| b.clone())
                    .ok_or_else(|| format!("{}: no .har inside", path.display()))?;
                (har, entries.into_iter().collect())
            } else {
                (raw, HashMap::new())
            };
        let v: Value =
            serde_json::from_slice(&har).map_err(|e| format!("{}: {e}", path.display()))?;
        let entries = v
            .pointer("/log/entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(Self {
            entries,
            files,
            filter,
            not_found,
        })
    }

    /// The answer for `req`, or `None` to let it through.
    pub(super) fn answer(&self, req: &ProxyRequest) -> Option<Replayed> {
        if self.filter.as_ref().is_some_and(|f| !f.is_match(&req.url)) {
            return None;
        }
        let same: Vec<&Value> = self
            .entries
            .iter()
            .filter(|e| {
                e.pointer("/request/method").and_then(Value::as_str) == Some(req.method.as_str())
                    && e.pointer("/request/url").and_then(Value::as_str) == Some(req.url.as_str())
            })
            .collect();
        let body = String::from_utf8_lossy(&req.body);
        let pick = same
            .iter()
            .find(|e| {
                e.pointer("/request/postData/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    == body
            })
            .or(same.first());
        let Some(e) = pick else {
            return (self.not_found == NotFound::Abort).then_some(Replayed::Abort);
        };
        let c = &e["response"]["content"];
        let text = c.get("text").and_then(Value::as_str).unwrap_or("");
        let body = match (
            c.get("_file").and_then(Value::as_str),
            c.get("encoding").and_then(Value::as_str),
        ) {
            (Some(f), _) => self.files.get(f).cloned().unwrap_or_default(),
            (None, Some("base64")) => B64.decode(text).unwrap_or_default(),
            _ => text.as_bytes().to_vec(),
        };
        let headers: Headers = e["response"]["headers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| {
                Some((
                    h.get("name")?.as_str()?.to_string(),
                    h.get("value")?.as_str()?.to_string(),
                ))
            })
            .filter(|(k, _)| {
                !["content-length", "content-encoding", "transfer-encoding"]
                    .contains(&k.to_ascii_lowercase().as_str())
            })
            .collect();
        let status = e["response"]["status"]
            .as_u64()
            .and_then(|s| u16::try_from(s).ok())
            .unwrap_or(200);
        Some(Replayed::Fulfill {
            status,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, url: &str) -> ProxyRequest {
        ProxyRequest {
            method: method.into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn globs_like_playwright() {
        let g = glob("**/api/**").unwrap();
        assert!(g.is_match("http://h.test/api/items"));
        assert!(!g.is_match("http://h.test/page.html"));
        assert!(glob("**/*.{png,jpg}")
            .unwrap()
            .is_match("http://h.test/a/b.jpg"));
        assert!(!glob("http://h.test/*")
            .unwrap()
            .is_match("http://h.test/a/b"));
    }

    #[test]
    fn records_and_replays_an_exchange() {
        let dir = std::env::temp_dir().join(format!("vs-har-{}", std::process::id()));
        let path = dir.join("t.har");
        let mut rec = HarRecorder::new(path.clone(), None, glob("**/api/**"));
        rec.request(1, &req("GET", "http://h.test/api/items"));
        rec.request(2, &req("GET", "http://h.test/page.html"));
        rec.response(
            1,
            200,
            "OK",
            &vec![("content-type".into(), "application/json".into())],
        );
        rec.body(1, br#"{"items":["alpha"]}"#);
        rec.finished(1);
        rec.save().unwrap();
        let replay = HarReplay::load(&path, None, NotFound::Abort).unwrap();
        match replay.answer(&req("GET", "http://h.test/api/items")) {
            Some(Replayed::Fulfill { status, body, .. }) => {
                assert_eq!(status, 200);
                assert_eq!(body, br#"{"items":["alpha"]}"#);
            }
            _ => panic!("no answer"),
        }
        assert!(matches!(
            replay.answer(&req("GET", "http://h.test/other")),
            Some(Replayed::Abort)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }
}

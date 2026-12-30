//! `VS_REMOTE`: the CLI against a daemon over HTTP (`vs serve --http`).
//!
//! Every wire request goes to `POST /v1/wire` with the bearer token from
//! `VS_TOKEN` or `VS_TOKEN_FILE`, and the reply is parsed as from the
//! local socket. Files move with the call, so commands and the skill see
//! the same local paths as against a local daemon:
//!
//! - a call that reads a file (`vs drop`, `vs net har replay`) uploads it
//!   to the session first and names it there;
//! - a call that writes one (`vs capture`, `vs download`, `vs record
//!   stop`, `vs trace stop`, `vs net har stop`) downloads it afterwards,
//!   to the path asked for, or under `~/.vibesurfer/captures` /
//!   `downloads`, and the reply names the local file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use vs_protocol::Request;

use crate::client::{parse_wire, Response};

/// The daemon a remote CLI talks to.
pub struct Remote {
    base: String,
    auth: String,
    agent: ureq::Agent,
    /// The CLI's home (`~/.vibesurfer`): captures and downloads land in
    /// its directories, as from a local daemon.
    home: PathBuf,
    /// Per-remote state: `<home>/remote/<key>`.
    root: PathBuf,
}

/// `VS_REMOTE`, if set and not empty.
#[must_use]
pub fn configured() -> Option<String> {
    std::env::var("VS_REMOTE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// A short stable key for a remote URL: per-remote state lives under
/// `~/.vibesurfer/remote/<key>/`.
#[must_use]
pub fn key(url: &str) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, url.as_bytes());
    d.as_ref()[..8]
        .iter()
        .fold(String::with_capacity(16), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

fn token() -> Result<String> {
    if let Ok(t) = std::env::var("VS_TOKEN") {
        if !t.trim().is_empty() {
            return Ok(t.trim().to_string());
        }
    }
    if let Ok(p) = std::env::var("VS_TOKEN_FILE") {
        let text =
            std::fs::read_to_string(&p).with_context(|| format!("read VS_TOKEN_FILE {p}"))?;
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .context("VS_TOKEN_FILE is empty")?;
        // A server token file line (`name:secret`) works too.
        let secret = line.split_once(':').map_or(line, |(_, s)| s.trim());
        return Ok(secret.to_string());
    }
    bail!("VS_REMOTE is set but no token: set VS_TOKEN or VS_TOKEN_FILE")
}

/// A file name the daemon accepts: what it would keep of `p`'s name.
fn bare_name(p: &str) -> String {
    let name = Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    let clean = clean.trim_start_matches('.').to_string();
    if clean.is_empty() {
        "file".into()
    } else {
        clean
    }
}

/// Where a file the call writes goes locally, once downloaded.
enum Fetch {
    /// Into this directory, under the name the daemon gave it.
    Dir(PathBuf),
    /// To exactly this path.
    To(PathBuf),
}

impl Remote {
    /// The remote from `VS_REMOTE`, with its token.
    pub fn from_env(root: &Path) -> Result<Self> {
        let base = configured().context("VS_REMOTE is not set")?;
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            bail!("VS_REMOTE {base:?}: expected http:// or https://");
        }
        let auth = format!("Bearer {}", token()?);
        #[allow(deprecated)]
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(180)))
            .build()
            .into();
        Ok(Self {
            home: root.to_path_buf(),
            root: root.join("remote").join(key(&base)),
            base,
            auth,
            agent,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn check(status: u16, body: &str, what: &str) -> Result<()> {
        match status {
            200..=299 => Ok(()),
            401 => bail!("{what}: the remote refused the token (VS_TOKEN / VS_TOKEN_FILE)"),
            _ => bail!("{what}: HTTP {status}: {}", body.trim()),
        }
    }

    /// One wire request, with the files it reads and writes.
    pub fn call(&self, req: &Request) -> Result<Response> {
        let mut req = req.clone();
        let fetch = self.prepare(&mut req)?;
        let mut resp = self.send(&req)?;
        if resp.is_ok() {
            if let Some(f) = fetch {
                self.deliver(&req, &mut resp, &f)?;
            }
        }
        Ok(resp)
    }

    fn send(&self, req: &Request) -> Result<Response> {
        let mut r = self
            .agent
            .post(&self.url("/v1/wire"))
            .header("Authorization", &self.auth)
            .header("Content-Type", "text/plain")
            .send(req.encode().as_bytes())
            .with_context(|| format!("VS_REMOTE {}", self.base))?;
        let status = r.status().as_u16();
        let body = r.body_mut().read_to_string().context("read reply")?;
        Self::check(status, &body, "VS_REMOTE")?;
        parse_wire(&body)
    }

    fn files_url(session: &str, name: &str) -> String {
        format!("/v1/sessions/{session}/files/{name}")
    }

    fn upload(&self, session: &str, local: &str) -> Result<String> {
        let bytes = std::fs::read(local).with_context(|| format!("read {local}"))?;
        let name = bare_name(local);
        let mut r = self
            .agent
            .put(&self.url(&Self::files_url(session, &name)))
            .header("Authorization", &self.auth)
            .send(&bytes[..])
            .with_context(|| format!("upload {local}"))?;
        let status = r.status().as_u16();
        let body = r.body_mut().read_to_string().unwrap_or_default();
        Self::check(status, &body, &format!("upload {local}"))?;
        Ok(name)
    }

    fn download(&self, session: &str, name: &str, to: &Path) -> Result<()> {
        let mut r = self
            .agent
            .get(&self.url(&Self::files_url(session, name)))
            .header("Authorization", &self.auth)
            .call()
            .with_context(|| format!("download {name}"))?;
        let status = r.status().as_u16();
        if !(200..300).contains(&status) {
            let body = r.body_mut().read_to_string().unwrap_or_default();
            Self::check(status, &body, &format!("download {name}"))?;
        }
        let bytes = r
            .body_mut()
            .with_config()
            .limit(1024 * 1024 * 1024)
            .read_to_vec()
            .with_context(|| format!("download {name}"))?;
        if let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::write(to, bytes).with_context(|| format!("write {}", to.display()))
    }

    /// HAR recordings name their file at `record` and write it at
    /// `stop`, in another process: the local target waits here.
    fn har_target(&self, session: &str) -> PathBuf {
        self.root.join("har").join(session)
    }

    /// Upload what `req` reads, turn local paths into names, and say
    /// where what it writes should go.
    fn prepare(&self, req: &mut Request) -> Result<Option<Fetch>> {
        let session = req
            .flags
            .get("session")
            .cloned()
            .flatten()
            .unwrap_or_default();
        let captures = crate::paths::Paths::at(self.home.clone()).captures();
        let downloads = crate::paths::Paths::at(self.home.clone()).downloads();
        let op = req.args.first().cloned().unwrap_or_default();
        Ok(match req.primitive.as_str() {
            "vs_capture" => Some(Fetch::Dir(captures)),
            "vs_record" if op == "stop" => Some(Fetch::Dir(downloads)),
            "vs_download" if !req.flags.contains_key("list") => match req.flags.get_mut("dest") {
                Some(Some(dest)) => {
                    let local = PathBuf::from(&*dest);
                    *dest = bare_name(dest);
                    Some(Fetch::To(local))
                }
                _ => Some(Fetch::Dir(downloads)),
            },
            "vs_trace" if op == "stop" || op == "chunk" => match req.args.get_mut(1) {
                Some(p) => {
                    let local = PathBuf::from(&*p);
                    *p = bare_name(p);
                    Some(Fetch::To(local))
                }
                None => None,
            },
            "vs_net_har" if op == "record" => {
                if let Some(p) = req.args.get_mut(1) {
                    let local = std::path::absolute(&*p).unwrap_or_else(|_| PathBuf::from(&*p));
                    let t = self.har_target(&session);
                    if let Some(dir) = t.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&t, local.display().to_string())?;
                    *p = bare_name(p);
                }
                None
            }
            "vs_net_har" if op == "stop" => {
                let t = self.har_target(&session);
                let local = std::fs::read_to_string(&t).ok().map(PathBuf::from);
                let _ = std::fs::remove_file(&t);
                Some(local.map_or(Fetch::Dir(downloads), Fetch::To))
            }
            "vs_net_har" if op == "replay" => {
                if let Some(p) = req.args.get_mut(1) {
                    *p = self.upload(&session, p)?;
                }
                None
            }
            "vs_drop" => {
                if let Some(raw) = req.args.get_mut(3) {
                    let bytes = B64.decode(raw.trim()).context("vs drop payload")?;
                    let mut v: serde_json::Value = serde_json::from_slice(&bytes)?;
                    if let Some(files) = v.get_mut("files").and_then(|f| f.as_array_mut()) {
                        for f in files {
                            if let Some(local) = f.as_str() {
                                *f = serde_json::Value::String(self.upload(&session, local)?);
                            }
                        }
                    }
                    *raw = B64.encode(serde_json::to_vec(&v)?);
                }
                None
            }
            _ => None,
        })
    }

    /// Download the files the reply names; name the local copies.
    fn deliver(&self, req: &Request, resp: &mut Response, fetch: &Fetch) -> Result<()> {
        let session = req
            .flags
            .get("session")
            .cloned()
            .flatten()
            .unwrap_or_default();
        for (i, line) in resp.body.iter_mut().enumerate() {
            let (prefix, name) = match line.strip_prefix("path\t") {
                Some(n) => ("path\t", n.to_string()),
                None if req.primitive == "vs_capture" && i == 0 => ("", line.clone()),
                None => continue,
            };
            let to = match fetch {
                Fetch::Dir(d) => d.join(&name),
                Fetch::To(p) => p.clone(),
            };
            self.download(&session, &name, &to)?;
            *line = format!("{prefix}{}", to.display());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(bare_name("/tmp/out.har"), "out.har");
        assert_eq!(bare_name("dir/my file.zip"), "my_file.zip");
        assert_eq!(bare_name(".hidden"), "hidden");
        assert_eq!(bare_name("/"), "file");
        assert_eq!(key("http://a").len(), 16);
        assert_ne!(key("http://a"), key("http://b"));
    }
}

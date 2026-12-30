//! Bearer tokens for `vs serve --http`.
//!
//! A token file holds one `name:secret` per line (`#` comments and
//! blank lines are skipped). `name` is the principal: sessions belong
//! to it. `VS_TOKEN=<secret>` gives a single token named `default`.
//! Secrets must be at least [`MIN_SECRET`] bytes; only their SHA-256
//! digests are kept, compared in constant time. `SIGHUP` re-reads the
//! file, so an old and a new token can overlap during rotation.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::{bail, Context as _, Result};

/// The shortest secret accepted, in bytes. 32 random bytes encoded
/// (base64 or hex) are longer; `openssl rand -base64 32` gives 44.
pub const MIN_SECRET: usize = 32;

#[derive(Debug)]
struct Entry {
    principal: String,
    digest: [u8; 32],
}

/// Where tokens come from, for reloads.
#[derive(Debug, Clone)]
pub enum Source {
    File(PathBuf),
    Env(String),
}

/// The accepted tokens.
#[derive(Debug)]
pub struct Tokens {
    source: Source,
    entries: RwLock<Vec<Entry>>,
}

fn digest(secret: &[u8]) -> [u8; 32] {
    let d = ring::digest::digest(&ring::digest::SHA256, secret);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Equal digests, compared without an early exit.
fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

fn valid_principal(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn parse(text: &str, origin: &str) -> Result<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, secret)) = line.split_once(':') else {
            bail!("{origin}:{}: expected name:secret", n + 1);
        };
        let (name, secret) = (name.trim(), secret.trim());
        if !valid_principal(name) {
            bail!(
                "{origin}:{}: token name {name:?}: use letters, digits, '_' and '-' (at most 64)",
                n + 1
            );
        }
        check_secret(secret).with_context(|| format!("{origin}:{}", n + 1))?;
        if out.iter().any(|e| e.principal == name) {
            bail!("{origin}:{}: token name {name:?} appears twice", n + 1);
        }
        out.push(Entry {
            principal: name.to_string(),
            digest: digest(secret.as_bytes()),
        });
    }
    if out.is_empty() {
        bail!("{origin}: no tokens");
    }
    Ok(out)
}

fn check_secret(secret: &str) -> Result<()> {
    if secret.len() < MIN_SECRET {
        bail!(
            "token secret is {} bytes; at least {MIN_SECRET} are required (e.g. `openssl rand -base64 32`)",
            secret.len()
        );
    }
    Ok(())
}

fn load(source: &Source) -> Result<Vec<Entry>> {
    match source {
        Source::Env(secret) => {
            check_secret(secret).context("VS_TOKEN")?;
            Ok(vec![Entry {
                principal: "default".into(),
                digest: digest(secret.as_bytes()),
            }])
        }
        Source::File(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("read token file {}", path.display()))?;
            parse(&text, &path.display().to_string())
        }
    }
}

impl Tokens {
    /// Load tokens; an error stops the daemon from serving HTTP.
    pub fn new(source: Source) -> Result<Self> {
        let entries = load(&source)?;
        Ok(Self {
            source,
            entries: RwLock::new(entries),
        })
    }

    /// Tokens from a file.
    pub fn from_file(path: &Path) -> Result<Self> {
        Self::new(Source::File(path.to_path_buf()))
    }

    /// Re-read the source. A bad file keeps the old tokens.
    pub fn reload(&self) {
        match load(&self.source) {
            Ok(e) => {
                let n = e.len();
                *self.entries.write().expect("poisoned") = e;
                tracing::info!(tokens = n, "tokens reloaded");
            }
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "token reload failed; keeping the old tokens");
            }
        }
    }

    /// The principal an `Authorization` header value names, if valid.
    #[must_use]
    pub fn principal(&self, authorization: Option<&str>) -> Option<String> {
        let secret = authorization?.strip_prefix("Bearer ")?.trim();
        if secret.is_empty() {
            return None;
        }
        let got = digest(secret.as_bytes());
        let entries = self.entries.read().expect("poisoned");
        // Every entry is compared, so timing says nothing about which
        // one matched or how far a guess got.
        let mut found = None;
        for e in entries.iter() {
            if same(&got, &e.digest) {
                found = Some(e.principal.clone());
            }
        }
        found
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.entries.read().expect("poisoned").len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S1: &str = "0123456789abcdef0123456789abcdef";
    const S2: &str = "fedcba9876543210fedcba9876543210";

    fn tokens(text: &str) -> Result<Tokens> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tokens");
        std::fs::write(&p, text).unwrap();
        Tokens::from_file(&p)
    }

    #[test]
    fn principals_by_bearer() {
        let t = tokens(&format!("# comment\nalice:{S1}\n\nbob: {S2}\n")).unwrap();
        assert_eq!(
            t.principal(Some(&format!("Bearer {S1}"))).as_deref(),
            Some("alice")
        );
        assert_eq!(
            t.principal(Some(&format!("Bearer {S2}"))).as_deref(),
            Some("bob")
        );
        assert_eq!(t.principal(Some("Bearer nope")), None);
        assert_eq!(t.principal(Some(S1)), None, "scheme required");
        assert_eq!(t.principal(Some(&format!("Basic {S1}"))), None);
        assert_eq!(t.principal(Some("Bearer ")), None);
        assert_eq!(t.principal(None), None);
    }

    #[test]
    fn weak_or_malformed_files_are_refused() {
        assert!(tokens("alice:short").is_err());
        assert!(tokens(&format!("al ice:{S1}")).is_err());
        assert!(tokens(&format!("../x:{S1}")).is_err());
        assert!(tokens(S1).is_err());
        assert!(tokens(&format!("a:{S1}\na:{S2}")).is_err());
        assert!(tokens("# only comments\n").is_err());
        assert!(Tokens::new(Source::Env("short".into())).is_err());
        let t = Tokens::new(Source::Env(S1.into())).unwrap();
        assert_eq!(
            t.principal(Some(&format!("Bearer {S1}"))).as_deref(),
            Some("default")
        );
    }

    #[test]
    fn reload_keeps_old_tokens_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tokens");
        std::fs::write(&p, format!("a:{S1}")).unwrap();
        let t = Tokens::from_file(&p).unwrap();
        std::fs::write(&p, "broken").unwrap();
        t.reload();
        assert_eq!(
            t.principal(Some(&format!("Bearer {S1}"))).as_deref(),
            Some("a")
        );
        std::fs::write(&p, format!("a:{S1}\nb:{S2}")).unwrap();
        t.reload();
        assert_eq!(t.count(), 2);
    }
}

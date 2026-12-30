//! Session directories for remote callers.
//!
//! A remote caller never names a server path. It names a file, and the
//! file lives in `<root>/<principal>/<session>/`. Names are
//! `[A-Za-z0-9._-]{1,128}`, not starting with a dot, so they cannot
//! climb out or address anything but a plain file in that directory.
//! Symlinks are refused. The directory goes when the session does.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Why a file operation failed.
#[derive(Debug)]
pub enum FileError {
    /// No such session (for this caller) or no such file.
    NotFound,
    BadName(String),
    Quota,
    Io(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::BadName(n) => write!(
                f,
                "bad file name {n:?}: use letters, digits, '.', '_' and '-', not starting with '.'"
            ),
            Self::Quota => f.write_str("session file quota exceeded"),
            Self::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for FileError {}

impl From<io::Error> for FileError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::NotFound {
            Self::NotFound
        } else {
            Self::Io(e.to_string())
        }
    }
}

/// True for a name a remote caller may use.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Principals and session ids become directory names; both are checked
/// even though the daemon made or validated them.
fn valid_component(s: &str) -> bool {
    valid_name(s) && !s.contains("..")
}

/// The session's directory, created (0700) if needed.
pub(crate) fn session_dir(
    root: &Path,
    principal: &str,
    session: &str,
) -> Result<PathBuf, FileError> {
    if !valid_component(principal) || !valid_component(session) {
        return Err(FileError::NotFound);
    }
    let dir = root.join(principal).join(session);
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for d in [root, &root.join(principal), &dir] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(dir)
}

/// `name`'s path in `dir`. Refuses bad names and existing symlinks.
pub(crate) fn resolve(dir: &Path, name: &str) -> Result<PathBuf, FileError> {
    if !valid_name(name) {
        return Err(FileError::BadName(name.to_string()));
    }
    let p = dir.join(name);
    if let Ok(m) = std::fs::symlink_metadata(&p) {
        if !m.file_type().is_file() {
            return Err(FileError::BadName(name.to_string()));
        }
    }
    Ok(p)
}

fn used(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.flatten()
            .filter_map(|e| e.metadata().ok())
            .filter(std::fs::Metadata::is_file)
            .map(|m| m.len())
            .sum()
    })
}

pub(crate) fn put(dir: &Path, name: &str, bytes: &[u8], quota: u64) -> Result<(), FileError> {
    let p = resolve(dir, name)?;
    let existing = std::fs::metadata(&p).map_or(0, |m| m.len());
    if used(dir) - existing + bytes.len() as u64 > quota {
        return Err(FileError::Quota);
    }
    std::fs::write(&p, bytes)?;
    Ok(())
}

pub(crate) fn get(dir: &Path, name: &str) -> Result<Vec<u8>, FileError> {
    let p = resolve(dir, name)?;
    Ok(std::fs::read(p)?)
}

pub(crate) fn delete(dir: &Path, name: &str) -> Result<(), FileError> {
    let p = resolve(dir, name)?;
    Ok(std::fs::remove_file(p)?)
}

pub(crate) fn list(dir: &Path) -> Result<Vec<(String, u64)>, FileError> {
    let mut out: Vec<(String, u64)> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((e.file_name().to_string_lossy().into_owned(), m.len()))
        })
        .collect();
    out.sort();
    Ok(out)
}

/// Bring a file the daemon wrote (a capture, a download) into `dir`
/// and return its name there. A file already in `dir` stays.
pub(crate) fn adopt(dir: &Path, src: &Path, quota: u64) -> Result<String, FileError> {
    if src.parent() == Some(dir) {
        if let Some(n) = src.file_name().map(|n| n.to_string_lossy().into_owned()) {
            if valid_name(&n) {
                return Ok(n);
            }
        }
    }
    let size = std::fs::metadata(src)?.len();
    if used(dir) + size > quota {
        let _ = std::fs::remove_file(src);
        return Err(FileError::Quota);
    }
    let base: String = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = base.trim_start_matches('.');
    let base = if base.is_empty() { "file" } else { base };
    let base: String = base.chars().take(100).collect();
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (base.clone(), String::new()),
    };
    let mut name = base.clone();
    let mut n = 1;
    while dir.join(&name).exists() {
        name = format!("{stem}-{n}{ext}");
        n += 1;
    }
    let dst = dir.join(&name);
    if std::fs::rename(src, &dst).is_err() {
        std::fs::copy(src, &dst)?;
        let _ = std::fs::remove_file(src);
    }
    Ok(name)
}

pub(crate) fn remove_session_dir(root: &Path, principal: &str, session: &str) {
    if valid_component(principal) && valid_component(session) {
        let _ = std::fs::remove_dir_all(root.join(principal).join(session));
    }
}

/// Remove session directories whose session is not in `live`.
pub(crate) fn sweep(root: &Path, live: &std::collections::HashSet<String>) {
    let Ok(principals) = std::fs::read_dir(root) else {
        return;
    };
    for p in principals.flatten() {
        let Ok(sessions) = std::fs::read_dir(p.path()) else {
            continue;
        };
        for s in sessions.flatten() {
            let name = s.file_name().to_string_lossy().into_owned();
            if !live.contains(&name) {
                let _ = std::fs::remove_dir_all(s.path());
            }
        }
    }
}

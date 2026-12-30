//! WebKit's sandbox on Linux, decided before the engine starts.
//!
//! WebKitGTK runs its web processes inside bubblewrap. In a container
//! without the rights for user namespaces, bubblewrap fails and the
//! daemon died on the first `open`. WebKit only skips its sandbox by
//! itself when it finds `/run/.containerenv`, and then says nothing.
//! So the daemon probes bubblewrap with the namespaces WebKit uses:
//!
//! - it works: WebKit's sandbox stays on (`engine`);
//! - it fails, `--sandbox auto`: the daemon turns WebKit's sandbox off
//!   (`WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1`), logs a warning with
//!   bubblewrap's reason, and reports `container` in `/health`;
//! - it fails, `--sandbox require`: `vs serve` exits with that reason.
//!
//! On macOS and Windows the engine's own sandbox always applies.

use anyhow::Result;

/// The environment variable WebKitGTK reads to run without its sandbox.
#[cfg(target_os = "linux")]
const DISABLE: &str = "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS";

/// Settle the sandbox for `mode` (`auto`, `require`, `off`). Returns
/// what applies: `engine` (WebKit's own sandbox) or `container`.
/// Must run before any thread starts (it sets the environment).
#[cfg(target_os = "linux")]
pub fn apply(mode: &str) -> Result<&'static str> {
    if mode == "off" {
        set_disabled();
        tracing::warn!("WebKit sandbox off (--sandbox off): the container is the only boundary");
        return Ok("container");
    }
    if std::env::var_os(DISABLE).is_some_and(|v| !v.is_empty()) {
        if mode == "require" {
            anyhow::bail!("--sandbox require, but {DISABLE} is set in the environment");
        }
        tracing::warn!("{DISABLE} is set: WebKit runs without its sandbox");
        return Ok("container");
    }
    match probe() {
        Ok(()) => Ok("engine"),
        Err(why) => {
            if mode == "require" {
                anyhow::bail!("--sandbox require: WebKit's sandbox cannot run here: {why}");
            }
            set_disabled();
            tracing::warn!(
                reason = %why,
                "WebKit sandbox unavailable (bubblewrap failed); running without it. The container is the boundary: keep it unprivileged, read-only, and behind the egress NetworkPolicy"
            );
            Ok("container")
        }
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
pub fn apply(mode: &str) -> Result<&'static str> {
    if mode == "off" {
        tracing::warn!(
            "--sandbox off has no effect on this platform; the engine's sandbox stays on"
        );
    }
    Ok("engine")
}

#[cfg(target_os = "linux")]
fn set_disabled() {
    // Single-threaded here: `vs serve` calls this before it starts any
    // thread, GTK, or the engine.
    std::env::set_var(DISABLE, "1");
}

/// Run bubblewrap with the namespaces WebKit's web process sandbox
/// asks for. `Err` carries bubblewrap's own message.
#[cfg(target_os = "linux")]
fn probe() -> std::result::Result<(), String> {
    let out = std::process::Command::new("bwrap")
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-net",
            "--unshare-uts",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "true",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run bwrap: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if msg.is_empty() {
        format!("bwrap exited with {}", out.status)
    } else {
        msg
    })
}

/// Warn when `/dev/shm` is small: WebKit keeps shared memory there, and
/// Docker's default of 64 MiB crashes larger pages.
#[cfg(target_os = "linux")]
pub fn check_shm() {
    const WANT: u64 = 256 * 1024 * 1024;
    let Ok(path) = std::ffi::CString::new("/dev/shm") else {
        return;
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    #[allow(unsafe_code)]
    let r = unsafe { libc::statvfs(path.as_ptr(), &raw mut st) };
    if r != 0 {
        return;
    }
    #[allow(clippy::unnecessary_cast)]
    let size = (st.f_blocks as u64).saturating_mul(st.f_frsize as u64);
    if size < WANT {
        tracing::warn!(
            shm_mib = size / (1024 * 1024),
            "/dev/shm is small; larger pages may crash. docker run --shm-size=1g, or a memory emptyDir at /dev/shm"
        );
    }
}

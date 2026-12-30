//! `vs` — the vibesurfer CLI.
//!
//! The binary at `src/main.rs` is the CLI front-end; this library
//! holds the reusable pieces (client, active-session, spawn, command
//! dispatch) so integration tests can construct flows without forking
//! the binary.

#![cfg_attr(not(any(unix, target_os = "windows")), forbid(unsafe_code))]
#![cfg_attr(any(unix, target_os = "windows"), allow(unsafe_code))]

pub mod active_session;
pub mod caller;
pub mod client;
pub mod commands;
pub mod flow;
pub mod mcp;
pub mod paths;
pub mod remote;
pub mod serve;
pub mod skill_install;
pub mod spawn;

pub use client::{Client, Response};

/// Let a closed stdout end the process quietly, as Unix tools do
/// (`vs view P | head`). Rust ignores SIGPIPE, so a write to a closed
/// pipe panicked. For client commands only: the daemon must keep
/// ignoring it, since a client hanging up mid-reply must not take it down.
pub fn exit_quietly_on_closed_pipe() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// Returns the crate version (matches the workspace version).
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

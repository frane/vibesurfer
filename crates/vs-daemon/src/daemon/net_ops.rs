//! Session lookup for the `vs_net_*` primitives. The primitives
//! themselves are thin calls into [`crate::net::SessionNet`]; see
//! `server/net_ops.rs`.

use std::sync::Arc;

use super::{Daemon, SessionState};
use crate::error::{DaemonError, Result};
use crate::net::{Mitm, SessionNet};

impl SessionState {
    /// The session's proxy, started on first use: at open, or for a
    /// session rebuilt after a restart, when a page or primitive first
    /// needs it.
    pub(crate) fn running_net(&mut self, daemon: &Daemon) -> Result<Arc<SessionNet>> {
        if let Some(net) = &self.net {
            return Ok(net.clone());
        }
        // A remote session that does not intercept gets a tunnel: its
        // TLS passes through untouched, only the target is checked.
        let tunnel = self.egress.is_some() && !self.intercept;
        let net = SessionNet::start_with(daemon.mitm()?, self.egress.clone(), tunnel)
            .map_err(|e| DaemonError::Other(anyhow::anyhow!("session proxy: {e}")))?;
        if self.popups {
            net.set_popups_settled(daemon.popups_settled_fn());
        }
        net.set_insecure(self.ignore_https_errors);
        net.set_emulation(self.net_emulation());
        self.net = Some(net.clone());
        Ok(net)
    }

    /// The session's event stream: its proxy when it intercepts, else a
    /// stream of its own (page events, popups, dialogs, downloads).
    pub(crate) fn event_stream(&mut self, daemon: &Daemon) -> Result<Arc<SessionNet>> {
        // A remote session's proxy is its stream too: one proxy per
        // session, and its pages must go through that one.
        if self.intercept || self.egress.is_some() {
            return self.running_net(daemon);
        }
        if let Some(net) = &self.net {
            return Ok(net.clone());
        }
        let net = SessionNet::stream_only(daemon.mitm()?);
        if self.popups {
            net.set_popups_settled(daemon.popups_settled_fn());
        }
        self.net = Some(net.clone());
        Ok(net)
    }
}

impl Daemon {
    /// The intercept CA, loaded or made on first use.
    pub(crate) fn mitm(&self) -> Result<Arc<Mitm>> {
        let mut slot = self.inner.mitm.lock().expect("poisoned");
        if let Some(m) = &*slot {
            return Ok(m.clone());
        }
        let m = Arc::new(
            Mitm::from_env(self.inner.intercept_ca_dir.as_deref())
                .map_err(|e| DaemonError::Other(anyhow::anyhow!("intercept CA: {e}")))?,
        );
        *slot = Some(m.clone());
        Ok(m)
    }

    /// The intercept proxy of `session_id`.
    pub fn net_for(&self, session_id: &str) -> Result<Arc<SessionNet>> {
        self.touch(session_id, None);
        let mut sessions = self.inner.sessions.lock().expect("poisoned");
        let s = sessions
            .get_mut(session_id)
            .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
        if !s.intercept {
            return Err(DaemonError::BadRequest(
                "session does not intercept; open it with --intercept".into(),
            ));
        }
        s.running_net(self)
    }

    /// The event stream of `session_id` (`vs_net_poll`, `vs_net_dialog`):
    /// an intercepting session's, or one `vs_events` started.
    pub fn stream_for(&self, session_id: &str) -> Result<Arc<SessionNet>> {
        self.touch(session_id, None);
        let mut sessions = self.inner.sessions.lock().expect("poisoned");
        let s = sessions
            .get_mut(session_id)
            .ok_or_else(|| DaemonError::UnknownSession(session_id.to_string()))?;
        if s.intercept || s.egress.is_some() || s.net.is_some() {
            return s.event_stream(self);
        }
        Err(DaemonError::BadRequest(
            "session has no event stream; open it with --intercept or turn on vs_events".into(),
        ))
    }
}

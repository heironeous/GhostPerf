//! The UI's connection to the running agent, on a background thread (Phase
//! 7): its `status` every second, and while a view watches a recording
//! session, that session's `tail` (see `live.rs`).
//!
//! Off the UI thread because a control-channel request can block: a stale
//! `agent.port` (the agent crashed) can take the whole 500 ms connect
//! timeout on Windows, and a hung agent the 2 s read timeout. Made from the
//! UI thread every second, either would freeze the window for that long.
//! Here the UI only reads the latest results, which never blocks for more
//! than a mutex held for a copy.
//!
//! One-off commands the user clicks (Start/Stop) are still sent directly:
//! they only appear when the last status said the agent is answering.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use agent_config::AgentStatus;
use storage::PendingData;

#[derive(Default)]
struct Shared {
    /// `None` while the agent isn't answering.
    status: Option<AgentStatus>,
    /// `(session_id, newest ts the view has)` of the session to fetch
    /// `tail` for, set by the view every frame.
    watch: Option<(i64, i64)>,
    /// The latest `tail` for the watched session, until the view takes it,
    /// with when it was requested.
    tail: Option<(Instant, PendingData)>,
}

pub struct AgentLink {
    shared: Arc<Mutex<Shared>>,
}

impl AgentLink {
    /// Starts the polling thread. It ends by itself once the `AgentLink` is
    /// dropped. `interval` is how often to poll while watching a session;
    /// status alone is polled at most once a second.
    pub fn start(ctx: egui::Context, interval: Duration) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("agent-link".into())
            .spawn(move || poll_loop(weak, ctx, interval))
            .expect("failed to start the agent link thread");
        Self { shared }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The agent's last `status`, `None` while it isn't answering.
    pub fn status(&self) -> Option<AgentStatus> {
        self.lock().status
    }

    /// Replaces the last status with what a command the UI just sent
    /// (Start/Stop) is known to have done, so the controls update now rather
    /// than at the next poll. The next poll overwrites it with the truth.
    pub fn assume(&self, status: AgentStatus) {
        self.lock().status = Some(status);
    }

    /// Whether the agent says `session_id` is the one recording right now.
    pub fn is_recording(&self, session_id: i64) -> bool {
        self.status()
            .is_some_and(|s| s.recording && s.session_id == Some(session_id))
    }

    /// Which recording session to fetch `tail` for, and the newest sample
    /// timestamp the caller already has (so only newer samples are sent).
    /// `None` stops fetching it. The active view calls this every frame.
    pub fn watch(&self, session: Option<(i64, i64)>) {
        let mut shared = self.lock();
        if shared.watch.map(|(id, _)| id) != session.map(|(id, _)| id) {
            shared.tail = None;
        }
        shared.watch = session;
    }

    /// The `tail` fetched since the last call, if it's for `session_id`,
    /// with when it was requested: it shows the agent's buffer as of some
    /// moment after that. Taken, so each one is merged once.
    pub fn take_tail(&self, session_id: i64) -> Option<(Instant, PendingData)> {
        let mut shared = self.lock();
        match &shared.tail {
            Some((_, t)) if t.session_id == Some(session_id) => shared.tail.take(),
            _ => None,
        }
    }
}

fn poll_loop(shared: Weak<Mutex<Shared>>, ctx: egui::Context, interval: Duration) {
    let port_file = agent_config::port_file_path();
    loop {
        let Some(strong) = shared.upgrade() else {
            return; // the UI is gone
        };
        let watch = strong.lock().unwrap_or_else(|e| e.into_inner()).watch;
        // Not held across the requests below, which can block for seconds.
        drop(strong);

        // Re-read on every poll: the agent picks a new port on every start.
        let port = agent_config::read_port_file(&port_file);
        let status = port.and_then(AgentStatus::query);
        let tail = match (port, watch, status) {
            (Some(port), Some((id, since)), Some(s)) if s.session_id == Some(id) => {
                let requested = Instant::now();
                fetch_tail(port, since).map(|t| (requested, t))
            }
            _ => None,
        };

        let Some(strong) = shared.upgrade() else {
            return;
        };
        let mut s = strong.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = s.status != status;
        s.status = status;
        if let Some((requested, tail)) = tail {
            // Dropped if the view moved on to another session meanwhile.
            if s.watch.map(|(id, _)| id) == tail.session_id {
                changed |= !tail.samples.is_empty() || !tail.events.is_empty();
                s.tail = Some((requested, tail));
            }
        }
        let watching = s.watch.is_some();
        drop(s);
        drop(strong);
        if changed {
            ctx.request_repaint();
        }
        std::thread::sleep(if watching {
            interval
        } else {
            Duration::from_secs(1)
        });
    }
}

/// `tail <since>`, parsed. `None` for no reply, an error reply, or JSON this
/// version can't read.
fn fetch_tail(port: u16, since_ts: i64) -> Option<PendingData> {
    let reply = agent_config::send_command(port, &format!("tail {since_ts}"));
    match reply {
        Ok(reply) => parse_tail_reply(&reply),
        Err(e) => {
            log::debug!("tail failed: {e:#}");
            None
        }
    }
}

fn parse_tail_reply(reply: &str) -> Option<PendingData> {
    let json = reply.strip_prefix("OK ")?;
    match serde_json::from_str(json) {
        Ok(pending) => Some(pending),
        Err(e) => {
            log::warn!("unreadable tail reply: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_reply_parses_or_is_none() {
        let pending = parse_tail_reply(r#"OK {"session_id":4,"samples":[],"events":[]}"#).unwrap();
        assert_eq!(pending.session_id, Some(4));
        assert!(parse_tail_reply("ERR agent core unavailable").is_none());
        assert!(parse_tail_reply("OK not json").is_none());
        // An older agent without `tail` answers like any unknown command.
        assert!(parse_tail_reply("ERR unknown command 'tail'").is_none());
    }

    #[test]
    fn a_tail_is_handed_out_once_and_only_for_its_session() {
        let link = AgentLink {
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        link.watch(Some((4, 0)));
        link.lock().tail = Some((
            Instant::now(),
            PendingData {
                session_id: Some(4),
                ..PendingData::default()
            },
        ));
        assert!(link.take_tail(5).is_none());
        assert!(link.take_tail(4).is_some());
        assert!(link.take_tail(4).is_none(), "taken");
        // Switching sessions drops a tail fetched for the old one.
        link.lock().tail = Some((
            Instant::now(),
            PendingData {
                session_id: Some(4),
                ..PendingData::default()
            },
        ));
        link.watch(Some((9, 0)));
        assert!(link.take_tail(4).is_none());
    }
}

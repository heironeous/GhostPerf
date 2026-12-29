//! The UI's connection to the running agent, on a background thread (Phase
//! 7): its `status` every second, and while a view watches a recording
//! session, that session's `tail` (see `live.rs`) each time the agent takes
//! a sample.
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

use agent_config::{AgentStatus, OverlayStatus};
use storage::PendingData;

#[derive(Default)]
struct Shared {
    /// `None` while the agent isn't answering.
    status: Option<AgentStatus>,
    /// `None` while the overlay isn't answering on `overlay.port`.
    overlay_status: Option<OverlayStatus>,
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
    /// dropped. While a view watches the recording session it asks once per
    /// sample, as the agent takes it; otherwise for status once a second.
    pub fn start(ctx: egui::Context) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("agent-link".into())
            .spawn(move || poll_loop(weak, ctx))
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

    /// The overlay's last `status` from `overlay.port`, polled off the UI
    /// thread so a stale port file never stalls rendering.
    pub fn overlay_status(&self) -> Option<OverlayStatus> {
        self.lock().overlay_status
    }

    /// Optimistically updates the cached overlay status right after Settings
    /// toggles edit mode or stops the overlay.
    pub fn assume_overlay(&self, status: Option<OverlayStatus>) {
        self.lock().overlay_status = status;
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

    /// Whether the agent is currently capturing post-trigger Flight Recorder
    /// context into `session_id`.
    pub fn is_flight_capturing(&self, session_id: i64) -> bool {
        self.status()
            .is_some_and(|s| !s.recording && s.flight_capture_session_id == Some(session_id))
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

fn poll_loop(shared: Weak<Mutex<Shared>>, ctx: egui::Context) {
    let port_file = agent_config::port_file_path();
    let overlay_port_file = agent_config::overlay_port_file_path();
    // The newest sample the agent has said it took, for `live <after_ts>`.
    let mut last_sample_ts = 0;
    // Whether the last status said the watched session is recording.
    let mut following = false;
    let mut last_overlay_poll = Instant::now() - Duration::from_secs(10);
    loop {
        let Some(strong) = shared.upgrade() else {
            return; // the UI is gone
        };
        let watch = strong.lock().unwrap_or_else(|e| e.into_inner()).watch;
        // Not held across the requests below, which can block for seconds.
        drop(strong);

        // Re-read on every poll: the agent picks a new port on every start.
        let port = agent_config::read_port_file(&port_file);
        // While following a recording, wait for the agent's next sample
        // rather than sleeping: the overlay waits on the same command, so
        // both show a new sample at the same moment instead of each on its
        // own timer, up to a whole interval apart. The sampler hands the
        // sample to the core before waking anyone, so the `tail` below
        // carries it.
        let mut waited_for_sample = false;
        if let (Some(port), Some(_), true) = (port, watch, following) {
            let asked = Instant::now();
            if let Some(ts) = wait_for_sample(port, last_sample_ts) {
                waited_for_sample = ts != last_sample_ts;
                last_sample_ts = ts;
            }
            // An agent from before `live <after_ts>` answers at once.
            if !waited_for_sample && asked.elapsed() < MIN_REPOLL {
                std::thread::sleep(MIN_REPOLL);
            }
        }
        let status = port.and_then(AgentStatus::query);
        following = matches!(
            (watch, status),
            (Some((id, _)), Some(s)) if s.active_session_id() == Some(id)
        );
        let tail = match (port, watch, status) {
            (Some(port), Some((id, since)), Some(s)) if s.active_session_id() == Some(id) => {
                let requested = Instant::now();
                fetch_tail(port, since).map(|t| (requested, t))
            }
            _ => None,
        };

        let overlay_polled = if last_overlay_poll.elapsed() >= Duration::from_secs(1) {
            last_overlay_poll = Instant::now();
            Some(agent_config::read_port_file(&overlay_port_file).and_then(OverlayStatus::query))
        } else {
            None
        };

        let Some(strong) = shared.upgrade() else {
            return;
        };
        let mut s = strong.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = s.status != status;
        s.status = status;
        if let Some(ov) = overlay_polled {
            changed |= s.overlay_status != ov;
            s.overlay_status = ov;
        }
        if let Some((requested, tail)) = tail {
            // Dropped if the view moved on to another session meanwhile.
            if s.watch.map(|(id, _)| id) == tail.session_id {
                changed |= !tail.samples.is_empty() || !tail.events.is_empty();
                s.tail = Some((requested, tail));
            }
        }
        drop(s);
        drop(strong);
        if changed {
            ctx.request_repaint();
        }
        // Following: the wait for the next sample at the top of the loop
        // paces it. Otherwise this only keeps the top bar's recording state
        // current.
        if !following {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// The least time between two `live` requests that didn't wait for a new
/// sample, so an agent that answers at once isn't asked in a tight loop.
const MIN_REPOLL: Duration = Duration::from_millis(250);

/// `live <after_ts>`: returns once the agent has a sample newer than
/// `after_ts` (or after its longest wait), with that sample's `ts`. `None`
/// when there's no sample or no answer.
fn wait_for_sample(port: u16, after_ts: i64) -> Option<i64> {
    let reply = agent_config::send_command(port, &format!("live {after_ts}")).ok()?;
    live_reply_ts(&reply)
}

/// The `ts=` of a `live` reply.
fn live_reply_ts(reply: &str) -> Option<i64> {
    reply
        .strip_prefix("OK ")?
        .split(' ')
        .find_map(|field| field.strip_prefix("ts="))?
        .parse()
        .ok()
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
    fn live_reply_timestamp() {
        assert_eq!(
            live_reply_ts("OK cpu_pct=1.0 mem_used_pct=- age_ms=3 ts=1700000000123"),
            Some(1_700_000_000_123)
        );
        assert_eq!(
            live_reply_ts("OK cpu_pct=1.0 age_ms=3"),
            None,
            "older agent"
        );
        assert_eq!(live_reply_ts("OK no_data_yet"), None);
        assert_eq!(live_reply_ts("ERR live: 'x' is not a timestamp"), None);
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

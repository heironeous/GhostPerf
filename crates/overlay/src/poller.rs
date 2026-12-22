//! The overlay's connection to the agent, on a background thread.
//!
//! The thread waits on the agent for each new sample (`live <after_ts>`, see
//! `crates/agent/src/ipc.rs`) and repaints when one arrives, so the overlay
//! changes the moment the agent samples: the same moment the UI's live view
//! does, which waits the same way. Polling on its own timer instead, the
//! overlay and the UI each found a new sample up to a whole interval apart.
//!
//! Off the UI thread because that wait lasts up to a sample interval, and
//! because a stale `agent.port` (the agent crashed) can block a request for
//! the 500 ms connect timeout: both would freeze painting and the hotkey.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::live_reply::{self, LiveReading};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    NotRunning,
    Waiting,
    Live(LiveReading),
}

pub struct Poller {
    reading: Arc<Mutex<Reading>>,
    active: Arc<AtomicBool>,
    min_gap_ms: Arc<AtomicU64>,
    thread: std::thread::Thread,
}

impl Poller {
    /// Starts the thread, active. It ends by itself once the `Poller` is
    /// dropped. `min_gap` is `OverlayConfig::refresh_interval_ms`.
    pub fn start(ctx: egui::Context, min_gap: Duration) -> Self {
        let reading = Arc::new(Mutex::new(Reading::Waiting));
        let active = Arc::new(AtomicBool::new(true));
        let min_gap_ms = Arc::new(AtomicU64::new(min_gap.as_millis().max(50) as u64));
        let weak = Arc::downgrade(&reading);
        let thread_active = active.clone();
        let thread_gap = min_gap_ms.clone();
        let handle = std::thread::Builder::new()
            .name("agent-poller".into())
            .spawn(move || poll_loop(weak, thread_active, thread_gap, ctx))
            .expect("failed to start the agent poller thread");
        Self {
            reading,
            active,
            min_gap_ms,
            thread: handle.thread().clone(),
        }
    }

    /// Updates the polling interval live when `overlay.toml` is reloaded.
    pub fn set_min_gap(&self, min_gap: Duration) {
        self.min_gap_ms
            .store(min_gap.as_millis().max(50) as u64, Ordering::Relaxed);
    }

    pub fn reading(&self) -> Reading {
        *self.reading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether to keep asking the agent. Off while the overlay is hidden, so
    /// the agent's lease lapses and its sampler goes idle (TODO.md Phase 6's
    /// footprint requirement), as it did when only painting polled.
    pub fn set_active(&self, active: bool) {
        if self.active.swap(active, Ordering::Relaxed) == active {
            return;
        }
        if active {
            // The last reading is from before the overlay was hidden. Shown
            // until the next one arrives, it would pass for current: the
            // first Windows run's stale-reading bug (see the agent's
            // `Telemetry::sampler_idle`).
            *self.reading.lock().unwrap_or_else(|e| e.into_inner()) = Reading::Waiting;
            self.thread.unpark();
        }
    }
}

fn poll_loop(
    reading: Weak<Mutex<Reading>>,
    active: Arc<AtomicBool>,
    min_gap_ms: Arc<AtomicU64>,
    ctx: egui::Context,
) {
    let port_file = agent_config::port_file_path();
    let mut last_ts = None;
    loop {
        if reading.strong_count() == 0 {
            return; // the overlay is gone
        }
        if !active.load(Ordering::Relaxed) {
            last_ts = None;
            std::thread::park_timeout(Duration::from_secs(1));
            continue;
        }
        let min_gap = Duration::from_millis(min_gap_ms.load(Ordering::Relaxed).max(50));
        let asked = Instant::now();
        // Re-read on every request: the agent picks a new port on every start.
        let new = match agent_config::read_port_file(&port_file) {
            None => Reading::NotRunning,
            Some(port) => {
                let command = format!("live {}", after_ts(last_ts, min_gap));
                match agent_config::send_command(port, &command) {
                    Ok(reply) => live_reply::parse(&reply).map_or(Reading::Waiting, Reading::Live),
                    Err(_) => Reading::NotRunning,
                }
            }
        };
        let new_ts = match new {
            Reading::Live(r) => r.ts,
            _ => None,
        };
        let fresh = new_ts.is_some() && new_ts != last_ts;
        if new_ts.is_some() {
            last_ts = new_ts;
        }

        let Some(strong) = reading.upgrade() else {
            return;
        };
        let mut shown = strong.lock().unwrap_or_else(|e| e.into_inner());
        // Hidden while the request was out: keep the `Waiting` that
        // `set_active` left rather than this, which is already old.
        let changed = active.load(Ordering::Relaxed) && *shown != new;
        if changed {
            *shown = new;
        }
        drop(shown);
        drop(strong);
        if changed {
            ctx.request_repaint();
        }

        // A wait for the next sample returns when it's taken, so the next
        // request can go straight out. Anything that came back quickly
        // without one (no agent, an error, or an agent from before
        // `live <after_ts>`, which answers at once) waits first instead of
        // asking again in a tight loop.
        if !fresh {
            if let Some(left) = min_gap.checked_sub(asked.elapsed()) {
                std::thread::sleep(left);
            }
        }
    }
}

/// The `after_ts` to ask for: the first sample at least `min_gap` after the
/// last one shown, or any sample at all before the first. Nine tenths of the
/// gap because sample timestamps sit a few ms either side of their grid, so
/// a gap equal to the sample interval mustn't skip every other sample.
fn after_ts(last_ts: Option<i64>, min_gap: Duration) -> i64 {
    match last_ts {
        None => 0,
        Some(ts) => ts + (min_gap.as_millis() as i64) * 9 / 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_the_first_sample_at_least_most_of_a_gap_later() {
        assert_eq!(after_ts(None, Duration::from_millis(500)), 0);
        let gap = Duration::from_millis(1000);
        let after = after_ts(Some(10_000), gap);
        // With 1000 ms samples, the next one (a few ms early or late) is
        // newer than that, and the one before it isn't.
        assert!(10_997 > after && 10_000 < after);
        // A gap under the sample interval asks for the very next sample.
        assert!(after_ts(Some(10_000), Duration::from_millis(500)) < 10_997);
    }
}

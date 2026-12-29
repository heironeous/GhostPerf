//! In-memory ring buffer for "Flight Recorder" mode: retains the last N
//! minutes of samples and events with zero disk writes while idle, ready to be
//! flushed into a retroactive session on demand (`save_buffer`) or when a
//! severe stall occurs.

use std::collections::VecDeque;

use storage::{MetricSample, NewEvent};

/// Hard safety cap on buffered samples so an extreme config (e.g. 100 ms
/// interval × 60 min) can't consume unbounded RAM.
const MAX_RING_SAMPLES: usize = 36_000;
const MAX_RING_EVENTS: usize = 10_000;

#[derive(Debug, Default)]
pub struct FlightRingBuffer {
    samples: VecDeque<MetricSample>,
    /// Monotonic sequence number paired with each buffered event so merging
    /// a follow-up Flight Recorder trigger into an existing session never
    /// duplicates or misses events, even when an event's `ts` is back-dated
    /// (e.g. a stall stamped at onset).
    events: VecDeque<(u64, NewEvent)>,
    last_event_seq: u64,
}

impl FlightRingBuffer {
    pub fn push_sample(&mut self, sample: MetricSample, window_minutes: u32) {
        let now_ts = sample.ts;
        self.samples.push_back(sample);
        self.prune(now_ts, window_minutes);
    }

    /// Appends `event` and returns its monotonic sequence number.
    pub fn push_event(&mut self, event: NewEvent, window_minutes: u32) -> u64 {
        let now_ts = event.ts;
        self.last_event_seq = self.last_event_seq.saturating_add(1);
        let seq = self.last_event_seq;
        self.events.push_back((seq, event));
        let window_ms = i64::from(window_minutes.max(1)) * 60_000;
        let cutoff = now_ts.saturating_sub(window_ms);
        while self.events.front().is_some_and(|(_, e)| e.ts < cutoff)
            || self.events.len() > MAX_RING_EVENTS
        {
            self.events.pop_front();
        }
        seq
    }

    pub fn prune(&mut self, newest_ts: i64, window_minutes: u32) {
        let window_ms = i64::from(window_minutes.max(1)) * 60_000;
        let cutoff = newest_ts.saturating_sub(window_ms);
        while self.samples.front().is_some_and(|s| s.ts < cutoff)
            || self.samples.len() > MAX_RING_SAMPLES
        {
            self.samples.pop_front();
        }
        while self.events.front().is_some_and(|(_, e)| e.ts < cutoff)
            || self.events.len() > MAX_RING_EVENTS
        {
            self.events.pop_front();
        }
    }

    /// Re-applies `window_minutes` against the newest retained sample (used
    /// when `reload` shrinks `flight_recorder_minutes`).
    pub fn prune_to_latest(&mut self, window_minutes: u32) {
        if let Some(newest_ts) = self.samples.back().map(|s| s.ts) {
            self.prune(newest_ts, window_minutes);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn latest_sample_ts(&self) -> Option<i64> {
        self.samples.back().map(|s| s.ts)
    }

    pub fn latest_event_seq(&self) -> u64 {
        self.last_event_seq
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.events.clear();
    }

    /// Snapshots all currently retained samples and events (without clearing
    /// the ring, so a subsequent save still has continuous history), along
    /// with the latest event sequence number included.
    pub fn snapshot(&self) -> (Vec<MetricSample>, Vec<NewEvent>, u64) {
        (
            self.samples.iter().cloned().collect(),
            self.events.iter().map(|(_, e)| e.clone()).collect(),
            self.last_event_seq,
        )
    }

    /// Snapshots only samples newer than `after_sample_ts` and events with
    /// sequence numbers above `after_event_seq`, used when merging a follow-up
    /// Flight Recorder trigger into the previous session without duplicates.
    pub fn snapshot_after(
        &self,
        after_sample_ts: i64,
        after_event_seq: u64,
    ) -> (Vec<MetricSample>, Vec<NewEvent>, u64) {
        (
            self.samples
                .iter()
                .filter(|s| s.ts > after_sample_ts)
                .cloned()
                .collect(),
            self.events
                .iter()
                .filter(|(seq, _)| *seq > after_event_seq)
                .map(|(_, e)| e.clone())
                .collect(),
            self.last_event_seq,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: 10.0,
            cpu_per_core_pct: vec![10.0],
            mem_used_mb: 100.0,
            mem_available_mb: 900.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        }
    }

    #[test]
    fn retains_only_samples_and_events_within_the_time_window() {
        let mut ring = FlightRingBuffer::default();
        ring.push_sample(sample(0), 1);
        ring.push_event(
            NewEvent {
                ts: 5_000,
                kind: "stall".into(),
                value: 80.0,
                detail: None,
            },
            1,
        );
        ring.push_sample(sample(30_000), 1);
        ring.push_sample(sample(70_000), 1); // cutoff = 10_000

        let (samples, events, seq) = ring.snapshot();
        assert_eq!(
            samples.iter().map(|s| s.ts).collect::<Vec<_>>(),
            vec![30_000, 70_000]
        );
        assert!(
            events.is_empty(),
            "old event before cutoff should be pruned"
        );
        assert_eq!(seq, 1);
    }

    #[test]
    fn snapshot_after_returns_only_new_samples_and_events_including_backdated_ones() {
        let mut ring = FlightRingBuffer::default();
        ring.push_sample(sample(1_000), 5);
        ring.push_sample(sample(2_000), 5);
        let first_seq = ring.push_event(
            NewEvent {
                ts: 1_500,
                kind: "stall".into(),
                value: 60.0,
                detail: None,
            },
            5,
        );

        let (_, _, snap_seq) = ring.snapshot();
        assert_eq!(snap_seq, first_seq);

        // New sample arrives, plus a back-dated stall onset before ts=2_000.
        ring.push_sample(sample(3_000), 5);
        let second_seq = ring.push_event(
            NewEvent {
                ts: 1_800,
                kind: "stall".into(),
                value: 90.0,
                detail: None,
            },
            5,
        );

        let (delta_samples, delta_events, next_seq) = ring.snapshot_after(2_000, snap_seq);
        assert_eq!(
            delta_samples.iter().map(|s| s.ts).collect::<Vec<_>>(),
            vec![3_000]
        );
        assert_eq!(delta_events.len(), 1);
        assert_eq!(delta_events[0].ts, 1_800);
        assert_eq!(delta_events[0].value, 90.0);
        assert_eq!(next_seq, second_seq);
    }
}

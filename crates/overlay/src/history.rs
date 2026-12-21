//! Overlay-side ring buffer of recent `(timestamp_ms, values)` readings for
//! painting compact sparklines directly in `readout.rs`.

use std::collections::VecDeque;

use crate::live_reply::{LiveReading, MetricKind, METRIC_COUNT};

#[derive(Debug, Default, Clone)]
pub struct OverlayHistory {
    entries: VecDeque<(i64, [Option<f32>; METRIC_COUNT])>,
}

impl OverlayHistory {
    /// Appends `reading` using `reading.ts` (or `now_ms - reading.age_ms` for
    /// older agents), deduplicating repeated or out-of-order timestamps and
    /// pruning anything older than `window_secs`.
    pub fn push(&mut self, reading: &LiveReading, now_ms: i64, window_secs: u32) {
        let ts = reading
            .ts
            .unwrap_or_else(|| now_ms.saturating_sub(reading.age_ms));
        if self.entries.back().is_some_and(|(last, _)| ts <= *last) {
            return;
        }
        self.entries.push_back((ts, reading.values()));
        self.prune(ts, window_secs);
    }

    pub fn prune(&mut self, newest_ts: i64, window_secs: u32) {
        let window_ms = i64::from(window_secs.max(1)) * 1000;
        let cutoff = newest_ts.saturating_sub(window_ms);
        while self.entries.front().is_some_and(|(ts, _)| *ts < cutoff) {
            self.entries.pop_front();
        }
    }

    pub fn latest_ts(&self) -> Option<i64> {
        self.entries.back().map(|(ts, _)| *ts)
    }

    /// True if any buffered sample in the current window has a value for `kind`.
    pub fn has_any(&self, kind: MetricKind) -> bool {
        let idx = kind as usize;
        self.entries.iter().any(|(_, vals)| vals[idx].is_some())
    }

    /// Returns contiguous polyline segments of `(x_norm in 0.0..=1.0, value)`
    /// over `[newest_ts - window_secs*1000, newest_ts]`.
    ///
    /// Missing readings (`None`) and pauses longer than `max_gap_ms` (e.g.
    /// while the overlay was hidden or the agent was stopped) break the line
    /// into separate segments instead of drawing a misleading bridge or `0`.
    pub fn segments(
        &self,
        kind: MetricKind,
        window_secs: u32,
        max_gap_ms: i64,
    ) -> Vec<Vec<(f32, f32)>> {
        let Some(newest_ts) = self.latest_ts() else {
            return Vec::new();
        };
        let window_ms = (i64::from(window_secs.max(1)) * 1000) as f64;
        let window_start = newest_ts - window_ms as i64;
        let idx = kind as usize;

        let mut segments: Vec<Vec<(f32, f32)>> = Vec::new();
        let mut current: Vec<(f32, f32)> = Vec::new();
        let mut prev_ts: Option<i64> = None;

        for &(ts, ref vals) in &self.entries {
            if ts < window_start {
                continue;
            }
            match vals[idx] {
                Some(v) => {
                    if let Some(prev) = prev_ts {
                        if ts - prev > max_gap_ms && !current.is_empty() {
                            segments.push(std::mem::take(&mut current));
                        }
                    }
                    let x = ((ts - window_start) as f64 / window_ms).clamp(0.0, 1.0) as f32;
                    current.push((x, v));
                    prev_ts = Some(ts);
                }
                None => {
                    if !current.is_empty() {
                        segments.push(std::mem::take(&mut current));
                    }
                    prev_ts = None;
                }
            }
        }
        if !current.is_empty() {
            segments.push(current);
        }
        segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(ts: Option<i64>, age_ms: i64, cpu: f32, gpu: Option<f32>) -> LiveReading {
        LiveReading {
            cpu_pct: cpu,
            mem_used_pct: Some(50.0),
            gpu_pct: gpu,
            cpu_temp_c: None,
            gpu_temp_c: None,
            board_temp_c: None,
            fps: None,
            age_ms,
            ts,
        }
    }

    #[test]
    fn deduplicates_timestamps_and_prunes_beyond_window() {
        let mut h = OverlayHistory::default();
        h.push(&reading(Some(10_000), 0, 10.0, Some(5.0)), 10_000, 10);
        h.push(&reading(Some(10_000), 0, 99.0, Some(5.0)), 10_000, 10); // duplicate ts
        h.push(&reading(Some(15_000), 0, 20.0, Some(10.0)), 15_000, 10);
        h.push(&reading(Some(25_000), 0, 30.0, Some(15.0)), 25_000, 10); // prunes 10_000

        let segs = h.segments(MetricKind::Cpu, 10, 20_000);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].len(), 2);
        assert_eq!(segs[0][0].1, 20.0);
        assert_eq!(segs[0][1].1, 30.0);
    }

    #[test]
    fn breaks_lines_on_missing_values_and_time_gaps() {
        let mut h = OverlayHistory::default();
        h.push(&reading(Some(1_000), 0, 10.0, Some(20.0)), 1_000, 60);
        h.push(&reading(Some(2_000), 0, 15.0, None), 2_000, 60); // missing GPU
        h.push(&reading(Some(3_000), 0, 20.0, Some(40.0)), 3_000, 60);
        h.push(&reading(Some(10_000), 0, 25.0, Some(50.0)), 10_000, 60); // 7 s gap

        // GPU has a None at t=2s AND a 7s gap -> 3 segments (never bridged with 0).
        let gpu_segs = h.segments(MetricKind::Gpu, 60, 2_500);
        assert_eq!(gpu_segs.len(), 3);
        assert_eq!(gpu_segs[0][0].1, 20.0);
        assert_eq!(gpu_segs[1][0].1, 40.0);
        assert_eq!(gpu_segs[2][0].1, 50.0);

        // CPU has no Nones, just the 7s gap -> 2 segments.
        let cpu_segs = h.segments(MetricKind::Cpu, 60, 2_500);
        assert_eq!(cpu_segs.len(), 2);
        assert_eq!(cpu_segs[0].len(), 3);
        assert_eq!(cpu_segs[1].len(), 1);
    }

    #[test]
    fn falls_back_to_now_minus_age_ms_when_ts_missing() {
        let mut h = OverlayHistory::default();
        h.push(&reading(None, 200, 42.0, None), 10_000, 60);
        assert_eq!(h.latest_ts(), Some(9_800));
    }
}

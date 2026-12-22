//! Pure frametime / FPS aggregation over per-PID Present timestamps, split
//! out so all math and foreground-PID selection is unit-tested on every OS.
#![allow(dead_code)]

use std::collections::HashMap;

/// Converts a Windows QPC (`EventHeader.TimeStamp`) counter value to
/// milliseconds using the system's `QueryPerformanceFrequency` ticks/sec.
/// Returns `None` if `ticks <= 0` or `freq <= 0`.
pub fn qpc_to_ms(ticks: i64, freq: i64) -> Option<f64> {
    if ticks <= 0 || freq <= 0 {
        return None;
    }
    Some((ticks as f64) * 1000.0 / (freq as f64))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSummary {
    pub pid: u32,
    pub fps: f32,
    pub frametime_p99_ms: f32,
    pub max_frametime_ms: f32,
    pub frame_count: usize,
}

/// Aggregates Present timestamps (in milliseconds, monotonic) grouped by PID
/// over `elapsed_secs`, preferring `foreground_pid` when it has >= 2 frames
/// and otherwise picking the highest-activity presenting process (ignoring
/// PID 0 / System).
pub fn summarize_presents(
    presents_by_pid: &HashMap<u32, Vec<f64>>,
    foreground_pid: Option<u32>,
    elapsed_secs: f64,
) -> Option<FrameSummary> {
    if elapsed_secs <= 0.0 || presents_by_pid.is_empty() {
        return None;
    }

    let chosen_pid = foreground_pid
        .filter(|pid| *pid > 4 && presents_by_pid.get(pid).is_some_and(|v| v.len() >= 2))
        .or_else(|| {
            presents_by_pid
                .iter()
                .filter(|(&pid, v)| pid > 4 && v.len() >= 2)
                .max_by_key(|(_, v)| v.len())
                .map(|(&pid, _)| pid)
        })?;

    let mut times = presents_by_pid.get(&chosen_pid)?.clone();
    times.sort_by(f64::total_cmp);

    let mut deltas: Vec<f64> = times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&d| d > 0.1 && d < 10_000.0)
        .collect();
    if deltas.is_empty() {
        return None;
    }

    deltas.sort_by(f64::total_cmp);
    let mean_ms = deltas.iter().sum::<f64>() / deltas.len() as f64;
    let fps = if mean_ms > 0.0 {
        (1000.0 / mean_ms) as f32
    } else {
        (times.len() as f64 / elapsed_secs) as f32
    };
    let p99_idx = ((deltas.len() as f64 * 0.99).ceil() as usize)
        .saturating_sub(1)
        .min(deltas.len() - 1);
    let frametime_p99_ms = deltas[p99_idx] as f32;
    let max_frametime_ms = *deltas.last().unwrap() as f32;

    Some(FrameSummary {
        pid: chosen_pid,
        fps,
        frametime_p99_ms,
        max_frametime_ms,
        frame_count: times.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_fps_p99_and_max_frametime_with_hitch() {
        let mut by_pid = HashMap::new();
        // 60 frames: 58 frames at 16.0 ms + 1 hitch at 85.0 ms.
        let mut ts = 0.0;
        let mut frames = vec![ts];
        for i in 0..59 {
            ts += if i == 30 { 85.0 } else { 16.0 };
            frames.push(ts);
        }
        by_pid.insert(4242, frames);

        let s = summarize_presents(&by_pid, Some(4242), 1.0).unwrap();
        assert_eq!(s.pid, 4242);
        assert!(s.fps > 55.0 && s.fps < 61.0, "fps={}", s.fps);
        assert!((s.frametime_p99_ms - 85.0).abs() < 0.01);
        assert!((s.max_frametime_ms - 85.0).abs() < 0.01);
    }

    #[test]
    fn prefers_foreground_pid_and_falls_back_to_busiest_presenter() {
        let mut by_pid = HashMap::new();
        by_pid.insert(100, vec![0.0, 10.0, 20.0, 30.0, 40.0]);
        by_pid.insert(200, vec![0.0, 16.6, 33.2]);

        let fg = summarize_presents(&by_pid, Some(200), 1.0).unwrap();
        assert_eq!(fg.pid, 200);

        // Foreground window didn't present (e.g. launcher/chat) -> busiest presenter.
        let fallback = summarize_presents(&by_pid, Some(999), 1.0).unwrap();
        assert_eq!(fallback.pid, 100);
    }

    #[test]
    fn returns_none_when_fewer_than_two_frames() {
        let mut by_pid = HashMap::new();
        by_pid.insert(100, vec![10.0]);
        assert_eq!(summarize_presents(&by_pid, Some(100), 1.0), None);
    }

    #[test]
    fn qpc_to_ms_converts_ticks_accurately_and_rejects_invalid_inputs() {
        // 10 MHz QPC clock (standard on modern x86_64 Windows): 166_667 ticks ≈ 16.6667 ms.
        let ms = qpc_to_ms(166_667, 10_000_000).unwrap();
        assert!((ms - 16.6667).abs() < 1e-4, "ms={ms}");
        assert_eq!(qpc_to_ms(0, 10_000_000), None);
        assert_eq!(qpc_to_ms(100, 0), None);
        assert_eq!(qpc_to_ms(-5, 10_000_000), None);
    }
}

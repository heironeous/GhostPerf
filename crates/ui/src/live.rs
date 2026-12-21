//! Merging what a live view reads from the database with what the agent
//! still has buffered (Phase 7), kept out of the egui code so it's testable
//! without a GUI or an agent.
//!
//! A recording session's data reaches the UI two ways: rows the agent has
//! flushed to the database, and its `tail` reply (`storage::PendingData`)
//! for what it hasn't flushed yet. The two overlap whenever a flush lands
//! between them, so everything here de-duplicates.
//!
//! Order matters for not losing samples: `tail` must be fetched *before*
//! the database is read. A sample is either still buffered when `tail` is
//! answered, or flushed before that, and so on disk by the time of the
//! database read. Reading the database first leaves a gap: a flush between
//! the two empties the buffer, `tail` then returns only newer samples, and
//! the next database read starts after those, skipping the flushed batch for
//! good. `AgentLink` fetches `tail` in the background and the view reads the
//! database when it picks the result up, which keeps that order.

use storage::{Event, MetricSample, NewEvent, SessionSummary};

/// Now, in the epoch milliseconds every `ts` is stored in: for the running
/// duration of a session that hasn't ended.
pub fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// How much a live view's charts show while following: the trailing window,
/// in seconds.
pub const FOLLOW_WINDOW_SECS: f64 = 300.0;

/// The x range (seconds since the session started) for following, given
/// the newest sample's x: the last `window` seconds, ending at the newest
/// sample. A session shorter than that is shown whole, so it fills the
/// chart instead of being squeezed into its left edge.
pub fn follow_range(latest_x: f64, window: f64) -> (f64, f64) {
    let lo = (latest_x - window).max(0.0);
    // Never an empty range: egui_plot would ignore it.
    (lo, latest_x.max(lo + 1.0))
}

/// Whether a chart's x range after it was drawn (`got`) differs from what
/// following set (`set`): egui_plot applies the user's pan or zoom on top
/// of the range it was given, so a difference means the user moved it.
pub fn bounds_moved(set: (f64, f64), got: (f64, f64)) -> bool {
    let eps = (set.1 - set.0).abs() * 1e-6 + 1e-9;
    (got.0 - set.0).abs() > eps || (got.1 - set.1).abs() > eps
}

/// New samples from both sources, newer than `last_ts` (the newest the view
/// already has, `None` if it has none), oldest first, each timestamp once.
pub fn merge_new_samples(
    last_ts: Option<i64>,
    from_db: Vec<MetricSample>,
    from_tail: Vec<MetricSample>,
) -> Vec<MetricSample> {
    let mut new: Vec<MetricSample> = from_db
        .into_iter()
        .chain(from_tail)
        .filter(|s| last_ts.is_none_or(|last| s.ts > last))
        .collect();
    // Stable, and the database's copy comes first: either is fine, they're
    // the same sample.
    new.sort_by_key(|s| s.ts);
    new.dedup_by_key(|s| s.ts);
    new
}

/// The agent's buffered events that aren't on disk yet, as `Event`s (id 0:
/// they have none until written) so the charts draw them like any other. An
/// event matching one already read from the database is the same event,
/// flushed between the two reads.
pub fn pending_events(session_id: i64, buffered: &[NewEvent], persisted: &[Event]) -> Vec<Event> {
    buffered
        .iter()
        .filter(|b| !persisted.iter().any(|p| same_event(p, b)))
        .map(|b| Event {
            id: 0,
            session_id,
            ts: b.ts,
            kind: b.kind.clone(),
            value: b.value,
            detail: b.detail.clone(),
        })
        .collect()
}

/// A recording session's list summary (computed in SQL from what's on
/// disk) with the agent's unflushed samples and events added, so the live
/// session list's figures move every second rather than every flush.
/// Samples not newer than `summary.last_sample_ts` are already counted and
/// skipped; the caller makes sure `events` aren't on disk yet (see
/// `SessionsView`).
pub fn with_pending(
    summary: &SessionSummary,
    samples: &[MetricSample],
    events: &[NewEvent],
) -> SessionSummary {
    let mut out = summary.clone();
    let new: Vec<&MetricSample> = samples
        .iter()
        .filter(|s| summary.last_sample_ts.is_none_or(|last| s.ts > last))
        .collect();
    if !new.is_empty() {
        let n_old = summary.sample_count as f64;
        let n_new = new.len() as f64;
        let sum_new: f64 = new.iter().map(|s| s.cpu_pct as f64).sum();
        out.avg_cpu_pct =
            Some((summary.avg_cpu_pct.unwrap_or(0.0) * n_old + sum_new) / (n_old + n_new));
        out.sample_count += new.len() as i64;
        out.last_sample_ts = new.iter().map(|s| s.ts).max();
        for s in &new {
            out.peak_cpu_pct = max_opt(out.peak_cpu_pct, Some(s.cpu_pct as f64));
            out.peak_mem_used_mb = max_opt(out.peak_mem_used_mb, Some(s.mem_used_mb as f64));
            out.peak_mem_used_pct = max_opt(out.peak_mem_used_pct, s.mem_used_pct().map(f64::from));
            for t in &s.temps {
                match out.peak_temps.iter_mut().find(|(kind, _)| *kind == t.kind) {
                    Some((_, peak)) => *peak = peak.max(t.celsius as f64),
                    None => out.peak_temps.push((t.kind, t.celsius as f64)),
                }
            }
        }
        // Hottest first, as the SQL orders them.
        out.peak_temps.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    for e in events {
        match out
            .event_counts
            .iter_mut()
            .find(|(kind, _)| *kind == e.kind)
        {
            Some((_, count)) => *count += 1,
            None => out.event_counts.push((e.kind.clone(), 1)),
        }
    }
    out
}

fn max_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn same_event(p: &Event, b: &NewEvent) -> bool {
    p.ts == b.ts && p.kind == b.kind && p.value == b.value && p.detail == b.detail
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: 0.0,
            cpu_per_core_pct: Vec::new(),
            mem_used_mb: 0.0,
            mem_available_mb: 0.0,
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

    fn ts(samples: &[MetricSample]) -> Vec<i64> {
        samples.iter().map(|s| s.ts).collect()
    }

    #[test]
    fn samples_from_both_sources_merge_in_order_without_repeats() {
        // A flush landed between the two reads: 3 and 4 are in both.
        let merged = merge_new_samples(
            Some(2),
            vec![sample(3), sample(4)],
            vec![sample(3), sample(4), sample(5)],
        );
        assert_eq!(ts(&merged), [3, 4, 5]);
    }

    #[test]
    fn samples_the_view_already_has_are_dropped() {
        let merged = merge_new_samples(Some(5), vec![sample(4)], vec![sample(5), sample(6)]);
        assert_eq!(ts(&merged), [6]);
        // A view that has nothing yet takes everything.
        let merged = merge_new_samples(None, vec![sample(1)], vec![sample(2)]);
        assert_eq!(ts(&merged), [1, 2]);
    }

    /// The gap the module doc warns about doesn't arise when `tail` comes
    /// first: whatever a flush moved out of the buffer is in the database.
    #[test]
    fn a_flush_between_tail_and_the_database_read_loses_nothing() {
        // `tail` answered with 11..=12 still buffered; then the agent flushed
        // them, took sample 13, and the database read saw 11..=12.
        let merged = merge_new_samples(
            Some(10),
            vec![sample(11), sample(12)],
            vec![sample(11), sample(12)],
        );
        assert_eq!(ts(&merged), [11, 12]);
        // Next round: 13 arrives through `tail`.
        let merged = merge_new_samples(Some(12), Vec::new(), vec![sample(13)]);
        assert_eq!(ts(&merged), [13]);
    }

    #[test]
    fn following_shows_the_trailing_window_or_the_whole_short_session() {
        assert_eq!(follow_range(1000.0, 300.0), (700.0, 1000.0));
        assert_eq!(follow_range(120.0, 300.0), (0.0, 120.0));
        // Just started: one sample at x = 0.4.
        assert_eq!(follow_range(0.4, 300.0), (0.0, 1.0));
    }

    #[test]
    fn only_a_real_change_in_range_counts_as_the_user_moving_it() {
        let set = (700.0, 1000.0);
        assert!(!bounds_moved(set, set));
        assert!(!bounds_moved(set, (700.0 + 1e-7, 1000.0)), "float noise");
        assert!(bounds_moved(set, (650.0, 950.0)), "panned");
        assert!(bounds_moved(set, (800.0, 900.0)), "zoomed");
    }

    #[test]
    fn a_summary_with_pending_data_counts_each_sample_once() {
        use storage::{SensorKind, TempReading};
        let summary = SessionSummary {
            sample_count: 2,
            avg_cpu_pct: Some(10.0),
            peak_cpu_pct: Some(15.0),
            peak_mem_used_mb: Some(1000.0),
            peak_mem_used_pct: Some(25.0),
            event_counts: vec![("stall".into(), 1)],
            peak_temps: vec![(SensorKind::Gpu, 50.0)],
            last_sample_ts: Some(2),
        };
        let mut hot = sample(3);
        hot.cpu_pct = 40.0;
        hot.mem_used_mb = 2000.0;
        hot.mem_available_mb = 2000.0;
        hot.temps = vec![
            TempReading {
                sensor: "GPU".into(),
                kind: SensorKind::Gpu,
                celsius: 61.0,
            },
            TempReading {
                sensor: "ACPI".into(),
                kind: SensorKind::Board,
                celsius: 28.0,
            },
        ];
        let mut already_counted = sample(2);
        already_counted.cpu_pct = 99.0;
        let events = [NewEvent {
            ts: 3,
            kind: "cpu_spike".into(),
            value: 40.0,
            detail: None,
        }];

        let merged = with_pending(&summary, &[already_counted, hot], &events);
        assert_eq!(merged.sample_count, 3);
        assert_eq!(merged.last_sample_ts, Some(3));
        assert_eq!(merged.avg_cpu_pct, Some(20.0)); // (10 + 10 + 40) / 3
        assert_eq!(
            merged.peak_cpu_pct,
            Some(40.0),
            "sample 2 was already counted"
        );
        assert_eq!(merged.peak_mem_used_mb, Some(2000.0));
        assert_eq!(merged.peak_mem_used_pct, Some(50.0));
        assert_eq!(
            merged.peak_temps,
            vec![(SensorKind::Gpu, 61.0), (SensorKind::Board, 28.0)]
        );
        let mut counts = merged.event_counts.clone();
        counts.sort();
        assert_eq!(
            counts,
            vec![("cpu_spike".to_string(), 1), ("stall".to_string(), 1)]
        );
        // Nothing pending: unchanged.
        assert_eq!(
            with_pending(&summary, &[], &[]).sample_count,
            summary.sample_count
        );
    }

    #[test]
    fn a_summary_with_no_samples_on_disk_yet_takes_the_pending_ones() {
        let empty = SessionSummary {
            sample_count: 0,
            avg_cpu_pct: None,
            peak_cpu_pct: None,
            peak_mem_used_mb: None,
            peak_mem_used_pct: None,
            event_counts: Vec::new(),
            peak_temps: Vec::new(),
            last_sample_ts: None,
        };
        let mut s = sample(1);
        s.cpu_pct = 8.0;
        let merged = with_pending(&empty, &[s], &[]);
        assert_eq!(merged.sample_count, 1);
        assert_eq!(merged.avg_cpu_pct, Some(8.0));
        assert_eq!(merged.peak_mem_used_pct, None, "no memory figures");
    }

    #[test]
    fn buffered_events_already_on_disk_are_not_shown_twice() {
        let new = |ts, kind: &str| NewEvent {
            ts,
            kind: kind.into(),
            value: 90.0,
            detail: None,
        };
        let persisted = vec![Event {
            id: 7,
            session_id: 1,
            ts: 100,
            kind: "cpu_spike".into(),
            value: 90.0,
            detail: None,
        }];
        let pending = pending_events(1, &[new(100, "cpu_spike"), new(200, "stall")], &persisted);
        assert_eq!(pending.len(), 1);
        assert_eq!(
            (pending[0].id, pending[0].ts, pending[0].kind.as_str()),
            (0, 200, "stall")
        );
    }
}

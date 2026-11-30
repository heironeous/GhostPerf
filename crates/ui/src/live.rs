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

use storage::{Event, MetricSample, NewEvent};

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

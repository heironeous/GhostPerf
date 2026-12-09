//! Per-process CPU normalization and aggregation.
//!
//! `ProcessSample::cpu_pct` (see `storage`) is per-core: `sysinfo`'s
//! `Process::cpu_usage()`, where 100% means one full core saturated, so a
//! single-threaded process pegging a core on a 20-core machine reads
//! ~100% while the session-wide `MetricSample::cpu_pct` for the same
//! instant reads ~5%. Charting or comparing the two as-is is misleading
//! (see TODO.md Phase 1's open item on this). Rather than changing what's
//! stored (that would retroactively change the meaning of already-recorded
//! rows), the UI normalizes to the same whole-machine scale at display
//! time, dividing by the logical core count recorded in the *same* sample
//! (`MetricSample::cpu_per_core_pct.len()`) rather than a session-wide
//! constant, since nothing stops that count from changing between samples
//! (CPU hot-add, or a VM resize) even though it never has in practice yet.

use std::cmp::Ordering;

use storage::MetricSample;

/// `proc_cpu_pct` (per-core scale) converted to whole-machine scale. Returns
/// the input unchanged if `logical_cores` is `0` (e.g. an empty/corrupt
/// sample) rather than dividing by zero.
pub fn normalize_cpu_pct(proc_cpu_pct: f32, logical_cores: usize) -> f32 {
    if logical_cores == 0 {
        proc_cpu_pct
    } else {
        proc_cpu_pct / logical_cores as f32
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessAgg {
    pub pid: u32,
    pub name: String,
    pub sample_count: usize,
    /// Whole-machine-normalized average/peak CPU over the samples this
    /// process appeared in (not the whole window — a short-lived process
    /// isn't penalized for samples before it existed).
    pub avg_cpu_pct: f32,
    pub peak_cpu_pct: f32,
    pub peak_mem_mb: f32,
    /// Last-seen minus first-seen memory (MB) across the window; positive
    /// values highlight growth/leaks.
    pub mem_delta_mb: f32,
    /// Peak per-sample combined disk read + write bytes/sec.
    pub peak_disk_bps: f64,
    pub peak_handle_count: Option<u32>,
    /// Last-seen minus first-seen handle count (`None` unless at least two
    /// handle counts were observed in the window).
    pub handle_delta: Option<i64>,
    pub peak_thread_count: Option<u32>,
    /// Last-seen minus first-seen thread count (`None` unless at least two
    /// thread counts were observed in the window).
    pub thread_delta: Option<i64>,
}

/// Sort key for the session detail view's Processes table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSort {
    Name,
    AvgCpu,
    PeakCpu,
    PeakMem,
    MemDelta,
    PeakDisk,
    Handles,
    HandleDelta,
    Threads,
    ThreadDelta,
    Pid,
}

impl ProcessSort {
    /// Numeric columns default to descending (biggest hogs/leaks first);
    /// alphabetical names default to ascending.
    pub fn default_descending(self) -> bool {
        !matches!(self, ProcessSort::Name)
    }
}

pub fn sort_processes(rows: &mut [ProcessAgg], key: ProcessSort, descending: bool) {
    rows.sort_by(|a, b| {
        let ord = match key {
            ProcessSort::Name => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase()),
            ProcessSort::AvgCpu => a.avg_cpu_pct.total_cmp(&b.avg_cpu_pct),
            ProcessSort::PeakCpu => a.peak_cpu_pct.total_cmp(&b.peak_cpu_pct),
            ProcessSort::PeakMem => a.peak_mem_mb.total_cmp(&b.peak_mem_mb),
            ProcessSort::MemDelta => a.mem_delta_mb.total_cmp(&b.mem_delta_mb),
            ProcessSort::PeakDisk => a.peak_disk_bps.total_cmp(&b.peak_disk_bps),
            ProcessSort::Handles => cmp_opt(a.peak_handle_count, b.peak_handle_count),
            ProcessSort::HandleDelta => cmp_opt(a.handle_delta, b.handle_delta),
            ProcessSort::Threads => cmp_opt(a.peak_thread_count, b.peak_thread_count),
            ProcessSort::ThreadDelta => cmp_opt(a.thread_delta, b.thread_delta),
            ProcessSort::Pid => a.pid.cmp(&b.pid),
        };
        let ord = if descending { ord.reverse() } else { ord };
        ord.then_with(|| b.peak_cpu_pct.total_cmp(&a.peak_cpu_pct))
            .then_with(|| a.pid.cmp(&b.pid))
    });
}

fn cmp_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
    a.cmp(&b)
}

struct Acc {
    agg: ProcessAgg,
    first_mem_mb: f32,
    last_mem_mb: f32,
    first_handles: Option<u32>,
    last_handles: Option<u32>,
    handle_samples: usize,
    first_threads: Option<u32>,
    last_threads: Option<u32>,
    thread_samples: usize,
}

/// Aggregates the top-process snapshots across `samples` into one row per
/// `(pid, name)`, restricted to samples with `ts` in `[range.0, range.1]`
/// when `range` is `Some` (the session detail view's brush-selected window).
/// A pid can be reused by an unrelated process over a long session, so pid
/// alone isn't a stable identity — pairing it with the name is enough to
/// avoid merging two different processes without needing a real start-time
/// based identity.
pub fn aggregate_processes(samples: &[MetricSample], range: Option<(i64, i64)>) -> Vec<ProcessAgg> {
    let mut by_key: Vec<(u32, String, Acc)> = Vec::new();

    for sample in samples {
        if let Some((start, end)) = range {
            if sample.ts < start || sample.ts > end {
                continue;
            }
        }
        let cores = sample.cpu_per_core_pct.len();
        for p in &sample.top_processes {
            let normalized = normalize_cpu_pct(p.cpu_pct, cores);
            let disk_bps = p.disk_read_bps + p.disk_write_bps;
            match by_key
                .iter_mut()
                .find(|(pid, name, _)| *pid == p.pid && name == &p.name)
            {
                Some((_, _, acc)) => {
                    acc.agg.sample_count += 1;
                    acc.agg.avg_cpu_pct += normalized;
                    acc.agg.peak_cpu_pct = acc.agg.peak_cpu_pct.max(normalized);
                    acc.agg.peak_mem_mb = acc.agg.peak_mem_mb.max(p.mem_mb);
                    acc.agg.peak_disk_bps = acc.agg.peak_disk_bps.max(disk_bps);
                    acc.agg.peak_handle_count =
                        max_option(acc.agg.peak_handle_count, p.handle_count);
                    acc.agg.peak_thread_count =
                        max_option(acc.agg.peak_thread_count, p.thread_count);
                    acc.last_mem_mb = p.mem_mb;
                    if let Some(h) = p.handle_count {
                        if acc.first_handles.is_none() {
                            acc.first_handles = Some(h);
                        }
                        acc.last_handles = Some(h);
                        acc.handle_samples += 1;
                    }
                    if let Some(t) = p.thread_count {
                        if acc.first_threads.is_none() {
                            acc.first_threads = Some(t);
                        }
                        acc.last_threads = Some(t);
                        acc.thread_samples += 1;
                    }
                }
                None => {
                    by_key.push((
                        p.pid,
                        p.name.clone(),
                        Acc {
                            agg: ProcessAgg {
                                pid: p.pid,
                                name: p.name.clone(),
                                sample_count: 1,
                                avg_cpu_pct: normalized,
                                peak_cpu_pct: normalized,
                                peak_mem_mb: p.mem_mb,
                                mem_delta_mb: 0.0,
                                peak_disk_bps: disk_bps,
                                peak_handle_count: p.handle_count,
                                handle_delta: None,
                                peak_thread_count: p.thread_count,
                                thread_delta: None,
                            },
                            first_mem_mb: p.mem_mb,
                            last_mem_mb: p.mem_mb,
                            first_handles: p.handle_count,
                            last_handles: p.handle_count,
                            handle_samples: usize::from(p.handle_count.is_some()),
                            first_threads: p.thread_count,
                            last_threads: p.thread_count,
                            thread_samples: usize::from(p.thread_count.is_some()),
                        },
                    ));
                }
            }
        }
    }

    by_key
        .into_iter()
        .map(|(_, _, mut acc)| {
            acc.agg.avg_cpu_pct /= acc.agg.sample_count as f32;
            acc.agg.mem_delta_mb = acc.last_mem_mb - acc.first_mem_mb;
            if acc.handle_samples >= 2 {
                if let (Some(first), Some(last)) = (acc.first_handles, acc.last_handles) {
                    acc.agg.handle_delta = Some(i64::from(last) - i64::from(first));
                }
            }
            if acc.thread_samples >= 2 {
                if let (Some(first), Some(last)) = (acc.first_threads, acc.last_threads) {
                    acc.agg.thread_delta = Some(i64::from(last) - i64::from(first));
                }
            }
            acc.agg
        })
        .collect()
}

fn max_option(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::ProcessSample;

    fn proc(pid: u32, name: &str, cpu_pct: f32, mem_mb: f32) -> ProcessSample {
        ProcessSample {
            pid,
            name: name.to_string(),
            cpu_pct,
            mem_mb,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            handle_count: None,
            thread_count: None,
        }
    }

    fn sample(ts: i64, cores: usize, procs: Vec<ProcessSample>) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: 0.0,
            cpu_per_core_pct: vec![0.0; cores],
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
            top_processes: procs,
        }
    }

    #[test]
    fn normalize_divides_by_core_count() {
        // 111.2% on one core of a 20-core machine is ~5.6% of the whole
        // machine (the real case from TODO.md's Phase 1 note: Code.exe at
        // 111.2% while the system total read 24.1%).
        assert!((normalize_cpu_pct(111.2, 20) - 5.56).abs() < 0.001);
        assert_eq!(normalize_cpu_pct(50.0, 1), 50.0);
    }

    #[test]
    fn normalize_with_zero_cores_passes_through() {
        assert_eq!(normalize_cpu_pct(42.0, 0), 42.0);
    }

    #[test]
    fn aggregates_avg_and_peak_across_samples() {
        let samples = vec![
            sample(1, 4, vec![proc(10, "code.exe", 40.0, 100.0)]),
            sample(2, 4, vec![proc(10, "code.exe", 80.0, 200.0)]),
        ];
        let agg = aggregate_processes(&samples, None);
        assert_eq!(agg.len(), 1);
        let p = &agg[0];
        assert_eq!(p.sample_count, 2);
        // normalized: 10.0 and 20.0 -> avg 15.0, peak 20.0
        assert_eq!(p.avg_cpu_pct, 15.0);
        assert_eq!(p.peak_cpu_pct, 20.0);
        assert_eq!(p.peak_mem_mb, 200.0);
    }

    #[test]
    fn same_pid_different_name_is_a_different_process() {
        let samples = vec![
            sample(1, 2, vec![proc(10, "old.exe", 10.0, 50.0)]),
            sample(2, 2, vec![proc(10, "new.exe", 20.0, 60.0)]),
        ];
        let agg = aggregate_processes(&samples, None);
        assert_eq!(agg.len(), 2);
    }

    #[test]
    fn range_filters_to_selected_window() {
        let samples = vec![
            sample(1, 1, vec![proc(10, "a.exe", 10.0, 1.0)]),
            sample(100, 1, vec![proc(10, "a.exe", 90.0, 1.0)]),
        ];
        let agg = aggregate_processes(&samples, Some((0, 50)));
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0].sample_count, 1);
        assert_eq!(agg[0].peak_cpu_pct, 10.0);
    }

    #[test]
    fn short_lived_process_is_not_penalized_for_samples_before_it_existed() {
        let samples = vec![
            sample(1, 1, vec![]),
            sample(2, 1, vec![proc(10, "late.exe", 50.0, 1.0)]),
        ];
        let agg = aggregate_processes(&samples, None);
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0].sample_count, 1);
        assert_eq!(agg[0].avg_cpu_pct, 50.0);
        assert_eq!(agg[0].mem_delta_mb, 0.0);
        assert_eq!(agg[0].handle_delta, None);
    }

    #[test]
    fn tracks_memory_handle_thread_deltas_and_peak_disk() {
        let mut p1 = proc(10, "leaker.exe", 5.0, 200.0);
        p1.handle_count = Some(500);
        p1.thread_count = Some(10);
        p1.disk_read_bps = 1_000.0;
        p1.disk_write_bps = 500.0;

        let mut p2 = proc(10, "leaker.exe", 5.0, 650.0);
        p2.handle_count = Some(1250);
        p2.thread_count = Some(18);
        p2.disk_read_bps = 2_000.0;
        p2.disk_write_bps = 3_000.0;

        let agg = aggregate_processes(&[sample(1, 1, vec![p1]), sample(2, 1, vec![p2])], None);
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0].mem_delta_mb, 450.0);
        assert_eq!(agg[0].handle_delta, Some(750));
        assert_eq!(agg[0].thread_delta, Some(8));
        assert_eq!(agg[0].peak_disk_bps, 5_000.0);
    }

    #[test]
    fn sort_processes_orders_by_requested_column_and_direction() {
        let mut a = proc(1, "zeta.exe", 10.0, 100.0);
        a.handle_count = Some(100);
        let mut a2 = proc(1, "zeta.exe", 10.0, 600.0);
        a2.handle_count = Some(900);

        let mut b = proc(2, "alpha.exe", 80.0, 300.0);
        b.handle_count = Some(400);
        let mut b2 = proc(2, "alpha.exe", 80.0, 250.0);
        b2.handle_count = Some(350);

        let mut rows = aggregate_processes(
            &[sample(1, 1, vec![a, b]), sample(2, 1, vec![a2, b2])],
            None,
        );

        sort_processes(&mut rows, ProcessSort::Name, false);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [2, 1]);

        sort_processes(&mut rows, ProcessSort::MemDelta, true);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [1, 2]);

        sort_processes(&mut rows, ProcessSort::HandleDelta, true);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [1, 2]);

        sort_processes(&mut rows, ProcessSort::PeakCpu, true);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [2, 1]);
    }
}

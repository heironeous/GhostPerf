use std::collections::HashSet;
use std::time::Instant;

use storage::{MetricSample, ProcessSample};
use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Networks, ProcessRefreshKind, RefreshKind, System,
};

use crate::fps::FpsTracker;
use crate::platform::PlatformCounters;

/// Owns the sysinfo handles and the previous-tick state needed to turn
/// cumulative counters into per-second rates.
pub struct Sampler {
    sys: System,
    networks: Networks,
    platform: PlatformCounters,
    fps: FpsTracker,
    top_n: usize,
    last_tick: Instant,
}

/// Only the process fields `Sampler::sample` actually reads (CPU, memory,
/// disk I/O — names are populated unconditionally). Skipping env vars,
/// command lines, exe paths, working dirs, and users avoids a pile of
/// per-process syscalls on every tick.
fn process_refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::new()
        .with_cpu()
        .with_memory()
        .with_disk_usage()
}

impl Sampler {
    pub fn new(top_n: usize, etw_fps_enabled: bool) -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::new()
                .with_cpu(CpuRefreshKind::new().with_cpu_usage())
                .with_memory(MemoryRefreshKind::everything())
                .with_processes(process_refresh_kind()),
        );
        let networks = Networks::new_with_refreshed_list();
        Self {
            sys,
            networks,
            platform: PlatformCounters::new(),
            fps: FpsTracker::new(etw_fps_enabled),
            top_n,
            last_tick: Instant::now(),
        }
    }

    /// How many processes the next sample keeps (`top_n_processes`, which
    /// a `reload` can change mid-session).
    pub fn set_top_n(&mut self, top_n: usize) {
        self.top_n = top_n;
    }

    pub fn set_etw_fps_enabled(&mut self, enabled: bool) {
        self.fps.set_enabled(enabled);
    }

    /// Resets every rate baseline to now and discards the result: sysinfo's
    /// CPU, per-process CPU and disk deltas, network byte deltas, PDH rate
    /// counters, and `last_tick`. Called when recording starts (see
    /// `sampling_loop`), because nothing refreshes these while idle, so
    /// without it a session's first sample averages over the whole idle gap
    /// since the previous session's last sample.
    pub fn prime(&mut self) {
        let _ = self.sample(0);
    }

    /// Take one sample. Call this on a fixed interval; the very first call
    /// after construction may report 0 for rate-based fields since there is
    /// no prior tick to diff against.
    pub fn sample(&mut self, ts_millis: i64) -> MetricSample {
        let elapsed_secs = self.last_tick.elapsed().as_secs_f64().max(0.001);
        self.last_tick = Instant::now();

        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys
            .refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, process_refresh_kind());
        self.networks.refresh();

        let cpu_pct = self.sys.global_cpu_usage();
        let cpu_per_core_pct: Vec<f32> = self.sys.cpus().iter().map(|c| c.cpu_usage()).collect();
        let mem_used_mb = self.sys.used_memory() as f32 / (1024.0 * 1024.0);
        let mem_available_mb = self.sys.available_memory() as f32 / (1024.0 * 1024.0);

        let (mut disk_read, mut disk_write): (u64, u64) = (0, 0);
        let mut process_samples: Vec<ProcessSample> =
            Vec::with_capacity(self.sys.processes().len());
        for (pid, proc_) in self.sys.processes() {
            let disk_usage = proc_.disk_usage();
            disk_read += disk_usage.read_bytes;
            disk_write += disk_usage.written_bytes;
            process_samples.push(ProcessSample {
                pid: pid.as_u32(),
                name: proc_.name().to_string_lossy().into_owned(),
                cpu_pct: proc_.cpu_usage(),
                mem_mb: proc_.memory() as f32 / (1024.0 * 1024.0),
                disk_read_bps: disk_usage.read_bytes as f64 / elapsed_secs,
                disk_write_bps: disk_usage.written_bytes as f64 / elapsed_secs,
                handle_count: None,
                thread_count: None,
            });
        }
        let mut process_samples = select_top_processes(process_samples, self.top_n);

        let (mut net_rx, mut net_tx) = (0u64, 0u64);
        for (_iface, data) in self.networks.iter() {
            net_rx += data.received();
            net_tx += data.transmitted();
        }

        // System-wide counters first: on Windows this also refreshes the
        // thread-count snapshot that `handle_count`/`thread_count` read
        // below, via a single toolhelp call rather than one per process.
        let sys_counters = self.platform.sample_system(elapsed_secs);

        // Handle/thread counts cost a syscall per process (handle count) or
        // a cache lookup (thread count), so they're only filled in for the
        // top-N processes that survive truncation, not all of them.
        for p in &mut process_samples {
            p.handle_count = self.platform.handle_count(p.pid);
            p.thread_count = self.platform.thread_count(p.pid);
        }

        let frame_summary = self.fps.take_summary(elapsed_secs);

        MetricSample {
            ts: ts_millis,
            cpu_pct,
            cpu_per_core_pct,
            mem_used_mb,
            mem_available_mb,
            disk_read_bps: disk_read as f64 / elapsed_secs,
            disk_write_bps: disk_write as f64 / elapsed_secs,
            net_rx_bps: net_rx as f64 / elapsed_secs,
            net_tx_bps: net_tx as f64 / elapsed_secs,
            context_switches_per_sec: sys_counters.context_switches_per_sec,
            page_faults_per_sec: sys_counters.page_faults_per_sec,
            gpu_pct: sys_counters.gpu_pct,
            disk_queue_len: sys_counters.disk_queue_len,
            temps: sys_counters.temps,
            cpu_perf: sys_counters.cpu_perf,
            fps: frame_summary.map(|f| f.fps),
            frametime_p99_ms: frame_summary.map(|f| f.frametime_p99_ms),
            top_processes: process_samples,
        }
    }
}

/// Keeps the union of the top `top_n` processes by CPU, top `top_n` by memory,
/// and top `top_n` by active disk I/O (`read + write > 0`), deduplicated by
/// PID and sorted by CPU descending. Without memory and disk criteria, a
/// low-CPU memory/handle leaker or a process saturating the disk queue would
/// never appear in `top_processes`.
fn select_top_processes(all: Vec<ProcessSample>, top_n: usize) -> Vec<ProcessSample> {
    if top_n == 0 || all.is_empty() {
        return Vec::new();
    }

    let mut chosen: HashSet<usize> = HashSet::new();

    let mut by_cpu: Vec<usize> = (0..all.len()).collect();
    by_cpu.sort_by(|&a, &b| all[b].cpu_pct.total_cmp(&all[a].cpu_pct));
    chosen.extend(by_cpu.into_iter().take(top_n));

    let mut by_mem: Vec<usize> = (0..all.len()).collect();
    by_mem.sort_by(|&a, &b| all[b].mem_mb.total_cmp(&all[a].mem_mb));
    chosen.extend(by_mem.into_iter().take(top_n));

    let mut by_disk: Vec<usize> = (0..all.len())
        .filter(|&i| all[i].disk_read_bps + all[i].disk_write_bps > 0.0)
        .collect();
    by_disk.sort_by(|&a, &b| {
        let da = all[a].disk_read_bps + all[a].disk_write_bps;
        let db = all[b].disk_read_bps + all[b].disk_write_bps;
        db.total_cmp(&da)
    });
    chosen.extend(by_disk.into_iter().take(top_n));

    let mut seen_pids: HashSet<u32> = HashSet::with_capacity(chosen.len());
    let mut selected: Vec<ProcessSample> = all
        .into_iter()
        .enumerate()
        .filter(|(i, p)| chosen.contains(i) && seen_pids.insert(p.pid))
        .map(|(_, p)| p)
        .collect();

    selected.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct));
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_sample(pid: u32, cpu: f32, mem: f32, disk_r: f64, disk_w: f64) -> ProcessSample {
        ProcessSample {
            pid,
            name: format!("p{pid}.exe"),
            cpu_pct: cpu,
            mem_mb: mem,
            disk_read_bps: disk_r,
            disk_write_bps: disk_w,
            handle_count: None,
            thread_count: None,
        }
    }

    #[test]
    fn select_top_processes_keeps_cpu_memory_and_disk_hogs_without_duplicates() {
        let all = vec![
            proc_sample(1, 80.0, 50.0, 0.0, 0.0),         // CPU hog
            proc_sample(2, 0.1, 8000.0, 0.0, 0.0),        // Memory leaker (low CPU)
            proc_sample(3, 0.2, 40.0, 50_000_000.0, 0.0), // Disk reader (low CPU)
            proc_sample(4, 0.3, 30.0, 0.0, 0.0),          // Idle background process
            proc_sample(5, 60.0, 4000.0, 0.0, 10_000.0),  // High in multiple categories
        ];
        let picked = select_top_processes(all, 1);
        let pids: Vec<u32> = picked.iter().map(|p| p.pid).collect();
        // Top 1 CPU = pid 1, top 1 mem = pid 2, top 1 disk = pid 3 (sorted by CPU desc).
        assert_eq!(pids, [1, 3, 2]);
    }

    #[test]
    fn select_top_processes_ignores_zero_disk_processes_for_disk_quota() {
        let all = vec![
            proc_sample(1, 50.0, 500.0, 0.0, 0.0),
            proc_sample(2, 1.0, 10.0, 0.0, 0.0),
        ];
        // Both CPU top-1 and mem top-1 are pid 1; pid 2 has 0 disk I/O so it isn't pulled in.
        let picked = select_top_processes(all, 1);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].pid, 1);
    }

    #[test]
    fn process_refresh_kind_requests_only_cpu_memory_and_disk() {
        let kind = process_refresh_kind();
        assert!(kind.cpu());
        assert!(kind.memory());
        assert!(kind.disk_usage());
        assert_eq!(kind.cmd(), sysinfo::UpdateKind::Never);
        assert_eq!(kind.environ(), sysinfo::UpdateKind::Never);
        assert_eq!(kind.exe(), sysinfo::UpdateKind::Never);
        assert_eq!(kind.cwd(), sysinfo::UpdateKind::Never);
        assert_eq!(kind.root(), sysinfo::UpdateKind::Never);
        assert_eq!(kind.user(), sysinfo::UpdateKind::Never);
    }

    #[test]
    fn sampler_populates_process_names_and_metrics_with_narrow_refresh() {
        let mut sampler = Sampler::new(5, false);
        sampler.prime();
        let sample = sampler.sample(1_000);
        assert!(!sample.cpu_per_core_pct.is_empty());
        assert!(sample.mem_used_mb + sample.mem_available_mb > 0.0);
        assert!(
            !sample.top_processes.is_empty(),
            "narrow process refresh must still enumerate running processes"
        );
        assert!(
            sample.top_processes.iter().all(|p| !p.name.is_empty()),
            "process names must still be populated without ProcessRefreshKind::everything()"
        );
    }
}

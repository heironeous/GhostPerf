//! OS-specific counters that `sysinfo` doesn't expose: system-wide context
//! switches/page faults, GPU utilization, and per-process handle/thread
//! counts. Real implementations exist for Windows (the shipping target,
//! using PDH perf counters) and Linux (`/proc`, used only so this crate
//! builds and is smoke-testable in a non-Windows dev environment).

mod cpu_temp;
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod generic_impl;
mod gpu;
#[cfg(target_os = "linux")]
mod linux_impl;
mod thermal;
#[cfg(target_os = "windows")]
mod windows_cpu_temp;
#[cfg(target_os = "windows")]
mod windows_gpu;
#[cfg(target_os = "windows")]
mod windows_impl;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub use generic_impl::PlatformCounters;
#[cfg(target_os = "linux")]
pub use linux_impl::PlatformCounters;
#[cfg(target_os = "windows")]
pub use windows_impl::PlatformCounters;

/// Physical GPU adapter names for `sessions.host_info` (empty on non-Windows
/// dev builds).
pub fn gpu_names() -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        windows_gpu::adapter_names()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// System-wide counters sampled once per tick, alongside cpu/mem/disk/net.
#[derive(Debug, Clone, Default)]
pub struct SystemCounters {
    pub context_switches_per_sec: f64,
    pub page_faults_per_sec: f64,
    /// `None` when no GPU counter could be read on this machine.
    pub gpu_pct: Option<f32>,
    /// Average disk queue length over the interval (see
    /// `storage::MetricSample::disk_queue_len`); `None` when unavailable.
    pub disk_queue_len: Option<f32>,
    /// Every temperature sensor readable this tick (Phase 8).
    pub temps: Vec<storage::TempReading>,
    /// CPU frequency and performance limiting; `None` when unavailable.
    pub cpu_perf: Option<storage::CpuPerf>,
}

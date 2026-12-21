//! Passive ETW FPS & frametime-spike tracking (PresentMon-style, no DLL
//! injection or API hooking). Uses `Microsoft-Windows-DXGI` / `DxgKrnl`
//! real-time ETW events on Windows (gracefully dormant when non-privileged),
//! with a no-op stand-in on non-Windows dev builds.

pub mod stats;

#[cfg(not(target_os = "windows"))]
mod generic_impl;
#[cfg(target_os = "windows")]
mod windows_impl;

#[cfg(not(target_os = "windows"))]
pub use generic_impl::FpsTracker;
#[cfg(target_os = "windows")]
pub use windows_impl::FpsTracker;

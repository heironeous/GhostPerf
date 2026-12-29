//! "Start with Windows" toggle shared by the tray and UI Settings.
//! Always targets the current `GhostPerf` executable (which launches the tray
//! by default when started with no arguments).

mod format;
#[cfg(not(target_os = "windows"))]
mod linux_impl;
#[cfg(target_os = "windows")]
mod windows_impl;

#[cfg(not(target_os = "windows"))]
pub use linux_impl::{disable, enable, is_enabled};
#[cfg(target_os = "windows")]
pub use windows_impl::{disable, enable, is_enabled};

use std::path::PathBuf;

/// Path to the `GhostPerf` executable that Windows should launch at logon.
/// Because all roles (tray, agent, UI, overlay) live in one binary whose
/// default no-argument mode is the tray, `current_exe()` is always the exact
/// binary to register regardless of which role calls this.
pub(crate) fn tray_exe_path() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

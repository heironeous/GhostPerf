//! "Start with Windows" toggle shared by `ghostperf-tray` and `ghostperf-ui`
//! (Settings). Always targets the sibling `ghostperf-tray` binary regardless
//! of which GhostPerf binary calls it.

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

/// Path to the sibling `ghostperf-tray` binary that Windows should launch at
/// logon. All four binaries live in the same directory in both installed and
/// portable layouts, so resolving from `current_exe()` works whether called
/// from the tray or from the UI's Settings screen.
pub(crate) fn tray_exe_path() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("executable path has no parent directory"))?;
    Ok(dir.join(format!("ghostperf-tray{}", std::env::consts::EXE_SUFFIX)))
}

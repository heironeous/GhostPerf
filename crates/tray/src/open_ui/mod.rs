//! "Open UI" menu action: starts `GhostPerf --ui`, or, if a UI window is
//! already running (holding `ui.lock`), brings its window to the front using
//! the PID recorded in `ui.pid`.
//!
//! While recording, a newly started viewer is passed `--live` and opens on
//! the recording session's live view (Phase 7). One that's already running
//! is only brought forward, on whatever it shows: there's no channel to
//! tell it to switch, and its top bar has a "● Recording" button that opens
//! the live session in one click.

#[cfg(not(target_os = "windows"))]
mod generic_impl;
#[cfg(target_os = "windows")]
mod windows_impl;

#[cfg(not(target_os = "windows"))]
use generic_impl::bring_to_front;
#[cfg(target_os = "windows")]
use windows_impl::bring_to_front;

use std::process::Command;

pub fn open_ui(recording: bool) -> anyhow::Result<()> {
    let lock_path = agent_config::lock_file_path("ui");
    if agent_config::is_instance_lock_held(&lock_path).unwrap_or(false) {
        let pid_path = agent_config::pid_file_path("ui");
        let focused = agent_config::read_pid_file(&pid_path).is_some_and(bring_to_front);
        if !focused {
            // Still starting up (no window yet), so there's nothing to focus,
            // and starting another copy would only make two.
            log::info!("the UI is running but has no window to bring forward yet");
        }
        return Ok(());
    }

    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command.arg("--ui");
    if recording {
        command.arg("--live");
    }
    command.spawn()?;
    Ok(())
}

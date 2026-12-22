//! "Show Overlay" and "Move Overlay" menu actions.
//!
//! Communicates with `ghostperf-overlay` over its loopback control port
//! (`overlay.port`) rather than a tray-private stdin pipe, so both the tray
//! and the UI's Settings screen see the exact same live edit state.

use std::process::Child;
use std::time::{Duration, Instant};

use agent_config::{OverlayStatus, OVERLAY_EDIT_OFF, OVERLAY_EDIT_ON, OVERLAY_SHUTDOWN};
use anyhow::Context;

use crate::paths::sibling_exe;

const OVERLAY_PROCESS_NAME: &str = "ghostperf-overlay";

#[derive(Default)]
pub struct OverlayHandle {
    child: Option<Child>,
    /// Last edit state sent while the child is still starting up (before
    /// `overlay.port` is ready). Once `overlay.port` answers, its live
    /// `status` is the source of truth.
    editing: bool,
}

impl OverlayHandle {
    pub fn new() -> Self {
        Self::default()
    }

    fn live_port() -> Option<u16> {
        agent_config::read_port_file(&agent_config::overlay_port_file_path())
    }

    fn child_alive(&mut self) -> bool {
        match &mut self.child {
            Some(child) => match child.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => {
                    log::info!("overlay exited on its own ({status})");
                    self.forget();
                    false
                }
                Err(e) => {
                    log::warn!("couldn't check overlay status ({e}); assuming it's gone");
                    self.forget();
                    false
                }
            },
            None => false,
        }
    }

    /// Returns `(running, editing)` in a single check instead of probing
    /// `overlay.port` twice per poll tick. If `overlay.port` exists but
    /// refuses connections while we have no live child, removes the stale
    /// port file so subsequent polls don't hit the 500 ms connect timeout.
    pub fn poll_state(&mut self) -> (bool, bool) {
        let child_alive = self.child_alive();
        let port_path = agent_config::overlay_port_file_path();
        if let Some(port) = agent_config::read_port_file(&port_path) {
            if let Some(status) = OverlayStatus::query(port) {
                self.editing = status.editing;
                return (true, status.editing);
            }
            if !child_alive {
                let _ = agent_config::remove_port_file(&port_path);
            }
        }
        (child_alive, child_alive && self.editing)
    }

    /// `true` if the overlay is running (either our spawned child is still
    /// alive, or an independently started overlay answers on `overlay.port`).
    pub fn is_running(&mut self) -> bool {
        self.poll_state().0
    }

    fn forget(&mut self) {
        self.child = None;
        self.editing = false;
    }

    /// Returns whether the overlay is running *after* this call.
    pub fn toggle(&mut self) -> anyhow::Result<bool> {
        if self.is_running() {
            if let Some(port) = Self::live_port() {
                let _ = agent_config::send_command(port, OVERLAY_SHUTDOWN);
            }
            if let Some(mut child) = self.child.take() {
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        self.forget();
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            self.forget();
            return Ok(false);
        }
        let path = sibling_exe(OVERLAY_PROCESS_NAME)?;
        self.child = Some(std::process::Command::new(path).spawn()?);
        self.editing = false;
        Ok(true)
    }

    /// Whether the overlay is running and in edit mode. Prefers the live
    /// `status` from `overlay.port` so edits made from the UI's Settings
    /// screen stay in sync with the tray checkmark.
    pub fn is_editing(&mut self) -> bool {
        self.poll_state().1
    }

    /// Switches edit mode, starting the overlay first if it's needed and
    /// not running.
    pub fn set_editing(&mut self, on: bool) -> anyhow::Result<()> {
        if on && !self.is_running() {
            self.toggle()?;
        }
        if !self.is_running() {
            return Ok(());
        }
        let cmd = if on {
            OVERLAY_EDIT_ON
        } else {
            OVERLAY_EDIT_OFF
        };
        // Wait briefly for a freshly spawned overlay to publish `overlay.port`.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last_err = None;
        while Instant::now() < deadline {
            if let Some(port) = Self::live_port() {
                match agent_config::send_command(port, cmd) {
                    Ok(_) => {
                        self.editing = on;
                        return Ok(());
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        match last_err {
            Some(e) => Err(e).context("couldn't send edit command to overlay"),
            None => anyhow::bail!("overlay did not publish overlay.port in time"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    impl OverlayHandle {
        fn from_child(child: Child) -> Self {
            Self {
                child: Some(child),
                editing: false,
            }
        }
    }

    #[cfg(not(windows))]
    fn spawn_sleep(secs: u32) -> Child {
        std::process::Command::new("sh")
            .args(["-c", &format!("sleep {secs}")])
            .spawn()
            .unwrap()
    }

    #[cfg(windows)]
    fn spawn_sleep(secs: u32) -> Child {
        if secs == 0 {
            return std::process::Command::new("cmd")
                .args(["/C", "exit", "0"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
        }
        std::process::Command::new("ping")
            .args(["-n", &(secs + 1).to_string(), "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn is_running_is_true_while_the_child_is_alive() {
        let mut handle = OverlayHandle::from_child(spawn_sleep(5));
        assert!(handle.is_running());
        handle.toggle().unwrap();
    }

    #[test]
    fn is_running_notices_the_child_exiting_on_its_own() {
        let mut handle = OverlayHandle::from_child(spawn_sleep(0));
        let deadline = Instant::now() + Duration::from_secs(5);
        while handle.child_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!handle.child_alive());
        assert!(!handle.child_alive());
    }

    #[test]
    fn toggle_kills_a_running_overlay() {
        let mut handle = OverlayHandle::from_child(spawn_sleep(5));
        assert!(handle.child_alive());
        assert!(!handle.toggle().unwrap());
        assert!(!handle.child_alive());
    }

    #[test]
    fn switching_edit_mode_off_with_no_overlay_does_nothing() {
        let mut handle = OverlayHandle::new();
        handle.set_editing(false).unwrap();
        assert!(!handle.child_alive());
    }
}

//! Agent process supervision: launch `GhostPerf --agent` if it isn't running
//! (cold start or after a crash).
//!
//! Presence is detected via the agent's OS file lock (`agent.lock`) rather than
//! scanning process names — all four roles share the same `GhostPerf.exe` image
//! name, and an OS lock is dropped automatically by the kernel on any exit
//! (crash, `taskkill /F`, or clean shutdown) with no stale-state or zombie-process
//! quirks. We also track a `Child` handle when we launched the agent ourselves
//! so we don't spawn a duplicate during the brief startup window before the
//! child acquires `agent.lock`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::ipc_client;

/// How long Quit waits for the agent to finish shutting down. Shutdown
/// flushes buffered samples and, if a session is recording, runs the Event
/// Log query for its whole time window, so this is not instant, but it
/// should be seconds at most.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const SHUTDOWN_POLL: Duration = Duration::from_millis(100);

pub struct Supervisor {
    child: Option<Child>,
    lock_path: PathBuf,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Self::with_lock_path(agent_config::lock_file_path("agent"))
    }

    pub fn with_lock_path(lock_path: PathBuf) -> Self {
        Self {
            child: None,
            lock_path,
        }
    }

    fn child_alive(&mut self) -> bool {
        match &mut self.child {
            Some(child) => match child.try_wait() {
                Ok(None) => true,
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                    false
                }
            },
            None => false,
        }
    }

    pub fn is_agent_running(&mut self) -> bool {
        if self.child_alive() {
            return true;
        }
        is_lock_held(&self.lock_path)
    }

    /// Returns `true` if this call just launched the agent (it wasn't already
    /// running), `false` if it found one already up.
    pub fn ensure_agent_running(&mut self) -> anyhow::Result<bool> {
        if self.is_agent_running() {
            return Ok(false);
        }
        let exe = std::env::current_exe()?;
        let child = Command::new(exe).arg("--agent").spawn()?;
        self.child = Some(child);
        Ok(true)
    }

    /// Asks the agent to shut down (which ends any recording session, flushes
    /// to the DB, and closes it) and waits for the process to actually exit.
    ///
    /// Waits for `agent.lock` to be released (and our child, if any, to exit)
    /// rather than trusting the `OK shutting_down` reply: the agent replies
    /// before it has finished closing the session, and waiting is what lets
    /// the tray exit knowing the session was closed.
    ///
    /// Never kills the agent on timeout. A forced kill mid-shutdown would leave
    /// the session open (recovered as "orphaned" on the next start); an agent
    /// left running can still be shut down later.
    pub fn shutdown_agent(&mut self, port: Option<u16>) -> anyhow::Result<()> {
        if !self.is_agent_running() {
            return Ok(());
        }
        let port = port.ok_or_else(|| {
            anyhow::anyhow!("agent is running but hasn't published a control port yet")
        })?;
        let reply = ipc_client::send_command(port, "shutdown")?;
        if !reply.starts_with("OK") {
            anyhow::bail!("agent refused shutdown: {reply}");
        }

        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while self.is_agent_running() {
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "agent still running {}s after shutdown was requested",
                    SHUTDOWN_TIMEOUT.as_secs()
                );
            }
            std::thread::sleep(SHUTDOWN_POLL);
        }
        Ok(())
    }
}

fn is_lock_held(path: &Path) -> bool {
    match agent_config::is_instance_lock_held(path) {
        Ok(held) => held,
        Err(e) => {
            log::warn!("failed to probe agent lock {}: {e}", path.display());
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_lock(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghostperf-supervisor-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("agent.lock")
    }

    #[test]
    fn reports_running_while_agent_lock_is_held() {
        let lock_path = scratch_lock("lock-held");
        let mut sup = Supervisor::with_lock_path(lock_path.clone());
        assert!(!sup.is_agent_running());

        let guard = agent_config::acquire_instance_lock(&lock_path)
            .unwrap()
            .expect("should acquire test lock");
        assert!(sup.is_agent_running());
        assert!(
            !sup.ensure_agent_running().unwrap(),
            "should not spawn when lock is held"
        );

        drop(guard);
        assert!(!sup.is_agent_running());
    }

    #[test]
    fn shutdown_with_no_running_agent_is_a_noop() {
        let lock_path = scratch_lock("noop");
        let mut sup = Supervisor::with_lock_path(lock_path);
        sup.shutdown_agent(None).unwrap();
    }
}

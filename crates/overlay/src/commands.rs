//! Loopback TCP control channel for `ghostperf-overlay` (`overlay.port`),
//! replacing the old tray-private stdin pipe so both the tray and the UI's
//! Settings screen can toggle edit mode, reload `overlay.toml`, query live
//! status, and stop the overlay without drifting out of sync.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use agent_config::{
    OVERLAY_EDIT_OFF, OVERLAY_EDIT_ON, OVERLAY_RELOAD, OVERLAY_SHUTDOWN, OVERLAY_STATUS,
};

const CONN_IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_COMMAND_LINE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Edit mode: the window takes the mouse and can be dragged.
    Edit(bool),
    /// Re-read `overlay.toml` and apply changes immediately.
    Reload,
    /// Close the overlay cleanly.
    Shutdown,
}

pub enum WireAction {
    Command(Command),
    Status,
}

pub fn parse(line: &str) -> Option<WireAction> {
    match line.trim() {
        OVERLAY_EDIT_ON => Some(WireAction::Command(Command::Edit(true))),
        OVERLAY_EDIT_OFF => Some(WireAction::Command(Command::Edit(false))),
        OVERLAY_RELOAD => Some(WireAction::Command(Command::Reload)),
        OVERLAY_SHUTDOWN => Some(WireAction::Command(Command::Shutdown)),
        OVERLAY_STATUS => Some(WireAction::Status),
        _ => None,
    }
}

/// Removes `overlay.port` when the overlay shuts down cleanly.
pub struct PortFileGuard {
    path: PathBuf,
}

impl Drop for PortFileGuard {
    fn drop(&mut self) {
        if let Err(e) = agent_config::remove_port_file(&self.path) {
            log::warn!(
                "failed to remove overlay port file {}: {e}",
                self.path.display()
            );
        }
    }
}

pub struct ControlServer {
    pub rx: Receiver<Command>,
    pub editing_flag: Arc<AtomicBool>,
    pub _guard: PortFileGuard,
}

/// Binds `127.0.0.1:0`, writes `overlay.port`, and starts the acceptor thread.
pub fn start(ctx: egui::Context) -> anyhow::Result<ControlServer> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let port_file = agent_config::overlay_port_file_path();
    agent_config::write_port_file(&port_file, port)?;
    log::info!(
        "overlay control port={port} (written to {})",
        port_file.display()
    );

    let (tx, rx) = channel();
    let editing_flag = Arc::new(AtomicBool::new(false));
    let flag_for_thread = editing_flag.clone();
    std::thread::Builder::new()
        .name("overlay-ipc".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                match incoming {
                    Ok(stream) => handle_connection(stream, &tx, &flag_for_thread, &ctx),
                    Err(e) => log::warn!("overlay IPC accept error: {e}"),
                }
            }
        })?;

    Ok(ControlServer {
        rx,
        editing_flag,
        _guard: PortFileGuard { path: port_file },
    })
}

fn handle_connection(
    mut stream: TcpStream,
    tx: &Sender<Command>,
    editing_flag: &AtomicBool,
    ctx: &egui::Context,
) {
    let _ = stream.set_read_timeout(Some(CONN_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONN_IO_TIMEOUT));

    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_stream.take(MAX_COMMAND_LINE_BYTES as u64 + 1));
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return,
        Ok(_) => {}
        Err(e) => {
            log::warn!("overlay IPC read error: {e}");
            return;
        }
    }
    if line.len() > MAX_COMMAND_LINE_BYTES {
        let _ = writeln!(stream, "ERR command line too long");
        return;
    }

    let reply = match parse(&line) {
        Some(WireAction::Status) => {
            format!("OK editing={}", editing_flag.load(Ordering::Relaxed))
        }
        Some(WireAction::Command(cmd)) => {
            if let Command::Edit(on) = cmd {
                editing_flag.store(on, Ordering::Relaxed);
            }
            if tx.send(cmd).is_err() {
                "ERR overlay closing".to_string()
            } else {
                ctx.request_repaint();
                match cmd {
                    Command::Edit(on) => format!("OK editing={on}"),
                    Command::Reload => "OK reloaded".to_string(),
                    Command::Shutdown => "OK shutting_down".to_string(),
                }
            }
        }
        None => format!("ERR unknown command '{}'", line.trim()),
    };
    let _ = writeln!(stream, "{reply}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_overlay_commands() {
        assert!(matches!(
            parse(OVERLAY_EDIT_ON),
            Some(WireAction::Command(Command::Edit(true)))
        ));
        assert!(matches!(
            parse(OVERLAY_EDIT_OFF),
            Some(WireAction::Command(Command::Edit(false)))
        ));
        assert!(matches!(
            parse("edit on\r"),
            Some(WireAction::Command(Command::Edit(true)))
        ));
        assert!(matches!(
            parse(OVERLAY_RELOAD),
            Some(WireAction::Command(Command::Reload))
        ));
        assert!(matches!(
            parse(OVERLAY_SHUTDOWN),
            Some(WireAction::Command(Command::Shutdown))
        ));
        assert!(matches!(parse(OVERLAY_STATUS), Some(WireAction::Status)));
        assert!(parse("edit sideways").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn tcp_control_roundtrip_handles_status_edit_reload_and_shutdown() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let flag_srv = flag.clone();
        let ctx = egui::Context::default();
        let handle = std::thread::spawn(move || {
            for _ in 0..4 {
                let (stream, _) = listener.accept().unwrap();
                handle_connection(stream, &tx, &flag_srv, &ctx);
            }
        });

        assert_eq!(
            agent_config::OverlayStatus::query(port),
            Some(agent_config::OverlayStatus { editing: false })
        );
        assert_eq!(
            agent_config::send_command(port, OVERLAY_EDIT_ON).unwrap(),
            "OK editing=true"
        );
        assert_eq!(
            agent_config::OverlayStatus::query(port),
            Some(agent_config::OverlayStatus { editing: true })
        );
        assert_eq!(
            agent_config::send_command(port, OVERLAY_RELOAD).unwrap(),
            "OK reloaded"
        );

        handle.join().unwrap();
        assert_eq!(rx.recv().unwrap(), Command::Edit(true));
        assert_eq!(rx.recv().unwrap(), Command::Reload);
    }
}

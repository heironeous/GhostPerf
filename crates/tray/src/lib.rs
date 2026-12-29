pub mod icons;
mod ipc_client;
mod open_ui;
mod overlay;
mod supervisor;
mod welcome;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_config::{autostart, AgentConfig, AgentStatus};
use anyhow::Context;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, TrayIconBuilder, TrayIconEvent};

/// Tracks the tray's registered global hotkeys so editing `agent.toml` in
/// Settings rebinds them live without requiring a tray restart.
struct TrayHotkeys {
    manager: Option<GlobalHotKeyManager>,
    save_spec: String,
    save_hk: Option<HotKey>,
    bookmark_spec: String,
    bookmark_hk: Option<HotKey>,
    config_mtime: Option<SystemTime>,
}

impl TrayHotkeys {
    fn init(config_path: &std::path::Path, cfg: &AgentConfig) -> Self {
        let manager = GlobalHotKeyManager::new()
            .inspect_err(|e| log::warn!("couldn't create tray global hotkey manager: {e}"))
            .ok();
        let mut hks = Self {
            manager,
            save_spec: String::new(),
            save_hk: None,
            bookmark_spec: String::new(),
            bookmark_hk: None,
            config_mtime: file_mtime(config_path),
        };
        hks.apply(&cfg.save_buffer_hotkey, &cfg.bookmark_hotkey);
        hks
    }

    fn reload_if_changed(&mut self, config_path: &std::path::Path) {
        let mtime = file_mtime(config_path);
        if mtime == self.config_mtime {
            return;
        }
        self.config_mtime = mtime;
        if let Ok(cfg) = AgentConfig::load_or_default(config_path) {
            self.apply(&cfg.save_buffer_hotkey, &cfg.bookmark_hotkey);
        }
    }

    fn apply(&mut self, save_spec: &str, bookmark_spec: &str) {
        let save_trimmed = save_spec.trim();
        let bookmark_trimmed = bookmark_spec.trim();
        if save_trimmed != self.save_spec {
            Self::rebind(
                self.manager.as_ref(),
                &mut self.save_hk,
                save_trimmed,
                "save_buffer",
            );
            self.save_spec = save_trimmed.to_string();
        }
        if bookmark_trimmed != self.bookmark_spec {
            Self::rebind(
                self.manager.as_ref(),
                &mut self.bookmark_hk,
                bookmark_trimmed,
                "bookmark",
            );
            self.bookmark_spec = bookmark_trimmed.to_string();
        }
    }

    fn rebind(
        manager: Option<&GlobalHotKeyManager>,
        slot: &mut Option<HotKey>,
        spec: &str,
        label: &str,
    ) {
        let Some(mgr) = manager else { return };
        if let Some(old) = slot.take() {
            if let Err(e) = mgr.unregister(old) {
                log::warn!("couldn't unregister previous {label} hotkey: {e}");
            }
        }
        if spec.is_empty() {
            return;
        }
        let Ok(hk) = spec
            .parse::<HotKey>()
            .inspect_err(|e| log::warn!("invalid {label} hotkey '{spec}': {e}"))
        else {
            return;
        };
        if let Err(e) = mgr.register(hk) {
            log::warn!("couldn't register {label} hotkey '{spec}': {e}");
            return;
        }
        log::info!("registered {label} global hotkey '{spec}'");
        *slot = Some(hk);
    }

    fn save_id(&self) -> Option<u32> {
        self.save_hk.map(|hk| hk.id())
    }

    fn bookmark_id(&self) -> Option<u32> {
        self.bookmark_hk.map(|hk| hk.id())
    }
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// How often to re-check the agent's recording state and whether it's
/// still alive, independent of menu clicks — catches state changes made by
/// another control client and crashes/relaunches.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Pushed into the `tao` loop from off-thread sources (a timer thread, and
/// `muda`'s own menu-click channel) via an `EventLoopProxy`, rather than
/// having the loop poll those sources on a timer itself. `ControlFlow::Poll`
/// (busy-looping to check both) or `ControlFlow::WaitUntil` (relying on
/// `tao`'s internal timer) both turned out to be unreliable when there's no
/// window manager driving the GTK main loop — only a bare tray icon, as is
/// the case in a headless dev-container smoke test. Pushing events in
/// directly sidesteps that; it's also just the idiomatic way tray-icon
/// examples integrate a background poll with a `tao` loop.
enum TickEvent {
    Poll,
    Menu(MenuEvent),
    /// The icon was double-clicked with the left button: same as "Open UI".
    OpenUi,
    /// A global hotkey was pressed (Flight Recorder save or manual bookmark).
    HotKey(u32),
}

/// A left double-click on the icon, which opens the UI. Windows only:
/// `tray-icon` doesn't report double-clicks on Linux.
fn is_open_ui_click(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Formats a compact tray tooltip reflecting live agent status, e.g.
/// `"GhostPerf — Recording #12 (14m)"`, `"GhostPerf — Saving Flight Recorder #12…"`,
/// or `"GhostPerf — Idle"`.
fn format_tooltip(status: Option<AgentStatus>, now_ms: i64) -> String {
    match status {
        None => "GhostPerf — Starting…".to_string(),
        Some(AgentStatus {
            recording: false,
            flight_capture_session_id: Some(id),
            ..
        }) => format!("GhostPerf — Saving Flight Recorder #{id}…"),
        Some(AgentStatus {
            recording: false,
            flight_recorder: true,
            ..
        }) => "GhostPerf — Flight Recorder".to_string(),
        Some(AgentStatus {
            recording: false, ..
        }) => "GhostPerf — Idle".to_string(),
        Some(AgentStatus {
            recording: true,
            session_id,
            started_at,
            ..
        }) => {
            let id_part = session_id.map(|id| format!(" #{id}")).unwrap_or_default();
            let dur_part = started_at
                .map(|start| {
                    let secs = now_ms.saturating_sub(start).max(0) / 1000;
                    if secs < 60 {
                        format!(" ({secs}s)")
                    } else if secs < 3600 {
                        format!(" ({}m)", secs / 60)
                    } else {
                        format!(" ({}h {:02}m)", secs / 3600, (secs % 3600) / 60)
                    }
                })
                .unwrap_or_default();
            format!("GhostPerf — Recording{id_part}{dur_part}")
        }
    }
}

/// Menu-click commands are fire-and-forget (the next poll reflects the
/// result in the icon), but a failure is logged rather than silently
/// dropped so a click that did nothing can be diagnosed.
fn send_to_agent(port: Option<u16>, command: &str) {
    let Some(port) = port else {
        log::warn!("'{command}' not sent — agent hasn't published a control port yet");
        return;
    };
    match ipc_client::send_command(port, command) {
        Ok(reply) => log::info!("'{command}' -> {reply}"),
        Err(e) => log::warn!("'{command}' to agent on port {port} failed: {e}"),
    }
}

/// Sets a checkmark to `on` if it isn't already. The menu flips a
/// checkmark itself when it's clicked, before the click is handled, so each
/// handler sets it back to the real state afterwards.
fn sync_check(item: &CheckMenuItem, on: bool) {
    if item.is_checked() != on {
        item.set_checked(on);
    }
}

/// Sets the "Start with Windows" checkmark to what's actually registered.
/// Left alone if the registry can't be read, rather than guessing.
fn sync_autostart_check(item: &CheckMenuItem) {
    if let Ok(enabled) = autostart::is_enabled() {
        if item.is_checked() != enabled {
            log::info!(
                "'Start with Windows' is now {}",
                if enabled { "on" } else { "off" }
            );
            item.set_checked(enabled);
        }
    }
}

pub fn run() {
    let log_file = logging::init(&agent_config::log_dir(), "tray");
    log::info!(
        "starting (pid {}, log {})",
        std::process::id(),
        log_file.map_or_else(|| "unavailable".into(), |p| p.display().to_string())
    );
    // A returned error would go to a stderr that doesn't exist in a windowless
    // Windows process, so log it before exiting.
    if let Err(e) = run_inner() {
        log::error!("fatal: {e:#}");
        std::process::exit(1);
    }
}

fn run_inner() -> anyhow::Result<()> {
    // Only one tray icon per data folder: launching a second copy exits
    // cleanly instead of creating a duplicate icon polling the same agent.
    let lock_path = agent_config::lock_file_path("tray");
    let Some(instance_lock) = agent_config::acquire_instance_lock(&lock_path)
        .with_context(|| format!("failed to open instance lock {}", lock_path.display()))?
    else {
        log::info!(
            "another tray instance is already running ({}); exiting",
            lock_path.display()
        );
        return Ok(());
    };
    // Re-read on every use, never cached: the agent picks a new port each
    // time it starts, including every crash-relaunch below.
    let port_file = agent_config::port_file_path();
    let agent_port = move || agent_config::read_port_file(&port_file);

    let mut supervisor = supervisor::Supervisor::new();
    if supervisor.ensure_agent_running()? {
        log::info!("agent wasn't running, launched it");
    } else {
        log::info!("agent already running");
    }

    // Must exist before any menu/tray-icon construction: on Linux this is
    // what calls `gtk::init()` under the hood, and building a `Menu` first
    // panics with "GTK has not been initialized."
    let event_loop = EventLoopBuilder::<TickEvent>::with_user_event().build();

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = menu_proxy.send_event(TickEvent::Menu(event));
    }));

    // Filtered here, not in the loop: the icon also reports every mouse
    // move and enter/leave over it, and none of those need to wake the loop.
    let icon_proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if is_open_ui_click(&event) {
            let _ = icon_proxy.send_event(TickEvent::OpenUi);
        }
    }));

    let poll_proxy = event_loop.create_proxy();
    std::thread::spawn(move || loop {
        std::thread::sleep(POLL_INTERVAL);
        if poll_proxy.send_event(TickEvent::Poll).is_err() {
            break; // event loop (and so the whole app) is gone
        }
    });

    // Global hotkeys for Flight Recorder retroactive save (`save_buffer`) and
    // manual stutter bookmark (`mark`), registered on the tray's main thread
    // and live-reloaded if `agent.toml` changes.
    let config_path = AgentConfig::default_config_path();
    let agent_cfg = AgentConfig::load_or_default(&config_path).unwrap_or_default();
    let mut hotkeys = TrayHotkeys::init(&config_path, &agent_cfg);
    // Always attach the event handler (even if initial hotkeys are empty) so
    // hotkeys enabled later via Settings fire immediately after reload.
    {
        let hk_proxy = event_loop.create_proxy();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                let _ = hk_proxy.send_event(TickEvent::HotKey(event.id));
            }
        }));
    }

    let start_item = MenuItem::new("Start recording", true, None);
    let stop_item = MenuItem::new("Stop recording", false, None);
    let bookmark_item = MenuItem::new("Add Bookmark", agent_cfg.flight_recorder_enabled, None);
    let save_buffer_item = MenuItem::new(
        "Save Flight Recorder Buffer",
        agent_cfg.flight_recorder_enabled,
        None,
    );
    let open_ui_item = MenuItem::new("Open UI", true, None);
    // Checkmarks rather than a "Show"/"Hide" label that changes: ticked
    // while the overlay is running, and while it's in edit mode (draggable
    // rather than click-through).
    let overlay_item = CheckMenuItem::new("Show Overlay", true, false, None);
    let move_overlay_item = CheckMenuItem::new("Move Overlay", true, false, None);
    let mut overlay = overlay::OverlayHandle::new();
    let autostart_on = autostart::is_enabled().unwrap_or(false);
    let autostart_item = CheckMenuItem::new("Start with Windows", true, autostart_on, None);
    // A portable copy is meant to leave nothing behind on the machine, and
    // a Run entry pointing into a folder on a USB stick breaks as soon as
    // the stick is gone. So the option is hidden there, unless this copy
    // was already registered (by an earlier version, which offered it), so
    // that it can still be switched off.
    let offer_autostart = !agent_config::is_portable() || autostart_on;
    let quit_item = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append(&start_item)?;
    menu.append(&stop_item)?;
    menu.append(&bookmark_item)?;
    menu.append(&save_buffer_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&open_ui_item)?;
    menu.append(&overlay_item)?;
    menu.append(&move_overlay_item)?;
    if offer_autostart {
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&autostart_item)?;
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit_item)?;

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        // Right-click only, as is usual on Windows. With the menu on left
        // click too (tray-icon's default), the first click of a double-click
        // opens it, and the menu, being modal, takes the second click, so
        // the double-click never reaches the icon.
        .with_menu_on_left_click(false)
        .with_tooltip("GhostPerf — Idle")
        .with_icon(icons::idle_icon())
        .build()?;
    welcome::show_on_first_run(&tray);

    let mut recording = false;
    let mut flight_recorder = agent_cfg.flight_recorder_enabled;
    let mut flight_capturing = false;
    let mut last_tooltip = String::from("GhostPerf — Idle");
    // Set once Quit starts stopping the agent. Poll ticks queued while Quit
    // blocks on the agent's exit are still delivered afterwards, and without
    // this the supervisor would see the agent gone and relaunch it.
    let mut quitting = false;

    event_loop.run(move |event, _target, control_flow| {
        let _keep_lock = &instance_lock;
        *control_flow = ControlFlow::Wait;
        if quitting {
            return;
        }

        let menu_event = match event {
            Event::UserEvent(TickEvent::Menu(event)) => Some(event),
            Event::UserEvent(TickEvent::HotKey(id)) => {
                if hotkeys.save_id() == Some(id) {
                    send_to_agent(agent_port(), "save_buffer");
                } else if hotkeys.bookmark_id() == Some(id) {
                    send_to_agent(agent_port(), "mark Hotkey bookmark");
                }
                None
            }
            Event::UserEvent(TickEvent::OpenUi) => {
                if let Err(e) = open_ui::open_ui(recording) {
                    log::error!("failed to open UI: {e:#}");
                }
                None
            }
            Event::UserEvent(TickEvent::Poll) => {
                let status = agent_port().and_then(AgentStatus::query);
                if status.is_none() {
                    match supervisor.ensure_agent_running() {
                        Ok(true) => log::warn!("agent wasn't running, relaunched it"),
                        Ok(false) => {}
                        Err(e) => log::error!("failed to relaunch agent: {e:#}"),
                    }
                }

                // The Run value can change behind the tray's back: the
                // installer and uninstaller write it, and so does a second
                // copy of GhostPerf. Reading it once at startup left the
                // checkmark wrong until the next start. One registry read a
                // second is negligible next to the status request above.
                if offer_autostart {
                    sync_autostart_check(&autostart_item);
                }
                hotkeys.reload_if_changed(&config_path);

                let tooltip = format_tooltip(status, now_millis());
                if tooltip != last_tooltip {
                    let _ = tray.set_tooltip(Some(&tooltip));
                    last_tooltip = tooltip;
                }

                if let Some(st) = status {
                    let st_capturing = st.flight_capture_session_id.is_some();
                    if st.recording != recording
                        || st.flight_recorder != flight_recorder
                        || st_capturing != flight_capturing
                    {
                        let prev_icon_active = recording || flight_capturing;
                        recording = st.recording;
                        flight_recorder = st.flight_recorder;
                        flight_capturing = st_capturing;
                        start_item.set_enabled(!recording);
                        stop_item.set_enabled(recording);
                        bookmark_item.set_enabled(recording || flight_recorder);
                        save_buffer_item.set_enabled(flight_recorder && !recording);
                        let icon_active = recording || flight_capturing;
                        if icon_active != prev_icon_active {
                            let icon = if icon_active {
                                icons::recording_icon()
                            } else {
                                icons::idle_icon()
                            };
                            let _ = tray.set_icon(Some(icon));
                        }
                    }
                }

                // Single probe per poll tick; cleans up stale `overlay.port`
                // if the overlay exited abnormally.
                let (ov_running, ov_editing) = overlay.poll_state();
                sync_check(&overlay_item, ov_running);
                sync_check(&move_overlay_item, ov_editing);
                None
            }
            _ => None,
        };

        let Some(menu_event) = menu_event else { return };

        if menu_event.id() == quit_item.id() {
            // Quit stops the agent too: the tray launches and supervises it,
            // so a tray-less agent would be left recording with nothing
            // watching it and no visible way to stop it. Same for the
            // overlay, if it's running — nothing else would ever stop it,
            // since it's click-through and has no menu or window of its
            // own.
            quitting = true;
            let _ = tray.set_tooltip(Some("GhostPerf — shutting down…"));
            log::info!("quit requested, shutting down agent");
            if overlay.is_running() {
                if let Err(e) = overlay.toggle() {
                    log::warn!("failed to close the overlay on quit: {e:#}");
                }
            }
            match supervisor.shutdown_agent(agent_port()) {
                Ok(()) => log::info!("agent shut down cleanly; exiting"),
                Err(e) => log::error!("exiting, but agent shutdown failed: {e:#}"),
            }
            *control_flow = ControlFlow::Exit;
        } else if menu_event.id() == start_item.id() {
            send_to_agent(agent_port(), "start");
        } else if menu_event.id() == stop_item.id() {
            send_to_agent(agent_port(), "stop");
        } else if menu_event.id() == bookmark_item.id() {
            send_to_agent(agent_port(), "mark Tray bookmark");
        } else if menu_event.id() == save_buffer_item.id() {
            send_to_agent(agent_port(), "save_buffer");
        } else if menu_event.id() == open_ui_item.id() {
            if let Err(e) = open_ui::open_ui(recording) {
                log::error!("failed to open UI: {e:#}");
            }
        } else if menu_event.id() == overlay_item.id() {
            match overlay.toggle() {
                Ok(running) => {
                    log::info!("overlay {}", if running { "started" } else { "stopped" })
                }
                Err(e) => log::error!("failed to toggle the overlay: {e:#}"),
            }
            sync_check(&overlay_item, overlay.is_running());
            sync_check(&move_overlay_item, overlay.is_editing());
        } else if menu_event.id() == move_overlay_item.id() {
            // From the overlay's actual edit state, not the checkmark, for
            // the same reason as "Start with Windows" below.
            let on = !overlay.is_editing();
            match overlay.set_editing(on) {
                Ok(()) => log::info!("overlay edit mode {}", if on { "on" } else { "off" }),
                Err(e) => log::error!("failed to switch overlay edit mode: {e:#}"),
            }
            sync_check(&overlay_item, overlay.is_running());
            sync_check(&move_overlay_item, overlay.is_editing());
        } else if menu_event.id() == autostart_item.id() {
            // Flips what's registered, not what the checkmark now shows. The
            // menu toggles the checkmark itself on click, but a poll handled
            // between that click and this event may already have reset it
            // from the registry, and acting on it would then undo the click.
            let result = match autostart::is_enabled() {
                Ok(true) => autostart::disable(),
                Ok(false) => autostart::enable(),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                log::error!("failed to update autostart: {e:#}");
            }
            sync_autostart_check(&autostart_item);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tray_icon::{MouseButtonState, Rect, TrayIconId};

    fn double_click(button: MouseButton) -> TrayIconEvent {
        let rect = Rect::default();
        TrayIconEvent::DoubleClick {
            id: TrayIconId::new("t"),
            position: rect.position,
            rect,
            button,
        }
    }

    #[test]
    fn only_a_left_double_click_opens_the_ui() {
        assert!(is_open_ui_click(&double_click(MouseButton::Left)));
        assert!(!is_open_ui_click(&double_click(MouseButton::Right)));
        assert!(!is_open_ui_click(&double_click(MouseButton::Middle)));
        let rect = Rect::default();
        assert!(!is_open_ui_click(&TrayIconEvent::Click {
            id: TrayIconId::new("t"),
            position: rect.position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
        }));
    }

    #[test]
    fn tooltip_reflects_starting_idle_and_recording_duration() {
        assert_eq!(format_tooltip(None, 0), "GhostPerf — Starting…");
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: false,
                    session_id: None,
                    started_at: None,
                    flight_recorder: false,
                    flight_capture_session_id: None,
                }),
                100_000,
            ),
            "GhostPerf — Idle"
        );
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: false,
                    session_id: None,
                    started_at: None,
                    flight_recorder: true,
                    flight_capture_session_id: None,
                }),
                100_000,
            ),
            "GhostPerf — Flight Recorder"
        );
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: false,
                    session_id: None,
                    started_at: None,
                    flight_recorder: true,
                    flight_capture_session_id: Some(42),
                }),
                100_000,
            ),
            "GhostPerf — Saving Flight Recorder #42…"
        );
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: true,
                    session_id: Some(12),
                    started_at: Some(1_000),
                    flight_recorder: false,
                    flight_capture_session_id: None,
                }),
                46_000,
            ),
            "GhostPerf — Recording #12 (45s)"
        );
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: true,
                    session_id: Some(12),
                    started_at: Some(0),
                    flight_recorder: false,
                    flight_capture_session_id: None,
                }),
                14 * 60 * 1000,
            ),
            "GhostPerf — Recording #12 (14m)"
        );
        assert_eq!(
            format_tooltip(
                Some(AgentStatus {
                    recording: true,
                    session_id: Some(7),
                    started_at: Some(0),
                    flight_recorder: false,
                    flight_capture_session_id: None,
                }),
                (65 * 60) * 1000,
            ),
            "GhostPerf — Recording #7 (1h 05m)"
        );
    }
}

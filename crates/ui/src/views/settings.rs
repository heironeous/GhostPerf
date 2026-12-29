use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_config::{
    autostart, AgentConfig, OverlayConfig, OverlayCorner, OverlayStatus, OVERLAY_EDIT_OFF,
    OVERLAY_EDIT_ON, OVERLAY_RELOAD, OVERLAY_SHUTDOWN,
};

use crate::agent_link::AgentLink;
use crate::theme;

const DEFAULT_MAX_DB_CAP_MB: u64 = 500;
const LIVE_STATE_POLL: Duration = Duration::from_secs(1);

pub struct SettingsView {
    config_path: PathBuf,
    config: AgentConfig,
    /// `AgentConfig::retention_max_db_mb` split into a checkbox and a
    /// value, so disabling it doesn't lose the number the user had typed
    /// (re-enabling restores it instead of resetting to the default).
    max_db_cap_enabled: bool,
    max_db_cap_mb: u64,
    auto_save_stall_enabled: bool,
    auto_save_stall_ms: u64,
    status: Option<String>,

    /// Live-polled autostart state (may be toggled from the tray or installer).
    autostart_enabled: bool,
    offer_autostart: bool,
    autostart_error: Option<String>,

    /// Overlay settings (`overlay.toml`) + last observed edit state (to pick
    /// up dragged position updates written by the overlay).
    overlay_config_path: PathBuf,
    overlay_config: OverlayConfig,
    last_overlay_editing: bool,
    overlay_feedback: Option<String>,

    last_poll: Instant,
}

impl SettingsView {
    pub fn load() -> Self {
        let config_path = AgentConfig::default_config_path();
        let config = AgentConfig::load_or_default(&config_path).unwrap_or_default();
        let max_db_cap_enabled = config.retention_max_db_mb.is_some();
        let max_db_cap_mb = config.retention_max_db_mb.unwrap_or(DEFAULT_MAX_DB_CAP_MB);
        let auto_save_stall_enabled = config.flight_recorder_auto_save_stall_ms.is_some();
        let auto_save_stall_ms = config.flight_recorder_auto_save_stall_ms.unwrap_or(500);

        let autostart_enabled = autostart::is_enabled().unwrap_or(false);
        let offer_autostart = !agent_config::is_portable() || autostart_enabled;

        let overlay_config_path = OverlayConfig::default_config_path();
        let overlay_config =
            OverlayConfig::load_or_default(&overlay_config_path).unwrap_or_default();

        Self {
            config_path,
            config,
            max_db_cap_enabled,
            max_db_cap_mb,
            auto_save_stall_enabled,
            auto_save_stall_ms,
            status: None,
            autostart_enabled,
            offer_autostart,
            autostart_error: None,
            overlay_config_path,
            overlay_config,
            last_overlay_editing: false,
            overlay_feedback: None,
            last_poll: Instant::now(),
        }
    }

    fn refresh_live_state(&mut self) {
        self.last_poll = Instant::now();
        if let Ok(enabled) = autostart::is_enabled() {
            self.autostart_enabled = enabled;
            self.offer_autostart = !agent_config::is_portable() || enabled;
        }
    }

    /// Re-reads only `position` from `overlay.toml` so a drag performed while
    /// Settings was open is reflected in the UI and not overwritten on Save.
    fn sync_overlay_position_from_disk(&mut self) {
        if let Ok(on_disk) = OverlayConfig::load_or_default(&self.overlay_config_path) {
            self.overlay_config.position = on_disk.position;
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, link: &AgentLink) -> Option<crate::app::Action> {
        ui.ctx().request_repaint_after(LIVE_STATE_POLL);
        if self.last_poll.elapsed() >= LIVE_STATE_POLL {
            self.refresh_live_state();
        }
        let overlay_status = link.overlay_status();
        let editing_now = overlay_status.is_some_and(|s| s.editing);
        if self.last_overlay_editing && !editing_now {
            self.sync_overlay_position_from_disk();
        }
        self.last_overlay_editing = editing_now;

        ui.heading("Settings");
        ui.weak(
            "Saving applies changes to the running agent and overlay right away, including to a \
             recording in progress.",
        );
        ui.add_space(8.0);

        // --- Agent settings ---
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("Agent & Recording").strong());
            ui.label(theme::caption(format!(
                "Config file: {}",
                self.config_path.display()
            )));
            ui.add_space(6.0);

            egui::Grid::new("settings_agent_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Sample interval (ms)");
                    ui.add(
                        egui::DragValue::new(&mut self.config.sample_interval_ms)
                            .range(100..=60_000),
                    );
                    ui.end_row();

                    ui.label("Flush batch size (samples)")
                        .on_hover_text("How many samples to buffer before writing to SQLite");
                    ui.add(
                        egui::DragValue::new(&mut self.config.flush_batch_size).range(1..=10_000),
                    );
                    ui.end_row();

                    ui.label("Flush interval (ms)")
                        .on_hover_text("Maximum time a sample stays buffered before flushing to disk");
                    ui.add(
                        egui::DragValue::new(&mut self.config.flush_interval_ms)
                            .range(500..=300_000),
                    );
                    ui.end_row();

                    ui.label("Top N processes");
                    ui.add(egui::DragValue::new(&mut self.config.top_n_processes).range(1..=50));
                    ui.end_row();

                    ui.label("Retention (days)");
                    ui.add(egui::DragValue::new(&mut self.config.retention_days).range(1..=3650));
                    ui.end_row();

                    ui.label("Max database size");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.max_db_cap_enabled, "cap at");
                        ui.add_enabled(
                            self.max_db_cap_enabled,
                            egui::DragValue::new(&mut self.max_db_cap_mb)
                                .range(10..=1_000_000)
                                .suffix(" MB"),
                        );
                    });
                    ui.end_row();

                    ui.label("Stall check interval (ms)")
                        .on_hover_text("How often the stall watcher wakes up during recording");
                    ui.add(
                        egui::DragValue::new(&mut self.config.stall_check_interval_ms)
                            .range(5..=1_000),
                    );
                    ui.end_row();

                    ui.label("Stall threshold (ms)")
                        .on_hover_text("Wakeup overshoot above this is recorded as a stall event");
                    ui.add(
                        egui::DragValue::new(&mut self.config.stall_threshold_ms)
                            .range(10..=10_000),
                    );
                    ui.end_row();

                    ui.label("CPU spike threshold (%)");
                    ui.add(
                        egui::DragValue::new(&mut self.config.cpu_spike_threshold_pct)
                            .range(1.0..=100.0),
                    );
                    ui.end_row();

                    ui.label("Memory spike threshold (%)");
                    ui.add(
                        egui::DragValue::new(&mut self.config.mem_spike_threshold_pct)
                            .range(1.0..=100.0),
                    );
                    ui.end_row();

                    ui.label("CPU temperature threshold (°C)")
                        .on_hover_text(
                            "Used when a safe user-mode source (HWiNFO64 shared memory or \
                             LibreHardwareMonitor WMI) provides CPU die temperature",
                        );
                    ui.add(
                        egui::DragValue::new(&mut self.config.cpu_temp_threshold_c)
                            .range(30.0..=120.0),
                    );
                    ui.end_row();

                    ui.label("GPU temperature threshold (°C)");
                    ui.add(
                        egui::DragValue::new(&mut self.config.gpu_temp_threshold_c)
                            .range(30.0..=120.0),
                    );
                    ui.end_row();

                    ui.label("Board temperature threshold (°C)")
                        .on_hover_text("For ACPI thermal zones: a motherboard or chassis sensor");
                    ui.add(
                        egui::DragValue::new(&mut self.config.board_temp_threshold_c)
                            .range(30.0..=120.0),
                    );
                    ui.end_row();

                    ui.label("Windows Event Log correlation");
                    ui.checkbox(&mut self.config.eventlog_correlation, "enabled");
                    ui.end_row();

                    ui.label("Passive ETW FPS tracking")
                        .on_hover_text(
                            "Observes Windows DXGI Present events without DLL injection. Requires \
                             membership in Performance Log Users or running elevated.",
                        );
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.config.etw_fps_enabled, "enabled");
                        ui.label(theme::caption("spike ≥"));
                        ui.add_enabled(
                            self.config.etw_fps_enabled,
                            egui::DragValue::new(&mut self.config.frametime_spike_threshold_ms)
                                .range(16.0..=1_000.0)
                                .suffix(" ms"),
                        );
                    });
                    ui.end_row();

                    ui.label("Flight Recorder (in-memory ring buffer)")
                        .on_hover_text(
                            "Continuously keep the last N minutes in RAM with zero disk writes \
                             until saved via hotkey, tray menu, or a severe stall. Pressing save \
                             again within this time window merges into the same session.",
                        );
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.config.flight_recorder_enabled, "enabled");
                        ui.add_enabled(
                            self.config.flight_recorder_enabled,
                            egui::DragValue::new(&mut self.config.flight_recorder_minutes)
                                .range(1..=60)
                                .suffix(" min"),
                        );
                    });
                    ui.end_row();

                    ui.label("Post-trigger capture")
                        .on_hover_text(
                            "Keep recording for this many seconds after saving the Flight \
                             Recorder buffer to capture aftermath context (0 = finish right away)",
                        );
                    ui.add_enabled(
                        self.config.flight_recorder_enabled,
                        egui::DragValue::new(&mut self.config.flight_recorder_post_seconds)
                            .range(0..=300)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label("Auto-save Flight Recorder on stall");
                    ui.horizontal(|ui| {
                        ui.add_enabled(
                            self.config.flight_recorder_enabled,
                            egui::Checkbox::new(&mut self.auto_save_stall_enabled, "when ≥"),
                        );
                        ui.add_enabled(
                            self.config.flight_recorder_enabled && self.auto_save_stall_enabled,
                            egui::DragValue::new(&mut self.auto_save_stall_ms)
                                .range(100..=30_000)
                                .suffix(" ms"),
                        );
                    });
                    ui.end_row();

                    ui.label("Save buffer hotkey")
                        .on_hover_text("Global tray hotkey to save the Flight Recorder buffer (reloaded live by the tray)");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.save_buffer_hotkey)
                            .desired_width(140.0),
                    );
                    ui.end_row();

                    ui.label("Bookmark hotkey")
                        .on_hover_text("Global tray hotkey to stamp a bookmark during recording or Flight Recorder mode (reloaded live by the tray)");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.bookmark_hotkey)
                            .desired_width(140.0),
                    );
                    ui.end_row();

                    ui.label("Database location");
                    ui.label(self.config.resolved_db_path().display().to_string());
                    ui.end_row();
                });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Save Agent Settings").clicked() {
                    self.config.retention_max_db_mb =
                        self.max_db_cap_enabled.then_some(self.max_db_cap_mb);
                    self.config.flight_recorder_auto_save_stall_ms = self
                        .auto_save_stall_enabled
                        .then_some(self.auto_save_stall_ms);
                    self.status = Some(match self.config.save(&self.config_path) {
                        Ok(()) => reload_status(tell_agent_to_reload()),
                        Err(e) => format!("Save failed: {e:#}"),
                    });
                }
                if let Some(status) = &self.status {
                    ui.label(status);
                }
            });
        });

        ui.add_space(10.0);

        // --- Startup ---
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("Startup").strong());
            ui.add_space(4.0);
            if self.offer_autostart {
                let mut checked = self.autostart_enabled;
                if ui
                    .checkbox(&mut checked, "Start GhostPerf tray with Windows")
                    .changed()
                {
                    let res = if checked {
                        autostart::enable()
                    } else {
                        autostart::disable()
                    };
                    match res {
                        Ok(()) => {
                            self.autostart_enabled = checked;
                            self.autostart_error = None;
                        }
                        Err(e) => {
                            self.autostart_error = Some(format!("Failed to update autostart: {e:#}"));
                        }
                    }
                    self.refresh_live_state();
                }
                if let Some(err) = &self.autostart_error {
                    ui.colored_label(theme::BAD, err);
                }
            } else {
                ui.weak("Portable mode detected (data folder next to executable): autostart is disabled so moving the folder never leaves broken registry entries.");
            }
        });

        ui.add_space(10.0);

        // --- Overlay settings & live controls ---
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("In-Game Overlay").strong());
                ui.add_space(8.0);
                match overlay_status {
                    Some(st) if st.editing => {
                        ui.label(
                            egui::RichText::new("● Running (Move mode)")
                                .small()
                                .color(theme::WARN),
                        );
                    }
                    Some(_) => {
                        ui.label(egui::RichText::new("● Running").small().color(theme::GOOD));
                    }
                    None => {
                        ui.label(theme::caption("Not running"));
                    }
                }
            });
            ui.label(theme::caption(format!(
                "Config file: {}",
                self.overlay_config_path.display()
            )));
            ui.add_space(6.0);

            // Live actions for the overlay.
            ui.horizontal_wrapped(|ui| {
                let running = overlay_status.is_some();
                let editing = editing_now;
                if ui
                    .button(if running {
                        "Stop Overlay"
                    } else {
                        "Show Overlay"
                    })
                    .on_hover_text(if running {
                        "Close the running in-game overlay"
                    } else {
                        "Launch the click-through in-game overlay"
                    })
                    .clicked()
                {
                    if running {
                        self.overlay_feedback = Some(match send_to_overlay(OVERLAY_SHUTDOWN) {
                            Some(Ok(_)) => {
                                link.assume_overlay(None);
                                "Overlay stopped.".to_string()
                            }
                            Some(Err(e)) => format!("Failed to stop overlay: {e:#}"),
                            None => "Overlay is not running.".to_string(),
                        });
                    } else {
                        self.overlay_feedback = Some(match launch_sibling_overlay() {
                            Ok(()) => "Overlay launched.".to_string(),
                            Err(e) => format!("Failed to launch overlay: {e:#}"),
                        });
                    }
                }

                let move_btn = ui.add_enabled(
                    running,
                    egui::Button::new(if editing {
                        "Lock Overlay Position"
                    } else {
                        "Move Overlay"
                    })
                    .selected(editing),
                );
                let move_btn = if running {
                    move_btn.on_hover_text("Toggle draggable edit mode on the running overlay")
                } else {
                    move_btn.on_disabled_hover_text("Start the overlay first")
                };
                if move_btn.clicked() {
                    let cmd = if editing {
                        OVERLAY_EDIT_OFF
                    } else {
                        OVERLAY_EDIT_ON
                    };
                    self.overlay_feedback = Some(match send_to_overlay(cmd) {
                        Some(Ok(_)) => {
                            link.assume_overlay(Some(OverlayStatus { editing: !editing }));
                            if editing {
                                self.sync_overlay_position_from_disk();
                                "Overlay locked.".to_string()
                            } else {
                                "Overlay unlocked — drag it to reposition.".to_string()
                            }
                        }
                        Some(Err(e)) => format!("Failed to reach overlay: {e:#}"),
                        None => "Overlay is not running.".to_string(),
                    });
                }

                let has_pos = self.overlay_config.position.is_some();
                if ui
                    .add_enabled(has_pos, egui::Button::new("Reset saved position"))
                    .on_hover_text(
                        "Clear the dragged position and snap back to the configured corner",
                    )
                    .clicked()
                {
                    self.overlay_config.position = None;
                    self.overlay_feedback = Some(self.save_and_reload_overlay(false));
                }
                if let Some([x, y]) = self.overlay_config.position {
                    ui.label(theme::caption(format!("Pinned at ({x:.0}, {y:.0})")));
                }
            });

            ui.add_space(6.0);
            egui::Grid::new("settings_overlay_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Opacity");
                    ui.add(
                        egui::Slider::new(&mut self.overlay_config.opacity, 0.2..=1.0)
                            .fixed_decimals(2)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );
                    ui.end_row();

                    ui.label("Corner");
                    egui::ComboBox::from_id_salt("overlay_corner_combo")
                        .selected_text(corner_label(self.overlay_config.corner))
                        .show_ui(ui, |ui| {
                            for corner in [
                                OverlayCorner::TopLeft,
                                OverlayCorner::TopRight,
                                OverlayCorner::BottomLeft,
                                OverlayCorner::BottomRight,
                            ] {
                                ui.selectable_value(
                                    &mut self.overlay_config.corner,
                                    corner,
                                    corner_label(corner),
                                );
                            }
                        });
                    ui.end_row();

                    ui.label("Monitor index").on_hover_text(
                        "0 = primary monitor (best-effort on secondary monitors when using corner placement)",
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.overlay_config.monitor_index).range(0..=15),
                    );
                    ui.end_row();

                    ui.label("Edge margin (px)");
                    ui.add(
                        egui::DragValue::new(&mut self.overlay_config.margin_px).range(0.0..=200.0),
                    );
                    ui.end_row();

                    ui.label("Refresh interval (ms)");
                    ui.add(
                        egui::DragValue::new(&mut self.overlay_config.refresh_interval_ms)
                            .range(100..=5_000),
                    );
                    ui.end_row();

                    ui.label("History sparklines");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.overlay_config.show_history, "show");
                        ui.add_enabled(
                            self.overlay_config.show_history,
                            egui::DragValue::new(&mut self.overlay_config.history_seconds)
                                .range(10..=300)
                                .suffix(" s"),
                        );
                    });
                    ui.end_row();

                    ui.label("Toggle hotkey").on_hover_text(
                        "Global accelerator (e.g. Ctrl+Alt+O); applied live on Save",
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.overlay_config.hotkey)
                            .desired_width(140.0),
                    );
                    ui.end_row();
                });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Save Overlay Settings").clicked() {
                    self.overlay_feedback = Some(self.save_and_reload_overlay(true));
                }
                if let Some(msg) = &self.overlay_feedback {
                    ui.label(msg);
                }
            });
        });

        None
    }

    fn save_and_reload_overlay(&mut self, preserve_dragged_position: bool) -> String {
        if preserve_dragged_position {
            self.sync_overlay_position_from_disk();
        }
        match self.overlay_config.save(&self.overlay_config_path) {
            Ok(()) => match send_to_overlay(OVERLAY_RELOAD) {
                Some(Ok(r)) if r.starts_with("OK") => {
                    "Saved and applied to the running overlay.".to_string()
                }
                Some(Ok(r)) => format!("Saved, but overlay replied: {r}"),
                None | Some(Err(_)) => {
                    "Saved. Changes will apply the next time the overlay starts.".to_string()
                }
            },
            Err(e) => format!("Save failed: {e:#}"),
        }
    }
}

fn launch_sibling_overlay() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe).arg("--overlay").spawn()?;
    Ok(())
}

fn corner_label(corner: OverlayCorner) -> &'static str {
    match corner {
        OverlayCorner::TopLeft => "Top left",
        OverlayCorner::TopRight => "Top right",
        OverlayCorner::BottomLeft => "Bottom left",
        OverlayCorner::BottomRight => "Bottom right",
    }
}

fn send_to_overlay(command: &str) -> Option<anyhow::Result<String>> {
    let port = agent_config::read_port_file(&agent_config::overlay_port_file_path())?;
    Some(agent_config::send_command(port, command))
}

/// Sends `reload` to the running agent. `None` if there's no agent to tell
/// (no `agent.port`); an error if one is advertised but didn't answer, which
/// is usually a stale port file left by a crash.
fn tell_agent_to_reload() -> Option<anyhow::Result<String>> {
    let port = agent_config::read_port_file(&agent_config::port_file_path())?;
    let reply = agent_config::send_command(port, "reload");
    match &reply {
        Ok(r) => log::info!("settings saved; agent replied to reload: {r}"),
        Err(e) => log::warn!("settings saved; reload to agent on port {port} failed: {e:#}"),
    }
    Some(reply)
}

/// The message under the Save button for each outcome of the reload.
fn reload_status(reply: Option<anyhow::Result<String>>) -> String {
    const NOT_RUNNING: &str =
        "Saved. The agent isn't running; it will use these settings when it starts.";
    match reply {
        None | Some(Err(_)) => NOT_RUNNING.to_string(),
        Some(Ok(r)) if r.starts_with("OK") => "Saved and applied to the running agent.".to_string(),
        // The agent re-reads the file itself, so a refusal means the file it
        // read isn't what was just saved, or doesn't parse.
        Some(Ok(r)) => {
            format!("Saved, but the agent didn't apply it ({r}). It will on its next start.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_status_covers_each_outcome() {
        assert!(reload_status(Some(Ok("OK reloaded changes=2".into()))).contains("applied"));
        assert!(reload_status(None).contains("isn't running"));
        assert!(reload_status(Some(Err(anyhow::anyhow!("refused")))).contains("isn't running"));
        let refused = reload_status(Some(Ok("ERR agent.toml: bad".into())));
        assert!(refused.contains("didn't apply") && refused.contains("ERR agent.toml: bad"));
    }
}

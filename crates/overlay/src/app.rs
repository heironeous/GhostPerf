use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_config::{OverlayConfig, OverlayCorner};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::commands::{Command, ControlServer};
use crate::history::OverlayHistory;
use crate::native_window::NativeWindow;
use crate::poller::{Poller, Reading};
use crate::readout;

/// The window TODO.md Phase 6 asks for: click-through (so it never steals
/// input from the game), borderless, always-on-top, no taskbar entry.
/// `mouse_passthrough` alone covers "never steals input" for clicks;
/// [`crate::native_window`] additionally stops it from ever taking focus
/// (activation), which nothing here covers — see that module.
pub fn viewport(config: &OverlayConfig) -> egui::ViewportBuilder {
    let initial_size = readout::panel_size(3, config.show_history);
    egui::ViewportBuilder::default()
        .with_inner_size(initial_size)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_taskbar(false)
        .with_mouse_passthrough(true)
        .with_active(false)
        .with_drag_and_drop(false)
        // The remembered position if there is one. Otherwise a best-effort
        // initial spot; `OverlayApp::update_placement` moves it to the
        // configured monitor/corner once real monitor info is available
        // (see that method's doc comment).
        .with_position(
            saved_position(config).unwrap_or(egui::pos2(config.margin_px, config.margin_px)),
        )
}

fn saved_position(config: &OverlayConfig) -> Option<egui::Pos2> {
    config.position.map(|[x, y]| egui::pos2(x as f32, y as f32))
}

/// How long the window has to stay put after a drag before its position is
/// written to `overlay.toml`. Waiting for the mouse button to come up
/// instead isn't reliable: the OS's window-move loop that `StartDrag` hands
/// the drag to swallows the button release, so egui may never see it.
const SETTLE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
enum Placement {
    /// Move to the remembered position (`OverlayConfig::position`). The
    /// window was created there already, but this goes through the same
    /// points-to-pixels conversion that saved it.
    Saved,
    /// Moved to the remembered position last frame: check it's on a monitor,
    /// and fall back to the corner if not.
    CheckSaved,
    /// Still trying to land on the configured monitor/corner. Retried
    /// every frame until it succeeds — the monitor info a freshly created
    /// window reports can be `None` for the first frame or two, and a
    /// non-zero `monitor_index` additionally needs the best-effort
    /// jump-via-fullscreen below to have taken effect first.
    Pending {
        jump_sent: bool,
    },
    Done,
}

pub struct OverlayApp {
    config: OverlayConfig,
    poller: Poller,
    placement: Placement,
    visible: bool,
    /// Held to keep the registration alive and to re-register the hotkey live
    /// when `overlay.toml` is reloaded. `None` if creating the manager failed;
    /// the hotkey is unavailable then, not fatal (the tray menu still works).
    hotkey_manager: Option<GlobalHotKeyManager>,
    registered_hotkey: Option<HotKey>,
    window: NativeWindow,
    config_path: PathBuf,
    control: Option<ControlServer>,
    /// Edit mode: takes the mouse and can be dragged ("Move Overlay").
    editing: bool,
    /// Whether the window has been dragged in this edit mode. Without a
    /// drag nothing is saved, so just switching edit mode on and off
    /// doesn't pin the corner placement into `overlay.toml`.
    dragged: bool,
    /// In edit mode: the position seen last frame, and since when.
    settle: Option<(egui::Pos2, Instant)>,
    /// Ring buffer of recent live readings for sparklines.
    history: OverlayHistory,
    /// Last applied logical window size so resizes only happen when row count
    /// or `show_history` changes.
    window_size: (f32, f32),
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl OverlayApp {
    pub fn new(
        config: OverlayConfig,
        config_path: PathBuf,
        hotkey_manager: Option<GlobalHotKeyManager>,
        registered_hotkey: Option<HotKey>,
        window: NativeWindow,
        control: Option<ControlServer>,
        poller: Poller,
    ) -> Self {
        let placement = if config.position.is_some() {
            Placement::Saved
        } else {
            Placement::Pending {
                jump_sent: config.monitor_index == 0, // primary: no jump needed, so "already sent"
            }
        };
        let window_size = readout::panel_size(3, config.show_history);
        Self {
            placement,
            poller,
            visible: true,
            hotkey_manager,
            registered_hotkey,
            window,
            config_path,
            control,
            editing: false,
            dragged: false,
            settle: None,
            history: OverlayHistory::default(),
            window_size,
            config,
        }
    }

    /// In `logic`, like the hotkey, so a command reaches a hidden window too.
    fn poll_commands(&mut self, ctx: &egui::Context) {
        let pending: Vec<Command> = self
            .control
            .as_ref()
            .map(|c| c.rx.try_iter().collect())
            .unwrap_or_default();
        for command in pending {
            match command {
                Command::Edit(on) => self.set_editing(ctx, on),
                Command::Reload => self.reload_config(ctx),
                Command::Shutdown => {
                    log::info!("shutdown requested over overlay control port");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn reload_config(&mut self, ctx: &egui::Context) {
        match OverlayConfig::load_or_default(&self.config_path) {
            Ok(new_cfg) => {
                let placement_changed = new_cfg.position != self.config.position
                    || new_cfg.corner != self.config.corner
                    || new_cfg.monitor_index != self.config.monitor_index
                    || (new_cfg.margin_px - self.config.margin_px).abs() > 0.01;
                let hotkey_changed = new_cfg.hotkey.trim() != self.config.hotkey.trim();
                self.config = new_cfg;
                self.poller.set_min_gap(self.refresh_interval());
                if let Some(latest_ts) = self.history.latest_ts() {
                    self.history.prune(latest_ts, self.config.history_seconds);
                }
                if hotkey_changed {
                    self.rebind_hotkey();
                }
                if placement_changed {
                    self.placement = if self.config.position.is_some() {
                        Placement::Saved
                    } else {
                        Placement::Pending {
                            jump_sent: self.config.monitor_index == 0,
                        }
                    };
                }
                log::info!(
                    "reloaded overlay config (opacity={:.2}, corner={:?}, position={:?}, refresh={}ms, history={}@{}s)",
                    self.config.opacity,
                    self.config.corner,
                    self.config.position,
                    self.config.refresh_interval_ms,
                    self.config.show_history,
                    self.config.history_seconds
                );
                ctx.request_repaint();
            }
            Err(e) => log::warn!("failed to reload {}: {e:#}", self.config_path.display()),
        }
    }

    fn rebind_hotkey(&mut self) {
        if let (Some(mgr), Some(old)) = (&self.hotkey_manager, self.registered_hotkey.take()) {
            if let Err(e) = mgr.unregister(old) {
                log::warn!("couldn't unregister previous overlay hotkey: {e}");
            }
        }
        let Some(new_hk) = crate::hotkey_from_config(&self.config.hotkey) else {
            log::info!("overlay global hotkey disabled");
            return;
        };
        if self.hotkey_manager.is_none() {
            self.hotkey_manager = GlobalHotKeyManager::new()
                .inspect_err(|e| log::warn!("couldn't create global hotkey manager: {e}"))
                .ok();
        }
        if let Some(mgr) = &self.hotkey_manager {
            match mgr.register(new_hk) {
                Ok(()) => {
                    log::info!(
                        "global hotkey '{}' registered (toggles visibility)",
                        self.config.hotkey
                    );
                    self.registered_hotkey = Some(new_hk);
                }
                Err(e) => log::warn!(
                    "couldn't register global hotkey '{}': {e}",
                    self.config.hotkey
                ),
            }
        }
    }

    fn set_editing(&mut self, ctx: &egui::Context, on: bool) {
        if let Some(c) = &self.control {
            c.editing_flag.store(on, Ordering::Relaxed);
        }
        if on == self.editing {
            return;
        }
        self.editing = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!on));
        if on && !self.visible {
            // Hidden by the hotkey: there'd be nothing to drag.
            self.visible = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        if !on {
            if self.dragged {
                if let Some(pos) = current_position(ctx) {
                    self.save_position(pos);
                }
            }
            self.dragged = false;
            self.settle = None;
        }
        log::info!("edit mode {}", if on { "on" } else { "off" });
    }

    /// Writes `pos` to `overlay.toml` as the remembered position. Re-reads
    /// the file first and changes only that line, so edits made by hand
    /// since this overlay started are kept, and a file that no longer parses
    /// is left alone rather than overwritten with defaults.
    fn save_position(&mut self, pos: egui::Pos2) {
        let position = [f64::from(pos.x.round()), f64::from(pos.y.round())];
        if self.config.position == Some(position) {
            return;
        }
        let path = &self.config_path;
        let mut on_disk = match OverlayConfig::load_or_default(path) {
            Ok(on_disk) => on_disk,
            Err(e) => {
                log::warn!(
                    "position not saved: {} doesn't load ({e:#})",
                    path.display()
                );
                return;
            }
        };
        on_disk.position = Some(position);
        match on_disk.save(path) {
            Ok(()) => {
                log::info!("position saved: {position:?}");
                self.config.position = Some(position);
            }
            Err(e) => log::warn!("position not saved to {}: {e:#}", path.display()),
        }
    }

    /// Edit mode, every frame: starts a drag on a click anywhere in the
    /// window, and saves the position once a drag has come to rest.
    fn handle_editing(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.primary_pressed()) {
            // The OS's own window move, which keeps following the mouse
            // even when it outruns the window.
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            self.dragged = true;
            // The window hasn't moved yet when the press is seen: a still
            // position timed from before it would save the old spot at once.
            self.settle = None;
        }
        let Some(pos) = current_position(ctx) else {
            return;
        };
        match self.settle {
            Some((last, since)) if last == pos => {
                if self.dragged && since.elapsed() >= SETTLE {
                    self.save_position(pos);
                }
            }
            _ => self.settle = Some((pos, Instant::now())),
        }
    }

    /// Checked whether or not the window is currently visible: unlike
    /// `ui`, `eframe` still calls this while hidden (see its doc comment on
    /// [`eframe::App::logic`]), which is the only way a hidden window can
    /// ever ask to be shown again.
    fn poll_hotkey(&mut self, ctx: &egui::Context) {
        let Some(id) = self.registered_hotkey.map(|hk| hk.id()) else {
            return;
        };
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.id == id && event.state == HotKeyState::Pressed {
                self.visible = !self.visible;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(self.visible));
                log::info!(
                    "hotkey toggled overlay {}",
                    if self.visible { "visible" } else { "hidden" }
                );
            }
        }
    }
}

impl eframe::App for OverlayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_hotkey(ctx);
        self.poll_commands(ctx);
        // After the hotkey and commands: showing the window again, and
        // switching mouse passthrough, are changes after which winit resets
        // the extended style.
        self.window.ensure(self.editing);
        // Still cheap while hidden: just the hotkey channel above, no
        // asking the agent or painting. See TODO.md Phase 6's footprint
        // requirement.
        self.poller.set_active(self.visible);
        ctx.request_repaint_after(self.refresh_interval());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_hotkey(&ctx);
        self.update_placement(&ctx);
        // Here rather than in `logic`: only while visible, at the refresh
        // rate, so a newly activated topmost window covers it for at most
        // one refresh interval.
        self.window.raise();
        if self.editing {
            self.handle_editing(&ctx);
        }
        // Only repaint on the configured cadence, not continuously — this
        // is most of what keeps an always-running overlay's footprint
        // negligible (TODO.md Phase 6), the same technique already used
        // for the UI and tray's idle cost. A new reading repaints at once
        // as well (the poller asks for it), so it isn't held back to here.
        ctx.request_repaint_after(self.refresh_interval());
        let reading = self.poller.reading();
        if let Reading::Live(r) = &reading {
            self.history
                .push(r, now_millis(), self.config.history_seconds);
        }

        let live_ref = match &reading {
            Reading::Live(r) => Some(r),
            _ => None,
        };
        let row_count = readout::active_metrics(live_ref, &self.history).len();
        let desired_size = readout::panel_size(row_count, self.config.show_history);
        if (desired_size.0 - self.window_size.0).abs() > 0.5
            || (desired_size.1 - self.window_size.1).abs() > 0.5
        {
            self.window_size = desired_size;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                desired_size.0,
                desired_size.1,
            )));
            if self.config.position.is_none() {
                self.placement = Placement::Pending {
                    jump_sent: self.config.monitor_index == 0,
                };
            }
        }

        // egui labels are selectable by default, which shows a text cursor
        // over them in edit mode, as if a press would select text, when a
        // press anywhere drags the window. Nothing here is worth copying.
        ui.style_mut().interaction.selectable_labels = false;

        let max_gap_ms = ((self.config.refresh_interval_ms * 3) as i64).max(2500);
        let content = if self.editing {
            readout::Content::Editing
        } else {
            match &reading {
                Reading::NotRunning => readout::Content::Message("Agent not running"),
                Reading::Waiting => readout::Content::Message("Waiting for data…"),
                Reading::Live(r) => readout::Content::Live {
                    reading: r,
                    history: &self.history,
                    show_history: self.config.show_history,
                    history_seconds: self.config.history_seconds,
                    max_gap_ms,
                },
            }
        };
        readout::paint(
            ui.painter(),
            ui.max_rect(),
            self.config.opacity.clamp(0.0, 1.0) as f32,
            content,
        );
    }
}
pub fn refresh_interval(config: &OverlayConfig) -> Duration {
    Duration::from_millis(config.refresh_interval_ms.max(50))
}

fn current_position(ctx: &egui::Context) -> Option<egui::Pos2> {
    ctx.input(|i| i.viewport().outer_rect).map(|rect| rect.min)
}

impl OverlayApp {
    fn refresh_interval(&self) -> Duration {
        refresh_interval(&self.config)
    }

    /// Moves the window toward its configured monitor/corner, retrying
    /// until it succeeds (see [`Placement`]).
    ///
    /// Targeting a specific monitor by index has no direct, non-fullscreen
    /// API in egui's `ViewportBuilder`/`ViewportCommand` (checked against
    /// the egui 0.37 source — only `SetMonitor`, which is fullscreen-only
    /// by its own doc comment). Best-effort workaround: jump there
    /// fullscreen, then immediately drop fullscreen, hoping the window
    /// stays on that monitor at whatever size/position it ends up with
    /// before `place_in_corner` moves and sizes it properly. Unverified
    /// cross-platform — see TODO.md Phase 6.
    fn update_placement(&mut self, ctx: &egui::Context) {
        match self.placement {
            Placement::Done => {}
            Placement::Saved => {
                if let Some(pos) = saved_position(&self.config) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                }
                self.placement = Placement::CheckSaved;
            }
            Placement::CheckSaved => {
                self.placement = if self.window.on_screen() == Some(false) {
                    log::warn!(
                        "saved position {:?} isn't on any monitor; using the {:?} corner",
                        self.config.position,
                        self.config.corner
                    );
                    Placement::Pending {
                        jump_sent: self.config.monitor_index == 0,
                    }
                } else {
                    Placement::Done
                };
            }
            Placement::Pending { jump_sent: false } => {
                ctx.send_viewport_cmd(egui::ViewportCommand::SetMonitor(self.config.monitor_index));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                // Give the jump a frame to land before trusting monitor_size.
                self.placement = Placement::Pending { jump_sent: true };
            }
            Placement::Pending { jump_sent: true } => {
                if self.place_in_corner(ctx) {
                    self.placement = Placement::Done;
                }
            }
        }
    }

    /// `false` if the monitor size isn't known yet this frame (retry next
    /// frame); `true` once the move command has been sent.
    fn place_in_corner(&self, ctx: &egui::Context) -> bool {
        let Some(monitor_size) = ctx.input(|i| i.viewport().monitor_size) else {
            return false;
        };
        let pos = corner_position(
            self.config.corner,
            self.config.margin_px,
            self.window_size,
            monitor_size,
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        true
    }
}

/// Pure position math for [`OverlayApp::place_in_corner`], split out so
/// it's testable without an `egui::Context`.
fn corner_position(
    corner: OverlayCorner,
    margin: f32,
    window_size: (f32, f32),
    monitor_size: egui::Vec2,
) -> egui::Pos2 {
    let (w, h) = window_size;
    let x = match corner {
        OverlayCorner::TopLeft | OverlayCorner::BottomLeft => margin,
        OverlayCorner::TopRight | OverlayCorner::BottomRight => monitor_size.x - w - margin,
    };
    let y = match corner {
        OverlayCorner::TopLeft | OverlayCorner::TopRight => margin,
        OverlayCorner::BottomLeft | OverlayCorner::BottomRight => monitor_size.y - h - margin,
    };
    egui::pos2(
        x.clamp(0.0, (monitor_size.x - w).max(0.0)),
        y.clamp(0.0, (monitor_size.y - h).max(0.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: egui::Vec2 = egui::vec2(1920.0, 1080.0);

    #[test]
    fn each_corner_hugs_its_own_edges_with_the_margin() {
        let size = readout::panel_size(3, true);
        let (w, h) = size;
        assert_eq!(
            corner_position(OverlayCorner::TopLeft, 10.0, size, MONITOR),
            egui::pos2(10.0, 10.0)
        );
        assert_eq!(
            corner_position(OverlayCorner::TopRight, 10.0, size, MONITOR),
            egui::pos2(1920.0 - w - 10.0, 10.0)
        );
        assert_eq!(
            corner_position(OverlayCorner::BottomLeft, 10.0, size, MONITOR),
            egui::pos2(10.0, 1080.0 - h - 10.0)
        );
        assert_eq!(
            corner_position(OverlayCorner::BottomRight, 10.0, size, MONITOR),
            egui::pos2(1920.0 - w - 10.0, 1080.0 - h - 10.0)
        );
    }

    #[test]
    fn zero_margin_touches_the_edge_exactly_and_clamps_on_tiny_monitors() {
        let size = readout::panel_size(3, false);
        assert_eq!(
            corner_position(OverlayCorner::TopLeft, 0.0, size, MONITOR),
            egui::pos2(0.0, 0.0)
        );
        assert_eq!(
            corner_position(
                OverlayCorner::BottomRight,
                50.0,
                size,
                egui::vec2(200.0, 100.0)
            ),
            egui::pos2(0.0, 0.0)
        );
    }
}

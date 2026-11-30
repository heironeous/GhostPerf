use std::path::PathBuf;

use agent_config::AgentStatus;

use crate::agent_link::AgentLink;
use crate::data::Db;
use crate::startup::Startup;
use crate::views::{session_detail, session_list, settings};

pub enum View {
    Sessions(session_list::SessionsView),
    Detail(session_detail::DetailView),
    Settings(settings::SettingsView),
}

/// What a view asked the shell to do after handling a frame's input —
/// views don't mutate `App::view` directly so they don't need a reference
/// back to the enclosing enum.
pub enum Action {
    OpenDetail(i64),
    OpenSettings,
    BackToSessions,
}

pub struct GhostPerfApp {
    db: Option<Db>,
    db_path: PathBuf,
    db_open_error: Option<String>,
    view: View,
    link: AgentLink,
    /// The last Start/Stop click's failure, shown in the top bar.
    record_error: Option<String>,
}

impl GhostPerfApp {
    pub fn new(link: AgentLink, db_path: PathBuf, startup: Startup) -> Self {
        let (db, db_open_error) = match Db::open(&db_path) {
            Ok(db) => (Some(db), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let view = match &db {
            Some(db) => View::Sessions(session_list::SessionsView::new(db)),
            None => View::Sessions(session_list::SessionsView::empty()),
        };
        let mut app = Self {
            db,
            db_path,
            db_open_error,
            view,
            link,
            record_error: None,
        };
        let open = match startup {
            Startup::Sessions => None,
            Startup::Session(id) => Some(id),
            // Asked once, here, rather than waiting for the link's first
            // poll: the window should open on the right view.
            Startup::Live => {
                let status = agent_config::read_port_file(&agent_config::port_file_path())
                    .and_then(AgentStatus::query);
                match status {
                    Some(AgentStatus {
                        recording: true,
                        session_id: Some(id),
                        ..
                    }) => Some(id),
                    _ => {
                        log::info!("--live: nothing is recording; opening the session list");
                        None
                    }
                }
            }
        };
        if let Some(id) = open {
            app.apply(Action::OpenDetail(id));
        }
        app
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::OpenDetail(id) => {
                if let Some(db) = &self.db {
                    match session_detail::DetailView::load(db, id) {
                        Ok(detail) => self.view = View::Detail(detail),
                        Err(e) => log::error!("failed to open session {id}: {e:#}"),
                    }
                }
            }
            Action::OpenSettings => {
                self.view = View::Settings(settings::SettingsView::load());
            }
            Action::BackToSessions => {
                self.view = View::Sessions(match &self.db {
                    Some(db) => session_list::SessionsView::new(db),
                    None => session_list::SessionsView::empty(),
                });
            }
        }
    }

    /// Start/Stop in the top bar (Phase 7), the same commands as the tray's
    /// menu. Starting opens the new session's live view. Only offered while
    /// the agent answers `status`, so these direct (blocking) requests go to
    /// an agent that's up.
    fn recording_controls(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        match self.link.status() {
            Some(AgentStatus {
                recording: true,
                session_id,
                ..
            }) => {
                if let Some(id) = session_id {
                    let viewing = matches!(&self.view, View::Detail(d) if d.session_id() == id);
                    let marker =
                        egui::RichText::new(format!("● Recording #{id}")).color(egui::Color32::RED);
                    if ui
                        .add_enabled(!viewing, egui::Button::new(marker))
                        .on_hover_text("Open the session being recorded")
                        .clicked()
                    {
                        action = Some(Action::OpenDetail(id));
                    }
                }
                if ui.button("Stop recording").clicked() {
                    match self.send_to_agent("stop") {
                        Ok(_) => self.link.assume(AgentStatus {
                            recording: false,
                            session_id: None,
                            started_at: None,
                        }),
                        Err(e) => self.record_error = Some(e),
                    }
                }
            }
            Some(_) => {
                if ui.button("Start recording").clicked() {
                    match self.send_to_agent("start").map(|r| started_session_id(&r)) {
                        Ok(Some(id)) => {
                            self.link.assume(AgentStatus {
                                recording: true,
                                session_id: Some(id),
                                started_at: None,
                            });
                            action = Some(Action::OpenDetail(id));
                        }
                        Ok(None) => {}
                        Err(e) => self.record_error = Some(e),
                    }
                }
            }
            None => {
                ui.weak("Agent not running").on_hover_text(
                    "The tray starts the agent. Recording controls appear here once it's \
                     running.",
                );
            }
        }
        if let Some(e) = &self.record_error {
            ui.colored_label(egui::Color32::YELLOW, e);
        }
        action
    }

    /// `Ok(reply)` for an `OK` reply; otherwise the message to show.
    fn send_to_agent(&mut self, command: &str) -> Result<String, String> {
        self.record_error = None;
        let port = agent_config::read_port_file(&agent_config::port_file_path())
            .ok_or_else(|| "The agent isn't running.".to_string())?;
        let reply = agent_config::send_command(port, command)
            .map_err(|e| format!("'{command}' failed: {e:#}"))?;
        log::info!("'{command}' -> {reply}");
        if reply.starts_with("OK") {
            Ok(reply)
        } else {
            Err(format!("'{command}' refused: {reply}"))
        }
    }
}

/// The new session's id from a `start` reply (`OK session_id=12`).
fn started_session_id(reply: &str) -> Option<i64> {
    reply
        .split_whitespace()
        .find_map(|f| f.strip_prefix("session_id="))?
        .parse()
        .ok()
}

impl eframe::App for GhostPerfApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut top_action = None;
        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("GhostPerf");
                ui.separator();
                if ui.button("Sessions").clicked() {
                    top_action = Some(Action::BackToSessions);
                }
                if ui.button("Settings").clicked() {
                    top_action = Some(Action::OpenSettings);
                }
                ui.separator();
                if let Some(action) = self.recording_controls(ui) {
                    top_action = Some(action);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.db_path.display().to_string()).weak(),
                        )
                        .truncate(),
                    );
                });
            });
        });
        if let Some(action) = top_action {
            self.apply(action);
        }

        // Export bar for the open session: a bottom panel, like a status bar,
        // so it stays visible however far the page below is scrolled. It has
        // to be added before the CentralPanel, which takes the space left
        // over.
        if self.db_open_error.is_none() {
            if let View::Detail(detail) = &mut self.view {
                egui::Panel::bottom("export_bar").show(ui, |ui| {
                    ui.add_space(2.0);
                    detail.export_controls(ui);
                });
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(err) = &self.db_open_error {
                ui.colored_label(
                    egui::Color32::RED,
                    format!("Couldn't open {}: {err}", self.db_path.display()),
                );
                ui.label("Start a recording from the tray first, or check Settings for the configured DB location.");
                return;
            }

            let Some(db) = &self.db else { return };
            let link = &self.link;
            let action = egui::ScrollArea::vertical()
                .show(ui, |ui| match &mut self.view {
                    // These two watch the recording session themselves:
                    // the list for its row's figures, the detail view while
                    // it shows a live session.
                    View::Sessions(v) => v.ui(ui, db, link),
                    View::Detail(v) => v.ui(ui, db, link),
                    View::Settings(v) => {
                        link.watch(None);
                        v.ui(ui)
                    }
                })
                .inner;
            if let Some(action) = action {
                self.apply(action);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_reply_carries_the_new_session_id() {
        assert_eq!(started_session_id("OK session_id=12"), Some(12));
        assert_eq!(
            started_session_id("ERR a session is already recording"),
            None
        );
    }
}

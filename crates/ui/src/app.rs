use std::path::PathBuf;

use agent_config::AgentStatus;

use crate::agent_link::AgentLink;
use crate::data::Db;
use crate::startup::Startup;
use crate::theme;
use crate::views::trailing::Trailing;
use crate::views::{compare, session_detail, session_list, settings};

pub enum View {
    Sessions(Box<session_list::SessionsView>),
    Detail(Box<session_detail::DetailView>),
    Compare(Box<compare::CompareView>),
    Settings(Box<settings::SettingsView>),
}

/// What a view asked the shell to do after handling a frame's input —
/// views don't mutate `App::view` directly so they don't need a reference
/// back to the enclosing enum.
pub enum Action {
    OpenDetail(i64),
    OpenCompare(Option<i64>, Option<i64>),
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
            Some(db) => View::Sessions(Box::new(session_list::SessionsView::new(db))),
            None => View::Sessions(Box::new(session_list::SessionsView::empty())),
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
                        Ok(detail) => self.view = View::Detail(Box::new(detail)),
                        Err(e) => log::error!("failed to open session {id}: {e:#}"),
                    }
                }
            }
            Action::OpenCompare(a, b) => {
                if let Some(db) = &self.db {
                    self.view = View::Compare(Box::new(compare::CompareView::load(db, a, b)));
                }
            }
            Action::OpenSettings => {
                self.view = View::Settings(Box::new(settings::SettingsView::load()));
            }
            Action::BackToSessions => {
                self.view = View::Sessions(Box::new(match &self.db {
                    Some(db) => session_list::SessionsView::new(db),
                    None => session_list::SessionsView::empty(),
                }));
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
                flight_recorder,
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
                            flight_recorder,
                            flight_capture_session_id: None,
                        }),
                        Err(e) => self.record_error = Some(e),
                    }
                }
            }
            Some(st) => {
                if let Some(id) = st.flight_capture_session_id {
                    let viewing = matches!(&self.view, View::Detail(d) if d.session_id() == id);
                    let marker = egui::RichText::new(format!("● Saving Flight Recorder #{id}"))
                        .color(theme::WARN);
                    if ui
                        .add_enabled(!viewing, egui::Button::new(marker))
                        .on_hover_text(
                            "Open the Flight Recorder session capturing post-trigger context",
                        )
                        .clicked()
                    {
                        action = Some(Action::OpenDetail(id));
                    }
                }
                if st.flight_recorder {
                    let label = if st.flight_capture_session_id.is_some() {
                        "Extend Flight Recorder"
                    } else {
                        "Save Flight Recorder"
                    };
                    if ui
                        .button(label)
                        .on_hover_text(
                            "Save the Flight Recorder ring buffer and keep capturing post-trigger \
                             context; pressing again within the Flight Recorder window merges into \
                             the same session",
                        )
                        .clicked()
                    {
                        match self
                            .send_to_agent("save_buffer")
                            .map(|r| started_session_id(&r))
                        {
                            Ok(Some(id)) => {
                                self.link.assume(AgentStatus {
                                    recording: false,
                                    session_id: None,
                                    started_at: None,
                                    flight_recorder: st.flight_recorder,
                                    flight_capture_session_id: Some(id),
                                });
                                action = Some(Action::OpenDetail(id));
                            }
                            Ok(None) => {}
                            Err(e) => self.record_error = Some(e),
                        }
                    }
                }
                if ui.button("Start recording").clicked() {
                    match self.send_to_agent("start").map(|r| started_session_id(&r)) {
                        Ok(Some(id)) => {
                            self.link.assume(AgentStatus {
                                recording: true,
                                session_id: Some(id),
                                started_at: None,
                                flight_recorder: st.flight_recorder,
                                flight_capture_session_id: None,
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
        // The database path used to sit at the right of this bar on every
        // page; it's in Settings, where it's looked for.
        let bar = egui::Frame::new()
            .fill(theme::CARD)
            .inner_margin(egui::Margin::symmetric(16, 8));
        let on_sessions = matches!(self.view, View::Sessions(_));
        let on_compare = matches!(self.view, View::Compare(_));
        let on_settings = matches!(self.view, View::Settings(_));
        let mut tab_action = None;
        egui::Panel::top("top_bar").frame(bar).show(ui, |ui| {
            let trailing = Trailing::new(ui, "recording-controls");
            let mut controls = |ui: &mut egui::Ui| {
                if let Some(action) = self.recording_controls(ui) {
                    top_action = Some(action);
                }
            };
            let mut below = true;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("GhostPerf")
                        .size(17.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(12.0);
                if ui.selectable_label(on_sessions, "Sessions").clicked() {
                    tab_action = Some(Action::BackToSessions);
                }
                if ui.selectable_label(on_compare, "Compare").clicked() {
                    tab_action = Some(Action::OpenCompare(None, None));
                }
                if ui.selectable_label(on_settings, "Settings").clicked() {
                    tab_action = Some(Action::OpenSettings);
                }
                if trailing.fits(ui) {
                    below = false;
                    trailing.show_right(ui, &mut controls);
                }
            });
            if below {
                trailing.show(ui, &mut controls);
            }
        });
        if let Some(action) = tab_action.or(top_action) {
            self.apply(action);
        }

        let page = egui::Frame::new()
            .fill(theme::BG)
            .inner_margin(egui::Margin::symmetric(20, 14));
        egui::CentralPanel::default().frame(page).show(ui, |ui| {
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
            // The right margin keeps the page clear of the scroll bar, which
            // egui draws over the content.
            let page = egui::Frame::new().inner_margin(egui::Margin {
                right: 14,
                ..Default::default()
            });
            let action = egui::ScrollArea::vertical()
                .show(ui, |ui| page.show(ui, |ui| match &mut self.view {
                    // These two watch the recording session themselves:
                    // the list for its row's figures, the detail view while
                    // it shows a live session.
                    View::Sessions(v) => v.ui(ui, db, link),
                    View::Detail(v) => v.ui(ui, db, link),
                    View::Compare(v) => {
                        link.watch(None);
                        v.ui(ui, db)
                    }
                    View::Settings(v) => {
                        link.watch(None);
                        v.ui(ui, link)
                    }
                }).inner)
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

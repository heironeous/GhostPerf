use std::time::Instant;

use egui_extras::{Column, TableBuilder};
use storage::{PendingData, SessionSummary};

use crate::agent_link::AgentLink;
use crate::app::Action;
use crate::data::{Db, SessionRow};
use crate::format::{format_datetime, format_duration, format_pct, format_started};
use crate::live;
use crate::summary::event_label;
use crate::theme;
use crate::views::confirm_delete::{self, Choice};

/// How often the list checks whether the agent has written to the
/// database. egui only repaints on input, so without a scheduled repaint the
/// check would only run when the mouse moves over the window.
const CHANGE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

pub struct SessionsView {
    rows: Vec<SessionRow>,
    /// `Db::data_version` as of the last `refresh`. The list used to load
    /// only when the view was opened, so a session recorded while it was on
    /// screen didn't appear until you navigated away and back.
    seen_version: Option<i64>,
    load_error: Option<String>,
    /// `(session_id, in-progress label text)` — only one row editable at a time.
    renaming: Option<(i64, String)>,
    /// Session id awaiting a second click to actually delete.
    delete_confirm: Option<i64>,
    /// When `rows` were last read from the database.
    refreshed_at: Instant,
    /// The recording session's unflushed data (Phase 7), added to its row's
    /// figures so they move every second rather than every flush. Only kept
    /// from a `tail` requested after `refreshed_at`: an older one can hold
    /// samples and events that the refresh already read from disk, which
    /// would then count twice. Cleared on every refresh for the same reason.
    pending: Option<PendingData>,
}

impl SessionsView {
    pub fn new(db: &Db) -> Self {
        let mut view = Self::empty();
        view.refresh(db);
        view
    }

    pub fn empty() -> Self {
        Self {
            rows: Vec::new(),
            seen_version: None,
            load_error: None,
            renaming: None,
            delete_confirm: None,
            refreshed_at: Instant::now(),
            pending: None,
        }
    }

    fn refresh(&mut self, db: &Db) {
        // Read before listing: a commit landing between the two then shows
        // up as a change on the next check, rather than being missed.
        self.seen_version = db.data_version().ok();
        self.refreshed_at = Instant::now();
        self.pending = None;
        match db.list_session_rows() {
            Ok(rows) => {
                self.rows = rows;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(format!("{e:#}")),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, db: &Db, link: &AgentLink) -> Option<Action> {
        // The agent writes a session row when recording starts, its samples
        // at every flush (10 s by default), and its end on stop; each of
        // those changes the version. Checking it is a single PRAGMA, so the
        // list (one summary query per session) is only reloaded on a change.
        // The repaint also keeps a recording session's duration ticking.
        ui.ctx().request_repaint_after(CHANGE_POLL);
        if db.data_version().ok() != self.seen_version {
            self.refresh(db);
        }

        // The recording session, if the agent says one is and it's listed:
        // fetch what it hasn't flushed yet, newer than what's on disk.
        let recording = link
            .status()
            .filter(|s| s.recording)
            .and_then(|s| s.session_id)
            .and_then(|id| self.rows.iter().find(|r| r.session.id == id))
            .map(|r| (r.session.id, r.summary.last_sample_ts.unwrap_or(i64::MIN)));
        link.watch(recording);
        match recording {
            Some((id, _)) => {
                if let Some((requested, tail)) = link.take_tail(id) {
                    if requested >= self.refreshed_at {
                        self.pending = Some(tail);
                    }
                }
            }
            None => self.pending = None,
        }
        let recording_id = recording.map(|(id, _)| id);

        if let Some(err) = &self.load_error {
            ui.colored_label(egui::Color32::RED, err);
        }
        if self.rows.is_empty() && self.load_error.is_none() {
            ui.label("No sessions recorded yet. Start one from the tray.");
            return None;
        }

        let mut action = None;
        let mut dirty = false;

        // Five columns, where there were nine: the averages, memory and
        // temperatures are all on the session's own page, and a table that
        // wide ran its Open/Rename/Delete buttons off the right edge of a
        // narrow window with no way to scroll to them. A click on the row
        // opens it, and the rest is in the menu at the start of the row,
        // which nothing can push out of view.
        TableBuilder::new(ui)
            .striped(true)
            .sense(egui::Sense::click())
            // Centred, so the text lines up with the row's menu button.
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            // As wide as what's in them and no wider: minimums sized for
            // the old figures left room to spare that a narrow window
            // didn't have.
            .column(Column::auto()) // menu
            .column(Column::auto()) // started
            .column(Column::auto().at_least(50.0)) // duration
            .column(Column::remainder().at_least(60.0).clip(true)) // label
            .column(Column::auto()) // peak cpu
            .column(Column::auto()) // events
            .header(20.0, |mut header| {
                for label in ["", "Started", "Duration", "Label", "Peak CPU", "Events"] {
                    header.col(|ui| {
                        ui.label(theme::caption(label));
                    });
                }
            })
            .body(|mut body| {
                for row in &self.rows {
                    let id = row.session.id;
                    let is_recording = recording_id == Some(id);
                    let merged: Option<SessionSummary> = self
                        .pending
                        .as_ref()
                        .filter(|_| is_recording)
                        .map(|p| live::with_pending(&row.summary, &p.samples, &p.events));
                    let summary = merged.as_ref().unwrap_or(&row.summary);
                    let editing =
                        matches!(&self.renaming, Some((editing_id, _)) if *editing_id == id);
                    body.row(28.0, |mut tr| {
                        tr.col(|ui| {
                            ui.menu_button("⋯", |ui| {
                                if ui.button("Open").clicked() {
                                    action = Some(Action::OpenDetail(id));
                                    ui.close();
                                }
                                if ui.button("Rename").clicked() {
                                    self.renaming =
                                        Some((id, row.session.label.clone().unwrap_or_default()));
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .button(egui::RichText::new("Delete…").color(theme::BAD))
                                    .clicked()
                                {
                                    self.delete_confirm = Some(id);
                                    ui.close();
                                }
                            })
                            .response
                            .on_hover_text("Open, rename or delete");
                        });
                        tr.col(|ui| {
                            ui.label(format_started(row.session.started_at))
                                .on_hover_text(format_datetime(row.session.started_at));
                        });
                        tr.col(|ui| {
                            if is_recording {
                                // A dot rather than the word, to keep the
                                // column narrow.
                                ui.label(
                                    egui::RichText::new(format!(
                                        "● {}",
                                        format_duration(
                                            row.session.started_at,
                                            Some(live::now_millis()),
                                        )
                                    ))
                                    .color(theme::RECORDING),
                                )
                                .on_hover_text("Recording now");
                            } else {
                                ui.label(format_duration(
                                    row.session.started_at,
                                    row.session.ended_at,
                                ));
                            }
                        });
                        tr.col(|ui| {
                            if let Some((_, text)) = self.renaming.as_mut().filter(|_| editing) {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(text)
                                        .hint_text("Label")
                                        .desired_width(f32::INFINITY),
                                );
                                if !resp.has_focus() && !resp.lost_focus() {
                                    resp.request_focus();
                                }
                                if resp.lost_focus() {
                                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                        let label = (!text.trim().is_empty())
                                            .then(|| text.trim().to_string());
                                        if let Err(e) = db.rename(id, label.as_deref()) {
                                            log::error!("rename failed: {e:#}");
                                        }
                                        dirty = true;
                                    }
                                    // Enter saves; Escape or clicking away
                                    // leaves the label as it was.
                                    self.renaming = None;
                                }
                                return;
                            }
                            match row.session.label.as_deref().map(str::trim) {
                                Some(label) if !label.is_empty() => ui.label(label),
                                _ => ui.label(theme::caption("—")),
                            };
                        });
                        tr.col(|ui| {
                            ui.label(summary.peak_cpu_pct.map_or_else(|| "—".into(), format_pct));
                        });
                        tr.col(|ui| {
                            let total: i64 = summary.event_counts.iter().map(|(_, c)| c).sum();
                            if total > 0 {
                                let lines: Vec<String> = summary
                                    .event_counts
                                    .iter()
                                    .map(|(kind, n)| format!("{n} × {}", event_label(kind)))
                                    .collect();
                                ui.label(
                                    egui::RichText::new(format!("● {total}")).color(theme::WARN),
                                )
                                .on_hover_text(lines.join("\n"));
                            } else {
                                ui.label(theme::caption("—"));
                            }
                        });
                        // Not while its label is being typed: a click beside
                        // the box should end the edit, not leave the page.
                        let row_response = tr.response();
                        if !editing {
                            if row_response.clicked() {
                                action = Some(Action::OpenDetail(id));
                            }
                            row_response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                    });
                }
            });

        if let Some(id) = self.delete_confirm {
            match self.rows.iter().find(|r| r.session.id == id) {
                // Gone already (deleted from the detail view, or by
                // retention): nothing to ask about.
                None => self.delete_confirm = None,
                Some(row) => match confirm_delete::show(ui.ctx(), &row.session) {
                    Some(Choice::Delete) => {
                        if let Err(e) = db.delete(id) {
                            log::error!("delete failed: {e:#}");
                        }
                        self.delete_confirm = None;
                        dirty = true;
                    }
                    Some(Choice::Cancel) => self.delete_confirm = None,
                    None => {}
                },
            }
        }

        if dirty {
            self.refresh(db);
        }
        action
    }
}

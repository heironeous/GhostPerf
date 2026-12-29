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
    /// Case-insensitive search across label, formatted date, `#id`, and host info.
    search: String,
    /// When true, only list sessions with at least one recorded (or pending) event.
    only_with_events: bool,
}

fn matches_filter(row: &SessionRow, event_total: i64, query: &str, only_with_events: bool) -> bool {
    if only_with_events && event_total == 0 {
        return false;
    }
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    if row
        .session
        .label
        .as_deref()
        .is_some_and(|l| l.to_ascii_lowercase().contains(&q))
    {
        return true;
    }
    if format_datetime(row.session.started_at)
        .to_ascii_lowercase()
        .contains(&q)
    {
        return true;
    }
    if format!("#{}", row.session.id).contains(&q) {
        return true;
    }
    if row
        .session
        .host_info
        .as_deref()
        .is_some_and(|h| h.to_ascii_lowercase().contains(&q))
    {
        return true;
    }
    false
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
            search: String::new(),
            only_with_events: false,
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

        // The active session (manual recording or Flight Recorder post-trigger
        // capture), if the agent says one is live and it's listed: fetch what
        // it hasn't flushed yet, newer than what's on disk.
        let status = link.status();
        let active = status
            .and_then(|s| s.active_session_id())
            .and_then(|id| self.rows.iter().find(|r| r.session.id == id))
            .map(|r| (r.session.id, r.summary.last_sample_ts.unwrap_or(i64::MIN)));
        link.watch(active);
        match active {
            Some((id, _)) => {
                if let Some((requested, tail)) = link.take_tail(id) {
                    if requested >= self.refreshed_at {
                        self.pending = Some(tail);
                    }
                }
            }
            None => self.pending = None,
        }
        let active_id = active.map(|(id, _)| id);
        let active_is_flight_capture =
            status.is_some_and(|s| !s.recording && s.flight_capture_session_id == active_id);

        if let Some(err) = &self.load_error {
            ui.colored_label(egui::Color32::RED, err);
        }
        if self.rows.is_empty() && self.load_error.is_none() {
            ui.label("No sessions recorded yet. Start one from the tray.");
            return None;
        }

        let mut action = None;
        let mut dirty = false;

        // Pre-compute filtered indices so we can show match counts and render
        // only matching rows in the table.
        let filtered_indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                let is_active = active_id == Some(row.session.id);
                let merged: Option<SessionSummary> = self
                    .pending
                    .as_ref()
                    .filter(|_| is_active)
                    .map(|p| live::with_pending(&row.summary, &p.samples, &p.events));
                let summary = merged.as_ref().unwrap_or(&row.summary);
                let total: i64 = summary.event_counts.iter().map(|(_, c)| c).sum();
                matches_filter(row, total, &self.search, self.only_with_events)
            })
            .map(|(i, _)| i)
            .collect();

        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search by label, date, or #id…")
                    .desired_width(220.0),
            );
            if !self.search.is_empty()
                && ui.small_button("✖").on_hover_text("Clear search").clicked()
            {
                self.search.clear();
            }
            if ui
                .add(egui::Button::new("Has events").selected(self.only_with_events))
                .on_hover_text(
                    "Show only sessions with stalls, spikes, throttling, or Event Log entries",
                )
                .clicked()
            {
                self.only_with_events = !self.only_with_events;
            }
            if !self.search.trim().is_empty() || self.only_with_events {
                ui.label(theme::caption(format!(
                    "Showing {} of {}",
                    filtered_indices.len(),
                    self.rows.len()
                )));
            }
        });
        ui.add_space(6.0);

        if filtered_indices.is_empty() {
            ui.weak("No sessions match the current filter.");
            return None;
        }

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
                for idx in filtered_indices {
                    let row = &self.rows[idx];
                    let id = row.session.id;
                    let is_active = active_id == Some(id);
                    let merged: Option<SessionSummary> = self
                        .pending
                        .as_ref()
                        .filter(|_| is_active)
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
                                if ui.button("Compare…").clicked() {
                                    action = Some(Action::OpenCompare(Some(id), None));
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
                            if is_active {
                                let (color, tip) = if active_is_flight_capture {
                                    (
                                        theme::WARN,
                                        "Capturing Flight Recorder post-trigger context…",
                                    )
                                } else {
                                    (theme::RECORDING, "Recording now")
                                };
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
                                    .color(color),
                                )
                                .on_hover_text(tip);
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

#[cfg(test)]
mod tests {
    use super::*;
    use storage::Session;

    fn row(id: i64, started_at: i64, label: Option<&str>, events: i64) -> SessionRow {
        SessionRow {
            session: Session {
                id,
                started_at,
                ended_at: Some(started_at + 10_000),
                label: label.map(str::to_string),
                host_info: Some("Windows 11 · RTX 3060 Ti".into()),
            },
            summary: SessionSummary {
                sample_count: 10,
                avg_cpu_pct: Some(25.0),
                peak_cpu_pct: Some(60.0),
                peak_mem_used_mb: Some(8000.0),
                peak_mem_used_pct: Some(50.0),
                event_counts: if events > 0 {
                    vec![("stall".into(), events)]
                } else {
                    Vec::new()
                },
                peak_temps: Vec::new(),
                last_sample_ts: Some(started_at + 9_000),
            },
        }
    }

    #[test]
    fn session_filter_matches_label_date_id_and_has_events() {
        let r1 = row(12, 1_794_916_800_000, Some("Cyberpunk stutter"), 2);
        let r2 = row(13, 1_794_916_800_000, None, 0);

        assert!(matches_filter(&r1, 2, "", false));
        assert!(matches_filter(&r1, 2, "CYBER", false));
        assert!(matches_filter(&r1, 2, "#12", false));
        assert!(matches_filter(&r1, 2, "2026-11", false));
        assert!(!matches_filter(&r1, 2, "blender", false));

        assert!(matches_filter(&r1, 2, "", true));
        assert!(!matches_filter(&r2, 0, "", true));
        assert!(matches_filter(&r2, 0, "#13", false));
    }
}

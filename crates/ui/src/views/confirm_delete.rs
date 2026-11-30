//! The "delete this session?" dialog, shared by the session list and the
//! detail view.
//!
//! It used to be a Confirm delete / Cancel pair in place of the Delete
//! button. In the list that's the right-most column of a table wider than a
//! small window, and nothing scrolls sideways, so Cancel could end up past
//! the window's edge, reachable only by making the window bigger. A modal is
//! centred in the window, whatever its size.

use storage::Session;

use crate::format::{format_datetime, format_duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Delete,
    Cancel,
}

/// Shows the dialog for `session` this frame. `None` while it's still open;
/// Escape or a click outside it counts as Cancel.
pub fn show(ctx: &egui::Context, session: &Session) -> Option<Choice> {
    let mut choice = None;
    let modal =
        egui::Modal::new(egui::Id::unique(("ghostperf-delete", session.id))).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.heading(format!("Delete session #{}?", session.id));
            ui.label(describe(session));
            ui.label("Its samples and events go with it. This can't be undone.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let delete =
                    egui::Button::new(egui::RichText::new("Delete").color(egui::Color32::RED));
                if ui.add(delete).clicked() {
                    choice = Some(Choice::Delete);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });
    if choice.is_none() && modal.should_close() {
        choice = Some(Choice::Cancel);
    }
    choice
}

/// Which session this is, as the list shows it: `"Game crash", started
/// 2026-11-30 20:06:26, 42s`.
fn describe(session: &Session) -> String {
    let started = format_datetime(session.started_at);
    let duration = format_duration(session.started_at, session.ended_at);
    match session.label.as_deref().map(str::trim) {
        Some(label) if !label.is_empty() => format!("\"{label}\", started {started}, {duration}"),
        _ => format!("Started {started}, {duration}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(label: Option<&str>) -> Session {
        Session {
            id: 7,
            started_at: 0,
            ended_at: Some(42_000),
            label: label.map(str::to_string),
            host_info: None,
        }
    }

    #[test]
    fn names_the_session_by_label_or_start_time() {
        let started = format_datetime(0);
        let duration = format_duration(0, Some(42_000));
        assert_eq!(
            describe(&session(Some("Game crash"))),
            format!("\"Game crash\", started {started}, {duration}")
        );
        assert_eq!(
            describe(&session(None)),
            format!("Started {started}, {duration}")
        );
        assert_eq!(
            describe(&session(Some("  "))),
            format!("Started {started}, {duration}")
        );
    }
}

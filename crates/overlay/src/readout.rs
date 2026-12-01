//! What the overlay draws: a rounded dark panel with a row each for CPU,
//! RAM and GPU (a usage bar, the figure, and the temperature where there
//! is one), and the board's temperature under them.
//!
//! It used to be four lines of plain text on a square black box, which
//! read as a debug readout. Painted directly rather than laid out with
//! widgets, so every row and column stays put as the numbers change: a
//! figure going from 9% to 10% mustn't shift the bar next to it.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind};

use crate::live_reply::LiveReading;

/// Logical size of the window, which is all panel.
pub const SIZE: (f32, f32) = (232.0, 108.0);

const PAD: f32 = 12.0;
const ROW_HEIGHT: f32 = 24.0;
const LABEL_WIDTH: f32 = 38.0;
const BAR_WIDTH: f32 = 84.0;
const BAR_HEIGHT: f32 = 5.0;
/// Right edges of the two figure columns, from the panel's left.
const VALUE_RIGHT: f32 = PAD + LABEL_WIDTH + BAR_WIDTH + 48.0;
const TEMP_RIGHT: f32 = SIZE.0 - PAD;

// The columns and rows fit the panel, with room for a three-digit figure
// between the bar and the temperature. Checked at compile time, so
// changing a size can't silently overlap them.
const _: () = assert!(PAD + LABEL_WIDTH + BAR_WIDTH < VALUE_RIGHT - 30.0);
const _: () = assert!(VALUE_RIGHT + 30.0 < TEMP_RIGHT);
const _: () = assert!(PAD + 3.0 * ROW_HEIGHT + 12.0 <= SIZE.1);

const TEXT: Color32 = Color32::from_rgb(0xec, 0xef, 0xf4);
const MUTED: Color32 = Color32::from_rgb(0x9a, 0xa1, 0xae);
const TRACK: Color32 = Color32::from_rgba_premultiplied(0x30, 0x30, 0x30, 0x60);
const NORMAL: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
const WARN: Color32 = Color32::from_rgb(0xf2, 0xc1, 0x4e);
const HOT: Color32 = Color32::from_rgb(0xef, 0x5b, 0x5b);
pub const EDIT_ACCENT: Color32 = Color32::from_rgb(255, 176, 32);

/// One row: a usage figure and the temperature of the same part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meter {
    pub label: &'static str,
    pub pct: Option<f32>,
    pub temp_c: Option<f32>,
}

pub fn meters(r: &LiveReading) -> [Meter; 3] {
    [
        Meter {
            label: "CPU",
            pct: Some(r.cpu_pct),
            temp_c: r.cpu_temp_c,
        },
        Meter {
            label: "RAM",
            pct: r.mem_used_pct,
            temp_c: None,
        },
        Meter {
            label: "GPU",
            pct: r.gpu_pct,
            temp_c: r.gpu_temp_c,
        },
    ]
}

/// `42%`, whole percent: tenths flicker too fast to read at a glance.
pub fn format_pct(pct: Option<f32>) -> String {
    pct.map_or_else(
        || "—".to_string(),
        |v| format!("{:.0}%", v.clamp(0.0, 100.0)),
    )
}

pub fn format_temp(temp_c: Option<f32>) -> String {
    temp_c.map_or_else(String::new, |t| format!("{t:.0}°"))
}

fn usage_color(pct: f32) -> Color32 {
    if pct >= 90.0 {
        HOT
    } else if pct >= 70.0 {
        WARN
    } else {
        NORMAL
    }
}

fn temp_color(c: f32) -> Color32 {
    if c >= 85.0 {
        HOT
    } else if c >= 75.0 {
        WARN
    } else {
        MUTED
    }
}

/// What to draw in the panel.
pub enum Content<'a> {
    Live(&'a LiveReading),
    /// A one-line state ("Agent not running") under the name.
    Message(&'a str),
    /// Edit mode: how to move it and how to lock it again.
    Editing,
}

/// Paints the panel filling `rect`, every color faded by `opacity`.
pub fn paint(painter: &egui::Painter, rect: Rect, opacity: f32, content: Content<'_>) {
    let fade = |c: Color32| c.gamma_multiply(opacity);
    let editing = matches!(content, Content::Editing);
    painter.rect(
        rect.shrink(0.5),
        CornerRadius::same(10),
        fade(Color32::from_black_alpha(185)),
        Stroke::new(
            if editing { 2.0 } else { 1.0 },
            if editing {
                EDIT_ACCENT
            } else {
                fade(Color32::from_white_alpha(22))
            },
        ),
        StrokeKind::Inside,
    );
    let at = |x: f32, y: f32| Pos2::new(rect.left() + x, rect.top() + y);
    let small = FontId::proportional(11.0);
    let figure = FontId::proportional(14.0);

    match content {
        Content::Live(reading) => {
            for (i, m) in meters(reading).iter().enumerate() {
                let mid = PAD + ROW_HEIGHT * (i as f32 + 0.5);
                painter.text(
                    at(PAD, mid),
                    Align2::LEFT_CENTER,
                    m.label,
                    small.clone(),
                    fade(MUTED),
                );
                let track = Rect::from_min_size(
                    at(PAD + LABEL_WIDTH, mid - BAR_HEIGHT / 2.0),
                    egui::vec2(BAR_WIDTH, BAR_HEIGHT),
                );
                painter.rect_filled(track, CornerRadius::same(3), fade(TRACK));
                if let Some(pct) = m.pct {
                    let mut fill = track;
                    fill.set_width(BAR_WIDTH * pct.clamp(0.0, 100.0) / 100.0);
                    painter.rect_filled(fill, CornerRadius::same(3), fade(usage_color(pct)));
                }
                painter.text(
                    at(VALUE_RIGHT, mid),
                    Align2::RIGHT_CENTER,
                    format_pct(m.pct),
                    figure.clone(),
                    fade(if m.pct.is_some() { TEXT } else { MUTED }),
                );
                if let Some(t) = m.temp_c {
                    painter.text(
                        at(TEMP_RIGHT, mid),
                        Align2::RIGHT_CENTER,
                        format_temp(Some(t)),
                        figure.clone(),
                        fade(temp_color(t)),
                    );
                }
            }
            // An ACPI zone: a motherboard or chassis sensor, often a fixed
            // placeholder value (see `storage::SensorKind::Board`), so it's
            // a footnote rather than a row of its own.
            if let Some(t) = reading.board_temp_c {
                painter.text(
                    at(PAD, rect.height() - PAD + 2.0),
                    Align2::LEFT_BOTTOM,
                    format!("Board {t:.0}°"),
                    small,
                    fade(MUTED),
                );
            }
        }
        Content::Message(message) => {
            painter.text(
                at(PAD, PAD + 8.0),
                Align2::LEFT_CENTER,
                "GhostPerf",
                small,
                fade(MUTED),
            );
            painter.text(
                at(PAD, rect.height() / 2.0 + 6.0),
                Align2::LEFT_CENTER,
                message,
                figure,
                fade(TEXT),
            );
        }
        Content::Editing => {
            painter.text(
                at(PAD, PAD + 10.0),
                Align2::LEFT_CENTER,
                "Drag to move",
                FontId::proportional(15.0),
                EDIT_ACCENT,
            );
            painter.text(
                at(PAD, PAD + 40.0),
                Align2::LEFT_CENTER,
                "Untick \"Move Overlay\"",
                small.clone(),
                TEXT,
            );
            painter.text(
                at(PAD, PAD + 56.0),
                Align2::LEFT_CENTER,
                "in the tray to lock it here",
                small,
                TEXT,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading() -> LiveReading {
        LiveReading {
            cpu_pct: 12.3,
            mem_used_pct: Some(45.6),
            gpu_pct: None,
            cpu_temp_c: None,
            gpu_temp_c: Some(61.5),
            board_temp_c: Some(27.9),
            age_ms: 0,
            ts: None,
        }
    }

    #[test]
    fn a_row_each_for_cpu_ram_and_gpu() {
        let m = meters(&reading());
        assert_eq!(
            m.map(|m| m.label),
            ["CPU", "RAM", "GPU"],
            "the board's temperature isn't a row"
        );
        assert_eq!(m[0].pct, Some(12.3));
        assert_eq!(m[2].pct, None);
        assert_eq!(m[2].temp_c, Some(61.5));
    }

    #[test]
    fn figures_are_whole_and_missing_ones_are_dashes() {
        assert_eq!(format_pct(Some(12.3)), "12%");
        assert_eq!(format_pct(Some(99.6)), "100%");
        assert_eq!(format_pct(None), "—");
        assert_eq!(format_temp(Some(61.5)), "62°");
        assert_eq!(format_temp(None), "");
    }

    #[test]
    fn colors_step_up_with_load_and_heat() {
        assert_eq!(usage_color(40.0), NORMAL);
        assert_eq!(usage_color(75.0), WARN);
        assert_eq!(usage_color(95.0), HOT);
        assert_eq!(temp_color(60.0), MUTED);
        assert_eq!(temp_color(80.0), WARN);
        assert_eq!(temp_color(90.0), HOT);
    }
}

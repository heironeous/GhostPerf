//! Table-driven overlay renderer: a rounded dark panel with one row per active
//! entry in `live_reply::METRICS` (usage bar, figure, optional temperature,
//! and optional gap-breaking sparkline underneath) plus board temperature.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Shape, Stroke, StrokeKind};

use crate::history::OverlayHistory;
use crate::live_reply::{LiveReading, MetricScale, MetricSpec, METRICS};

pub const WIDTH: f32 = 232.0;

const PAD: f32 = 12.0;
const ROW_COMPACT: f32 = 24.0;
const ROW_WITH_SPARKLINE: f32 = 38.0;
const SPARK_HEIGHT: f32 = 11.0;
const BOARD_FOOTER: f32 = 14.0;
const LABEL_WIDTH: f32 = 38.0;
const BAR_WIDTH: f32 = 84.0;
const BAR_HEIGHT: f32 = 5.0;
/// Right edges of the two figure columns, from the panel's left.
const VALUE_RIGHT: f32 = PAD + LABEL_WIDTH + BAR_WIDTH + 48.0;
const TEMP_RIGHT: f32 = WIDTH - PAD;

const _: () = assert!(PAD + LABEL_WIDTH + BAR_WIDTH < VALUE_RIGHT - 30.0);
const _: () = assert!(VALUE_RIGHT + 30.0 < TEMP_RIGHT);

const TEXT: Color32 = Color32::from_rgb(0xec, 0xef, 0xf4);
const MUTED: Color32 = Color32::from_rgb(0x9a, 0xa1, 0xae);
const TRACK: Color32 = Color32::from_rgba_premultiplied(0x30, 0x30, 0x30, 0x60);
const NORMAL: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
const WARN: Color32 = Color32::from_rgb(0xf2, 0xc1, 0x4e);
const HOT: Color32 = Color32::from_rgb(0xef, 0x5b, 0x5b);
const ACCENT: Color32 = Color32::from_rgb(0x5a, 0xa2, 0xff);
pub const EDIT_ACCENT: Color32 = Color32::from_rgb(255, 176, 32);

/// Returns the metrics that should currently occupy rows in the overlay panel.
pub fn active_metrics(reading: Option<&LiveReading>, history: &OverlayHistory) -> Vec<MetricSpec> {
    METRICS
        .iter()
        .copied()
        .filter(|spec| {
            !spec.optional
                || reading.and_then(|r| r.value(spec.kind)).is_some()
                || history.has_any(spec.kind)
        })
        .collect()
}

/// Derives the logical panel `(width, height)` from the active metric table
/// and whether sparklines are enabled, keeping compact 3-row mode at `232×108`.
pub fn panel_size(row_count: usize, show_history: bool) -> (f32, f32) {
    let rows = row_count.max(3) as f32;
    let row_h = if show_history {
        ROW_WITH_SPARKLINE
    } else {
        ROW_COMPACT
    };
    let height = (PAD * 2.0 + rows * row_h + BOARD_FOOTER - 2.0).max(108.0);
    (WIDTH, height)
}

pub fn format_value(spec: &MetricSpec, val: Option<f32>) -> String {
    match val {
        None => "—".to_string(),
        Some(v) => {
            let v = match spec.scale {
                MetricScale::Fixed(lo, hi) => v.clamp(lo, hi),
                MetricScale::Auto { .. } => v.max(0.0),
            };
            format!("{v:.0}{}", spec.unit)
        }
    }
}

pub fn format_temp(temp_c: Option<f32>) -> String {
    temp_c.map_or_else(String::new, |t| format!("{t:.0}°"))
}

fn value_color(spec: &MetricSpec, val: f32) -> Color32 {
    match spec.warn_hot {
        Some((_warn, hot)) if val >= hot => HOT,
        Some((warn, _)) if val >= warn => WARN,
        Some(_) => NORMAL,
        None => ACCENT,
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
    Live {
        reading: &'a LiveReading,
        history: &'a OverlayHistory,
        show_history: bool,
        history_seconds: u32,
        max_gap_ms: i64,
    },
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
        Content::Live {
            reading,
            history,
            show_history,
            history_seconds,
            max_gap_ms,
        } => {
            let rows = active_metrics(Some(reading), history);
            let row_h = if show_history {
                ROW_WITH_SPARKLINE
            } else {
                ROW_COMPACT
            };
            for (i, spec) in rows.iter().enumerate() {
                let row_top = PAD + row_h * i as f32;
                let mid = row_top + ROW_COMPACT * 0.5;
                let val = reading.value(spec.kind);
                let temp = reading.temp(spec.kind);

                painter.text(
                    at(PAD, mid),
                    Align2::LEFT_CENTER,
                    spec.label,
                    small.clone(),
                    fade(MUTED),
                );
                let track = Rect::from_min_size(
                    at(PAD + LABEL_WIDTH, mid - BAR_HEIGHT / 2.0),
                    egui::vec2(BAR_WIDTH, BAR_HEIGHT),
                );
                painter.rect_filled(track, CornerRadius::same(3), fade(TRACK));
                if let Some(v) = val {
                    let frac = match spec.scale {
                        MetricScale::Fixed(lo, hi) if hi > lo => {
                            ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
                        }
                        _ => (v / 240.0).clamp(0.0, 1.0),
                    };
                    let mut fill = track;
                    fill.set_width(BAR_WIDTH * frac);
                    painter.rect_filled(fill, CornerRadius::same(3), fade(value_color(spec, v)));
                }
                painter.text(
                    at(VALUE_RIGHT, mid),
                    Align2::RIGHT_CENTER,
                    format_value(spec, val),
                    figure.clone(),
                    fade(if val.is_some() { TEXT } else { MUTED }),
                );
                if let Some(t) = temp {
                    painter.text(
                        at(TEMP_RIGHT, mid),
                        Align2::RIGHT_CENTER,
                        format_temp(Some(t)),
                        figure.clone(),
                        fade(temp_color(t)),
                    );
                }

                if show_history {
                    let spark_rect = Rect::from_min_max(
                        at(PAD + LABEL_WIDTH, row_top + ROW_COMPACT - 1.0),
                        at(TEMP_RIGHT, row_top + ROW_COMPACT - 1.0 + SPARK_HEIGHT),
                    );
                    let line_color = val.map_or(MUTED, |v| value_color(spec, v));
                    paint_sparkline(
                        painter,
                        spark_rect,
                        spec.scale,
                        &history.segments(spec.kind, history_seconds, max_gap_ms),
                        fade(line_color),
                        fade(TRACK),
                    );
                }
            }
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
                "in the tray or Settings to lock",
                small,
                TEXT,
            );
        }
    }
}

fn paint_sparkline(
    painter: &egui::Painter,
    rect: Rect,
    scale: MetricScale,
    segments: &[Vec<(f32, f32)>],
    color: Color32,
    bg: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(2), bg);
    if segments.is_empty() {
        return;
    }
    let (y_min, y_max) = match scale {
        MetricScale::Fixed(lo, hi) => (lo, hi),
        MetricScale::Auto { min_span } => {
            let mut lo = f32::INFINITY;
            let mut hi = f32::NEG_INFINITY;
            for seg in segments {
                for &(_, y) in seg {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
            }
            if !lo.is_finite() || !hi.is_finite() {
                return;
            }
            let span = (hi - lo).max(min_span);
            let lo = (lo - span * 0.1).max(0.0);
            (lo, lo + span * 1.1)
        }
    };
    let span = (y_max - y_min).max(1e-3);
    let inner = rect.shrink2(egui::vec2(1.0, 1.0));

    for seg in segments {
        if seg.len() == 1 {
            let (xn, y) = seg[0];
            let px = inner.left() + inner.width() * xn.clamp(0.0, 1.0);
            let py = inner.bottom() - inner.height() * ((y - y_min) / span).clamp(0.0, 1.0);
            painter.circle_filled(Pos2::new(px, py), 1.2, color);
            continue;
        }
        let pts: Vec<Pos2> = seg
            .iter()
            .map(|&(xn, y)| {
                let px = inner.left() + inner.width() * xn.clamp(0.0, 1.0);
                let py = inner.bottom() - inner.height() * ((y - y_min) / span).clamp(0.0, 1.0);
                Pos2::new(px, py)
            })
            .collect();
        painter.add(Shape::line(pts, Stroke::new(1.25, color)));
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
            cpu_temp_c: Some(64.2),
            gpu_temp_c: Some(61.5),
            board_temp_c: Some(27.9),
            fps: None,
            age_ms: 0,
            ts: Some(1_000),
        }
    }

    #[test]
    fn active_metrics_include_optional_rows_only_when_present() {
        let h = OverlayHistory::default();
        let r = reading();
        let rows = active_metrics(Some(&r), &h);
        assert_eq!(
            rows.iter().map(|m| m.label).collect::<Vec<_>>(),
            ["CPU", "RAM", "GPU"]
        );

        let mut with_fps = r;
        with_fps.fps = Some(120.0);
        let rows = active_metrics(Some(&with_fps), &h);
        assert_eq!(
            rows.iter().map(|m| m.label).collect::<Vec<_>>(),
            ["CPU", "RAM", "GPU", "FPS"]
        );
    }

    #[test]
    fn panel_size_derives_height_from_row_count_and_sparkline_setting() {
        assert_eq!(panel_size(3, false), (232.0, 108.0));
        let (w, h_spark) = panel_size(3, true);
        assert_eq!(w, 232.0);
        assert!(h_spark > 108.0);
        assert!(panel_size(4, true).1 > h_spark);
    }

    #[test]
    fn figures_and_colors_match_metric_specs() {
        assert_eq!(format_value(&METRICS[0], Some(12.3)), "12%");
        assert_eq!(format_value(&METRICS[0], Some(99.6)), "100%");
        assert_eq!(format_value(&METRICS[0], None), "—");
        assert_eq!(format_value(&METRICS[3], Some(143.7)), "144");
        assert_eq!(format_temp(Some(61.5)), "62°");
        assert_eq!(format_temp(None), "");

        assert_eq!(value_color(&METRICS[0], 40.0), NORMAL);
        assert_eq!(value_color(&METRICS[0], 75.0), WARN);
        assert_eq!(value_color(&METRICS[0], 95.0), HOT);
        assert_eq!(temp_color(60.0), MUTED);
        assert_eq!(temp_color(80.0), WARN);
        assert_eq!(temp_color(90.0), HOT);
    }
}

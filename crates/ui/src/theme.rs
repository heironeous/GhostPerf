//! The viewer's look: one dark theme, a small palette, and the card frame
//! the session view groups things in.
//!
//! egui's stock dark theme draws every widget and plot in near-identical
//! greys with hard edges, so a page of seven charts read as one dense
//! block. This keeps the same layout engine but gives the page fewer,
//! clearer levels: background, cards on it, and an accent for what matters.

use egui::{Color32, CornerRadius, FontId, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0x15, 0x17, 0x1c);
pub const CARD: Color32 = Color32::from_rgb(0x1c, 0x1f, 0x26);
pub const CARD_STROKE: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x38);
/// Plot backgrounds and text fields: a step darker than the cards they sit in.
pub const INSET: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
pub const TEXT: Color32 = Color32::from_rgb(0xe3, 0xe6, 0xec);
pub const MUTED: Color32 = Color32::from_rgb(0x8b, 0x92, 0xa1);
pub const GRID: Color32 = Color32::from_rgb(0x2c, 0x30, 0x3a);

/// A chart's main series.
pub const ACCENT: Color32 = Color32::from_rgb(0x5b, 0x9c, 0xff);
/// A chart's second series (writes, transmit, the CPU limit).
pub const SECOND: Color32 = Color32::from_rgb(0xf0, 0xa3, 0x5e);
pub const GOOD: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
pub const WARN: Color32 = Color32::from_rgb(0xf2, 0xc1, 0x4e);
pub const BAD: Color32 = Color32::from_rgb(0xef, 0x5b, 0x5b);
/// The recording dot.
pub const RECORDING: Color32 = BAD;

/// Extra lines on a chart (more than two temperature sensors).
pub const SERIES: [Color32; 6] = [
    ACCENT,
    SECOND,
    Color32::from_rgb(0x9b, 0x7b, 0xf2),
    GOOD,
    Color32::from_rgb(0x4f, 0xc8, 0xd6),
    Color32::from_rgb(0xe0, 0x6f, 0xb0),
];

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        use TextStyle::*;
        style.text_styles = [
            (Heading, FontId::proportional(20.0)),
            (Body, FontId::proportional(14.0)),
            (Button, FontId::proportional(14.0)),
            (Monospace, FontId::monospace(13.0)),
            (Small, FontId::proportional(11.5)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.spacing.interact_size.y = 24.0;

        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, CARD_STROKE);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.extreme_bg_color = INSET;
        v.faint_bg_color = Color32::from_rgb(0x1a, 0x1d, 0x23);
        v.override_text_color = None;
        v.weak_text_color = Some(MUTED);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, ACCENT);

        let radius = CornerRadius::same(6);
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, CARD_STROKE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        for (state, fill) in [
            (&mut w.inactive, Color32::from_rgb(0x26, 0x2a, 0x33)),
            (&mut w.hovered, Color32::from_rgb(0x2f, 0x34, 0x3f)),
            (&mut w.active, Color32::from_rgb(0x37, 0x3d, 0x4a)),
            (&mut w.open, Color32::from_rgb(0x2f, 0x34, 0x3f)),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.corner_radius = radius;
            state.bg_stroke = Stroke::NONE;
        }
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.hovered.expansion = 0.0;
        w.active.expansion = 0.0;
    });
}

/// A rounded panel on the page background.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_STROKE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
}

/// Small grey caption text, for labels over figures.
pub fn caption(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).small().color(MUTED)
}

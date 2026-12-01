//! Controls at the right end of a row (the top bar's recording controls,
//! the session page's Actions button) that move to a line of their own
//! when the row is too narrow for them.
//!
//! egui lays a right-to-left group out in whatever width is left, and when
//! there isn't enough it draws the group over what's already in the row
//! instead of wrapping: in a narrow window the recording controls covered
//! the Sessions and Settings tabs. Whether they fit can't be known before
//! they're drawn, so their width is remembered from the frame before.
//!
//! The width is measured in a `horizontal` layout, where labels don't
//! wrap, so it's the same wherever the controls were drawn and the choice
//! can't flip back and forth between frames.

pub struct Trailing {
    id: egui::Id,
    width: f32,
}

impl Trailing {
    pub fn new(ui: &egui::Ui, id_salt: &str) -> Self {
        // Not derived from `ui.id()`: a child Ui's id comes from its place
        // among its siblings, which can change between frames.
        let id = egui::Id::unique(("ghostperf-trailing", id_salt));
        Self {
            id,
            width: ui.data(|d| d.get_temp(id)).unwrap_or(0.0),
        }
    }

    /// Whether the controls fit in what's left of the current row, with
    /// the usual gap before them.
    pub fn fits(&self, ui: &egui::Ui) -> bool {
        ui.available_width() >= self.width + ui.spacing().item_spacing.x
    }

    /// Adds the controls at the right of the row's remaining space.
    pub fn show_right<R>(&self, ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            self.show(ui, add)
        })
        .inner
    }

    /// Adds the controls as a row of their own, from the left.
    pub fn show<R>(&self, ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        let shown = ui.horizontal(add);
        let width = shown.response.rect.width();
        ui.data_mut(|d| d.insert_temp(self.id, width));
        shown.inner
    }
}

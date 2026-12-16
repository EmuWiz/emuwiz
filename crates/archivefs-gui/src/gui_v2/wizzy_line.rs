//! Mr Wizzy as one compact line: his name, one plain sentence and, when there
//! is a next step, one button. For pages where the full Home strip would push
//! the real content out of view.
use crate::ui::{page_kit, theme::blue};
use eframe::egui::{self, RichText};

/// Draws the line; true when the button was clicked.
pub(super) fn wizzy_line(ui: &mut egui::Ui, words: &str, action: Option<&str>) -> bool {
    let mut clicked = false;
    egui::Frame::new()
        .fill(blue::CARD_SURFACE_TOP)
        .stroke(egui::Stroke::new(1.0_f32, blue::CYAN.gamma_multiply(0.6)))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Mr Wizzy")
                        .strong()
                        .color(blue::VIOLET)
                        .size(page_kit::SMALL),
                );
                ui.label(RichText::new(words).size(page_kit::BODY));
                if let Some(action) = action {
                    clicked = page_kit::primary_button(ui, action).clicked();
                }
            });
        });
    clicked
}

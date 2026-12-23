//! A press must hit what it was aimed at: a line that appears further up must
//! not push the button away from under the pointer.
//!
//! The part of the page under the pointer is remembered with its place on the
//! page, not in the window, so scrolling is never taken for a move. When it is
//! at another place in the next picture, the page scrolls by as much.
//!
//! A part that was pressed is held until the person aims anew. What became of
//! the press is read there, and it may be lower than before, so that the
//! pointer is on the next part by then; that one can even leave the list.

use super::egui;

/// One part of the page: its name and its distance from the top of the page.
type Held = (String, f32);

#[derive(Clone, Debug, Default)]
pub(crate) struct InPlace {
    /// Where the page begins; above the window once it is scrolled down.
    page_top: f32,
    before: Option<Held>,
    now: Option<Held>,
    /// `before` was pressed, and nobody has aimed anew since.
    keep: bool,
    /// The same of `now`.
    pressed: bool,
}

fn page_top_id() -> egui::Id {
    egui::Id::new("page-content-top")
}

/// Notes where the page begins. Called inside its scroll area, before anything
/// is drawn in it.
pub(crate) fn note_page_top(ui: &egui::Ui) {
    let top = (ui.ctx().cumulative_pass_nr(), ui.max_rect().top());
    ui.data_mut(|data| data.insert_temp(page_top_id(), top));
}

impl InPlace {
    /// Starts a picture. `jumps`: the page goes somewhere else on purpose.
    pub(super) fn begin(&mut self, ui: &egui::Ui, jumps: bool) {
        let noted: Option<(u64, f32)> = ui.data(|data| data.get_temp(page_top_id()));
        let known = noted.filter(|(pass, _)| *pass == ui.ctx().cumulative_pass_nr());
        self.page_top = known.map_or(ui.max_rect().top(), |(_, top)| top);
        self.before = self.now.take().filter(|_| !jumps);
        self.keep = std::mem::take(&mut self.pressed)
            && ui.input(|input| {
                input.pointer.delta() == egui::Vec2::ZERO
                    && !input.pointer.any_pressed()
                    && input.smooth_scroll_delta() == egui::Vec2::ZERO
                    && !input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Key { .. }))
            });
    }

    /// Draws one part. `pressed` says of its answer that it was used, also by
    /// the keyboard or a controller: then it is the one to hold.
    pub(super) fn part<R>(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        draw: impl FnOnce(&mut egui::Ui) -> R,
        pressed: impl FnOnce(&R) -> bool,
    ) -> R {
        let start = ui.cursor().min;
        let place = start.y - self.page_top;
        let held = self.before.take_if(|(held, _)| held == name);
        let still_held = self.keep && held.is_some();
        if let Some((_, before)) = held
            && (place - before).abs() > 0.5
        {
            ui.scroll_with_delta_animation(
                egui::vec2(0.0, before - place),
                egui::style::ScrollAnimation::none(),
            );
            ui.ctx().request_repaint();
        }
        let answer = draw(ui);
        let end = egui::pos2(ui.max_rect().right(), ui.cursor().min.y);
        let under_pointer = ui.rect_contains_pointer(egui::Rect::from_min_max(start, end));
        let pressed = pressed(&answer);
        if pressed || still_held {
            self.pressed = true;
            self.now = Some((name.to_string(), place));
        } else if under_pointer && self.now.is_none() {
            self.now = Some((name.to_string(), place));
        }
        answer
    }
}

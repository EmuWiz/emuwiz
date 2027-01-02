//! Keeps the History page still under the pointer.
//!
//! The page is made of many records, each read by its own worker, and a part
//! that arrives late pushes down everything below it. WIZZY saw the page move
//! by about 120 points between looking and pressing (2027-01-02), so that a
//! click beside "Undo" missed; it could as well have met another Undo. So
//! every part and every row leaves a mark, and when the row under the pointer
//! comes to another place on the page, the page scrolls by as much. This is
//! what the DAT page does with its parts (`in_place`), for a page whose parts
//! are drawn in many places. Places are on the page and not in the window, so
//! scrolling is never taken for a move.

use std::hash::Hash;

use eframe::egui;

use crate::dat_sources_page::in_place;

#[derive(Clone, Default)]
struct Marks {
    /// Where each part and row began in the last picture, and in this one.
    before: Vec<(egui::Id, f32)>,
    now: Vec<(egui::Id, f32)>,
    page_top_before: f32,
}

fn key() -> egui::Id {
    egui::Id::new("history-page-marks")
}

/// A part or a row begins here.
pub(super) fn mark(ui: &egui::Ui, what: impl Hash) {
    let top = in_place::page_top(ui).unwrap_or_default();
    let at = (egui::Id::new(what), ui.cursor().top() - top);
    ui.data_mut(|data| data.get_temp_mut_or_default::<Marks>(key()).now.push(at));
}

/// Called once, after the whole page was drawn and inside its scroll area.
pub(super) fn keep(ui: &egui::Ui) {
    let pointer = ui
        .input(|input| input.pointer.latest_pos())
        .filter(|at| ui.clip_rect().contains(*at));
    let page_top = in_place::page_top(ui);
    let moved = ui.data_mut(|data| {
        let marks = data.get_temp_mut_or_default::<Marks>(key());
        let moved = pointer
            .zip(page_top)
            .and_then(|(at, _)| moved_by(&marks.before, &marks.now, at.y - marks.page_top_before));
        marks.before = std::mem::take(&mut marks.now);
        marks.page_top_before = page_top.unwrap_or_default();
        moved
    });
    if pointer.is_some() {
        in_place::hold_length(ui, moved.unwrap_or_default());
    }
    if let Some(moved) = moved {
        ui.scroll_with_delta_animation(
            egui::vec2(0.0, -moved),
            egui::style::ScrollAnimation::none(),
        );
        ui.ctx().request_repaint();
    }
}

/// How far down the part at `pointer` went since the last picture; when it
/// is gone, the nearest one above it that is still there.
fn moved_by(before: &[(egui::Id, f32)], now: &[(egui::Id, f32)], pointer: f32) -> Option<f32> {
    let mut above: Vec<_> = before.iter().filter(|(_, at)| *at <= pointer).collect();
    above.sort_by(|a, b| b.1.total_cmp(&a.1));
    let moved = above.into_iter().find_map(|(id, was)| {
        let (_, is) = now.iter().find(|(other, _)| other == id)?;
        Some(is - was)
    })?;
    (moved.abs() >= 1.0).then_some(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page of a test: a part that grows, above ten rows with a button.
    struct Page {
        ctx: egui::Context,
        time: f64,
        above: f32,
        /// How far the person scrolls down in this picture.
        scroll: f32,
    }

    impl Page {
        /// One frame; where the fifth row is.
        fn frame(&mut self, events: Vec<egui::Event>) -> f32 {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (above, scroll) = (self.above, self.scroll);
            let mut fifth = 0.0;
            let _ = self.ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    in_place::note_page_top(ui);
                    mark(ui, "above");
                    ui.add_space(above);
                    for row in 0..40 {
                        mark(ui, ("row", row));
                        if row == 5 {
                            fifth = ui.cursor().top();
                        }
                        ui.label("a row");
                    }
                    if scroll != 0.0 {
                        ui.scroll_with_delta(egui::vec2(0.0, -scroll));
                    }
                    keep(ui);
                    in_place::keep_page_long(ui);
                });
            });
            fifth
        }
    }

    #[test]
    fn a_row_under_the_pointer_stays_when_a_part_above_arrives() {
        let mut page = Page {
            ctx: egui::Context::default(),
            time: 0.0,
            above: 0.0,
            scroll: 0.0,
        };
        let start = page.frame(Vec::new());
        let over = egui::Event::PointerMoved(egui::pos2(50.0, start + 4.0));
        page.frame(vec![over]);
        for _ in 0..20 {
            page.frame(Vec::new());
        }
        let rests = page.frame(Vec::new());
        page.above = 120.0;
        // Seen in the first picture; scrolled from the third on.
        page.frame(Vec::new());
        page.frame(Vec::new());
        for frame in 0..5 {
            let now = page.frame(Vec::new());
            assert!((now - rests).abs() < 1.0, "frame {frame}: {rests} to {now}");
        }
        // Gone again: still the same row under the pointer.
        page.above = 40.0;
        page.frame(Vec::new());
        page.frame(Vec::new());
        let now = page.frame(Vec::new());
        assert!((now - rests).abs() < 1.0, "{rests} to {now}");
        // What the person scrolls is left alone.
        page.scroll = 60.0;
        page.frame(Vec::new());
        page.scroll = 0.0;
        for _ in 0..30 {
            page.frame(Vec::new());
        }
        let now = page.frame(Vec::new());
        assert!((now - rests + 60.0).abs() < 2.0, "{rests} to {now}");
    }

    #[test]
    fn with_the_pointer_elsewhere_the_page_is_left_alone() {
        let mut page = Page {
            ctx: egui::Context::default(),
            time: 0.0,
            above: 0.0,
            scroll: 0.0,
        };
        page.frame(Vec::new());
        let start = page.frame(Vec::new());
        page.above = 120.0;
        for _ in 0..3 {
            page.frame(Vec::new());
        }
        let now = page.frame(Vec::new());
        assert!((now - start - 120.0).abs() < 1.0, "{start} to {now}");
    }

    #[test]
    fn a_row_that_is_gone_is_answered_by_the_one_above_it() {
        let id = |what: &str| egui::Id::new(what);
        let before = [(id("a"), 10.0), (id("b"), 40.0), (id("c"), 70.0)];
        let now = [(id("a"), 42.0), (id("c"), 72.0)];
        assert_eq!(moved_by(&before, &now, 50.0), Some(32.0));
        assert_eq!(moved_by(&before, &now, 75.0), Some(2.0));
        assert_eq!(moved_by(&before, &before, 50.0), None);
        assert_eq!(moved_by(&before, &now, 5.0), None);
    }
}

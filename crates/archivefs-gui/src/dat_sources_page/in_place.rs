//! A press must hit what it was aimed at: a line that appears further up must
//! not push the button away from under the pointer.
//!
//! The part of the page under the pointer is remembered with its place on the
//! page, not in the window, so scrolling is never taken for a move. When it is
//! at another place in the next picture, the page scrolls by as much. Someone
//! using the keyboard or a controller aims with the marked button, not with a
//! pointer that lies somewhere: then the part with that button is held.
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
    /// Why that part is held; a stronger reason replaces it.
    aim: Aim,
    /// The marked button moved after the pointer did.
    by_keys: bool,
    marked: Option<egui::Id>,
    /// How much further down than before the held part is in this picture.
    moved_down: f32,
    window_height: f32,
    /// The window became higher or lower in this picture.
    resized: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Aim {
    #[default]
    Pointer,
    Marked,
    Pressed,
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

/// Where the page begins in this picture, as far as it was noted.
pub(crate) fn page_top(ui: &egui::Ui) -> Option<f32> {
    let noted: Option<(u64, f32)> = ui.data(|data| data.get_temp(page_top_id()));
    noted
        .filter(|(pass, _)| *pass == ui.ctx().cumulative_pass_nr())
        .map(|(_, top)| top)
}

/// A part of the page is held: see [`keep_page_long`]. `moved_down`: how much
/// further down it is in this picture.
pub(crate) fn hold_length(ui: &egui::Ui, moved_down: f32) {
    let room = (ui.ctx().cumulative_pass_nr(), moved_down.max(0.0));
    ui.data_mut(|data| data.insert_temp(room_id(), room));
}

fn room_id() -> egui::Id {
    egui::Id::new("page-content-room")
}

/// Ends the page. When it became shorter while a part of it is held, it could
/// not be scrolled as far as before and the part would come down: then the page
/// stays as long as the window needs.
pub(crate) fn keep_page_long(ui: &mut egui::Ui) {
    let pass = ui.ctx().cumulative_pass_nr();
    let noted: Option<(u64, f32)> = ui.data(|data| data.get_temp(room_id()));
    let Some((_, room)) = noted.filter(|(noted, _)| *noted == pass) else {
        return;
    };
    // What is drawn may go a little beyond the window. Counted with that, the
    // page would grow in every picture and scroll on without end.
    let window = ui.clip_rect().shrink(ui.visuals().clip_rect_margin);
    if ui.max_rect().top() < window.top() {
        ui.expand_to_include_y(window.bottom() + room);
    }
}

impl InPlace {
    /// Starts a picture. `jumps`: the page goes somewhere else on purpose.
    /// Nothing is held in a window of another height either: the page would
    /// stay scrolled, and hide its beginning, when all of it has room.
    pub(super) fn begin(&mut self, ui: &egui::Ui, jumps: bool) {
        let height = ui.ctx().content_rect().height();
        let before = std::mem::replace(&mut self.window_height, height);
        self.resized = before > 0.0 && (before - height).abs() > 0.5;
        let jumps = jumps || self.resized;
        self.page_top = page_top(ui).unwrap_or(ui.max_rect().top());
        self.before = self.now.take().filter(|_| !jumps);
        self.keep = std::mem::take(&mut self.aim) == Aim::Pressed
            && !self.resized
            && ui.input(|input| {
                input.pointer.delta() == egui::Vec2::ZERO
                    && !input.pointer.any_pressed()
                    && input.smooth_scroll_delta() == egui::Vec2::ZERO
                    && !input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Key { .. }))
            });
        let marked = ui.memory(|memory| memory.focused());
        let pointed =
            ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_pressed());
        if pointed || marked.is_none() {
            self.by_keys = false;
        } else if marked != self.marked {
            self.by_keys = true;
        }
        self.marked = marked;
        self.moved_down = 0.0;
    }

    /// Ends a picture, once all parts are drawn; see [`keep_page_long`].
    pub(super) fn end(&self, ui: &egui::Ui) {
        if self.now.is_some() && !self.resized {
            hold_length(ui, self.moved_down);
        }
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
            self.moved_down = (place - before).max(0.0);
            // In this picture it is still where it went, perhaps with nothing
            // under the pointer; it is held all the same.
            self.now = Some((name.to_string(), place));
            self.aim = if still_held {
                Aim::Pressed
            } else if self.by_keys {
                Aim::Marked
            } else {
                Aim::Pointer
            };
        }
        let answer = draw(ui);
        let end = egui::pos2(ui.max_rect().right(), ui.cursor().min.y);
        let part = egui::Rect::from_min_max(start, end);
        // Whatever was pressed in it, also what only opens or folds: else the
        // part that comes under the pointer next would be held instead, and
        // would push what was opened out of the window. Not the release: the
        // page may have moved since, and the pointer be on another part.
        let touched =
            ui.input(|input| input.pointer.any_pressed()) && ui.rect_contains_pointer(part);
        let aim = if pressed(&answer) || touched || still_held {
            Some(Aim::Pressed)
        } else if self.by_keys && self.has_marked(ui, part) {
            Some(Aim::Marked)
        } else {
            ui.rect_contains_pointer(part).then_some(Aim::Pointer)
        };
        if let Some(aim) = aim
            && (self.now.is_none() || aim > self.aim || aim == Aim::Pressed)
        {
            self.now = Some((name.to_string(), place));
            self.aim = aim;
        }
        answer
    }

    /// Whether the marked button is in `part`, also outside the window.
    fn has_marked(&self, ui: &egui::Ui, part: egui::Rect) -> bool {
        self.marked
            .and_then(|id| ui.ctx().read_response(id))
            .is_some_and(|button| part.contains(button.rect.center()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2, RawInput, Rect, vec2};

    const ROW: f32 = 40.0;

    /// A window on a page of 40 rows with one button each, below lines that
    /// come and go.
    struct Page {
        context: egui::Context,
        held: InPlace,
        time: f64,
        rows: Vec<Rect>,
        count: usize,
        window: f32,
    }

    impl Page {
        fn new() -> Self {
            Self {
                context: egui::Context::default(),
                held: InPlace::default(),
                time: 0.0,
                rows: Vec::new(),
                count: 40,
                window: 300.0,
            }
        }

        fn draw(&mut self, above: f32, events: Vec<Event>) {
            self.time += 0.1;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, self.window))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (held, rows, count) = (&mut self.held, &mut self.rows, &self.count);
            rows.clear();
            let _ = self.context.run(input, |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    // As the page's own, see `show_page_scroll`.
                    let area = egui::ScrollArea::vertical().animated(false);
                    area.show(ui, |ui| {
                        rows.clear();
                        note_page_top(ui);
                        ui.set_min_width(300.0);
                        held.begin(ui, false);
                        ui.allocate_space(vec2(300.0, above));
                        for row in 0..*count {
                            let draw = |ui: &mut egui::Ui| {
                                ui.add_sized([300.0, ROW], egui::Button::new(row.to_string()))
                            };
                            let button = held.part(ui, &row.to_string(), draw, |b| b.clicked());
                            rows.push(button.rect);
                        }
                        held.end(ui);
                        keep_page_long(ui);
                    });
                });
            });
        }

        /// Draws until nothing moves any more.
        fn settle(&mut self, above: f32) {
            for _ in 0..3 {
                self.draw(above, Vec::new());
            }
        }

        fn row_at(&self, y: f32) -> usize {
            self.rows
                .iter()
                .position(|row| row.y_range().contains(y))
                .unwrap()
        }

        fn scroll_down(&mut self, by: f32, pointer: Pos2) {
            let wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -by),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            };
            self.draw(0.0, vec![Event::PointerMoved(pointer), wheel]);
            for _ in 0..20 {
                self.draw(0.0, Vec::new());
            }
        }
    }

    #[test]
    fn a_row_stays_under_the_pointer_while_lines_above_come_and_go() {
        let pointer = Pos2::new(100.0, 150.0);
        // In the middle of the page, and at its very end.
        for down in [400.0, 100_000.0] {
            let mut page = Page::new();
            page.settle(0.0);
            page.scroll_down(down, pointer);
            let aimed = page.row_at(pointer.y);
            assert!(aimed > 5, "the page is scrolled");
            let at = page.rows[aimed].top();
            for above in [60.0, 0.0, 200.0, 20.0, 0.0, 90.0, 0.0] {
                page.settle(above);
                assert_eq!(page.row_at(pointer.y), aimed, "{down} {above}");
                assert!((page.rows[aimed].top() - at).abs() < 1.0, "{down} {above}");
            }
        }
    }

    /// The rows below it are gone, so the page is too short to stay scrolled as
    /// far as it was.
    #[test]
    fn a_row_stays_under_the_pointer_when_the_page_becomes_shorter() {
        let pointer = Pos2::new(100.0, 50.0);
        let mut page = Page::new();
        page.settle(0.0);
        page.scroll_down(800.0, pointer);
        let aimed = page.row_at(pointer.y);
        let at = page.rows[aimed].top();
        page.count = aimed + 1;
        for above in [0.0, 60.0, 0.0] {
            page.settle(above);
            assert!((page.rows[aimed].top() - at).abs() < 1.0, "{above}");
        }
        // Not held any more, the page ends where its content does.
        page.draw(0.0, vec![Event::PointerMoved(Pos2::new(100.0, 250.0))]);
        page.settle(0.0);
        assert!((page.rows[aimed].bottom() - 300.0).abs() < 12.0);
    }

    /// Also when a row was pressed: with room for the whole page, its beginning
    /// is not hidden above the window.
    #[test]
    fn a_window_with_room_for_the_whole_page_shows_its_beginning() {
        let pointer = Pos2::new(100.0, 150.0);
        let mut page = Page::new();
        page.settle(0.0);
        let top = page.rows[0].top();
        page.scroll_down(400.0, pointer);
        let button = |pressed| Event::PointerButton {
            pos: pointer,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        page.draw(0.0, vec![button(true)]);
        page.draw(0.0, vec![button(false)]);
        page.settle(0.0);
        assert!(page.rows[0].top() < top - 300.0, "scrolled down");
        page.window = 3000.0;
        page.settle(0.0);
        assert!((page.rows[0].top() - top).abs() < 1.0);
    }

    /// Pressed, the row goes further down than the page is long and leaves the
    /// pointer: the page follows it all the same.
    #[test]
    fn a_pressed_row_that_comes_back_further_down_is_followed() {
        let pointer = Pos2::new(100.0, 150.0);
        let mut page = Page::new();
        page.settle(0.0);
        page.scroll_down(100_000.0, pointer);
        let aimed = page.row_at(pointer.y);
        let at = page.rows[aimed].top();
        page.count = aimed + 1;
        page.settle(0.0);
        let button = |pressed| Event::PointerButton {
            pos: pointer,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        page.draw(0.0, vec![button(true)]);
        page.draw(0.0, vec![button(false)]);
        page.settle(240.0);
        assert!((page.rows[aimed].top() - at).abs() < 1.0);
    }

    /// The wheel goes to the end of the page and no further, also with a row
    /// under the pointer.
    #[test]
    fn the_wheel_ends_where_the_page_does() {
        let pointer = Pos2::new(100.0, 150.0);
        let mut page = Page::new();
        page.settle(0.0);
        let mut ends = Vec::new();
        for _ in 0..3 {
            page.scroll_down(100_000.0, pointer);
            ends.push(page.rows.last().unwrap().bottom());
        }
        assert!(ends.iter().all(|end| (end - 292.0).abs() < 1.0), "{ends:?}");
    }

    #[test]
    fn with_keys_or_a_controller_the_marked_row_stays_not_the_one_under_the_pointer() {
        let pointer = Pos2::new(100.0, 40.0);
        let mut page = Page::new();
        page.settle(0.0);
        page.scroll_down(400.0, pointer);
        let marked = page.row_at(200.0);
        let tab = |pressed| Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..=marked {
            page.draw(0.0, vec![tab(true), tab(false)]);
        }
        // The page rolls to the marked button first.
        for _ in 0..20 {
            page.draw(0.0, Vec::new());
        }
        let on = |page: &Page| {
            let id = page.context.memory(|memory| memory.focused()).unwrap();
            let y = page.context.read_response(id).unwrap().rect.center().y;
            page.row_at(y)
        };
        let marked = on(&page);
        let at = page.rows[marked].top();
        for above in [60.0, 0.0, 200.0, 0.0] {
            page.settle(above);
            assert_eq!(on(&page), marked);
            assert!((page.rows[marked].top() - at).abs() < 1.0, "{above}");
        }
        // The pointer is used again: from now on it decides.
        let moved = pointer + vec2(5.0, 0.0);
        page.draw(0.0, vec![Event::PointerMoved(moved)]);
        assert!(!page.held.by_keys);
    }
}

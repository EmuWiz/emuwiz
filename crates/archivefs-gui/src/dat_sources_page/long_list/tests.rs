use super::*;

#[derive(Default)]
struct Shown {
    drawn: Vec<usize>,
    /// The row whose button has the focus.
    focus: Option<usize>,
    length: f32,
}

struct Window {
    context: egui::Context,
    width: f32,
    rows: usize,
    offset: f32,
    label: &'static str,
    /// What a search leaves of the rows.
    found: fn(usize) -> bool,
    /// A row that is opened and higher than the window.
    opened: Option<usize>,
    /// Another button follows the list; with the focus it counts as `rows`.
    below: bool,
}

impl Window {
    fn new(rows: usize) -> Self {
        Self {
            context: egui::Context::default(),
            width: 600.0,
            rows,
            offset: 0.0,
            label: "row",
            found: |_| true,
            opened: None,
            below: false,
        }
    }

    fn draw(&self, events: Vec<egui::Event>, mut add: impl FnMut(&mut egui::Ui, usize)) -> Shown {
        let mut shown = Shown::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(self.width, 400.0),
            )),
            events,
            ..Default::default()
        };
        let _ = self.context.run(input, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                shown = Shown::default();
                let area = egui::ScrollArea::vertical()
                    .vertical_scroll_offset(self.offset)
                    .show(ui, |ui| {
                        let rows: Vec<_> =
                            (0..self.rows).filter(|row| (self.found)(*row)).collect();
                        for &number in &rows {
                            row(ui, rows.len(), number, |ui| {
                                shown.drawn.push(number);
                                if ui.button("Open").has_focus() {
                                    shown.focus = Some(number);
                                }
                                ui.label(self.label);
                                if self.opened == Some(number) {
                                    ui.add_space(900.0);
                                }
                                add(ui, number);
                            });
                        }
                        if self.below && ui.button("Below").has_focus() {
                            shown.focus = Some(self.rows);
                        }
                    });
                shown.length = area.content_size.y;
            });
        });
        shown
    }

    fn frame(&self) -> Shown {
        self.draw(Vec::new(), |_, _| {})
    }

    fn press(key: egui::Key, shift: bool, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: if shift {
                egui::Modifiers::SHIFT
            } else {
                egui::Modifiers::NONE
            },
        }
    }

    /// The row with the focus after the key was pressed.
    fn tab(&self, shift: bool) -> Option<usize> {
        let tab = |pressed| Self::press(egui::Key::Tab, shift, pressed);
        self.draw(vec![tab(true)], |_, _| {});
        self.draw(vec![tab(false)], |_, _| {}).focus
    }

    /// The same when it is pressed again in every picture, as a held key or a
    /// controller does when the pictures are slow.
    fn held(&self, key: egui::Key, shift: bool, times: usize) -> Option<usize> {
        for _ in 0..times {
            self.draw(vec![Self::press(key, shift, true)], |_, _| {});
        }
        self.frame();
        self.frame().focus
    }
}

#[test]
fn only_rows_in_view_are_drawn_and_the_length_stays_right() {
    let mut window = Window::new(3000);
    window.frame();
    let top = window.frame();
    assert!(top.drawn.len() < 60, "{} rows drawn", top.drawn.len());
    assert!(top.drawn.contains(&0));
    window.offset = top.length / 2.0;
    let middle = window.frame();
    assert!(
        middle.drawn.len() < 60 && middle.drawn.contains(&1500),
        "{:?}",
        middle.drawn
    );
    assert_eq!(top.length, middle.length);
    window.offset = top.length;
    assert!(window.frame().drawn.contains(&2999));
}

#[test]
fn the_keyboard_goes_on_past_the_edge_of_the_view_both_ways() {
    let window = Window::new(3000);
    window.frame();
    let in_view = window.frame().drawn.len();
    let far = in_view + 30;
    for number in 0..far {
        assert_eq!(window.tab(false), Some(number));
    }
    for number in (0..far - 1).rev() {
        assert_eq!(window.tab(true), Some(number));
    }

    // And upwards out of a view in the middle of the list.
    let mut window = Window::new(3000);
    window.frame();
    let length = window.frame().length;
    for _ in 0..40 {
        window.tab(false);
    }
    window.offset = length / 2.0;
    assert_eq!(window.tab(true), Some(38));
}

#[test]
fn a_held_key_goes_row_by_row_out_of_view() {
    use egui::Key::{ArrowDown, ArrowUp, Tab};
    let mut window = Window::new(3000);
    window.frame();
    let length = window.frame().length;
    for _ in 0..41 {
        window.tab(false);
    }
    window.offset = length / 2.0;
    assert_eq!(window.frame().focus, Some(40));
    assert_eq!(window.held(Tab, true, 5), Some(35));
    assert_eq!(window.held(ArrowUp, false, 5), Some(30));
    assert_eq!(window.held(Tab, false, 5), Some(35));
    assert_eq!(window.held(ArrowDown, false, 5), Some(40));
}

#[test]
fn the_keyboard_comes_back_into_the_list_from_below() {
    let mut window = Window::new(3000);
    window.below = true;
    window.frame();
    window.frame();
    // Nothing has the focus: backwards begins at the end of the page.
    assert_eq!(window.tab(true), Some(3000));
    assert_eq!(window.tab(true), Some(2999));
    assert_eq!(window.tab(true), Some(2998));
    assert_eq!(window.tab(false), Some(2999));
    assert_eq!(window.tab(false), Some(3000));
    assert_eq!(window.held(egui::Key::Tab, true, 4), Some(2996));
}

#[test]
fn the_keyboard_goes_on_after_an_opened_row_higher_than_the_window() {
    let mut window = Window::new(3000);
    window.opened = Some(10);
    window.frame();
    window.frame();
    for number in 0..=12 {
        assert_eq!(window.tab(false), Some(number));
    }
    for number in (8..12).rev() {
        assert_eq!(window.tab(true), Some(number));
    }
}

#[test]
fn a_search_keeps_the_focus_on_a_row_it_leaves_and_starts_anew_otherwise() {
    let mut window = Window::new(3000);
    window.frame();
    let length = window.frame().length;
    for _ in 0..41 {
        window.tab(false);
    }
    window.offset = length / 4.0;
    window.found = |row| row % 2 == 0;
    window.frame();
    assert_eq!(window.frame().focus, Some(40));
    assert_eq!(window.tab(false), Some(42));
    assert_eq!(window.tab(true), Some(40));
    assert_eq!(window.tab(true), Some(38));

    // The search takes the row away, so nothing has the focus.
    window.found = |row| row % 2 == 1;
    window.frame();
    assert_eq!(window.frame().focus, None);
    assert_eq!(window.tab(false), Some(1));
}

#[test]
fn what_has_the_focus_keeps_it_when_it_is_scrolled_away() {
    let mut window = Window::new(3000);
    window.frame();
    let length = window.frame().length;
    for _ in 0..6 {
        window.tab(false);
    }
    for part in [10.0, 4.0, 2.0, 1.0] {
        window.offset = length / part;
        for _ in 0..3 {
            assert_eq!(window.frame().focus, Some(5));
        }
    }
}

#[test]
fn an_opened_row_stays_open_when_a_search_makes_the_list_short() {
    let mut window = Window::new(LONG + 10);
    let open = |window: &Window, click: bool| {
        let mut open = false;
        window.draw(Vec::new(), |ui, number| {
            let shown = egui::CollapsingHeader::new("Details")
                .open((click && number == 3).then_some(true))
                .show(ui, |ui| ui.label("inside"));
            if number == 3 {
                open = shown.openness > 0.0;
            }
        });
        open
    };
    assert!(!open(&window, false));
    open(&window, true);
    assert!(open(&window, false));
    window.rows = LONG - 10;
    assert!(open(&window, false), "the list became short");
    window.rows = LONG + 10;
    assert!(open(&window, false), "and long again");
}

#[test]
fn rows_out_of_view_follow_the_width_and_the_size_of_the_text() {
    let long_text = "A catalogue with a name that needs more than one line in a narrow window";
    let settled = |window: &Window| {
        for _ in 0..4 {
            window.frame();
        }
        window.frame().length
    };
    let mut window = Window::new(500);
    window.label = long_text;
    let wide = settled(&window);
    window.width = 180.0;
    let narrow = settled(&window);
    assert!(narrow > wide * 1.2, "{wide} then {narrow}");
    let mut fresh = Window::new(500);
    fresh.label = long_text;
    fresh.width = 180.0;
    assert!((narrow - settled(&fresh)).abs() < 1.0);

    window.context.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size *= 2.0;
        }
    });
    assert!(settled(&window) > narrow * 1.5);
}

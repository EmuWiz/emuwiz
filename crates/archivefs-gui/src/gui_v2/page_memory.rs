//! Remembers where the person was on each page, so going Back, or opening the
//! page again from the sidebar, returns to the same place. A page opened from
//! a link, a card or a button on another page starts at its top.
//!
//! The search text, system and other filters already live in the app and
//! survive navigation; the Library shelf keeps its own scroller. What was lost
//! was the position of the shared page scroller, which every navigation reset
//! to the top. This keeps one remembered offset per page, held in egui's own
//! memory so no page needs a new field.
use super::routes::{Route, Section};
use eframe::egui;
use std::collections::HashMap;

/// Pages remembered at once; the oldest is forgotten first.
const MAX_REMEMBERED: usize = 64;

#[derive(Clone, Default)]
struct PageMemory {
    /// The page shown last frame and the scroller it used.
    last: Option<(String, Section)>,
    offsets: HashMap<String, f32>,
    order: Vec<String>,
}

impl PageMemory {
    fn remember(&mut self, key: String, offset: f32) {
        if offset <= 0.5 {
            // The top is the default; nothing to keep.
            self.offsets.remove(&key);
            self.order.retain(|k| *k != key);
            return;
        }
        if self.offsets.insert(key.clone(), offset).is_none() {
            self.order.push(key);
            if self.order.len() > MAX_REMEMBERED {
                let oldest = self.order.remove(0);
                self.offsets.remove(&oldest);
            }
        }
    }
}

fn memory_id() -> egui::Id {
    egui::Id::new("v2_page_memory")
}

fn scroller_id(ui: &egui::Ui, section: Section) -> egui::Id {
    ui.make_persistent_id(egui::Id::new(super::simple_shell::page_scroll_salt(
        section,
    )))
}

/// Call once a frame, before the page scroller is drawn. When the page has
/// changed, saves the position of the page just left and puts the new page's
/// scroller back where it was last time when `by_back` (the person pressed
/// Back or chose the page in the sidebar), and at its top otherwise. `to_top` forces the top, for a view change
/// inside one page.
pub(super) fn apply(ui: &egui::Ui, route: &Route, to_top: bool, by_back: bool) {
    let key = format!("{route:?}");
    let section = route.section();
    let ctx = ui.ctx().clone();
    let mut memory: PageMemory = ctx.data_mut(|d| d.get_temp(memory_id()).unwrap_or_default());
    let changed = memory.last.as_ref().is_none_or(|(last, _)| *last != key);
    if changed {
        if let Some((left, left_section)) = memory.last.clone() {
            let id = scroller_id(ui, left_section);
            let offset = egui::scroll_area::State::load(&ctx, id).map_or(0.0, |s| s.offset.y);
            memory.remember(left, offset);
        }
        let target = if by_back {
            memory.offsets.get(&key).copied().unwrap_or(0.0)
        } else {
            memory.offsets.remove(&key);
            memory.order.retain(|k| *k != key);
            0.0
        };
        set_offset(ui, section, target);
        memory.last = Some((key, section));
    } else if to_top {
        set_offset(ui, section, 0.0);
        memory.offsets.remove(&key);
    }
    ctx.data_mut(|d| d.insert_temp(memory_id(), memory));
}

fn set_offset(ui: &egui::Ui, section: Section, offset: f32) {
    let id = scroller_id(ui, section);
    if let Some(mut state) = egui::scroll_area::State::load(ui.ctx(), id) {
        state.offset = egui::vec2(state.offset.x, offset);
        state.store(ui.ctx(), id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_left_and_revisited_is_remembered_and_the_top_is_not_stored() {
        let mut memory = PageMemory::default();
        memory.remember("Library".into(), 420.0);
        assert_eq!(memory.offsets.get("Library"), Some(&420.0));
        memory.remember("Library".into(), 0.0);
        assert!(memory.offsets.is_empty() && memory.order.is_empty());
    }

    #[test]
    fn the_oldest_page_is_forgotten_past_the_limit() {
        let mut memory = PageMemory::default();
        for i in 0..=MAX_REMEMBERED {
            memory.remember(format!("page{i}"), 10.0 + i as f32);
        }
        assert_eq!(memory.offsets.len(), MAX_REMEMBERED);
        assert!(!memory.offsets.contains_key("page0"));
    }

    #[test]
    fn scroll_position_returns_after_leaving_and_coming_back() {
        let ctx = egui::Context::default();
        let a = Route::Section(Section::Storage);
        let b = Route::Section(Section::Check);
        let frame = |route: &Route, scroll_to: Option<f32>, by_back: bool| {
            let mut offset = 0.0;
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    apply(ui, route, false, by_back);
                    let mut area = egui::ScrollArea::vertical()
                        .id_salt(super::super::simple_shell::page_scroll_salt(
                            route.section(),
                        ))
                        .max_height(100.0);
                    if let Some(target) = scroll_to {
                        area = area.vertical_scroll_offset(target);
                    }
                    let out = area.show(ui, |ui| ui.allocate_space(egui::vec2(10.0, 2000.0)));
                    offset = out.state.offset.y;
                });
            });
            offset
        };
        frame(&a, None, false);
        assert_eq!(frame(&a, Some(300.0), false), 300.0);
        frame(&a, None, false);
        assert_eq!(frame(&b, None, false), 0.0, "a new page starts at the top");
        frame(&b, None, false);
        assert_eq!(
            frame(&a, None, true),
            300.0,
            "Back returns to where the page was"
        );
        frame(&a, None, true);
        assert_eq!(frame(&b, None, false), 0.0);
        frame(&b, None, false);
        assert_eq!(
            frame(&a, None, false),
            0.0,
            "a page opened from another page starts at its top"
        );
        // The sidebar behaves like Back: it returns to where the page was left.
        frame(&a, Some(250.0), false);
        frame(&b, None, false);
        assert_eq!(
            frame(&a, None, true),
            250.0,
            "choosing the page in the sidebar returns to where it was"
        );
    }
}

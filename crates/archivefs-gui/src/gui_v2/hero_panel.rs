//! One tall hero for a page, as in the design: the page's own picture on the
//! right, and inside it the title, a one-line subtitle and the page's
//! counters. Pages share this shape (Save Centre, Memory Cards, Museum).
//!
//! The picture is one bundled file per page, decoded once on a worker thread
//! by `front::bundled_art`; until it is ready the plain panel shows. The left
//! ~45% of a picture is kept quiet so the words stay readable.

use eframe::egui::{self, Color32, RichText, Sense, Stroke, vec2};

use super::{
    home_blue::front,
    nav_groups::{NavIcon, paint_icon},
};
use crate::ui::{components::blue_compact, page_kit as kit, theme::blue};

/// The hero's height at a normal window and in a short one.
pub(super) const HEIGHT: f32 = 190.0;
pub(super) const COMPACT_HEIGHT: f32 = 150.0;

/// The tall hero. `stats` draws the counters in a wrapping row under the
/// subtitle (use [`stat_pill`] and `kit::status_chip`).
pub(super) fn hero_panel(
    ui: &mut egui::Ui,
    art_name: &'static str,
    art_bytes: &'static [u8],
    icon: NavIcon,
    title: &str,
    subtitle: &str,
    stats: impl FnOnce(&mut egui::Ui),
) {
    let compact = blue_compact(ui);
    let height = if compact { COMPACT_HEIGHT } else { HEIGHT };
    // As wide as the page's cards, so the right edges line up.
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let art = front::bundled_art(ui.ctx(), art_name, art_bytes);
    front::paint_hero(ui.painter(), rect, art.as_ref());
    let margin = if compact { 16.0 } else { 30.0 };
    let size = if compact { 26.0 } else { 38.0 };
    let top = rect.top() + if compact { 10.0 } else { 18.0 };
    let mut words = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(margin, 0.0)).with_min_y(top))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    words.set_max_width((rect.width() * 0.62).max(260.0));
    words.horizontal(|ui| {
        let (slot, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        paint_icon(ui.painter(), icon, slot, blue::VIOLET);
        ui.add_space(4.0);
        ui.label(
            RichText::new(title)
                .size(size)
                .strong()
                .color(Color32::WHITE),
        );
    });
    // The sentence wraps within the words' width: a long one is shown whole
    // on a second line, never cut off with an ellipsis.
    words.add(
        egui::Label::new(
            RichText::new(subtitle)
                .size(kit::BODY)
                .color(blue::PRIMARY_TEXT),
        )
        .wrap(),
    );
    words.add_space(if compact { 6.0 } else { 12.0 });
    words.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 6.0);
        stats(ui);
    });
    ui.add_space(14.0);
}

/// The pages that take their picture from `scripts/art/hero_pages.py`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageHero {
    Museum,
    Emulators,
}

const MUSEUM_ART: &[u8] = include_bytes!("../../assets/hero_page_museum.jpg");
const EMULATORS_ART: &[u8] = include_bytes!("../../assets/hero_page_emulators.jpg");

/// The hero of a page that has no counters: the picture, the title and one
/// line. The picture loads off the window thread and the height is fixed, so
/// nothing moves when it arrives. A figure, if a page wants one, stays in the
/// page's own sentences.
pub(crate) fn page_hero(ui: &mut egui::Ui, which: PageHero, title: &str, subtitle: &str) {
    let (name, bytes, icon) = match which {
        PageHero::Museum => ("museum-hero", MUSEUM_ART, NavIcon::Picture),
        PageHero::Emulators => ("emulators-hero", EMULATORS_ART, NavIcon::Controller),
    };
    hero_panel(ui, name, bytes, icon, title, subtitle, |_| {});
}

/// A counter inside a hero: the number large in the accent colour, its name
/// beside it, on a dark pill so it reads over any picture.
pub(super) fn stat_pill(ui: &mut egui::Ui, count: &str, what: &str, accent: Color32) {
    egui::Frame::new()
        .fill(Color32::from_black_alpha(150))
        .stroke(Stroke::new(1.0_f32, accent.gamma_multiply(0.75)))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            // The number over its name, as in the design.
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(count).size(22.0).strong().color(accent));
                ui.label(RichText::new(what).size(14.0).color(blue::PRIMARY_TEXT));
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hero takes the same height whether the picture is ready or not,
    /// and its stats slot is drawn.
    #[test]
    fn the_hero_has_a_fixed_height_and_draws_its_counters() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1280.0, 720.0),
            )),
            ..Default::default()
        };
        let mut drawn = false;
        let mut used = 0.0;
        for _ in 0..2 {
            let _ = ctx.run(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().top();
                    hero_panel(
                        ui,
                        "hero-test",
                        &[],
                        NavIcon::Card,
                        "Title",
                        "Subtitle",
                        |ui| {
                            stat_pill(ui, "2", "game saves", blue::CYAN);
                            drawn = true;
                        },
                    );
                    used = ui.cursor().top() - before;
                });
            });
        }
        assert!(drawn, "the stats slot is called");
        assert!(used >= HEIGHT.min(COMPACT_HEIGHT));
    }

    /// No picture bytes: the drawn scene is used.
    const NO_ART: &[u8] = &[];

    /// A long hero line wraps onto a second line inside the fixed height; it
    /// is never cut off with "…" (the owner's "truncated information").
    #[test]
    fn a_long_hero_line_wraps_instead_of_ending_in_dots() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(700.0, 720.0),
            )),
            ..Default::default()
        };
        let line = "Your game saves, memory cards and save states in one place. Inspection never changes them.";
        let mut used = [0.0_f32; 2];
        let mut text = String::new();
        for (round, slot) in used.iter_mut().enumerate() {
            let full = ctx.run(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().top();
                    let subtitle = if round == 0 { "Short." } else { line };
                    hero_panel(
                        ui,
                        "hero-test",
                        NO_ART,
                        NavIcon::Card,
                        "Title",
                        subtitle,
                        |ui| {
                            stat_pill(ui, "2", "game saves", blue::CYAN);
                        },
                    );
                    *slot = ui.cursor().top() - before;
                });
            });
            text.clear();
            for clipped in &full.shapes {
                if let egui::Shape::Text(shape) = &clipped.shape {
                    text.push_str(&shape.galley.text());
                    text.push('\n');
                }
            }
        }
        assert!(!text.contains('…'), "the line was cut off: {text}");
        assert!(text.contains("Inspection never changes them."));
        assert_eq!(used[0], used[1], "a longer line does not change the height");
    }

    /// A page hero keeps its title as real text (not part of the picture) and
    /// takes the same height with or without the picture.
    #[test]
    fn a_page_hero_keeps_its_title_as_text_at_a_fixed_height() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1280.0, 720.0),
            )),
            ..Default::default()
        };
        let mut used = [0.0_f32; 2];
        let mut texts = String::new();
        for slot in &mut used {
            texts.clear();
            let output = ctx.run(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().top();
                    page_hero(ui, PageHero::Emulators, "Emulators", "Check them.");
                    *slot = ui.cursor().top() - before;
                });
            });
            for clipped in &output.shapes {
                if let egui::epaint::Shape::Text(text) = &clipped.shape {
                    texts.push_str(&text.galley.job.text);
                    texts.push('\n');
                }
            }
        }
        assert!(texts.contains("Emulators") && texts.contains("Check them."));
        // The first pass starts the picture loading; the second may have it.
        // Nothing may move between them.
        assert_eq!(used[0], used[1], "the hero must not change height");
        assert!(used[1] >= HEIGHT.min(COMPACT_HEIGHT));
    }

    /// The Save Centre's sentence is long: at 1280 it is shown whole (wrapped),
    /// never cut off with an ellipsis, and the hero keeps its height.
    #[test]
    fn a_long_subtitle_wraps_instead_of_being_cut_off() {
        let sentence = "Your game saves, memory cards and save states in one place. Inspection never changes them.";
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1008.0, 720.0),
            )),
            ..Default::default()
        };
        let mut elided = None;
        let mut used = 0.0;
        for _ in 0..2 {
            let output = ctx.run(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().top();
                    hero_panel(
                        ui,
                        "hero-wrap",
                        &[],
                        NavIcon::Card,
                        "Title",
                        sentence,
                        |_| {},
                    );
                    used = ui.cursor().top() - before;
                });
            });
            for clipped in &output.shapes {
                if let egui::epaint::Shape::Text(text) = &clipped.shape
                    && text.galley.job.text == sentence
                {
                    elided = Some(text.galley.elided);
                }
            }
        }
        assert_eq!(elided, Some(false), "the sentence must not be elided");
        assert!(used >= HEIGHT.min(COMPACT_HEIGHT));
    }
}

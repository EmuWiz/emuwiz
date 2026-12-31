//! The look of Blue Game Details: the game's own artwork behind its cover and
//! title, its play history in one line, and its tools as lit tiles.
//!
//! Display only. Pictures come from the shared artwork cache; the backdrop
//! asks for nothing the page does not already show.

use std::time::{SystemTime, UNIX_EPOCH};

use archivefs_core::patch_manager::KnownFit;
use archivefs_core::save_continuity::ran_with::Standing;
use eframe::egui::{self, Rect, RichText, Sense, Stroke, vec2};

use crate::gui_v2::{
    App,
    artwork::Picture,
    home_blue::front,
    library::Game,
    media_sources::Kind,
    nav_groups::{NavIcon, paint_icon},
    routes::{Route, ToolPage},
    shortcuts,
};
use crate::ui::{
    neon, page_kit,
    theme::{self, blue},
};

/// How many exhibits the Museum tile names.
const MUSEUM_NAMES: usize = 3;

/// The person said so; EmuWiz never does.
const CONFIRMED: &str = "You confirmed it works";
/// Only where a change of the version, core or emulator was seen.
const CONFIRMED_BEFORE: &str = "Previously confirmed working";
const CONFIRMED_UNCHECKED: &str = "You confirmed it works (emulator version can't be checked)";
pub(in crate::gui_v2) const NOT_CONFIRMED: &str = "Started before, not confirmed";
pub(in crate::gui_v2) const IT_WORKED: &str = "It worked";
pub(in crate::gui_v2) const WHY_CONFIRM: &str = "Optional. EmuWiz sees that the emulator opened, not whether the game played properly. This keeps your answer.";

/// The words for a confirmation, and why where they say less than "it works".
pub(in crate::gui_v2) fn confirmed_label(
    standing: Standing,
) -> (&'static str, Option<&'static str>) {
    match standing {
        Standing::Same => (CONFIRMED, None),
        Standing::Changed => (
            CONFIRMED_BEFORE,
            Some(
                "The emulator or its core is not the one you confirmed. Your confirmation is kept.",
            ),
        ),
        Standing::Unknown => (
            CONFIRMED_UNCHECKED,
            Some(
                "EmuWiz cannot tell whether the emulator was updated since. Your confirmation is kept.",
            ),
        ),
    }
}

/// What was played with, and when the person confirmed it.
pub(in crate::gui_v2) fn confirmed_words(
    confirmed: &archivefs_core::confirmed_playback::Confirmation,
) -> String {
    let when = crate::gui_v2::played_page::when_local(confirmed.confirmed_unix);
    let setup = &confirmed.setup;
    if setup.emulator.is_empty() {
        return format!("Confirmed {when}");
    }
    let mut with = setup.emulator.clone();
    if setup.profile == "flatpak" {
        with.push_str(" (Flatpak)");
    }
    if let Some(core) = &setup.core {
        with.push_str(&format!(", core {core}"));
    }
    with.push_str(&match &setup.version {
        Some(version) => format!(", version {version}"),
        None => ", version not known".to_owned(),
    });
    format!("Played with {with}. Confirmed {when}.")
}

/// When a game was last played, and how often, in words.
pub(super) fn played_words(last: Option<i64>, sessions: usize, now: i64) -> String {
    let Some(ago) = last.and_then(|at| front::played_ago(at, now)) else {
        return "No play recorded by EmuWiz yet".into();
    };
    let ago = match ago.as_str() {
        "Yesterday" => "yesterday",
        other => other,
    };
    let times = if sessions == 1 {
        "1 session".to_string()
    } else {
        format!("{sessions} sessions")
    };
    format!("Last played {ago} \u{2022} {times} recorded")
}

/// Saved facts worth a chip under the title, in the board's order.
fn chips(game: &Game) -> Vec<String> {
    super::information_rows(game)
        .into_iter()
        .filter(|(label, _)| matches!(*label, "Year" | "Genre" | "Developer" | "Players"))
        .map(|(label, value)| match label {
            "Players" => format!("{value} players"),
            _ => value,
        })
        .collect()
}

/// One tool: an icon, its name, and the whole tile is the button.
pub(in crate::gui_v2) fn tool_tile(
    ui: &mut egui::Ui,
    icon: NavIcon,
    label: &str,
    size: egui::Vec2,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    painter.rect(
        rect,
        f32::from(neon::CONTROL_RADIUS),
        blue::CARD_SURFACE.gamma_multiply(0.94),
        Stroke::new(1.0_f32, blue::VIOLET.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
    let mark = Rect::from_center_size(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        vec2(24.0, 24.0),
    );
    paint_icon(painter, icon, mark, blue::CYAN);
    let words = painter.layout(
        label.to_owned(),
        egui::FontId::proportional(page_kit::SMALL),
        blue::PRIMARY_TEXT,
        rect.width() - 60.0,
    );
    painter.galley(
        egui::pos2(rect.left() + 50.0, rect.center().y - words.size().y / 2.0),
        words,
        blue::PRIMARY_TEXT,
    );
    front::lit_edge(ui, &response, f32::from(neon::CONTROL_RADIUS), blue::CYAN);
    response
}

struct Backdrop {
    texture: egui::TextureHandle,
    /// Which part a narrow space keeps: 0 the left, 1 the right.
    focus: f32,
}

/// How wide, for its height, the artwork beside the title is.
const ART_SHAPE: f32 = 1.75;

/// The part of a picture of `size` that fills a space of shape `shape`
/// without stretching it.
fn cropped(size: egui::Vec2, shape: f32, focus: f32) -> Rect {
    let picture = size.x / size.y.max(1.0);
    if picture > shape {
        let share = shape / picture;
        let left = (1.0 - share) * focus;
        Rect::from_min_max(egui::pos2(left, 0.0), egui::pos2(left + share, 1.0))
    } else {
        let share = picture / shape;
        let top = (1.0 - share) * 0.4;
        Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(1.0, top + share))
    }
}

/// Where the artwork goes: the panel's top right, whole, never wider than
/// leaves the words their room.
fn art_rect(panel: Rect, height: f32) -> Rect {
    let height = height.min(panel.height());
    let width = (height * ART_SHAPE).min(panel.width() * 0.62);
    Rect::from_min_size(
        egui::pos2(panel.right() - width, panel.top()),
        vec2(width, (width / ART_SHAPE).min(height)),
    )
}

fn paint_backdrop(painter: &egui::Painter, panel: Rect, art: Option<&Backdrop>, height: f32) {
    let base = blue::DEEP_BACKGROUND;
    painter.rect_filled(panel, f32::from(neon::RADIUS), base);
    if let Some(art) = art {
        let image = art_rect(panel, height);
        let whole = image.height() >= panel.height() - 1.0;
        let corners = egui::CornerRadius {
            ne: neon::RADIUS,
            se: if whole { neon::RADIUS } else { 0 },
            nw: 0,
            sw: 0,
        };
        let shape = image.width() / image.height().max(1.0);
        painter.add(
            egui::epaint::RectShape::filled(image, corners, egui::Color32::WHITE).with_texture(
                art.texture.id(),
                cropped(art.texture.size_vec2(), shape, art.focus),
            ),
        );
        let clear = egui::Color32::TRANSPARENT;
        page_kit::paint_gradient(
            painter,
            Rect::from_min_max(
                image.min,
                egui::pos2(image.left() + image.width() * 0.5, image.bottom()),
            ),
            &[base, base.gamma_multiply(0.72), clear],
        );
        if !whole {
            let top = image.bottom() - image.height() * 0.3;
            let mut fade = egui::Mesh::default();
            for (y, colour) in [(top, clear), (image.bottom(), base)] {
                fade.colored_vertex(egui::pos2(image.left(), y), colour);
                fade.colored_vertex(egui::pos2(image.right(), y), colour);
            }
            fade.add_triangle(0, 1, 2);
            fade.add_triangle(2, 1, 3);
            painter.add(egui::Shape::mesh(fade));
        }
    }
    painter.rect_stroke(
        panel,
        f32::from(neon::RADIUS),
        Stroke::new(1.2_f32, blue::VIOLET.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
}

impl App {
    /// The picture beside the title: the game's first screenshot, else its
    /// cover, else EmuWiz's own art. Only pictures already in the cache.
    fn detail_backdrop(&self, context: &egui::Context, game: i64) -> Option<Backdrop> {
        [Kind::Screenshot(0), Kind::Cover]
            .into_iter()
            .find_map(
                |kind| match self.artwork.pictures.get(&self.artwork.key(game, kind)) {
                    Some(Picture::Ready { texture, .. }) => Some(Backdrop {
                        texture: texture.clone(),
                        // The middle of a game's own picture.
                        focus: 0.5,
                    }),
                    _ => None,
                },
            )
            .or_else(|| {
                Some(Backdrop {
                    texture: front::bundled_art(context, "home-hero", front::HERO)?,
                    // Mr Wizzy stands at the right of it.
                    focus: 1.0,
                })
            })
    }

    /// Draws `add` on a panel with the game's artwork at its top right,
    /// faded into the panel so every word stays on plain navy. `add` may
    /// return where the artwork must end, so nothing covers its subject.
    /// Heights come from the frame before.
    pub(in crate::gui_v2) fn detail_on_artwork(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        width: f32,
        add: impl FnOnce(&mut Self, &mut egui::Ui) -> Option<f32>,
    ) {
        let id = egui::Id::new(("v2_detail_hero_height", game.archive.id));
        let (height, art_height): (f32, f32) =
            ui.data(|data| data.get_temp(id)).unwrap_or((380.0, 380.0));
        let rect = Rect::from_min_size(ui.cursor().min, vec2(width, height));
        let art = self.detail_backdrop(ui.ctx(), game.archive.id);
        paint_backdrop(ui.painter(), rect, art.as_ref(), art_height);
        // A short window needs the height for Play.
        let margin = if crate::gui_v2::pages::short_window(ui.ctx()) {
            10
        } else {
            18
        };
        let mut art_end = None;
        let used = egui::Frame::new()
            .inner_margin(egui::Margin::same(margin))
            .show(ui, |ui| {
                ui.set_max_width(width - 2.0 * f32::from(margin));
                art_end = add(self, ui);
            })
            .response
            .rect
            .height();
        let wanted = art_end.map_or(used, |end| (end - rect.top()).min(used));
        if (used - height).abs() > 0.5 || (wanted - art_height).abs() > 0.5 {
            ui.data_mut(|data| data.insert_temp(id, (used, wanted)));
            ui.ctx().request_repaint();
        }
        ui.add_space(theme::SPACE_MD);
    }

    /// Year, genre and the like, then when the game was last played.
    pub(in crate::gui_v2) fn detail_story(&mut self, ui: &mut egui::Ui, game: &Game) {
        let chips = chips(game);
        if !chips.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for chip in &chips {
                    page_kit::status_chip(ui, chip, page_kit::Chip::Neutral);
                }
            });
        }
        if let Some(words) = self.detail_played(ui.ctx(), game.archive.id) {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                paint_icon(ui.painter(), NavIcon::Clock, rect, blue::CYAN);
                ui.label(RichText::new(words).color(blue::BODY_TEXT));
            });
            // A line of its own, in plain words: beside the line above a chip
            // came to lie on the artwork and could not be read.
            // No line at all where there is nothing to say.
            let known = self
                .tools
                .save_continuity
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.plays.get(&game.archive.id))
                .is_some_and(|plays| plays.finished.is_some() || plays.confirmed.is_some());
            if known {
                ui.horizontal_wrapped(|ui| self.played_confirmation(ui, game.archive.id));
            }
        }
    }

    /// Launched before is one thing, seen working is another: only the person
    /// can say the second. Nothing asks for it; the button just stands here.
    fn played_confirmation(&mut self, ui: &mut egui::Ui, game: i64) {
        let history = &mut self.tools.save_continuity;
        let Some(loaded) = &history.loaded else {
            return;
        };
        let Some(plays) = loaded.plays.get(&game) else {
            return;
        };
        let (mut said, mut taken_back) = (None, None);
        if let Some(confirmed) = &plays.confirmed {
            let (words, why) = confirmed_label(plays.standing);
            let color = match plays.standing {
                Standing::Same => blue::OK,
                Standing::Changed | Standing::Unknown => blue::BODY_TEXT,
            };
            let label = ui.label(RichText::new(words).color(color));
            if let Some(why) = why {
                label.on_hover_text(why);
            }
            ui.label(RichText::new(confirmed_words(confirmed)).color(blue::BODY_TEXT));
            if ui
                .small_button("Take back")
                .on_hover_text("Removes your confirmation. Your play history stays.")
                .clicked()
            {
                taken_back = Some(confirmed.setup.clone());
            }
        }
        if !plays.finished_answered
            && let Some(session) = &plays.finished
        {
            if plays.confirmed.is_none() {
                ui.label(RichText::new(NOT_CONFIRMED).color(blue::BODY_TEXT));
            }
            if ui
                .small_button(IT_WORKED)
                .on_hover_text(WHY_CONFIRM)
                .clicked()
            {
                said = Some(session.clone());
            }
            if loaded.not_kept.as_ref() == Some(session) {
                ui.label("EmuWiz could not save that. Try again.");
            }
        }
        if let Some(problem) = &loaded.problem {
            ui.label(problem);
        }
        if let Some(session) = said {
            history.confirm(ui.ctx(), &session, true);
        } else if let Some(setup) = taken_back {
            history.take_back(ui.ctx(), game, setup);
        }
    }

    /// This game's recorded play. `None` while the history is being read, or
    /// where there is none to read.
    fn detail_played(&mut self, context: &egui::Context, game: i64) -> Option<String> {
        let history = &mut self.tools.save_continuity;
        if history.is_inert() {
            return None;
        }
        history.poll(context);
        let plays = history.loaded.as_ref()?.plays.get(&game);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        Some(played_words(
            // A confirmed game whose plays were cleared has none.
            plays
                .filter(|plays| plays.count > 0)
                .map(|plays| plays.last),
            plays.map_or(0, |plays| plays.count),
            now,
        ))
    }

    /// The Museum's verified exhibits for this game, and the way to them.
    /// Nothing is drawn when there are none.
    pub(in crate::gui_v2) fn detail_museum(&mut self, ui: &mut egui::Ui, game: &Game) {
        // Tests without a profile of their own read no list.
        if self.tools.save_continuity.is_inert() && !self.cheats_centre.known.is_loaded() {
            return;
        }
        let found = self.cheats_centre.known.verified_for(ui.ctx(), game);
        if found.is_empty() {
            return;
        }
        let count = found.len();
        let exact = found
            .iter()
            .filter(|(_, fit)| *fit == KnownFit::Exact)
            .count();
        let names: Vec<String> = found
            .iter()
            .take(MUSEUM_NAMES)
            .map(|(entry, _)| entry.title.clone())
            .collect();
        let mut open = false;
        neon::panel(ui, Some(neon::GOLD), |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                paint_icon(ui.painter(), NavIcon::Book, rect, neon::GOLD);
                ui.label(theme::card_title("In the Museum"));
            });
            ui.label(
                RichText::new(if count == 1 {
                    "1 verified discovery".to_string()
                } else {
                    format!("{count} verified discoveries")
                })
                .strong(),
            );
            for name in &names {
                ui.add(egui::Label::new(format!("\u{2022} {name}")).wrap());
            }
            if count > names.len() {
                ui.label(
                    RichText::new(format!("and {} more", count - names.len()))
                        .color(blue::SECONDARY_TEXT),
                );
            }
            // Two separate answers: the discovery is proved; whether it is
            // in this exact file is only known when the file itself matches.
            let (words, tone) = match (exact, count) {
                (0, _) => (
                    "Your version: not confirmed to match".to_string(),
                    page_kit::Chip::Attention,
                ),
                (exact, count) if exact == count => {
                    ("Your version: matches".to_string(), page_kit::Chip::Good)
                }
                (exact, count) => (
                    format!("Your version: matches {exact} of {count}"),
                    page_kit::Chip::Attention,
                ),
            };
            ui.add_space(4.0);
            page_kit::status_chip(ui, &words, tone);
            ui.add_space(4.0);
            open = neon::outline_button(ui, None, "Open its exhibits").clicked();
        });
        ui.add_space(theme::SPACE_MD);
        if open {
            self.go(Route::Tool(ToolPage::RosettaMuseum));
            self.cheats_centre.known.set_museum_game(Some(game));
        }
    }

    /// Up to three screenshots side by side; pressing one shows it large
    /// over the page. A provider on the network is asked for the first only.
    pub(in crate::gui_v2) fn detail_gallery(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        count: usize,
        on_this_computer: bool,
    ) {
        let id = game.archive.id;
        let large = egui::Id::new(("v2_detail_large_screenshot", id));
        let shown = if on_this_computer { count.min(3) } else { 1 };
        let gap = 12.0;
        let width = ((ui.available_width() - gap * 2.0) / 3.0).clamp(110.0, 300.0);
        let size = vec2(width, width * 0.75);
        let mut open = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for ordinal in 0..shown {
                let rect = ui
                    .scope(|ui| self.picture_tile(ui, game, Kind::Screenshot(ordinal), size))
                    .response
                    .rect;
                let label = format!("Enlarge screenshot {}", ordinal + 1);
                let response = ui
                    .interact(rect, ui.id().with(("strip", id, ordinal)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::ZoomIn);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label)
                });
                ui.painter().rect_stroke(
                    rect,
                    8.0,
                    Stroke::new(1.0_f32, blue::VIOLET.gamma_multiply(0.7)),
                    egui::StrokeKind::Inside,
                );
                front::lit_edge(ui, &response, 8.0, blue::CYAN);
                if response.clicked() {
                    open = Some(ordinal);
                }
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(match count {
                1 => "1 screenshot. Press it to enlarge.".to_string(),
                _ => format!("{count} screenshots. Press one to enlarge."),
            })
            .size(page_kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        for ordinal in 0..shown {
            self.screenshot_problem(ui, id, ordinal);
        }
        if open.is_some() {
            ui.data_mut(|data| data.insert_temp(large, open));
        }
        if let Some(ordinal) = ui
            .data(|data| data.get_temp::<Option<usize>>(large))
            .flatten()
        {
            let next = self.large_screenshot(ui.ctx(), game, ordinal.min(count - 1), count);
            ui.data_mut(|data| data.insert_temp(large, next));
        }
    }

    /// One screenshot over the page. Returns the one to show next, or `None`
    /// once it is closed (Close, Escape, or a press outside it).
    fn large_screenshot(
        &mut self,
        context: &egui::Context,
        game: &Game,
        ordinal: usize,
        count: usize,
    ) -> Option<usize> {
        let room = context.content_rect().size() - vec2(96.0, 190.0);
        let width = room.x.min(room.y * 4.0 / 3.0).max(240.0);
        let mut next = Some(ordinal);
        let modal = egui::Modal::new(egui::Id::new("v2_detail_large")).show(context, |ui| {
            ui.set_width(width);
            self.picture(
                ui,
                game,
                Kind::Screenshot(ordinal),
                vec2(width, width * 0.75),
            );
            self.screenshot_problem(ui, game.archive.id, ordinal);
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                ui.label(format!("Screenshot {} of {count}", ordinal + 1));
            });
            ui.add_space(4.0);
            // Previous on the left, Next on the right, Close in the middle.
            ui.columns(3, |sides| {
                let left = sides[0].input(|input| input.key_pressed(egui::Key::ArrowLeft));
                let right = sides[0].input(|input| input.key_pressed(egui::Key::ArrowRight));
                let back = sides[0]
                    .add_enabled_ui(ordinal > 0, |ui| neon::outline_button(ui, None, "Previous"))
                    .inner;
                let close = sides[1]
                    .vertical_centered(|ui| neon::primary_button(ui, None, "Close"))
                    .inner;
                let forward = sides[2]
                    .with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        ui.add_enabled_ui(ordinal + 1 < count, |ui| {
                            neon::outline_button(ui, None, "Next")
                        })
                        .inner
                    })
                    .inner;
                if ordinal > 0 && (back.clicked() || left) {
                    next = Some(ordinal - 1);
                } else if ordinal + 1 < count && (forward.clicked() || right) {
                    next = Some(ordinal + 1);
                }
                if close.clicked() {
                    next = None;
                }
            });
        });
        // Escape closes the picture and nothing more: without the claim it is
        // also the page's Back.
        if modal.should_close() || shortcuts::claimed_escape_pressed(context) {
            None
        } else {
            if next.is_some() {
                shortcuts::claim_escape(context);
            }
            next
        }
    }

    /// What is wrong with a saved screenshot, and Retry. Nothing when fine.
    fn screenshot_problem(&mut self, ui: &mut egui::Ui, game: i64, ordinal: usize) {
        let kind = Kind::Screenshot(ordinal);
        if let Some(caption) = self.picture_warning("screenshot", game, kind) {
            super::showcase::show_caption(ui, &caption);
        }
        let key = self.artwork.key(game, kind);
        if matches!(
            self.artwork.pictures.get(&key),
            Some(Picture::Failed(_) | Picture::Unavailable { .. })
        ) && ui
            .button(format!("Retry screenshot {}", ordinal + 1))
            .clicked()
        {
            self.artwork.retry(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ART_SHAPE, art_rect, cropped, played_words};
    use eframe::egui::{Rect, pos2, vec2};

    #[test]
    fn the_artwork_stays_inside_its_panel_and_keeps_its_shape() {
        for (width, height, art) in [(1100.0, 650.0, 650.0), (980.0, 620.0, 230.0)] {
            let panel = Rect::from_min_size(pos2(10.0, 20.0), vec2(width, height));
            let image = art_rect(panel, art);
            assert!(panel.contains_rect(image), "{panel:?} {image:?}");
            // It ends where the next control starts.
            assert!(image.height() <= art);
            assert!((image.width() / image.height() - ART_SHAPE).abs() < 0.01);
        }
    }

    #[test]
    fn a_crop_keeps_mr_wizzy_and_never_stretches() {
        // The bundled art, 1760x720; Mr Wizzy stands from x 1145 to 1755.
        let part = cropped(vec2(1760.0, 720.0), ART_SHAPE, 1.0);
        assert_eq!((part.max.x, part.min.y, part.max.y), (1.0, 0.0, 1.0));
        assert!(part.min.x * 1760.0 < 1145.0, "{part:?}");
        // A tall cover fills the same space with its upper middle.
        let part = cropped(vec2(600.0, 900.0), ART_SHAPE, 0.5);
        assert_eq!((part.min.x, part.max.x), (0.0, 1.0));
        let shape = 600.0 / (900.0 * part.height());
        assert!((shape - ART_SHAPE).abs() < 0.01);
    }

    #[test]
    fn play_history_says_only_what_was_recorded() {
        let now = 1_000_000_000;
        assert_eq!(played_words(None, 0, now), "No play recorded by EmuWiz yet");
        assert_eq!(
            played_words(Some(now - 7_200), 1, now),
            "Last played 2h ago \u{2022} 1 session recorded"
        );
        assert_eq!(
            played_words(Some(now - 90_000), 4, now),
            "Last played yesterday \u{2022} 4 sessions recorded"
        );
        // A clock that went backwards claims nothing.
        assert_eq!(
            played_words(Some(now + 60), 2, now),
            "No play recorded by EmuWiz yet"
        );
    }
}

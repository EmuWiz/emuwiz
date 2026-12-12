//! The look of Blue Game Details: the game's own artwork behind its cover and
//! title, its play history in one line, and its tools as lit tiles.
//!
//! Display only. Pictures come from the shared artwork cache; the backdrop
//! asks for nothing the page does not already show.

use std::time::{SystemTime, UNIX_EPOCH};

use archivefs_core::patch_manager::KnownFit;
use eframe::egui::{self, Rect, RichText, Sense, Stroke, vec2};

use crate::gui_v2::{
    App,
    artwork::Picture,
    home_blue::front,
    library::Game,
    media_sources::Kind,
    nav_groups::{NavIcon, paint_icon},
    routes::{Route, ToolPage},
};
use crate::ui::{
    neon, page_kit,
    theme::{self, blue},
};

/// How many exhibits the Museum tile names.
const MUSEUM_NAMES: usize = 3;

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

impl App {
    /// The picture behind the title: the game's first screenshot, else its
    /// cover, else EmuWiz's own art. Only pictures already in the cache.
    fn detail_backdrop(&self, context: &egui::Context, game: i64) -> Option<egui::TextureHandle> {
        [Kind::Screenshot(0), Kind::Cover]
            .into_iter()
            .find_map(
                |kind| match self.artwork.pictures.get(&self.artwork.key(game, kind)) {
                    Some(Picture::Ready { texture, .. }) => Some(texture.clone()),
                    _ => None,
                },
            )
            .or_else(|| front::bundled_art(context, "home-hero", front::HERO))
    }

    /// Draws `add` on the game's artwork, `width` wide. The artwork is as
    /// tall as what it holds was on the frame before.
    pub(in crate::gui_v2) fn detail_on_artwork(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        width: f32,
        add: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        let id = egui::Id::new(("v2_detail_hero_height", game.archive.id));
        let height: f32 = ui.data(|data| data.get_temp(id)).unwrap_or(380.0);
        let rect = Rect::from_min_size(ui.cursor().min, vec2(width, height));
        let art = self.detail_backdrop(ui.ctx(), game.archive.id);
        // The artwork may run under the column beside this one.
        let clip = ui.clip_rect().union(rect).intersect(Rect::from_x_y_ranges(
            rect.x_range(),
            ui.clip_rect().y_range(),
        ));
        front::paint_hero(&ui.painter().with_clip_rect(clip), rect, art.as_ref());
        let used = egui::Frame::new()
            .inner_margin(egui::Margin::same(18))
            .show(ui, |ui| add(self, ui))
            .response
            .rect
            .height();
        if (used - height).abs() > 0.5 {
            ui.data_mut(|data| data.insert_temp(id, used));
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
        let sessions = &history.loaded.as_ref()?.sessions;
        let played: Vec<i64> = sessions
            .iter()
            .filter(|session| session.record.game.library_id == Some(game))
            .flat_map(|session| front::played_games(std::slice::from_ref(session), &[]))
            .filter_map(|played| played.at)
            .collect();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        Some(played_words(
            played.iter().copied().max(),
            played.len(),
            now,
        ))
    }

    /// The Museum's verified exhibits for this game, and the way to them.
    /// Nothing is drawn when there are none.
    pub(in crate::gui_v2) fn detail_museum(&mut self, ui: &mut egui::Ui, game: &Game) {
        // Tests without a profile of their own read no list.
        if self.tools.save_continuity.is_inert() {
            return;
        }
        let found = self.cheats_centre.known.verified_for(ui.ctx(), game);
        if found.is_empty() {
            return;
        }
        let count = found.len();
        let exact = found.iter().any(|(_, fit)| *fit == KnownFit::Exact);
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
                ui.add(egui::Label::new(format!("\u{2022} {name}")).truncate());
            }
            if count > names.len() {
                ui.label(
                    RichText::new(format!("and {} more", count - names.len()))
                        .color(blue::SECONDARY_TEXT),
                );
            }
            if !exact {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Same game name. Whether they work on your version is not confirmed.",
                        )
                        .size(page_kit::SMALL)
                        .color(blue::SECONDARY_TEXT),
                    )
                    .wrap(),
                );
            }
            ui.add_space(4.0);
            open = neon::outline_button(ui, None, "Open its exhibits").clicked();
        });
        ui.add_space(theme::SPACE_MD);
        if open {
            self.go(Route::Tool(ToolPage::RosettaMuseum));
            self.cheats_centre.known.set_museum_game(Some(game));
        }
    }

    /// Up to three screenshots side by side; the one pressed opens large.
    /// Pictures on this computer only: a provider is never asked for three.
    pub(in crate::gui_v2) fn detail_screenshot_strip(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        count: usize,
    ) -> Option<usize> {
        let shown = count.min(3);
        let gap = 12.0;
        let width = ((ui.available_width() - gap * 2.0) / 3.0).clamp(120.0, 340.0);
        let size = vec2(width, width * 0.75);
        let mut chosen = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for ordinal in 0..shown {
                let rect = ui
                    .scope(|ui| self.picture_tile(ui, game, Kind::Screenshot(ordinal), size))
                    .response
                    .rect;
                let label = format!("Open screenshot {}", ordinal + 1);
                let response = ui
                    .interact(
                        rect,
                        ui.id().with(("strip", game.archive.id, ordinal)),
                        Sense::click(),
                    )
                    .on_hover_text(&label);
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
                    chosen = Some(ordinal);
                }
            }
        });
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::played_words;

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

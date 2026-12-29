//! Artwork-led presentation for Home and Platforms.
//!
//! Paint-only: every action here routes to a destination the page already
//! offered (a platform's games, a game's details, Setup & Doctor). Pictures
//! come from [`super::imagery`] (bundled/managed platform hardware) and the
//! existing bounded cover pipeline ([`super::artwork`]); nothing is fetched.
use super::{
    App,
    artwork::Picture,
    imagery::{EmptyArt, empty_state},
    media_sources::Kind,
    routes::{Route, Section},
};
use crate::ui::{components::hero_card, theme};
use eframe::egui::{self, RichText};

const SYSTEM_TILE: egui::Vec2 = egui::vec2(148.0, 150.0);
const SHOWCASE_TILE: egui::Vec2 = egui::vec2(132.0, 176.0);
const TILE_GAP: f32 = 10.0;
pub(super) const PLATFORM_CARD_HEIGHT: f32 = 168.0;
const PLATFORM_CARD_MIN_WIDTH: f32 = 440.0;

fn section_title(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.add_space(theme::SPACE_SM);
    ui.label(theme::section_title(title));
    ui.label(RichText::new(detail).color(theme::muted(ui)));
    ui.add_space(theme::SPACE_XS);
}

fn tiles_that_fit(available: f32, tile: f32) -> usize {
    ((available + TILE_GAP) / (tile + TILE_GAP))
        .floor()
        .max(1.0) as usize
}

impl App {
    /// Real systems (never "Unknown system"), largest collection first.
    pub(super) fn largest_systems(&self, limit: usize) -> Vec<(String, usize)> {
        let mut systems: Vec<_> = self
            .library
            .systems_to_choose(false, "")
            .into_iter()
            .filter(|(platform, _)| {
                crate::ui::platform_artwork::canonical_platform_for_artwork(platform).is_some()
            })
            .collect();
        systems.truncate(limit);
        systems
    }

    pub(super) fn open_platform_games(&mut self, platform: String) {
        self.filter.select_platform(platform);
        self.filter.readiness = super::library::ReadinessFilter::All;
        self.change_filter();
        self.go(Route::Section(Section::Games));
    }

    /// The library hero: the EmuWiz mascot beside the library totals and
    /// setup state. Hardware imagery follows in "Your systems".
    pub(super) fn home_hero(&mut self, ui: &mut egui::Ui) {
        let wide = ui.available_width() >= 760.0;
        let mut open_setup = false;
        // Home and Problems & Repair count the same findings: one summary.
        if self.loaded && self.problem_summary.is_none() {
            self.start_problem_summary();
        }
        let attention = self
            .problem_summary
            .as_ref()
            .map(|summary| summary.attention_count());
        hero_card(ui, |ui| {
            ui.horizontal(|ui| {
                if wide {
                    let size = egui::vec2(104.0, 104.0);
                    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    if let Some(texture) = self.imagery.mascot(ui.ctx()) {
                        ui.painter().image(
                            texture.id(),
                            rect,
                            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                    }
                    ui.add_space(theme::SPACE_MD);
                }
                ui.vertical(|ui| {
                    ui.label(theme::page_title("Your game library"));
                    if self.loaded {
                        ui.label(match attention {
                            Some(count) => format!(
                                "{} games{} · {} systems · {} need attention",
                                super::browse_play::thousands(self.library.total()),
                                self.library.plus_updates_and_dlc(),
                                super::browse_play::thousands(self.library.platforms.len()),
                                super::browse_play::thousands(count)
                            ),
                            None => format!(
                                "{} games{} · {} systems · checking what needs attention",
                                super::browse_play::thousands(self.library.total()),
                                self.library.plus_updates_and_dlc(),
                                super::browse_play::thousands(self.library.platforms.len())
                            ),
                        });
                        if !self.library.games.is_empty() {
                            ui.label(self.library.verification.text()).on_hover_text(
                                "Verified: current proof of the file's content. Verified this session: read and matched since EmuWiz started, on storage that cannot show every later change. Previously matched: matched at an earlier check and not read since; not a current verification.",
                            );
                        }
                        if self.library.games.is_empty() {
                            ui.label("Start by adding a folder you already keep games in. EmuWiz lists the files; it does not move them.");
                            if ui.button("Add my game folders").clicked() { self.go(Route::Section(Section::Sources)); }
                        } else if attention.unwrap_or(0) > 0 {
                            if ui.button("Review what needs attention").clicked() {
                                self.open_problems_from_home();
                            }
                        }
                    } else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Loading your existing game list. You can already explore the tasks below.");
                        });
                    }
                    if let Some(environment) = self.environment.as_ref() {
                        let ready_count = environment.setup_ready_count(&self.library);
                        let attention_count = environment.setup_attention_count(&self.library);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "System setup: {ready_count} ready · {attention_count} need attention"
                                ))
                                .color(theme::muted(ui)),
                            );
                            open_setup = ui.button("Open Setup & Doctor").clicked();
                        });
                    }
                });
            });
        });
        if open_setup {
            self.go(Route::Section(Section::Setup));
        }
    }

    /// "Your systems": hardware tiles for the largest collections. Each tile
    /// opens that system's games, exactly like its Platforms card.
    pub(super) fn home_systems(&mut self, ui: &mut egui::Ui) {
        let fit = tiles_that_fit(ui.available_width(), SYSTEM_TILE.x).min(8);
        let systems = self.largest_systems(fit);
        if systems.is_empty() {
            return;
        }
        section_title(
            ui,
            "Your systems",
            "Your largest collections. Choose one to browse its games.",
        );
        let mut chosen = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = TILE_GAP;
            for (platform, count) in &systems {
                let shown = archivefs_core::platform::display_name_for(platform);
                let (rect, response) = ui.allocate_exact_size(SYSTEM_TILE, egui::Sense::click());
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        format!("{shown}, {count} games"),
                    )
                });
                let hovered = response.hovered();
                ui.painter().rect_filled(rect, 10.0, theme::card_fill(ui));
                ui.painter().rect_stroke(
                    rect,
                    10.0,
                    if hovered {
                        egui::Stroke::new(
                            1.5_f32,
                            if theme::blue_profile(ui) {
                                theme::blue::SELECTED_OUTLINE
                            } else {
                                theme::accent(ui)
                            },
                        )
                    } else {
                        theme::border(ui)
                    },
                    egui::StrokeKind::Inside,
                );
                theme::paint_focus_ring(ui, &response, rect, 10.0);
                let plate = egui::Rect::from_min_size(
                    rect.min + egui::vec2(6.0, 6.0),
                    egui::vec2(rect.width() - 12.0, 96.0),
                );
                ui.painter().rect_filled(plate, 8.0, theme::deep_fill(ui));
                self.imagery
                    .paint_platform(ui, plate.shrink(6.0), platform, egui::Color32::WHITE);
                // One line: a second one would cover the number below.
                let mut name = egui::text::LayoutJob::simple_singleline(
                    shown.to_owned(),
                    egui::FontId::proportional(theme::BODY_SIZE),
                    theme::PRIMARY_TEXT,
                );
                name.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 16.0);
                let name = ui.painter().layout_job(name);
                let name_pos = egui::pos2(rect.min.x + 8.0, plate.max.y + 4.0);
                ui.painter().with_clip_rect(rect.shrink(4.0)).galley(
                    name_pos,
                    name,
                    theme::PRIMARY_TEXT,
                );
                ui.painter().text(
                    egui::pos2(rect.min.x + 8.0, rect.max.y - 8.0),
                    egui::Align2::LEFT_BOTTOM,
                    format!("{count} games"),
                    egui::FontId::proportional(theme::METADATA_SIZE),
                    theme::SECONDARY_TEXT,
                );
                if response
                    .on_hover_text(format!("Browse {shown} games"))
                    .clicked()
                {
                    chosen = Some(platform.clone());
                }
            }
        });
        if let Some(platform) = chosen {
            self.open_platform_games(platform);
        }
    }

    /// A row of game covers on Home: games opened this session, or else the
    /// newest games whose cover is a local file. Both reuse pictures that are
    /// already on this computer. The automatic showcase skips covers that turn
    /// out to be unavailable, and the row is hidden when it has nothing.
    pub(super) fn home_showcase(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        let recent = self.imagery.recently_opened().to_vec();
        let showcase = recent.is_empty();
        let (title, detail, candidates) = if showcase {
            (
                "Newest in your library",
                "Games with a cover picture on this computer, newest files first.",
                self.imagery
                    .showcase(&library, self.artwork.index.as_ref())
                    .to_vec(),
            )
        } else {
            (
                "Recently opened",
                "Games you looked at in this session, most recent first.",
                recent,
            )
        };
        let games: Vec<_> = candidates
            .iter()
            .filter(|id| {
                // Opened games stay listed (with their platform artwork if the
                // cover is unavailable); the automatic showcase skips them.
                !showcase
                    || !matches!(
                        self.artwork
                            .pictures
                            .get(&self.artwork.key(**id, Kind::Cover)),
                        Some(Picture::Missing | Picture::Failed(_) | Picture::Unavailable { .. })
                    )
            })
            .filter_map(|id| library.game(*id))
            .take(tiles_that_fit(ui.available_width(), SHOWCASE_TILE.x).min(8))
            .collect();
        if games.is_empty() {
            return;
        }
        section_title(ui, title, detail);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = TILE_GAP;
            for game in games {
                ui.push_id(("v2_showcase", game.archive.id), |ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(SHOWCASE_TILE.x, SHOWCASE_TILE.y + 48.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(SHOWCASE_TILE.x);
                            self.picture(ui, game, Kind::Cover, SHOWCASE_TILE);
                            self.game_link(ui, game);
                        },
                    );
                });
            }
        });
    }

    /// Hardware-led Platforms grid. Rows are virtualised; each card asks for
    /// its (cached, thumbnail-sized) artwork only while visible.
    pub(super) fn platforms_grid(&mut self, ui: &mut egui::Ui) {
        if self.library.platforms.is_empty() {
            if empty_state(
                ui,
                &mut self.imagery,
                EmptyArt::Glyph("console"),
                "No systems are listed yet",
                "Systems appear here once EmuWiz has found games in your game folders. Discover your game folders to get started.",
                Some("Add my games"),
            ) {
                self.go(Route::Section(Section::Sources));
            }
            return;
        }
        self.platforms_wizzy(ui);
        let library = self.library.clone();
        let names: Vec<&str> = library.platforms.keys().map(String::as_str).collect();
        if let Some(route) = super::platform_families::bar(ui, &names) {
            self.go(route);
        }
        let family = super::platform_families::selected(ui);
        let platforms: Vec<_> = library
            .totals()
            .filter(|(name, _)| {
                family.is_none_or(|family| {
                    super::platform_families::family_of(name)
                        .is_some_and(|found| std::ptr::eq(found, family))
                })
            })
            .collect();
        let available = ui.available_width();
        let columns = ((available + 12.0) / (PLATFORM_CARD_MIN_WIDTH + 12.0))
            .floor()
            .clamp(1.0, 4.0) as usize;
        let width = (available - 12.0 * (columns - 1) as f32) / columns as f32;
        let rows = platforms.len().div_ceil(columns);
        let mut check = None;
        let mut view = None;
        egui::ScrollArea::vertical()
            .min_scrolled_height(200.0)
            .id_salt("v2_platforms")
            .auto_shrink([false, false])
            .show_rows(ui, PLATFORM_CARD_HEIGHT + 12.0, rows, |ui, visible| {
                for row in visible {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for (platform, count) in platforms.iter().skip(row * columns).take(columns)
                        {
                            ui.push_id(("v2_platform_card", platform.as_str()), |ui| {
                                match self.platform_card(ui, platform, *count, width) {
                                    Some(true) => view = Some((*platform).clone()),
                                    Some(false) => check = Some((*platform).clone()),
                                    None => {}
                                }
                            });
                        }
                    });
                    ui.add_space(12.0 - ui.spacing().item_spacing.y);
                }
            });
        if let Some(platform) = check {
            self.check_platform(platform);
        } else if let Some(platform) = view {
            self.open_platform_games(platform);
        }
    }

    /// One platform card: `Some(true)` = view its games, `Some(false)` = check it.
    fn platform_card(
        &mut self,
        ui: &mut egui::Ui,
        platform: &str,
        count: usize,
        width: f32,
    ) -> Option<bool> {
        let mut choice = None;

        egui::Frame::new()
            .fill(theme::card_fill(ui))
            .stroke(theme::border(ui))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(width - 22.0);
                ui.set_height(PLATFORM_CARD_HEIGHT - 22.0);
                ui.horizontal_top(|ui| {
                    let side = if width < 420.0 {
                        76.0
                    } else {
                        PLATFORM_CARD_HEIGHT - 22.0
                    };
                    let (plate, _) =
                        ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                    ui.painter().rect_filled(plate, 8.0, theme::deep_fill(ui));
                    self.imagery.paint_platform(
                        ui,
                        plate.shrink(8.0),
                        platform,
                        egui::Color32::WHITE,
                    );
                    ui.add_space(theme::SPACE_SM);
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(archivefs_core::platform::display_name_for(platform))
                                    .size(theme::SECTION_TITLE_SIZE)
                                    .strong(),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(format!("{count} games available to browse"))
                                .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(platform_verification_note()).color(theme::muted(ui)),
                            )
                            .truncate(),
                        );
                        ui.add_space(theme::SPACE_XS);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("View games").strong())
                                        .fill(theme::primary_action_fill(ui))
                                        .min_size(egui::vec2(120.0, 38.0)),
                                )
                                .on_hover_text(format!(
                                    "View {} games",
                                    archivefs_core::platform::display_name_for(platform)
                                ))
                                .clicked()
                            {
                                choice = Some(true);
                            }
                            if ui
                                .add(
                                    egui::Button::new("Review checks")
                                        .min_size(egui::vec2(80.0, 38.0)),
                                )
                                .on_hover_text(format!(
                                    "Review {platform} verification data and checks before starting"
                                ))
                                .clicked()
                            {
                                choice = Some(false);
                            }
                        });
                    });
                });
            });
        choice
    }
}

fn platform_verification_note() -> &'static str {
    "Listed · verification not checked"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_counts_never_claim_verification_or_launch_readiness() {
        assert!(platform_verification_note().contains("not checked"));
        assert!(!platform_verification_note().contains("ready"));
    }

    #[test]
    fn tiles_fit_the_available_width_and_never_drop_to_zero() {
        assert_eq!(tiles_that_fit(10.0, 148.0), 1);
        assert_eq!(tiles_that_fit(148.0 * 4.0 + TILE_GAP * 3.0, 148.0), 4);
    }
}

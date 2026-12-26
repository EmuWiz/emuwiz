//! The lower part of Home, in the look of its hero: the same night scene
//! behind "Your systems", lit panels and section headings.

use eframe::egui::{self, Color32, CornerRadius, Rect, Sense, Stroke, pos2, vec2};

use super::{
    super::{
        App,
        nav_groups::{NavIcon, paint_icon},
        routes::Route,
    },
    front::{HERO, bundled_art, grouped, lit_edge},
};
use crate::ui::{neon, page_kit, theme::blue};

const GAP: f32 = 14.0;
const SYSTEM_MIN_WIDTH: f32 = 176.0;
const SYSTEM_HEIGHT: f32 = 182.0;
const MAX_SYSTEMS: usize = 8;

/// A section heading with its own icon, like "Recently Played".
pub(super) fn heading(ui: &mut egui::Ui, icon: NavIcon, title: &str, see_all: bool) -> bool {
    neon::section_heading(
        ui,
        Some(&|p: &egui::Painter, r: Rect, c: Color32| paint_icon(p, icon, r, c)),
        title,
        see_all,
    )
}

/// The hills and stars of the hero picture, dimmed, filling `rect`.
fn paint_night(painter: &egui::Painter, rect: Rect, art: Option<&egui::TextureHandle>) {
    let radius = CornerRadius::same(neon::RADIUS);
    painter.add(page_kit::glow(blue::VIOLET).as_shape(rect, radius));
    painter.rect_filled(rect, radius, blue::DEEP_BACKGROUND);
    if let Some(texture) = art {
        let size = texture.size_vec2();
        // The left half has no figure in it. Cropped to the panel's shape
        // from the horizon, so nothing is stretched.
        let width = 0.5;
        let height = (width * size.x * rect.height() / rect.width() / size.y).min(0.9);
        let uv = Rect::from_min_max(pos2(0.0, 0.95 - height), pos2(width, 0.95));
        painter.add(
            egui::epaint::RectShape::filled(rect, radius, Color32::from_gray(150))
                .with_texture(texture.id(), uv),
        );
    }
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.2_f32, blue::VIOLET.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
}

impl App {
    /// The largest collections as hardware cards. Each opens its games.
    pub(super) fn home_systems_blue(&mut self, ui: &mut egui::Ui) {
        let inner = ui.available_width() - 2.0 * GAP;
        let fit = page_kit::columns_for(inner, SYSTEM_MIN_WIDTH).clamp(1, MAX_SYSTEMS);
        let systems = self.largest_systems(fit);
        if systems.is_empty() {
            return;
        }
        if heading(ui, NavIcon::Controller, "Your systems", true) {
            self.go(Route::Section(super::Section::Platforms));
        }
        ui.add_space(6.0);
        let width = ui.available_width();
        let (panel, _) =
            ui.allocate_exact_size(vec2(width, SYSTEM_HEIGHT + 2.0 * GAP), Sense::hover());
        let art = bundled_art(ui.ctx(), "home-hero", HERO);
        paint_night(ui.painter(), panel, art.as_ref());
        let count = systems.len() as f32;
        let card = ((inner - GAP * (count - 1.0)) / count).min(260.0);
        let mut chosen = None;
        for (index, (platform, games)) in systems.iter().enumerate() {
            let shown = archivefs_core::platform::display_name_for(platform);
            let rect = Rect::from_min_size(
                panel.min + vec2(GAP + index as f32 * (card + GAP), GAP),
                vec2(card, SYSTEM_HEIGHT),
            );
            let response = ui.interact(
                rect,
                ui.id().with(("home-system", platform.as_str())),
                Sense::click(),
            );
            let total = if *games == 1 {
                "1 game".to_owned()
            } else {
                format!("{} games", grouped(*games))
            };
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    format!("{shown}, {total}"),
                )
            });
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let accent = [blue::CYAN, blue::VIOLET, blue::MAGENTA][index % 3];
            let painter = ui.painter();
            painter.rect(
                rect,
                f32::from(neon::RADIUS),
                blue::CARD_SURFACE_TOP.gamma_multiply(0.86),
                Stroke::new(1.0_f32, accent.gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
            // A pool of the card's colour under the hardware picture.
            let plate = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(card - 20.0, 108.0));
            page_kit::paint_gradient(
                painter,
                plate,
                &[
                    Color32::TRANSPARENT,
                    accent.gamma_multiply(0.26),
                    Color32::TRANSPARENT,
                ],
            );
            self.imagery
                .paint_platform(ui, plate, platform, Color32::WHITE);
            let painter = ui.painter().with_clip_rect(rect.shrink(8.0));
            let mut name = egui::text::LayoutJob::simple_singleline(
                shown.to_owned(),
                egui::FontId::proportional(17.0),
                blue::PRIMARY_TEXT,
            );
            name.wrap = egui::text::TextWrapping::truncate_at_width(card - 20.0);
            let name = painter.layout_job(name);
            let left = |size: f32| (rect.center().x - size / 2.0).max(rect.left() + 10.0);
            painter.galley(
                pos2(left(name.size().x), plate.bottom() + 8.0),
                name,
                blue::PRIMARY_TEXT,
            );
            painter.text(
                pos2(rect.center().x, rect.bottom() - 10.0),
                egui::Align2::CENTER_BOTTOM,
                &total,
                egui::FontId::proportional(page_kit::SMALL),
                accent,
            );
            lit_edge(ui, &response, f32::from(neon::RADIUS), accent);
            if response
                .on_hover_text(format!("Browse {shown} games"))
                .clicked()
            {
                chosen = Some(platform.clone());
            }
        }
        if let Some(platform) = chosen {
            self.open_platform_games(platform);
        }
    }
}

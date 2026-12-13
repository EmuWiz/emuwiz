//! The shared pieces of the approved EmuWiz look: lit panels, the blue to
//! violet main button, stat tiles, section headings and Mr Wizzy's speech
//! panel. Every page uses these, with [`super::page_kit::hero_banner`] and
//! [`super::scene_art`], so the pages share one identity.
//!
//! Icons are [`IconPainter`]s, painted in the colour asked for, so a button or
//! tile never depends on a font having a glyph.
#![allow(dead_code)] // Home and the next pages take these up.
use eframe::egui::{self, Color32, Rect, Sense, Stroke, pos2, vec2};

use super::page_kit::{self, BODY, H2, H3, IconPainter, SMALL, TARGET};
use super::theme::blue;

/// Corner radius of a panel; buttons and tiles use [`CONTROL_RADIUS`].
pub(crate) const RADIUS: u8 = 14;
pub(crate) const CONTROL_RADIUS: u8 = 10;
/// The highlight for the one featured card.
pub(crate) const GOLD: Color32 = Color32::from_rgb(0xf6, 0xc4, 0x53);

/// A translucent navy panel with a lit edge. `accent` colours the edge and
/// its glow; `None` is the ordinary violet edge.
pub(crate) fn panel<R>(
    ui: &mut egui::Ui,
    accent: Option<Color32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let edge = accent.unwrap_or(blue::VIOLET);
    egui::Frame::new()
        .fill(blue::CARD_SURFACE.gamma_multiply(0.92))
        .stroke(Stroke::new(
            1.0_f32,
            edge.gamma_multiply(if accent.is_some() { 1.0 } else { 0.7 }),
        ))
        .corner_radius(RADIUS)
        .shadow(egui::Shadow {
            blur: 30,
            color: edge.gamma_multiply(0.34),
            ..page_kit::glow(edge)
        })
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
}

/// A rounded rect shaded from `from` on the left to `to` on the right. One
/// mesh, so no seam shows where shapes would meet, faded or not.
pub(crate) fn paint_pill(painter: &egui::Painter, rect: Rect, from: Color32, to: Color32) {
    let radius = f32::from(CONTROL_RADIUS)
        .min(rect.width() / 2.0)
        .min(rect.height() / 2.0);
    let colour = |x: f32| {
        let along = ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * along) as u8;
        Color32::from_rgba_premultiplied(
            mix(from.r(), to.r()),
            mix(from.g(), to.g()),
            mix(from.b(), to.b()),
            mix(from.a(), to.a()),
        )
    };
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), colour(rect.center().x));
    // The four corners, clockwise from the top left, each a quarter turn.
    let corners = [
        (pos2(rect.left() + radius, rect.top() + radius), 180.0_f32),
        (pos2(rect.right() - radius, rect.top() + radius), 270.0),
        (pos2(rect.right() - radius, rect.bottom() - radius), 0.0),
        (pos2(rect.left() + radius, rect.bottom() - radius), 90.0),
    ];
    for (centre, start) in corners {
        for step in 0..=6 {
            let angle = (start + 15.0 * step as f32).to_radians();
            let at = centre + radius * vec2(angle.cos(), angle.sin());
            mesh.colored_vertex(at, colour(at.x));
        }
    }
    let edge = mesh.vertices.len() as u32 - 1;
    for index in 1..=edge {
        mesh.add_triangle(0, index, if index == edge { 1 } else { index + 1 });
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn button(
    ui: &mut egui::Ui,
    icon: Option<IconPainter<'_>>,
    label: &str,
    primary: bool,
) -> egui::Response {
    let font = egui::FontId::proportional(BODY);
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, blue::PRIMARY_TEXT);
    let icon_room = if icon.is_some() { 32.0 } else { 0.0 };
    let size = vec2(
        (text.size().x + icon_room + 40.0).max(140.0),
        TARGET.max(text.size().y + 16.0),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let lit = ui
        .ctx()
        .animate_bool(response.id, response.hovered() || response.has_focus());
    let painter = ui.painter();
    let fade = |colour: Color32| {
        if enabled {
            colour
        } else {
            colour.gamma_multiply(0.35)
        }
    };
    if primary {
        if enabled {
            painter.add(page_kit::glow(blue::VIOLET).as_shape(rect, CONTROL_RADIUS));
        }
        paint_pill(
            painter,
            rect,
            fade(blue::PRIMARY_ACTION),
            fade(Color32::from_rgb(0x6f, 0x3f, 0xd8)),
        );
    } else {
        if enabled {
            painter.add(page_kit::glow(blue::PRIMARY_ACTION).as_shape(rect, CONTROL_RADIUS));
        }
        painter.rect_filled(rect, CONTROL_RADIUS, fade(blue::CARD_SURFACE_TOP));
    }
    let edge = if primary { blue::CYAN } else { blue::VIOLET };
    painter.rect_stroke(
        rect,
        CONTROL_RADIUS,
        Stroke::new(1.0 + lit, fade(edge.lerp_to_gamma(blue::CYAN, lit))),
        egui::StrokeKind::Inside,
    );
    let width = text.size().x + icon_room;
    let left = rect.center().x - width / 2.0;
    if let Some(icon) = icon {
        icon(
            painter,
            Rect::from_center_size(pos2(left + 12.0, rect.center().y), vec2(22.0, 22.0)),
            fade(blue::PRIMARY_TEXT),
        );
    }
    painter.galley_with_override_text_color(
        pos2(left + icon_room, rect.center().y - text.size().y / 2.0),
        text,
        fade(blue::PRIMARY_TEXT),
    );
    super::theme::paint_focus_ring(ui, &response, rect, f32::from(CONTROL_RADIUS));
    response
}

/// A right-pointing arrow, painted: the bundled fonts have no arrow glyph.
pub(crate) fn arrow(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(28.0, 26.0), Sense::hover());
    let y = rect.center().y;
    let stroke = Stroke::new(2.5_f32, blue::CYAN);
    let tip = pos2(rect.right() - 2.0, y);
    ui.painter()
        .line_segment([pos2(rect.left() + 2.0, y), tip], stroke);
    for dy in [-7.0, 7.0] {
        ui.painter()
            .line_segment([pos2(tip.x - 8.0, y + dy), tip], stroke);
    }
}

/// The one main action on a surface: blue to violet, glowing.
pub(crate) fn primary_button(
    ui: &mut egui::Ui,
    icon: Option<IconPainter<'_>>,
    label: &str,
) -> egui::Response {
    button(ui, icon, label, true)
}

/// The same main action at a set size, for a label that may wrap.
pub(crate) fn primary_fill(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    label: egui::RichText,
) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.add(page_kit::glow(blue::VIOLET).as_shape(rect, CONTROL_RADIUS));
        paint_pill(
            painter,
            rect,
            blue::PRIMARY_ACTION,
            Color32::from_rgb(0x6f, 0x3f, 0xd8),
        );
    }
    ui.put(
        rect,
        egui::Button::new(label.color(blue::PRIMARY_TEXT))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, blue::CYAN))
            .corner_radius(CONTROL_RADIUS)
            .min_size(size)
            .wrap(),
    )
}

pub(crate) fn outline_button(
    ui: &mut egui::Ui,
    icon: Option<IconPainter<'_>>,
    label: &str,
) -> egui::Response {
    button(ui, icon, label, false)
}

/// A real number with its word, and an icon in the accent colour.
pub(crate) fn stat_tile(
    ui: &mut egui::Ui,
    icon: IconPainter<'_>,
    value: &str,
    label: &str,
    accent: Color32,
) -> egui::Response {
    egui::Frame::new()
        .fill(blue::CARD_SURFACE_TOP)
        .stroke(Stroke::new(1.0_f32, accent.gamma_multiply(0.9)))
        .shadow(page_kit::glow(accent))
        .corner_radius(CONTROL_RADIUS)
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            // Equal widths when laid out in a grid.
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                icon(ui.painter(), rect, accent);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(
                        egui::RichText::new(value)
                            .size(H3)
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    );
                    ui.label(
                        egui::RichText::new(label)
                            .size(SMALL)
                            .color(blue::SECONDARY_TEXT),
                    );
                });
            });
        })
        .response
}

/// A section's icon and title, with an optional "See All". True when that was
/// clicked.
pub(crate) fn section_heading(
    ui: &mut egui::Ui,
    icon: Option<IconPainter<'_>>,
    title: &str,
    see_all: bool,
) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        if let Some(icon) = icon {
            let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
            icon(ui.painter(), rect, blue::CYAN);
        }
        ui.label(
            egui::RichText::new(title)
                .size(H2)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
        if see_all {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clicked = ui
                    .link(
                        egui::RichText::new("See All \u{bb}")
                            .size(SMALL)
                            .color(blue::ACCENT),
                    )
                    .clicked();
            });
        }
    });
    clicked
}

/// Mr Wizzy's line along the bottom of a page, with an optional action. True
/// when the action was clicked. The words must come from real data.
pub(crate) fn wiz_panel(
    ui: &mut egui::Ui,
    mascot: Option<egui::TextureId>,
    words: &str,
    action: Option<&str>,
) -> bool {
    let mut clicked = false;
    egui::Frame::new()
        .fill(blue::CARD_SURFACE_TOP)
        .stroke(Stroke::new(1.0_f32, blue::CYAN.gamma_multiply(0.6)))
        .corner_radius(24)
        .shadow(page_kit::glow(blue::CYAN))
        .inner_margin(egui::Margin::symmetric(16, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(texture) = mascot {
                    ui.add(egui::Image::new((texture, vec2(56.0, 56.0))));
                }
                page_kit::status_chip(ui, "Mr Wizzy", page_kit::Chip::Neutral);
                let text = egui::Label::new(egui::RichText::new(words).size(BODY)).wrap();
                // Alone, the words sit level with his name; with a button
                // they stack above it.
                match action {
                    None => {
                        ui.add(text);
                    }
                    Some(action) => {
                        ui.vertical(|ui| {
                            ui.add(text);
                            clicked = ui.button(action).clicked();
                        });
                    }
                }
            });
        });
    clicked
}

//! The shared page kit for EmuWiz Blue. Every redesigned page is built from
//! these, so all pages share one look: readable type, large targets, layouts
//! that fill the width and wrap (they reflow at 150-200% scale instead of
//! clipping). Warnings stay at the action: put them in the page, never in an
//! [`advanced_section`].
//!
//! Type scale (Blue sets these text styles; use `RichText::size` only for
//! these tokens): [`H1`] page title, [`H2`] section, [`H3`] card title,
//! [`BODY`] reading text, [`SMALL`] subtitles and dates.
use eframe::egui;

use super::theme::blue;

pub(crate) const H1: f32 = 34.0;
pub(crate) const H2: f32 = 26.0;
pub(crate) const H3: f32 = 21.0;
pub(crate) const BODY: f32 = 19.0;
pub(crate) const SMALL: f32 = 16.0;
/// Every button, row and tile target is at least this tall.
pub(crate) const TARGET: f32 = 48.0;
pub(crate) const GAP: f32 = 14.0;

/// A page's title, a one-line subtitle and an optional primary action on the
/// right. Returns true when the action was clicked.
pub(crate) fn page_header(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    primary: Option<&str>,
) -> bool {
    let mut clicked = false;
    page_header_with(ui, title, subtitle, |ui| {
        if let Some(label) = primary {
            clicked = primary_button(ui, label).clicked();
        }
    });
    clicked
}

/// Like [`page_header`], with `right` drawn right-aligned on the title row
/// (a menu button, say) at no extra height.
pub(crate) fn page_header_with(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    right: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_wrapped(|ui| {
        ui.vertical(|ui| {
            let heading = ui.label(
                egui::RichText::new(title)
                    .size(H1)
                    .strong()
                    .color(blue::PRIMARY_TEXT),
            );
            // Painted in the gap under the title, so no page gets taller.
            paint_accent_rule(
                ui.painter(),
                egui::Rect::from_min_size(heading.rect.left_bottom(), egui::vec2(140.0, 3.0)),
            );
            if !subtitle.is_empty() {
                ui.label(
                    egui::RichText::new(subtitle)
                        .size(BODY)
                        .color(blue::SECONDARY_TEXT),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Clear of the page's scroll bar.
            ui.add_space(16.0);
            right(ui);
        });
    });
    ui.add_space(GAP);
}

/// The identity stripe: cyan through violet to magenta.
pub(crate) fn paint_accent_rule(painter: &egui::Painter, rect: egui::Rect) {
    let stops = [blue::CYAN, blue::VIOLET, blue::MAGENTA];
    paint_gradient(painter, rect, &stops);
}

/// A left-to-right gradient through `stops` (at least two).
pub(crate) fn paint_gradient(painter: &egui::Painter, rect: egui::Rect, stops: &[egui::Color32]) {
    let mut mesh = egui::Mesh::default();
    let step = rect.width() / (stops.len().saturating_sub(1).max(1)) as f32;
    for (index, colour) in stops.iter().enumerate() {
        let x = rect.left() + step * index as f32;
        mesh.colored_vertex(egui::pos2(x, rect.top()), *colour);
        mesh.colored_vertex(egui::pos2(x, rect.bottom()), *colour);
    }
    for index in 0..stops.len().saturating_sub(1) as u32 {
        let base = index * 2;
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base + 2, base + 1, base + 3);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// The soft coloured light around a panel.
pub(crate) fn glow(colour: egui::Color32) -> egui::Shadow {
    egui::Shadow {
        offset: [0, 4],
        blur: 22,
        spread: 0,
        color: colour.gamma_multiply(0.22),
    }
}

/// A page's banner: title and one line over a lit navy panel, with an
/// optional picture (Mr Wizzy) on the left and the identity stripe on top.
pub(crate) fn hero_banner(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    picture: Option<egui::TextureId>,
) {
    let background = ui.painter().add(egui::Shape::Noop);
    // A short window keeps its room for the page below.
    let short = ui.ctx().screen_rect().height() < 900.0;
    let inner = egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(18, if short { 6 } else { 16 }))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(texture) = picture {
                    let side = if short { 56.0 } else { 76.0 };
                    ui.add(egui::Image::new((texture, egui::vec2(side, side))));
                    ui.add_space(GAP);
                }
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width().min(560.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        egui::RichText::new(title)
                            .size(if short { H2 } else { H1 })
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    );
                    ui.label(
                        egui::RichText::new(subtitle)
                            .size(if short { SMALL } else { BODY })
                            .color(blue::BODY_TEXT),
                    );
                });
            });
        });
    let rect = inner.response.rect;
    ui.painter().set(
        background,
        egui::epaint::RectShape::new(
            rect,
            14,
            blue::CARD_SURFACE_TOP,
            egui::Stroke::new(1.0_f32, blue::VIOLET.gamma_multiply(0.6)),
            egui::StrokeKind::Inside,
        ),
    );
    // The scene takes what the words leave free on the right. It starts
    // past the words, so nothing is covered.
    let words_end = rect.left() + 640.0;
    if rect.right() - words_end > 180.0 {
        let area = egui::Rect::from_min_max(egui::pos2(words_end, rect.top() + 1.0), rect.max);
        let mut scene = ui.new_child(egui::UiBuilder::new().max_rect(area));
        scene.set_clip_rect(ui.clip_rect());
        super::scene_art::paint_banner_art(&scene, area);
    }
    paint_accent_rule(
        ui.painter(),
        egui::Rect::from_min_size(
            rect.min + egui::vec2(14.0, 0.0),
            egui::vec2((rect.width() - 28.0).max(0.0), 3.0),
        ),
    );
    ui.add_space(GAP);
}

/// A section heading inside a page.
pub(crate) fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(GAP);
    ui.label(
        egui::RichText::new(text)
            .size(H2)
            .strong()
            .color(blue::PRIMARY_TEXT),
    );
    ui.add_space(6.0);
}

pub(crate) fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(BODY).strong())
            .fill(blue::PRIMARY_ACTION)
            .corner_radius(10)
            .min_size(egui::vec2(140.0, TARGET)),
    )
}

pub(crate) fn secondary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(BODY))
            .fill(blue::RAISED_SURFACE)
            .stroke(egui::Stroke::new(1.0_f32, blue::BORDER_STRONG))
            .corner_radius(10)
            .min_size(egui::vec2(120.0, TARGET)),
    )
}

/// The page's action bar: one primary and any number of secondary buttons,
/// wrapping onto a second line when narrow. Returns the index clicked, the
/// primary being index 0 and the secondaries following in order.
pub(crate) fn action_bar(ui: &mut egui::Ui, primary: &str, secondary: &[&str]) -> Option<usize> {
    action_bar_with(ui, primary, true, true, secondary)
}

/// `action_bar` where the primary and the secondaries can be switched off
/// separately (for example Apply waits for a selection while Select all does not).
pub(crate) fn action_bar_with(
    ui: &mut egui::Ui,
    primary: &str,
    primary_enabled: bool,
    secondary_enabled: bool,
    secondary: &[&str],
) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
        if ui
            .add_enabled_ui(primary_enabled, |ui| primary_button(ui, primary))
            .inner
            .clicked()
        {
            clicked = Some(0);
        }
        for (index, label) in secondary.iter().enumerate() {
            if ui
                .add_enabled_ui(secondary_enabled, |ui| secondary_button(ui, label))
                .inner
                .clicked()
            {
                clicked = Some(index + 1);
            }
        }
    });
    clicked
}

/// A framed card that fills the width it is given.
pub(crate) fn card_frame<R>(
    ui: &mut egui::Ui,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(blue::CARD_SURFACE)
        .stroke(egui::Stroke::new(1.0_f32, blue::BORDER_SUBTLE))
        .corner_radius(12)
        .shadow(glow(blue::VIOLET))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
}

/// How many columns of at least `min_width` fit in `width`.
pub(crate) fn columns_for(width: f32, min_width: f32) -> usize {
    (((width + GAP) / (min_width + GAP)).floor() as usize).max(1)
}

/// A grid of `count` cards that fills the width: as many columns as fit at
/// `min_width` each, wrapping to fewer (down to one) when the page is narrow
/// or the scale is large. `cell` draws item `index` inside its own card.
pub(crate) fn card_grid(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    min_width: f32,
    count: usize,
    mut cell: impl FnMut(&mut egui::Ui, usize),
) {
    let width = ui.available_width();
    let columns = columns_for(width, min_width).min(count.max(1));
    let cell_width = (width - GAP * (columns as f32 - 1.0)) / columns as f32;
    let id = ui.make_persistent_id(id);
    let mut index = 0;
    while index < count {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for column in 0..columns {
                if index + column >= count {
                    break;
                }
                ui.push_id((id, index + column), |ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(cell_width, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(cell_width);
                            card_frame(ui, |ui| cell(ui, index + column));
                        },
                    );
                });
            }
        });
        ui.add_space(GAP - 4.0);
        index += columns;
    }
}

/// Paints an icon into a square, in a colour.
pub(crate) type IconPainter<'a> = &'a dyn Fn(&egui::Painter, egui::Rect, egui::Color32);

/// What a [`list_row`] shows.
pub(crate) struct ListRow<'a> {
    pub name: &'a str,
    pub subtitle: &'a str,
    /// A date or other short trailing fact; empty for none.
    pub date: &'a str,
    /// Button labels, right-aligned; the first is drawn as primary.
    pub actions: &'a [&'a str],
    /// Paints the leading icon in a 28 px square.
    pub icon: Option<IconPainter<'a>>,
}

/// One row: icon, name with a subtitle under it, date, action buttons. Wraps
/// the buttons below the text when narrow. Returns the action index clicked.
pub(crate) fn list_row(ui: &mut egui::Ui, row: &ListRow<'_>) -> Option<usize> {
    let mut clicked = None;
    card_frame(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(12.0, 8.0);
            if let Some(icon) = row.icon {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::hover());
                icon(ui.painter(), rect, blue::ACCENT);
            }
            ui.vertical(|ui| {
                ui.set_min_width(180.0);
                ui.label(
                    egui::RichText::new(row.name)
                        .size(H3)
                        .strong()
                        .color(blue::PRIMARY_TEXT),
                );
                if !row.subtitle.is_empty() {
                    ui.label(
                        egui::RichText::new(row.subtitle)
                            .size(SMALL)
                            .color(blue::SECONDARY_TEXT),
                    );
                }
            });
            if !row.date.is_empty() {
                ui.label(
                    egui::RichText::new(row.date)
                        .size(SMALL)
                        .color(blue::DIM_TEXT),
                );
            }
            for (index, label) in row.actions.iter().enumerate() {
                let response = if index == 0 {
                    primary_button(ui, label)
                } else {
                    secondary_button(ui, label)
                };
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        });
    });
    ui.add_space(8.0);
    clicked
}

/// A collapsed-by-default section for filesystem paths and long technical
/// explanations. Never put a warning the person must see in here.
pub(crate) fn advanced_section<R>(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    egui::CollapsingHeader::new(
        egui::RichText::new("Advanced")
            .size(BODY)
            .color(blue::SECONDARY_TEXT),
    )
    .id_salt(id)
    .default_open(false)
    .show(ui, add)
    .body_returned
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chip {
    Good,
    Attention,
    Problem,
    Neutral,
}

/// A rounded status chip: always a word, never colour alone.
pub(crate) fn status_chip(ui: &mut egui::Ui, text: &str, tone: Chip) -> egui::Response {
    let colour = match tone {
        Chip::Good => blue::OK,
        Chip::Attention => blue::WARN,
        Chip::Problem => blue::BAD,
        Chip::Neutral => blue::SECONDARY_TEXT,
    };
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.0_f32, colour.gamma_multiply(0.7)))
        .corner_radius(14)
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(SMALL).strong().color(colour));
        })
        .response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_wrap_to_one_at_large_scale() {
        // A 1920 window at 80% leaves ~2000 logical points of page: many columns.
        assert_eq!(columns_for(2000.0, 360.0), 5);
        // At 200% the same screen is ~800 points: two columns, then one.
        assert_eq!(columns_for(800.0, 360.0), 2);
        assert_eq!(columns_for(300.0, 360.0), 1);
    }

    #[test]
    fn type_scale_is_ordered_and_targets_are_large() {
        const { assert!(H1 > H2 && H2 > H3 && H3 > BODY && BODY > SMALL) };
        const { assert!(TARGET >= 44.0 && BODY >= 18.0) };
    }
}

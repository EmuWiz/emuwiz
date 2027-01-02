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
    painter.add(gradient_shape(rect, stops));
}

/// The shape [`paint_gradient`] paints, to put into a reserved layer slot.
pub(crate) fn gradient_shape(rect: egui::Rect, stops: &[egui::Color32]) -> egui::Shape {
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
    egui::Shape::mesh(mesh)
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
    hero_banner_art(ui, title, subtitle, picture, None);
}

/// [`hero_banner`] with a page picture: a painted scene (one file per page,
/// left ~45% left quiet for the words) right-aligned over at least 55% of the
/// banner and faded into the panel. `None` (still decoding, or no picture)
/// keeps the drawn scene, so the banner is never empty.
pub(crate) fn hero_banner_art(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    picture: Option<egui::TextureId>,
    art: Option<&egui::TextureHandle>,
) {
    let background = ui.painter().add(egui::Shape::Noop);
    let art_slot = ui.painter().add(egui::Shape::Noop);
    // Reserved before the words are drawn, so the fade lies under them.
    let fade_slot = ui.painter().add(egui::Shape::Noop);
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
    if let Some(texture) = art {
        let size = texture.size_vec2();
        // The banner is short: show most of the picture's height (its
        // subject sits in the middle) and give it at least ~30% of the width.
        let natural = rect.height() * size.x / size.y;
        let shown = (natural / 0.72).max(rect.width() * 0.3).min(rect.width());
        let image =
            egui::Rect::from_min_max(egui::pos2(rect.right() - shown, rect.top()), rect.max);
        let span = (rect.height() / (shown * size.y / size.x)).min(1.0);
        let top = (0.46 - span / 2.0).clamp(0.0, 1.0 - span);
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(1.0, top + span));
        let corners = egui::CornerRadius {
            nw: 0,
            sw: 0,
            ..egui::CornerRadius::same(14)
        };
        let painter = ui.painter().clone();
        let picture = egui::epaint::RectShape::filled(image, corners, egui::Color32::WHITE)
            .with_texture(texture.id(), uv);
        painter.set(art_slot, picture);
        // Soften the picture's left edge into the panel.
        let fade = egui::Rect::from_min_max(
            image.min,
            egui::pos2(image.left() + image.width() * 0.4, image.bottom()),
        );
        let base = blue::CARD_SURFACE_TOP;
        painter.set(
            fade_slot,
            gradient_shape(
                fade,
                &[base, base.gamma_multiply(0.72), egui::Color32::TRANSPARENT],
            ),
        );
    }
    // The drawn scene takes what the words leave free on the right when
    // there is no picture. It starts past the words, so nothing is covered.
    let words_end = rect.left() + 640.0;
    if art.is_none() && rect.right() - words_end > 180.0 {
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

/// The words that mark where a result's long account starts. Composers write
/// the summary and the next step first, then this, then the full wording.
pub(crate) const DETAILS_MARK: &str =
    archivefs_core::dat::rom_organisation::game_rename::DETAILS_MARK;

/// A result message as (summary and next step, folded technical details).
/// Further marks inside the details become line breaks.
pub(crate) fn split_details(message: &str) -> (&str, Option<String>) {
    match message.split_once(DETAILS_MARK) {
        Some((summary, details)) => (
            summary.trim_end(),
            Some(details.replace(DETAILS_MARK, "\n").trim().to_string()),
        ),
        None => (message, None),
    }
}

/// Shows a result: its summary at reading size, the technical details folded
/// under a header that is closed until asked for.
pub(crate) fn result_with_details(ui: &mut egui::Ui, message: &str, id_salt: &str) {
    let (summary, details) = split_details(message);
    ui.label(egui::RichText::new(summary).size(BODY));
    if let Some(details) = details {
        egui::CollapsingHeader::new("Technical details")
            .id_salt(id_salt)
            .show(ui, |ui| {
                ui.label(egui::RichText::new(details).size(SMALL));
            });
    }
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

/// A line of text that wraps inside the room it has, even when it holds a
/// long word with no spaces (a folder path): such a word is broken at the
/// edge instead of making the whole page wider than the window.
pub(crate) fn wrapping_text(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    colour: egui::Color32,
    strong: bool,
) -> egui::Response {
    let width = ui.available_width().max(1.0);
    let font = egui::FontId::proportional(size);
    let longest = text
        .split_whitespace()
        .map(|word| {
            ui.painter()
                .layout_no_wrap(word.to_owned(), font.clone(), colour)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max);
    let colour = if strong {
        ui.visuals().strong_text_color()
    } else {
        colour
    };
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font,
            color: colour,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: usize::MAX,
        break_anywhere: longest > width,
        overflow_character: None,
    };
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    ui.painter().galley(rect.min, galley, colour);
    response
}

/// A card that is much taller than its neighbours (one opened to show its
/// details) is not a reason to stretch the neighbours.
const OPENED_CARD_RATIO: f32 = 1.5;

/// The height the cards of one row share, from what each measured last frame
/// (0 when not measured yet). Cards of similar height are made equal; a card
/// more than [`OPENED_CARD_RATIO`] times the shortest is left to grow alone,
/// so one opened card never makes the whole row tall.
pub(crate) fn common_row_height(measured: &[f32]) -> f32 {
    let known = || measured.iter().copied().filter(|height| *height > 0.0);
    let Some(shortest) = known().reduce(f32::min) else {
        return 0.0;
    };
    known()
        .filter(|height| *height <= shortest * OPENED_CARD_RATIO)
        .fold(0.0_f32, f32::max)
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
    cell: impl FnMut(&mut egui::Ui, usize),
) {
    let width = ui.available_width();
    card_grid_within(ui, id, min_width, width, count, cell);
}

/// [`card_grid`] laid out for a width the caller measured, not whatever the ui
/// offers now: a widget drawn earlier on the page that ran past the edge
/// makes the ui offer more than the window has.
pub(crate) fn card_grid_within(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    min_width: f32,
    width: f32,
    count: usize,
    mut cell: impl FnMut(&mut egui::Ui, usize),
) {
    let columns = columns_for(width, min_width).min(count.max(1));
    let cell_width = (width - GAP * (columns as f32 - 1.0)) / columns as f32;
    let id = ui.make_persistent_id(id);
    let mut index = 0;
    while index < count {
        // Every card in a row is as tall as the tallest, from each card's own
        // content measured on the previous frame (so a shorter card shrinks
        // the row back).
        let measured: Vec<f32> = (0..columns)
            .map(|column| {
                ui.ctx()
                    .data(|d| d.get_temp::<f32>(id.with(("card-height", index + column))))
                    .unwrap_or(0.0)
            })
            .collect();
        let row_height = common_row_height(&measured);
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
                            card_frame(ui, |ui| {
                                ui.set_min_height(row_height);
                                let natural = ui.scope(|ui| cell(ui, index + column));
                                let key = id.with(("card-height", index + column));
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(key, natural.response.rect.height());
                                });
                            });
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

/// Where a chip of natural width `needed` goes on a wrapping row that has
/// `remaining` left on this line and `row` in total.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ChipFit {
    /// Start a new line first, so the chip is never squeezed into the scrap
    /// of space left at the end of the current one.
    pub new_row: bool,
    /// The width the chip may take; shorter than `needed` only when it is
    /// wider than a whole row (its text is then shortened, full text on hover).
    pub width: f32,
}

/// The least room in which a chip's text goes on over more lines.
const CHIP_WRAP_MIN: f32 = 160.0;

/// The narrowest a chip is ever made, so a tiny row cannot make it a sliver.
const CHIP_FLOOR: f32 = 64.0;

pub(crate) fn fit_chip(needed: f32, remaining: f32, row: f32) -> ChipFit {
    let row = row.max(CHIP_FLOOR);
    if needed <= remaining {
        ChipFit {
            new_row: false,
            width: needed,
        }
    } else if needed <= row {
        ChipFit {
            new_row: true,
            width: needed,
        }
    } else {
        ChipFit {
            new_row: true,
            width: row,
        }
    }
}

/// Applies [`fit_chip`] to the current wrapping row and returns the width
/// the chip may take (`None` outside a wrapping row: no limit is imposed).
pub(crate) fn place_chip(ui: &mut egui::Ui, needed: f32) -> Option<f32> {
    if !(ui.layout().main_wrap && ui.layout().is_horizontal()) {
        return None;
    }
    // `available_width` is the whole row's in a wrapping layout, also when
    // most of it is taken: with it no chip ever moved to the next line.
    let left = ui.available_size_before_wrap().x;
    let fit = fit_chip(needed, left, ui.max_rect().width());
    if fit.new_row {
        ui.end_row();
    }
    Some(fit.width)
}

/// The natural width of one line of chip text.
pub(crate) fn chip_text_width(ui: &egui::Ui, text: &egui::RichText) -> f32 {
    let galley = egui::WidgetText::from(text.clone()).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    galley.size().x
}

/// A rounded status chip: always a word, never colour alone. On a wrapping
/// row it moves to the next line when it does not fit, and text wider than the
/// whole row goes on over more lines, so nothing important is hidden. Only a
/// place too narrow for words ([`CHIP_WRAP_MIN`]) shortens it, with the full
/// text on hover, so it never turns into a vertical column of letters.
pub(crate) fn status_chip(ui: &mut egui::Ui, text: &str, tone: Chip) -> egui::Response {
    let colour = match tone {
        Chip::Good => blue::OK,
        Chip::Attention => blue::WARN,
        Chip::Problem => blue::BAD,
        Chip::Neutral => blue::SECONDARY_TEXT,
    };
    const SIDE_MARGIN: f32 = 12.0;
    let rich = egui::RichText::new(text).size(SMALL).strong().color(colour);
    let needed = chip_text_width(ui, &rich) + 2.0 * SIDE_MARGIN + 2.0;
    let limit =
        place_chip(ui, needed).or_else(|| ui.layout().is_vertical().then(|| ui.available_width()));
    let wrap = limit.is_some_and(|limit| needed > limit && limit >= CHIP_WRAP_MIN);
    let response = egui::Frame::new()
        .fill(colour.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.0_f32, colour.gamma_multiply(0.7)))
        .corner_radius(14)
        .inner_margin(egui::Margin::symmetric(SIDE_MARGIN as i8, 5))
        .show(ui, |ui| {
            if let Some(limit) = limit {
                ui.set_max_width((limit - 2.0 * SIDE_MARGIN - 2.0).max(1.0));
            }
            if wrap {
                ui.vertical(|ui| ui.add(egui::Label::new(rich).wrap()));
            } else {
                ui.add(egui::Label::new(rich).truncate());
            }
        })
        .response;
    if !wrap && limit.is_some_and(|limit| needed > limit) {
        return response.on_hover_text(text);
    }
    response
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_result_splits_into_a_summary_and_folded_details() {
        let (summary, details) = split_details(
            "Partly undone: 34 of 114 games are back. Press Undo again. Technical details: Step 2 of 12: paused. Technical details: 3 lists left.",
        );
        assert_eq!(
            summary,
            "Partly undone: 34 of 114 games are back. Press Undo again."
        );
        assert_eq!(
            details.as_deref(),
            Some("Step 2 of 12: paused.\n3 lists left.")
        );
        assert_eq!(split_details("All done."), ("All done.", None));
    }

    #[test]
    fn a_long_path_wraps_inside_its_room_instead_of_widening_the_page() {
        let context = egui::Context::default();
        let mut measured = Vec::new();
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(300.0, 2000.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        let words = "The safety copy needs about 17 MB free, in \
                            /mnt/some-long-drive-name/library-folder-with-a-long-name/data (62 GB is free).";
                        measured.push(wrapping_text(ui, words, 14.0, egui::Color32::WHITE, false).rect);
                    },
                );
            });
        });
        let rect = measured[0];
        assert!(
            rect.width() <= 301.0,
            "text is {} px wide in 300",
            rect.width()
        );
        assert!(rect.height() > 30.0, "it wrapped onto several rows");
    }

    #[test]
    fn one_opened_card_does_not_make_the_whole_row_tall() {
        // Three closed cards of about 140 px and one opened to 520 px.
        assert_eq!(common_row_height(&[140.0, 520.0, 150.0, 140.0]), 150.0);
        // Similar cards still share the tallest height, so a row looks even.
        assert_eq!(common_row_height(&[140.0, 170.0, 150.0]), 170.0);
        // Nothing measured yet: no minimum.
        assert_eq!(common_row_height(&[0.0, 0.0]), 0.0);
        assert_eq!(common_row_height(&[]), 0.0);
        // Unmeasured neighbours are ignored.
        assert_eq!(common_row_height(&[0.0, 200.0]), 200.0);
    }

    use super::*;

    /// A chip drawn in a place `width` wide (the way a card gives room; a
    /// bare `set_max_width` does not limit what a widget may use).
    fn chip_in(
        width: f32,
        wrapping: bool,
        text: &str,
    ) -> (egui::Rect, Vec<egui::epaint::ClippedShape>) {
        let context = egui::Context::default();
        let mut rect = egui::Rect::NOTHING;
        let out = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 2000.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        if wrapping {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Before");
                                rect = status_chip(ui, text, Chip::Attention).rect;
                            });
                        } else {
                            rect = status_chip(ui, text, Chip::Attention).rect;
                        }
                    },
                );
            });
        });
        (rect, out.shapes)
    }

    #[test]
    fn a_long_status_is_shown_whole_over_more_lines() {
        // A card's width at 1280 and at 1024, and a wrapping row in it.
        for (width, wrapping) in [(560.0, false), (340.0, false), (340.0, true)] {
            let text = "Not in use: the folder at this place is not the one you confirmed, so its games keep the system EmuWiz finds";
            let (rect, shapes) = chip_in(width, wrapping, text);
            assert!(
                rect.width() <= width + 1.0,
                "{} in {width} (wrapping {wrapping})",
                rect.width()
            );
            // More than one line, whatever the font size: compared with the
            // same chip holding a short word, not with a fixed pixel count.
            let (one_line, _) = chip_in(width, wrapping, "Ready");
            assert!(
                rect.height() > one_line.height() * 1.5,
                "{} high, a short chip is {}",
                rect.height(),
                one_line.height()
            );
            let out_shapes = shapes;
            let whole = out_shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(drawn) => drawn.galley.text() == text && !drawn.galley.elided,
                _ => false,
            });
            assert!(whole, "the whole sentence is drawn at {width}");
        }
    }

    /// Several chips in one card: what does not fit goes to the next line, and
    /// none runs out of the card and pushes its neighbours off the page.
    #[test]
    fn many_chips_stay_inside_their_card() {
        let context = egui::Context::default();
        let width = 396.0;
        let mut rects: Vec<egui::Rect> = Vec::new();
        let mut left = 0.0;
        let _ = context.run(egui::RawInput::default(), |context| {
            rects.clear();
            egui::CentralPanel::default().show(context, |ui| {
                left = ui.max_rect().left();
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 2000.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for words in [
                                "1,234 content-verified",
                                "123 awaiting first check",
                                "567 to be checked again",
                                "3 cannot be reached",
                                "52 no catalogue match",
                                "11 not confirmed",
                            ] {
                                rects.push(status_chip(ui, words, Chip::Neutral).rect);
                            }
                        });
                    },
                );
            });
        });
        assert_eq!(rects.len(), 6);
        for rect in &rects {
            assert!(rect.right() <= left + width + 1.0, "{rect:?}");
        }
        assert!(
            rects[5].top() >= rects[0].bottom(),
            "more than one line: {rects:?}"
        );
        for (index, a) in rects.iter().enumerate() {
            for b in &rects[index + 1..] {
                assert!(!a.shrink(0.5).intersects(b.shrink(0.5)), "{a:?} on {b:?}");
            }
        }
    }

    #[test]
    fn a_chip_that_fits_stays_on_the_line() {
        assert_eq!(
            fit_chip(120.0, 200.0, 320.0),
            ChipFit {
                new_row: false,
                width: 120.0
            }
        );
    }

    #[test]
    fn a_chip_that_does_not_fit_the_line_moves_down_instead_of_squeezing() {
        // 260 wide with 90 left on a 320 row: next line, whole text kept.
        assert_eq!(
            fit_chip(260.0, 90.0, 320.0),
            ChipFit {
                new_row: true,
                width: 260.0
            }
        );
    }

    #[test]
    fn a_chip_wider_than_a_whole_row_is_limited_to_the_row() {
        assert_eq!(
            fit_chip(500.0, 90.0, 320.0),
            ChipFit {
                new_row: true,
                width: 320.0
            }
        );
        // A tiny row still leaves a usable chip.
        assert_eq!(fit_chip(500.0, 10.0, 20.0).width, CHIP_FLOOR);
    }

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

#[cfg(test)]
mod hero_tests {
    use super::*;

    fn window() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 720.0),
            )),
            ..Default::default()
        }
    }

    /// The banner's height, and the order its shapes are painted in: the
    /// position of the picture's fade and of the first words.
    fn run(with_art: bool) -> (f32, Option<usize>, Option<usize>) {
        let ctx = egui::Context::default();
        let texture = ctx.load_texture(
            "hero-test",
            egui::ColorImage::filled([16, 4], egui::Color32::from_rgb(80, 60, 160)),
            egui::TextureOptions::LINEAR,
        );
        let mut height = 0.0;
        let mut out = (0.0, None, None);
        for _ in 0..2 {
            let full = ctx.run(window(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor().top();
                    let art = with_art.then_some(&texture);
                    hero_banner_art(ui, "Save Centre", "Your saves in one place.", None, art);
                    height = ui.cursor().top() - before;
                });
            });
            let shapes: Vec<_> = full.shapes.iter().map(|clipped| &clipped.shape).collect();
            let fade = shapes
                .iter()
                .position(|shape| matches!(shape, egui::Shape::Mesh(mesh) if mesh.texture_id == egui::TextureId::default() && mesh.vertices.len() == 6));
            let words = shapes
                .iter()
                .position(|shape| matches!(shape, egui::Shape::Text(_)));
            out = (height, fade, words);
        }
        out
    }

    /// Without a picture the banner is today's banner, the same size.
    #[test]
    fn no_picture_gives_the_same_banner_as_before() {
        let (none, _, _) = run(false);
        assert!(none > 40.0, "the banner has a height: {none}");
        assert_eq!(run(true).0, none, "a picture does not change the height");
    }

    /// With a picture, the fade into the panel is painted before the words,
    /// so a long subtitle running over it is not dimmed.
    #[test]
    fn with_a_picture_the_words_are_drawn_after_the_fade() {
        let (_, fade, words) = run(true);
        let (fade, words) = (fade.expect("the fade is painted"), words.expect("words"));
        assert!(
            fade < words,
            "fade {fade} must come before the words {words}"
        );
    }
}

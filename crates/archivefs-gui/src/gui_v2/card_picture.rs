//! A small recognisable picture of the kind of memory card, drawn here from
//! plain shapes (no manufacturer images), so a PS1 card, a PS2 card and a
//! Dreamcast VMU can be told apart before any file name is read. The text
//! label always sits beside it.

use archivefs_core::memory_card_manager::CardFormat;
use eframe::egui::{self, Color32, Painter, Rect, Shape, Stroke, Vec2, pos2};

/// Which silhouette a card gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardLook {
    Ps1,
    Ps2,
    Vmu,
    /// Anything else EmuWiz can open: a neutral card.
    Other,
}

impl CardLook {
    pub(super) fn of(format: CardFormat) -> Self {
        match format {
            CardFormat::Ps1Raw
            | CardFormat::Ps1DexDrive
            | CardFormat::Ps1Vgs
            | CardFormat::Ps1Vmp => Self::Ps1,
            CardFormat::Ps2WithEcc | CardFormat::Ps2DataOnly | CardFormat::Pcsx2Folder => Self::Ps2,
            CardFormat::DreamcastVmu => Self::Vmu,
            CardFormat::NotACard => Self::Other,
        }
    }

    /// The text kept beside the picture.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ps1 => "PlayStation memory card",
            Self::Ps2 => "PlayStation 2 memory card",
            Self::Vmu => "Dreamcast VMU",
            Self::Other => "Memory card",
        }
    }
}

const GOLD: Color32 = Color32::from_rgb(214, 170, 60);

/// A card body with its top-left corner cut, as the real cards are.
fn cut_corner_body(painter: &Painter, rect: Rect, fill: Color32, edge: Color32) {
    let cut = rect.width().min(rect.height()) * 0.28;
    let points = vec![
        pos2(rect.left() + cut, rect.top()),
        pos2(rect.right(), rect.top()),
        pos2(rect.right(), rect.bottom()),
        pos2(rect.left(), rect.bottom()),
        pos2(rect.left(), rect.top() + cut),
    ];
    painter.add(Shape::convex_polygon(
        points,
        fill,
        Stroke::new(1.0_f32, edge),
    ));
}

fn contacts(painter: &Painter, body: Rect) {
    let width = body.width() * 0.14;
    let gap = body.width() * 0.07;
    let total = width * 3.0 + gap * 2.0;
    let left = body.center().x - total / 2.0;
    for i in 0..3 {
        let x = left + i as f32 * (width + gap);
        painter.rect_filled(
            Rect::from_min_size(
                pos2(x, body.bottom() - body.height() * 0.2),
                Vec2::new(width, body.height() * 0.16),
            ),
            0.5_f32,
            GOLD,
        );
    }
}

/// Paints `look` filling `rect` (square or taller).
pub(super) fn paint(painter: &Painter, rect: Rect, look: CardLook) {
    match look {
        CardLook::Ps1 => {
            let body = fit(rect, 0.78);
            cut_corner_body(
                painter,
                body,
                Color32::from_rgb(196, 200, 208),
                Color32::from_rgb(120, 126, 138),
            );
            // The label panel.
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(
                        body.left() + body.width() * 0.16,
                        body.top() + body.height() * 0.34,
                    ),
                    pos2(
                        body.right() - body.width() * 0.16,
                        body.top() + body.height() * 0.56,
                    ),
                ),
                1.5_f32,
                Color32::from_rgb(120, 126, 138),
            );
            contacts(painter, body);
        }
        CardLook::Ps2 => {
            let body = fit(rect, 0.72);
            cut_corner_body(
                painter,
                body,
                Color32::from_rgb(34, 42, 78),
                Color32::from_rgb(110, 130, 200),
            );
            // The lighter band across the face.
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(
                        body.left() + body.width() * 0.12,
                        body.top() + body.height() * 0.36,
                    ),
                    pos2(
                        body.right() - body.width() * 0.12,
                        body.top() + body.height() * 0.5,
                    ),
                ),
                1.0_f32,
                Color32::from_rgb(110, 130, 200),
            );
            contacts(painter, body);
        }
        CardLook::Vmu => {
            let body = fit(rect, 0.84);
            painter.rect(
                body,
                body.width() * 0.16,
                Color32::from_rgb(220, 230, 242),
                Stroke::new(1.0_f32, Color32::from_rgb(120, 140, 170)),
                egui::StrokeKind::Inside,
            );
            // The little screen.
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(
                        body.left() + body.width() * 0.16,
                        body.top() + body.height() * 0.12,
                    ),
                    pos2(
                        body.right() - body.width() * 0.16,
                        body.top() + body.height() * 0.42,
                    ),
                ),
                2.0_f32,
                Color32::from_rgb(142, 170, 132),
            );
            // The pad and two buttons.
            let pad = pos2(
                body.left() + body.width() * 0.3,
                body.top() + body.height() * 0.68,
            );
            let arm = body.width() * 0.09;
            let ink = Color32::from_rgb(70, 84, 110);
            painter.rect_filled(
                Rect::from_center_size(pad, Vec2::new(arm * 3.0, arm)),
                0.5_f32,
                ink,
            );
            painter.rect_filled(
                Rect::from_center_size(pad, Vec2::new(arm, arm * 3.0)),
                0.5_f32,
                ink,
            );
            for dx in [0.62, 0.8] {
                painter.circle_filled(
                    pos2(
                        body.left() + body.width() * dx,
                        body.top() + body.height() * 0.68,
                    ),
                    arm * 0.7,
                    ink,
                );
            }
        }
        CardLook::Other => {
            let body = fit(rect, 0.74);
            cut_corner_body(
                painter,
                body,
                Color32::from_rgb(120, 104, 170),
                Color32::from_rgb(180, 170, 220),
            );
            contacts(painter, body);
        }
    }
}

/// A card-shaped box centred in `rect`: `ratio` is width over height.
fn fit(rect: Rect, ratio: f32) -> Rect {
    let side = rect.width().min(rect.height());
    let height = side * 0.92;
    let width = (height * ratio).min(rect.width());
    Rect::from_center_size(rect.center(), Vec2::new(width, height))
}

/// A picture of `look` with its label beside it, for a card's detail view.
pub(super) fn with_label(ui: &mut egui::Ui, look: CardLook, side: f32) {
    ui.horizontal(|ui| {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), egui::Sense::hover());
        paint(ui.painter(), rect, look);
        response.on_hover_text(look.label());
        ui.label(egui::RichText::new(look.label()).strong());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_card_format_gets_the_look_of_its_console() {
        assert_eq!(CardLook::of(CardFormat::Ps1Raw), CardLook::Ps1);
        assert_eq!(CardLook::of(CardFormat::Ps1DexDrive), CardLook::Ps1);
        assert_eq!(CardLook::of(CardFormat::Ps2WithEcc), CardLook::Ps2);
        assert_eq!(CardLook::of(CardFormat::Pcsx2Folder), CardLook::Ps2);
        assert_eq!(CardLook::of(CardFormat::DreamcastVmu), CardLook::Vmu);
        assert_eq!(CardLook::of(CardFormat::NotACard), CardLook::Other);
    }

    #[test]
    fn the_looks_are_told_apart_by_label_and_by_what_is_drawn() {
        let labels =
            [CardLook::Ps1, CardLook::Ps2, CardLook::Vmu, CardLook::Other].map(CardLook::label);
        for (i, a) in labels.iter().enumerate() {
            for b in &labels[i + 1..] {
                assert_ne!(a, b);
            }
        }
        // Each look draws something, and no two looks draw the same thing.
        let mut drawn = Vec::new();
        for look in [CardLook::Ps1, CardLook::Ps2, CardLook::Vmu, CardLook::Other] {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint(
                        ui.painter(),
                        Rect::from_min_size(egui::Pos2::ZERO, Vec2::splat(64.0)),
                        look,
                    );
                });
            });
            let text = format!("{:?}", output.shapes);
            assert!(
                text.contains("Polygon") || text.contains("Rect"),
                "{look:?} drew nothing"
            );
            drawn.push(text);
        }
        for (i, a) in drawn.iter().enumerate() {
            for b in &drawn[i + 1..] {
                assert_ne!(a, b, "two card looks drew the same picture");
            }
        }
    }
}

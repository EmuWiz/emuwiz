//! A small recognisable picture of the kind of memory card, drawn here from
//! plain shapes (no manufacturer images), so a PS1 card, a PS2 card and a
//! Dreamcast VMU can be told apart before any file name is read. The text
//! label always sits beside it.

use archivefs_core::memory_card_manager::CardFormat;
use eframe::egui::{self, Color32, Painter, Rect, Shape, Stroke, Vec2, pos2};

/// Which silhouette a card gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum CardLook {
    Ps1,
    Ps2,
    Vmu,
    /// Anything else EmuWiz can open: a neutral card.
    Other,
    /// Consoles whose cards EmuWiz can show but not open yet.
    GameCube,
    N64Pak,
    Saturn,
    Xbox,
    /// 3DS game cards.
    Handheld,
    Psp,
    Vita,
    /// Amiga / Atari save disks.
    Floppy,
}

impl CardLook {
    /// Every look, for tests.
    #[cfg(test)]
    pub(super) const ALL: [CardLook; 12] = [
        Self::Ps1,
        Self::Ps2,
        Self::Vmu,
        Self::Other,
        Self::GameCube,
        Self::N64Pak,
        Self::Saturn,
        Self::Xbox,
        Self::Handheld,
        Self::Psp,
        Self::Vita,
        Self::Floppy,
    ];

    /// The card an emulator keeps its memory cards on, when that emulator has
    /// one kind only (`None` for RetroArch, which keeps cards of many consoles
    /// and needs the file read to tell them apart).
    pub(super) fn for_emulator(
        emulator: archivefs_core::persistent_state_inventory::StateEmulator,
    ) -> Option<Self> {
        use archivefs_core::persistent_state_inventory::StateEmulator as E;
        match emulator {
            E::DuckStation => Some(Self::Ps1),
            E::Pcsx2 => Some(Self::Ps2),
            E::Flycast => Some(Self::Vmu),
            E::Dolphin => Some(Self::GameCube),
            _ => None,
        }
    }

    /// The look for a console named the way the Save Centre names it
    /// (`None` when there is no recognisable device for it).
    pub(super) fn for_system(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        let has = |word: &str| name.contains(word);
        Some(if has("playstation 2") || has("ps2") {
            Self::Ps2
        } else if has("playstation portable") || has("psp") {
            Self::Psp
        } else if has("vita") {
            Self::Vita
        } else if has("amiga") || has("atari") {
            Self::Floppy
        } else if has("playstation") || has("ps1") || has("psx") {
            Self::Ps1
        } else if has("dreamcast") {
            Self::Vmu
        } else if has("gamecube") {
            Self::GameCube
        } else if has("nintendo 64") || has("n64") {
            Self::N64Pak
        } else if has("saturn") {
            Self::Saturn
        } else if has("xbox") {
            Self::Xbox
        } else if has("3ds") {
            Self::Handheld
        } else {
            return None;
        })
    }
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
            Self::GameCube => "GameCube memory card",
            Self::N64Pak => "Nintendo 64 Controller Pak",
            Self::Saturn => "Saturn backup cartridge",
            Self::Xbox => "Xbox memory unit",
            Self::Handheld => "3DS game card",
            Self::Psp => "PSP memory card",
            Self::Vita => "PS Vita memory card",
            Self::Floppy => "Save disk",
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

/// The original picture of each kind of card (drawn for EmuWiz, transparent,
/// 256 pixels square; the `@2x` files serve every size).
fn artwork_bytes(look: CardLook) -> &'static [u8] {
    match look {
        CardLook::Ps1 => include_bytes!("../../assets/cards/card_ps1@2x.png"),
        CardLook::Ps2 => include_bytes!("../../assets/cards/card_ps2@2x.png"),
        CardLook::Vmu => include_bytes!("../../assets/cards/card_vmu@2x.png"),
        CardLook::GameCube => include_bytes!("../../assets/cards/card_gamecube@2x.png"),
        CardLook::N64Pak => include_bytes!("../../assets/cards/card_n64pak@2x.png"),
        CardLook::Saturn => include_bytes!("../../assets/cards/card_saturn@2x.png"),
        CardLook::Xbox => include_bytes!("../../assets/cards/card_xbox@2x.png"),
        CardLook::Handheld => include_bytes!("../../assets/cards/card_handheld@2x.png"),
        CardLook::Psp => include_bytes!("../../assets/cards/card_psp@2x.png"),
        CardLook::Vita => include_bytes!("../../assets/cards/card_vita@2x.png"),
        CardLook::Floppy => include_bytes!("../../assets/cards/card_floppy@2x.png"),
        CardLook::Other => include_bytes!("../../assets/cards/card_neutral@2x.png"),
    }
}

/// The picture of `look` as a texture, decoded once per window (nine small
/// files). `None` only if a file could not be decoded: the drawn shapes
/// below are then used, so a card is never left blank.
fn texture(ctx: &egui::Context, look: CardLook) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(("card-artwork", look));
    if let Some(handle) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(id)) {
        return handle;
    }
    let handle = image::load_from_memory(artwork_bytes(look))
        .ok()
        .map(|decoded| {
            let rgba = decoded.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            ctx.load_texture(
                format!("card-artwork-{look:?}"),
                egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                egui::TextureOptions::LINEAR,
            )
        });
    ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
    handle
}

/// Paints `look` filling `rect` (square or taller): the card's own picture,
/// or the plain drawn shapes if it cannot be loaded.
pub(super) fn paint(painter: &Painter, rect: Rect, look: CardLook) {
    paint_tinted(painter, rect, look, Color32::WHITE);
}

/// [`paint`], dimmed by `tint` (white is full strength): a card with nothing
/// on it is drawn quieter than one with saves.
pub(super) fn paint_tinted(painter: &Painter, rect: Rect, look: CardLook, tint: Color32) {
    if let Some(handle) = texture(painter.ctx(), look) {
        let side = rect.width().min(rect.height());
        painter.image(
            handle.id(),
            Rect::from_center_size(rect.center(), Vec2::splat(side)),
            Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
            tint,
        );
        return;
    }
    paint_shapes(painter, rect, look);
}

/// The fallback: the card drawn from plain shapes.
fn paint_shapes(painter: &Painter, rect: Rect, look: CardLook) {
    match look {
        CardLook::Ps1 => {
            // Light grey card: cut corner, finger grip, white label, contacts.
            let body = fit(rect, 0.74);
            let dark = Color32::from_rgb(120, 126, 138);
            cut_corner_body(painter, body, Color32::from_rgb(196, 200, 208), dark);
            ridges(painter, part(body, 0.34, 0.07, 0.88, 0.22), 3, dark);
            let label = part(body, 0.1, 0.3, 0.9, 0.7);
            painter.rect_filled(label, 2.0_f32, Color32::from_rgb(244, 245, 248));
            tag(painter, label, "PS1", Color32::from_rgb(70, 74, 88));
            contacts(painter, body);
        }
        CardLook::Ps2 => {
            // Black card with a blue band and a grip.
            let body = fit(rect, 0.7);
            let blue = Color32::from_rgb(80, 120, 230);
            cut_corner_body(
                painter,
                body,
                Color32::from_rgb(22, 24, 34),
                Color32::from_rgb(110, 130, 200),
            );
            ridges(
                painter,
                part(body, 0.34, 0.07, 0.88, 0.22),
                3,
                Color32::from_rgb(90, 96, 120),
            );
            let label = part(body, 0.08, 0.32, 0.92, 0.66);
            painter.rect_filled(label, 2.0_f32, blue);
            tag(painter, label, "PS2", Color32::WHITE);
            contacts(painter, body);
        }
        CardLook::Vmu => {
            // White handheld: connector cap, screen, pad and two buttons.
            let whole = fit(rect, 0.68);
            let grey = Color32::from_rgb(120, 140, 170);
            painter.rect_filled(part(whole, 0.22, 0.0, 0.78, 0.14), 2.0_f32, grey);
            let body = part(whole, 0.0, 0.1, 1.0, 1.0);
            painter.rect(
                body,
                body.width() * 0.18,
                Color32::from_rgb(226, 233, 244),
                Stroke::new(1.0_f32, grey),
                egui::StrokeKind::Inside,
            );
            painter.rect_filled(
                part(body, 0.1, 0.07, 0.9, 0.5),
                3.0_f32,
                Color32::from_rgb(70, 84, 110),
            );
            let screen = part(body, 0.17, 0.11, 0.83, 0.46);
            painter.rect_filled(screen, 1.0_f32, Color32::from_rgb(150, 178, 138));
            tag(painter, screen, "VMU", Color32::from_rgb(44, 66, 44));
            let ink = Color32::from_rgb(70, 84, 110);
            let pad = part(body, 0.14, 0.58, 0.5, 0.84).center();
            let arm = body.width() * 0.1;
            for size in [Vec2::new(arm * 3.0, arm), Vec2::new(arm, arm * 3.0)] {
                painter.rect_filled(Rect::from_center_size(pad, size), 0.5_f32, ink);
            }
            for (x, y) in [(0.66, 0.74), (0.83, 0.64)] {
                let centre = part(body, x, y, x, y).center();
                painter.circle_filled(centre, arm * 0.75, Color32::from_rgb(220, 110, 90));
            }
        }
        CardLook::GameCube => {
            // Small indigo card with a thumb notch and a round label.
            let body = fit(rect, 0.82);
            painter.rect_filled(body, 6.0_f32, Color32::from_rgb(92, 86, 150));
            painter.rect_stroke(
                body,
                6.0_f32,
                Stroke::new(1.0_f32, Color32::from_rgb(170, 165, 215)),
                egui::StrokeKind::Inside,
            );
            painter.rect_filled(
                part(body, 0.32, 0.0, 0.68, 0.1),
                2.0_f32,
                Color32::from_rgb(40, 38, 70),
            );
            let label = part(body, 0.2, 0.18, 0.8, 0.68);
            painter.circle_filled(
                label.center(),
                label.height() * 0.5,
                Color32::from_rgb(214, 210, 245),
            );
            tag(painter, label, "GC", Color32::from_rgb(70, 62, 130));
            contacts(painter, body);
        }
        CardLook::N64Pak => {
            // Grey pak: ridged grip, label, narrower connector end.
            let whole = fit(rect, 0.78);
            let dark = Color32::from_rgb(90, 92, 100);
            painter.rect_filled(
                part(whole, 0.0, 0.0, 1.0, 0.78),
                5.0_f32,
                Color32::from_rgb(150, 152, 160),
            );
            painter.rect_filled(
                part(whole, 0.14, 0.74, 0.86, 0.96),
                2.0_f32,
                Color32::from_rgb(120, 122, 130),
            );
            ridges(painter, part(whole, 0.2, 0.06, 0.8, 0.22), 3, dark);
            let label = part(whole, 0.12, 0.3, 0.88, 0.68);
            painter.rect_filled(label, 2.0_f32, Color32::from_rgb(232, 233, 238));
            tag(painter, label, "N64", Color32::from_rgb(60, 62, 76));
            painter.rect_filled(part(whole, 0.24, 0.9, 0.76, 1.0), 1.0_f32, GOLD);
        }
        CardLook::Saturn => {
            // A wide dark cartridge with a label stripe.
            let body = fit(rect, 1.35);
            painter.rect_filled(body, 3.0_f32, Color32::from_rgb(58, 60, 72));
            let stripe = Rect::from_min_size(
                pos2(
                    body.left() + body.width() * 0.1,
                    body.top() + body.height() * 0.2,
                ),
                Vec2::new(body.width() * 0.8, body.height() * 0.3),
            );
            painter.rect_filled(stripe, 2.0_f32, Color32::from_rgb(200, 70, 60));
            contacts(painter, body);
        }
        CardLook::Xbox => {
            // Dark body with a green X.
            let body = fit(rect, 0.95);
            painter.rect_filled(body, 3.0_f32, Color32::from_rgb(32, 36, 32));
            let green = Stroke::new(2.5_f32, Color32::from_rgb(110, 190, 70));
            let inset = body.shrink(body.width() * 0.24);
            painter.line_segment([inset.left_top(), inset.right_bottom()], green);
            painter.line_segment([inset.right_top(), inset.left_bottom()], green);
        }
        CardLook::Handheld | CardLook::Psp | CardLook::Vita | CardLook::Floppy => {
            // A tiny game card: dark, one cut corner, a label dot.
            let body = fit(rect, 0.8);
            cut_corner_body(
                painter,
                body,
                Color32::from_rgb(52, 62, 84),
                Color32::from_rgb(120, 140, 175),
            );
            painter.circle_filled(
                pos2(body.center().x, body.center().y),
                body.width() * 0.12,
                Color32::from_rgb(235, 140, 60),
            );
            contacts(painter, body);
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

/// The part of `body` between these fractions of its width and height.
fn part(body: Rect, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
    let at = |x: f32, y: f32| {
        pos2(
            body.left() + body.width() * x,
            body.top() + body.height() * y,
        )
    };
    Rect::from_min_max(at(left, top), at(right, bottom))
}

/// The moulded finger grip.
fn ridges(painter: &Painter, area: Rect, count: usize, colour: Color32) {
    for line in 0..count {
        let y = area.top() + area.height() * (line as f32 + 0.5) / count as f32;
        painter.line_segment(
            [pos2(area.left(), y), pos2(area.right(), y)],
            Stroke::new(1.0_f32, colour),
        );
    }
}

/// The console's short name on the label, where the picture is big enough to
/// read it.
fn tag(painter: &Painter, label: Rect, text: &str, colour: Color32) {
    let size = (label.height() * 0.6).min(label.width() * 0.4);
    if size >= 8.0 {
        painter.text(
            label.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(size),
            colour,
        );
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
    #[test]
    fn an_emulator_with_one_kind_of_card_has_its_card_drawn() {
        use archivefs_core::persistent_state_inventory::StateEmulator as E;
        assert_eq!(CardLook::for_emulator(E::Pcsx2), Some(CardLook::Ps2));
        assert_eq!(CardLook::for_emulator(E::DuckStation), Some(CardLook::Ps1));
        assert_eq!(CardLook::for_emulator(E::Flycast), Some(CardLook::Vmu));
        assert_eq!(CardLook::for_emulator(E::Dolphin), Some(CardLook::GameCube));
        // RetroArch holds cards of several consoles: not guessed.
        assert_eq!(CardLook::for_emulator(E::RetroArch), None);
    }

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
        let labels = CardLook::ALL.map(CardLook::label);
        for (i, a) in labels.iter().enumerate() {
            for b in &labels[i + 1..] {
                assert_ne!(a, b);
            }
        }
        // Each look draws something, and no two looks draw the same thing.
        let mut drawn = Vec::new();
        // PSP, Vita and the save disk share the plain fallback shape (their own
        // pictures are told apart in the test below); the rest each draw their own.
        for look in CardLook::ALL
            .into_iter()
            .filter(|look| !matches!(look, CardLook::Psp | CardLook::Vita | CardLook::Floppy))
        {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint_shapes(
                        ui.painter(),
                        Rect::from_min_size(egui::Pos2::ZERO, Vec2::splat(64.0)),
                        look,
                    );
                });
            });
            let text = format!("{:?}", output.shapes);
            assert!(
                text.contains("Polygon") || text.contains("Rect") || text.contains("Mesh"),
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

    #[test]
    fn every_look_has_its_own_picture_that_loads_and_is_painted() {
        let mut seen = Vec::new();
        for look in CardLook::ALL {
            let bytes = artwork_bytes(look);
            assert!(!seen.contains(&bytes), "{look:?} shares a picture");
            seen.push(bytes);
            let ctx = egui::Context::default();
            assert!(texture(&ctx, look).is_some(), "{look:?} did not decode");
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint(
                        ui.painter(),
                        Rect::from_min_size(egui::Pos2::ZERO, Vec2::splat(64.0)),
                        look,
                    );
                });
            });
            assert!(format!("{:?}", output.shapes).contains("Mesh"), "{look:?}");
        }
    }

    #[test]
    fn consoles_named_in_the_save_centre_get_their_own_device() {
        assert_eq!(CardLook::for_system("PlayStation 2"), Some(CardLook::Ps2));
        assert_eq!(CardLook::for_system("PlayStation"), Some(CardLook::Ps1));
        assert_eq!(CardLook::for_system("Sega Dreamcast"), Some(CardLook::Vmu));
        assert_eq!(
            CardLook::for_system("Nintendo GameCube"),
            Some(CardLook::GameCube)
        );
        assert_eq!(CardLook::for_system("Nintendo 64"), Some(CardLook::N64Pak));
        assert_eq!(CardLook::for_system("Sega Saturn"), Some(CardLook::Saturn));
        assert_eq!(CardLook::for_system("Microsoft Xbox"), Some(CardLook::Xbox));
        assert_eq!(
            CardLook::for_system("Nintendo 3DS"),
            Some(CardLook::Handheld)
        );
        assert_eq!(
            CardLook::for_system("Sony PlayStation Portable"),
            Some(CardLook::Psp)
        );
        assert_eq!(
            CardLook::for_system("PlayStation Vita"),
            Some(CardLook::Vita)
        );
        assert_eq!(
            CardLook::for_system("Commodore Amiga"),
            Some(CardLook::Floppy)
        );
        assert_eq!(CardLook::for_system("Atari ST"), Some(CardLook::Floppy));
        assert_eq!(CardLook::for_system("ZX Spectrum"), None);
    }
}

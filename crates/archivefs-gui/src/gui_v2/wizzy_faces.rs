//! Mr Wizzy's three faces: welcome, thinking and sorry. Original round
//! portraits (drawn by `scripts/art/wizzy_faces.py`), bundled like the other
//! pictures and decoded once on a worker. They are still pictures: nothing
//! moves, so there is no separate picture for reduced motion.

use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Face {
    /// The first thing the drawer shows, and whenever he is simply ready.
    Welcome,
    /// While a question is being answered.
    Thinking,
    /// When he could not help: a kind face, not an error symbol.
    Sorry,
}

impl Face {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Welcome => include_bytes!("../../assets/wizzy_welcome.png"),
            Self::Thinking => include_bytes!("../../assets/wizzy_thinking.png"),
            Self::Sorry => include_bytes!("../../assets/wizzy_sorry.png"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Welcome => "wizzy-welcome",
            Self::Thinking => "wizzy-thinking",
            Self::Sorry => "wizzy-sorry",
        }
    }

    /// What the picture shows, for hover text and screen readers.
    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::Welcome => "Mr Wizzy, smiling",
            Self::Thinking => "Mr Wizzy, thinking it over",
            Self::Sorry => "Mr Wizzy, sorry he could not help",
        }
    }
}

/// Paints `face` in a square of `size` points. Nothing is drawn until the
/// picture has been decoded; the space is kept so the text does not jump.
pub(super) fn show(ui: &mut egui::Ui, face: Face, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    if let Some(texture) = crate::ui::scene_art::bundled(ui.ctx(), face.name(), face.bytes()) {
        egui::Image::new((texture.id(), rect.size())).paint_at(ui, rect);
    }
    response.on_hover_text(face.describe())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_face_is_a_small_square_picture_that_decodes() {
        let mut seen = Vec::new();
        for face in [Face::Welcome, Face::Thinking, Face::Sorry] {
            let bytes = face.bytes();
            assert!(bytes.len() < 60_000, "{face:?} is {} bytes", bytes.len());
            let image = image::load_from_memory(bytes)
                .expect("decodes")
                .into_rgba8();
            assert_eq!((image.width(), image.height()), (192, 192), "{face:?}");
            // The corner is clear: the picture is round.
            assert_eq!(image.get_pixel(0, 0)[3], 0, "{face:?}");
            seen.push(image.into_raw());
        }
        assert_ne!(seen[0], seen[1]);
        assert_ne!(seen[1], seen[2]);
        assert_ne!(seen[0], seen[2]);
    }

    #[test]
    fn each_face_has_its_own_name_and_words() {
        let all = [Face::Welcome, Face::Thinking, Face::Sorry];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.name(), b.name());
                assert_ne!(a.describe(), b.describe());
            }
        }
    }
}

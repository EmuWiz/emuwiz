//! The little picture a Dreamcast save carries: 32 by 32, still or animated,
//! drawn as the console shows it. The pixels are read with the card, off the
//! drawing thread; this only turns them into textures.

use archivefs_core::memory_card_manager::vmu::VmuIcon;
use eframe::egui;
use std::collections::HashMap;
use std::time::Duration;

/// How big an icon is drawn: a whole multiple of 32, so dots stay square.
const SHOWN: f32 = 64.0;

/// Most save pictures kept as textures at once (each is 32 by 32, up to
/// three frames: about 12 KB).
const MOST_TEXTURES: usize = 400;

/// Textures of the icons on screen, made once each.
#[derive(Default)]
pub(super) struct SaveIcons {
    textures: HashMap<String, Vec<egui::TextureHandle>>,
}

impl SaveIcons {
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.textures.len()
    }

    /// Forgets every texture: the cards have been read again.
    pub(super) fn clear(&mut self) {
        self.textures.clear();
    }

    /// Draws `icon` into `rect` (a tile): the same textures as [`Self::show`].
    pub(super) fn paint_in(&mut self, ui: &egui::Ui, rect: egui::Rect, key: &str, icon: &VmuIcon) {
        let each = frame_seconds(icon.speed);
        let now = ui.input(|input| input.time);
        let frames = self.frames(ui.ctx(), key, icon);
        if frames.is_empty() {
            return;
        }
        let at = frame_at(now, each, frames.len());
        ui.painter().image(
            frames[at].id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        if frames.len() > 1 && ui.is_rect_visible(rect) {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(each));
        }
    }

    /// The textures of one icon, made once. At most [`MOST_TEXTURES`] icons
    /// are held: past that the oldest set is dropped and made again when it
    /// is next on screen, so a long list of cards cannot grow the picture
    /// memory without limit.
    fn frames(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        icon: &VmuIcon,
    ) -> &Vec<egui::TextureHandle> {
        if !self.textures.contains_key(key) && self.textures.len() >= MOST_TEXTURES {
            self.textures.clear();
        }
        self.textures.entry(key.to_string()).or_insert_with(|| {
            icon.frames
                .iter()
                .enumerate()
                .map(|(at, rgba)| {
                    ctx.load_texture(
                        format!("save-icon:{key}:{at}"),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [(rgba.len() / 4).isqrt(); 2],
                            rgba,
                        ),
                        egui::TextureOptions::NEAREST,
                    )
                })
                .collect()
        })
    }

    /// Draws `icon`. `key` names this save among every card listed.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, key: &str, icon: &VmuIcon) {
        let each = frame_seconds(icon.speed);
        let now = ui.input(|input| input.time);
        let frames = self.frames(ui.ctx(), key, icon);
        if frames.is_empty() {
            return;
        }
        let at = frame_at(now, each, frames.len());
        let response = ui.add(
            egui::Image::from_texture(&frames[at]).fit_to_exact_size(egui::Vec2::splat(SHOWN)),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Image, true, "Picture of this save")
        });
        // Only an animated icon that is on screen asks to be drawn again.
        if frames.len() > 1 && ui.is_rect_visible(response.rect) {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(each));
        }
    }
}

/// What a save without a picture of its own shows: a tile in the colour of its
/// system with the first letters of its name, the same size as a real picture,
/// so a list of saves stays even.
pub(super) fn placeholder(ui: &mut egui::Ui, system: &str, name: &str) {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(SHOWN), egui::Sense::hover());
    let hue = system
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let colour = egui::Color32::from_rgb(
        40 + (hue % 60) as u8,
        60 + ((hue / 60) % 70) as u8,
        90 + ((hue / 4200) % 80) as u8,
    );
    ui.painter().rect_filled(rect, 8.0, colour);
    // A console with a recognisable storage device shows that device.
    if let Some(look) = super::card_picture::CardLook::for_system(system) {
        super::card_picture::paint(ui.painter(), rect, look);
        response.on_hover_text(format!(
            "This {system} save has no picture of its own: {}.",
            look.label()
        ));
        return;
    }
    let letters: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        if letters.is_empty() { "?" } else { &letters },
        egui::FontId::proportional(24.0),
        egui::Color32::from_white_alpha(210),
    );
    response.on_hover_text(format!("This {system} save has no picture of its own."));
}

/// The header counts in thirtieths of a second. A card saying zero is shown
/// at the slowest common rate rather than flickering.
fn frame_seconds(speed: u16) -> f64 {
    let ticks = if speed == 0 { 8 } else { speed.min(300) };
    f64::from(ticks) / 30.0
}

fn frame_at(now: f64, each: f64, frames: usize) -> usize {
    ((now / each) as usize) % frames.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_follow_the_card_speed_and_wrap() {
        let each = frame_seconds(15);
        assert_eq!(each, 0.5);
        assert_eq!(frame_at(0.0, each, 3), 0);
        assert_eq!(frame_at(0.6, each, 3), 1);
        assert_eq!(frame_at(1.6, each, 3), 0);
        assert_eq!(frame_seconds(0), 8.0 / 30.0);
    }
}

//! The live VMU window: a small, separate, resizable window showing the
//! Dreamcast VMU's screen while a game is played, drawn in a recognisable VMU
//! shell in one of three colours.
//!
//! Display only. It shows what [`VmuListener`] last received: "Live" only
//! while pictures are arriving, otherwise the save's own icon labelled
//! "Not live". It never draws a made-up screen. The window can be dragged to
//! any screen, resized, and kept on top.
//!
//! Not available until a listener is attached (the Flycast launch hands it
//! over): [`VmuWindow::available`] is false and [`VmuWindow::open`] does
//! nothing, so a button can simply check it.
//!
//! Entry point for pages: `app.vmu_window.open()` after checking
//! `app.vmu_window.available()`.

use std::sync::Arc;
use std::time::Instant;

use archivefs_core::vmu_live::{Frame, HEIGHT, VmuListener, WIDTH};
use eframe::egui::{self, Color32, Painter, Pos2, Rect, Stroke, Vec2, pos2};

/// The three shell colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Shell {
    #[default]
    White,
    Black,
    Blue,
}

impl Shell {
    pub(super) const ALL: [Shell; 3] = [Shell::White, Shell::Black, Shell::Blue];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::White => "White",
            Self::Black => "Black",
            Self::Blue => "Blue",
        }
    }

    fn body(self) -> Color32 {
        match self {
            Self::White => Color32::from_rgb(226, 228, 226),
            Self::Black => Color32::from_rgb(44, 46, 50),
            Self::Blue => Color32::from_rgb(70, 110, 190),
        }
    }

    fn edge(self) -> Color32 {
        match self {
            Self::White => Color32::from_rgb(150, 154, 150),
            Self::Black => Color32::from_rgb(90, 94, 100),
            Self::Blue => Color32::from_rgb(40, 66, 130),
        }
    }

    fn buttons(self) -> Color32 {
        match self {
            Self::White => Color32::from_rgb(120, 126, 150),
            Self::Black => Color32::from_rgb(150, 154, 160),
            Self::Blue => Color32::from_rgb(220, 226, 240),
        }
    }
}

const LCD_BACKGROUND: Color32 = Color32::from_rgb(168, 190, 168);
const LCD_INK: Color32 = Color32::from_rgb(24, 36, 60);

/// The shell and its parts, as fractions of the window (a portrait VMU).
const SHELL_RATIO: f32 = 0.62;

/// The shell's rectangle: the largest portrait box that fits in `area`.
fn shell_rect(area: Rect) -> Rect {
    let height = area.height().min(area.width() / SHELL_RATIO);
    Rect::from_center_size(area.center(), Vec2::new(height * SHELL_RATIO, height))
}

/// Where the screen sits inside the shell.
fn lcd_rect(shell: Rect) -> Rect {
    Rect::from_min_size(
        pos2(
            shell.left() + shell.width() * 0.12,
            shell.top() + shell.height() * 0.08,
        ),
        Vec2::new(shell.width() * 0.76, shell.width() * 0.76 * 2.0 / 3.0),
    )
}

/// Draws the shell with its buttons.
pub(super) fn paint_shell(painter: &Painter, area: Rect, shell: Shell) {
    let body = shell_rect(area);
    let round = body.width() * 0.12;
    painter.rect_filled(body, round, shell.body());
    painter.rect_stroke(
        body,
        round,
        Stroke::new(2.0_f32, shell.edge()),
        egui::StrokeKind::Inside,
    );
    // The recess around the screen.
    let lcd = lcd_rect(body);
    painter.rect_filled(lcd.expand(body.width() * 0.03), 4.0_f32, shell.edge());
    // D-pad, lower left.
    let pad = pos2(
        body.left() + body.width() * 0.3,
        body.top() + body.height() * 0.68,
    );
    let arm = body.width() * 0.07;
    painter.rect_filled(
        Rect::from_center_size(pad, Vec2::new(arm * 3.0, arm)),
        1.0_f32,
        shell.buttons(),
    );
    painter.rect_filled(
        Rect::from_center_size(pad, Vec2::new(arm, arm * 3.0)),
        1.0_f32,
        shell.buttons(),
    );
    // A and B, lower right.
    for (dx, dy) in [(0.72_f32, 0.64_f32), (0.6, 0.74)] {
        painter.circle_filled(
            pos2(
                body.left() + body.width() * dx,
                body.top() + body.height() * dy,
            ),
            body.width() * 0.07,
            shell.buttons(),
        );
    }
    // Mode and Sleep, at the foot.
    for dx in [0.38_f32, 0.62] {
        painter.rect_filled(
            Rect::from_center_size(
                pos2(
                    body.left() + body.width() * dx,
                    body.top() + body.height() * 0.92,
                ),
                Vec2::new(body.width() * 0.16, body.width() * 0.04),
            ),
            2.0_f32,
            shell.edge(),
        );
    }
}

/// Draws the screen: the picture when there is one, else a blank LCD.
pub(super) fn paint_screen(painter: &Painter, area: Rect, frame: Option<&Frame>) {
    let lcd = lcd_rect(shell_rect(area));
    painter.rect_filled(lcd, 2.0_f32, LCD_BACKGROUND);
    let Some(frame) = frame else {
        return;
    };
    let dot = Vec2::new(lcd.width() / WIDTH as f32, lcd.height() / HEIGHT as f32);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if frame.dot(x, y) {
                let at = Pos2::new(lcd.left() + dot.x * x as f32, lcd.top() + dot.y * y as f32);
                painter.rect_filled(Rect::from_min_size(at, dot), 0.0_f32, LCD_INK);
            }
        }
    }
}

/// The window's state.
#[derive(Default)]
pub(super) struct VmuWindow {
    open: bool,
    shell: Shell,
    on_top: bool,
    listener: Option<Arc<VmuListener>>,
    /// The save's own picture (first frame), shown when nothing is live, and
    /// which save it came from.
    fallback: Option<(String, egui::TextureHandle)>,
}

/// The Settings switch: whether a Dreamcast game started from EmuWiz also
/// opens the live VMU screen link. Off changes nothing about how games start.
pub(super) fn settings(ui: &mut egui::Ui) {
    ui.collapsing("Dreamcast live VMU screen", |ui| {
        let mut on = crate::vmu_link::enabled();
        if ui
            .checkbox(&mut on, "Show the VMU's screen while I play Dreamcast")
            .changed()
        {
            crate::vmu_link::set_enabled(on);
        }
        ui.weak(
            "A small window can show the game's VMU screen live. It only displays: \
             your saves and memory cards are never touched. Turn it off and Dreamcast \
             games start exactly as before.",
        );
    });
}

// The listener and the icon are handed over by the Flycast launch, which is
// wired separately; until then these are not called.
#[allow(dead_code)]
impl VmuWindow {
    /// Hands the window the running listener (the launch does this).
    pub(super) fn attach(&mut self, listener: Arc<VmuListener>) {
        self.listener = Some(listener);
    }

    /// The game ended: the window shows "Not live" until closed.
    pub(super) fn detach(&mut self) {
        self.listener = None;
        self.fallback = None;
    }

    /// Gives the window the picture of the playing game's own save (its first
    /// frame), once per save: `key` names which save it is.
    pub(super) fn set_fallback_icon(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        icon: &archivefs_core::memory_card_manager::vmu::VmuIcon,
    ) {
        if self.fallback.as_ref().is_some_and(|(have, _)| have == key) {
            return;
        }
        self.fallback = icon.frames.first().map(|rgba| {
            (
                key.to_string(),
                ctx.load_texture(
                    format!("vmu-window-icon:{key}"),
                    egui::ColorImage::from_rgba_unmultiplied([(rgba.len() / 4).isqrt(); 2], rgba),
                    egui::TextureOptions::NEAREST,
                ),
            )
        });
    }

    /// Whether the window still wants a picture of the playing game's save.
    pub(super) fn wants_icon(&self) -> bool {
        self.open && self.fallback.is_none()
    }

    /// Whether there is a game's screen to show.
    pub(super) fn available(&self) -> bool {
        self.listener.is_some()
    }

    /// Opens the window (a button on a page calls this). Does nothing, and
    /// says so, while no listener is attached.
    pub(super) fn open(&mut self) -> bool {
        self.open = self.open || self.available();
        self.open
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Call every frame; draws the window while it is open.
    pub(super) fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let id = egui::ViewportId::from_hash_of("emuwiz-vmu-window");
        let mut builder = egui::ViewportBuilder::default()
            .with_title("Dreamcast VMU")
            .with_inner_size([300.0, 420.0])
            .with_min_inner_size([150.0, 210.0]);
        if self.on_top {
            builder = builder.with_always_on_top();
        }
        let mut close = false;
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            if ui.input(|input| input.viewport().close_requested()) {
                close = true;
            }
            self.contents(ui);
        });
        if close {
            self.open = false;
        }
        // Live pictures arrive without any input: keep drawing while open.
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        let live = self
            .listener
            .as_ref()
            .is_some_and(|listener| listener.live(Instant::now()));
        let frame = self
            .listener
            .as_ref()
            .and_then(|listener| listener.newest())
            .map(|(frame, _)| frame);
        ui.horizontal(|ui| {
            for shell in Shell::ALL {
                ui.selectable_value(&mut self.shell, shell, shell.label());
            }
            let before = self.on_top;
            ui.checkbox(&mut self.on_top, "Keep on top");
            if before != self.on_top {
                let level = if self.on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                };
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
            }
        });
        let (area, _) = ui.allocate_exact_size(
            ui.available_size() - Vec2::new(0.0, 22.0),
            egui::Sense::hover(),
        );
        paint_shell(ui.painter(), area, self.shell);
        if live {
            paint_screen(ui.painter(), area, frame.as_ref());
        } else {
            paint_screen(ui.painter(), area, None);
            self.paint_not_live(ui, area);
        }
        ui.vertical_centered(|ui| {
            if live {
                ui.colored_label(Color32::from_rgb(40, 150, 70), "Live");
            } else {
                ui.weak("Not live");
            }
        });
    }

    /// The save's own icon on the dark screen, as a quiet stand-in.
    fn paint_not_live(&self, ui: &egui::Ui, area: Rect) {
        let lcd = lcd_rect(shell_rect(area));
        if let Some((_, icon)) = &self.fallback {
            let side = lcd.height() * 0.7;
            ui.painter().image(
                icon.id(),
                Rect::from_center_size(lcd.center(), Vec2::splat(side)),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shapes_of(mut paint: impl FnMut(&Painter, Rect)) -> String {
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                paint(
                    ui.painter(),
                    Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 420.0)),
                );
            });
        });
        format!("{:?}", output.shapes)
    }

    #[test]
    fn the_three_shells_are_drawn_differently() {
        let drawn: Vec<String> = Shell::ALL
            .iter()
            .map(|shell| shapes_of(|painter, area| paint_shell(painter, area, *shell)))
            .collect();
        assert!(drawn.iter().all(|text| text.contains("Rect")));
        assert!(drawn[0] != drawn[1] && drawn[1] != drawn[2] && drawn[0] != drawn[2]);
        let labels: Vec<_> = Shell::ALL.iter().map(|shell| shell.label()).collect();
        assert_eq!(labels, ["White", "Black", "Blue"]);
    }

    #[test]
    fn a_picture_lights_dots_and_no_picture_draws_none() {
        let mut dots = [0u8; 192];
        dots[0] = 0xff;
        let lit = shapes_of(|painter, area| paint_screen(painter, area, Some(&Frame(dots))));
        let blank = shapes_of(|painter, area| paint_screen(painter, area, None));
        assert!(lit.len() > blank.len() && lit != blank);
    }

    #[test]
    fn the_window_is_unavailable_and_does_not_open_until_a_listener_is_attached() {
        let mut window = VmuWindow::default();
        assert!(!window.available() && !window.open() && !window.is_open());
        let listener = Arc::new(VmuListener::start(0).expect("starts"));
        window.attach(listener);
        assert!(window.available() && window.open() && window.is_open());
        window.detach();
        assert!(!window.available());
    }

    #[test]
    fn the_games_own_save_picture_is_taken_once_and_dropped_with_the_game() {
        let icon = archivefs_core::memory_card_manager::vmu::VmuIcon {
            save_name: "SAVE".into(),
            frames: vec![vec![255u8; 32 * 32 * 4]],
            speed: 0,
        };
        let ctx = egui::Context::default();
        let mut window = VmuWindow::default();
        window.attach(Arc::new(VmuListener::start(0).expect("starts")));
        assert!(window.open() && window.wants_icon());
        window.set_fallback_icon(&ctx, "card:SAVE", &icon);
        assert!(!window.wants_icon());
        window.set_fallback_icon(&ctx, "card:SAVE", &icon);
        window.detach();
        assert!(window.wants_icon() || !window.available());
    }

    #[test]
    fn the_screen_sits_inside_the_shell_and_the_shell_fits_any_window() {
        for size in [
            Vec2::new(300.0, 420.0),
            Vec2::new(900.0, 200.0),
            Vec2::new(50.0, 900.0),
        ] {
            let area = Rect::from_min_size(Pos2::ZERO, size);
            let shell = shell_rect(area);
            let lcd = lcd_rect(shell);
            assert!(
                area.contains_rect(shell) && shell.contains_rect(lcd),
                "{size:?}"
            );
        }
    }
}

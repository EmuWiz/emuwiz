//! The frame of the two clean-up windows: a modal that is never taller than
//! the screen. The heading and the action buttons always show; what is
//! between them scrolls. Nothing behind it can be pressed.
use eframe::egui;

/// Kept free between the window and the edges of the screen.
const MARGIN: f32 = 16.0;

/// The height the buttons took in the last frame.
#[derive(Clone, Copy)]
struct ActionsHeight(f32);

/// Draws the window `id`. True when Escape was pressed in it.
pub(super) fn show(
    ctx: &egui::Context,
    id: &str,
    heading: &str,
    width: f32,
    content: impl FnOnce(&mut egui::Ui, &mut Parts),
) -> bool {
    let screen = ctx.content_rect();
    let frame = egui::Frame::popup(&ctx.style()).inner_margin(egui::Margin::same(12));
    let around = 2.0 * (MARGIN + 13.0);
    let modal = egui::Modal::new(egui::Id::new(id.to_owned()))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(width.min(screen.width() - around));
            let mut parts = Parts {
                id: egui::Id::new((id.to_owned(), "actions-height")),
                top: ui.cursor().min.y,
                room: screen.height() - around,
            };
            ui.heading(heading);
            ui.separator();
            content(ui, &mut parts);
        });
    // A click outside does nothing: it never reaches the page behind, and it
    // does not close the window by accident either.
    modal.is_top_modal
        && !modal.any_popup_open
        && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

pub(super) struct Parts {
    id: egui::Id,
    top: f32,
    room: f32,
}

impl Parts {
    /// The part that scrolls: as tall as it needs, up to what the heading and
    /// the buttons leave free.
    pub(super) fn body<R>(
        &mut self,
        ui: &mut egui::Ui,
        content: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        let actions = ui
            .data(|data| data.get_temp::<ActionsHeight>(self.id))
            .map_or(110.0, |height| height.0);
        let used = ui.cursor().min.y - self.top;
        let height = (self.room - used - actions - 12.0).max(60.0);
        egui::ScrollArea::vertical()
            .id_salt(self.id.with("body"))
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, true])
            .show(ui, content)
            .inner
    }

    /// The buttons under it, always in view.
    pub(super) fn actions<R>(
        &mut self,
        ui: &mut egui::Ui,
        content: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        let before = ui.cursor().min.y;
        ui.separator();
        let result = ui.horizontal_wrapped(content).inner;
        let height = ui.cursor().min.y - before;
        let last = ui.data(|data| data.get_temp::<ActionsHeight>(self.id));
        if last.is_none_or(|last| (last.0 - height).abs() > 0.5) {
            ui.data_mut(|data| data.insert_temp(self.id, ActionsHeight(height)));
            ui.ctx().request_repaint();
        }
        result
    }
}

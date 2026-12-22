//! The "something is running" symbol for work the player is not waiting for.
//!
//! egui's own spinner asks for a new frame every time it is drawn. In the
//! bottom bar that redrew the whole window at the screen's full rate for as
//! long as any background job ran. This one takes a step three times a second.
//! A short wait in front of the player may keep the ordinary spinner.

use std::time::Duration;

use eframe::egui;

/// Time between two steps, and between two looks at a long job's progress.
pub(crate) const STEP: Duration = Duration::from_millis(333);

const DOTS: usize = 3;

/// Three dots, one of them lit, in the space an ordinary spinner takes.
pub(crate) fn show(ui: &mut egui::Ui) -> egui::Response {
    let size = ui.spacing().interact_size.y;
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator));
    if ui.is_rect_visible(rect) {
        ui.ctx().request_repaint_after(STEP);
        let time = ui.input(|input| input.time);
        let lit = (time / STEP.as_secs_f64()) as usize % DOTS;
        let strong = ui.visuals().strong_text_color();
        for dot in 0..DOTS {
            let x = rect.left() + rect.width() * (dot as f32 + 0.5) / DOTS as f32;
            let color = if dot == lit {
                strong
            } else {
                strong.gamma_multiply(0.35)
            };
            ui.painter()
                .circle_filled(egui::pos2(x, rect.center().y), size * 0.11, color);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wait egui reports after a few settling frames.
    fn wait_after(mut draw: impl FnMut(&mut egui::Ui)) -> Duration {
        let context = egui::Context::default();
        let mut wait = Duration::ZERO;
        for frame in 0..6 {
            let output = context.run(
                egui::RawInput {
                    time: Some(f64::from(frame)),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| draw(ui));
                },
            );
            wait = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        }
        wait
    }

    #[test]
    fn the_calm_symbol_asks_for_about_three_frames_a_second() {
        let wait = wait_after(|ui| {
            show(ui);
        });
        assert!(
            wait >= Duration::from_millis(250) && wait <= STEP,
            "{wait:?}"
        );
    }
}

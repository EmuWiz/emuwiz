//! Lists of thousands of rows of which a few are in view.

use super::egui;

/// Shorter lists are drawn whole.
const LONG: usize = 50;

/// Lays out and draws `draw` only when the row is in view; otherwise leaves
/// its room free, so that the scroll bar and every position stay right. A row
/// that was never in view gets the height of the last one that was drawn.
pub(crate) fn row(
    ui: &mut egui::Ui,
    rows: usize,
    name: impl std::hash::Hash,
    draw: impl FnOnce(&mut egui::Ui),
) {
    if rows <= LONG {
        draw(ui);
        return;
    }
    let of_list = ui.id().with("long-list-row");
    let of_row = of_list.with(name);
    let height = ui.data(|data| {
        data.get_temp::<f32>(of_row)
            .or_else(|| data.get_temp::<f32>(of_list))
    });
    if let Some(height) = height {
        let room = egui::vec2(ui.available_width(), height);
        if !ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, room)) {
            ui.allocate_space(room);
            return;
        }
    }
    let height = ui.push_id(of_row, draw).response.rect.height();
    ui.data_mut(|data| {
        data.insert_temp(of_row, height);
        data.insert_temp(of_list, height);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rows_in_view_are_drawn_and_the_length_stays_right() {
        let context = egui::Context::default();
        let mut frame = |offset: f32| {
            let mut drawn = Vec::new();
            let mut length = 0.0;
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 400.0),
                    )),
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        let shown = egui::ScrollArea::vertical()
                            .vertical_scroll_offset(offset)
                            .show(ui, |ui| {
                                for number in 0..3000 {
                                    row(ui, 3000, number, |ui| {
                                        drawn.push(number);
                                        ui.label(format!("row {number}"));
                                    });
                                }
                            });
                        length = shown.content_size.y;
                    });
                },
            );
            (drawn, length)
        };
        let _ = frame(0.0);
        let (top, length) = frame(0.0);
        assert!(top.len() < 60, "{} rows drawn", top.len());
        assert!(top.contains(&0));
        let (middle, same) = frame(length / 2.0);
        assert!(middle.len() < 60 && middle.contains(&1500), "{middle:?}");
        assert_eq!(length, same);
        let (end, _) = frame(length);
        assert!(end.contains(&2999), "{end:?}");
    }
}

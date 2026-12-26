//! Shared hex rows: offset, sixteen bytes and their text per row, drawn only
//! where visible. Used by the Save Editor and the Hex Workshop.

use crate::ui::theme;
use archivefs_core::save_editor::diff;
use eframe::egui;

/// Rows of `bytes`; rows whose numbers are in the sorted `marked` are
/// highlighted. `scroll_to` brings that row into view once.
pub(super) fn rows(
    ui: &mut egui::Ui,
    bytes: &[u8],
    list_name: &str,
    marked: &[usize],
    scroll_to: Option<usize>,
) {
    rows_from(ui, 0, bytes, list_name, marked, scroll_to);
}

/// The same rows for a section of a larger file that starts at `base`; the
/// offsets shown are the file's own.
pub(super) fn rows_from(
    ui: &mut egui::Ui,
    base: u64,
    bytes: &[u8],
    list_name: &str,
    marked: &[usize],
    scroll_to: Option<usize>,
) {
    let height = ui.text_style_height(&egui::TextStyle::Monospace);
    let mut area = egui::ScrollArea::vertical()
        .id_salt(list_name)
        .max_height(320.0)
        .min_scrolled_height(320.0)
        .auto_shrink([false, true]);
    if let Some(row) = scroll_to {
        area = area.vertical_scroll_offset(row as f32 * (height + ui.spacing().item_spacing.y));
    }
    area.show_rows(ui, height, bytes.len().div_ceil(diff::ROW), |ui, rows| {
        for row in rows {
            let text = egui::RichText::new(row_text(base, bytes, row)).monospace();
            ui.label(if marked.binary_search(&row).is_ok() {
                text.color(theme::warning(ui))
            } else {
                text
            });
        }
    });
}

fn row_text(base: u64, bytes: &[u8], row: usize) -> String {
    let line = diff::hex_row(bytes, row);
    if base == 0 {
        return line;
    }
    let rest = line.find(' ').map_or("", |at| &line[at..]);
    format!("{:08X}{rest}", base + (row * diff::ROW) as u64)
}

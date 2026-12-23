//! Lists of thousands of rows of which a few are in view.

use super::egui;

/// Shorter lists are drawn whole.
const LONG: usize = 50;

/// How high a row was, and what that depended on.
#[derive(Clone, Copy)]
struct Height {
    points: f32,
    width: f32,
    text: f32,
}

/// What is known of a list when one of its rows is drawn.
#[derive(Clone, Copy, Default)]
struct List {
    pass: u64,
    /// How many rows came before this one, and the last two, nearest first.
    before: usize,
    previous: [Option<egui::Id>; 2],
    /// Of the row drawn last.
    height: Option<Height>,
    /// The row that last had the keyboard's focus and the two before it.
    /// Backwards the focus moves one picture late, so when the key is pressed
    /// again at once the first of the two has it and the second must be there.
    focus: Option<egui::Id>,
    before_focus: [Option<egui::Id>; 2],
}

impl List {
    fn passed(&mut self, of_row: egui::Id) {
        self.before += 1;
        self.previous = [Some(of_row), self.previous[0]];
    }
}

/// Lays out and draws `draw` only when the row is in view; otherwise leaves
/// its room free, so that the scroll bar and every position stay right. A row
/// that was never in view gets the height of the last one that was drawn.
///
/// The keyboard only reaches what is drawn. So the rows next to the view are
/// drawn too, and the first, the last two, the one with the focus and those
/// next to it wherever they are.
///
/// `name` is the row's own, not its place: what is open in it stays open.
pub(crate) fn row(
    ui: &mut egui::Ui,
    rows: usize,
    name: impl std::hash::Hash,
    draw: impl FnOnce(&mut egui::Ui),
) {
    let of_list = ui.id().with("long-list-row");
    let of_row = of_list.with(name);
    // By its name alone, not also by what came before it: a search that takes
    // other rows away leaves the focus where it was.
    let own_ids = |ui: &mut egui::Ui| {
        let by_name = egui::UiBuilder::new().id_salt(of_row).global_scope(true);
        ui.scope_builder(by_name, draw).response.rect
    };
    if rows <= LONG {
        own_ids(ui);
        return;
    }
    let pass = ui.ctx().cumulative_pass_nr();
    let width = ui.available_width();
    let text = egui::TextStyle::Body.resolve(ui.style()).size;
    let (list, own) = ui.data(|data| {
        (
            data.get_temp::<List>(of_list),
            data.get_temp::<Height>(of_row),
        )
    });
    let mut list = list.unwrap_or_default();
    if list.pass != pass {
        list.pass = pass;
        list.before = 0;
        list.previous = [None; 2];
    }
    let fits = |height: &Height| height.width == width && height.text == text;
    let usual = list.height.filter(fits);
    if let Some(height) = own.filter(fits).or(usual) {
        let room = egui::vec2(width, height.points);
        let beside = height.points.max(usual.map_or(0.0, |height| height.points))
            + ui.spacing().item_spacing.y;
        let seen =
            egui::Rect::from_min_size(ui.cursor().min, room).expand2(egui::vec2(0.0, beside));
        let at_an_end = list.before == 0 || list.before + 2 >= rows;
        // Also when nothing has the focus: on its way from one row to the
        // next it is nowhere, and the next one must be there to take it.
        let by_focus = list.focus == Some(of_row)
            || list.before_focus.contains(&Some(of_row))
            || list.previous[0].is_some() && list.previous[0] == list.focus;
        if !at_an_end && !by_focus && !ui.is_rect_visible(seen) {
            ui.allocate_space(room);
            list.passed(of_row);
            ui.data_mut(|data| data.insert_temp(of_list, list));
            return;
        }
    }
    let drawn = own_ids(ui);
    let height = Height {
        points: drawn.height(),
        width,
        text,
    };
    // Only what was drawn in this pass: where the focus was before the list
    // was scrolled is another row now.
    let focus = ui.memory(|memory| memory.focused()).and_then(|focused| {
        ui.ctx().viewport(|view| {
            view.this_pass
                .widgets
                .get(focused)
                .map(|widget| widget.rect)
        })
    });
    if focus.is_some_and(|focus| drawn.contains(focus.center())) {
        list.focus = Some(of_row);
        list.before_focus = list.previous;
    }
    list.height = Some(height);
    list.passed(of_row);
    ui.data_mut(|data| {
        data.insert_temp(of_row, height);
        data.insert_temp(of_list, list);
    });
}

#[cfg(test)]
mod tests;

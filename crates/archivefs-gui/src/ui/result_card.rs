//! One card for the outcome of an operation or a finding list.
//!
//! The headline says what happened in a sentence, the counts by outcome sit
//! beside it, and everything else (paths, one line per game, the reasons) stays
//! behind a collapsed "Technical details" disclosure, grouped (by system or by
//! kind), searchable, bounded in height and savable to a file. A completed
//! summary can be dismissed; that only hides the card for the caller, it never
//! touches History.
//!
//! The component owns no data: callers build a [`Summary`] from what they
//! already have and act on the [`Reply`].

use std::hash::Hash;
use std::sync::{Arc, Mutex};

use eframe::egui;

/// How many rows a group shows before it scrolls, and the room it keeps.
const GROUP_MAX_HEIGHT: f32 = 280.0;
const GROUP_MIN_HEIGHT: f32 = 120.0;
/// Counts by outcome shown before the rest are folded into "and N more".
const OUTCOMES_SHOWN: usize = 8;

/// One block of lines under a title, for example one system or one kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) title: String,
    pub(crate) lines: Vec<String>,
}

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    /// One sentence: what happened.
    pub(crate) headline: String,
    /// Counts by outcome in the order shown, for example `("renamed", 8)`.
    pub(crate) outcomes: Vec<(String, usize)>,
    /// The detail, grouped. Empty groups are not shown.
    pub(crate) groups: Vec<Group>,
}

/// What the reader did with the card this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Nothing,
    /// "Dismiss" was pressed. The caller hides the card; nothing else changes.
    Dismiss,
}

/// The lines of `group` that match `query` (case ignored). A query that names
/// the group itself keeps all of its lines. An empty query keeps everything.
pub(crate) fn matching<'a>(group: &'a Group, query: &str) -> Vec<&'a str> {
    let query = query.trim().to_lowercase();
    if query.is_empty() || group.title.to_lowercase().contains(&query) {
        return group.lines.iter().map(String::as_str).collect();
    }
    group
        .lines
        .iter()
        .map(String::as_str)
        .filter(|line| line.to_lowercase().contains(&query))
        .collect()
}

/// The whole card as plain text, for "Save details to a file". Always the full
/// detail, whatever the search box holds.
pub(crate) fn export_text(summary: &Summary) -> String {
    let mut text = String::new();
    text.push_str(&summary.headline);
    text.push('\n');
    for (label, count) in &summary.outcomes {
        text.push_str(&format!("{count} {label}\n"));
    }
    for group in summary.groups.iter().filter(|g| !g.lines.is_empty()) {
        text.push_str(&format!("\n{} ({})\n", group.title, group.lines.len()));
        for line in &group.lines {
            text.push_str("  ");
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// Draw the card. `id` keeps its open/closed state, search and save status
/// apart from every other card; `dismissible` is true only for a completed
/// summary whose record lives on somewhere else (History).
pub(crate) fn show(
    ui: &mut egui::Ui,
    id: impl Hash + Copy,
    summary: &Summary,
    dismissible: bool,
) -> Reply {
    show_with(ui, id, summary, dismissible, &mut |_, _| {})
}

/// [`show`], with room for the action that belongs to a group: `beside_group`
/// is called at the top of each group that is drawn, so the fix sits with the
/// problem it fixes.
pub(crate) fn show_with(
    ui: &mut egui::Ui,
    id: impl Hash + Copy,
    summary: &Summary,
    dismissible: bool,
    beside_group: &mut dyn FnMut(&mut egui::Ui, &Group),
) -> Reply {
    let mut reply = Reply::Nothing;
    ui.horizontal_wrapped(|ui| {
        ui.strong(&summary.headline);
        if dismissible
            && ui
                .small_button("Dismiss")
                .on_hover_text("Hides this summary. The record stays in History.")
                .clicked()
        {
            reply = Reply::Dismiss;
        }
    });
    if !summary.outcomes.is_empty() {
        ui.horizontal_wrapped(|ui| {
            // Each count is one piece: a long system name moves to the next line whole
            // instead of leaving its number at the end of the line above.
            for (position, (label, count)) in
                summary.outcomes.iter().take(OUTCOMES_SHOWN).enumerate()
            {
                if position > 0 {
                    ui.weak("·");
                }
                ui.add(egui::Label::new(format!("{count} {label}")).extend());
            }
            let more = summary.outcomes.len().saturating_sub(OUTCOMES_SHOWN);
            if more > 0 {
                ui.label(format!("and {more} more"));
            }
        });
    }
    if summary.groups.iter().any(|group| !group.lines.is_empty()) {
        crate::ui::components::technical_details(ui, (id, "details"), |ui| {
            details(ui, id, summary, beside_group)
        });
    }
    reply
}

fn details(
    ui: &mut egui::Ui,
    id: impl Hash + Copy,
    summary: &Summary,
    beside_group: &mut dyn FnMut(&mut egui::Ui, &Group),
) {
    let query_id = egui::Id::new((id, "query"));
    let mut query = ui
        .data_mut(|data| data.get_temp::<String>(query_id))
        .unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut query)
                .hint_text("Search these details")
                .desired_width(240.0),
        );
        save_button(ui, id, summary);
    });
    ui.data_mut(|data| data.insert_temp(query_id, query.clone()));
    save_status(ui, id);

    let groups: Vec<&Group> = summary
        .groups
        .iter()
        .filter(|group| !group.lines.is_empty())
        .collect();
    let only_one = groups.len() == 1;
    let mut shown = 0;
    for group in &groups {
        let lines = matching(group, &query);
        if lines.is_empty() {
            continue;
        }
        shown += 1;
        egui::CollapsingHeader::new(format!("{} ({})", group.title, lines.len()))
            .id_salt((id, "group", &group.title))
            .default_open(only_one)
            .show(ui, |ui| {
                beside_group(ui, group);
                // One line per row, so the list can be drawn by row however long it is.
                let row_height =
                    ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y;
                egui::ScrollArea::vertical()
                    .id_salt((id, "rows", &group.title))
                    .max_height(GROUP_MAX_HEIGHT)
                    .min_scrolled_height(GROUP_MIN_HEIGHT)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_height, lines.len(), |ui, range| {
                        for line in &lines[range] {
                            ui.add(egui::Label::new(*line).truncate())
                                .on_hover_text(*line);
                        }
                    });
            });
    }
    if shown == 0 && !query.trim().is_empty() {
        ui.label("Nothing here matches that search.");
    }
}

fn save_button(ui: &mut egui::Ui, id: impl Hash + Copy, summary: &Summary) {
    let clicked = ui.button("Save details to a file").clicked();
    let Some(path) = crate::ui::picker::Dialog::new()
        .of((id, "save"))
        .set_title("Save the details to a file")
        .set_file_name("details.txt")
        .save_file_if(ui.ctx(), clicked)
    else {
        return;
    };
    // A text file the reader named, possibly on a slow disk: never written on
    // the window's thread.
    let text = export_text(summary);
    let slot = status_slot(ui.ctx(), id);
    let context = ui.ctx().clone();
    std::thread::spawn(move || {
        let message = match std::fs::write(&path, text) {
            Ok(()) => format!("Saved to {}.", path.display()),
            Err(error) => format!("Could not save the details: {error}."),
        };
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(message);
        }
        context.request_repaint();
    });
}

type StatusSlot = Arc<Mutex<Option<String>>>;

fn status_slot(context: &egui::Context, id: impl Hash) -> StatusSlot {
    let key = egui::Id::new((id, "save-status"));
    context.data_mut(|data| {
        data.get_temp_mut_or_insert_with::<StatusSlot>(key, Default::default)
            .clone()
    })
}

fn save_status(ui: &mut egui::Ui, id: impl Hash) {
    let slot = status_slot(ui.ctx(), id);
    let message = slot.lock().ok().and_then(|slot| slot.clone());
    if let Some(message) = message {
        ui.label(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Summary {
        Summary {
            headline: "8 games renamed".into(),
            outcomes: vec![("renamed".into(), 8), ("left as they are".into(), 2)],
            groups: vec![
                Group {
                    title: "Sega Saturn".into(),
                    lines: vec!["Panzer Dragoon".into(), "Nights into Dreams".into()],
                },
                Group {
                    title: "Super Nintendo".into(),
                    lines: vec!["Super Metroid".into()],
                },
                Group {
                    title: "Empty".into(),
                    lines: vec![],
                },
            ],
        }
    }

    #[test]
    fn a_search_keeps_matching_lines_and_a_group_named_by_it_keeps_all() {
        let summary = summary();
        assert_eq!(
            matching(&summary.groups[0], ""),
            ["Panzer Dragoon", "Nights into Dreams"]
        );
        assert_eq!(
            matching(&summary.groups[0], "NIGHTS"),
            ["Nights into Dreams"]
        );
        assert_eq!(matching(&summary.groups[0], "saturn").len(), 2);
        assert!(matching(&summary.groups[1], "zelda").is_empty());
    }

    #[test]
    fn the_saved_file_holds_every_group_whatever_the_search_says() {
        let text = export_text(&summary());
        assert!(text.starts_with("8 games renamed\n8 renamed\n2 left as they are\n"));
        assert!(text.contains("Sega Saturn (2)\n  Panzer Dragoon\n  Nights into Dreams\n"));
        assert!(text.contains("Super Nintendo (1)\n  Super Metroid\n"));
        assert!(
            !text.contains("Empty"),
            "a group with nothing in it is left out"
        );
    }

    fn render(summary: &Summary, dismissible: bool) -> (egui::FullOutput, Reply) {
        let context = egui::Context::default();
        let mut reply = Reply::Nothing;
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                reply = show(ui, "result-card-test", summary, dismissible);
            });
        });
        (output, reply)
    }

    fn drawn(output: &egui::FullOutput, needle: &str) -> bool {
        fn walk(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.text().contains(needle),
                egui::Shape::Vec(inner) => inner.iter().any(|shape| walk(shape, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|clipped| walk(&clipped.shape, needle))
    }

    #[test]
    fn the_card_shows_counts_and_keeps_its_lines_collapsed() {
        let (output, reply) = render(&summary(), true);
        assert!(drawn(&output, "8 games renamed"));
        assert!(drawn(&output, "8 renamed"));
        assert!(drawn(&output, "Technical details"));
        assert!(drawn(&output, "Dismiss"));
        assert!(
            !drawn(&output, "Panzer Dragoon"),
            "the lines stay behind the disclosure"
        );
        assert_eq!(reply, Reply::Nothing);
    }

    #[test]
    fn a_card_that_cannot_be_dismissed_has_no_dismiss_button_and_one_without_lines_no_details() {
        let (output, _) = render(&summary(), false);
        assert!(!drawn(&output, "Dismiss"));
        let bare = Summary {
            headline: "Done".into(),
            ..Summary::default()
        };
        let (output, _) = render(&bare, true);
        assert!(!drawn(&output, "Technical details"));
    }
}

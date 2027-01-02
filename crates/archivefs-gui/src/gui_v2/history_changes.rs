//! What one History entry says of a rename beyond its heading: when it ran,
//! how many games it was for and how each ended, and every old and new name.
//! All of it is read from the entry's own record; what that does not say is
//! not said here either.

use std::cell::{OnceCell, RefCell};

use archivefs_core::dat::rename_apply::model::{EntryState, RenameTransaction};
use archivefs_core::dat::rom_organisation::game_rename::{GamesDone, was_moved};
use archivefs_core::dat::rom_organisation::swap_groups;
use eframe::egui;

/// The names shown at once; the list scrolls within this height.
const LIST_HEIGHT: f32 = 260.0;

/// One file by its old and its new name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    line: String,
    /// The same in lower case, for the search.
    sought: String,
}

impl Change {
    /// Whether the old or the new name holds `needle`, given in lower case.
    pub(super) fn names(&self, needle: &str) -> bool {
        self.sought.contains(needle)
    }
}

/// The old and new names of one entry. A rename of very many games has very
/// many: they are made when the entry is opened or searched, and what a search
/// found is kept until other words are sought.
#[derive(Default)]
pub(super) struct Names {
    made: OnceCell<Vec<Change>>,
    found: RefCell<Option<(String, bool)>>,
}

impl Names {
    pub(super) fn all(&self, transaction: &RenameTransaction) -> &[Change] {
        self.made
            .get_or_init(|| of(&swap_groups::netted_for_display(transaction)))
    }

    /// Whether one of them holds `needle`, given in lower case.
    pub(super) fn hold(&self, transaction: &RenameTransaction, needle: &str) -> bool {
        let mut found = self.found.borrow_mut();
        if let Some((sought, held)) = found.as_ref()
            && sought == needle
        {
            return *held;
        }
        let held = self
            .all(transaction)
            .iter()
            .any(|change| change.names(needle));
        *found = Some((needle.to_string(), held));
        held
    }
}

// All of it comes from the entry's record: two entries differ by that, and a
// copy makes its own again.
impl Clone for Names {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for Names {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Names {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Names")
    }
}

/// Every file of a rename, as the whole rename changed it (a temporary name
/// on the way is left out by the caller).
fn of(transaction: &RenameTransaction) -> Vec<Change> {
    transaction
        .entries
        .iter()
        .map(|entry| {
            // A file that kept its name was moved: where to says more.
            let new = if entry.original_basename == entry.proposed_basename {
                entry.destination_path.display().to_string()
            } else {
                entry.proposed_basename.clone()
            };
            let ended = match entry.state {
                EntryState::RolledBack => " (put back)",
                EntryState::RollingBack | EntryState::RollbackFailed => " (not put back yet)",
                _ if was_moved(entry) => "",
                EntryState::ApplyFailed => " (failed)",
                _ => " (not changed)",
            };
            // No arrow: the font has none and would show an empty box.
            let line = format!("{} > {new}{ended}", entry.original_basename);
            Change {
                sought: line.to_lowercase(),
                line,
            }
        })
        .collect()
}

/// When it ran and how long it took; nothing when the record does not say.
pub(super) fn ran_line(ran: Option<(u64, u64)>) -> Option<String> {
    let (begun, ended) = ran?;
    let took = match ended.checked_sub(begun)? {
        0 => "under 1s".to_string(),
        seconds => super::job_card::duration(std::time::Duration::from_secs(seconds)),
    };
    Some(format!(
        "Started {} · finished {} · took {took}",
        super::history_view::format_time(begun),
        super::history_view::format_time(ended),
    ))
}

/// "147 games · 145 done · 1 skipped · 1 failed".
pub(super) fn done_line(done: Option<GamesDone>) -> Option<String> {
    let done = done.filter(|done| done.total > 0)?;
    Some(format!(
        "{} {} · {} done · {} skipped · {} failed",
        done.total,
        if done.total == 1 { "game" } else { "games" },
        done.renamed,
        done.left,
        done.failed,
    ))
}

/// The old and new names, folded away, and not made, until they are asked for.
pub(super) fn show(ui: &mut egui::Ui, names: &Names, transaction: &RenameTransaction) {
    egui::CollapsingHeader::new("Old and new names")
        .id_salt("old and new names")
        .show(ui, |ui| {
            let changes = names.all(transaction);
            ui.weak(match changes.len() {
                1 => "1 file".to_string(),
                files => format!("{files} files"),
            });
            let id = ui.id().with("sought");
            let mut sought = ui.data_mut(|data| data.get_temp::<String>(id).unwrap_or_default());
            if changes.len() > 10 {
                ui.add(
                    egui::TextEdit::singleline(&mut sought)
                        .hint_text("find a name")
                        .id_salt("find a name"),
                );
                ui.data_mut(|data| data.insert_temp(id, sought.clone()));
            }
            let needle = sought.trim().to_lowercase();
            let shown: Vec<&Change> = changes
                .iter()
                .filter(|change| needle.is_empty() || change.names(&needle))
                .collect();
            if shown.is_empty() {
                ui.weak("No old or new name has this in it.");
                return;
            }
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical()
                .id_salt("names")
                .max_height(LIST_HEIGHT)
                // Inside the page's own scroll area it would show two rows.
                .min_scrolled_height(LIST_HEIGHT)
                .auto_shrink([false, true])
                .show_rows(ui, height, shown.len(), |ui, rows| {
                    for change in &shown[rows] {
                        ui.add(egui::Label::new(&change.line).truncate())
                            .on_hover_text(&change.line);
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_said_only_when_it_is_recorded() {
        assert_eq!(ran_line(None), None);
        let line = ran_line(Some((1_800_000_000, 1_800_000_134))).unwrap();
        assert!(line.ends_with("took 2m 14s"), "{line}");
        let line = ran_line(Some((1_800_000_000, 1_800_000_000))).unwrap();
        assert!(line.ends_with("took under 1s"), "{line}");
    }

    /// The names of a large rename are not made for a closed entry, and a
    /// search that was answered is not done again.
    #[test]
    fn names_are_made_when_asked_for_and_a_search_is_kept() {
        let transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
            "transaction_id": "t", "plan_generation": 1, "created_at_unix": 1,
            "source_scan_root": "/library", "entries": []
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        let names = Names::default();
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(ui, &names, &transaction)
        });
        assert!(names.made.get().is_none(), "closed");
        assert!(!names.hold(&transaction, "mario"));
        assert_eq!(*names.found.borrow(), Some(("mario".to_string(), false)));
        // Kept: the same words are not sought again.
        *names.found.borrow_mut() = Some(("mario".to_string(), true));
        assert!(names.hold(&transaction, "mario"));
        assert!(!names.hold(&transaction, "zelda"));
    }

    #[test]
    fn the_games_are_counted_by_how_they_ended() {
        let done = GamesDone {
            total: 147,
            renamed: 145,
            failed: 1,
            left: 1,
        };
        assert_eq!(
            done_line(Some(done)).unwrap(),
            "147 games · 145 done · 1 skipped · 1 failed"
        );
        assert_eq!(done_line(None), None);
        assert_eq!(done_line(Some(GamesDone::default())), None);
    }
}

//! "Forget this drive" (owner 2026-12-24): a drive that is disconnected for
//! good stops being listed. Only EmuWiz's own records change: the mount each
//! save folder was on (`save-folder-mounts.json`) and the kept saves of the
//! last check (`save-centre-last-check.json`). No save file, backup or
//! snapshot is opened, moved or deleted, on any drive. Connected again, the
//! drive's saves are found by the next check as usual.

use super::saves_states::{DISCONNECTED, not_checked_now};
use eframe::egui;
use std::path::{Path, PathBuf};

/// The button under the disconnected note, one per drive.
pub(super) const OFFER: &str = "Forget this drive…";
/// What forgetting does, said before it is done.
pub(super) const EXPLAIN: &str = "EmuWiz stops listing the saves it last found on this drive. No save file, backup or snapshot is deleted, on this drive or any other. If you connect the drive again, its saves are found again as usual.";

#[derive(Debug, Default)]
pub(super) struct State {
    /// The last check's disconnected save folders, each with its drive.
    pub(super) disconnected: Vec<(PathBuf, PathBuf)>,
    /// The drive whose Forget is being confirmed.
    asked: Option<PathBuf>,
    /// What the last Forget did, in the person's words.
    done: Option<String>,
}

/// What a click asked for; carried to the next frame, when the page's list
/// is not borrowed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Ask(PathBuf),
    Cancel,
    Forget(PathBuf),
}

fn request_id() -> egui::Id {
    egui::Id::new("save-centre-forget-drive")
}

/// The drives offered, in order, each with its folders: only drives with a
/// disconnected folder (never one that answers or is merely slow).
pub(super) fn drives(disconnected: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let mut drives: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for (folder, drive) in disconnected {
        match drives.iter_mut().find(|(known, _)| known == drive) {
            Some((_, folders)) => {
                if !folders.contains(folder) {
                    folders.push(folder.clone());
                }
            }
            None => drives.push((drive.clone(), vec![folder.clone()])),
        }
    }
    drives
}

/// The saves kept from the last check that `drive` (its `folders`) holds.
fn on_drive(record_path: &Path, drive: &Path, folders: &[PathBuf]) -> bool {
    record_path.starts_with(drive) || folders.iter().any(|folder| record_path.starts_with(folder))
}

/// Takes `drive`'s kept saves, and the notes naming its folders, off the
/// list. Saves that were read this time are never taken off. Returns how
/// many saves were taken off.
pub(super) fn forget_in_list(
    inventory: &mut archivefs_core::persistent_state_inventory::PersistentStateInventory,
    modified: &mut super::save_centre_rows::Modified,
    name_matches: &mut super::saves_states::NameMatches,
    card_looks: &mut super::save_centre_rows::CardLooks,
    drive: &Path,
    folders: &[PathBuf],
) -> usize {
    let before = inventory.records.len();
    let mut gone = Vec::new();
    inventory.records.retain(|record| {
        let forget = not_checked_now(record) && on_drive(&record.path, drive, folders);
        if forget {
            gone.push(record.path.clone());
        }
        !forget
    });
    for path in &gone {
        modified.remove(path);
        name_matches.remove(path);
        card_looks.remove(path);
    }
    inventory.warnings.retain(|warning| {
        !(warning.ends_with(DISCONNECTED)
            && folders
                .iter()
                .any(|folder| warning.contains(&format!("{} ", folder.display()))))
    });
    before - inventory.records.len()
}

/// Shows, under the disconnected note, Forget for each drive; a click is
/// done by [`apply`] on the next frame.
pub(super) fn offer(ui: &mut egui::Ui, state: &State, kept: &[&Path], checking: bool) {
    if let Some(done) = &state.done {
        ui.label(done.as_str());
    }
    for (drive, folders) in drives(&state.disconnected) {
        let saves = kept
            .iter()
            .filter(|path| on_drive(path, &drive, &folders))
            .count();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "Disconnected drive {}: {} listed from the last check.",
                drive.display(),
                kept_items(saves)
            ));
            if state.asked.as_ref() != Some(&drive) && ui.button(OFFER).clicked() {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(request_id(), Request::Ask(drive.clone())));
            }
        });
        if state.asked.as_ref() == Some(&drive) {
            ui.group(|ui| {
                ui.label(EXPLAIN);
                ui.horizontal(|ui| {
                    let forget = ui
                        .add_enabled(!checking, egui::Button::new("Forget this drive"))
                        .on_disabled_hover_text(
                            "Available when the check that is running finishes.",
                        );
                    if forget.clicked() {
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(request_id(), Request::Forget(drive.clone()));
                        });
                    }
                    if ui.button("Cancel").clicked() {
                        ui.ctx()
                            .data_mut(|data| data.insert_temp(request_id(), Request::Cancel));
                    }
                });
            });
        }
    }
}

/// Does what [`offer`] was asked last frame. Forget changes the list at
/// once and the two record files on a short worker thread.
/// What a count of kept records is, in plain words: the same records the
/// page's tiles count apart as game saves, save states and memory cards, so
/// one number never reads as only "saves".
pub(super) fn kept_items(count: usize) -> String {
    if count == 1 {
        "1 save, save state or memory card".to_string()
    } else {
        format!("{count} saves, save states and memory cards")
    }
}

/// The sentence shown once a drive is forgotten, with the count in plain words.
fn forgotten(drive: &Path, taken: usize) -> String {
    let verb = if taken == 1 { "is" } else { "are" };
    format!(
        "Forgot {}: {} from it {verb} no longer listed. No file was deleted.",
        drive.display(),
        kept_items(taken)
    )
}

pub(super) fn apply(context: &egui::Context, saves: &mut super::saves_states::SavesStatesState) {
    let Some(request) = context.data_mut(|data| {
        let request = data.get_temp::<Request>(request_id());
        data.remove::<Request>(request_id());
        request
    }) else {
        return;
    };
    match request {
        Request::Ask(drive) => {
            saves.forget.asked = Some(drive);
            saves.forget.done = None;
        }
        Request::Cancel => saves.forget.asked = None,
        Request::Forget(drive) => {
            saves.forget.asked = None;
            if saves.loading {
                return;
            }
            let Some((_, folders)) = drives(&saves.forget.disconnected)
                .into_iter()
                .find(|(known, _)| *known == drive)
            else {
                return;
            };
            let Some(inventory) = saves.inventory.as_mut() else {
                return;
            };
            let taken = forget_in_list(
                inventory,
                &mut saves.modified,
                &mut saves.name_matches,
                &mut saves.card_looks,
                &drive,
                &folders,
            );
            saves
                .forget
                .disconnected
                .retain(|(_, known)| *known != drive);
            saves.forget.done = Some(forgotten(&drive, taken));
            forget_records(
                drive,
                inventory.clone(),
                saves.modified.clone(),
                saves.name_matches.clone(),
            );
        }
    }
}

/// The record files, off the page's thread: the drive's folders out of the
/// mounts file, and the list as it is now kept for the next opening.
#[cfg(not(test))]
fn forget_records(
    drive: PathBuf,
    inventory: archivefs_core::persistent_state_inventory::PersistentStateInventory,
    modified: super::save_centre_rows::Modified,
    name_matches: super::saves_states::NameMatches,
) {
    let _ = std::thread::Builder::new()
        .name("save-centre-forget-drive".into())
        .spawn(move || {
            let file = super::saves_states::folder_mounts::default_path();
            if let Err(error) = super::saves_states::folder_mounts::forget(file.as_deref(), &drive)
            {
                log::debug!("save centre: forgotten drive not written: {error}");
            }
        });
    super::save_centre_kept::keep_in_background(inventory, modified, name_matches);
}

#[cfg(test)]
fn forget_records(
    drive: PathBuf,
    _inventory: archivefs_core::persistent_state_inventory::PersistentStateInventory,
    _modified: super::save_centre_rows::Modified,
    _name_matches: super::saves_states::NameMatches,
) {
    let _ = super::saves_states::folder_mounts::forget(None, &drive);
}

#[cfg(test)]
mod tests;

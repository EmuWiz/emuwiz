//! "Old records with nothing on them" in Clean Up Library: what can be
//! retired in one batch, by folder, and what stays and why. Nothing happens
//! from here; the window asks again before it does.

use std::collections::BTreeSet;
use std::path::PathBuf;

use archivefs_core::library_cleanup::empty_records::{EmptyGroup, EmptyRecords};
use eframe::egui;

/// The folders ticked beforehand: those whose drive is known to be there.
pub(super) fn ticked_first(offer: &EmptyRecords) -> BTreeSet<PathBuf> {
    offer
        .groups
        .iter()
        .filter(|group| group.drive_known)
        .map(|group| group.folder.clone())
        .collect()
}

/// What one folder's tick says.
fn group_line(group: &EmptyGroup) -> String {
    let removed = if group.removed {
        ", taken out of your settings"
    } else {
        ""
    };
    format!("{}{removed}: {}", group.folder.display(), group.count())
}

/// What is known of the records of a folder.
fn details(group: &EmptyGroup) -> Vec<String> {
    let mut lines = Vec::new();
    if group.likely_elsewhere > 0 {
        lines.push(format!(
            "{}: likely the same file as a game you have (same name, size and date; the contents were not compared)",
            group.likely_elsewhere
        ));
    }
    if group.same_name > 0 {
        lines.push(format!(
            "{}: a game you have has the same name, but another size or date, or several fit",
            group.same_name
        ));
    }
    if !group.drive_known {
        lines.push(
            "EmuWiz did not record which drive this folder was on. Tick it only if no drive you still use belongs here."
                .into(),
        );
    }
    lines
}

/// What stays, one line per reason that has any.
fn staying(offer: &EmptyRecords) -> Vec<String> {
    [
        (
            offer.only_trace,
            "no game here has that name, so the old record is the only trace of it",
        ),
        (offer.own_title, "it has a title of its own"),
        (
            offer.holds_something,
            "a checksum, check result, save, cheat, details or picture belongs to it",
        ),
        (
            offer.not_shown,
            "the drive did not answer, or it is not certain that the file is gone",
        ),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, why)| format!("{count} stay: {why}"))
    .collect()
}

pub(super) fn card(ui: &mut egui::Ui, offer: &EmptyRecords, chosen: &mut BTreeSet<PathBuf>) {
    if *offer == EmptyRecords::default() {
        return;
    }
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Old records with nothing on them");
        ui.label(
            "Their files are gone, and nothing proves where the games went. They hold no identity, \
             details, saves, collection or choice of yours. They are only removed if you ask.",
        );
        for group in &offer.groups {
            let mut ticked = chosen.contains(&group.folder);
            if ui.checkbox(&mut ticked, group_line(group)).changed() {
                if ticked {
                    chosen.insert(group.folder.clone());
                } else {
                    chosen.remove(&group.folder);
                }
            }
            ui.indent(("empty-records", &group.folder), |ui| {
                for line in details(group) {
                    ui.weak(line);
                }
                egui::CollapsingHeader::new("Examples")
                    .id_salt(("empty-records-examples", &group.folder))
                    .show(ui, |ui| {
                        for path in &group.examples {
                            ui.monospace(path.display().to_string());
                        }
                    });
            });
        }
        for line in staying(offer) {
            ui.label(line);
        }
    });
}

/// "Remove empty old records (n)…". True when it is asked for.
pub(super) fn button(ui: &mut egui::Ui, offer: &EmptyRecords, chosen: &BTreeSet<PathBuf>) -> bool {
    let count = offer.count_in(chosen);
    !offer.groups.is_empty()
        && ui
            .add_enabled(
                count > 0,
                egui::Button::new(format!("Remove empty old records ({count})\u{2026}")),
            )
            .clicked()
}

/// The question before anything is changed.
pub(super) fn confirm(ui: &mut egui::Ui, offer: &EmptyRecords, chosen: &BTreeSet<PathBuf>) {
    ui.strong("Remove these old records?");
    ui.add_space(4.0);
    for group in offer
        .groups
        .iter()
        .filter(|group| chosen.contains(&group.folder))
    {
        ui.label(format!("\u{2022} {}", group_line(group)));
        for line in details(group) {
            ui.weak(format!("  {line}"));
        }
    }
    ui.add_space(6.0);
    ui.label(
        "First everything is looked at again: if a file is back or a drive does not answer, nothing is changed. \
         Then EmuWiz makes a safe copy of the library database and removes the records in one step.",
    );
    ui.strong(
        "No game file is deleted, moved or changed. Undo in History puts every record back as it was.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_on_an_unrecorded_drive_is_not_ticked_and_every_count_is_said() {
        let offer = EmptyRecords {
            only_trace: 3,
            not_shown: 1,
            ..EmptyRecords::default()
        };
        assert!(ticked_first(&offer).is_empty());
        let stay = staying(&offer);
        assert_eq!(stay.len(), 2);
        assert!(stay[0].starts_with("3 stay") && stay[1].starts_with("1 stay"));
    }
}

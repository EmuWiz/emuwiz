//! "Old records with nothing on them" in Clean Up Library: what can be
//! retired in one batch, by folder, and what stays and why. It is part of
//! Clean Up Everything, which asks before anything happens.

use std::collections::BTreeSet;
use std::path::PathBuf;

use archivefs_core::library_cleanup::empty_records::{EmptyGroup, EmptyRecords, NotJudged};
use archivefs_core::storage_state::StorageState;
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

/// Why the records of a folder have no tick.
fn not_judged_line(group: &NotJudged) -> String {
    let why = match group.state {
        StorageState::Offline => "its storage is not connected",
        StorageState::PermissionDenied => "its storage refused EmuWiz access",
        _ => "its storage did not give an answer in time",
    };
    format!(
        "{}, taken out of your settings: {} cannot be judged: {why}",
        group.folder.display(),
        group.count
    )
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
            "{}: a game you have has the same name and size, but another date, or several fit",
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
        (
            offer.other_size,
            "a game here has that name but not that size, so it may have been another version",
        ),
        (offer.own_title, "it has a title of its own"),
        (
            offer.holds_something,
            "a checksum, check result, save, cheat, details or picture belongs to it",
        ),
        (
            offer.not_readable,
            "one of EmuWiz's own history files could not be read, so it is not known what belongs to them",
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
            "Their files were already gone, and nothing proves where the games went. They hold no identity, \
             details, saves, collection or choice of yours. Clean Up Everything removes the ticked records, never a game file.",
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
        for group in &offer.not_judged {
            ui.add_enabled(
                false,
                egui::Checkbox::new(&mut false, not_judged_line(group)),
            );
        }
        for line in staying(offer) {
            ui.label(line);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_on_an_unrecorded_drive_is_not_ticked_and_every_count_is_said() {
        let offer = EmptyRecords {
            only_trace: 3,
            other_size: 2,
            not_shown: 1,
            ..EmptyRecords::default()
        };
        assert!(ticked_first(&offer).is_empty());
        let stay = staying(&offer);
        let counts: Vec<_> = stay.iter().map(|line| &line[..6]).collect();
        assert_eq!(counts, ["3 stay", "2 stay", "1 stay"]);
    }

    #[test]
    fn records_that_cannot_be_judged_say_why_and_are_never_ticked_or_counted() {
        let away = NotJudged {
            folder: "/games/old".into(),
            state: StorageState::Offline,
            count: 4,
        };
        assert!(
            not_judged_line(&away).ends_with("4 cannot be judged: its storage is not connected")
        );
        let slow = NotJudged {
            state: StorageState::TimedOut,
            ..away.clone()
        };
        assert!(not_judged_line(&slow).ends_with("did not give an answer in time"));
        let offer = EmptyRecords {
            not_judged: vec![away.clone(), slow],
            ..EmptyRecords::default()
        };
        assert!(ticked_first(&offer).is_empty());
        assert_eq!(offer.count_in(&BTreeSet::from([away.folder])), 0);
    }
}

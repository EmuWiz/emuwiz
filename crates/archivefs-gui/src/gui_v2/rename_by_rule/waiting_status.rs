//! What earlier renames still wait for, and what repairs left: one line for
//! each system, and the rest on request.
//!
//! Something that is not finished says so in its line. Everything behind it
//! can be read under "Details": the rename just made apart from earlier ones,
//! then by system, each reason once. What cannot be told is said, never left
//! out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use archivefs_core::dat::rom_organisation::follow_left::Left;
use archivefs_core::dat::rom_organisation::follow_overview::{
    LeftInSystem, Overview, WaitingInSystem,
};
use eframe::egui;

use crate::ui::page_kit;

const SYSTEM_UNKNOWN: &str = "System not known";

fn number(n: usize) -> String {
    crate::gui_v2::browse_play::thousands(n)
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}

fn shown(system: &Option<String>) -> &str {
    system.as_deref().unwrap_or(SYSTEM_UNKNOWN)
}

/// How much waits: games, or renames where the record that names the games
/// cannot be read.
fn how_much(games: usize, renames: usize) -> String {
    if games > 0 {
        count(games, "game", "games")
    } else {
        count(renames, "rename", "renames")
    }
}

fn short(why: Left) -> &'static str {
    match why {
        Left::SharedName => "shared name",
        Left::Conflict => "conflicting",
        Left::NotMatched => "not matched",
        Left::Unresolved => "game not known",
    }
}

fn left_words(one: &LeftInSystem) -> String {
    let mut words = format!(
        "{} put right",
        count(one.put_right, "picture or manual", "pictures and manuals")
    );
    if !one.left.is_empty() {
        let reasons: Vec<String> = Left::ALL
            .into_iter()
            .map(|why| (why, one.left.values().filter(|left| **left == why).count()))
            .filter(|(_, files)| *files > 0)
            .map(|(why, files)| format!("{} {}", short(why), number(files)))
            .collect();
        words = format!(
            "{words}, {} left as {} ({})",
            number(one.left.len()),
            if one.left.len() == 1 {
                "it is"
            } else {
                "they are"
            },
            reasons.join(", ")
        );
    }
    if !one.failed.is_empty() {
        words = format!(
            "{words}, {} could not be put right",
            number(one.failed.len())
        );
    }
    words
}

/// One line for each system, those with something unfinished first, then by
/// how much.
fn lines(all: &Overview, left: &[LeftInSystem]) -> Vec<String> {
    let mut systems: BTreeMap<&str, (usize, usize, Option<&LeftInSystem>)> = BTreeMap::new();
    for one in &all.waiting {
        let at = systems.entry(shown(&one.system)).or_default();
        at.0 += one.games;
        at.1 += one.renames.len();
    }
    for one in left {
        systems.entry(shown(&one.system)).or_default().2 = Some(one);
    }
    let mut systems: Vec<_> = systems.into_iter().collect();
    systems.sort_by_key(|(system, (games, renames, _))| {
        (std::cmp::Reverse((*games, *renames)), *system)
    });
    systems
        .into_iter()
        .map(|(system, (games, renames, left))| {
            let waits = (renames > 0).then(|| {
                format!(
                    "artwork or game lists not finished for {}",
                    how_much(games, renames)
                )
            });
            let parts: Vec<String> = waits.into_iter().chain(left.map(left_words)).collect();
            format!("{system}: {}.", parts.join("; "))
        })
        .collect()
}

fn why(one: &WaitingInSystem) -> String {
    let words = match &one.why {
        Some(why) => why.words_without_place(),
        None => "not finished, and no reason was noted".into(),
    };
    let mut letters = words.chars();
    let words: String = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default();
    format!("{words} ({})", how_much(one.games, one.renames.len()))
}

/// Of the rename just made on this page, as against an earlier one.
fn is_current(one: &WaitingInSystem, just_made: &[String]) -> bool {
    just_made.iter().any(|id| one.renames.contains(id))
}

/// The lines, and everything behind them. Whether "Finish pending" was
/// pressed.
pub(super) fn show(
    ui: &mut egui::Ui,
    all: &Overview,
    left: &[LeftInSystem],
    just_made: &[String],
    busy: bool,
) -> bool {
    for line in lines(all, left) {
        ui.add(egui::Label::new(line).wrap());
    }
    let mut pressed = false;
    if !all.waiting.is_empty() {
        ui.label("The games themselves are renamed, and you can go on renaming.");
        ui.add_enabled_ui(!busy, |ui| {
            pressed =
                page_kit::secondary_button(ui, "Finish pending artwork and game list updates")
                    .clicked();
        });
    }
    egui::CollapsingHeader::new("Details")
        .id_salt("rename-waiting-details")
        .show(ui, |ui| details(ui, all, left, just_made));
    pressed
}

fn details(ui: &mut egui::Ui, all: &Overview, left: &[LeftInSystem], just_made: &[String]) {
    for (title, current) in [("The last rename", true), ("Earlier renames", false)] {
        let mut part: BTreeMap<&str, Vec<&WaitingInSystem>> = BTreeMap::new();
        for one in &all.waiting {
            if is_current(one, just_made) == current {
                part.entry(shown(&one.system)).or_default().push(one);
            }
        }
        if part.is_empty() {
            continue;
        }
        ui.strong(title);
        for (system, waiting) in part {
            ui.label(system);
            for one in waiting {
                ui.add(egui::Label::new(format!("\u{2022} {}", why(one))).wrap());
            }
        }
    }
    let mut failed: BTreeMap<&str, usize> = BTreeMap::new();
    for why in left.iter().flat_map(|one| one.failed.values()) {
        *failed.entry(why).or_default() += 1;
    }
    if !failed.is_empty() {
        ui.strong("Could not be put right");
        for (why, files) in failed {
            let words = format!("\u{2022} {why} ({})", count(files, "file", "files"));
            ui.add(egui::Label::new(words).wrap());
        }
    }
    let kept: BTreeSet<Left> = left
        .iter()
        .flat_map(|one| one.left.values().copied())
        .collect();
    if !kept.is_empty() {
        ui.strong("Left as they are");
        for why in Left::ALL {
            if kept.contains(&why) {
                let words = format!("\u{2022} {}: {}", short(why), why.recorded());
                ui.add(egui::Label::new(words).wrap());
            }
        }
    }
    egui::CollapsingHeader::new("Technical details")
        .id_salt("rename-waiting-technical")
        .show(ui, |ui| {
            let places: BTreeSet<_> = all
                .waiting
                .iter()
                .filter_map(|one| one.why.as_ref()?.place())
                .collect();
            for place in places {
                ui.add(egui::Label::new(place.display().to_string()).wrap());
            }
            for one in all.waiting.iter().filter(|one| one.folder.is_none()) {
                for id in &one.renames {
                    ui.label(format!("Rename {id}: its system is not known."));
                }
            }
            let failed = left.iter().flat_map(|one| &one.failed);
            let kept = left.iter().flat_map(|one| &one.left);
            let files: Vec<(&str, &Path)> = failed
                .map(|(file, _)| ("could not be put right", file.as_path()))
                .chain(kept.map(|(file, why)| (short(*why), file.as_path())))
                .collect();
            // Thousands of files are possible: only the rows in view are drawn.
            let row = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both()
                .id_salt("rename-left-files")
                .max_height(220.0)
                .auto_shrink([false, true])
                .show_rows(ui, row, files.len(), |ui, range| {
                    for (why, file) in &files[range] {
                        let words = format!("{why}: {}", file.display());
                        ui.add(egui::Label::new(words).extend());
                    }
                });
        });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::follow_waiting::Waiting;

    pub(in super::super) fn waiting(system: &str, games: usize) -> WaitingInSystem {
        WaitingInSystem {
            folder: Some(format!("/games/{system}").into()),
            system: Some(system.into()),
            why: Some(Waiting::DriveAway),
            games,
            renames: BTreeSet::from([format!("1-{system}")]),
            newest_unix: 1,
        }
    }

    #[test]
    fn each_system_has_one_line_with_what_waits_and_what_was_left() {
        let mut unknown = waiting("", 0);
        (unknown.folder, unknown.system) = (None, None);
        let all = Overview {
            waiting: vec![
                unknown,
                waiting("Game Boy", 1),
                waiting("ZX Spectrum", 4000),
                waiting("ZX Spectrum", 2),
            ],
        };
        let left = |system: &str, files: &[(&str, Left)]| LeftInSystem {
            system: Some(system.into()),
            put_right: 1200,
            left: files
                .iter()
                .map(|(file, why)| (file.into(), *why))
                .collect(),
            failed: BTreeMap::new(),
        };
        let mut left = [
            left("PC-8800", &[]),
            left(
                "ZX Spectrum",
                &[
                    ("a", Left::SharedName),
                    ("b", Left::NotMatched),
                    ("c", Left::SharedName),
                ],
            ),
        ];
        left[0]
            .failed
            .insert("d".into(), "it could not be read".into());
        assert_eq!(
            lines(&all, &left),
            [
                "ZX Spectrum: artwork or game lists not finished for 4,002 games; 1,200 pictures and manuals put right, 3 left as they are (shared name 2, not matched 1).",
                "Game Boy: artwork or game lists not finished for 1 game.",
                "System not known: artwork or game lists not finished for 1 rename.",
                "PC-8800: 1,200 pictures and manuals put right, 1 could not be put right.",
            ]
        );
    }

    #[test]
    fn the_rename_just_made_is_told_apart_from_earlier_ones() {
        let one = waiting("ZX Spectrum", 2);
        assert!(is_current(&one, &["1-ZX Spectrum".into()]));
        assert!(!is_current(&one, &["1-Game Boy".into()]));
        assert!(!is_current(&one, &[]));
    }
}

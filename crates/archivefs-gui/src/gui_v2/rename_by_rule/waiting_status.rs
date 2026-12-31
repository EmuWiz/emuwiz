//! What earlier renames still wait for: one line, and the rest on request.
//!
//! The line says for which systems. Everything behind it is kept and can be
//! read under "Details": the rename just made apart from earlier ones, then
//! by system, each reason once. What cannot be told is said, never left out.

use std::collections::{BTreeMap, BTreeSet};

use archivefs_core::dat::rom_organisation::follow_overview::{Overview, WaitingInSystem};
use eframe::egui;

use crate::ui::page_kit;

/// Systems named in the line itself; the others are counted.
const NAMED: usize = 3;
const SYSTEM_UNKNOWN: &str = "System not known";

fn count(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        crate::gui_v2::browse_play::thousands(n),
        if n == 1 { one } else { many }
    )
}

fn system(one: &WaitingInSystem) -> &str {
    one.system.as_deref().unwrap_or(SYSTEM_UNKNOWN)
}

/// How much, for one system: its games, or the renames where the record that
/// names the games cannot be read.
fn how_much(games: usize, renames: usize) -> String {
    if games > 0 {
        count(games, "game", "games")
    } else {
        count(renames, "rename", "renames")
    }
}

/// "Artwork or game lists are not finished for ZX Spectrum (4,173 games),
/// PC-8800 (766 games) and 2 more systems."
fn line(all: &Overview) -> String {
    let mut by_system: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for one in &all.waiting {
        let at = by_system.entry(system(one)).or_default();
        at.0 += one.games;
        at.1 += one.renames.len();
    }
    let mut systems: Vec<_> = by_system.into_iter().collect();
    systems.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let more = systems.len().saturating_sub(NAMED);
    let mut named: Vec<String> = systems
        .iter()
        .take(NAMED)
        .map(|(system, (games, renames))| format!("{system} ({})", how_much(*games, *renames)))
        .collect();
    if more > 0 {
        named.push(count(more, "more system", "more systems"));
    }
    let last = named.pop().unwrap_or_default();
    let named = if named.is_empty() {
        last
    } else {
        format!("{} and {last}", named.join(", "))
    };
    format!("Artwork or game lists are not finished for {named}.")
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

/// The line, and everything behind it. Whether "Finish pending" was pressed.
pub(super) fn show(ui: &mut egui::Ui, all: &Overview, just_made: &[String], busy: bool) -> bool {
    ui.add(egui::Label::new(line(all)).wrap());
    ui.label("The games themselves are renamed, and you can go on renaming.");
    let mut pressed = false;
    ui.add_enabled_ui(!busy, |ui| {
        pressed = page_kit::secondary_button(ui, "Finish pending artwork and game list updates")
            .clicked();
    });
    egui::CollapsingHeader::new("Details")
        .id_salt("rename-waiting-details")
        .show(ui, |ui| details(ui, all, just_made));
    pressed
}

fn details(ui: &mut egui::Ui, all: &Overview, just_made: &[String]) {
    for (title, current) in [("The last rename", true), ("Earlier renames", false)] {
        let mut part: BTreeMap<&str, Vec<&WaitingInSystem>> = BTreeMap::new();
        for one in &all.waiting {
            if is_current(one, just_made) == current {
                part.entry(system(one)).or_default().push(one);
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
                    ui.label(format!("The record of rename {id} cannot be read."));
                }
            }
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
    fn many_renames_are_one_line_that_names_the_systems() {
        let mut unknown = waiting("", 0);
        (unknown.folder, unknown.system) = (None, None);
        let all = Overview {
            waiting: vec![
                waiting("ZX Spectrum", 4000),
                waiting("PC-8800", 5),
                waiting("Game Boy", 1),
                unknown.clone(),
            ],
        };
        assert_eq!(
            line(&all),
            "Artwork or game lists are not finished for ZX Spectrum (4,000 games), PC-8800 (5 games), Game Boy (1 game) and 1 more system."
        );
        let only = Overview {
            waiting: vec![unknown],
        };
        assert!(line(&only).ends_with("System not known (1 rename)."));
    }

    #[test]
    fn the_rename_just_made_is_told_apart_from_earlier_ones() {
        let one = waiting("ZX Spectrum", 2);
        assert!(is_current(&one, &["1-ZX Spectrum".into()]));
        assert!(!is_current(&one, &["1-Game Boy".into()]));
        assert!(!is_current(&one, &[]));
    }
}

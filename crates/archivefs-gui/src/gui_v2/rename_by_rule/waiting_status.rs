//! What earlier renames still wait for, and a repair that did not finish: one
//! line for each system, and the rest on request. A finished repair is told in
//! History, never here.
//!
//! Something that is not finished says so in its line. Everything behind it
//! can be read under "Details": the rename just made apart from earlier ones,
//! then by system, each reason once. What cannot be told is said, never left
//! out.

use std::collections::{BTreeMap, BTreeSet};

use archivefs_core::dat::rom_organisation::follow_overview::{Overview, WaitingInSystem};
use archivefs_core::dat::rom_organisation::picture_repair::RepairSummary;
use archivefs_core::platform::display_name_for;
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

/// What of `all` is the system's being shown; all of it when none is chosen.
pub(super) fn of_system(all: &Overview, system: &str) -> Overview {
    if system.is_empty() {
        return all.clone();
    }
    let name = Some(display_name_for(system));
    Overview {
        waiting: all
            .waiting
            .iter()
            .filter(|one| one.system.as_deref() == name)
            .cloned()
            .collect(),
        totals: all
            .totals
            .iter()
            .filter(|one| one.system.as_deref() == name)
            .cloned()
            .collect(),
    }
}

/// One line for each system, those with the most waiting first, then one for
/// each repair that did not finish.
fn lines(all: &Overview, unfinished: &[&RepairSummary]) -> Vec<String> {
    let mut totals: Vec<_> = all.totals.iter().collect();
    totals.sort_by_key(|one| {
        (
            std::cmp::Reverse((one.games, one.renames)),
            shown(&one.system),
        )
    });
    let waiting = totals.into_iter().map(|one| {
        format!(
            "{}: artwork or game lists not finished for {}.",
            shown(&one.system),
            how_much(one.games, one.renames)
        )
    });
    let stopped = unfinished.iter().map(|one| {
        format!(
            "{}: the picture repair did not finish. Run it again before using its Undo.",
            shown(&one.system)
        )
    });
    waiting.chain(stopped).collect()
}

fn why(one: &WaitingInSystem) -> String {
    let words = one
        .why
        .as_deref()
        .unwrap_or("not finished, and no reason was noted");
    let mut letters = words.chars();
    let words: String = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default();
    format!("{words} ({})", how_much(one.games, one.renames.len()))
}

/// The lines, and everything behind them. Whether "Finish pending" was
/// pressed.
pub(super) fn show(
    ui: &mut egui::Ui,
    all: &Overview,
    unfinished: &[&RepairSummary],
    busy: bool,
) -> bool {
    for line in lines(all, unfinished) {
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
    if all.waiting.is_empty() {
        return pressed;
    }
    egui::CollapsingHeader::new("Details")
        .id_salt("rename-waiting-details")
        .show(ui, |ui| details(ui, all));
    pressed
}

fn details(ui: &mut egui::Ui, all: &Overview) {
    for (title, current) in [("The last rename", true), ("Earlier renames", false)] {
        let mut part: BTreeMap<&str, Vec<&WaitingInSystem>> = BTreeMap::new();
        for one in &all.waiting {
            if one.current == current {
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
    egui::CollapsingHeader::new("Technical details")
        .id_salt("rename-waiting-technical")
        .show(ui, |ui| {
            let places: BTreeSet<_> = all.waiting.iter().flat_map(|one| &one.places).collect();
            for place in places {
                ui.add(egui::Label::new(place.display().to_string()).wrap());
            }
            for one in all.waiting.iter().filter(|one| one.folder.is_none()) {
                for id in &one.renames {
                    ui.label(format!("Rename {id}: its system is not known."));
                }
            }
        });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::follow_overview::SystemTotal;

    pub(in super::super) fn waiting(system: &str, games: usize) -> WaitingInSystem {
        WaitingInSystem {
            folder: Some(format!("/games/{system}").into()),
            system: Some(system.into()),
            current: false,
            why: Some("a drive did not answer".into()),
            places: BTreeSet::new(),
            games,
            renames: BTreeSet::from([format!("1-{system}")]),
        }
    }

    pub(in super::super) fn overview(waiting: Vec<WaitingInSystem>) -> Overview {
        let totals = waiting
            .iter()
            .map(|one| SystemTotal {
                system: one.system.clone(),
                games: one.games,
                renames: one.renames.len(),
            })
            .collect();
        Overview { waiting, totals }
    }

    #[test]
    fn a_system_shows_only_its_own_current_work_and_no_finished_repair() {
        let mut unknown = waiting("", 0);
        (unknown.folder, unknown.system) = (None, None);
        let all = overview(vec![
            unknown,
            waiting("Nintendo Game Boy", 1),
            waiting("ZX Spectrum", 4002),
        ]);
        assert_eq!(
            lines(&all, &[]),
            [
                "ZX Spectrum: artwork or game lists not finished for 4,002 games.",
                "Nintendo Game Boy: artwork or game lists not finished for 1 game.",
                "System not known: artwork or game lists not finished for 1 rename.",
            ]
        );
        assert_eq!(
            lines(&of_system(&all, "Game Boy"), &[]),
            ["Nintendo Game Boy: artwork or game lists not finished for 1 game."]
        );
        assert!(lines(&of_system(&all, "NES"), &[]).is_empty());
        let stopped = RepairSummary {
            system: Some("ZX Spectrum".into()),
            ..RepairSummary::default()
        };
        assert_eq!(
            lines(&Overview::default(), &[&stopped]),
            ["ZX Spectrum: the picture repair did not finish. Run it again before using its Undo."]
        );
    }
}

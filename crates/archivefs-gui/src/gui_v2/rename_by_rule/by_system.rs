//! Which systems a rename is about: how many games of each before it starts,
//! and the one being worked on while it runs.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use archivefs_core::platform::display_name_for;
use eframe::egui;

use archivefs_core::dat::rom_organisation::name_sources::{RuleGame, RuleRow};

use super::RuleState;
use crate::ui::page_kit;

/// The rows of the systems that are not being renamed now, and the games the
/// person had left out of them.
pub(super) struct SetAside {
    rows: Vec<RuleRow>,
    excluded: HashSet<PathBuf>,
}

/// Shown for games whose system the library does not know.
const NO_SYSTEM: &str = "System not known";

impl RuleState {
    fn system_shown(&self, path: &Path) -> &str {
        match self.platform_of(path) {
            "" => NO_SYSTEM,
            known => display_name_for(known),
        }
    }

    /// Whether this row's system is the one the rename is about.
    fn in_asked_system(&self, row: &RuleRow) -> bool {
        self.rename_only
            .as_ref()
            .is_none_or(|only| self.platform_of(&row.source) == only)
    }

    /// Whether the rename asked for covers this row: ticked, and of the one
    /// system when only that was chosen. Everything about a rename (its
    /// question, the folder check, the approval, Apply) asks this.
    pub(super) fn in_this_rename(&self, row: &RuleRow) -> bool {
        !self.excluded.contains(&row.source) && self.in_asked_system(row)
    }

    /// The system the list is showing and its ready games, when other systems
    /// have ready games too; `None` when there is nothing to tell apart.
    pub(super) fn system_apart(&self) -> Option<(String, usize)> {
        if self.system.is_empty() {
            return None;
        }
        let here = self.ready_in(&self.system);
        (here < self.ready_count()).then(|| (self.system.clone(), here))
    }

    fn ready_in(&self, system: &str) -> usize {
        self.memoised_exact(format!("ready in:{system}"), || {
            self.rows
                .iter()
                .filter(|row| {
                    row.preview.is_ok()
                        && !self.excluded.contains(&row.source)
                        && self.platform_of(&row.source) == system
                })
                .count()
        })
    }

    /// The games the open question is about.
    pub(super) fn asked_count(&self) -> usize {
        match &self.rename_only {
            Some(system) => self.ready_in(system),
            None => self.ready_count(),
        }
    }

    /// Takes the rows to rename off the list. Those of the systems that were
    /// not asked for are set aside, with their ticks, and come back after it.
    pub(super) fn take_rows_to_rename(&mut self) -> Vec<RuleRow> {
        let (mut rows, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.rows)
            .into_iter()
            .partition(|row| self.in_asked_system(row));
        self.rename_only = None;
        let excluded = std::mem::take(&mut self.excluded);
        rows.retain(|row| !excluded.contains(&row.source));
        self.set_aside = if others.is_empty() {
            self.forget_refresh();
            None
        } else {
            self.pause_refresh();
            let paths: HashSet<&Path> = others.iter().map(|row| row.source.as_path()).collect();
            Some(SetAside {
                excluded: excluded
                    .into_iter()
                    .filter(|path| paths.contains(path.as_path()))
                    .collect(),
                rows: others,
            })
        };
        rows
    }

    /// The rename of one system is over: the other systems are the list again.
    pub(super) fn put_other_systems_back(&mut self) {
        let Some(aside) = self.set_aside.take() else {
            return;
        };
        self.rows = aside.rows;
        self.excluded = aside.excluded;
        // An expired preview is made again for the games still here only.
        let here: HashSet<String> = self
            .rows
            .iter()
            .map(|row| self.platform_of(&row.source).to_owned())
            .collect();
        self.last_games.retain(|game| here.contains(&game.platform));
        // The system just renamed is no longer in the list to be shown.
        self.system.clear();
        self.page = 0;
        self.open = None;
        // Its Undo stays in view beside the systems that are left.
        self.last_rename_systems.clear();
        self.another_list();
    }

    /// The games Rename would rename, counted by system. Adds up to
    /// [`Self::ready_count`]: a filter on the list does not change it.
    pub(super) fn ready_by_system(&self) -> Vec<(String, usize)> {
        self.memoised_exact("ready by system".to_owned(), || {
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for row in &self.rows {
                if row.preview.is_ok() && !self.excluded.contains(&row.source) {
                    *counts.entry(self.system_shown(&row.source)).or_default() += 1;
                }
            }
            counts
                .into_iter()
                .map(|(name, files)| (name.to_owned(), files))
                .collect()
        })
    }

    /// The system, or systems, whose games are being renamed at this moment.
    /// Games that trade names are renamed together, so there can be several.
    pub(in crate::gui_v2) fn systems_at_work(&self) -> Option<String> {
        let control = self.apply_control.as_ref()?;
        let at_work = control.at_work.lock().ok()?;
        let systems: BTreeSet<&str> = at_work
            .iter()
            .filter(|path| !self.platform_of(path).is_empty())
            .map(|path| self.system_shown(path))
            .collect();
        let named: Vec<&str> = systems.iter().copied().take(3).collect();
        match systems.len() {
            0 => None,
            1..=3 => Some(named.join(", ")),
            many => Some(format!("{} and {} more", named.join(", "), many - 3)),
        }
    }
}

/// A row can stand for a game under another path (the playlist that leads its
/// discs): it is of the system of the games beside it. Where those are of
/// several systems nothing tells whose it is, so it stays without one and is
/// never part of a rename of one system.
pub(super) fn know_systems_of(
    platforms: &mut HashMap<PathBuf, String>,
    games: &[RuleGame],
    rows: &[RuleRow],
) {
    let unknown: Vec<&Path> = rows
        .iter()
        .map(|row| row.source.as_path())
        .filter(|path| !platforms.contains_key(*path))
        .collect();
    if unknown.is_empty() {
        return;
    }
    let mut beside: HashMap<Option<&Path>, BTreeSet<&str>> = HashMap::new();
    for game in games {
        beside
            .entry(game.path.parent())
            .or_default()
            .insert(&game.platform);
    }
    for path in unknown {
        if let Some(systems) = beside.get(&path.parent())
            && systems.len() == 1
            && let Some(system) = systems.first()
        {
            platforms.insert(path.to_path_buf(), (*system).to_owned());
        }
    }
}

/// The breakdown in the question before a rename.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState) {
    ui.add_space(6.0);
    if let Some(only) = &state.rename_only {
        ui.label(format!("System: {}", display_name_for(only)));
        let others = state.ready_count() - state.asked_count();
        if others > 0 {
            ui.label(format!(
                "Ready games on other systems: {others}. They are not renamed now and stay in the list."
            ));
        }
        ui.add_space(6.0);
        return;
    }
    let systems = state.ready_by_system();
    if let [(only, _)] = systems.as_slice() {
        ui.label(format!("System: {only}"));
    } else {
        ui.strong(format!("Games to rename on {} systems", systems.len()));
        egui::ScrollArea::vertical()
            .id_salt("rename-by-system")
            .max_height(200.0)
            .min_scrolled_height(200.0)
            .show(ui, |ui| {
                egui::Grid::new("rename-by-system-grid")
                    .num_columns(2)
                    .spacing([24.0, 4.0])
                    .show(ui, |ui| {
                        for (name, files) in &systems {
                            ui.label(name);
                            ui.label(files.to_string());
                            ui.end_row();
                        }
                    });
            });
        if !state.system.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "The list is showing only {}, but every system above is renamed.",
                    display_name_for(&state.system)
                ))
                .size(page_kit::BODY)
                .color(crate::ui::theme::blue::WARN),
            );
        }
    }
    ui.add_space(6.0);
}

#[cfg(test)]
#[path = "by_system_tests.rs"]
mod tests;

//! Which systems a rename is about: how many files of each before it starts,
//! and the one being worked on while it runs.
use std::collections::{BTreeMap, BTreeSet};

use archivefs_core::platform::display_name_for;
use eframe::egui;

use super::RuleState;
use crate::ui::page_kit;

/// Shown for games whose system the library does not know.
const NO_SYSTEM: &str = "System not known";

impl RuleState {
    fn system_shown(&self, path: &std::path::Path) -> &str {
        match self.platform_of(path) {
            "" => NO_SYSTEM,
            known => display_name_for(known),
        }
    }

    /// The files Rename would rename, counted by system. Adds up to
    /// [`Self::ready_count`]: a filter on the list does not change it.
    pub(super) fn ready_by_system(&self) -> Vec<(String, usize)> {
        self.memoised("ready by system".to_owned(), || {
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

/// The breakdown in the question before a rename.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState) {
    let systems = state.ready_by_system();
    ui.add_space(6.0);
    if let [(only, _)] = systems.as_slice() {
        ui.label(format!("System: {only}"));
    } else {
        ui.strong(format!("Files to rename on {} systems", systems.len()));
        egui::ScrollArea::vertical()
            .id_salt("rename-by-system")
            .max_height(200.0)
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

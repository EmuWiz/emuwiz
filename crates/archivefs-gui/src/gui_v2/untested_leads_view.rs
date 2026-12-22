//! One line and one button on a Museum game page: whether the public cheat
//! list (libretro-database, CC BY-SA 4.0) already installed by Cheats & Mods
//! has codes for this game. These are leads, not exhibits: EmuWiz has not
//! tested them, so nothing here is ticked, applied or called verified, and a
//! tested exhibit for the game is always shown above this line.
//!
//! The lookup reads the cached catalogue away from the drawing thread, once
//! per game page opening, and keeps the answer; drawing only reads it. It
//! never downloads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::patch_manager::{
    CheatCandidateArchive, CheatCandidateEvidenceKind, CheatCandidateOptions,
    build_cheat_candidates, default_cheat_source_cache_root, inspect_retroarch_cheat_source,
    load_cheat_catalogue_snapshot, trusted_retroarch_cheat_sources,
};
use eframe::egui;

use super::library::Game;

/// What the installed list says about one game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Lead {
    /// No list is installed: nothing is known about this game.
    NoList,
    /// A list is installed but could not be read: nothing is known about this game.
    Unreadable,
    /// A list is installed and has nothing for this game.
    NoMatch,
    /// A list is installed and has `sets` file(s) with `cheats` codes for it.
    Found {
        sets: usize,
        cheats: usize,
        /// A set declares this game's own fingerprint. Never true for a name match.
        exact: bool,
        /// The list of matches hit its size limit, so there may be more.
        at_least: bool,
    },
}

/// The words shown for `lead`. Never says a code works.
pub(super) fn lead_line(lead: &Lead) -> String {
    match lead {
        Lead::NoList => "A public list of cheat codes (libretro, CC BY-SA 4.0) can be downloaded in Cheats & Mods. Until it is, EmuWiz cannot say whether it has codes for this game.".to_string(),
        Lead::Unreadable => "The public cheat list (libretro, CC BY-SA 4.0) is installed but could not be read, so EmuWiz cannot say whether it has codes for this game. Check it in Cheats & Mods.".to_string(),
        Lead::NoMatch => "The installed public cheat list (libretro, CC BY-SA 4.0) has no codes for this game.".to_string(),
        Lead::Found { sets, cheats, exact, at_least } => format!(
            "Untested lead: the public cheat list (libretro, CC BY-SA 4.0) has {}{cheats} code{} for this game in {}{sets} file{}. Not tested by EmuWiz.{}",
            if *at_least { "at least " } else { "" },
            if *cheats == 1 && !*at_least { "" } else { "s" },
            if *at_least { "at least " } else { "" },
            if *sets == 1 && !*at_least { "" } else { "s" },
            if *exact {
                " The file names this game's own fingerprint."
            } else {
                " Matched by name and system only, so it may differ per version."
            }
        ),
    }
}

/// Looks the game up in the catalogue folder `catalogue_root`. Read-only.
pub(super) fn look_in(catalogue_root: &Path, archive: &CheatCandidateArchive) -> Lead {
    let snapshot =
        load_cheat_catalogue_snapshot(&HostReadOnlyFilesystem, "trusted-catalogue", catalogue_root);
    let list = build_cheat_candidates(&snapshot, archive, &CheatCandidateOptions::default());
    let mut sets = 0;
    let mut cheats = 0;
    let mut exact = false;
    for candidate in list.candidates.iter().filter(|c| c.manually_selectable) {
        sets += 1;
        cheats += candidate.cheat_count;
        exact |= candidate.evidence.iter().any(|e| {
            matches!(
                e.kind,
                CheatCandidateEvidenceKind::ExactSerial
                    | CheatCandidateEvidenceKind::ExactContentHash
            )
        });
    }
    if sets == 0 {
        Lead::NoMatch
    } else {
        Lead::Found {
            sets,
            cheats,
            exact,
            at_least: list.truncated,
        }
    }
}

/// Finds the installed catalogue under `cache_root` and looks the game up.
pub(super) fn look(cache_root: &Path, archive: &CheatCandidateArchive) -> Lead {
    for source in trusted_retroarch_cheat_sources() {
        let Ok(inspection) = inspect_retroarch_cheat_source(&source.source_id, cache_root) else {
            return Lead::Unreadable;
        };
        let Some(path) = inspection
            .current_catalogue_path
            .filter(|_| inspection.setup_usable)
        else {
            continue;
        };
        if path.lossy {
            return Lead::Unreadable;
        }
        return look_in(Path::new(&path.display), archive);
    }
    Lead::NoList
}

fn archive_for(game: &Game) -> CheatCandidateArchive {
    let stem = game
        .archive
        .absolute_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned());
    // Name and system only: a catalogue file carries no fingerprint of a
    // revision, so a match here is never certain.
    CheatCandidateArchive {
        display_name: stem.clone().unwrap_or_else(|| game.title.clone()),
        platform: Some(game.platform.clone()),
        region: None,
        serial: None,
        content_hash: None,
        content_basename: stem,
    }
}

#[derive(Default)]
pub(super) struct UntestedLeads {
    known: HashMap<i64, Lead>,
    asking: HashMap<i64, Receiver<Lead>>,
    open_cheats: Option<i64>,
    cache_root: Option<PathBuf>,
}

impl UntestedLeads {
    /// A new page opening: the list may have been downloaded since.
    pub(super) fn forget(&mut self) {
        self.known.clear();
        self.asking.clear();
    }

    /// The game whose "Open in Cheats" was pressed, once.
    pub(super) fn take_open_cheats(&mut self) -> Option<i64> {
        self.open_cheats.take()
    }

    fn poll(&mut self) {
        let done: Vec<i64> = self
            .asking
            .iter()
            .filter_map(|(id, rx)| match rx.try_recv() {
                Ok(lead) => {
                    self.known.insert(*id, lead);
                    Some(*id)
                }
                Err(TryRecvError::Disconnected) => {
                    self.known.insert(*id, Lead::Unreadable);
                    Some(*id)
                }
                Err(TryRecvError::Empty) => None,
            })
            .collect();
        for id in done {
            self.asking.remove(&id);
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, game: &Game) {
        self.poll();
        let id = game.archive.id;
        if !self.known.contains_key(&id) && !self.asking.contains_key(&id) {
            let root = self
                .cache_root
                .get_or_insert_with(|| default_cheat_source_cache_root().unwrap_or_default())
                .clone();
            let archive = archive_for(game);
            let (tx, rx) = mpsc::channel();
            let context = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(look(&root, &archive));
                context.request_repaint();
            });
            self.asking.insert(id, rx);
        }
        match self.known.get(&id) {
            None => {
                ui.weak("Checking the public cheat list for this game…");
            }
            Some(lead) => {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(lead_line(lead));
                    let label = match lead {
                        Lead::Found { .. } => "Open in Cheats",
                        _ => "Open Cheats & Mods",
                    };
                    if ui.button(label).clicked() {
                        self.open_cheats = Some(id);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;

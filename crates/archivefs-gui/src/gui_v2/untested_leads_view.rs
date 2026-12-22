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
use std::sync::{Arc, Mutex};

use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::patch_manager::{
    CheatCandidateArchive, CheatCandidateEvidenceKind, CheatCandidateOptions,
    CheatCatalogueSnapshot, build_cheat_candidates, default_cheat_source_cache_root,
    inspect_retroarch_cheat_source, load_cheat_catalogue_snapshot, trusted_retroarch_cheat_sources,
};
use eframe::egui;

use super::library::Game;
use crate::ui::page_kit as kit;

/// What the installed list says about one game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Lead {
    /// No list is installed: nothing is known about this game.
    NoList,
    /// A list is installed but could not be read: nothing is known about this game.
    Unreadable,
    /// A list is installed and has nothing for this game.
    NoMatch,
    /// A list is installed and has `sets` file(s) that may fit this game.
    Found {
        sets: usize,
        /// A set declares this game's own fingerprint. Never true for a name match.
        exact: bool,
        /// The list of matches hit its size limit, so there may be more.
        at_least: bool,
    },
}

/// The one plain sentence shown for `lead`. Never says a code works.
pub(super) fn lead_line(lead: &Lead) -> String {
    match lead {
        Lead::NoList => "EmuWiz has not downloaded the public cheat list yet, so it cannot say whether it has codes for this game.".to_string(),
        Lead::Unreadable => "The public cheat list is installed but could not be read, so EmuWiz cannot say whether it has codes for this game.".to_string(),
        Lead::NoMatch => "The public cheat list has no codes for this game.".to_string(),
        Lead::Found { sets, at_least, .. } => format!(
            "{}{sets} cheat file{} in the public list may fit this game. EmuWiz hasn't tested them.",
            if *at_least { "At least " } else { "" },
            if *sets == 1 && !*at_least { "" } else { "s" },
        ),
    }
}

/// The button's label for `lead`.
pub(super) fn lead_button(lead: &Lead) -> &'static str {
    match lead {
        Lead::Found { .. } => "See the codes",
        Lead::NoList => "Download the list",
        Lead::NoMatch | Lead::Unreadable => "Open Cheats & Mods",
    }
}

/// Under Details: how well the list matched this game.
pub(super) fn lead_details(lead: &Lead) -> String {
    match lead {
        Lead::Found { exact, .. } => if *exact {
            "A file names this game's own fingerprint."
        } else {
            "Matched by name and system only, so a code may differ per version of the game."
        }
        .to_string(),
        _ => "Looking this up reads the list on this computer; nothing is downloaded or changed."
            .to_string(),
    }
}

/// Looks the game up in the catalogue folder `catalogue_root`. Read-only.
pub(super) fn look_in(catalogue_root: &Path, archive: &CheatCandidateArchive) -> Lead {
    let snapshot = snapshot_of(catalogue_root);
    let list = build_cheat_candidates(&snapshot, archive, &CheatCandidateOptions::default());
    let mut sets = 0;
    let mut exact = false;
    for candidate in list.candidates.iter().filter(|c| c.manually_selectable) {
        sets += 1;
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
            exact,
            at_least: list.truncated,
        }
    }
}

/// The parsed catalogue, kept for as long as the list is the same. A list
/// update is a new snapshot folder, so a different path loads afresh; every
/// game page after the first reuses this instead of reading the whole list.
fn snapshot_of(catalogue_root: &Path) -> Arc<CheatCatalogueSnapshot> {
    static KEPT: Mutex<Option<(PathBuf, Arc<CheatCatalogueSnapshot>)>> = Mutex::new(None);
    // Held while loading so two game pages never both read the whole list.
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((root, snapshot)) = kept.as_ref()
        && root == catalogue_root
    {
        return snapshot.clone();
    }
    let snapshot = Arc::new(load_cheat_catalogue_snapshot(
        &HostReadOnlyFilesystem,
        "trusted-catalogue",
        catalogue_root,
    ));
    *kept = Some((catalogue_root.to_path_buf(), snapshot.clone()));
    snapshot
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
    /// The game whose button was pressed, and whether to open at its codes.
    open_cheats: Option<(i64, bool)>,
    cache_root: Option<PathBuf>,
}

impl UntestedLeads {
    /// A new page opening: the list may have been downloaded since.
    pub(super) fn forget(&mut self) {
        self.known.clear();
        self.asking.clear();
    }

    /// The game whose button was pressed and whether the list has its codes, once.
    pub(super) fn take_open_cheats(&mut self) -> Option<(i64, bool)> {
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
                kit::card_frame(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(lead_line(lead));
                        if kit::secondary_button(ui, lead_button(lead)).clicked() {
                            self.open_cheats = Some((id, matches!(lead, Lead::Found { .. })));
                        }
                    });
                    ui.label(
                        egui::RichText::new("Source: libretro cheat database, CC BY-SA 4.0.")
                            .size(kit::SMALL)
                            .weak(),
                    );
                    egui::CollapsingHeader::new("Details")
                        .id_salt(("untested_leads_details", id))
                        .show(ui, |ui| {
                            ui.label(lead_details(lead));
                        });
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;

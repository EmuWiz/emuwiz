//! Files of a ScummVM game that an earlier scan listed as games of their own.
//!
//! Before EmuWiz asked ScummVM which folders are games, a disk image or an
//! archive inside such a folder got an entry of its own. Once the folder is
//! listed as the game, that entry is joined with it: collections, metadata and
//! a title or system the person chose go to the game where it has none, the
//! entry goes into a receipt, and one Undo puts it back. No file is touched.
//! What was found out about the file itself is not carried: it says nothing
//! about the game. An entry outside every recognised game stays as it is.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use super::folders::{FolderCleanup, Places, join_parts};
use super::relocation::Basis;
use crate::bounded_paths::PathGate;
use crate::database::combine_records::{CombinePair, parts_put_back};
use crate::{Database, Result};

/// Joins every such entry with its game. `None` when there is none. Entries
/// the person put back with Undo are left alone.
pub fn join_after_scan(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    cancel: &AtomicBool,
) -> Result<Option<FolderCleanup>> {
    let listed = db.entries_beside_scummvm_games()?;
    let games: HashMap<(i64, &PathBuf), i64> = listed
        .iter()
        .filter(|entry| entry.scummvm_game)
        .map(|entry| ((entry.source, &entry.path), entry.id))
        .collect();
    let mut folders = BTreeSet::new();
    let mut parts: Vec<CombinePair> = Vec::new();
    for entry in listed.iter().filter(|entry| !entry.scummvm_game) {
        let game = entry.path.ancestors().skip(1).find_map(|above| {
            let above = above.to_path_buf();
            let id = *games.get(&(entry.source, &above))?;
            Some((id, above))
        });
        if let Some((twin, folder)) = game {
            folders.insert(folder);
            parts.push(CombinePair {
                old: entry.id,
                twin,
                basis: Basis::PartOfScummVmGame,
            });
        }
    }
    if !parts.is_empty() {
        let put_back = parts_put_back(db.path());
        parts.retain(|pair| !put_back.contains(&pair.old));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    join_parts(
        db,
        gate,
        places,
        folders.into_iter().collect(),
        parts,
        cancel,
    )
    .map(Some)
}

#[cfg(test)]
#[path = "scummvm_parts_tests.rs"]
mod tests;

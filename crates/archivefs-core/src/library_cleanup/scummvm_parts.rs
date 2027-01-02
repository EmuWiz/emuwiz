//! Files of a ScummVM game that an earlier scan listed as games of their own.
//!
//! Before EmuWiz asked ScummVM which folders are games, a disk image or an
//! archive inside such a folder got an entry of its own. Once the folder is
//! listed as the game, that entry is joined with it: its collections go to the
//! game, the entry goes into a receipt, and one Undo puts it back. No file is
//! touched. An entry outside every recognised game stays as it is.
//!
//! So does a game of its own that only lies in such a folder, with everything
//! known about it: one that a catalogue, its contents, an import, ScreenScraper
//! or the person named, one of another system, or a file whose own header says
//! so. Its place and its ending alone say nothing: games have data files that
//! end in `.st`, `.col` or `.dsk`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::folders::{FolderCleanup, Places, join_parts};
use super::relocation::Basis;
use crate::bounded_paths::{PathGate, Progress};
use crate::database::combine_records::{CombinePair, parts_put_back};
use crate::database::library_titles::titles_set_by_the_person;
use crate::{Database, Result};

/// Whether the file is there and nothing in it says that it is a game of
/// another system: a header that proves itself, or what a ZIP holds. A file
/// that cannot be read now is not called a data file.
fn is_a_data_file(path: &Path, progress: &Progress) -> bool {
    use crate::archive_platform_members::{MemberPlatformObservation, observe_zip_platform};
    use crate::folder_platform_check::{ReadRefusal, header_signals, read_check_bytes};
    use crate::launch::unverified_media::{MediaSystemEvidence, media_system_evidence};
    // A linked game is judged by the file it leads to.
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    if matches!(
        media_system_evidence(&path, "ScummVM"),
        MediaSystemEvidence::Contradicts(_)
    ) {
        return false;
    }
    progress.tick();
    let zip = path
        .extension()
        .is_some_and(|ending| ending.eq_ignore_ascii_case("zip"));
    if zip
        && matches!(
            observe_zip_platform(&path),
            MemberPlatformObservation::Complete(Some(_))
        )
    {
        return false;
    }
    progress.tick();
    match read_check_bytes(&path, &crate::safe_read::TrustedRoots::none()) {
        Ok(bytes) => header_signals(&bytes).is_empty(),
        Err(ReadRefusal::Missing | ReadRefusal::Unreadable(_)) => false,
        // Larger than any cartridge, or not a ZIP of one game.
        Err(_) => true,
    }
}

/// Joins every such entry with its game. `None` when there is none. Entries
/// the person put back with Undo are left alone, and so is one whose file is
/// not there or does not answer now: a later scan looks again.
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
    let mut found = Vec::new();
    let titles = titles_set_by_the_person(db.path());
    for entry in listed.iter().filter(|entry| {
        !entry.scummvm_game
            && !entry.known_on_its_own
            && titles.get(&entry.id) != Some(&entry.title)
    }) {
        let game = entry.path.ancestors().skip(1).find_map(|above| {
            let above = above.to_path_buf();
            let id = *games.get(&(entry.source, &above))?;
            Some((id, above))
        });
        if let Some((twin, folder)) = game {
            let part = CombinePair {
                old: entry.id,
                twin,
                basis: Basis::PartOfScummVmGame,
            };
            found.push((part, folder, entry.path.clone()));
        }
    }
    if !found.is_empty() {
        let put_back = parts_put_back(db.path());
        found.retain(|(part, ..)| !put_back.contains(&part.old));
    }
    for (part, folder, path) in found {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let file = path.clone();
        if gate.ask_while_progressing(&path, move |progress| is_a_data_file(&file, progress))
            == Some(true)
        {
            folders.insert(folder);
            parts.push(part);
        }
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

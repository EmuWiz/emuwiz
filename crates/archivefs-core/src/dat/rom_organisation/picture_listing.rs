//! What became of the pictures and manuals of a rename in which games traded
//! names, worked out from the sealed History alone. Read only: it lists, for a
//! person to approve, which picture is where and where it belongs; it writes
//! nothing and moves nothing.
//!
//! Each game's picture is followed through the renames its steps recorded
//! (the artwork records beside the journals); where it lies now is looked at
//! once, and the name it should have is the game's final file name. A title
//! carried by more than one game file (the same name in two formats) has one
//! picture between them, which cannot follow both: those are listed apart and
//! never planned.

use super::game_rename::rename_group_of;
use super::playlist_follow::{Target, compose_moves, recorded_artwork};
use crate::dat::rename_apply::model::{EntryState, TransactionOperation};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The listing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PictureListing {
    /// A picture to move: where it lies now, where it belongs.
    pub moves: Vec<(PathBuf, PathBuf)>,
    /// Of those, the ones whose place is taken by a file no move of the
    /// listing frees.
    pub blocked: Vec<(PathBuf, PathBuf)>,
    /// Pictures already where they belong.
    pub in_place: usize,
    /// Pictures of titles carried by more than one game file: left, for the
    /// person to choose.
    pub shared: Vec<PathBuf>,
    /// Games for which no picture could be found.
    pub without_picture: usize,
}

fn stem(path: &Path) -> Option<OsString> {
    path.file_stem().map(OsString::from)
}

/// The listing for the one Apply `operation` made (its parent id, or the id
/// of its only group).
#[must_use]
pub fn list_pictures(journal_dir: &Path, operation: &str) -> PictureListing {
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let mut mine: Vec<_> = journals
        .iter()
        .filter_map(|journal| {
            rename_group_of(journal)
                .filter(|group| group.operation() == operation)
                .map(|group| (group.step, journal))
        })
        .collect();
    mine.sort_by_key(|(step, journal)| (*step, journal.created_at_unix));
    let ids: Vec<&str> = mine
        .iter()
        .map(|(_, journal)| journal.transaction_id.as_str())
        .collect();
    let net = compose_moves(mine.iter().map(|(_, journal)| {
        journal
            .entries
            .iter()
            .filter(|entry| entry.state == EntryState::Applied)
            .filter(|entry| matches!(entry.operation, TransactionOperation::RenameMove))
            .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
            .collect::<BTreeMap<_, _>>()
    }));
    let games: Vec<(&PathBuf, &PathBuf)> = net
        .iter()
        .filter(|(from, _)| !super::swap_groups::is_sidecar(from))
        .collect();
    // Titles carried by more than one game file, in a folder: the games of
    // this rename, and the files of the folder it did not touch.
    let mut carried: BTreeMap<(Option<PathBuf>, OsString), BTreeSet<PathBuf>> = BTreeMap::new();
    for (from, _) in &games {
        if let Some(stem) = stem(from) {
            carried
                .entry((from.parent().map(Path::to_path_buf), stem))
                .or_default()
                .insert((*from).clone());
        }
    }
    let folders: BTreeSet<PathBuf> = games
        .iter()
        .filter_map(|(from, _)| from.parent().map(Path::to_path_buf))
        .collect();
    let finals: BTreeSet<&PathBuf> = net.values().collect();
    for folder in &folders {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if net.contains_key(&path)
                || finals.contains(&path)
                || super::swap_groups::is_sidecar(&path)
                || !entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                continue;
            }
            if let Some(stem) = stem(&path)
                && let Some(files) = carried.get_mut(&(Some(folder.clone()), stem))
            {
                files.insert(path);
            }
        }
    }
    // A game's whole ring: games whose places lead to one another. A ring
    // that touches a title of more than one file is left whole.
    let mut ring_of: BTreeMap<&PathBuf, usize> = BTreeMap::new();
    let mut rings = 0;
    for (from, _) in &games {
        if ring_of.contains_key(from) {
            continue;
        }
        let mut at = *from;
        loop {
            ring_of.insert(at, rings);
            match net.get(at) {
                Some(next) if !ring_of.contains_key(next) => at = next,
                _ => break,
            }
        }
        // The files leading into this chain from before.
        let mut back = *from;
        while let Some((before, _)) = net.iter().find(|(_, to)| *to == back) {
            if ring_of.contains_key(before) {
                break;
            }
            ring_of.insert(before, rings);
            back = before;
        }
        rings += 1;
    }
    let shared_stem = |path: &Path| {
        stem(path).is_some_and(|stem| {
            carried
                .get(&(path.parent().map(Path::to_path_buf), stem))
                .is_some_and(|files| files.len() > 1)
        })
    };
    let held: BTreeSet<usize> = games
        .iter()
        .filter(|(from, to)| shared_stem(from) || shared_stem(to))
        .filter_map(|(from, _)| ring_of.get(from).copied())
        .collect();
    // Where each picture has been, from the records, oldest first.
    let mut recorded: Vec<(PathBuf, PathBuf, (u64, u64, u64))> =
        recorded_artwork(Target::RomMedia, journal_dir, &ids);
    recorded.reverse();
    let mut used = vec![false; recorded.len()];
    let mut out = PictureListing::default();
    for (from, to) in &games {
        let (Some(old_stem), Some(new_stem)) = (stem(from), stem(to)) else {
            continue;
        };
        let Some(folder) = from.parent() else {
            continue;
        };
        for base in [Some(folder), folder.parent()].into_iter().flatten() {
            for media in crate::rom_folder_media::media_folders(base) {
                for entry in std::fs::read_dir(&media).into_iter().flatten().flatten() {
                    let at = entry.path();
                    if stem(&at).as_ref() != Some(&old_stem) {
                        continue;
                    }
                    if ring_of.get(from).is_some_and(|ring| held.contains(ring)) {
                        out.shared.push(at);
                        continue;
                    }
                    let mut now = at.clone();
                    for (number, (was, then, _)) in recorded.iter().enumerate() {
                        if !used[number] && *was == now {
                            used[number] = true;
                            now = then.clone();
                        }
                    }
                    let mut name = new_stem.clone();
                    if let Some(kind) = at.extension() {
                        name.push(".");
                        name.push(kind);
                    }
                    let want = media.join(name);
                    if now == want {
                        out.in_place += 1;
                    } else if std::fs::symlink_metadata(&now).is_ok() {
                        out.moves.push((now, want));
                    } else {
                        out.without_picture += 1;
                    }
                }
            }
        }
    }
    let freed: BTreeSet<PathBuf> = out.moves.iter().map(|(from, _)| from.clone()).collect();
    let (blocked, _): (Vec<_>, Vec<_>) = out
        .moves
        .iter()
        .cloned()
        .partition(|(_, to)| std::fs::symlink_metadata(to).is_ok() && !freed.contains(to));
    out.blocked = blocked;
    out
}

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

/// How well a line is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// A recorded artwork move, or a file at a temporary name that the
    /// journal says a game was parked under.
    Proven,
    /// The position is taken from the file's name alone.
    Inferred,
}

/// What is proposed for one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Move it to the name it belongs under.
    Move,
    /// A shared picture: copy it to this game's name.
    Copy,
    /// The place already holds a byte-identical file: nothing is made, the
    /// file is kept and recorded as retained.
    Reuse,
    /// The place holds a different file: never overwritten; both are kept
    /// and the person is told.
    Conflict,
    /// A shared original that another game file still carries the stem of.
    Retain,
    /// A shared original once every game file that carried its stem has
    /// moved on, and every copy is made.
    Remove,
}

/// One proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub action: Action,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub evidence: Evidence,
}

/// The listing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PictureListing {
    /// Every proposal, with how well it is known.
    pub lines: Vec<Line>,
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
    // Where each picture has been, from the records, oldest first.
    let mut recorded: Vec<(PathBuf, PathBuf, (u64, u64, u64))> =
        recorded_artwork(Target::RomMedia, journal_dir, &ids);
    recorded.reverse();
    let mut used = vec![false; recorded.len()];
    // The stems games carry when the rename is over (renamed or not).
    let carried_after: BTreeSet<(Option<PathBuf>, OsString)> = games
        .iter()
        .filter_map(|(_, to)| stem(to).map(|s| (to.parent().map(Path::to_path_buf), s)))
        .chain(carried.iter().flat_map(|((folder, stem), files)| {
            files
                .iter()
                .filter(|file| !net.contains_key(*file))
                .map(|_| (folder.clone(), stem.clone()))
                .collect::<Vec<_>>()
        }))
        .collect();
    let named = |media: &Path, stem: &OsString, kind: Option<&std::ffi::OsStr>| {
        let mut name = stem.clone();
        if let Some(kind) = kind {
            name.push(".");
            name.push(kind);
        }
        media.join(name)
    };
    let mut out = PictureListing::default();
    let mut done: BTreeSet<PathBuf> = BTreeSet::new();
    for (from, _) in &games {
        let (Some(old_stem), Some(folder)) = (stem(from), from.parent()) else {
            continue;
        };
        let parked = format!("{} (swapping", old_stem.to_string_lossy());
        for base in [Some(folder), folder.parent()].into_iter().flatten() {
            for media in crate::rom_folder_media::media_folders(base) {
                for entry in std::fs::read_dir(&media).into_iter().flatten().flatten() {
                    let at = entry.path();
                    let Some(at_stem) = stem(&at) else {
                        continue;
                    };
                    let at_temporary = at_stem.to_string_lossy().starts_with(&parked);
                    if at_stem != old_stem && !at_temporary {
                        continue;
                    }
                    if !done.insert(at.clone()) {
                        continue;
                    }
                    let owners: Vec<&(&PathBuf, &PathBuf)> = games
                        .iter()
                        .filter(|(other, _)| {
                            other.parent() == Some(folder)
                                && stem(other).as_ref() == Some(&old_stem)
                        })
                        .collect();
                    let outsiders = carried
                        .get(&(Some(folder.to_path_buf()), old_stem.clone()))
                        .map_or(0, |files| {
                            files.iter().filter(|f| !net.contains_key(*f)).count()
                        });
                    let kind = at.extension();
                    if owners.len() + outsiders > 1 {
                        // One picture, several game files: copied to each
                        // game's new name, never over a different file; the
                        // original goes only when nothing carries its stem.
                        let mut every_place_made = true;
                        for (_, to) in &owners {
                            let Some(new_stem) = stem(to) else {
                                continue;
                            };
                            let want = named(&media, &new_stem, kind);
                            if want == at {
                                continue;
                            }
                            let action = if std::fs::symlink_metadata(&want).is_err() {
                                Action::Copy
                            } else if same_bytes(&at, &want) {
                                Action::Reuse
                            } else {
                                every_place_made = false;
                                Action::Conflict
                            };
                            out.lines.push(Line {
                                action,
                                from: at.clone(),
                                to: Some(want),
                                evidence: Evidence::Inferred,
                            });
                        }
                        out.shared.push(at.clone());
                        let still_carried = outsiders > 0
                            || carried_after
                                .contains(&(Some(folder.to_path_buf()), old_stem.clone()));
                        out.lines.push(Line {
                            action: if still_carried || !every_place_made || at_temporary {
                                Action::Retain
                            } else {
                                Action::Remove
                            },
                            from: at,
                            to: None,
                            evidence: Evidence::Inferred,
                        });
                        continue;
                    }
                    let Some((_, to)) = owners.first() else {
                        continue;
                    };
                    let Some(new_stem) = stem(to) else {
                        continue;
                    };
                    let mut now = at.clone();
                    let mut proven = at_temporary;
                    for (number, (was, then, _)) in recorded.iter().enumerate() {
                        if !used[number] && *was == now {
                            used[number] = true;
                            now = then.clone();
                            proven = true;
                        }
                    }
                    let want = named(&media, &new_stem, kind);
                    if now == want {
                        out.in_place += 1;
                    } else if std::fs::symlink_metadata(&now).is_ok() {
                        out.lines.push(Line {
                            action: Action::Move,
                            from: now.clone(),
                            to: Some(want.clone()),
                            evidence: if proven {
                                Evidence::Proven
                            } else {
                                Evidence::Inferred
                            },
                        });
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

/// Whether two files hold the same bytes (read only).
fn same_bytes(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) if x.len() == y.len() => {
            matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
        }
        _ => false,
    }
}

//! Organise and saves (owner rule "Do not overwrite, lose or disconnect
//! newer saves"; ORACLE 2026-12-24): Organise moves a game's file into its
//! system's folder and keeps its name. A game whose saves that move would
//! leave behind, so that the game no longer finds them, stays where it is,
//! with the reason; every other game moves.
//!
//! Moves along (L1): saves directly beside the game, outside RetroArch's
//! own save folders. Each keeps its name and goes into the game's new
//! folder in the same journalled transaction, so Undo and Recover put game
//! and saves back together.
//! Held: a save beside the game that cannot go along (in a folder inside the
//! game's folder, not a plain file, a library file, a name another game in
//! the folder could use for its saves, or a name already taken where it
//! would go); RetroArch having this game open (it could still write a save
//! at the old place); saves RetroArch keeps in a folder named after the
//! game's folder when that name changes; a game RetroArch has open that has
//! no save yet; and a save folder that is away or does not answer.
//! Not held: saves in RetroArch's own flat save folder (found by the game's
//! file name, which Organise keeps), and game folders (they keep their own
//! name and every name in them, so saves inside go along and saves sorted
//! by that folder's name still match).
//!
//! Asked in the preview ([`super::hold_for_saves`]) and again directly before
//! each game moves ([`super::apply`]).

use std::path::{Path, PathBuf};

use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, find_retroarch_saves_for_move,
};

/// What Organise does about a game's saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The game stays where it is, with the reason.
    Held(String),
    /// The game moves; these saves beside it go along, each `(save, where)`
    /// with its own name, into the game's new folder.
    Moves(Vec<(PathBuf, PathBuf)>),
}

/// Said once per preview (and in the result when RetroArch was opened during
/// Apply): the rename's notice for when EmuWiz cannot tell which game
/// RetroArch has open. The games still move.
pub const RETROARCH_UNSURE: &str = "RetroArch is open and EmuWiz cannot tell which game it has. If you were playing one of these games, quit it in RetroArch before organising, then check that its save is beside the game in its new folder. The games still move.";

/// Whether a game that moves (with `saves_along` saves, or none) is one
/// RetroArch may have open without EmuWiz being able to tell: the rename's
/// CannotTell. A game without saves counts only where a first save would
/// land beside it.
pub(crate) fn cannot_tell(
    source: &Path,
    others: &[&Path],
    saves_along: bool,
    locations: &RetroArchSaveLocations,
) -> bool {
    if !locations.retroarch_running {
        return false;
    }
    let games: Vec<&Path> = std::iter::once(source)
        .chain(others.iter().copied())
        .collect();
    let has = if saves_along {
        locations.retroarch_has(&games)
    } else {
        crate::transform::plan::first_save_risk(&games, locations)
    };
    has == crate::retroarch_playlist_relink::RetroArchHas::CannotTell
}

/// Held: RetroArch has this game open, with saves beside it.
pub(crate) const OPEN_WITH_SAVES: &str = "RetroArch has this game open: it could still write a save in the old folder after its saves moved, so the game stays where it is. Quit the game in RetroArch, then organise again.";

fn saves(n: usize) -> String {
    if n == 1 {
        "1 save".into()
    } else {
        format!("{n} saves")
    }
}

/// What Organise does about the saves of the game at `source` when it moves
/// to `destination` (same file name, another folder). `others` are the files
/// that move with it (a disc set's members); their saves count too. With a
/// `database`, a save another game in the folder could own, or one that is
/// itself a library file, holds the game (Apply's recheck passes none: the
/// preview decided that, and the save list is compared with it).
pub(crate) fn judge(
    source: &Path,
    destination: &Path,
    others: &[&Path],
    locations: &RetroArchSaveLocations,
    database: Option<&crate::Database>,
) -> Verdict {
    let (Some(old), Some(new)) = (source.parent(), destination.parent()) else {
        return Verdict::Held(
            "This game has no folder, so its saves cannot be checked. It stays where it is.".into(),
        );
    };
    let games: Vec<&Path> = std::iter::once(source)
        .chain(others.iter().copied())
        .collect();
    let mut beside: Vec<PathBuf> = Vec::new();
    let mut inside: Vec<PathBuf> = Vec::new();
    let mut sorted: Vec<PathBuf> = Vec::new();
    for game in &games {
        // A save folder that is away or does not answer, or one that cannot
        // be checked: the refusal already says what to do.
        let found = match find_retroarch_saves_for_move(game, locations) {
            Ok(found) => found,
            Err(why) => return Verdict::Held(why),
        };
        for save in found {
            if games.contains(&save.as_path())
                || beside.contains(&save)
                || inside.contains(&save)
                || sorted.contains(&save)
            {
                continue;
            }
            match locations
                .directories
                .iter()
                .find_map(|folder| save.strip_prefix(folder).ok())
            {
                // In RetroArch's own save folder: found by the file name,
                // unless it is sorted by the game's folder name and that
                // changes. Judged inside the save folder only, so the save
                // folder's own place never counts as the game's folder.
                Some(within) => {
                    if crate::transform::plan::kept_by_folder_name(within, old, new) {
                        sorted.push(save);
                    }
                }
                None if save.parent() == Some(old) => beside.push(save),
                None if save.starts_with(old) => inside.push(save),
                None => {}
            }
        }
    }
    if !inside.is_empty() {
        return Verdict::Held(format!(
            "This game has {} in a folder inside its folder. Organise would leave {} behind, so the game stays where it is.",
            saves(inside.len()),
            if inside.len() == 1 { "it" } else { "them" },
        ));
    }
    if !sorted.is_empty() {
        let folder = old
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Verdict::Held(format!(
            "RetroArch keeps {} of this game in a folder named after the game's folder ({folder}). In its new folder RetroArch would no longer find {}, so the game stays where it is.",
            saves(sorted.len()),
            if sorted.len() == 1 { "it" } else { "them" },
        ));
    }
    if !beside.is_empty() {
        // The rename's distinction: only the game RetroArch has open is held
        // (it could write a save in the old folder after the move).
        if locations.retroarch_running
            && locations.retroarch_has(&games)
                == crate::retroarch_playlist_relink::RetroArchHas::Loaded
        {
            return Verdict::Held(OPEN_WITH_SAVES.into());
        }
        beside.sort();
        let mut along = Vec::new();
        for save in beside {
            let name = save.file_name().unwrap_or_default();
            if !std::fs::symlink_metadata(&save).is_ok_and(|m| m.is_file()) {
                return Verdict::Held(format!(
                    "{} is not a plain file, so it cannot move with the game. The game stays where it is.",
                    save.display()
                ));
            }
            let there = new.join(name);
            if std::fs::symlink_metadata(&there).is_ok() {
                return Verdict::Held(format!(
                    "{} already exists, so this game's save {} would overwrite it. The game stays where it is.",
                    there.display(),
                    save.display()
                ));
            }
            if let Some(database) = database {
                match database.find_archive_id_by_absolute_path(&save) {
                    Ok(None) => {}
                    Ok(Some(_)) => {
                        return Verdict::Held(format!(
                            "{} is itself a library file, so it is not treated as a save. The game stays where it is.",
                            save.display()
                        ));
                    }
                    Err(e) => {
                        return Verdict::Held(format!(
                            "The library could not be read ({e}). The game stays where it is."
                        ));
                    }
                }
                match crate::transform::plan::other_owner(
                    database,
                    source,
                    old,
                    &games,
                    std::slice::from_ref(&save),
                ) {
                    Ok(None) => {}
                    Ok(Some((other, _))) => {
                        return Verdict::Held(format!(
                            "{} could be the save of {} as well, so whose it is cannot be told. The game stays where it is.",
                            save.display(),
                            other.display()
                        ));
                    }
                    Err(e) => {
                        return Verdict::Held(format!(
                            "{} could not be read ({e}), so other games' saves cannot be ruled out. The game stays where it is.",
                            old.display()
                        ));
                    }
                }
            }
            along.push((save, there));
        }
        return Verdict::Moves(along);
    }
    // No save yet: a first save RetroArch writes when the game is quit would
    // land at the old place. Only the game RetroArch has open is held.
    if locations.retroarch_running
        && crate::transform::plan::first_save_risk(&games, locations)
            == crate::retroarch_playlist_relink::RetroArchHas::Loaded
    {
        return Verdict::Held("RetroArch has this game open and it has no save yet: a first save it writes when you quit would stay in the old folder, so the game stays where it is. Quit the game in RetroArch, then organise again.".into());
    }
    Verdict::Moves(Vec::new())
}

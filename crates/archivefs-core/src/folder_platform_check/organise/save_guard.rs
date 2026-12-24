//! Organise and saves (owner rule "Do not overwrite, lose or disconnect
//! newer saves"; ORACLE 2026-12-24): Organise moves a game's file into its
//! system's folder and keeps its name. A game whose saves that move would
//! leave behind, so that the game no longer finds them, stays where it is,
//! with the reason; every other game moves.
//!
//! Held: saves beside the game (or in a folder inside its folder) that are
//! not in one of RetroArch's own save folders; saves RetroArch keeps in a
//! folder named after the game's folder when that name changes; a game
//! RetroArch has open that has no save yet (its first save would land at the
//! old place); and a save folder that is away or does not answer.
//! Not held: saves in RetroArch's own flat save folder (found by the game's
//! file name, which Organise keeps), and game folders (they keep their own
//! name and every name in them, so saves inside go along and saves sorted
//! by that folder's name still match).
//!
//! Asked in the preview ([`super::hold_for_saves`]) and again directly before
//! each game moves ([`super::apply`]).

use std::path::Path;

use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, find_retroarch_saves_for_move,
};

/// Where the player can move a game together with its saves today.
#[cfg(target_os = "linux")]
const MOVE_WITH_SAVES: &str = " To move it together with its saves, use \u{201c}Move a game between library folders\u{201d} under Games & collection in Tools (it moves into a folder that already exists).";
#[cfg(not(target_os = "linux"))]
const MOVE_WITH_SAVES: &str = "";

fn saves(n: usize) -> String {
    if n == 1 {
        "1 save".into()
    } else {
        format!("{n} saves")
    }
}

/// Why Organise leaves the game at `source` where it is instead of moving
/// it to `destination` (same file name, another folder), or `None` when its
/// saves stay found. `others` are the files that move with it (a disc set's
/// members); their saves count too.
pub(crate) fn why_held(
    source: &Path,
    destination: &Path,
    others: &[&Path],
    locations: &RetroArchSaveLocations,
) -> Option<String> {
    let (Some(old), Some(new)) = (source.parent(), destination.parent()) else {
        return Some(
            "This game has no folder, so its saves cannot be checked. It stays where it is.".into(),
        );
    };
    let mut beside = Vec::new();
    let mut sorted = Vec::new();
    for game in std::iter::once(source).chain(others.iter().copied()) {
        // A save folder that is away or does not answer, or one that cannot
        // be checked: the refusal already says what to do.
        let found = match find_retroarch_saves_for_move(game, locations) {
            Ok(found) => found,
            Err(why) => return Some(why),
        };
        for save in found {
            if beside.contains(&save) || sorted.contains(&save) {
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
                Some(inside) => {
                    if crate::transform::plan::kept_by_folder_name(inside, old, new) {
                        sorted.push(save);
                    }
                }
                None if save.starts_with(old) => beside.push(save),
                None => {}
            }
        }
    }
    if !beside.is_empty() {
        return Some(format!(
            "This game has {} beside it. Organise would leave {} behind, so the game stays where it is.{MOVE_WITH_SAVES}",
            saves(beside.len()),
            if beside.len() == 1 { "it" } else { "them" },
        ));
    }
    if !sorted.is_empty() {
        let folder = old
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Some(format!(
            "RetroArch keeps {} of this game in a folder named after the game's folder ({folder}). In its new folder RetroArch would no longer find {}, so the game stays where it is.",
            saves(sorted.len()),
            if sorted.len() == 1 { "it" } else { "them" },
        ));
    }
    // No save yet: a first save RetroArch writes when the game is quit would
    // land at the old place. Only the game RetroArch has open is held.
    if locations.retroarch_running {
        let games: Vec<&Path> = std::iter::once(source)
            .chain(others.iter().copied())
            .collect();
        if crate::transform::plan::first_save_risk(&games, locations)
            == crate::retroarch_playlist_relink::RetroArchHas::Loaded
        {
            return Some("RetroArch has this game open and it has no save yet: a first save it writes when you quit would stay in the old folder, so the game stays where it is. Quit the game in RetroArch, then organise again.".into());
        }
    }
    None
}

//! A plain Play of a game whose RetroArch cheat file EmuWiz wrote in Cheats &
//! Mods. RetroArch does not switch a file's enabled cheats on at a plain
//! Play (its own `apply_cheats_after_load` is off by default), so the cheat the
//! player switched on would silently do nothing. The cheats that are switched
//! on in that file start on through the same checked cheat launch as the
//! library's cheats (`retroarch_cheats::launch`): a temporary profile, the
//! player's RetroArch settings and cheat file untouched, saves backed up.
//!
//! Only for a file EmuWiz wrote for this game and that is still exactly what
//! EmuWiz wrote; switching a cheat on in Cheats & Mods is the review for
//! exactly this case. Anything else stays an ordinary Play, with the reason.

use super::retroarch_cheats::{Choice, Row};
use archivefs_core::launch::RetroArchLaunchRequest;
use archivefs_core::patch_manager::{WrittenCht, written_cht_for_game};
use std::path::Path;

/// What a plain Play does about the cheats switched on in EmuWiz's file.
#[derive(Debug)]
pub(crate) enum Offer {
    /// Nothing is switched on, or EmuWiz wrote no file for this game.
    Nothing,
    /// Start these on; `note` is the Play card's line.
    Use { choice: Box<Choice>, note: String },
    /// A cheat is switched on but this Play does not use it; the reason.
    Ordinary(String),
}

/// Read only. Any doubt is an ordinary Play, never an error.
pub(crate) fn offer(request: &RetroArchLaunchRequest, history_root: &Path) -> Offer {
    if !archivefs_core::cheat_finder::native_export::has_rule_for_core(&request.core_stem)
        || archivefs_core::archive_mount_stage::is_staged_request(
            &request.selected_content_path,
            &request.expected_platform_id,
        )
    {
        return Offer::Nothing;
    }
    offer_from(
        request,
        written_cht_for_game(&request.selected_content_path, history_root),
    )
}

/// [`offer`] once it is known what EmuWiz wrote for the game.
pub(super) fn offer_from(request: &RetroArchLaunchRequest, written: WrittenCht) -> Offer {
    let content = &request.selected_content_path;
    let file = match written {
        WrittenCht::Ours(file) => file,
        WrittenCht::None => return Offer::Nothing,
        WrittenCht::Unusable { file, why } => return decide_unusable(request, &file, &why),
    };
    let mut choice = match Choice::load(request, &file) {
        Ok(choice) => choice,
        Err(why) => return Offer::Ordinary(not_used(&why)),
    };
    let on: Vec<&mut Row> = choice
        .rows
        .iter_mut()
        .filter(|row| row.on_by_default())
        .collect();
    if on.is_empty() {
        return Offer::Nothing;
    }
    if on
        .iter()
        .any(|row| row.candidate.variants.len() > 1 || row.candidate.unresolved_conflict)
    {
        return Offer::Ordinary(not_used(
            "one of them has more than one version, so Cheats & Mods' choice cannot be repeated here",
        ));
    }
    if archivefs_core::launch::linked_media::is_linked_descriptor(content) {
        return Offer::Ordinary(not_used(
            "this game's disc sheet is a link, and Play with cheats cannot lay out its tracks yet",
        ));
    }
    let mut names = Vec::new();
    for row in on {
        // Switching the cheat on in Cheats & Mods, for this exact game's
        // file, is the review.
        row.ticked = true;
        row.acknowledged = true;
        names.push(row.candidate.title.clone());
    }
    let note = format!(
        "Play, with {} cheat{} on: {}. \"Play without cheats\" starts it as usual.",
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    );
    Offer::Use {
        choice: Box::new(choice),
        note,
    }
}

/// A file that changed (RetroArch rewrites it when a game closes) or cannot
/// be read: the card says so only when a cheat is switched on in it, so a
/// file with nothing on never adds a line.
fn decide_unusable(request: &RetroArchLaunchRequest, file: &Path, why: &str) -> Offer {
    match Choice::load(request, file) {
        Ok(choice) if choice.rows.iter().any(Row::on_by_default) => Offer::Ordinary(not_used(why)),
        _ => Offer::Nothing,
    }
}

fn not_used(why: &str) -> String {
    format!(
        "A cheat is saved for this game, but this Play does not use it: {why}. \"Play with cheats\" lets you choose."
    )
}

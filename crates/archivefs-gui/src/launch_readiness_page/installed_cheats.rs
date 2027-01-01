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

/// How the note after a start begins; the card shows it as plain information.
pub(crate) const STARTED_WITH: &str = "Started with ";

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

/// What EmuWiz knows about the cheats switched on in the file it wrote for a
/// game: read on a worker (it fingerprints the game file), shown on the game's
/// page before Play and used by Play.
#[derive(Debug, Clone)]
pub(crate) struct InstalledState {
    pub(crate) written: WrittenCht,
    /// The cheats switched on in that file, the player's own included.
    pub(crate) on: Vec<String>,
    /// Why EmuWiz could not tell (a drive that did not answer in time).
    pub(crate) note: Option<String>,
    /// What Play does with them as the game is set up now.
    pub(crate) play: PlayUse,
}

/// What Play, as the game is set up now, does with the cheats that are on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum PlayUse {
    /// Nobody asked (Play itself, which decides with its own request).
    #[default]
    NotAsked,
    /// The game cannot be started now: nothing is promised.
    NotReady,
    Uses,
    /// Play would start the game without them; the whole sentence.
    Ordinary(String),
    /// RetroArch's own settings switch enabled cheats on at every start, so
    /// no Play can be promised to be without them.
    ByItself,
}

/// Whether RetroArch switches enabled cheats on by itself when a game starts.
/// `false` too when its settings do not say (that is its standard).
fn by_itself(request: &RetroArchLaunchRequest) -> bool {
    request
        .expected_configuration_file
        .as_deref()
        .and_then(|file| {
            archivefs_core::patch_manager::read_config_bool(file, None, "apply_cheats_after_load")
        })
        .unwrap_or(false)
}

/// What an ordinary Play says when RetroArch may start the cheats anyway.
pub(crate) const MAY_START_ANYWAY: &str = "RetroArch is set to switch cheats on by itself, so this Play may have started with the cheats that are on. To play without them, switch them off under Cheats.";

/// What Play does with the cheats in `written` when the game is set up as in
/// `input`: the very request and the very decision Play uses. Worker only.
pub(crate) fn play_use(input: &super::LaunchReadinessInput, written: &WrittenCht) -> PlayUse {
    use super::{GamerPlayAction, TypedLaunchRequest, gamer_play_action};
    match crate::storage_gate::waiting(|| gamer_play_action(input)) {
        GamerPlayAction::BlockedTyped(_) => PlayUse::NotReady,
        GamerPlayAction::Launch(request) => match *request {
            TypedLaunchRequest::RetroArch(request, _) if by_itself(&request) => PlayUse::ByItself,
            TypedLaunchRequest::RetroArch(request, None) => {
                match offer_from(&request, written.clone()) {
                    Offer::Ordinary(why) => PlayUse::Ordinary(why),
                    Offer::Use { .. } | Offer::Nothing => PlayUse::Uses,
                }
            }
            TypedLaunchRequest::RetroArch(_, Some(_)) => PlayUse::Ordinary(not_used(
                "a game with several discs is not started with these cheats yet",
            )),
            _ => PlayUse::Ordinary(
                "A cheat is saved for this game in RetroArch, but Play starts another emulator, which does not use it."
                    .into(),
            ),
        },
    }
}

pub(crate) use archivefs_core::patch_manager::CHEAT_FILE_WRITES;

/// An archive is played through its own staged route, never this one.
fn is_archive(game: &Path) -> bool {
    game.extension().is_some_and(|e| {
        ["zip", "7z", "rar", "chd"]
            .iter()
            .any(|a| e.eq_ignore_ascii_case(a))
    })
}

/// Why Play does not start the cheats of a game inside a ZIP, 7z, RAR or CHD.
pub(crate) const ARCHIVE_WHY: &str =
    "a game inside a ZIP, 7z, RAR or CHD is not started with these cheats yet";

/// Never on the window's thread.
pub(crate) fn state(game: &Path, data_dir: &Path) -> InstalledState {
    let found = written_cht_for_game(game, data_dir);
    // A game inside an archive is played through its own staged route, which
    // does not start cheats from here yet: say so beside the cheats that are on.
    let written = match found {
        WrittenCht::Ours(file) | WrittenCht::Ask(file) if is_archive(game) => {
            WrittenCht::Unusable {
                file,
                why: ARCHIVE_WHY.into(),
            }
        }
        other => other,
    };
    let file = match &written {
        WrittenCht::Ours(file) | WrittenCht::Ask(file) | WrittenCht::Unusable { file, .. } => {
            Some(file)
        }
        WrittenCht::None => None,
    };
    let on = file
        .and_then(|file| archivefs_core::cheat_finder::cht_add::cheats_in_file(file).ok())
        .map(|cheats| {
            cheats
                .into_iter()
                .filter(|c| c.enabled)
                .map(|c| c.description)
                .collect()
        })
        .unwrap_or_default();
    InstalledState {
        written,
        on,
        note: None,
        play: PlayUse::NotAsked,
    }
}

/// The names of the cheats switched on in a cheat file, read as the file says.
fn switched_on_in(file: &Path) -> std::collections::BTreeSet<String> {
    archivefs_core::cheat_finder::cht_add::cheats_in_file(file)
        .map(|cheats| {
            cheats
                .into_iter()
                .filter(|c| c.enabled)
                .map(|c| c.description)
                .collect()
        })
        .unwrap_or_default()
}

/// What the game's page says before Play, and what the button there does.
pub(crate) fn card_words(state: &InstalledState) -> Option<(String, CardButton)> {
    if state.on.is_empty() || state.play == PlayUse::NotReady {
        return None;
    }
    // Never "on" before a Play that would leave them out. A file that only
    // needs the person's word is asked about instead.
    if let (PlayUse::Ordinary(why), WrittenCht::Ours(_)) = (&state.play, &state.written) {
        return Some((why.clone(), CardButton::None));
    }
    let n = state.on.len();
    let many = if n == 1 { "cheat" } else { "cheats" };
    let (are, them) = if n == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    let names = state.on.join(", ");
    if state.play == PlayUse::ByItself
        && matches!(
            state.written,
            WrittenCht::Ours(_) | WrittenCht::Unusable { .. }
        )
    {
        // "Play without cheats" would be a promise EmuWiz cannot keep.
        return Some((
            format!(
                "{n} {many} on: {names}. RetroArch is set to switch cheats on by itself, so every Play may use {them}. To play without {them}, switch {them} off under Cheats."
            ),
            CardButton::None,
        ));
    }
    match &state.written {
        WrittenCht::Ours(_) => Some((
            format!("{n} {many} on: {names}."),
            CardButton::PlayWithoutCheats,
        )),
        WrittenCht::Ask(_) => Some((
            format!(
                "{n} {many} ({names}) {are} in this game's cheat file, which EmuWiz did not leave as it is now (an earlier version wrote it, or something changed it since). Use {them} for this game?"
            ),
            CardButton::UseForThisGame,
        )),
        WrittenCht::Unusable { why, .. } => Some((
            format!("{n} {many} ({names}) {are} saved, but Play does not use {them}: {why}."),
            CardButton::None,
        )),
        WrittenCht::None => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardButton {
    None,
    PlayWithoutCheats,
    UseForThisGame,
}

/// What a plain Play does, once it is known what EmuWiz wrote for the game.
/// Read only; any doubt is an ordinary Play, never an error.
pub(crate) fn offer_from(request: &RetroArchLaunchRequest, written: WrittenCht) -> Offer {
    match decide(request, written) {
        // "This Play does not use it" would not be true.
        Offer::Ordinary(_) if by_itself(request) => Offer::Ordinary(MAY_START_ANYWAY.into()),
        offer => offer,
    }
}

fn decide(request: &RetroArchLaunchRequest, written: WrittenCht) -> Offer {
    let content = &request.selected_content_path;
    let file = match written {
        WrittenCht::Ours(file) => file,
        WrittenCht::None => return Offer::Nothing,
        // The game's page asks once; this Play stays ordinary.
        WrittenCht::Ask(file) => {
            return decide_unusable(
                &file,
                "its cheat file is not as EmuWiz left it; confirm on the game's page that the cheats are for this game",
            );
        }
        WrittenCht::Unusable { file, why } => return decide_unusable(&file, &why),
    };
    let mut choice = match Choice::load(request, &file) {
        Ok(choice) => choice,
        Err(why) => return Offer::Ordinary(not_used(&why)),
    };
    let switched_on = switched_on_in(&file);
    let on: Vec<&mut Row> = choice
        .rows
        .iter_mut()
        .filter(|row| switched_on.contains(&row.candidate.title))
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
    if on.len() != switched_on.len() {
        return Offer::Ordinary(not_used(
            "some of the cheats that are on cannot be used with this core",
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
        "{STARTED_WITH}{} cheat{} on: {}.",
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
fn decide_unusable(file: &Path, why: &str) -> Offer {
    if switched_on_in(file).is_empty() {
        Offer::Nothing
    } else {
        Offer::Ordinary(not_used(why))
    }
}

fn not_used(why: &str) -> String {
    format!(
        "A cheat is saved for this game, but this Play does not use it: {why}. \"Play with cheats\" lets you choose."
    )
}

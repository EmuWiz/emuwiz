//! "Folder systems": confirm once that the games in an organised folder are
//! for one system, so they get ordinary Play without "Try anyway"; one by one
//! from a game's Launch page or in bulk from a preview of the library's
//! folder-based systems; listed here with Undo.
//!
//! A confirmation is the person's choice, never identification: it is never
//! shown as verified, stronger evidence still wins, and Play's own checks run
//! as before. The work runs in the background (database writes only; no game
//! file is read or changed).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use archivefs_core::confirmed_folders::{self as folders, Applied, Candidate, Rule, RuleState};
use archivefs_core::unsystemed_folders::{
    self, ChoiceBatch, ConfirmEffect, Unsystemed, UnsystemedFolder,
};
use eframe::egui;

use super::activity::CancelPolicy;
use super::backend::Command;
use super::{App, Route};
use crate::ui::page_kit::{self, Chip};

#[derive(Default)]
pub(super) struct State {
    pub job: Option<u64>,
    pub loaded: bool,
    pub rules: Vec<(Rule, RuleState)>,
    pub candidates: Vec<Candidate>,
    /// Folders ticked for bulk confirmation.
    pub ticked: BTreeSet<(PathBuf, String)>,
    /// A folder the Launch page asked to confirm, ticked once the preview
    /// arrives.
    pub wanted: Option<(PathBuf, String)>,
    /// The folder Identify Games asked about: its question comes first.
    pub first: Option<PathBuf>,
    /// That question still has to be brought into view, once.
    pub show_first: bool,
    /// Why the folder the Launch page asked for could not be ticked.
    pub wanted_why: Option<String>,
    /// Ticks taken off because their folder was no longer offered.
    pub lost_ticks: usize,
    /// The library changed while a read of the folders was running.
    pub library_changed_during_read: bool,
    /// The read that is running (or ran last) was the automatic one.
    pub last_was_load: bool,
    /// The error shown came from something the person asked for.
    pub error_from_action: bool,
    /// The last read of the page failed: what it lists is not the answer.
    pub read_failed: bool,
    pub result: Option<String>,
    pub error: Option<String>,
    /// Why a folder cannot be reached, in plain words, by folder.
    pub reasons: std::collections::HashMap<PathBuf, String>,
    /// Folders that are links, with the place each leads to.
    pub links: std::collections::HashMap<PathBuf, PathBuf>,
    /// The games a folder's confirmation leaves alone, read when the person
    /// presses Review: the folder, then what was found.
    pub review: Option<(PathBuf, folders::ReviewSamples)>,
    /// Folders with games that have no system yet (or only a guess).
    pub unsystemed: Unsystemed,
    /// The system picked in each "Which system is this?" list: folder, and
    /// the kind of file for a mixed folder.
    pub picked: std::collections::HashMap<(PathBuf, Option<String>), String>,
    /// Folders the person said "Not now" to, until the page is opened again.
    pub postponed: BTreeSet<PathBuf>,
    /// Systems the person chose for games, one entry per moment they were
    /// chosen. Read from the library, so Undo is there on every visit and
    /// after a restart.
    pub choices: Vec<ChoiceBatch>,
    /// Games the last look at folder names gave a system, still to take back.
    pub names_undoable: usize,
    /// What confirming a folder as a system would change, once counted.
    pub effects: std::collections::HashMap<(PathBuf, String), ConfirmEffect>,
    /// Counts already asked for (so a count is never asked twice).
    pub effects_asked: std::collections::HashSet<(PathBuf, String)>,
    /// A count failed: say so and let the person ask again, never retry on
    /// its own.
    pub effect_failed: bool,
    /// Every saved choice is listed, not only the newest.
    pub show_all_choices: bool,
}

/// What the background job does.
#[derive(Debug, Clone)]
pub(super) enum FolderAction {
    Load,
    Confirm(Vec<(PathBuf, String)>),
    Undo(Vec<PathBuf>),
    /// Read, for one folder, the games confirming would leave alone.
    Review(PathBuf, String),
    /// Set one system for these games only (one kind of file in a mixed
    /// folder): the person's choice for each game, never identification.
    ChooseKind(Vec<PathBuf>, String),
    /// Take back one batch of choices: the games chosen together, and when.
    UndoChoice(Vec<i64>, String),
    /// Count what confirming this folder as this system would change.
    Effect(PathBuf, String),
    /// Take back the systems given from folder names at the last look.
    UndoFolderNames,
}

/// What it found or did.
#[derive(Debug, Clone)]
pub(super) struct FolderSystems {
    pub rules: Vec<(Rule, RuleState)>,
    pub candidates: Vec<Candidate>,
    pub note: Option<String>,
    pub reasons: Vec<(PathBuf, String)>,
    /// Folders that are links, with the place each leads to.
    pub links: Vec<(PathBuf, PathBuf)>,
    pub review: Option<(PathBuf, folders::ReviewSamples)>,
    /// What was asked stopped part-way (the error): never shown as a finished
    /// activity, although the page is read again to show what was done.
    pub stopped_part_way: Option<String>,
    pub unsystemed: Unsystemed,
    pub choices: Vec<ChoiceBatch>,
    pub names_undoable: usize,
    pub effect: Option<(PathBuf, String, ConfirmEffect)>,
}

/// Runs `action` against the library at `database_path`.
pub(super) fn run(database_path: &Path, action: &FolderAction) -> Result<FolderSystems, String> {
    let store = folders::store_path(database_path);
    let mut stopped_part_way = None;
    // A profile that has not scanned yet has no library, which is a normal
    // starting state: show what is confirmed and no games, not an error. A
    // library that may have existed keeps the real error below.
    if matches!(
        action,
        FolderAction::Load | FolderAction::Review(..) | FolderAction::Effect(..)
    ) && archivefs_core::library_absence(database_path)
        == archivefs_core::LibraryAbsence::NeverCreated
    {
        let rules = folders::load(&store)
            .map_err(|e| e.to_string())?
            .rules
            .into_iter()
            .map(|rule| {
                let state = folders::state(&rule);
                (rule, state)
            })
            .collect();
        return Ok(FolderSystems {
            rules,
            candidates: Vec::new(),
            note: None,
            reasons: Vec::new(),
            links: Vec::new(),
            review: None,
            stopped_part_way: None,
            unsystemed: Unsystemed::default(),
            choices: Vec::new(),
            names_undoable: 0,
            effect: None,
        });
    }
    if let FolderAction::Effect(folder, platform) = action {
        // Only the count is asked for: no re-read of the whole page.
        let database = archivefs_core::Database::open_read_only(database_path)
            .map_err(|error| error.to_string())?;
        let effect = unsystemed_folders::confirm_effect(&database, &store, folder, platform)
            .map_err(|error| error.to_string())?;
        return Ok(FolderSystems {
            rules: Vec::new(),
            candidates: Vec::new(),
            note: None,
            reasons: Vec::new(),
            links: Vec::new(),
            review: None,
            stopped_part_way: None,
            unsystemed: Unsystemed::default(),
            choices: Vec::new(),
            names_undoable: 0,
            effect: Some((folder.clone(), platform.clone(), effect)),
        });
    }
    let note = match action {
        // Opening the page only reads: the look at folder names is its own
        // queued job (`look_at_folder_names`).
        FolderAction::Load => None,
        FolderAction::UndoFolderNames => {
            let mut database = archivefs_core::Database::open_or_create(database_path)
                .map_err(|error| error.to_string())?;
            let done =
                archivefs_core::folder_redetect::undo_counted(&mut database, database_path, &store)
                    .map_err(|error| error.to_string())?;
            Some(if done.left == 0 {
                format!(
                    "Taken back for {} game{}. Each has the system it had before (none, if it had none). Your game files were not changed.",
                    done.back,
                    plural(done.back)
                )
            } else {
                format!(
                    "{} of {} taken back; {} could not be, and still {} the system from the folder name. Your game files were not changed.",
                    done.back,
                    done.back + done.left,
                    done.left,
                    if done.left == 1 { "has" } else { "have" }
                )
            })
        }
        FolderAction::Confirm(chosen) => {
            // A folder that is away cannot be confirmed; one of them must not
            // stop the folders that can. Say how many were left for later.
            let prober = archivefs_core::source_availability::SourceProber::live();
            let (here, away): (Vec<_>, Vec<_>) = chosen.iter().cloned().partition(|(folder, _)| {
                folders::reach(&prober, folder) == folders::Reach::Reachable
            });
            if here.is_empty() {
                return Err(away_text(&away));
            }
            let mut database = archivefs_core::Database::open_or_create(database_path)
                .map_err(|error| error.to_string())?;
            // An error part-way keeps the rule and the batches already
            // written: the page is read again and says so, instead of
            // showing only an error over a changed library.
            let mut note = match folders::confirm(&mut database, &store, &here) {
                Ok(applied) => confirmed_note(here.len(), &applied),
                Err(error) => {
                    let error = error.to_string();
                    let error = error.trim_start_matches("database error: ").to_string();
                    let text = format!(
                        "Confirming stopped part-way ({error}). What was already confirmed stays, and Undo on the folder takes it back. Your game files were not changed."
                    );
                    stopped_part_way = Some(error);
                    text
                }
            };
            if !away.is_empty() {
                note.push(' ');
                note.push_str(&away_text(&away));
            }
            Some(note)
        }
        FolderAction::Review(..) | FolderAction::Effect(..) => None,
        FolderAction::ChooseKind(paths, platform) => {
            let mut database = archivefs_core::Database::open_or_create(database_path)
                .map_err(|error| error.to_string())?;
            let done = unsystemed_folders::choose_system(&mut database, &store, paths, platform)
                .map_err(|error| error.to_string())?;
            Some(kind_chosen_text(
                done.set,
                done.skipped,
                archivefs_core::platform::display_name_for(platform),
            ))
        }
        FolderAction::UndoChoice(ids, assigned_at) => {
            let mut database = archivefs_core::Database::open_or_create(database_path)
                .map_err(|error| error.to_string())?;
            let taken = unsystemed_folders::undo_choice(
                &mut database,
                &archivefs_core::manual_platform_choices::store_path(database_path),
                ids,
                assigned_at,
            )
            .map_err(|error| error.to_string())?;
            let mut text = format!(
                "Your choice was taken back for {} game{}. Your game files were not changed.",
                taken.taken,
                plural(taken.taken)
            );
            if taken.unchecked > 0 || taken.record_kept {
                text.push_str(&format!(
                    " {} of them could not be checked for a saved copy of the choice (their drive is not connected, or the copy could not be cleared), so a choice also made in a game's own panel may come back at the next scan.",
                    if taken.record_kept { taken.taken } else { taken.unchecked }
                ));
            }
            Some(text)
        }
        FolderAction::Undo(chosen) => {
            let mut database = archivefs_core::Database::open_or_create(database_path)
                .map_err(|error| error.to_string())?;
            // A folder set from its name was never confirmed by the person.
            let by_name = folders::load(&store)
                .map_err(|error| error.to_string())?
                .rules
                .iter()
                .filter(|rule| chosen.contains(&rule.folder))
                .all(|rule| rule.by_name);
            let (removed, removing) = if by_name {
                ("Folder's system removed", "Removing the folder's system")
            } else {
                ("Confirmation removed", "Removing the confirmation")
            };
            match folders::undo(&mut database, &store, chosen) {
                Ok(changed) => Some(format!(
                    "{removed}. {changed} game{} went back to the system EmuWiz had before. Your game files were not changed.",
                    plural(changed)
                )),
                Err(error) => {
                    let error = error.to_string();
                    let error = error.trim_start_matches("database error: ").to_string();
                    let text = format!(
                        "{removing} stopped part-way ({error}). Some games may have gone back; the list below shows which, and Undo can be pressed again. Your game files were not changed."
                    );
                    stopped_part_way = Some(error);
                    Some(text)
                }
            }
        }
    };
    // Reading the folders' systems never writes. A library that still waits
    // for its upgrade (or was only just made) is read as it is, instead of
    // failing the whole activity; only Confirm and Undo above need to write.
    let database = if matches!(
        action,
        FolderAction::Load | FolderAction::Review(..) | FolderAction::Effect(..)
    ) {
        archivefs_core::Database::open_read_only(database_path)
    } else {
        archivefs_core::Database::open_or_create(database_path)
    }
    .map_err(|e| e.to_string())?;
    let rules: Vec<(Rule, RuleState)> = folders::load(&store)
        .map_err(|e| e.to_string())?
        .rules
        .into_iter()
        .map(|rule| {
            let state = folders::state(&rule);
            (rule, state)
        })
        .collect();
    let candidates = folders::preview(&database, &store).map_err(|e| e.to_string())?;
    // Why folders are away, asked once per folder (bounded: a library with
    // very many away folders names the first ones).
    let prober = archivefs_core::source_availability::SourceProber::live();
    let reasons = candidates
        .iter()
        .filter(|c| !c.reachable() && c.games > 0 && !c.already_confirmed)
        .take(MAX_REASONS)
        .filter_map(|c| {
            folders::why_unreachable(&prober, &c.folder)
                .map(|reason| (c.folder.clone(), reason.plain()))
        })
        .collect();
    // Only folders that answered just now.
    let links = candidates
        .iter()
        .filter(|c| c.reachable())
        .map(|c| &c.folder)
        .chain(
            rules
                .iter()
                .filter(|(_, state)| *state == RuleState::Active)
                .map(|(rule, _)| &rule.folder),
        )
        .filter_map(|folder| folders::link_target(folder).map(|to| (folder.clone(), to)))
        .collect();
    let review = match action {
        FolderAction::Review(folder, platform) => Some((
            folder.clone(),
            folders::review_samples(&database, folder, platform)
                .map_err(|error| error.to_string())?,
        )),
        _ => None,
    };
    let unsystemed = unsystemed_folders::unsystemed_folders(
        &database,
        &store,
        &archivefs_core::source_availability::SourceProber::live(),
    )
    .map_err(|e| e.to_string())?;
    Ok(FolderSystems {
        rules,
        candidates,
        note,
        reasons,
        links,
        review,
        stopped_part_way,
        unsystemed,
        choices: unsystemed_folders::choice_batches(&database).map_err(|e| e.to_string())?,
        names_undoable: archivefs_core::folder_redetect::undoable(&database, database_path),
        effect: None,
    })
}

/// The quiet look after the complete library is shown: games with no system (or
/// only a guess from their path) take the system their folder name gives, and
/// folders named for their system are confirmed, without reading any file.
/// Nothing happens when there is no library yet; a library that cannot be
/// written to now is looked at again next time.
pub(super) fn look_at_folder_names(database_path: &Path) -> Option<String> {
    if archivefs_core::library_absence(database_path)
        == archivefs_core::LibraryAbsence::NeverCreated
    {
        return None;
    }
    look_again_note(database_path, &folders::store_path(database_path))
}

/// PlayStation packages an earlier scan took out of their folder's system go
/// back, before the folder names are looked at. How many.
pub(super) fn put_packages_back(database_path: &Path) -> usize {
    // Never creates a library.
    if !database_path.exists() {
        return 0;
    }
    archivefs_core::Database::open_or_create(database_path)
        .and_then(|mut database| database.put_back_switched_packages())
        .unwrap_or_else(|error| {
            log::warn!("putting PlayStation packages back failed: {error}");
            0
        })
}

/// What is said of system folders that were not confirmed by themselves: why,
/// and that nothing is asked of the person.
fn left_out_words(left_out: &[std::path::PathBuf]) -> String {
    let names = left_out
        .iter()
        .map(|folder| folder_name(folder))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} folder{} with a name EmuWiz cannot store: {names}. No folder rule is saved for {}. You need to do nothing: their games keep the system their folder's name gives them.",
        left_out.len(),
        plural(left_out.len()),
        if left_out.len() == 1 { "it" } else { "them" },
    )
}

fn look_again_note(database_path: &Path, store: &Path) -> Option<String> {
    use archivefs_core::folder_redetect as redetect;
    // Never creates a library: a missing one keeps the error the page shows.
    if !database_path.exists() {
        return None;
    }
    let mut database = archivefs_core::Database::open_or_create(database_path).ok()?;
    let mut parts = Vec::new();
    match redetect::look_again_stoppable(&mut database, database_path, store, &|| {
        redetect::CLOSING.load(std::sync::atomic::Ordering::Relaxed)
    }) {
        Ok(Some(looked)) if looked.set > 0 => parts.push(format!(
            "{} game{} now have the system their folder name gives.",
            super::browse_play::thousands(looked.set),
            plural(looked.set)
        )),
        Ok(_) => {}
        Err(error) => log::warn!("looking at folder names again failed: {error}"),
    }
    let mut changed = parts.len();
    let mut left_out_note = None;
    match redetect::confirm_named_stoppable(&mut database, database_path, store, &redetect::CLOSING)
    {
        Ok(Some(done)) => {
            if done.folders > 0 {
                parts.push(format!(
                    "{} folder{} named for their system ({} game{}) were set from their names.",
                    done.folders,
                    plural(done.folders),
                    done.games,
                    plural(done.games),
                ));
                changed += 1;
            }
            if !done.left_out.is_empty() {
                left_out_note = Some(left_out_words(&done.left_out));
            }
        }
        Ok(None) => {}
        Err(error) => log::warn!("confirming folders named for their system failed: {error}"),
    }
    let mut note = if changed > 0 {
        Some(format!(
            "{} This is a hint from the names, not identification; one Undo takes it all back (Detect Systems). Your game files were not changed.",
            parts.join(" ")
        ))
    } else {
        None
    };
    if let Some(left_out) = left_out_note {
        note = Some(match note {
            Some(text) => format!("{text} {left_out}"),
            None => left_out,
        });
    }
    note
}

/// What a per-kind choice did, in plain words.
fn kind_chosen_text(games: usize, skipped: usize, system: &str) -> String {
    let left = if skipped > 0 {
        format!(
            " {skipped} game{} {} left alone: since the list was drawn, each was identified, chosen for by you, or is no longer there.",
            plural(skipped),
            if skipped == 1 { "was" } else { "were" },
        )
    } else {
        String::new()
    };
    format!(
        "{games} game{} set to {system}. This is your choice, not identification, and it never changes your game files. Undo takes it back.{left}",
        plural(games)
    )
}

/// Folders whose unreachable reason is worked out per page read.
const MAX_REASONS: usize = 40;

/// Why folders were left out: they cannot be reached now.
fn away_text(away: &[(PathBuf, String)]) -> String {
    match away {
        [(folder, _)] => format!(
            "{} cannot be reached now (drive not connected, not answering, or the folder moved), so it was not confirmed. Nothing was changed there.",
            folder.display()
        ),
        _ => format!(
            "{} folders cannot be reached now (drive not connected, or folders moved) and were not confirmed. Nothing was changed there.",
            away.len()
        ),
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub(super) fn confirmed_note(folders: usize, applied: &Applied) -> String {
    let mut note = format!(
        "Confirmed {folders} folder{}: {} game{} will play as your choice. Your game files were not changed.",
        plural(folders),
        applied.confirmed + applied.already,
        plural(applied.confirmed + applied.already)
    );
    if !applied.left_out.is_empty() {
        note.push_str(&format!(
            " {} file{} left out: the system does not use that format.",
            applied.left_out.len(),
            plural(applied.left_out.len())
        ));
    }
    if !applied.own_folder.is_empty() {
        note.push_str(&format!(
            " {} game{} in a folder further in named for another system kept that system; confirm that folder on its own if you want.",
            applied.own_folder.len(),
            plural(applied.own_folder.len())
        ));
    }
    if applied.own_choice > 0 {
        note.push_str(&format!(
            " {} game{} keep the system you chose for them.",
            applied.own_choice,
            plural(applied.own_choice)
        ));
    }
    if !applied.conflicts.is_empty() {
        note.push_str(&format!(
            " {} game{} kept another system the file itself or a catalogue shows; check them on their Launch page.",
            applied.conflicts.len(),
            plural(applied.conflicts.len())
        ));
    }
    note
}

/// Whether a candidate may be ticked: something to confirm, and every game
/// in the folder agrees.
pub(super) fn offerable(candidate: &Candidate) -> bool {
    candidate.games > 0
        && candidate.mixed == 0
        && !candidate.already_confirmed
        && candidate.reachable()
}

/// Shown when no folder is waiting to be confirmed.
/// What the page is for and why to use it.
const INTRO: &str = "Some game files (such as .d64, .adf or .dsk) are shared by several systems, so EmuWiz can only guess their system from the folder they sit in. Confirm a folder's system once and every game in it, now and later, plays on that system without asking.";

/// What confirming does not do.
const NOT_CHANGED: &str = "Confirming only records your choice in EmuWiz's own library. No game file is moved, renamed or changed. It is your choice, not identification, so nothing is shown as verified. Undo is on each confirmed folder below.";

const CONFIRM_HELP: &str = "Records that this folder's games are for this system, so they play without asking. Games that already have a system from their own content, a catalogue or your choice keep it. No file is moved, renamed or changed.";

const NOTHING_TO_CONFIRM: &str = "No game folder is waiting for you here. \
Next, identify your games so EmuWiz can check them against trusted catalogues.";

pub(super) fn state_text(state: RuleState) -> &'static str {
    match state {
        RuleState::Active => "In use",
        _ => "Not in use now",
    }
}

/// Why a confirmed folder is not in use, and what its buttons do. Shown in
/// full on the card, never only in the chip.
pub(super) fn not_in_use_text(state: RuleState, platform: &str, by_name: bool) -> Option<String> {
    let why = match state {
        RuleState::Active => return None,
        RuleState::Away => {
            return Some(
                "The folder cannot be reached now: its drive or mounted archive is not connected, or the folder was moved or renamed. It is used again by itself when it is back at this place."
                    .into(),
            );
        }
        RuleState::OtherStorage => {
            "Another drive or share is at this place now, not the one that was there before."
        }
        RuleState::Replaced => {
            "The drive is the same, but another folder is at this place now: the first one was moved, or made again under the same name."
        }
        RuleState::Renumbered => {
            "This folder is inside a mounted archive, or on a drive that gets a new number each time it is connected, so after a restart it no longer looks the same. It does not mean that anything is wrong, but EmuWiz cannot prove that it is the same folder. For a mounted archive, a confirmation made now also remembers the archive, so that EmuWiz can know it again by itself."
        }
    };
    let undo = if by_name { "Remove" } else { "Undo" };
    Some(format!(
        "{why} \u{201c}Confirm again here\u{201d} says that the folder there now holds {platform} games, and they play without asking again. \u{201c}{undo}\u{201d} forgets it, and each game gets back the system EmuWiz had before. Neither changes a game file or a catalogue check."
    ))
}

/// The activity of reading this page.
pub(super) const READING_FOLDER_SYSTEMS: &str = "Reading folder systems";

/// Said where no confirmed folder is listed: "None yet." is an answer, so it
/// waits for one.
fn no_confirmed_folder(state: &State) -> &'static str {
    if !state.loaded {
        "Looking at your folders…"
    } else if state.read_failed {
        "Your folders could not be read. The reason is at the top of this page."
    } else {
        "None yet."
    }
}

impl App {
    /// Opens the page, asking it to tick `folder` for `platform`.
    pub(super) fn open_folder_systems(&mut self, wanted: Option<(PathBuf, String)>) {
        self.folder_systems.wanted = wanted;
        self.folder_systems.loaded = false;
        self.folder_systems.postponed.clear();
        self.folder_systems.first = None;
        self.folder_systems.show_first = false;
        self.go(Route::FolderSystems);
    }

    /// Opens the page at the question about one folder.
    pub(super) fn open_folder_question(&mut self, folder: PathBuf) {
        self.open_folder_systems(None);
        self.folder_systems.first = Some(folder);
        self.folder_systems.show_first = true;
    }

    /// One line where the person is looking (Home, Library) after EmuWiz set
    /// systems from folder names: what it did, Show (the page), Undo (the one
    /// bulk Undo) or Hide. Nothing here changes anything but Undo.
    pub(super) fn folder_names_notice_row(&mut self, ui: &mut egui::Ui) {
        self.packages_notice_row(ui);
        let Some(text) = self.folder_names_notice.clone() else {
            return;
        };
        let mut show = false;
        let mut undo = false;
        let mut hide = false;
        page_kit::card_frame(ui, |ui| {
            // One sentence on its own lines; the buttons are a row below it.
            ui.add(egui::Label::new(text).wrap());
            ui.horizontal_wrapped(|ui| {
                if ui.button("Show").clicked() {
                    show = true;
                }
                if ui
                    .add_enabled(self.folder_systems.job.is_none(), egui::Button::new("Undo"))
                    .on_hover_text("Puts those games back as they were. A folder or game you set yourself stays.")
                    .clicked()
                {
                    undo = true;
                }
                if ui.small_button("Hide").clicked() {
                    hide = true;
                }
            });
        });
        ui.add_space(page_kit::GAP);
        if show || undo || hide {
            self.folder_names_notice = None;
        }
        if undo {
            self.start_folder_action(FolderAction::UndoFolderNames);
        } else if show {
            self.go(Route::FolderSystems);
        }
    }

    /// The packages put back; Undo is at the top of History.
    fn packages_notice_row(&mut self, ui: &mut egui::Ui) {
        let Some(packages) = self.packages_notice else {
            return;
        };
        let (mut show, mut hide) = (false, false);
        page_kit::card_frame(ui, |ui| {
            let text = super::history_system_choices::put_back_note(packages);
            ui.add(egui::Label::new(text).wrap());
            ui.horizontal_wrapped(|ui| {
                show = ui.button("Show in History").clicked();
                hide = ui.small_button("Hide").clicked();
            });
        });
        ui.add_space(page_kit::GAP);
        if show || hide {
            self.packages_notice = None;
        }
        if show {
            self.go(Route::Section(super::routes::Section::History));
        }
    }

    fn start_folder_action(&mut self, action: FolderAction) {
        if self.folder_systems.job.is_some() {
            return;
        }
        let label = match action {
            FolderAction::Load => READING_FOLDER_SYSTEMS,
            FolderAction::Confirm(_) => "Confirming folder systems",
            FolderAction::Undo(_) => "Removing a folder's system",
            FolderAction::Review(..) => "Reading why some games stay as they are",
            FolderAction::ChooseKind(..) => "Setting a system for some games",
            FolderAction::UndoChoice(..) => "Taking back a system choice",
            FolderAction::Effect(..) => "Counting what this would change",
            FolderAction::UndoFolderNames => "Taking back systems set from folder names",
        };
        let job =
            self.activity
                .queue_with(label, Route::FolderSystems, CancelPolicy::NotCancellable);
        self.folder_systems.job = Some(job);
        // The automatic re-read does not wipe an error a person's action left.
        self.folder_systems.last_was_load = matches!(action, FolderAction::Load);
        if !self.folder_systems.last_was_load {
            self.folder_systems.error = None;
            self.folder_systems.error_from_action = false;
        }
        self.send(job, Command::FolderSystems { action });
    }

    pub(super) fn finish_folder_systems(&mut self, result: Result<FolderSystems, String>) {
        // A count alone (`effect`) does not read the folders again.
        if result.as_ref().is_ok_and(|found| found.effect.is_none()) {
            self.reading_succeeded(READING_FOLDER_SYSTEMS);
        }
        let state = &mut self.folder_systems;
        state.job = None;
        // A library change that arrived during this read is not lost: the
        // preview is read again, and what this outdated answer cannot decide
        // (ticks, the folder to tick) waits for that read.
        let outdated = std::mem::take(&mut state.library_changed_during_read);
        state.loaded = !outdated;
        if let Ok(found) = &result
            && let Some((folder, platform, effect)) = &found.effect
        {
            // A count only: the rest of the page is as it was.
            // A count taken while the library changed is outdated: it is not
            // kept, and the page is read again, so Confirm never rests on it.
            if outdated {
                state
                    .effects_asked
                    .remove(&(folder.clone(), platform.clone()));
            } else {
                state
                    .effects
                    .insert((folder.clone(), platform.clone()), effect.clone());
            }
            state.effect_failed = false;
            return;
        }
        match result {
            Ok(found) => {
                state.read_failed = false;
                if !state.error_from_action {
                    state.error = None;
                }
                let changed = found.note.is_some();
                state.rules = found.rules;
                state.candidates = found.candidates;
                state.reasons = found.reasons.into_iter().collect();
                state.links = found.links.into_iter().collect();
                state.unsystemed = found.unsystemed;
                state.choices = found.choices;
                state.names_undoable = found.names_undoable;
                state.effects.clear();
                state.effects_asked.clear();
                state.effect_failed = false;
                if found.review.is_some() {
                    state.review = found.review;
                }
                state.result = found.note.or(state.result.take());
                // A game's own folder is asked about with the others beside it.
                if let Some(first) = &mut state.first
                    && let Some(row) = state
                        .unsystemed
                        .folders
                        .iter()
                        .find(|row| row.asks_about(first))
                {
                    first.clone_from(&row.folder);
                }
                // The folder Identify Games asked about has its system by now:
                // say so, and put no other folder in its place.
                if !outdated
                    && let Some(folder) = state.first.take_if(|first| {
                        !state.unsystemed.folders.iter().any(|f| f.folder == *first)
                    })
                    && std::mem::take(&mut state.show_first)
                {
                    state.result = Some(format!(
                        "'{}' no longer needs an answer.",
                        folder_name(&folder)
                    ));
                }
                let before = state.ticked.len();
                if !outdated {
                    state.ticked.retain(|key| {
                        state
                            .candidates
                            .iter()
                            .any(|c| (&c.folder, &c.platform) == (&key.0, &key.1) && offerable(c))
                    });
                    state.lost_ticks = before - state.ticked.len();
                }
                // The folder to tick stays until a read that is current.
                if let Some(wanted) = state.wanted.take_if(|_| !outdated) {
                    let found = state
                        .candidates
                        .iter()
                        .find(|c| (&c.folder, &c.platform) == (&wanted.0, &wanted.1));
                    match found {
                        Some(c) if offerable(c) => {
                            state.ticked.insert(wanted);
                            state.wanted_why = None;
                        }
                        other => {
                            state.wanted_why = Some(why_not_ticked(
                                &wanted.0,
                                other,
                                state.reasons.get(&wanted.0).map(String::as_str),
                            ));
                        }
                    }
                }
                let mixed = state
                    .candidates
                    .iter()
                    .filter(|c| c.mixed > 0)
                    .map(|c| c.folder.clone())
                    .collect();
                if let Some(workflows) = &mut self.native_workflows {
                    workflows.set_mixed_folders(mixed);
                }
                if changed {
                    // Every game's system may have changed: read the library
                    // again and forget launch answers given before.
                    self.review.invalidate();
                    self.load(false);
                }
            }
            Err(error) => {
                // A failed count is asked again only when the person says so.
                state.effect_failed = true;
                state.error_from_action = !state.last_was_load;
                state.read_failed |= state.last_was_load;
                state.error = Some(error.trim_start_matches("database error: ").to_string())
            }
        }
    }

    pub(super) fn folder_systems_page(&mut self, ui: &mut egui::Ui) {
        if !self.folder_systems.loaded && self.folder_systems.job.is_none() {
            self.start_folder_action(FolderAction::Load);
        }
        let busy = self.folder_systems.job.is_some();
        let upgrade_ready = self.library_upgrade_ready();
        let mut upgrade = false;
        let mut action = None;
        let mut go_identify = false;
        egui::ScrollArea::vertical().min_scrolled_height(200.0)
            .id_salt("v2_folder_systems")
            .show(ui, |ui| {
                let state = &mut self.folder_systems;
                page_kit::page_header(
                    ui,
                    "Detect Systems",
                    "Tell EmuWiz which system each game folder is for, so its games play without asking.",
                    None,
                );
                if let Some(result) = &state.result {
                    ui.label(result);
                }
                if let Some(why) = &state.wanted_why {
                    ui.colored_label(ui.visuals().warn_fg_color, why);
                }
                if state.lost_ticks > 0 {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        lost_ticks_text(state.lost_ticks),
                    );
                }
                if let Some(error) = state.error.clone() {
                    let shown = super::error_summary::show(
                        ui,
                        "folder_systems_error",
                        &error,
                        upgrade_ready,
                    );
                    upgrade |= shown.upgrade;
                }
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            "Working on your game list… Buttons wait until this finishes. A large library can take a minute or two.",
                        );
                    });
                }
                ui.label(INTRO);
                ui.label(NOT_CHANGED);
                ui.add_space(6.0);
                let offered: Vec<Candidate> = state
                    .candidates
                    .iter()
                    // A question needs something to answer: a card is shown only
                    // when at least one game would change.
                    .filter(|c| !c.already_confirmed && c.games > 0)
                    .cloned()
                    .collect();
                page_kit::section_title(ui, "Folders to confirm");
                if offered.is_empty() && state.loaded && state.unsystemed.folders.is_empty() {
                    // A dead end otherwise: say what it means and what is next.
                    if super::home_blue::front::wizzy_strip(
                        ui,
                        false,
                        NOTHING_TO_CONFIRM,
                        Some("Identify my games"),
                    ) {
                        go_identify = true;
                    }
                }
                let ready = offered.iter().filter(|c| offerable(c)).count();
                // Folders on a drive that is not connected are not offered, so
                // they stay out of the grid: one tidy fold lists them instead of
                // a wall of identical "not reachable" cards.
                let is_away =
                    |c: &Candidate| !c.reachable() && c.games > 0 && c.mixed == 0 && !c.already_confirmed;
                let away: Vec<Candidate> = offered.iter().filter(|c| is_away(c)).cloned().collect();
                let offered: Vec<Candidate> =
                    offered.into_iter().filter(|c| !is_away(c)).collect();
                let away_count = away.len();
                if away_count > 0 {
                    ui.weak(format!(
                        "{away_count} folder{} cannot be reached now (drive not connected, not answering, or the folder moved). {} not offered until {} back.",
                        plural(away_count),
                        if away_count == 1 { "It is" } else { "They are" },
                        if away_count == 1 { "it is" } else { "they are" },
                    ));
                }
                // Bulk: tick the folders wanted (a folder with games that stay as
                // they are can be ticked too), see the totals, then agree.
                if ready > 0 {
                    let (mut games, mut kept, mut replaced, mut folders_ticked) =
                        (0usize, 0usize, 0usize, 0usize);
                    let mut ticked_names: Vec<String> = Vec::new();
                    for c in offered.iter().filter(|c| offerable(c)) {
                        if state.ticked.contains(&(c.folder.clone(), c.platform.clone())) {
                            folders_ticked += 1;
                            games += c.games;
                            kept += c.conflicts + c.left_out;
                            replaced += c.replaced;
                            ticked_names.push(folder_name(&c.folder));
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new(format!("Tick all {ready}")))
                            .clicked()
                        {
                            state.ticked = offered
                                .iter()
                                .filter(|c| offerable(c))
                                .map(|c| (c.folder.clone(), c.platform.clone()))
                                .collect();
                        }
                        if ui
                            .add_enabled(
                                !busy && !state.ticked.is_empty(),
                                egui::Button::new("Clear ticks"),
                            )
                            .clicked()
                        {
                            state.ticked.clear();
                            state.lost_ticks = 0;
                        }
                    });
                    if folders_ticked > 0 {
                        ui.label(bulk_summary(
                            folders_ticked,
                            ticked_names.first().map(String::as_str),
                            games,
                            kept,
                            replaced,
                        ));
                        // Every earlier tick stays visible, by name.
                        if folders_ticked > 1 {
                            ui.weak(ticked_list(&ticked_names));
                        }
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                page_kit::primary_button(
                                    ui,
                                    &match (folders_ticked, ticked_names.first()) {
                                        (1, Some(name)) => {
                                            format!("Confirm \u{201c}{name}\u{201d}")
                                        }
                                        _ => format!(
                                            "Confirm {folders_ticked} ticked folders"
                                        ),
                                    },
                                )
                                .on_hover_text(CONFIRM_HELP)
                                .clicked()
                            })
                            .inner
                        {
                            action = Some(FolderAction::Confirm(
                                offered
                                    .iter()
                                    .filter(|c| {
                                        offerable(c)
                                            && state
                                                .ticked
                                                .contains(&(c.folder.clone(), c.platform.clone()))
                                    })
                                    .map(|c| (c.folder.clone(), c.platform.clone()))
                                    .collect(),
                            ));
                            state.ticked.clear();
                        }
                    } else {
                        ui.weak("Tick the folders you want, see the totals, then confirm them together.");
                    }
                }
                ui.add_space(6.0);
                let review_now = state.review.clone();
                page_kit::card_grid(ui, "detect-candidates", 340.0, offered.len(), |ui, index| {
                    let candidate = &offered[index];
                    let key = (candidate.folder.clone(), candidate.platform.clone());
                    let name = archivefs_core::platform::display_name_for(&candidate.platform);
                    ui.label(
                        egui::RichText::new(told_apart(
                            &candidate.folder,
                            offered.iter().map(|c| c.folder.as_path()),
                        ))
                        .size(page_kit::H3)
                            .strong(),
                    )
                    .on_hover_text(candidate.folder.display().to_string());
                    ui.weak(where_it_is(&candidate.folder, &state.links));
                    ui.label(format!("The folder name suggests {name}"));
                    ui.horizontal_wrapped(|ui| {
                        page_kit::status_chip(
                            ui,
                            &format!(
                            "{} game{}",
                            super::browse_play::thousands(candidate.games),
                            plural(candidate.games)
                        ),
                            Chip::Neutral,
                        );
                        if candidate.mixed > 0 {
                            page_kit::status_chip(ui, "Mixed: not offered", Chip::Problem);
                        } else if candidate.conflicts > 0 || candidate.left_out > 0 {
                            page_kit::status_chip(
                                ui,
                                &format!(
                                    "{} will stay as they are",
                                    candidate.conflicts + candidate.left_out
                                ),
                                Chip::Attention,
                            )
                            .on_hover_text(
                                "These games keep the system they already have (their own content, a catalogue match or your choice for that game) or use a format this system does not. Confirming the folder leaves them alone. Press Review to see why.",
                            );
                        } else if !candidate.reachable() && candidate.games > 0 {
                            page_kit::status_chip(
                                ui,
                                if candidate.reach == folders::Reach::NotAnswering {
                                    "Storage not answering"
                                } else {
                                    "Not reachable now"
                                },
                                Chip::Attention,
                            );
                        } else if offerable(candidate) {
                            page_kit::status_chip(ui, "No conflicts", Chip::Good).on_hover_text(
                                "Every game in this folder can be used by this system, and none of them already has a different system from its own content, a catalogue or your choice.",
                            );
                        } else if candidate.games == 0 && !candidate.already_confirmed {
                            page_kit::status_chip(ui, "Nothing to confirm", Chip::Neutral)
                                .on_hover_text(
                                    "EmuWiz saw this folder because its name suggests a system, but none of its games can be confirmed: they already have a system or use a format this system does not. Press Review for the counts.",
                                );
                        }
                        if state.ticked.contains(&key) {
                            page_kit::status_chip(ui, "Ticked", Chip::Neutral);
                        }
                    });
                    if !candidate.reachable()
                        && let Some(reason) = state.reasons.get(&candidate.folder)
                    {
                        ui.label(reason);
                    }
                    ui.add_space(4.0);
                    if offerable(candidate) {
                        let mut on = state.ticked.contains(&key);
                        if ui
                            .add_enabled(!busy, egui::Checkbox::new(&mut on, "Tick for bulk confirm"))
                            .on_hover_text(candidate_text(candidate))
                            .changed()
                        {
                            if on {
                                state.ticked.insert(key.clone());
                            } else {
                                state.ticked.remove(&key);
                            }
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        if offerable(candidate)
                            && ui
                                .add_enabled_ui(!busy, |ui| {
                                    page_kit::primary_button(ui, "Confirm folder system")
                                        .on_hover_text(CONFIRM_HELP)
                                        .clicked()
                                })
                                .inner
                        {
                            action = Some(FolderAction::Confirm(vec![key.clone()]));
                            state.ticked.remove(&key);
                        }
                        ui.menu_button("Review", |ui| {
                            ui.label(candidate_text(candidate));
                            if ui
                                .add_enabled(!busy, egui::Button::new("Show the games"))
                                .on_hover_text("Lists up to 20 games of each kind and why EmuWiz leaves them alone. Reads only EmuWiz's own records.")
                                .clicked()
                            {
                                action = Some(FolderAction::Review(
                                    candidate.folder.clone(),
                                    candidate.platform.clone(),
                                ));
                            }
                            if let Some((folder, samples)) = &review_now
                                && *folder == candidate.folder
                            {
                                review_samples_ui(ui, samples);
                            }
                        });
                    });
                });
                if !away.is_empty() {
                    egui::CollapsingHeader::new(format!(
                        "{} folder{} waiting for a drive to come back",
                        away.len(),
                        plural(away.len())
                    ))
                    .id_salt("detect-away")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.weak("Nothing here is lost: the games stay listed and these folders are offered again when their drive is connected.");
                        for candidate in &away {
                            let name =
                                archivefs_core::platform::display_name_for(&candidate.platform);
                            ui.label(format!(
                                "{} · {} · {} game{}",
                                folder_name(&candidate.folder),
                                name,
                                candidate.games,
                                plural(candidate.games)
                            ))
                            .on_hover_text(candidate.folder.display().to_string());
                        }
                    });
                }
                ui.add_space(10.0);
                if let Some(next) = unsystemed_section(ui, state, busy) {
                    action = Some(next);
                }
                page_kit::section_title(ui, "Folders you confirmed and folders recognised by their name");
                if state.rules.is_empty() {
                    ui.label(no_confirmed_folder(state));
                }
                let rules = state.rules.clone();
                page_kit::card_grid(ui, "detect-confirmed", 340.0, rules.len(), |ui, index| {
                    let (rule, rule_state) = &rules[index];
                    ui.label(
                        egui::RichText::new(folder_name(&rule.folder))
                            .size(page_kit::H3)
                            .strong(),
                    )
                    .on_hover_text(rule.folder.display().to_string());
                    ui.weak(where_it_is(&rule.folder, &state.links));
                    ui.label(archivefs_core::platform::display_name_for(&rule.platform));
                    if rule.by_name {
                        ui.label("From the folder's name. You did not confirm this.");
                    }
                    let tone = if *rule_state == RuleState::Active {
                        Chip::Good
                    } else {
                        Chip::Attention
                    };
                    page_kit::status_chip(ui, state_text(*rule_state), tone);
                    if let Some(why) = not_in_use_text(
                        *rule_state,
                        archivefs_core::platform::display_name_for(&rule.platform),
                        rule.by_name,
                    ) {
                        ui.label(why);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(if rule.by_name { "Remove" } else { "Undo" }),
                            )
                            .on_hover_text(if rule.by_name {
                                "Removes this folder's system. Each game gets back the system EmuWiz had before; a system you chose for one game stays."
                            } else {
                                "Removes this confirmation. Each game gets back the system EmuWiz had before; a system you chose for one game stays."
                            })
                            .clicked()
                        {
                            action = Some(FolderAction::Undo(vec![rule.folder.clone()]));
                        }
                        if !matches!(rule_state, RuleState::Active | RuleState::Away)
                            && ui
                                .add_enabled(!busy, egui::Button::new("Confirm again here"))
                                .clicked()
                        {
                            action = Some(FolderAction::Confirm(vec![(
                                rule.folder.clone(),
                                rule.platform.clone(),
                            )]));
                        }
                    });
                });
                ui.add_space(8.0);
                page_kit::advanced_section(ui, "detect-explained", |ui| {
                    ui.label("Confirm once that a folder holds games for one system. Its games, and games added to it later, then play without asking. A file whose own content or a catalogue shows another system still asks. These folders' systems were taken from their names or from a game folder's saved system; the counts show what confirming would do.");
                });
            });
        if go_identify {
            self.go(Route::Section(super::routes::Section::Check));
        }
        if upgrade {
            self.begin_library_upgrade();
        }
        if let Some(action) = action {
            self.start_folder_action(action);
        }
    }
}

/// What confirming the ticked folders together would do, before the person
/// agrees: games confirmed and games left as they are, in total.
pub(super) fn bulk_summary(
    folders: usize,
    only: Option<&str>,
    games: usize,
    kept: usize,
    replaced: usize,
) -> String {
    // One folder is named, never just "1 folder".
    let ticked = match (folders, only) {
        (1, Some(name)) => format!("Folder \u{201c}{name}\u{201d} ticked"),
        _ => format!("{folders} folder{} ticked", plural(folders)),
    };
    let mut text = format!(
        "{ticked}: {games} game{} will be confirmed as your choice (not a catalogue match).",
        plural(games)
    );
    if replaced > 0 {
        text.push_str(&format!(
            " {replaced} of them only had a system guessed from their folder or file name; that changes.",
        ));
    }
    if kept > 0 {
        text.push_str(&format!(
            " {kept} game{} stay as they are: their own content, a catalogue match or your choice for that game wins, or the system does not use that format.",
            plural(kept)
        ));
    } else {
        text.push_str(" No game stays out.");
    }
    text
}

/// Why "Yes, they are all …" could not tick the folder, in plain words.
pub(super) fn why_not_ticked(
    folder: &Path,
    found: Option<&Candidate>,
    unreachable_reason: Option<&str>,
) -> String {
    let name = folder_name(folder);
    let why = match found {
        None => "EmuWiz has no games of this system to confirm there. Pick the folder's system from its Launch page, or confirm one game.".to_owned(),
        Some(c) if c.already_confirmed => {
            "It is already confirmed, so there is nothing to tick. Undo it below to change it.".to_owned()
        }
        Some(c) if c.mixed > 0 => format!(
            "{} file{} in it look like another system's, so it is not offered as a whole.",
            c.mixed,
            plural(c.mixed)
        ),
        Some(c) if !c.reachable() => format!(
            "It cannot be reached now ({}).",
            unreachable_reason.unwrap_or("drive not connected, not answering, or the folder moved")
        ),
        Some(_) => "None of its games can be confirmed: they already have a system from their own content, or use a format this system does not use.".to_owned(),
    };
    format!("\u{201c}{name}\u{201d} was not ticked. {why}")
}

/// Ticks that vanished because their folder is not offered any more.
pub(super) fn lost_ticks_text(lost: usize) -> String {
    format!(
        "{lost} ticked folder{} {} no longer offered (confirmed meanwhile, or its drive stopped answering), so {} unticked. Nothing was changed.",
        plural(lost),
        if lost == 1 { "is" } else { "are" },
        if lost == 1 { "it was" } else { "they were" },
    )
}

/// The ticked folders by name, as many as fit.
pub(super) fn ticked_list(names: &[String]) -> String {
    const SHOWN: usize = 6;
    let mut sorted: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let more = sorted.len().saturating_sub(SHOWN);
    let mut text = format!("Ticked: {}", sorted[..sorted.len().min(SHOWN)].join(", "));
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

/// The folder's name, with its parent folder beside it when another folder
/// shown has the same name (two roots both holding a `vc-4000`).
fn told_apart<'a>(folder: &Path, shown: impl Iterator<Item = &'a Path>) -> String {
    let name = folder_name(folder);
    let same = shown
        .filter(|other| other.file_name() == folder.file_name())
        .count();
    match folder.parent().and_then(Path::file_name) {
        Some(parent) if same > 1 => format!("{name} (in {})", parent.to_string_lossy()),
        _ => name,
    }
}

/// Where a folder is, and for a link the place its games really are: two
/// folders of one system are told apart by this.
fn where_it_is(folder: &Path, links: &std::collections::HashMap<PathBuf, PathBuf>) -> String {
    match links.get(folder) {
        Some(to) => format!("{} (a link to {})", folder.display(), to.display()),
        None => folder.display().to_string(),
    }
}

/// The folder's own name for a card title; [`where_it_is`] stands below it.
fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string())
}

/// What confirming this folder would do, in one line.
pub(super) fn candidate_text(candidate: &Candidate) -> String {
    let mut parts = vec![format!(
        "{} game{} will be confirmed",
        super::browse_play::thousands(candidate.games),
        plural(candidate.games)
    )];
    if candidate.left_out > 0 {
        parts.push(format!(
            "{} left out (format not used by this system)",
            candidate.left_out
        ));
    }
    if candidate.conflicts > 0 {
        parts.push(format!(
            "{} keep another system (their own content, a catalogue or your choice)",
            candidate.conflicts
        ));
    }
    if candidate.replaced > 0 {
        parts.push(format!(
            "{} only had a system guessed from their path; that changes",
            candidate.replaced
        ));
    }
    if candidate.mixed > 0 {
        parts.push(format!(
            "not offered: {} file{} here look like another system's",
            candidate.mixed,
            plural(candidate.mixed)
        ));
    }
    parts.join(" · ")
}

/// The games a folder's confirmation leaves alone, each with its reason.
fn review_samples_ui(ui: &mut egui::Ui, samples: &folders::ReviewSamples) {
    for (title, list) in [
        ("Keep the system they already have", &samples.conflicts),
        ("Left out: not this system's format", &samples.left_out),
        ("Look like another system's files", &samples.mixed),
    ] {
        if list.is_empty() {
            continue;
        }
        ui.strong(title);
        for game in list {
            let name = game
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| game.path.display().to_string());
            let instead = game
                .other_platform
                .as_deref()
                .map(|p| format!(" ({})", archivefs_core::platform::display_name_for(p)))
                .unwrap_or_default();
            ui.label(format!("{name}{instead}: {}", game.evidence.plain()));
        }
    }
}

/// Folders listed at once; the rest are counted. Postponed folders do not
/// use up places.
const SHOWN_FOLDERS: usize = 60;
/// Choices listed at once.
const SHOWN_CHOICES: usize = 30;

/// The systems the person chose for games, one line per moment they were
/// chosen, each with an Undo that stays until it is used (read from the
/// library, so it is there after a restart too).
fn choices_section(ui: &mut egui::Ui, state: &mut State, busy: bool) -> Option<FolderAction> {
    if state.choices.is_empty() {
        return None;
    }
    let mut action = None;
    let mut want_all = false;
    page_kit::section_title(ui, "Systems you chose for games");
    ui.label("These are your own choices, not identification. Undo takes back only the games chosen together at that time; your game files are never changed.");
    ui.weak("A choice made here is kept in the library: it is lost if the library is rebuilt, or if a file is renamed or moved outside EmuWiz.");
    let shown = if state.show_all_choices {
        state.choices.len()
    } else {
        SHOWN_CHOICES
    };
    for batch in state.choices.iter().take(shown) {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} game{} in {} set to {} ({}).",
                super::browse_play::thousands(batch.archive_ids.len()),
                plural(batch.archive_ids.len()),
                folder_name(&batch.folder),
                archivefs_core::platform::display_name_for(&batch.platform),
                friendly_chosen_time(&batch.assigned_at)
            ))
            .on_hover_text(batch.folder.display().to_string());
            if ui.add_enabled(!busy, egui::Button::new("Undo")).clicked() {
                action = Some(FolderAction::UndoChoice(
                    batch.archive_ids.clone(),
                    batch.assigned_at.clone(),
                ));
            }
        });
    }
    if state.choices.len() > shown {
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!(
                "and {} older choice{}",
                state.choices.len() - shown,
                plural(state.choices.len() - shown)
            ));
            if ui.small_button("Show all").clicked() {
                want_all = true;
            }
        });
    }
    if want_all {
        state.show_all_choices = true;
    }
    ui.add_space(8.0);
    action
}

/// `2026-12-22T04:57:07Z` as `2026-12-22 04:57 UTC`.
pub(super) fn friendly_chosen_time(saved: &str) -> String {
    match saved.split_once('T') {
        Some((date, time)) if time.len() >= 5 => format!("{date} {} UTC", &time[..5]),
        _ => saved.to_string(),
    }
}

/// Games that have no system yet: each folder asks "Which system is this?".
/// Nothing is applied until the person presses the button for it; "Not now"
/// only hides the folder until the page is opened again.
fn unsystemed_section(ui: &mut egui::Ui, state: &mut State, busy: bool) -> Option<FolderAction> {
    let mut action = choices_section(ui, state, busy);
    if state.names_undoable > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} game{} took the system their folder name gives since the last Undo.",
                super::browse_play::thousands(state.names_undoable),
                plural(state.names_undoable)
            ));
            if ui
                .add_enabled(!busy, egui::Button::new("Undo"))
                .on_hover_text("Puts all of those games back as they were, and takes back the folders EmuWiz set from their names. A folder or game you set yourself stays. Nothing is renamed or moved.")
                .clicked()
            {
                action = Some(FolderAction::UndoFolderNames);
            }
        });
    }
    let State {
        first,
        show_first,
        loaded,
        unsystemed,
        picked,
        postponed,
        effects,
        effects_asked,
        effect_failed,
        ..
    } = state;
    let mut visible: Vec<&UnsystemedFolder> = unsystemed
        .folders
        .iter()
        .filter(|folder| !postponed.contains(&folder.folder))
        .collect();
    // Keeps the order of the others.
    visible.sort_by_key(|folder| Some(&folder.folder) != first.as_ref());
    let postponed_count = unsystemed.folders.len() - visible.len();
    if visible.is_empty() && postponed_count == 0 {
        return action;
    }
    let hidden_by_limit = visible.len().saturating_sub(SHOWN_FOLDERS);
    let visible = &visible[..visible.len().min(SHOWN_FOLDERS)];
    if *loaded && std::mem::take(show_first) {
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }
    page_kit::section_title(ui, "Games with no system, or only a guess");
    ui.label(UNSYSTEMED_INTRO);
    if postponed_count > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!(
                "{postponed_count} folder{} postponed.",
                plural(postponed_count)
            ));
            if ui.small_button("Show again").clicked() {
                postponed.clear();
            }
        });
    }
    let mut postpone: Option<PathBuf> = None;
    page_kit::card_grid(
        ui,
        "detect-unsystemed",
        420.0,
        visible.len(),
        |ui, index| {
            let folder = visible[index];
            ui.label(
                egui::RichText::new(told_apart(
                    &folder.folder,
                    visible.iter().map(|f| f.folder.as_path()),
                ))
                .size(page_kit::H3)
                .strong(),
            )
            .on_hover_text(folder.folder.display().to_string());
            ui.add(egui::Label::new(folder.folder.display().to_string()).wrap());
            ui.label(unsystemed_summary(folder));
            ui.label(examples_text(folder));
            for line in likely_systems(folder) {
                ui.label(line);
            }
            let named: &[&'static str] = match &folder.disks_say {
                Some(says) => {
                    ui.label(disks_say_text(says));
                    &says.systems
                }
                None => &[],
            };
            if folder
                .reach
                .is_some_and(|reach| reach != folders::Reach::Reachable)
            {
                page_kit::status_chip(ui, "Not reachable now", Chip::Attention);
            }
            if folder.mixed() {
                ui.label(MIXED_TEXT);
                for kind in &folder.kinds {
                    let key = (folder.folder.clone(), kind.extension.clone());
                    let label = kind_label(kind.extension.as_deref(), kind.games);
                    ui.horizontal_wrapped(|ui| {
                    ui.label(&label);
                    system_list(ui, &key, &kind.systems, None, named, picked);
                    let chosen = picked.get(&key).cloned();
                    if ui
                        .add_enabled(
                            !busy && chosen.is_some() && folder.reach.is_none_or(|reach| reach == folders::Reach::Reachable),
                            egui::Button::new("Set for these games"),
                        )
                        .on_hover_text("Your choice for these games only. Nothing else in the folder changes.")
                        .clicked()
                        && let Some(system) = chosen
                    {
                        action = Some(FolderAction::ChooseKind(kind.paths.clone(), system));
                    }
                });
                }
            } else {
                if let Some(says) = &folder.format_says {
                    let name = archivefs_core::platform::display_name_for(says.system);
                    ui.label(egui::RichText::new(format!("Recommended: {name}")).strong());
                    ui.label(format_says_text(says, name));
                    if ui
                        .add_enabled(
                            !busy
                                && folder
                                    .reach
                                    .is_none_or(|reach| reach == folders::Reach::Reachable),
                            egui::Button::new(format!("Use {name} for this folder")),
                        )
                        .on_hover_text(CONFIRM_HELP)
                        .clicked()
                    {
                        action = Some(FolderAction::Confirm(vec![(
                            folder.folder.clone(),
                            says.system.to_string(),
                        )]));
                    }
                    ui.label("Or choose another system:");
                }
                let key = (folder.folder.clone(), None);
                ui.horizontal_wrapped(|ui| {
                    system_list(
                        ui,
                        &key,
                        &folder.together,
                        folder.suggested.as_deref(),
                        named,
                        picked,
                    );
                });
                let chosen = picked.get(&key).cloned();
                let mut ready = false;
                if let Some(system) = &chosen {
                    let effect_key = (folder.folder.clone(), system.clone());
                    match effects.get(&effect_key) {
                        Some(effect) => {
                            ui.label(effect_text(effect));
                            ready = true;
                        }
                        None if *effect_failed => {
                            ui.weak("This could not be counted just now.");
                            if ui.small_button("Count again").clicked() {
                                effects_asked.remove(&effect_key);
                                *effect_failed = false;
                            }
                        }
                        None => {
                            ui.weak("Counting what this would change…");
                            if !busy && effects_asked.insert(effect_key.clone()) {
                                action = Some(FolderAction::Effect(effect_key.0, effect_key.1));
                            }
                        }
                    }
                }
                if ui
                    .add_enabled(
                        !busy
                            && ready
                            && folder
                                .reach
                                .is_none_or(|reach| reach == folders::Reach::Reachable),
                        egui::Button::new("Confirm this folder"),
                    )
                    .on_hover_text(CONFIRM_HELP)
                    .clicked()
                    && let Some(system) = chosen
                {
                    action = Some(FolderAction::Confirm(vec![(folder.folder.clone(), system)]));
                }
            }
            if ui.button("Not now").clicked() {
                postpone = Some(folder.folder.clone());
            }
        },
    );
    if let Some(folder) = postpone {
        postponed.insert(folder);
    }
    if hidden_by_limit > 0 {
        ui.weak(format!(
            "{hidden_by_limit} more folder{} are not listed here. Sort these first; the list refreshes.",
            plural(hidden_by_limit)
        ));
    }
    ui.add_space(8.0);
    action
}

/// What pressing "Confirm this folder" would change, in plain words.
fn effect_text(effect: &ConfirmEffect) -> String {
    let old = match effect.old_records {
        0 => String::new(),
        1 => {
            " 1 old record from a game folder you removed gets it too; it is not counted as a game."
                .to_string()
        }
        n => format!(
            " {n} old records from a game folder you removed get it too; they are not counted as games."
        ),
    };
    if effect.changed() == 0 {
        return if old.is_empty() {
            "This would change no games.".to_string()
        } else {
            format!("This sets the system for no games.{old}")
        };
    }
    let mut text = format!(
        "This sets the system for {} game{}: {} here and {} in folders below it.",
        effect.changed(),
        plural(effect.changed()),
        effect.here,
        effect.in_subfolders
    );
    if effect.guessed > 0 {
        text.push_str(&format!(
            " {} of them now have a guessed system, which this replaces.",
            effect.guessed
        ));
    }
    if effect.kept > 0 {
        text.push_str(&format!(
            " {} stay as they are (identified another way, or chosen by you).",
            effect.kept
        ));
    }
    text + &old
}

const UNSYSTEMED_INTRO: &str = "EmuWiz could not tell which system these games are for from where they are kept. Tell it once and EmuWiz uses that system for them. Nothing changes until you press a button, and what you choose can be undone afterwards.";

const MIXED_TEXT: &str = "This folder holds several kinds of games that no single system shares, so choose for each kind.";

/// What is in the folder, in a sentence.
/// What the disks themselves name, and why EmuWiz still asks.
fn disks_say_text(says: &archivefs_core::disk_system_names::FolderSays) -> String {
    let names: Vec<&str> = says
        .systems
        .iter()
        .map(|id| archivefs_core::platform::display_name_for(id))
        .collect();
    let of = if says.said == says.read {
        String::new()
    } else {
        format!(" of the {} looked at", says.read)
    };
    let say = if says.said == 1 {
        format!("1 disk{of} says it is for")
    } else {
        format!("{} disks{of} say they are for", says.said)
    };
    match names.as_slice() {
        [one] => format!("{say} {one}. Choose it below if that is right."),
        [first @ .., last] => format!(
            "{say} {} or {last}. A disk cannot say which of these is right, so EmuWiz asks you.",
            first.join(", ")
        ),
        [] => String::new(),
    }
}

/// Why a system is recommended from the files' format, and what was checked.
fn format_says_text(says: &unsystemed_folders::FormatSays, name: &str) -> String {
    let formats = says.formats.join(" and ");
    let (files, are) = match says.games {
        1 => ("1 file".to_string(), "is"),
        n => (format!("{} files", super::browse_play::thousands(n)), "are"),
    };
    let what = match says.formats.len() {
        1 => "a format",
        _ => "formats",
    };
    let checked = match says.checked {
        0 => "This goes by the file ending; the contents were not checked.".to_string(),
        1 => "1 file was opened and its contents begin the way that format does.".to_string(),
        n => format!("{n} files were opened and their contents begin the way that format does."),
    };
    let (within, covers) = match says.folders {
        0 | 1 => (String::new(), ""),
        n => (
            format!(" in {} folders", super::browse_play::thousands(n)),
            " One answer covers all of these folders, and game folders added here later.",
        ),
    };
    format!("{files}{within} {are} {formats}, {what} only {name} uses.{covers} {checked}")
}

fn unsystemed_summary(folder: &UnsystemedFolder) -> String {
    let kinds: Vec<String> = folder
        .kinds
        .iter()
        .map(|kind| kind_label(kind.extension.as_deref(), kind.games))
        .collect();
    let have = |n: usize| if n == 1 { "has" } else { "have" };
    const GUESS: &str = "only a guess from their folder or file name";
    const ONE_GUESS: &str = "only a guess from its folder or file name";
    let guessed = folder.guessed;
    let guess = if guessed == 1 { ONE_GUESS } else { GUESS };
    // The first number is the one Home and Identify Games count.
    let none = folder.games.saturating_sub(guessed);
    let mut text = if none == 0 {
        format!(
            "{guessed} game{} {} {guess}.",
            plural(guessed),
            have(guessed)
        )
    } else {
        format!("{none} game{} {} no system yet.", plural(none), have(none))
    };
    if none > 0 && guessed > 0 {
        text.push_str(&format!(" {guessed} more {} {guess}.", have(guessed)));
    }
    format!("{text} Kinds of file: {}.", kinds.join(", "))
}

/// File names shown for a folder, and the systems named for it.
const EXAMPLES: usize = 5;
const SYSTEMS_NAMED: usize = 4;

/// Up to five of the file names, taking from each kind in turn so that a
/// mixed folder shows each of them.
fn examples_text(folder: &UnsystemedFolder) -> String {
    let longest = folder
        .kinds
        .iter()
        .map(|k| k.paths.len())
        .max()
        .unwrap_or(0);
    let names: Vec<String> = (0..longest)
        .flat_map(|at| folder.kinds.iter().filter_map(move |k| k.paths.get(at)))
        .filter_map(|path| path.file_name())
        .take(EXAMPLES)
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let all: usize = folder.kinds.iter().map(|k| k.paths.len()).sum();
    let more = all.saturating_sub(names.len());
    let mut text = format!("For example: {}", names.join(", "));
    if more > 0 {
        text.push_str(&format!(" (and {more} more)"));
    }
    text
}

/// What is already known about which system it is, strongest first, each with
/// its reason. Nothing is read: this is what the page's own look found. A
/// shared kind of file alone never ranks one system above another.
fn likely_systems(folder: &UnsystemedFolder) -> Vec<String> {
    let name = |id: &str| archivefs_core::platform::display_name_for(id).to_string();
    let mut lines = Vec::new();
    let mut named: Vec<&str> = Vec::new();
    if let Some(says) = &folder.disks_say {
        for id in &says.systems {
            named.push(id);
            lines.push(format!(
                "{}: named by {} of the {} disks looked at.",
                name(id),
                says.said,
                says.read
            ));
        }
    }
    if let Some(id) = folder.suggested.as_deref()
        && !named.contains(&id)
    {
        lines.push(format!(
            "{}: the folder or file names point to it (a guess).",
            name(id)
        ));
    }
    for kind in &folder.kinds {
        let what = match &kind.extension {
            Some(extension) => format!("{extension} files"),
            None => "games inside archives".to_string(),
        };
        lines.push(match (&kind.extension, kind.systems.as_slice()) {
            (None, _) => format!("Cannot tell from {what}: any system may be inside."),
            (_, []) => format!("Cannot tell from {what}: no system is known to use them."),
            (_, [only]) => format!("{what} are used by {} only.", name(only)),
            (_, several) => {
                let some: Vec<String> = several
                    .iter()
                    .take(SYSTEMS_NAMED)
                    .map(|id| name(id))
                    .collect();
                let rest = several.len().saturating_sub(some.len());
                let rest = if rest > 0 {
                    format!(" and {rest} more")
                } else {
                    String::new()
                };
                format!(
                    "Cannot tell from {what} alone: used by {}{rest}.",
                    some.join(", ")
                )
            }
        });
    }
    lines
}

fn kind_label(extension: Option<&str>, games: usize) -> String {
    match extension {
        Some(extension) => format!("{games} {extension}"),
        None => format!("{games} inside archives"),
    }
}

/// The "Which system is this?" list: systems that use the files, the
/// suggested one first.
fn system_list(
    ui: &mut egui::Ui,
    key: &(PathBuf, Option<String>),
    systems: &[&'static str],
    suggested: Option<&str>,
    named: &[&'static str],
    picked: &mut std::collections::HashMap<(PathBuf, Option<String>), String>,
) {
    let current = picked.get(key).cloned();
    let shown = match &current {
        Some(id) => archivefs_core::platform::display_name_for(id).to_string(),
        None => "Which system is this?".to_string(),
    };
    egui::ComboBox::from_id_salt(("unsystemed", &key.0, &key.1))
        .selected_text(shown)
        .show_ui(ui, |ui| {
            // What the disks themselves name comes before the rest.
            let mut ordered: Vec<&str> = systems.to_vec();
            ordered.sort_by_key(|id| !named.contains(id));
            if let Some(first) = suggested.filter(|first| ordered.contains(first)) {
                ordered.retain(|id| *id != first);
                ordered.insert(0, first);
            }
            for id in ordered {
                let name = archivefs_core::platform::display_name_for(id).to_string();
                if ui
                    .selectable_label(current.as_deref() == Some(id), name)
                    .clicked()
                {
                    picked.insert(key.clone(), id.to_string());
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_folders_of_one_system_say_where_each_is() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("elsewhere")).unwrap();
        let link = root.path().join("ps3");
        std::os::unix::fs::symlink(root.path().join("elsewhere"), &link).unwrap();
        let links =
            std::collections::HashMap::from([(link.clone(), folders::link_target(&link).unwrap())]);
        let words = where_it_is(&link, &links);
        assert!(words.contains("/ps3 (a link to ") && words.contains("/elsewhere)"));
        assert_eq!(where_it_is(Path::new("/games/PS3"), &links), "/games/PS3");
    }

    #[test]
    fn reading_systems_before_any_scan_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        let found = run(&database, &FolderAction::Load).expect("a never-scanned profile is normal");
        assert!(found.candidates.is_empty() && found.rules.is_empty());
        // Nothing was created by looking.
        assert!(!database.exists());
    }

    #[test]
    fn a_library_that_may_have_existed_keeps_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        std::fs::write(dir.path().join("library.sqlite3-wal"), b"x").unwrap();
        let error = run(&database, &FolderAction::Load).expect_err("must warn");
        assert!(error.contains("does not exist"), "{error}");
    }

    /// A library with two disks in one folder and no system for either.
    fn library_with_disks() -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("games");
        std::fs::create_dir_all(root.join("Disks")).unwrap();
        let database = dir.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let mut paths = Vec::new();
        for name in ["Disk Dash.d64", "Amiga Ants.adf"] {
            let path = root.join("Disks").join(name);
            std::fs::write(&path, name.as_bytes()).unwrap();
            let archive = archivefs_core::Archive::from_path_in_root(&path, &root).unwrap();
            db.upsert_archive(folder, &root, &archive).unwrap();
            paths.push(path);
        }
        (dir, database, paths)
    }

    #[test]
    fn a_folder_with_no_system_is_asked_about_and_one_kind_can_be_set_and_taken_back() {
        let (_dir, database, paths) = library_with_disks();
        let found = run(&database, &FolderAction::Load).unwrap();
        assert_eq!(
            found.unsystemed.folders.len(),
            1,
            "the Disks folder gets a row"
        );
        let row = &found.unsystemed.folders[0];
        assert_eq!(row.games, 2);
        assert!(row.mixed(), "a .d64 and an .adf share no single system");
        let d64 = row
            .kinds
            .iter()
            .find(|kind| kind.extension.as_deref() == Some(".d64"))
            .unwrap();
        let system = d64.systems[0].to_string();

        // Choosing for one kind sets only those games.
        let chosen = FolderAction::ChooseKind(d64.paths.clone(), system);
        let done = run(&database, &chosen).unwrap();
        assert!(done.note.unwrap().contains("1 game set to"));
        assert_eq!(
            done.unsystemed.folders[0].games, 1,
            "only the .adf still waits"
        );
        assert_eq!(done.choices.len(), 1, "the choice is listed, so Undo stays");
        assert_eq!(done.choices[0].archive_ids.len(), 1);

        // Undo puts it back, and nothing was written to a game file.
        let batch = &done.choices[0];
        let undo = FolderAction::UndoChoice(batch.archive_ids.clone(), batch.assigned_at.clone());
        let undone = run(&database, &undo).unwrap();
        assert_eq!(undone.unsystemed.folders[0].games, 2);
        assert!(undone.choices.is_empty());
        for path in paths {
            assert!(path.exists());
        }
    }

    #[test]
    fn the_effect_names_an_old_record_and_never_counts_it_as_a_game() {
        let mut effect = ConfirmEffect {
            here: 2,
            ..Default::default()
        };
        assert_eq!(
            effect_text(&effect),
            "This sets the system for 2 games: 2 here and 0 in folders below it."
        );
        effect.old_records = 1;
        assert_eq!(
            effect_text(&effect),
            "This sets the system for 2 games: 2 here and 0 in folders below it. 1 old record from a game folder you removed gets it too; it is not counted as a game."
        );
    }

    #[test]
    fn a_folder_of_disks_for_two_systems_says_which_and_why_it_asks() {
        let says = |systems: &[&'static str], read, said| {
            disks_say_text(&archivefs_core::disk_system_names::FolderSays {
                systems: systems.to_vec(),
                read,
                said,
            })
        };
        assert_eq!(
            says(&["Amiga", "AtariST"], 5, 5),
            "5 disks say they are for Commodore Amiga or Atari ST. A disk cannot say which of these is right, so EmuWiz asks you."
        );
        assert_eq!(
            says(&["MSX", "MSX2", "MSX turboR"], 2, 1),
            "1 disk of the 2 looked at says it is for MSX, MSX2 or MSX turbo R. A disk cannot say which of these is right, so EmuWiz asks you."
        );
    }

    #[test]
    fn the_first_number_is_only_the_games_without_any_system() {
        let folder = |games, guessed| UnsystemedFolder {
            folder: "/home/user/games/Disks".into(),
            games,
            guessed,
            kinds: vec![unsystemed_folders::Kind {
                extension: Some(".d64".into()),
                games,
                paths: Vec::new(),
                systems: Vec::new(),
            }],
            together: Vec::new(),
            suggested: None,
            disks_say: None,
            format_says: None,
            reach: None,
        };
        let says = |games, guessed| unsystemed_summary(&folder(games, guessed));
        assert_eq!(
            says(30, 20),
            "10 games have no system yet. 20 more have only a guess from their folder or file name. Kinds of file: 30 .d64."
        );
        assert_eq!(
            says(20, 20),
            "20 games have only a guess from their folder or file name. Kinds of file: 20 .d64."
        );
        assert_eq!(
            says(1, 0),
            "1 game has no system yet. Kinds of file: 1 .d64."
        );
        assert_eq!(
            says(2, 1),
            "1 game has no system yet. 1 more has only a guess from its folder or file name. Kinds of file: 2 .d64."
        );
    }

    /// A folder set from its name was never confirmed by the person, so taking
    /// it back does not speak of a confirmation.
    #[test]
    fn taking_back_a_folder_says_whether_it_was_a_confirmation() {
        for by_name in [true, false] {
            let (dir, database, paths) = library_with_disks();
            let store = folders::store_path(&database);
            let folder = paths[0].parent().unwrap().to_path_buf();
            let chosen = vec![(folder, "Commodore 64".to_string())];
            let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
            if by_name {
                folders::confirm_by_name(&mut db, &store, &chosen).unwrap();
            } else {
                folders::confirm(&mut db, &store, &chosen).unwrap();
            }
            drop(db);
            let undo = FolderAction::Undo(vec![chosen[0].0.clone()]);
            let note = run(&database, &undo).unwrap().note.unwrap();
            let expected = if by_name {
                "Folder's system removed."
            } else {
                "Confirmation removed."
            };
            assert!(note.starts_with(expected), "{note}");
            drop(dir);
        }
    }

    fn folder_of(kinds: &[(Option<&str>, &[&str], &[&'static str])]) -> UnsystemedFolder {
        UnsystemedFolder {
            folder: "/home/user/games/box".into(),
            games: 0,
            guessed: 0,
            kinds: kinds
                .iter()
                .map(|(extension, files, systems)| unsystemed_folders::Kind {
                    extension: extension.map(str::to_string),
                    games: files.len(),
                    paths: files
                        .iter()
                        .map(|f| Path::new("/home/user/games/box").join(f))
                        .collect(),
                    systems: systems.to_vec(),
                })
                .collect(),
            together: Vec::new(),
            suggested: None,
            disks_say: None,
            format_says: None,
            reach: None,
        }
    }

    #[test]
    fn the_question_shows_examples_and_says_when_it_cannot_tell() {
        let folder = folder_of(&[
            (
                Some(".bin"),
                &["a.bin", "b.bin", "c.bin", "d.bin", "e.bin", "f.bin"],
                &["psx", "megadrive", "atari2600", "saturn", "segacd"],
            ),
            (Some(".xyz"), &["z.xyz"], &[]),
        ]);
        assert_eq!(
            examples_text(&folder),
            "For example: a.bin, z.xyz, b.bin, c.bin, d.bin (and 2 more)"
        );
        let lines = likely_systems(&folder);
        assert!(lines[0].starts_with("Cannot tell from .bin files alone"));
        assert!(lines[0].ends_with("and 1 more."), "{}", lines[0]);
        assert_eq!(
            lines[1],
            "Cannot tell from .xyz files: no system is known to use them."
        );
    }

    /// The owner's case: one press takes the recommended system, and the
    /// reason stands beside it. Nothing happens without the press.
    #[test]
    fn a_folder_of_one_system_files_says_why_and_takes_one_press() {
        use crate::gui_v2::tests::{text, text_bounds};
        let folder = UnsystemedFolder {
            games: 2,
            together: vec!["Wii"],
            format_says: Some(unsystemed_folders::FormatSays {
                system: "Wii",
                formats: vec![".wbfs".into()],
                games: 2,
                folders: 2,
                checked: 2,
            }),
            ..folder_of(&[(Some(".wbfs"), &["a.wbfs", "b.wbfs"], &["Wii"])])
        };
        let path = folder.folder.clone();
        let mut state = State {
            loaded: true,
            unsystemed: Unsystemed {
                folders: vec![folder],
                total_games: 2,
            },
            ..State::default()
        };
        let context = egui::Context::default();
        let mut draw = |events: Vec<egui::Event>| {
            let mut action = None;
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 800.0),
                    )),
                    events,
                    ..Default::default()
                },
                |context| {
                    #[allow(deprecated)]
                    egui::CentralPanel::default().show(context, |ui| {
                        action = unsystemed_section(ui, &mut state, false).or(action.take());
                    });
                },
            );
            (output, action)
        };
        draw(Vec::new());
        let (output, action) = draw(Vec::new());
        assert!(action.is_none(), "nothing without a press");
        let shown = text(&output).join("\n");
        assert!(shown.contains("Recommended: Nintendo Wii"), "{shown}");
        assert!(
            shown.contains(
                "2 files in 2 folders are .wbfs, a format only Nintendo Wii uses. One answer covers all of these folders, and game folders added here later."
            ),
            "{shown}"
        );
        let pos = text_bounds(&output, "Use Nintendo Wii for this folder")[0].center();
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(pos), press(true)]);
        let (_, action) = draw(vec![press(false)]);
        match action {
            Some(FolderAction::Confirm(chosen)) => {
                assert_eq!(chosen, vec![(path, "Wii".to_string())]);
            }
            _ => panic!("one press confirms the folder"),
        }
    }

    fn candidate(games: usize, left_out: usize, conflicts: usize, mixed: usize) -> Candidate {
        Candidate {
            folder: PathBuf::from("/games/C64"),
            platform: "Commodore 64".into(),
            games,
            left_out,
            conflicts,
            mixed,
            own_folder: 0,
            replaced: 0,
            already_confirmed: false,
            reach: folders::Reach::Reachable,
        }
    }

    #[test]
    fn a_mixed_or_empty_folder_is_never_offered_and_the_preview_says_why() {
        assert!(offerable(&candidate(3, 1, 1, 0)));
        assert!(!offerable(&candidate(3, 0, 0, 1)));
        assert!(!offerable(&candidate(0, 2, 0, 0)));
        let text = candidate_text(&candidate(3, 1, 2, 1));
        assert!(text.starts_with("3 games"), "{text}");
        assert!(text.contains("1 left out"), "{text}");
        assert!(text.contains("2 keep another system"), "{text}");
        assert!(text.contains("not offered"), "{text}");
    }

    #[test]
    fn a_folder_that_cannot_be_reached_is_not_offered() {
        let mut away = candidate(3, 0, 0, 0);
        away.reach = folders::Reach::NotAnswering;
        assert!(!offerable(&away));
        assert!(offerable(&candidate(3, 0, 0, 0)));
    }

    #[test]
    fn no_confirmed_folder_is_only_said_when_the_read_has_answered() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.router.current = Route::FolderSystems;
        let shown = |app: &mut App| {
            let output = context.run(egui::RawInput::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| app.folder_systems_page(ui));
            });
            let text = crate::gui_v2::tests::text(&output).join("\n");
            [
                "Looking at your folders…",
                "None yet.",
                "could not be read.",
            ]
            .map(|words| text.contains(words))
        };
        let empty = || {
            let nowhere = tempfile::tempdir().unwrap();
            run(&nowhere.path().join("library.sqlite3"), &FolderAction::Load)
        };
        app.start_folder_action(FolderAction::Load);
        assert_eq!(shown(&mut app), [true, false, false], "still reading");
        app.finish_folder_systems(Err("the disk is busy".into()));
        assert_eq!(shown(&mut app), [false, false, true], "the read failed");
        app.start_folder_action(FolderAction::Load);
        app.finish_folder_systems(empty());
        assert_eq!(shown(&mut app), [false, true, false], "the answer is none");
        // Something the person asked for failed: the answer stays.
        app.start_folder_action(FolderAction::Undo(Vec::new()));
        app.finish_folder_systems(Err("not now".into()));
        assert_eq!(shown(&mut app), [false, true, false]);
    }

    #[test]
    fn storage_that_does_not_answer_is_not_reachable_and_does_not_stall_the_page() {
        use archivefs_core::source_availability::Bounded;
        assert_eq!(
            folders::reach_of(Bounded::Stalled),
            folders::Reach::NotAnswering
        );
        assert_eq!(
            folders::reach_of(Bounded::BudgetSpent),
            folders::Reach::NotAnswering
        );
        assert_eq!(
            folders::reach_of(Bounded::NotStarted),
            folders::Reach::NotAnswering
        );
        assert_eq!(folders::reach_of(Bounded::Absent), folders::Reach::NotThere);
        // A real folder and a missing one, through the shared bounded reader.
        let prober = archivefs_core::source_availability::SourceProber::live().with_own_ledger();
        let here = tempfile::tempdir().unwrap();
        assert_eq!(
            folders::reach(&prober, here.path()),
            folders::Reach::Reachable
        );
        assert_eq!(
            folders::reach(&prober, &here.path().join("gone")),
            folders::Reach::NotThere
        );
    }

    #[test]
    fn unreachable_folders_are_explained_not_swallowed() {
        let one = away_text(&[(PathBuf::from("/mnt/gone/C64"), "Commodore 64".into())]);
        assert!(one.contains("/mnt/gone/C64"), "{one}");
        assert!(one.contains("Nothing was changed"), "{one}");
        let many = away_text(&[
            (PathBuf::from("/a"), "x".into()),
            (PathBuf::from("/b"), "y".into()),
        ]);
        assert!(many.starts_with("2 folders"), "{many}");
    }

    #[test]
    fn the_bulk_preview_gives_totals_for_confirmed_and_left_out_and_never_says_verified() {
        let text = bulk_summary(2, None, 3900, 1, 0);
        assert!(text.contains("2 folders ticked"), "{text}");
        assert!(text.contains("3900 games will be confirmed"), "{text}");
        assert!(text.contains("1 game stay as they are"), "{text}");
        assert!(!text.to_lowercase().contains("verified"), "{text}");
        assert!(bulk_summary(1, Some("Atari ST"), 5, 0, 0).contains("No game stays out"));
        // One folder is named; guessed systems that change are said.
        let one = bulk_summary(1, Some("C64"), 5, 0, 2);
        assert!(one.contains("C64"), "{one}");
        assert!(one.contains("2 of them only had a system guessed"), "{one}");
        assert!(lost_ticks_text(2).contains("2 ticked folders are no longer offered"));
        assert_eq!(ticked_list(&["B".into(), "A".into()]), "Ticked: A, B");
    }

    #[test]
    fn the_result_says_what_happened_and_never_says_verified() {
        let applied = Applied {
            confirmed: 4,
            already: 1,
            own_choice: 1,
            left_out: vec![PathBuf::from("/games/C64/readme.txt")],
            conflicts: vec![folders::Conflict {
                path: PathBuf::from("/games/C64/x.tap"),
                platform: "ZX Spectrum".into(),
                source: "header_identity".into(),
            }],
            inactive: Vec::new(),
            own_folder: vec![PathBuf::from("/games/C64/C128/D.d71")],
            cancelled: false,
        };
        let note = confirmed_note(1, &applied);
        assert!(note.contains("5 games will play as your choice"), "{note}");
        assert!(note.contains("1 file left out"), "{note}");
        assert!(note.contains("keep the system you chose"), "{note}");
        assert!(note.contains("kept another system"), "{note}");
        assert!(
            note.contains("1 game in a folder further in named for another system"),
            "{note}"
        );
        assert!(!note.to_lowercase().contains("verified"), "{note}");
        // Each reason has its own words, and says what the buttons do.
        let says = |state| not_in_use_text(state, "Sharp X68000", false).unwrap();
        assert!(says(RuleState::OtherStorage).starts_with("Another drive or share"));
        assert!(says(RuleState::Replaced).starts_with("The drive is the same"));
        assert!(says(RuleState::Renumbered).contains("mounted archive"));
        assert!(says(RuleState::Away).contains("not connected"));
        for state in [
            RuleState::OtherStorage,
            RuleState::Replaced,
            RuleState::Renumbered,
        ] {
            let text = says(state);
            for part in [
                "Confirm again here",
                "Sharp X68000 games",
                "Undo",
                "Neither changes a game file",
            ] {
                assert!(text.contains(part), "{part}: {text}");
            }
        }
        assert_eq!(not_in_use_text(RuleState::Active, "MSX", false), None);
    }
}

#[cfg(test)]
mod told_apart_tests {
    use super::told_apart;
    use std::path::Path;

    #[test]
    fn two_folders_with_one_name_show_their_parent_and_others_do_not() {
        let a = Path::new("/one/games/vc-4000");
        let b = Path::new("/two/roms/vc-4000");
        let c = Path::new("/one/games/amiga");
        let all = [a, b, c];
        assert_eq!(told_apart(a, all.iter().copied()), "vc-4000 (in games)");
        assert_eq!(told_apart(b, all.iter().copied()), "vc-4000 (in roms)");
        assert_eq!(told_apart(c, all.iter().copied()), "amiga");
    }
}

#[cfg(test)]
mod notice_words_tests {
    #[test]
    fn the_folder_names_notice_says_things_once_and_puts_its_buttons_below() {
        let source = include_str!("confirmed_folders_page.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains("Set from the folder names; nothing was renamed or moved."));
        assert!(code.contains("egui::Label::new(text).wrap()"));
    }
}

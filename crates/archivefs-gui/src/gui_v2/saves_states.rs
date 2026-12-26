//! Native, read-only Saves & States projection.
//!
//! The worker owns inventory I/O. This module only translates the provider
//! neutral records into a compact, beginner-friendly view. Restore/export
//! actions use the established PS2 Save Vault embedded in this Blue page.

/// EmuWiz's own picture for the Save Centre: an original handheld under blossom
/// (scripts/art/hero_save_centre.py OUT.jpg handheld).
const HERO: &[u8] = include_bytes!("../../assets/hero_save_centre_handheld.jpg");

use super::{
    App,
    imagery::{EmptyArt, empty_state},
    library::Game,
    routes::{Route, Section},
};
use crate::ui::{components::StatusTone, theme};
use archivefs_core::persistent_state_inventory::StateEmulator;
use archivefs_core::persistent_state_inventory::{
    PersistentStateInventory, PersistentStateRecord, PersistentStateRoot, PersistentStateType,
    PortabilityClass,
};
use archivefs_core::sram_provenance::{CheatTrackingFailure, CheatTrackingNotice};
use eframe::egui;

use super::nav_groups::NavIcon;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    GameSaves,
    MemoryCards,
    SaveStates,
    SystemStorage,
    NeedsAttention,
}

/// The entry in `changing` for a save write outside the worker's commands
/// (never an activity id: those count up from 1).
const OUTSIDE_WRITE: u64 = u64::MAX;

#[derive(Default)]
pub(super) struct SavesStatesState {
    pub(super) inventory: Option<PersistentStateInventory>,
    pub(super) vault_open: bool,
    pub(super) vault_advanced: bool,
    pub(super) loading: bool,
    /// When the running check started (the window's clock only): a check
    /// that runs long says so ([`LONG_CHECK`]).
    pub(super) check_started: Option<std::time::Instant>,
    pub(super) job: Option<u64>,
    pub(super) generation: u64,
    pub(super) observed_completion: u64,
    pub(super) filter: Filter,
    pub(super) search: String,
    pub(super) error: Option<String>,
    pub(super) snapshots: super::save_snapshots::SnapshotPanelState,
    pub(super) card_restore: super::card_restore::CardRestoreState,
    pub(super) single_file: super::single_file_restore::State,
    /// Original Xbox saves inside xemu's drives.
    pub(super) xbox: super::xbox_saves::State,
    /// The save restores History lists (its page state is taken while it draws).
    pub(super) history_restores: super::history_save_restores::State,
    pub(super) kept: Box<super::kept_copies::State>,
    pub(super) play: Box<super::computer_play::State>,
    pub(super) compatibility: super::save_compatibility::Panel,
    /// The person's own game choices for existing RetroArch states matched
    /// by file name (owner 2026-12-02); loaded with the inventory.
    pub(super) state_names: archivefs_core::save_library::state_names::Associations,
    /// Each listed state's file-name match, as the inventory worker found it.
    pub(super) name_matches: NameMatches,
    /// [`ps1_unique_serials`] for (game, library number); see
    /// [`SavesStatesState::ps1_unique`].
    pub(super) ps1_unique: Option<((i64, u64), Ps1Unique)>,
    /// Outside save writes finished when the page last looked
    /// ([`SavesStatesState::follow_outside_writes`]).
    pub(super) outside_finished: u64,
    /// When the library load the page may be waiting for began.
    pub(super) library_load_started: Option<std::time::Instant>,
    /// The list was checked before the library was there ("Look for saves
    /// now"): checked again as soon as it is.
    pub(super) before_library: bool,
    /// The games each listed save could belong to by name (likely matches
    /// and same-file-name games), worked out once by the inventory worker.
    pub(super) suggestions: NameSuggestions,
    /// The library number (`App::library_number`) the last inventory was
    /// matched against. A different library (a rescan, a rename, an upgrade,
    /// a repair) means a fresh inventory, never per frame. The same load's
    /// catalogue results completing its first rows keep the number: nothing
    /// the check reads changes then (names, paths, ids, identity reports are
    /// in the first rows), so the save folders are not read a second time.
    pub(super) matched_library: Option<u64>,
    /// When the list shown is the kept last check (not this run's own):
    /// when that check finished. None once a fresh check has arrived.
    pub(super) kept_from: Option<i64>,
    /// The kept last check, read once by a short worker thread.
    pub(super) kept_read:
        Option<std::sync::mpsc::Receiver<Option<super::save_centre_kept::KeptCheck>>>,
    pub(super) kept_tried: bool,
    /// Commands changing saves that have not finished (restore, Undo, a
    /// copy, a remembered choice): no check starts while one runs.
    pub(super) changing: std::collections::BTreeSet<u64>,
    /// Commands that change what is listed only once they finish (a local
    /// copy, a remembered choice): checks go on while they run; when one
    /// ends, a running check is dropped and the list is checked again
    /// quietly, buttons kept (review C R3, R5).
    pub(super) quiet_changes: std::collections::BTreeSet<u64>,
    pub(super) recheck_quietly: bool,
    /// Remembered-choice jobs still writing the choices file: a check that
    /// read the file before is never taken over meanwhile, or the next
    /// choice would write the file without this one (review C N1).
    pub(super) choices_writing: std::collections::BTreeSet<u64>,
    /// "EmuWiz is finishing another save step": said on its own, never as a
    /// failed check (review C L4).
    pub(super) step_busy: Option<String>,
    /// The library number the kept list's game names were worked out for.
    pub(super) kept_rows_for: Option<u64>,
    /// Goes up when such a command starts and again when it ends, and when
    /// a running check is stopped: a result asked for under another number
    /// is never shown or kept.
    pub(super) change_epoch: u64,
    /// The list shown is from before a save changed; it is checked again,
    /// and nothing on it can be acted on until that check is in.
    pub(super) recheck_after_change: bool,
    /// The change number the last check started under (one try per change,
    /// so a failing check is not started again every frame).
    pub(super) started_epoch: Option<u64>,
    /// Stops the running check early (see `Command::PersistentStateInventory`).
    pub(super) cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// What an unmatched save's own contents suggest, read by the worker.
    pub(super) content_hints: super::save_content_hints::ContentHints,
    /// When each listed save last changed, as the inventory worker read it.
    pub(super) modified: super::save_centre_rows::Modified,
    /// The console of each RetroArch memory card, read by the inventory worker.
    pub(super) card_looks: super::save_centre_rows::CardLooks,
    /// "Forget this drive" for disconnected drives (records only).
    pub(super) forget: super::forget_drive::State,
    /// The library game each listed save is verifiably tied to (the same
    /// identity rule as the per-game page), for its name and cover.
    pub(super) row_games: super::save_centre_rows::RowGames,
    /// Play with cheats sessions whose tracking could not be verified, from
    /// the last inventory.
    pub(super) cheat_failures: Vec<archivefs_core::sram_provenance::CheatTrackingFailure>,
    /// Sessions whose notice was dismissed (kept in the preferences).
    pub(super) cheat_tracking_dismissed: std::collections::BTreeSet<String>,
    /// Saves the person may confirm as a game's, and those confirmed.
    pub(super) tracking: super::save_tracking::State,
}

impl SavesStatesState {
    /// A command that changes saves is starting: a running check is stopped
    /// and its result will not be used; the list is checked again after.
    pub(super) fn change_started(&mut self, id: u64) {
        self.changing.insert(id);
        self.supersede_running_check();
        self.recheck_after_change = true;
    }

    /// A command that changes the list only once it finishes is starting.
    pub(super) fn quiet_change_started(&mut self, id: u64) {
        self.quiet_changes.insert(id);
    }

    /// A job writing the remembered choices is starting: checks may run,
    /// but none is taken over until it has finished.
    pub(super) fn choices_write_started(&mut self, id: u64) {
        self.choices_writing.insert(id);
        self.quiet_changes.insert(id);
    }

    /// Follows the save writes made outside the worker's commands (PS2 Save
    /// Vault, Save Editor; see [`crate::save_writes`]): while one runs it
    /// counts as a change like the page's own, and one that finished since
    /// the last look makes the list from before.
    pub(super) fn follow_outside_writes(&mut self, (running, finished): (u64, u64)) {
        if running > 0 {
            if self.changing.insert(OUTSIDE_WRITE) {
                self.supersede_running_check();
                self.recheck_after_change = true;
            }
        } else if self.changing.remove(&OUTSIDE_WRITE) || finished != self.outside_finished {
            self.supersede_running_check();
            self.recheck_after_change = true;
        }
        self.outside_finished = finished;
    }

    /// A command that changed saves has ended (whatever its outcome).
    pub(super) fn change_finished(&mut self, id: u64) {
        if self.changing.remove(&id) {
            self.supersede_running_check();
            self.recheck_after_change = true;
        } else if self.quiet_changes.remove(&id) {
            self.choices_writing.remove(&id);
            self.supersede_running_check();
            self.recheck_quietly = true;
            self.step_busy = None;
        }
    }

    /// The selected game's uniquely claimed PS1 serials, when worked out for
    /// this game and library; `None` means work them out afresh.
    pub(super) fn ps1_unique(&self, game_id: i64, library_number: u64) -> Option<&Ps1Unique> {
        self.ps1_unique
            .as_ref()
            .filter(|(key, _)| *key == (game_id, library_number))
            .map(|(_, unique)| unique)
    }

    /// The list on screen is from before (the kept last check, or before a
    /// save changed): nothing that decides from it (backups, restore points)
    /// is read for it, and no action is offered on it.
    pub(super) fn showing_past_list(&self) -> bool {
        self.kept_from.is_some() || (self.recheck_after_change && self.changing.is_empty())
    }

    /// A fresh check was shown: what was read for the list before it (backup
    /// history, restore points, untied saves) is read again for this one.
    pub(super) fn fresh_list_shown(&mut self) {
        self.kept_from = None;
        self.kept_read = None;
        self.recheck_after_change = false;
        self.recheck_quietly = false;
        self.snapshots.loaded_for = None;
        self.snapshots.untied.for_key = None;
        self.card_restore.loaded_for = None;
    }

    /// Whatever check runs now is from before: it stops at its next step
    /// and its result is dropped by the change number.
    pub(super) fn supersede_running_check(&mut self) {
        self.change_epoch = self.change_epoch.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A finished check may be shown: asked for under the current change
    /// number, with nothing changing saves now.
    pub(super) fn accepts_check(&self, generation: u64, change_epoch: u64) -> bool {
        self.accepts_check_given(generation, change_epoch, crate::save_writes::status())
    }

    /// [`Self::accepts_check`], with the outside writes as they are now: one
    /// running, or one finished that the page has not followed yet, means
    /// the check may have read a save half written or from before.
    pub(super) fn accepts_check_given(
        &self,
        generation: u64,
        change_epoch: u64,
        (running, finished): (u64, u64),
    ) -> bool {
        generation == self.generation
            && change_epoch == self.change_epoch
            && self.changing.is_empty()
            && self.choices_writing.is_empty()
            && running == 0
            && finished == self.outside_finished
    }

    /// A save changed since the list was checked, and no check has been
    /// started for that yet.
    pub(super) fn wants_recheck(&self) -> bool {
        (self.recheck_after_change || self.recheck_quietly)
            && self.changing.is_empty()
            && self.started_epoch != Some(self.change_epoch)
    }

    /// Shows the kept last check while there is nothing newer: read once,
    /// off the page's thread, and only used if no fresh check arrived first.
    pub(super) fn take_kept_check(&mut self, library: &[Game]) {
        if !self.kept_tried {
            self.kept_tried = true;
            if self.inventory.is_none() && !cfg!(test) {
                let (sender, receiver) = std::sync::mpsc::channel();
                let started = std::thread::Builder::new()
                    .name("save-centre-kept-check".into())
                    .spawn(move || {
                        let kept = super::save_centre_kept::default_path()
                            .and_then(|path| super::save_centre_kept::read(&path));
                        let _ = sender.send(kept);
                    });
                if started.is_ok() {
                    self.kept_read = Some(receiver);
                }
            }
        }
        let Some(receiver) = &self.kept_read else {
            return;
        };
        match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) | Ok(None) => self.kept_read = None,
            Ok(Some(kept)) => {
                self.kept_read = None;
                if self.inventory.is_none() {
                    self.row_games =
                        super::save_centre_rows::confirmed_games(&kept.inventory.records, library);
                    self.modified = kept.modified;
                    self.name_matches = kept.name_matches;
                    self.inventory = Some(kept.inventory);
                    self.kept_rows_for = None;
                    self.kept_from = Some(kept.taken_unix);
                }
            }
        }
    }
}

/// The card line for a save the player confirmed: their statement, not
/// something EmuWiz observed. It names the game file they confirmed, since
/// Save Centre shows the card without a game.
pub(super) fn adopted_card_line(cartridge: &std::path::Path) -> String {
    let game = cartridge.file_stem().map_or_else(
        || cartridge.display().to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    format!(
        "You confirmed this save belongs to {game}. That is your confirmation, not something EmuWiz observed."
    )
}

/// What an empty tab says: the kind of record it lists, in plain words.
fn none_found_title(filter: Filter) -> &'static str {
    match filter {
        Filter::All => "Nothing found yet",
        Filter::GameSaves => "No game saves found",
        Filter::MemoryCards => "No memory cards found",
        Filter::SaveStates => "No save states found",
        Filter::SystemStorage => "No system storage found",
        Filter::NeedsAttention => "Nothing needs attention",
    }
}

/// An empty tab's title and text on a game's page. `total` counts every
/// record of this tab's kind EmuWiz found, whatever game it belongs to: it
/// must not say it found none (real run 2026-12-22), nor claim they are this
/// game's. Counted once, never matched per game per frame.
/// `sha1_only`: the game is known only by a SHA-1 of its own bytes (see
/// [`known_only_by_sha1`]), so its earlier states appear after one Play.
fn tab_empty_text(filter: Filter, total: usize, sha1_only: bool) -> (&'static str, String) {
    if total == 0 {
        return (
            none_found_title(filter),
            "EmuWiz did not find any in the emulator folders it looked in. The other tabs show what it did find; inspection never changes anything.".into(),
        );
    }
    let (one, many) = match filter {
        Filter::All => ("save", "saves"),
        Filter::GameSaves => ("game save", "game saves"),
        Filter::MemoryCards => ("memory card", "memory cards"),
        Filter::SaveStates => ("save state", "save states"),
        Filter::SystemStorage => ("system storage item", "system storage items"),
        Filter::NeedsAttention => ("item that needs attention", "items that need attention"),
    };
    let noun = if total == 1 { one } else { many };
    let mut text = format!(
        "EmuWiz found {total} {noun} in total, but none is tied to this game. Some may belong to other games."
    );
    if sha1_only && matches!(filter, Filter::All | Filter::SaveStates) {
        text.push_str(
            " Playing this game once with this version of EmuWiz may list its earlier save states here.",
        );
    }
    ("None tied to this game", text)
}

impl SavesStatesState {
    fn filters_active(&self) -> bool {
        self.filter != Filter::All || !self.search.trim().is_empty()
    }
    fn clear_filters(&mut self) {
        self.filter = Filter::All;
        self.search.clear();
    }
}

/// Completion is published only after the reaper commits its receipt. A
/// restart uses the same worker projection on the first inventory request.
pub(super) fn poll_completed_sessions(app: &mut App) {
    let revision = archivefs_core::sram_provenance::completion_revision();
    if revision != app.saves_states.observed_completion && !app.saves_states.loading {
        app.saves_states.observed_completion = revision;
        app.start_saves_inventory();
    }
}

/// Worker only. Every look at storage goes through `gate` (the check's one
/// gate, shared with [`roots_that_answer`]): a save folder that does not
/// answer holds up nothing, and is then named by it.
pub(super) fn configured_roots(
    gate: &archivefs_core::bounded_paths::PathGate,
) -> Vec<PersistentStateRoot> {
    // GUI rendering tests must never inherit the developer's remembered
    // emulator roots. Production still uses the exact remembered/configured
    // roots below; tests supply inventory fixtures directly at the core seam.
    #[cfg(test)]
    {
        let _ = gate;
        Vec::new()
    }

    #[cfg(not(test))]
    configured_roots_from_environment(gate)
}

/// The memory cards the Memory cards page finds, as roots for this page's
/// inventory, so both list the same cards (a card the roots above already
/// cover is not added twice). Worker only: it reads the emulators' folders.
pub(super) fn memory_card_roots(
    existing: &[PersistentStateRoot],
) -> (Vec<PersistentStateRoot>, Vec<String>) {
    #[cfg(test)]
    {
        let _ = existing;
        (Vec::new(), Vec::new())
    }
    #[cfg(not(test))]
    {
        let found = archivefs_core::memory_card_manager::discovery::find_configured_cards();
        let roots = archivefs_core::memory_card_manager::discovery::card_state_roots(
            &found.cards,
            existing,
        );
        (roots, found.unavailable)
    }
}

/// Adds RetroArch's save folder `folder` (its real path where it answered)
/// unless a RetroArch root already names it.
#[cfg_attr(test, allow(dead_code))]
fn add_save_folder(roots: &mut Vec<PersistentStateRoot>, folder: std::path::PathBuf) {
    if !roots
        .iter()
        .any(|root| root.emulator == StateEmulator::RetroArch && root.path == folder)
    {
        roots.push(PersistentStateRoot::configured(
            StateEmulator::RetroArch,
            folder,
            Some(PersistentStateType::NativeSave),
        ));
    }
}

/// The real path of a save folder, asked through `gate`. A folder whose
/// storage does not answer (or that cannot be resolved) is compared as
/// written: its mount is then set aside, so [`roots_that_answer`] names it
/// at once as not answering (never as missing) and nothing of it is read.
/// The next check, once it answers, resolves it again, so it is never
/// listed as a second folder.
pub(super) fn real_path_through(
    gate: &archivefs_core::bounded_paths::PathGate,
    path: &std::path::Path,
    resolve: impl FnOnce(&std::path::Path) -> Option<std::path::PathBuf> + Send + 'static,
) -> std::path::PathBuf {
    let asked = path.to_path_buf();
    gate.ask(path, move || resolve(&asked))
        .flatten()
        .unwrap_or_else(|| path.to_path_buf())
}

/// The end of a warning for a save folder whose storage did not answer.
pub(super) const DID_NOT_ANSWER: &str =
    "did not answer in time, so it was not read now; nothing was changed.";

/// The end of a warning naming a save folder whose storage is disconnected
/// (a share or FUSE mount whose connection ended): kept apart from one that
/// does not answer, and from one that is missing.
pub(super) const DISCONNECTED: &str =
    "is on storage that is disconnected, so it was not read now; nothing was changed.";

/// Whether `warning` names a save place that was not read because its
/// storage was not there to answer (not answering, or disconnected).
pub(super) fn unreachable_note(warning: &str) -> bool {
    warning.ends_with(DID_NOT_ANSWER) || warning.ends_with(DISCONNECTED)
}

/// The save folders whose storage answers, and a warning naming each that
/// did not: a network share or other mount that hangs holds up neither the
/// check nor the other folders, and is never shown as empty. `look` is the
/// first look at a folder (its entry and first item), made through `gate`
/// (the shared stuck-reader management: given up after a few seconds, and
/// that mount not asked again).
pub(super) fn roots_that_answer(
    roots: Vec<PersistentStateRoot>,
    gate: &archivefs_core::bounded_paths::PathGate,
    look: impl Fn(std::path::PathBuf) -> archivefs_core::bounded_paths::Storage + Clone + Send + 'static,
) -> (Vec<PersistentStateRoot>, Silent) {
    // Judged with the mount each folder was on when it last answered
    // (`gate.remember_mounts`): one gone with its whole drive (a USB drive
    // pulled out, the folder missing or the empty folder it was mounted on)
    // is disconnected, its saves kept, marked and named; with the drive
    // there and the folder not, it is missing, as before.
    let mut silent = Silent::default();
    let answering = roots
        .into_iter()
        .filter(|root| {
            let path = root.path.clone();
            let look = look.clone();
            let said = match gate
                .ask(&root.path, move || look(path))
                .map(|found| gate.judged(&root.path, found))
            {
                None => DID_NOT_ANSWER,
                Some(archivefs_core::bounded_paths::Storage::Disconnected) => {
                    if let Some(drive) = gate.drive_of(&root.path) {
                        silent.disconnected.push((root.path.clone(), drive));
                    }
                    DISCONNECTED
                }
                Some(_) => return true,
            };
            silent.warnings.push(format!(
                "{}: {} {said}",
                root.emulator.as_str(),
                root.path.display()
            ));
            silent.folders.push(root.path.clone());
            false
        })
        .collect();
    (answering, silent)
}

/// Which mount each save folder was on when it last answered, kept in
/// EmuWiz's own small file between checks (see `PathGate::remember_mounts`).
pub(super) mod folder_mounts {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    #[cfg_attr(test, allow(dead_code))]
    pub(in super::super) fn default_path() -> Option<PathBuf> {
        archivefs_core::app_dirs::data_path("save-folder-mounts.json").ok()
    }

    /// The file's folders, or none (missing, unreadable or too large).
    pub(in super::super) fn read(path: &Path) -> BTreeMap<PathBuf, PathBuf> {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|meta| meta.is_file() && meta.len() < 4 * 1024 * 1024)
            .and_then(|_| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Gives `gate` what was remembered in `file` (none when it is unset or
    /// unreadable). Every page that reads save or card folders does this
    /// (review L1): a pulled-out drive is then disconnected there too.
    pub(in super::super) fn remember_into(
        gate: &archivefs_core::bounded_paths::PathGate,
        file: Option<&Path>,
    ) {
        if let Some(file) = file {
            gate.remember_mounts(read(file));
        }
    }

    /// [`remember_into`] with EmuWiz's own file (none in tests).
    pub(in super::super) fn remember_saved(gate: &archivefs_core::bounded_paths::PathGate) {
        #[cfg(not(test))]
        remember_into(gate, default_path().as_deref());
        #[cfg(test)]
        let _ = gate;
    }

    pub(in super::super) fn write(
        path: &Path,
        known: &BTreeMap<PathBuf, PathBuf>,
    ) -> Result<(), String> {
        archivefs_core::save_library::state_origin::save_json(path, known)
    }

    /// Drives the person chose to forget while EmuWiz runs, until they are
    /// mounted again: a check that was already running when they were
    /// forgotten does not write them back.
    static FORGOTTEN: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    /// One writer of the file at a time (a check, or Forget).
    static FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Forgets `drive`: every folder remembered on it is taken out of `file`
    /// (none: only this run remembers it). Only this record changes; no save
    /// folder or file is opened. Returns how many folders were taken out.
    /// Worker thread only.
    pub(in super::super) fn forget(file: Option<&Path>, drive: &Path) -> Result<usize, String> {
        let _one_writer = FILE.lock().unwrap_or_else(|held| held.into_inner());
        FORGOTTEN
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .insert(drive.to_path_buf());
        let Some(file) = file else {
            return Ok(0);
        };
        let mut known = read(file);
        let before = known.len();
        known.retain(|_, mount| mount.as_path() != drive);
        let removed = before - known.len();
        if removed > 0 {
            write(file, &known)?;
        }
        Ok(removed)
    }

    /// Writes what a check remembered, without the drives forgotten since
    /// that are still away (`mounted`: whether a drive is in the mount table
    /// now; one that is back is remembered again as usual).
    pub(in super::super) fn keep_checked(
        file: &Path,
        mut known: BTreeMap<PathBuf, PathBuf>,
        mounted: impl Fn(&Path) -> bool,
    ) -> Result<(), String> {
        let _one_writer = FILE.lock().unwrap_or_else(|held| held.into_inner());
        let mut forgotten = FORGOTTEN.lock().unwrap_or_else(|held| held.into_inner());
        forgotten.retain(|drive| !mounted(drive));
        known.retain(|_, mount| !forgotten.contains(mount));
        write(file, &known)
    }
}

/// The save folders a check left out because their storage did not answer.
#[derive(Debug, Default, Clone)]
pub(super) struct Silent {
    pub(super) folders: Vec<std::path::PathBuf>,
    /// Emulators whose settings discovery was given up (a look inside it
    /// waited on a drive that does not answer): named, their saves kept.
    pub(super) emulators: Vec<String>,
    /// One warning per folder, ending in [`DID_NOT_ANSWER`].
    pub(super) warnings: Vec<String>,
    /// Each disconnected folder with the drive it is on (offered to be
    /// forgotten: [`super::forget_drive`]).
    pub(super) disconnected: Vec<(std::path::PathBuf, std::path::PathBuf)>,
}

impl Silent {
    pub(super) fn add_emulators(&mut self, names: Vec<String>) {
        for name in names {
            if !self.emulators.contains(&name) {
                self.warnings
                    .push(format!("{name}: {EMULATOR_DID_NOT_ANSWER}"));
                self.emulators.push(name);
            }
        }
    }

    /// Adds the save folders the check's later reading gave up on (their
    /// storage stopped answering after the first look), each once.
    pub(super) fn add_noted(
        &mut self,
        noted: Vec<(std::path::PathBuf, archivefs_core::bounded_paths::Storage)>,
        gate: &archivefs_core::bounded_paths::PathGate,
    ) {
        for (folder, why) in noted {
            if !self.folders.contains(&folder) {
                let said = match why {
                    archivefs_core::bounded_paths::Storage::Disconnected => {
                        if let Some(drive) = gate.drive_of(&folder) {
                            self.disconnected.push((folder.clone(), drive));
                        }
                        DISCONNECTED
                    }
                    _ => DID_NOT_ANSWER,
                };
                self.warnings
                    .push(format!("Save folder {} {said}", folder.display()));
                self.folders.push(folder);
            }
        }
    }
}

/// Said of an emulator whose settings could not be read in time.
pub(super) const EMULATOR_DID_NOT_ANSWER: &str = "its settings name a drive that did not answer in time, so its saves were not read now. The ones found last time stay listed, marked, and cannot be changed until it answers; nothing was changed.";

/// The note on a save kept from the last check because its folder did not
/// answer this time.
pub(super) const KEPT_FROM_LAST_CHECK: &str =
    "Not checked this time: its save location did not answer. Shown as it was at the last check.";

/// Said when a save check has run this long (time in the window only).
pub(super) const LONG_CHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(20);
/// What a long save check says.
pub(super) const LONG_CHECK: &str = "Still checking. A drive with a save folder may not be answering. You can keep using EmuWiz; nothing is changed meanwhile.";

/// Why a save kept from the last check offers nothing to do.
pub(super) const NOT_CHECKED_NO_ACTIONS: &str = "Restore, backups and changes are off for this save until its save location answers again. Refresh to check it.";

/// A save kept from the last check because its location did not answer
/// ([`keep_unanswered_saves`]): shown, never acted on from this entry.
pub(super) fn not_checked_now(record: &PersistentStateRecord) -> bool {
    record
        .warnings
        .iter()
        .any(|warning| warning == KEPT_FROM_LAST_CHECK)
}

/// A fresh check that left folders out (they did not answer) keeps the saves
/// the list before it had there, marked as not checked this time, with
/// their dates and name matches: a folder that hangs never makes its saves
/// look gone, on the page or in the kept list for the next start. Saves of
/// folders that did answer are exactly as the fresh check found them.
pub(super) fn keep_unanswered_saves(
    fresh: &mut archivefs_core::persistent_state_inventory::PersistentStateInventory,
    modified: &mut super::save_centre_rows::Modified,
    name_matches: &mut NameMatches,
    before: Option<(
        &archivefs_core::persistent_state_inventory::PersistentStateInventory,
        &super::save_centre_rows::Modified,
        &NameMatches,
    )>,
    silent: &[std::path::PathBuf],
    silent_emulators: &[String],
) {
    let Some((before, before_modified, before_matches)) = before else {
        return;
    };
    if silent.is_empty() && silent_emulators.is_empty() {
        return;
    }
    let listed: std::collections::BTreeSet<std::path::PathBuf> = fresh
        .records
        .iter()
        .map(|record| record.path.clone())
        .collect();
    let mut kept = false;
    for record in &before.records {
        if listed.contains(&record.path)
            || !(silent.iter().any(|folder| record.path.starts_with(folder))
                || silent_emulators
                    .iter()
                    .any(|name| name == record.emulator.as_str()))
        {
            continue;
        }
        let mut record = record.clone();
        if !record
            .warnings
            .iter()
            .any(|warning| warning == KEPT_FROM_LAST_CHECK)
        {
            record.warnings.push(KEPT_FROM_LAST_CHECK.into());
        }
        if let Some(when) = before_modified.get(&record.path) {
            modified.insert(record.path.clone(), *when);
        }
        if let Some(found) = before_matches.get(&record.path) {
            name_matches.insert(record.path.clone(), found.clone());
        }
        fresh.records.push(record);
        kept = true;
    }
    if kept {
        super::save_centre_rows::newest_first(&mut fresh.records, modified);
    }
}

/// The first look at a save folder: its own entry and, for a folder, its
/// first item. Nothing is opened for reading.
/// What it found: a drive whose connection ended answers with an error,
/// kept apart from a folder that is not there.
pub(super) fn first_look(path: std::path::PathBuf) -> archivefs_core::bounded_paths::Storage {
    use archivefs_core::bounded_paths::Storage;
    let found = std::fs::metadata(&path).and_then(|meta| {
        if meta.is_dir() {
            std::fs::read_dir(&path).map(|mut items| {
                if let Some(Err(error)) = items.next() {
                    return Storage::from_error(&error);
                }
                Storage::Present
            })
        } else {
            Ok(Storage::Present)
        }
    });
    found.unwrap_or_else(|error| Storage::from_error(&error))
}

/// Says, above the list, that storage protections left places unread, so a
/// shorter list is not mistaken for missing saves.
/// `kept`: saves listed from the last check because their location was not
/// read now. Only with none is a location's saves said to be not listed.
/// "1 save location was" / "3 save locations were": counts said in plain
/// English.
fn locations(count: usize) -> String {
    if count == 1 {
        "1 save location was".to_string()
    } else {
        format!("{count} save locations were")
    }
}

fn storage_note(ui: &mut egui::Ui, warnings: &[String], kept: usize) {
    let listed = if kept == 1 {
        format!(
            "The {} EmuWiz last found there stays listed, marked, and cannot be changed until the drive answers.",
            super::forget_drive::kept_items(kept)
        )
    } else if kept > 0 {
        format!(
            "The {} EmuWiz last found there stay listed, marked, and cannot be changed until the drive answers.",
            super::forget_drive::kept_items(kept)
        )
    } else {
        "So any saves there are not listed.".to_string()
    };
    let disconnected = warnings
        .iter()
        .filter(|line| line.ends_with(DISCONNECTED))
        .count();
    if disconnected > 0 {
        ui.colored_label(
            theme::warning(ui),
            format!(
                "{} on storage that is disconnected and not read now. {listed} Your files are unchanged; reconnect it and Refresh.",
                locations(disconnected)
            ),
        );
    }
    let silent: Vec<&String> = warnings
        .iter()
        .filter(|line| line.ends_with(DID_NOT_ANSWER))
        .collect();
    if !silent.is_empty() {
        ui.colored_label(
            theme::warning(ui),
            format!(
                "{} not read now: {} did not answer in time. {listed} The other locations were read. Your files are unchanged; Refresh tries again.",
                locations(silent.len()),
                if silent.len() == 1 { "it" } else { "they" }
            ),
        );
        ui.collapsing("Which locations did not answer", |ui| {
            for line in &silent {
                ui.label(line.as_str());
            }
        });
    }
    use archivefs_core::memory_card_manager::discovery::LOCAL_STORAGE_ONLY;
    let unread: Vec<&String> = warnings
        .iter()
        .filter(|line| line.ends_with(LOCAL_STORAGE_ONLY))
        .collect();
    if unread.is_empty() {
        return;
    }
    ui.colored_label(
        theme::warning(ui),
        format!(
            "{} not read, because saves are only read from local storage. Any memory cards there are not listed. Your files are unchanged.",
            locations(unread.len())
        ),
    );
    ui.collapsing("Which locations", |ui| {
        for line in unread {
            ui.label(line);
        }
    });
}

/// The library's verified cartridge SHA-256s. Nothing is read from disk.
pub(super) fn verified_cartridge_keys(games: &[Game]) -> Vec<String> {
    use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
    games
        .iter()
        .filter_map(|game| game.archive.identity_report.as_ref())
        .flat_map(|report| report.evidence.iter())
        .filter(|e| e.kind == IdentityKind::LooseRomSha256 && e.status == IdentityStatus::Verified)
        .filter_map(|e| e.value.clone())
        .collect()
}

/// EmuWiz's own Snes9x save folders, found from the library's verified
/// cartridge SHA-256s (a folder is named by that key's hash). Worker only.
pub(super) fn emuwiz_snes9x_roots(keys: Vec<String>) -> Vec<PersistentStateRoot> {
    #[cfg(test)]
    {
        let _ = keys;
        Vec::new()
    }
    #[cfg(not(test))]
    {
        let Ok(roots) = archivefs_core::launch::snes9x_saves::Snes9xSaveRoots::from_environment()
        else {
            return Vec::new();
        };
        archivefs_core::launch::snes9x_saves::state_roots(&roots, keys)
    }
}

/// Each listed state's file-name match, found once by the inventory worker.
pub(super) type NameMatches = std::collections::BTreeMap<
    std::path::PathBuf,
    archivefs_core::save_library::state_names::FilenameMatch,
>;

/// For each listed save the name suggestions the page offers, found once per
/// inventory by the worker instead of over the whole library on every frame.
/// Replaced whenever a new inventory arrives (a refresh, a finished play
/// session, or a library change while the page is shown).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct NameSuggestions {
    /// Games that read as the same game once tags are ignored (unmatched
    /// battery saves only): [`state_names::likely_games`].
    ///
    /// [`state_names::likely_games`]: archivefs_core::save_library::state_names::likely_games
    pub(super) likely: std::collections::BTreeMap<std::path::PathBuf, Vec<i64>>,
    /// Games whose file has exactly the state's name (any case), the choices
    /// offered to correct a state matched by file name.
    pub(super) same_stem: std::collections::BTreeMap<std::path::PathBuf, Vec<i64>>,
}

/// Worker: [`NameSuggestions`] for every listed save, with one index over the
/// library (`games` for file names, `titles` for titles).
pub(super) fn name_suggestions(
    records: &[PersistentStateRecord],
    games: &[archivefs_core::save_library::state_names::Candidate],
    titles: &[(i64, String)],
) -> NameSuggestions {
    use archivefs_core::save_library::state_names;
    use std::collections::HashMap;
    let stem_of = |game: &archivefs_core::save_library::state_names::Candidate| {
        game.content
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut plain: HashMap<String, Vec<i64>> = HashMap::new();
    let mut lower: HashMap<String, Vec<i64>> = HashMap::new();
    for game in games {
        let stem = stem_of(game);
        plain
            .entry(state_names::plain_name(&stem))
            .or_default()
            .push(game.id);
        if let Some(text) = game.content.file_stem().and_then(|s| s.to_str()) {
            lower
                .entry(text.to_ascii_lowercase())
                .or_default()
                .push(game.id);
        }
    }
    for (id, title) in titles {
        plain
            .entry(state_names::plain_name(title))
            .or_default()
            .push(*id);
    }
    let mut out = NameSuggestions::default();
    for record in records.iter().filter(|record| matched_by_name(record)) {
        let Some(name) = record.path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Worked out for every state the page may show them for, whatever its
        // match is now: a choice (or its Undo) made later changes the match
        // in place, never these.
        if record.state_type == PersistentStateType::NativeSave
            && let Some(stem) = state_names::retroarch_save_stem(name)
                .or_else(|| state_names::retroarch_state_stem(name))
        {
            let wanted = state_names::plain_name(stem);
            if let Some(ids) = plain.get(&wanted).filter(|_| !wanted.is_empty()) {
                let mut ids = ids.clone();
                ids.sort_unstable();
                ids.dedup();
                out.likely.insert(record.path.clone(), ids);
            }
        }
        let stem = state_names::retroarch_state_stem(name)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some(ids) = lower.get(&stem) {
            out.same_stem.insert(record.path.clone(), ids.clone());
        }
    }
    out
}

pub(super) fn matched_by_name(record: &PersistentStateRecord) -> bool {
    record.emulator == StateEmulator::RetroArch
        && record.game_identity.is_empty()
        && match record.state_type {
            PersistentStateType::SaveState => true,
            // A battery save is listed by name only until its content is
            // proved to be the game's (then it is Confirmed, not by name).
            PersistentStateType::NativeSave => record.sram_origin.as_ref().is_none_or(|origin| {
                origin.state != archivefs_core::sram_provenance::OriginState::Associated
            }),
            _ => false,
        }
}

/// Worker: the file-name match of every existing RetroArch state that has
/// no recorded identity.
pub(super) fn name_matches(
    records: &[PersistentStateRecord],
    names: &archivefs_core::save_library::state_names::Associations,
    games: &archivefs_core::save_library::state_names::CandidateIndex,
) -> NameMatches {
    records
        .iter()
        .filter(|record| matched_by_name(record))
        .map(|record| {
            (
                record.path.clone(),
                names.game_for_listed_in(&record.path, games),
            )
        })
        .collect()
}

#[cfg(not(test))]
fn configured_roots_from_environment(
    gate: &archivefs_core::bounded_paths::PathGate,
) -> Vec<PersistentStateRoot> {
    // The same roots Cheat Finder's pre-cheat protection looks in.
    let mut roots = archivefs_core::save_library::pre_cheat::remembered_state_roots();
    // RetroArch's own save-state folder, as its settings say: numbered slots,
    // automatic states and per-core folders inside it are found too.
    let native = archivefs_core::emulator_environment::retroarch::ProfileRef {
        profile_kind: archivefs_core::emulator_environment::retroarch::ProfileKind::Native,
        scope: archivefs_core::emulator_environment::retroarch::ProfileScope::User,
    };
    // Its settings name folders that are looked at (each exists, is a
    // folder): those looks go through the gate too (real window 2026-12-24:
    // a look at the save-state folder held the check).
    // RetroArch's settings are read inside the check's gate (the host
    // filesystem looks through it), so a folder they name on storage that
    // does not answer holds up nothing.
    // RetroArch's settings, read as one bounded job (review backstop): a
    // look inside that was missed holds up only RetroArch, which is named;
    // its saves found last time stay listed.
    let read =
        archivefs_core::bounded_paths::bounded_job(StateEmulator::RetroArch.as_str(), move || {
            let states = archivefs_core::save_library::state_origin::retroarch_state_folder_in(
                native,
                &archivefs_core::emulator_environment::HostReadOnlyFilesystem,
            )
            .ok();
            let saves: Vec<std::path::PathBuf> = [
                archivefs_core::emulator_environment::retroarch::ProfileKind::Native,
                archivefs_core::emulator_environment::retroarch::ProfileKind::Flatpak,
            ]
            .into_iter()
            .filter_map(|kind| {
                archivefs_core::save_library::state_origin::retroarch_folder_in(
                    archivefs_core::emulator_environment::retroarch::ProfileRef {
                        profile_kind: kind,
                        scope: archivefs_core::emulator_environment::retroarch::ProfileScope::User,
                    },
                    archivefs_core::emulator_environment::retroarch::PathPurpose::Saves,
                    &archivefs_core::emulator_environment::HostReadOnlyFilesystem,
                )
                .ok()
            })
            .collect();
            (states, saves)
        });
    if let archivefs_core::bounded_paths::Looked::Answered((states, saves)) = read {
        if let Some(folder) = states {
            add_state_folder_with(&mut roots, folder, &|path| {
                real_path_through(gate, path, |path| std::fs::canonicalize(path).ok())
            });
        }
        // RetroArch's save folders (its own and the Flatpak's), named here so
        // that one on storage that does not answer is named and its saves kept
        // (the inventory adds them too, but only once they answer).
        for folder in saves {
            add_save_folder(
                &mut roots,
                real_path_through(gate, &folder, |path| std::fs::canonicalize(path).ok()),
            );
        }
    }
    if let Some(card) = crate::pcsx2_page::load_saved_ps2_card_path() {
        roots.push(PersistentStateRoot::configured(
            StateEmulator::Pcsx2,
            card,
            Some(PersistentStateType::MemoryCard),
        ));
    }
    roots
}

/// Adds RetroArch's save-state folder unless a root already listed covers it
/// (compared as real paths), so nothing is listed twice. When the new folder
/// instead contains RetroArch roots already listed (a remembered per-core
/// folder inside the discovered one), it replaces them, so states directly in
/// it and in sibling core folders are still inventoried. A contained root of
/// any other emulator is left alone and the new folder is not added.
#[cfg(test)]
pub(super) fn add_state_folder(roots: &mut Vec<PersistentStateRoot>, folder: std::path::PathBuf) {
    add_state_folder_with(roots, folder, &|path| {
        std::fs::canonicalize(path).unwrap_or(path.to_path_buf())
    });
}

/// [`add_state_folder`] with the real-path step given: in the check it goes
/// through the gate ([`real_path_through`]).
fn add_state_folder_with(
    roots: &mut Vec<PersistentStateRoot>,
    folder: std::path::PathBuf,
    real: &dyn Fn(&std::path::Path) -> std::path::PathBuf,
) {
    let new = real(&folder);
    let mut inside_new = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let old = real(&root.path);
        if new.starts_with(&old) {
            return;
        }
        if old.starts_with(&new) {
            if root.emulator != StateEmulator::RetroArch {
                return;
            }
            inside_new.push(index);
        }
    }
    // A remembered root carries the profile its snapshots were made under
    // (pre_cheat::location_for); the broader root keeps it, or the same files
    // would turn up under no profile and their snapshots could no longer be
    // restored. Roots of different profiles cannot share one: they stay.
    let installation = inside_new
        .first()
        .and_then(|&index| roots[index].installation.clone());
    if inside_new
        .iter()
        .any(|&index| roots[index].installation != installation)
    {
        return;
    }
    for index in inside_new.into_iter().rev() {
        roots.remove(index);
    }
    let mut root = PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder,
        Some(PersistentStateType::SaveState),
    );
    root.installation = installation;
    roots.push(root);
}

/// What the embedded, explicitly confirmed restore workflow supports.
pub(super) const SAVE_VAULT_PURPOSE: &str = "Restore PS2 memory-card saves in the embedded Save Vault. Every restore shows a preview, backs up and verifies the card first, and asks before replacing an existing save. It refuses while the emulator is running or the card changed.";

/// Why a save file has no Restore in the all-saves list: restore points are
/// kept and checked per game.
pub(super) const RESTORE_FROM_GAME: &str = "Restore it from its game's Saves & States.";
/// A save or state no game is tied to: one line, the rule on hover.
pub(super) const NOT_MATCHED: &str = "Not matched to a game yet.";
/// Under a save whose memory card needs review.
pub(super) const CARD_NEEDS_REVIEW: &str =
    "Its memory card needs review: see the card's own row for what was found.";
pub(super) const NOT_MATCHED_WHY: &str = "A file name alone is never proof: at most it lists a save on a game's page as \"Matched by filename\", not verified.";

/// The page scrolls as one, so a save's restore points and actions sit
/// beside it in the page's full height (owner 2026-12-06: no cramped list).
pub(super) fn show(app: &mut App, ui: &mut egui::Ui, game_id: Option<i64>) {
    if game_id.is_none()
        && let Some(game) = app.working_on_strip(ui, "Show only this game's saves")
    {
        // The task section a game's saves page is drawn for.
        app.go(Route::Task {
            section: Section::Saves,
            game,
        });
    }
    egui::ScrollArea::vertical()
        .id_salt(("v2_saves_states_page", game_id))
        .auto_shrink([false, false])
        .show(ui, |ui| show_page(app, ui, game_id));
}

fn show_page(app: &mut App, ui: &mut egui::Ui, game_id: Option<i64>) {
    let selected_game = game_id.and_then(|id| app.library.game(id)).cloned();
    if let Some(game) = &selected_game {
        let key = (game.archive.id, app.library_number);
        if app.saves_states.ps1_unique(key.0, key.1).is_none() {
            let unique = ps1_unique_serials(game, &app.library.games);
            app.saves_states.ps1_unique = Some((key, unique));
        }
    }
    let state_target = selected_game.as_ref().and_then(|game| {
        app.native_workflows.as_ref().and_then(|workflows| {
            workflows.save_state_target(game.archive.id, &game.archive.absolute_path)
        })
    });
    let loading = app.saves_states.loading;
    let has_inventory = app.saves_states.inventory.is_some();
    let counts = app.saves_states.inventory.as_ref().map(|inventory| {
        [
            inventory
                .records
                .iter()
                .filter(|record| {
                    selected_game.as_ref().is_none_or(|game| {
                        game_association_listed(
                            record,
                            game,
                            &app.library.games,
                            &app.saves_states.state_names,
                            &app.saves_states.name_matches,
                            app.saves_states
                                .ps1_unique(game.archive.id, app.library_number),
                        )
                        .is_some()
                    })
                })
                .filter(|record| record.state_type == PersistentStateType::NativeSave)
                .count(),
            inventory
                .records
                .iter()
                .filter(|record| {
                    selected_game.as_ref().is_none_or(|game| {
                        game_association_listed(
                            record,
                            game,
                            &app.library.games,
                            &app.saves_states.state_names,
                            &app.saves_states.name_matches,
                            app.saves_states
                                .ps1_unique(game.archive.id, app.library_number),
                        )
                        .is_some()
                    })
                })
                .filter(|record| record.state_type == PersistentStateType::MemoryCard)
                .count(),
            inventory
                .records
                .iter()
                .filter(|record| {
                    selected_game.as_ref().is_none_or(|game| {
                        game_association_listed(
                            record,
                            game,
                            &app.library.games,
                            &app.saves_states.state_names,
                            &app.saves_states.name_matches,
                            app.saves_states
                                .ps1_unique(game.archive.id, app.library_number),
                        )
                        .is_some()
                    })
                })
                .filter(|record| record.state_type == PersistentStateType::SaveState)
                .count(),
        ]
    });
    // Nothing listed (not looked yet, or looked and none found): the way to look
    // is a button with words, not a small icon.
    let nothing_listed = counts.is_none_or(|counts| counts.iter().sum::<usize>() == 0);
    let mut refresh = false;
    {
        use crate::ui::page_kit;
        use crate::ui::theme::blue;
        let title = if app.saves_states.vault_open {
            "PS2 Save Vault"
        } else if selected_game.is_some() {
            "Saves for this game"
        } else {
            "Save Centre"
        };
        let subtitle = if app.saves_states.vault_open {
            "Review card operations, verified backups and recovery records."
        } else if selected_game.is_some() {
            "Progress EmuWiz has tied to this game, with restore points and Undo."
        } else {
            "Your game saves, memory cards and save states in one place. Inspection never changes them."
        };
        let main_page = !app.saves_states.vault_open && selected_game.is_none();
        if main_page {
            // The tall hero: picture, title, subtitle and the counters.
            super::hero_panel::hero_panel(
                ui,
                "save-centre-hero",
                HERO,
                super::nav_groups::NavIcon::Card,
                title,
                subtitle,
                |ui| {
                    if let Some([saves, cards, states]) = counts {
                        let name = |count: usize, one: &'static str, many: &'static str| {
                            if count == 1 { one } else { many }
                        };
                        for (count, what, accent) in [
                            (saves, name(saves, "game save", "game saves"), blue::CYAN),
                            (
                                states,
                                name(states, "save state", "save states"),
                                blue::VIOLET,
                            ),
                            (
                                cards,
                                name(cards, "memory card", "memory cards"),
                                blue::MAGENTA,
                            ),
                        ] {
                            super::hero_panel::stat_pill(ui, &count.to_string(), what, accent);
                        }
                    } else if loading {
                        ui.spinner();
                        ui.label("Looking for your saves…");
                    }
                    page_kit::status_chip(
                        ui,
                        if loading {
                            "Inspecting save locations"
                        } else {
                            "Read-only inspection"
                        },
                        page_kit::Chip::Good,
                    );
                },
            );
        } else {
            crate::ui::page_kit::hero_banner_art(ui, title, subtitle, None, None);
        }
        if !app.saves_states.vault_open && !main_page {
            let label = if has_inventory {
                "Refresh save locations"
            } else {
                "Find my saves"
            };
            if page_kit::primary_button(ui, label).clicked() && !loading {
                refresh = true;
            }
            ui.add_space(8.0);
        }
        // Original Xbox saves are inside xemu's virtual hard drive, so say
        // which one Play uses.
        let xbox = match &selected_game {
            Some(game) => game.platform == "Xbox",
            None => app.library.games.iter().any(|game| game.platform == "Xbox"),
        };
        if xbox
            && !app.saves_states.vault_open
            && let Some(workflows) = app.native_workflows.as_mut()
        {
            workflows.app.emulator_readiness.show_xemu_drive(ui);
        }
        if app.saves_states.vault_open {
            // Restoring changes a card: the cue stays where the person acts.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(12.0, 10.0);
                page_kit::status_chip(
                    ui,
                    "Explicit confirmation required",
                    page_kit::Chip::Attention,
                );
                ui.label("Restore and Undo may change a card only after you review and confirm.");
            });
            ui.add_space(8.0);
        }
        if !app.saves_states.vault_open {
            if main_page {
            } else if let Some([saves, cards, states]) = counts {
                count_tiles(ui, saves, states, cards);
            } else if loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for your saves…");
                });
            } else if !app.library_ready_for_saves() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Waiting for the library…");
                });
                offer_look_now(ui, app);
            }
            // What this page does to your files, at the top where it is
            // seen: it only looks until you confirm an action.
            if !main_page {
                page_kit::status_chip(
                    ui,
                    if loading {
                        "Inspecting save locations"
                    } else {
                        "Read-only inspection"
                    },
                    page_kit::Chip::Good,
                );
                ui.add_space(8.0);
            }
            if main_page {
                if nothing_listed && !app.library_ready_for_saves() {
                    // Waiting for the library: the check starts by itself.
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                        centre_buttons(ui, app, false);
                    });
                } else if nothing_listed {
                    // Nothing listed: a bright button with words comes first, so
                    // there is something to press; the row wraps if it must.
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                        if icon_button(ui, NavIcon::Refresh, "Find my saves", true).clicked()
                            && !loading
                        {
                            refresh = true;
                        }
                        centre_buttons(ui, app, false);
                    });
                } else {
                    // The icon buttons, then the small refresh button after them;
                    // the row wraps when the window is narrow, so the refresh
                    // button never lies on another button (it did at 1280 px).
                    if ui.available_width() < NARROW_TOOL_ROW {
                        // A narrow window: the tools in one menu beside the
                        // refresh button, so the row stays one line and the
                        // saves below it stay in view (620 px: wrapped rows
                        // pushed the first save off the page).
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                            ui.menu_button("Save tools", |ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                                centre_buttons(ui, app, true);
                            });
                            if icon_only_button(ui, NavIcon::Refresh, "Refresh save locations")
                                .clicked()
                                && !loading
                            {
                                refresh = true;
                            }
                        });
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                            centre_buttons(ui, app, true);
                            if icon_only_button(ui, NavIcon::Refresh, "Refresh save locations")
                                .clicked()
                                && !loading
                            {
                                refresh = true;
                            }
                        });
                    }
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(12.0, 10.0);
                    if page_kit::primary_button(ui, "Save Editor").clicked() {
                        app.go(Route::Tool(super::routes::ToolPage::SaveEditor));
                    }
                    if page_kit::secondary_button(ui, "Memory Cards").clicked() {
                        app.go(Route::Tool(super::routes::ToolPage::MemoryCards));
                    }
                    if page_kit::secondary_button(ui, "Open PS2 Save Vault")
                        .on_hover_text(SAVE_VAULT_PURPOSE)
                        .clicked()
                    {
                        app.saves_states.vault_open = true;
                    }
                    if page_kit::secondary_button(ui, "Save Manager")
                        .on_hover_text(super::routes::ToolPage::SaveManager.purpose())
                        .clicked()
                    {
                        app.go(Route::Tool(super::routes::ToolPage::SaveManager));
                    }
                    if page_kit::secondary_button(ui, "Open Emulator Setup").clicked() {
                        app.go(Route::Section(Section::Emulators));
                    }
                });
            }
            if !loading && !has_inventory && app.saves_states.error.is_none() {
                // Read-only and off the page thread: looking costs nothing.
                refresh = true;
            }
            ui.add_space(8.0);
        }
    }
    if !app.saves_states.vault_open {
        super::single_file_restore::show_carried(ui, app, game_id);
    }
    if app.saves_states.vault_open {
        ui.horizontal(|ui| {
            if ui.button("Back to save inventory").clicked() {
                app.saves_states.vault_open = false;
            }
        });
        ui.label("PS2 memory-card operations use the existing restore records and verified-backup workflow. This vault is for PS2 memory cards only. Other saves are restored, where EmuWiz can restore them, with Preview restore… on a snapshot in the game's Saves & States. Selecting a game does not manufacture save identity.");
        ui.checkbox(
            &mut app.saves_states.vault_advanced,
            "Show advanced restore history and Undo",
        );
        let advanced = app.saves_states.vault_advanced;
        let workflows = app.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        if workflows.show_save_vault(ui, advanced) {
            super::setup_target::request(ui.ctx(), "PCSX2");
            app.go(Route::Section(Section::Emulators));
        }
        return;
    }
    if refresh && !app.saves_states.loading {
        app.start_saves_inventory();
    }

    // A check that runs long says why it may: a save folder's drive can stop
    // answering, and some of the check's reads still wait for it.
    if loading
        && app
            .saves_states
            .check_started
            .is_some_and(|started| started.elapsed() >= LONG_CHECK_AFTER)
    {
        ui.colored_label(theme::warning(ui), LONG_CHECK);
    }
    // A past list says itself that it is being checked again, with its own
    // spinner: one line, not two saying the same.
    if loading && !app.saves_states.showing_past_list() {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label("Checking save locations in the background. You can keep browsing; another check can start when this one finishes.");
        });
    }
    if let Some(busy) = &app.saves_states.step_busy {
        ui.colored_label(theme::warning(ui), busy);
    }
    if let Some(error) = &app.saves_states.error {
        ui.colored_label(theme::warning(ui), "Save locations could not be checked. Reconnect the drive or review Emulator Setup, then refresh. Your saves were not changed.");
        ui.collapsing("Save inspection details", |ui| {
            ui.label(error);
        });
    }

    if let Some(game) = &selected_game {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Selected game");
            ui.label(format!("{} · {}", game.title, game.system_name()));
            ui.label("Shown here: saves with an explicit identity match for this game, and saves listed for it by save serial, by file name or as the same game contents. Those carry their own label and are not a confirmed identity.");
            ui.label("Snapshots are local copies kept by EmuWiz. Making one only reads your save. To put one back, use Preview restore… on that snapshot below the save: your current save is backed up first, and Undo returns it.");
            if ui.button("Back to Game Details").clicked() {
                app.go(Route::Game(game.archive.id));
            }
        });
        ui.add_space(theme::SPACE_SM);
        super::kept_copies::show(app, ui, game);
    }

    // The last check, kept from before, is a picture of the past: it says
    // when it is from and that it is checked again, and nothing on it can
    // be acted on until the fresh check has listed it again.
    if let Some(taken) = app.saves_states.kept_from {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |after| i64::try_from(after.as_secs()).unwrap_or(0));
        ui.horizontal_wrapped(|ui| {
            if app.saves_states.loading {
                ui.spinner();
            }
            let when = super::save_centre_kept::from_words(taken, now);
            ui.label(past_list_words(
                &format!("These are your saves {when}."),
                app.saves_states.loading,
                app.saves_states.error.as_deref(),
                app.library_ready_for_saves(),
            ));
        });
        if !app.library_ready_for_saves() {
            offer_look_now(ui, app);
        }
        ui.add_enabled_ui(false, |ui| {
            show_records(app, ui, &selected_game, &state_target);
        });
        return;
    }
    // A save changed after this list was checked (restore, Undo, a copy):
    // it is from before, and is checked again before anything acts on it.
    if app.saves_states.recheck_after_change && app.saves_states.changing.is_empty() {
        ui.horizontal_wrapped(|ui| {
            if app.saves_states.loading {
                ui.spinner();
            }
            ui.label(past_list_words(
                "A save just changed since this list was made.",
                app.saves_states.loading,
                app.saves_states.error.as_deref(),
                app.library_ready_for_saves(),
            ));
        });
        ui.add_enabled_ui(false, |ui| {
            show_records(app, ui, &selected_game, &state_target);
        });
        return;
    }
    show_records(app, ui, &selected_game, &state_target);
}

/// How long the library may load before the page offers to look for saves
/// without it (ORACLE 2026-12-23: a drive that hangs is a real case).
pub(super) const LOOK_NOW_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

/// After [`LOOK_NOW_AFTER`] of waiting for the library: "Look for saves
/// now", which lists the saves at once; they are matched to games again
/// when the library is there.
fn offer_look_now(ui: &mut egui::Ui, app: &mut App) {
    if app.saves_states.loading {
        return;
    }
    let Some(started) = app.saves_states.library_load_started else {
        return;
    };
    let waited = started.elapsed();
    if waited < LOOK_NOW_AFTER {
        ui.ctx().request_repaint_after(LOOK_NOW_AFTER - waited);
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if crate::ui::page_kit::primary_button(ui, "Look for saves now").clicked() {
            app.look_for_saves_before_library();
        }
        ui.weak("Your library is still loading. Your saves can be listed now and are matched to your games once it is ready.");
    });
}

/// What the note above a past list says: still checking, or why not.
pub(super) fn past_list_words(
    what: &str,
    loading: bool,
    error: Option<&str>,
    library_ready: bool,
) -> String {
    if !library_ready {
        format!("{what} They are checked again as soon as your library is ready.")
    } else if loading {
        format!("{what} EmuWiz is checking them again; buttons return when that is done.")
    } else if let Some(error) = error {
        format!(
            "{what} The new check did not finish ({error}). Press Refresh save locations to try again."
        )
    } else {
        format!("{what} Press Refresh save locations to check them again.")
    }
}

/// The listed saves, and everything that acts on them.
fn show_records(
    app: &mut App,
    ui: &mut egui::Ui,
    selected_game: &Option<Game>,
    state_target: &Option<(
        archivefs_core::save_state_compatibility::SaveStateCompatibilityTarget,
        Vec<archivefs_core::launch::LaunchBlocker>,
    )>,
) {
    super::forget_drive::apply(ui.ctx(), &mut app.saves_states);
    let Some(inventory) = app.saves_states.inventory.as_ref() else {
        // The check starts by itself once the library is there: say so,
        // with no buttons that suggest the person has to do something.
        if !app.library_ready_for_saves() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Waiting for your library…");
            });
            offer_look_now(ui, app);
            return;
        }
        if app.saves_states.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for your saves…");
            });
            return;
        }
        if empty_state(
            ui,
            &mut app.imagery,
            EmptyArt::Glyph("cartridge"),
            "No saves checked yet",
            "EmuWiz is ready to look for game saves, memory cards and save states in your configured emulator locations. Inspection never changes them.",
            Some("Refresh save locations"),
        ) {
            app.start_saves_inventory();
        }
        return;
    };
    let records: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| {
            selected_game.as_ref().is_none_or(|game| {
                game_association_listed(
                    record,
                    game,
                    &app.library.games,
                    &app.saves_states.state_names,
                    &app.saves_states.name_matches,
                    app.saves_states
                        .ps1_unique(game.archive.id, app.library_number),
                )
                .is_some()
            })
        })
        .collect();
    if selected_game.is_some() {
        summary(ui, &records);
    }
    if let Some(game) = &selected_game {
        // A save kept from the last check (its location did not answer) is
        // never a restore or backup target until it is checked again.
        let checked: Vec<&PersistentStateRecord> = records
            .iter()
            .copied()
            .filter(|record| !not_checked_now(record))
            .collect();
        let targets = history_targets(
            &checked,
            game,
            &app.library.games,
            &app.saves_states.state_names,
            &app.saves_states.name_matches,
            app.saves_states
                .ps1_unique(game.archive.id, app.library_number),
        );
        let untied = untied_battery_saves(
            &checked,
            game,
            &app.library.games,
            &app.saves_states.state_names,
            &app.saves_states.name_matches,
            app.saves_states
                .ps1_unique(game.archive.id, app.library_number),
        );
        let key = super::save_snapshots::pre_cheat_key(game);
        // Always: another game's list and confirmations go at once, also
        // while a list from before is on screen; only the reading waits.
        super::save_snapshots::page_drawn(app, ui.ctx().cumulative_pass_nr());
        super::save_snapshots::page_shows(app, game.archive.id, &targets, key.as_ref());
        if !app.saves_states.showing_past_list() {
            super::save_snapshots::ensure_history(app, game.archive.id, targets, key);
            super::save_snapshots::ensure_untied(app, game.archive.id, untied);
        }
        snapshot_overview(ui, &app.saves_states.snapshots);
        super::save_snapshots::show_pre_cheat_backups(ui, app);
        super::save_compatibility::show(app, ui, game);
        if super::xbox_saves::is_xbox_game(game) {
            super::xbox_saves::show(ui, app, game);
        }
    }
    // A Play with cheats session whose tracking could not be verified stays
    // in view, above the list (before the inventory is borrowed), until dismissed: its saves are neither
    // labelled made with cheats nor treated as cheat-free.
    cheat_tracking_notices(ui, app, selected_game.as_ref());
    super::save_tracking::show(ui, app, selected_game.as_ref());
    let Some(inventory) = app.saves_states.inventory.as_ref() else {
        return;
    };
    let records: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| {
            selected_game.as_ref().is_none_or(|game| {
                game_association_listed(
                    record,
                    game,
                    &app.library.games,
                    &app.saves_states.state_names,
                    &app.saves_states.name_matches,
                    app.saves_states
                        .ps1_unique(game.archive.id, app.library_number),
                )
                .is_some()
            })
        })
        .collect();
    ui.separator();
    let kept = inventory
        .records
        .iter()
        .filter(|record| not_checked_now(record))
        .count();
    storage_note(ui, &inventory.warnings, kept);
    let kept_paths: Vec<&std::path::Path> = inventory
        .records
        .iter()
        .filter(|record| not_checked_now(record))
        .map(|record| record.path.as_path())
        .collect();
    super::forget_drive::offer(
        ui,
        &app.saves_states.forget,
        &kept_paths,
        app.saves_states.loading,
    );
    ui.horizontal_wrapped(|ui| {
        for (filter, label) in [
            (Filter::All, "All"),
            (Filter::GameSaves, "Game saves"),
            (Filter::MemoryCards, "Memory cards"),
            (Filter::SaveStates, "Save states"),
            (Filter::SystemStorage, "System storage"),
            (Filter::NeedsAttention, "Needs attention"),
        ] {
            if ui
                .selectable_label(app.saves_states.filter == filter, label)
                .clicked()
            {
                app.saves_states.filter = filter;
            }
        }
        let search = ui.add(
            egui::TextEdit::singleline(&mut app.saves_states.search)
                .hint_text("Search game, platform or emulator"),
        );
        crate::gui_v2::shortcuts::register_search(&search);
    });

    let search = app.saves_states.search.to_ascii_lowercase();
    let records: Vec<_> = records
        .into_iter()
        .filter(|record| {
            selected_game.as_ref().is_none_or(|game| {
                game_association_listed(
                    record,
                    game,
                    &app.library.games,
                    &app.saves_states.state_names,
                    &app.saves_states.name_matches,
                    app.saves_states
                        .ps1_unique(game.archive.id, app.library_number),
                )
                .is_some()
            }) && filter_matches(record, app.saves_states.filter)
                && (search.is_empty() || record_matches(record, &search))
        })
        .collect();
    if records.is_empty() {
        let filtered = app.saves_states.filters_active();
        // Found in this tab, though none tied to the game on screen: never
        // say EmuWiz found none (real run 2026-12-22).
        let total = selected_game.as_ref().map_or(0, |_| {
            inventory
                .records
                .iter()
                .filter(|record| filter_matches(record, app.saves_states.filter))
                .count()
        });
        let untied_text;
        let (title, detail) = if filtered && app.saves_states.search.trim().is_empty() {
            // Only a tab is chosen: say what is not there, not that a filter hides it.
            let sha1_only = selected_game.as_ref().is_some_and(known_only_by_sha1);
            untied_text = tab_empty_text(app.saves_states.filter, total, sha1_only);
            (untied_text.0, untied_text.1.as_str())
        } else if filtered {
            (
                "No saves match these filters",
                "This does not mean your saves are missing. Clear the search and filters to see all records in this view.",
            )
        } else if selected_game.is_some() && app.saves_states.showing_past_list() {
            (
                "Checking this game's saves…",
                "EmuWiz is checking your save locations again. Saves for this game appear here when that is done.",
            )
        } else if selected_game.is_some() {
            (
                "No saves found for this game",
                "No save or state record has explicit identity evidence for the selected game. Review unassigned records from the full inventory if needed.",
            )
        } else if inventory
            .warnings
            .iter()
            .any(|warning| unreachable_note(warning))
        {
            (
                "Some save locations were not checked",
                "A save location did not answer in time, so it was not read; it is named above. Any saves there are not listed here, which does not mean they are gone. Refresh tries again.",
            )
        } else if inventory.roots_inspected == 0 {
            (
                "No saves found yet",
                "Set up an emulator before EmuWiz can find its saves.",
            )
        } else if split_cheat_tracking(&inventory.warnings).1.is_empty() {
            (
                "No saves found yet",
                "EmuWiz looks for game saves, memory cards and save states in the configured emulator locations. None were found yet; inspection never changes them.",
            )
        } else {
            (
                "No saves found yet",
                "Your configured save location is unavailable or needs review.",
            )
        };
        if empty_state(
            ui,
            &mut app.imagery,
            EmptyArt::Glyph("cartridge"),
            title,
            detail,
            filtered.then_some("Clear search and filters"),
        ) {
            app.saves_states.clear_filters();
            return;
        }
        if selected_game.is_some()
            && ui
                .button("Review all saves, including unassigned")
                .clicked()
        {
            app.go(Route::Section(Section::Saves));
            return;
        }
    }
    // Card locations are judged against the whole inventory so a card
    // listed twice is refused as ambiguous, never guessed.
    let card_locations: Vec<_> = records
        .iter()
        .map(|record| super::card_restore::card_location(record, &inventory.records))
        .collect();
    // Cards whose own check found a problem, from the whole inventory (a
    // filter may hide the card's row): the saves listed from them say so
    // (dev.10.8-r1 look: a save on a damaged card read like any other).
    let cards_to_review = cards_needing_review(&inventory.records);
    let records: Vec<PersistentStateRecord> = records.into_iter().cloned().collect();
    // Cheat-tracking failures are shown per game below; the rest are
    // location warnings.
    let (_, mut inventory_warnings) = split_cheat_tracking(&inventory.warnings);
    // Said above the list already (storage_note), with what it means.
    inventory_warnings.retain(|warning| !unreachable_note(warning));
    if selected_game.is_none() {
        // Every eligible card in the inventory, not only the ones the current
        // search/filter shows: history is loaded once per inventory, so a
        // card hidden now must still have its snapshots when shown later.
        let locations = inventory
            .records
            .iter()
            .filter(|record| !not_checked_now(record))
            .filter_map(|record| {
                super::card_restore::card_location(record, &inventory.records).ok()
            })
            .collect();
        if !app.saves_states.showing_past_list() {
            super::card_restore::ensure_history(app, locations);
        }
        // Restore records and storage come after the person's own saves
        // (at 1280x720 they hid every save, 2026-12-23), unless a record
        // needs attention: restores are paused then, and that is seen first.
        if super::card_restore::panel::needing_attention(app) > 0 {
            super::card_restore::panel::show(ui, app);
        }
    }
    {
        {
            for (record, card_location) in records.iter().zip(&card_locations) {
                ui.push_id(&record.path, |ui| {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |after| i64::try_from(after.as_secs()).unwrap_or(0));
                    let association = selected_game.as_ref().and_then(|game| {
                        game_association_listed(
                            record,
                            game,
                            &app.library.games,
                            &app.saves_states.state_names,
                            &app.saves_states.name_matches,
                            app.saves_states
                                .ps1_unique(game.archive.id, app.library_number),
                        )
                    });
                    record_card(
                        ui,
                        record,
                        RowContext {
                            listed_as: association,
                            game: app.saves_states.row_games.get(&record.path),
                            hint: app.saves_states.content_hints.get(&record.path),
                            modified: &app.saves_states.modified,
                            card_look: app.saves_states.card_looks.get(&record.path).copied(),
                            card_check_pending: app.saves_states.kept_from.is_some()
                                || not_checked_now(record),
                            now,
                            imagery: &mut app.imagery,
                            artwork: &mut app.artwork,
                            state_target: state_target.as_ref(),
                            card_needs_review: record
                                .container_path
                                .as_deref()
                                .is_some_and(|card| cards_to_review.contains(card)),
                        },
                    );
                    if not_checked_now(record) {
                        // Shown as it was; nothing may act on the old entry.
                        ui.colored_label(theme::warning(ui), NOT_CHECKED_NO_ACTIONS);
                    } else if association == Some(GameAssociation::MatchedBySaveSerial) {
                        serial_match_note(ui);
                    } else if let Some(
                        kind @ (GameAssociation::MatchedByFilename
                        | GameAssociation::SameGameContents),
                    ) = association
                        && record.state_type == PersistentStateType::NativeSave
                    {
                        filename_match_note(ui, app, record, kind);
                        super::save_snapshots::show_untied(ui, app, record);
                    } else if let (
                        Some(game),
                        Some(
                            kind @ (GameAssociation::MatchedByFilename
                            | GameAssociation::SameGameContents),
                        ),
                    ) = (&selected_game, association)
                    {
                        filename_match_note(ui, app, record, kind);
                        let target = super::save_snapshots::filename_target(record, game);
                        super::save_snapshots::show(ui, app, record, Ok(&target));
                    } else if let Some(game) = &selected_game {
                        let target = super::save_snapshots::snapshot_target(record, game);
                        super::save_snapshots::show(
                            ui,
                            app,
                            record,
                            target.as_ref().map_err(|reason| *reason),
                        );
                    } else {
                        suggest_game_for_save(ui, app, record);
                        choose_game_for_state(ui, app, record);
                        if matches!(
                            record.state_type,
                            PersistentStateType::NativeSave | PersistentStateType::SaveState
                        ) && record.container_path.is_none()
                        {
                            ui.weak(RESTORE_FROM_GAME);
                        }
                        super::card_restore::show(
                            ui,
                            app,
                            record,
                            card_location.as_ref().map_err(|reason| *reason),
                        );
                    }
                });
            }
        }
    }
    if selected_game.is_none()
        && records
            .iter()
            .any(|record| record.state_type == PersistentStateType::SaveState)
    {
        super::card_restore::savestate_note(ui);
    }
    if selected_game.is_none() && super::card_restore::panel::needing_attention(app) == 0 {
        ui.add_space(theme::SPACE_SM);
        super::card_restore::panel::show(ui, app);
    }
    if !inventory_warnings.is_empty() {
        ui.colored_label(theme::warning(ui), "Some save locations could not be fully checked. This list may be incomplete; review Emulator Setup and refresh after correcting the locations.");
        ui.collapsing("Advanced inventory details", |ui| {
            for warning in &inventory_warnings {
                ui.label(warning);
            }
        });
    }
}

/// The memory cards whose own check left a warning.
fn cards_needing_review(
    records: &[PersistentStateRecord],
) -> std::collections::HashSet<std::path::PathBuf> {
    records
        .iter()
        .filter(|card| {
            card.state_type == PersistentStateType::MemoryCard
                && card.container_path.is_none()
                && !card.warnings.is_empty()
        })
        .map(|card| card.path.clone())
        .collect()
}

/// Whether a card says "Not matched to a game yet": never for a save tied to
/// a game, confirmed by the player, or listed on this game's page by its
/// contents, file name or serial (the note below the card says how; real
/// run 2026-12-22 showed both lines at once, contradicting each other).
fn shows_not_matched(
    tied: bool,
    confirmed_by_player: bool,
    listed_as: Option<GameAssociation>,
) -> bool {
    !tied && !confirmed_by_player && listed_as.is_none()
}

/// A state listed by its file name: says so, and lets the person correct it.
fn filename_match_note(
    ui: &mut egui::Ui,
    app: &mut super::App,
    record: &PersistentStateRecord,
    kind: GameAssociation,
) {
    let state = record.state_type == PersistentStateType::SaveState;
    let (label, hover) = match (kind == GameAssociation::SameGameContents, state) {
        (true, true) => (
            SAME_GAME_CONTENTS,
            "Made while EmuWiz ran a game with exactly these contents: this file or a copy of it. Not verified: its restore is Try restore, with your current state backed up first and Undo.",
        ),
        (true, false) => (
            SAME_GAME_CONTENTS,
            "Made while EmuWiz ran a game with exactly these contents: this file or a copy of it. Not verified, so EmuWiz keeps no backups of it and offers no restore until it is tracked as this game's save.",
        ),
        (false, true) => (
            MATCHED_BY_FILENAME,
            "From the state's file name only (or the game you chose for it). Not verified: its restore is Try restore, with your current state backed up first and Undo.",
        ),
        (false, false) => (
            MATCHED_BY_FILENAME,
            "From the save's file name only (or the game you chose for it). Not verified, so EmuWiz keeps no backups of it and offers no restore until it is tracked as this game's save.",
        ),
    };
    ui.colored_label(theme::warning(ui), label)
        .on_hover_text(hover);
    choose_game_for_state(ui, app, record);
}

/// Whether `haystack` contains `needle`, ignoring case, without allocating
/// (this runs over the whole library while a person types).
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// A RetroArch battery save with no game yet: the game its name points to
/// (or reads like) as a likely match, confirmed in one click and undone in
/// one. Never verified, never blocked for lack of proof.
fn suggest_game_for_save(ui: &mut egui::Ui, app: &mut super::App, record: &PersistentStateRecord) {
    use archivefs_core::save_library::state_names::FilenameMatch;
    if record.state_type != PersistentStateType::NativeSave || !matched_by_name(record) {
        return;
    }
    let remembered = app
        .saves_states
        .state_names
        .states
        .get(&record.path)
        .copied();
    let found = listed_name_match(
        record,
        &app.library.games,
        &app.saves_states.state_names,
        &app.saves_states.name_matches,
    );
    let label = |app: &super::App, id: i64| {
        app.library
            .game(id)
            .map(|g| format!("{} · {}", g.title, g.system_name()))
    };
    let mut chosen = None;
    let mut undo = false;
    if let Some(id) = remembered
        && let Some(text) = label(app, id)
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Matched to {text} by your choice."));
            undo = ui.button("Undo").clicked();
        });
    } else if let Some(FilenameMatch::Unique(id)) = found
        && let Some(text) = label(app, id)
    {
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                theme::warning(ui),
                format!("Likely match: {text} (same file name; not confirmed)."),
            );
            if ui.button("Yes, this is its save").clicked() {
                chosen = Some(id);
            }
        });
    } else if matches!(found, Some(FilenameMatch::Unmatched) | None) {
        let likely = app
            .saves_states
            .suggestions
            .likely
            .get(&record.path)
            .cloned()
            .unwrap_or_default();
        if !likely.is_empty() {
            ui.colored_label(
                theme::warning(ui),
                "Possible games (the name reads alike once tags are ignored; not confirmed):",
            );
            for id in likely.into_iter().take(5) {
                if let Some(text) = label(app, id)
                    && ui.button(format!("Use {text}")).clicked()
                {
                    chosen = Some(id);
                }
            }
        }
    }
    // Any game, by name: for a save nothing above could place.
    if remembered.is_none() && chosen.is_none() {
        ui.collapsing("Search all games…", |ui| {
            let id = ui.id().with(("save-game-search", &record.path));
            let mut text: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_default();
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text("Type part of the game's name")
                    .desired_width(260.0),
            );
            ui.data_mut(|d| d.insert_temp(id, text.clone()));
            let needle = text.trim();
            if needle.len() >= 2 {
                let mut shown = 0;
                for game in &app.library.games {
                    if !contains_ignore_case(&game.title, needle) {
                        continue;
                    }
                    if ui
                        .button(format!("Use {} · {}", game.title, game.system_name()))
                        .clicked()
                    {
                        chosen = Some(game.archive.id);
                    }
                    shown += 1;
                    if shown == 8 {
                        ui.weak("More games match: type more of the name.");
                        break;
                    }
                }
                if shown == 0 {
                    ui.weak("No game's name contains that.");
                }
            }
        });
    }
    if chosen.is_none() && !undo {
        return;
    }
    if app.saves_states.tracking.job.is_some() {
        app.saves_states.step_busy =
            Some("EmuWiz is finishing another save step. Try again in a moment.".into());
        return;
    }
    let names = &mut app.saves_states.state_names;
    if let Some(id) = chosen {
        names.choose(&record.path, id);
    }
    if undo {
        names.forget(&record.path);
    }
    let now = names.game_for_listed(&record.path, &name_candidates(&app.library.games));
    app.saves_states
        .name_matches
        .insert(record.path.clone(), now);
    let names = app.saves_states.state_names.clone();
    app.start_save_tracking(super::save_tracking::Job::RememberStateChoices(names));
}

/// "Choose game…" for an existing RetroArch state matched by file name to
/// several games (or to correct a match): the choice is remembered.
fn choose_game_for_state(ui: &mut egui::Ui, app: &mut super::App, record: &PersistentStateRecord) {
    use archivefs_core::save_library::state_names::FilenameMatch;
    let Some(found) = listed_name_match(
        record,
        &app.library.games,
        &app.saves_states.state_names,
        &app.saves_states.name_matches,
    ) else {
        return;
    };
    let options: Vec<(i64, String)> = match &found {
        FilenameMatch::Ambiguous(ids) => ids.clone(),
        // Correcting: every game whose file name could be this state's.
        FilenameMatch::Unique(_) | FilenameMatch::Unmatched => app
            .saves_states
            .suggestions
            .same_stem
            .get(&record.path)
            .cloned()
            .unwrap_or_default(),
    }
    .into_iter()
    .filter_map(|id| {
        app.library
            .game(id)
            .map(|g| (id, format!("{} · {}", g.title, g.system_name())))
    })
    .collect();
    let remembered = app
        .saves_states
        .state_names
        .states
        .contains_key(&record.path);
    if options.len() < 2 && !remembered && !matches!(found, FilenameMatch::Ambiguous(_)) {
        return;
    }
    if matches!(found, FilenameMatch::Ambiguous(_)) {
        ui.colored_label(
            theme::warning(ui),
            "This state's file name matches more than one game. Choose its game to list it there; you can change this later.",
        );
    }
    let mut chosen = None;
    let mut forget = false;
    ui.horizontal_wrapped(|ui| {
        ui.menu_button("Choose game…", |ui| {
            for (id, label) in &options {
                if ui.button(label).clicked() {
                    chosen = Some(*id);
                    ui.close_menu();
                }
            }
        });
        if remembered && ui.button("Forget my choice").clicked() {
            forget = true;
        }
    });
    if chosen.is_none() && !forget {
        return;
    }
    if app.saves_states.tracking.job.is_some() {
        app.saves_states.step_busy =
            Some("EmuWiz is finishing another save step. Choose again in a moment.".into());
        return;
    }
    let names = &mut app.saves_states.state_names;
    if let Some(id) = chosen {
        names.choose(&record.path, id);
    }
    if forget {
        names.forget(&record.path);
    }
    // The choice applies at once; it is written by the worker.
    let now = names.game_for_listed(&record.path, &name_candidates(&app.library.games));
    app.saves_states
        .name_matches
        .insert(record.path.clone(), now);
    let names = app.saves_states.state_names.clone();
    app.start_save_tracking(super::save_tracking::Job::RememberStateChoices(names));
}

pub(super) const CHEAT_TRACKING_NOTICE: &str = "Cheat-save tracking could not be verified for a Play with cheats session. Saves it wrote are not marked as made with cheats, and are not treated as cheat-free either; they stay playable and their backups are kept.";

/// What dismissing a notice hides: a failed session, or (owner 2026-12-03,
/// no repeated warning) every "made before tracking" note for one game.
pub(super) fn dismiss_key(f: &CheatTrackingFailure) -> String {
    match f.kind {
        CheatTrackingNotice::Failed => f.session.clone(),
        CheatTrackingNotice::MadeBeforeTracking => format!("before-tracking:{}", f.game_sha256),
    }
}

/// The Play with cheats notices to show, newest first: on a game's page only
/// that game's, otherwise all; each failed session, but only the newest
/// "made before tracking" note per game; never a dismissed one.
pub(super) fn cheat_notices<'a>(
    failures: &'a [CheatTrackingFailure],
    dismissed: &std::collections::BTreeSet<String>,
    game: Option<&Game>,
) -> Vec<&'a CheatTrackingFailure> {
    let mut seen = std::collections::BTreeSet::new();
    failures
        .iter()
        .filter(|f| game.is_none_or(|g| failure_belongs_to_game(f, g)))
        .filter(|f| seen.insert(dismiss_key(f)))
        .filter(|f| !dismissed.contains(&dismiss_key(f)))
        .collect()
}

/// The same join as a save's origin: the game's own verified content
/// SHA-256, or its own file when no recorded hash disagrees. No title or
/// file name is used.
pub(super) fn failure_belongs_to_game(failure: &CheatTrackingFailure, game: &Game) -> bool {
    content_belongs_to_game(&failure.game_sha256, &failure.cartridge_path, game)
}

/// Every verified SHA-256 of the game's own bytes: what Play records and
/// a save's origin seals. For a game inside an archive that is the ROM's,
/// never the archive's, so the catalogue's archive hashes never count here,
/// for or against (#1240 review, 2026-12-22).
fn own_content_sha256(game: &Game) -> impl Iterator<Item = &str> {
    use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
    game.verified_content
        .as_ref()
        .and_then(|content| content.sha256.as_deref())
        .into_iter()
        .chain(
            game.archive
                .identity_report
                .as_ref()
                .into_iter()
                .flat_map(|r| r.evidence.iter())
                .filter(|e| {
                    e.kind == IdentityKind::LooseRomSha256 && e.status == IdentityStatus::Verified
                })
                .filter_map(|e| e.value.as_deref()),
        )
}

/// A session's cartridge (its SHA-256 and the file it ran) is this game.
pub(super) fn content_belongs_to_game(
    digest: &str,
    cartridge_path: &std::path::Path,
    game: &Game,
) -> bool {
    let cached: Vec<&str> = own_content_sha256(game).collect();
    if cached.iter().any(|v| !v.eq_ignore_ascii_case(digest)) {
        return false;
    }
    !cached.is_empty() || cartridge_path == game.archive.absolute_path
}

/// "zelda · RetroArch · gambatte · 2026-12-03 11:46 UTC".
pub(super) fn cheat_notice_heading(failure: &CheatTrackingFailure, games: &[Game]) -> String {
    let title = games
        .iter()
        .find(|g| failure_belongs_to_game(failure, g))
        .map(|g| g.title.clone())
        .unwrap_or_else(|| {
            let file = failure
                .cartridge_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{file} (not in the library)")
        });
    let core = failure
        .core
        .file_stem()
        .map(|n| {
            n.to_string_lossy()
                .trim_end_matches("_libretro")
                .to_string()
        })
        .unwrap_or_default();
    let when = super::history_view::format_time(u64::try_from(failure.when).unwrap_or(0));
    format!("{title} · RetroArch · {core} · {when}")
}

fn cheat_tracking_notices(ui: &mut egui::Ui, app: &mut App, game: Option<&Game>) {
    let state = &app.saves_states;
    let shown: Vec<CheatTrackingFailure> =
        cheat_notices(&state.cheat_failures, &state.cheat_tracking_dismissed, game)
            .into_iter()
            .cloned()
            .collect();
    let in_scope: std::collections::BTreeSet<String> = state
        .cheat_failures
        .iter()
        .filter(|f| game.is_none_or(|g| failure_belongs_to_game(f, g)))
        .map(dismiss_key)
        .collect();
    let hidden = in_scope.len() - shown.len();
    if shown.iter().any(|f| f.kind == CheatTrackingNotice::Failed) {
        ui.colored_label(theme::warning(ui), CHEAT_TRACKING_NOTICE);
    }
    let mut dismiss = None;
    for failure in &shown {
        ui.horizontal_wrapped(|ui| {
            ui.strong(cheat_notice_heading(failure, &app.library.games));
            let hover = match failure.kind {
                CheatTrackingNotice::Failed => {
                    "Hides this notice. The session's record is kept, and its saves stay unmarked."
                }
                CheatTrackingNotice::MadeBeforeTracking => {
                    "Hides this note for this game. Nothing about its saves changes."
                }
            };
            if ui.small_button("Dismiss").on_hover_text(hover).clicked() {
                dismiss = Some(dismiss_key(failure));
            }
        });
        match failure.kind {
            CheatTrackingNotice::Failed => {
                ui.label(format!("Why: {}", failure.reason));
            }
            CheatTrackingNotice::MadeBeforeTracking => {
                ui.label(&failure.reason);
            }
        }
    }
    if hidden > 0
        && ui
            .small_button(format!("Show {hidden} dismissed cheat-tracking notice(s)"))
            .clicked()
    {
        for key in in_scope {
            app.saves_states.cheat_tracking_dismissed.remove(&key);
            // Codex on #728: saved like every other preference change.
            app.preferences_dirty = Some(std::time::Instant::now());
        }
    }
    if let Some(key) = dismiss {
        app.saves_states.cheat_tracking_dismissed.insert(key);
        app.preferences_dirty = Some(std::time::Instant::now());
    }
}

/// Inventory warnings split into Play with cheats sessions whose tracking
/// could not be verified (shown in view) and everything else (save locations
/// that could not be fully checked, shown under the details).
pub(super) fn split_cheat_tracking(warnings: &[String]) -> (Vec<String>, Vec<String>) {
    warnings.iter().cloned().partition(|w| {
        // Codex on #728: a save made before tracking has its own note and
        // is never a save-location warning.
        w.contains(archivefs_core::sram_provenance::CHEAT_TRACKING_UNVERIFIED)
            || w.contains(archivefs_core::sram_provenance::CHEAT_TRACKING_BEFORE_TRACKING)
    })
}

/// A serial-matched card save is shown, never acted on from the game page.
fn serial_match_note(ui: &mut egui::Ui) {
    ui.strong(MATCHED_BY_SAVE_SERIAL);
    ui.label(
        egui::RichText::new(
            "The save's own product code matches this game's verified serial. It is not a confirmed identity. Back up or restore it through its memory card in the full Saves list.",
        )
        .color(theme::muted(ui)),
    );
}

/// A small button with its icon at the left (the page's one-line action row).
/// The Save Centre's one row of tool buttons.
fn centre_buttons(ui: &mut egui::Ui, app: &mut App, save_editor_primary: bool) {
    if icon_button(ui, NavIcon::Pencil, "Save Editor", save_editor_primary).clicked() {
        app.go(Route::Tool(super::routes::ToolPage::SaveEditor));
    }
    if icon_button(ui, NavIcon::Card, "Memory Cards", false).clicked() {
        app.go(Route::Tool(super::routes::ToolPage::MemoryCards));
    }
    if icon_button(ui, NavIcon::Disk, "PS2 Save Vault", false)
        .on_hover_text(SAVE_VAULT_PURPOSE)
        .clicked()
    {
        app.saves_states.vault_open = true;
    }
    if icon_button(ui, NavIcon::Folder, "Save Manager", false)
        .on_hover_text(super::routes::ToolPage::SaveManager.purpose())
        .clicked()
    {
        app.go(Route::Tool(super::routes::ToolPage::SaveManager));
    }
    if icon_button(ui, NavIcon::Gear, "Emulator Setup", false).clicked() {
        app.go(Route::Section(Section::Emulators));
    }
}

fn icon_button(ui: &mut egui::Ui, icon: NavIcon, label: &str, primary: bool) -> egui::Response {
    use crate::ui::{page_kit, theme::blue};
    let fill = if primary {
        blue::PRIMARY_ACTION
    } else {
        blue::RAISED_SURFACE
    };
    // A button that does not fit the rest of the line starts the next one:
    // left to the layout it was squeezed into the few pixels left and was
    // cut off by the page edge ("Emulator Setup" at 1280 px).
    if ui.layout().main_wrap() {
        let text_width = ui
            .painter()
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(page_kit::BODY),
                blue::PRIMARY_TEXT,
            )
            .size()
            .x;
        if ui.available_size_before_wrap().x < text_width + 2.0 * ICON_BUTTON_PADDING {
            ui.end_row();
        }
    }
    // The text stays exactly the label (screen readers and tests read it);
    // the side padding leaves room for the painted icon at the left: icon
    // from 10 to 26 px, text from 34 px (it lay on the first letter).
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x = ICON_BUTTON_PADDING;
            ui.add(
                egui::Button::new(egui::RichText::new(label).size(page_kit::BODY))
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0_f32, blue::BORDER_STRONG))
                    .corner_radius(10)
                    .min_size(egui::vec2(0.0, 40.0)),
            )
        })
        .inner;
    super::nav_groups::paint_icon(
        ui.painter(),
        icon,
        icon_slot(response.rect),
        blue::PRIMARY_TEXT,
    );
    response
}

/// Below this page width the Save Centre's tool buttons go into one menu:
/// laid out in full they would wrap onto several rows (about 900 px wide).
const NARROW_TOOL_ROW: f32 = 700.0;

/// Side padding of an icon button: the text starts this far in.
const ICON_BUTTON_PADDING: f32 = 34.0;

/// Where an icon button's icon is painted: 16 px, ending 8 px before the
/// text.
fn icon_slot(button: egui::Rect) -> egui::Rect {
    egui::Rect::from_center_size(
        egui::pos2(button.left() + 18.0, button.center().y),
        egui::vec2(16.0, 16.0),
    )
}

/// A small square icon button; the name is its hover text.
fn icon_only_button(ui: &mut egui::Ui, icon: NavIcon, hover: &str) -> egui::Response {
    use crate::ui::theme::blue;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
    let fill = if response.hovered() {
        blue::BORDER_STRONG
    } else {
        blue::RAISED_SURFACE
    };
    ui.painter().rect_filled(rect, 10, fill);
    super::nav_groups::paint_icon(
        ui.painter(),
        icon,
        egui::Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0)),
        blue::PRIMARY_TEXT,
    );
    response.on_hover_text(hover)
}

/// Game-page snapshot status: last result and unreadable snapshot entries.
/// The three real counts, side by side where they fit.
fn count_tiles(ui: &mut egui::Ui, saves: usize, states: usize, cards: usize) {
    use crate::ui::{neon, page_kit, theme::blue};
    let tiles = [
        (saves, "game saves", blue::CYAN),
        (states, "save states", blue::VIOLET),
        (cards, "memory cards", blue::MAGENTA),
    ];
    let columns = page_kit::columns_for(ui.available_width(), 180.0).min(3);
    ui.columns(columns, |cells| {
        for (i, (count, what, accent)) in tiles.into_iter().enumerate() {
            neon::stat_tile(
                &mut cells[i % columns],
                &|painter, rect, colour| {
                    painter.circle_stroke(rect.center(), 9.0, egui::Stroke::new(2.0_f32, colour));
                },
                &count.to_string(),
                what,
                accent,
            );
        }
    });
    ui.add_space(8.0);
}

fn snapshot_overview(ui: &mut egui::Ui, panel: &super::save_snapshots::SnapshotPanelState) {
    if let Some((ok, message)) = &panel.feedback {
        ui.colored_label(
            if *ok {
                theme::success(ui)
            } else {
                theme::warning(ui)
            },
            message,
        );
    }
    if let Some(report) = &panel.report
        && !report.warnings.is_empty()
    {
        ui.collapsing("Some snapshots could not be read", |ui| {
            ui.label("They were left exactly as they are.");
            for warning in &report.warnings {
                ui.label(warning);
            }
        });
    }
}

fn summary(ui: &mut egui::Ui, records: &[&PersistentStateRecord]) {
    let count = |kind| {
        records
            .iter()
            .filter(|record| record.state_type == kind)
            .count()
    };
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, value, detail) in [
                (
                    "Save data",
                    count(PersistentStateType::NativeSave),
                    "normal progress / Savedata",
                ),
                (
                    "Save states",
                    count(PersistentStateType::SaveState),
                    "emulator snapshots",
                ),
                (
                    "Memory cards",
                    count(PersistentStateType::MemoryCard),
                    "container storage",
                ),
                ("Backups", 0, "no backup records in this inventory"),
            ] {
                ui.vertical(|ui| {
                    ui.strong(format!("{value} {label}"));
                    ui.label(egui::RichText::new(detail).color(theme::muted(ui)).small());
                });
            }
        });
    });
}

/// Why a record is listed on a game's Saves & States page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GameAssociation {
    /// The existing verified join ([`record_belongs_to_game`]).
    Confirmed,
    /// A PS1 memory-card save whose own product code equals this game's
    /// verified PS1 serial, and no other library game's.  Display only: the
    /// save's identity stays a candidate, and it never authorises snapshots,
    /// restores, overwrites or deletions (those stay on the card).
    MatchedBySaveSerial,
    /// An existing RetroArch save state whose file name is this game's, and
    /// no other game's (or the person chose this game for it). A hint, never
    /// identity: backups and restores of it are always Try restore.
    MatchedByFilename,
    /// A save state written while EmuWiz ran a game with this game's
    /// verified contents (the same file or a copy). Treated exactly as
    /// `MatchedByFilename` (Try restore only); only its label differs.
    SameGameContents,
}

pub(super) const SAME_GAME_CONTENTS: &str = "Same game contents";
pub(super) const MATCHED_BY_SAVE_SERIAL: &str = "Matched by save serial";
pub(super) const MATCHED_BY_FILENAME: &str = "Matched by filename";

pub(super) fn name_candidates(
    library: &[Game],
) -> Vec<archivefs_core::save_library::state_names::Candidate> {
    library
        .iter()
        .map(
            |game| archivefs_core::save_library::state_names::Candidate {
                id: game.archive.id,
                content: game.archive.absolute_path.clone(),
                // Member names arrive with the shared archive-member resolver.
                members: Vec::new(),
            },
        )
        .collect()
}

/// Adds each archive game's member name (as the library saved it) so a state
/// named after the file inside the archive finds its game. Loose files add
/// nothing: their name is already the game's own.
pub(super) fn fill_member_names(
    games: &mut [archivefs_core::save_library::state_names::Candidate],
    keys: &std::collections::HashMap<i64, archivefs_core::StoredMemberKey>,
) {
    for game in games {
        if let Some(stored) = keys.get(&game.id)
            && stored.scope == archivefs_core::MemberKeyScope::ArchiveMember
            && !game.members.contains(&stored.key.member_name)
        {
            game.members.push(stored.key.member_name.clone());
        }
    }
}

/// For an existing RetroArch save state with no recorded identity: the game
/// its file name (or the person's remembered choice) points to. Tests only:
/// it builds a candidate for every library game, so the page never calls it.
#[cfg(test)]
pub(super) fn state_name_match(
    record: &PersistentStateRecord,
    library: &[Game],
    names: &archivefs_core::save_library::state_names::Associations,
) -> Option<archivefs_core::save_library::state_names::FilenameMatch> {
    // The record is one an inventory listed, so nothing is read from the
    // filesystem here (this runs while the page is drawn).
    matched_by_name(record).then(|| names.game_for_listed(&record.path, &name_candidates(library)))
}

/// A state's file-name match, as the inventory worker found it. A record it
/// did not match has none here ("not known yet"): working it out on the
/// window thread built a candidate for every library game, per save and per
/// frame (the dev.10.3 hang; again with the kept last check, review C B1).
pub(super) fn listed_name_match(
    record: &PersistentStateRecord,
    _library: &[Game],
    _names: &archivefs_core::save_library::state_names::Associations,
    found: &NameMatches,
) -> Option<archivefs_core::save_library::state_names::FilenameMatch> {
    found
        .get(&record.path)
        .filter(|_| matched_by_name(record))
        .cloned()
}

/// The association, if any, that lists `record` on `game`'s page.
#[cfg(test)]
pub(super) fn game_association(
    record: &PersistentStateRecord,
    game: &Game,
    library: &[Game],
    names: &archivefs_core::save_library::state_names::Associations,
) -> Option<GameAssociation> {
    // What the worker would have found for this record.
    let found: NameMatches = state_name_match(record, library, names)
        .map(|found| (record.path.clone(), found))
        .into_iter()
        .collect();
    game_association_listed(record, game, library, names, &found, None)
}

/// As [`game_association`], taking a state's file-name match from what the
/// inventory worker already found (`found`). The page asks this for every
/// listed save several times a frame; working the match out afresh built a
/// candidate for every library game each time (the dev.10.3 Saves page hang).
pub(super) fn game_association_listed(
    record: &PersistentStateRecord,
    game: &Game,
    library: &[Game],
    names: &archivefs_core::save_library::state_names::Associations,
    found: &NameMatches,
    ps1_unique: Option<&Ps1Unique>,
) -> Option<GameAssociation> {
    use archivefs_core::save_library::state_names::FilenameMatch;
    if record_belongs_to_game(record, game) {
        Some(GameAssociation::Confirmed)
    } else if ps1_card_save_serial_matches(record, game, library, ps1_unique) {
        Some(GameAssociation::MatchedBySaveSerial)
    } else if listed_name_match(record, library, names, found)
        == Some(FilenameMatch::Unique(game.archive.id))
    {
        Some(GameAssociation::MatchedByFilename)
    } else if written_while_emuwiz_ran(record, game) {
        Some(GameAssociation::SameGameContents)
    } else {
        None
    }
}

impl GameAssociation {
    /// Named or written like this game's, never proven: listed, backed up
    /// without identity, Try restore only; a battery save gets no backups.
    pub(super) fn uncertain(self) -> bool {
        matches!(self, Self::MatchedByFilename | Self::SameGameContents)
    }
}

/// The saves whose snapshots the page loads for `game`: every save tied to
/// it, plus each RetroArch save state listed by its file name (owner
/// 2026-12-02: backed up without identity, always Try restore). Serial
/// matches are display-only and never a target; a battery save matched only
/// by name is not one either (its backups are an open owner question).
pub(super) fn history_targets(
    records: &[&PersistentStateRecord],
    game: &Game,
    library: &[Game],
    names: &archivefs_core::save_library::state_names::Associations,
    found: &NameMatches,
    ps1_unique: Option<&Ps1Unique>,
) -> Vec<super::save_snapshots::SnapshotTarget> {
    records
        .iter()
        .filter_map(|record| {
            match game_association_listed(record, game, library, names, found, ps1_unique)? {
                GameAssociation::Confirmed => {
                    super::save_snapshots::snapshot_target(record, game).ok()
                }
                kind if kind.uncertain() && record.state_type == PersistentStateType::SaveState => {
                    Some(super::save_snapshots::filename_target(record, game))
                }
                _ => None,
            }
        })
        .collect()
}

/// The battery saves listed under `game` only by their file name: their
/// drive is checked with the history job, and they get the copy to this
/// computer on a network drive, never a snapshot (owner question open).
pub(super) fn untied_battery_saves(
    records: &[&PersistentStateRecord],
    game: &Game,
    library: &[Game],
    names: &archivefs_core::save_library::state_names::Associations,
    found: &NameMatches,
    ps1_unique: Option<&Ps1Unique>,
) -> Vec<(StateEmulator, std::path::PathBuf)> {
    records
        .iter()
        .filter(|record| {
            record.state_type == PersistentStateType::NativeSave
                && game_association_listed(record, game, library, names, found, ps1_unique)
                    .is_some_and(GameAssociation::uncertain)
        })
        .map(|record| (record.emulator, record.path.clone()))
        .collect()
}

/// A state named like this game's and written while EmuWiz ran this game
/// (its verified key is in the run record). Still a file-name match: listed
/// here, backed up without identity, always Try restore.
///
/// The game's key is what Play recorded: the SHA-256 of the game's own
/// bytes (the ROM's inside a zip), from its catalogue match or a verified
/// identity report. A game verified only by its catalogue has no report
/// (real run 2026-12-22: the state stayed off its game's page), so both
/// count, and any disagreeing key refuses the match.
///
/// A game with no SHA-256 of its own bytes (a loose file its catalogue
/// matched on SHA-1) is matched by the SHA-1 Play read with the key, in the
/// same read, once this version has played it. Not listed (known limit): a
/// zip whose catalogue lists no SHA-256 for its ROM, and such a loose game
/// until it is played once with this version.
fn written_while_emuwiz_ran(record: &PersistentStateRecord, game: &Game) -> bool {
    use archivefs_core::save_library::state_origin::{run_candidate_key, run_candidate_sha1};
    let Some(key) = run_candidate_key(record) else {
        return false;
    };
    let known: Vec<&str> = own_content_sha256(game).collect();
    if !known.is_empty() {
        return known.iter().all(|v| v.eq_ignore_ascii_case(key));
    }
    let own_sha1 = game
        .verified_content
        .as_ref()
        .and_then(|c| c.sha1.as_deref());
    match (run_candidate_sha1(record), own_sha1) {
        (Some(played), Some(own)) => played.eq_ignore_ascii_case(own),
        _ => false,
    }
}

/// The game is known only by a SHA-1 of its own bytes, and is a loose
/// cartridge file small enough for Play to read that SHA-1 with the game's
/// key afterwards (`archivefs_core::save_library::state_origin::game_sha1_of`): only then can one Play
/// list its earlier states. A ZIP, a disc or a larger file never gets one.
fn known_only_by_sha1(game: &Game) -> bool {
    use archivefs_core::game_identity::{
        IdentityPlatform, MAX_LOOSE_ROM_BYTES, supported_loose_rom_format,
    };
    use archivefs_core::zip_cartridge_select::is_loose_cartridge_platform;
    let platform = IdentityPlatform::from_catalogue(Some(&game.platform));
    let loose_cartridge = game.archive.archive_kind == "direct_game_image"
        && is_loose_cartridge_platform(platform)
        && supported_loose_rom_format(&game.archive.absolute_path, platform).is_some()
        && game
            .archive
            .size_bytes
            .is_some_and(|size| size <= MAX_LOOSE_ROM_BYTES);
    loose_cartridge
        && own_content_sha256(game).next().is_none()
        && game
            .verified_content
            .as_ref()
            .is_some_and(|content| content.sha1.is_some())
}

fn verified_ps1_serials(game: &Game) -> impl Iterator<Item = &str> {
    use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
    game.archive
        .identity_report
        .iter()
        .flat_map(|report| report.evidence.iter())
        .filter(|e| e.kind == IdentityKind::Ps1Serial && e.status == IdentityStatus::Verified)
        .filter_map(|e| e.value.as_deref())
}

/// A card entry's single PS1 serial: present, a candidate (never already
/// verified, never missing), and not contradicted by a second value.
fn ps1_card_save_serial(record: &PersistentStateRecord) -> Option<&str> {
    use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
    if record.state_type != PersistentStateType::NativeSave || record.container_path.is_none() {
        return None;
    }
    let mut serials = record
        .game_identity
        .iter()
        .filter(|e| e.kind == IdentityKind::Ps1Serial && e.status == IdentityStatus::Candidate)
        .filter_map(|e| e.value.as_deref().map(str::trim))
        .filter(|value| !value.is_empty());
    let serial = serials.next()?;
    serials
        .all(|other| other.eq_ignore_ascii_case(serial))
        .then_some(serial)
}

fn ps1_card_save_serial_matches(
    record: &PersistentStateRecord,
    game: &Game,
    library: &[Game],
    ps1_unique: Option<&Ps1Unique>,
) -> bool {
    let Some(serial) = ps1_card_save_serial(record) else {
        return false;
    };
    if !verified_ps1_serials(game).any(|value| value.eq_ignore_ascii_case(serial)) {
        return false;
    }
    match ps1_unique {
        // Worked out once for this game and library (the page asks for
        // every listed save several times a frame).
        Some(unique) => unique.contains(&serial.to_ascii_uppercase()),
        None => claimed_once(library, serial),
    }
}

/// Exactly one library game may claim the serial; two (duplicate rows,
/// regional twins sharing a code) leave the save in the full list only.
fn claimed_once(library: &[Game], serial: &str) -> bool {
    library
        .iter()
        .filter(|candidate| {
            verified_ps1_serials(candidate).any(|value| value.eq_ignore_ascii_case(serial))
        })
        .take(2)
        .count()
        == 1
}

/// The selected game's verified PS1 serials that no other library game
/// claims, in capitals: what [`claimed_once`] says for each, worked out with
/// one walk over the library instead of one per listed save and frame.
pub(super) type Ps1Unique = std::collections::BTreeSet<String>;

pub(super) fn ps1_unique_serials(game: &Game, library: &[Game]) -> Ps1Unique {
    let own: std::collections::BTreeSet<String> = verified_ps1_serials(game)
        .map(str::to_ascii_uppercase)
        .collect();
    if own.is_empty() {
        return Ps1Unique::new();
    }
    let mut claims: std::collections::BTreeMap<&str, u8> = std::collections::BTreeMap::new();
    for candidate in library {
        // A game counts once per serial, however often it lists it.
        let mut counted = std::collections::BTreeSet::new();
        for value in verified_ps1_serials(candidate) {
            let upper = value.to_ascii_uppercase();
            if let Some(serial) = own.get(&upper)
                && counted.insert(serial.as_str())
            {
                *claims.entry(serial.as_str()).or_default() += 1;
            }
        }
    }
    own.iter()
        .filter(|serial| claims.get(serial.as_str()) == Some(&1))
        .cloned()
        .collect()
}

/// The label and hover text for a save written during an observed Play with
/// cheats session. Definitive only while the origin is Associated (these
/// exact bytes were witnessed); once the save has changed since, it says so
/// in the past tense and never claims the current bytes were witnessed.
fn cheat_label(
    origin: &archivefs_core::sram_provenance::SramOrigin,
) -> Option<(&'static str, &'static str)> {
    use archivefs_core::sram_provenance::OriginState;
    if !origin.made_with_cheats {
        return None;
    }
    Some(match origin.state {
        OriginState::Associated => (
            "Made with cheats",
            "Written during an observed Play with cheats session, after the save was backed up. The save as it was before cheats is kept under Backups taken before cheats.",
        ),
        OriginState::NeedsReview => (
            "Was made with cheats; this save has changed since",
            "A Play with cheats session wrote an earlier version of this save. The file has changed since, so EmuWiz cannot say whether the current save holds cheat progress. The save as it was before cheats is kept under Backups taken before cheats.",
        ),
    })
}

pub(super) fn record_belongs_to_game(record: &PersistentStateRecord, game: &Game) -> bool {
    if record.state_type == PersistentStateType::NativeSave
        && record.emulator == StateEmulator::RetroArch
        && let Some(origin) = record.sram_origin.as_ref()
    {
        // The worker revalidated the sealed content digest and exact path.
        // No UI title or filename participates in this join.
        use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
        let gold = &origin.context.cartridge_identity;
        let digest = origin.context.cartridge.sha256.as_str();
        // A DAT-only library row need not cache SHA256. The authority is
        // current, sealed Gold byte evidence from the inventory worker.
        // Any redundant strong cache evidence still refuses disagreement.
        let mut cached = own_content_sha256(game);
        return origin.state == archivefs_core::sram_provenance::OriginState::Associated
            && gold.kind == IdentityKind::LooseRomSha256
            && gold.status == IdentityStatus::Verified
            && gold.value.as_deref() == Some(digest)
            && !game.inspection_incomplete
            && cached.all(|value| value == digest)
            && origin.context.cartridge.path == game.archive.absolute_path;
    }
    let Some(report) = game.archive.identity_report.as_ref() else {
        return false;
    };
    if record.state_type == PersistentStateType::SaveState {
        return archivefs_core::save_state_compatibility::same_game(
            &record.game_identity,
            &report.evidence,
        );
    }
    // Preserve main's ordinary-save association and management behavior.
    report.evidence.iter().any(|game_identity| {
        game_identity.status == archivefs_core::game_identity::IdentityStatus::Verified
            && game_identity.value.is_some()
            && record.game_identity.iter().any(|record_identity| {
                record_identity.status == archivefs_core::game_identity::IdentityStatus::Verified
                    && record_identity.kind == game_identity.kind
                    && record_identity.value == game_identity.value
            })
    })
}

fn compatibility_label(record: &PersistentStateRecord) -> (&'static str, StatusTone) {
    if record.state_type == PersistentStateType::SaveState {
        return ("Unknown", StatusTone::Warning);
    }
    // The console's own storage is shown so nothing goes missing, but it is
    // never restored from here: "compatibility" means nothing for it.
    if record.state_type == PersistentStateType::NandOrVirtualDisk {
        return ("Restore not offered", StatusTone::Info);
    }
    // A save inside a memory card goes back with its card (PCSX2: Restore a
    // save folder on the card's row), never from its own row. Its "validated
    // card entry" note is the inventory's record of it, not a problem
    // (owner 2026-12-26: every such save read "Restore unavailable").
    if record.state_type == PersistentStateType::NativeSave && record.container_path.is_some() {
        return ("Restore not offered", StatusTone::Info);
    }
    if !record.warnings.is_empty() || record.portability_class == PortabilityClass::DoNotTouch {
        ("Restore unavailable", StatusTone::Warning)
    } else {
        match record.portability_class {
            PortabilityClass::SafeToCopy => ("Ready to preview", StatusTone::Success),
            PortabilityClass::CopyWithMetadata => ("Backup required", StatusTone::Warning),
            PortabilityClass::VersionBound | PortabilityClass::EmulatorBound => {
                ("Compatibility needs review", StatusTone::Warning)
            }
            PortabilityClass::NeedsReview => ("Compatibility unknown", StatusTone::Warning),
            PortabilityClass::DoNotTouch => ("Restore unavailable", StatusTone::Warning),
        }
    }
}

/// A plain name for a console's own file, so an ordinary person can tell what
/// "SYSCONF" or "SRAM" is. The file name is still shown beside it.
fn system_storage_name(path: &std::path::Path) -> &'static str {
    let lower = |c: std::path::Component<'_>| c.as_os_str().to_string_lossy().to_ascii_lowercase();
    let parts: Vec<String> = path.components().map(lower).collect();
    let name = parts.last().map(String::as_str).unwrap_or("");
    let under = |folder: &str| parts.iter().any(|p| p == folder);
    match name {
        "sram.raw" => "GameCube clock and settings",
        "sysconf" => "Wii system settings",
        "fst.bin" => "Wii file list",
        _ if under("shared2") => "Wii shared system data",
        _ if under("wii") && under("title") => "Wii system software data",
        _ if under("wii") => "Wii system files",
        _ if under("gc") => "GameCube system files",
        _ => "Console system storage",
    }
}

fn filter_matches(record: &PersistentStateRecord, filter: Filter) -> bool {
    match filter {
        Filter::All => true,
        Filter::GameSaves => record.state_type == PersistentStateType::NativeSave,
        Filter::MemoryCards => record.state_type == PersistentStateType::MemoryCard,
        Filter::SaveStates => record.state_type == PersistentStateType::SaveState,
        Filter::SystemStorage => record.state_type == PersistentStateType::NandOrVirtualDisk,
        Filter::NeedsAttention => {
            !record.warnings.is_empty()
                || matches!(
                    record.portability_class,
                    PortabilityClass::NeedsReview | PortabilityClass::DoNotTouch
                )
        }
    }
}

fn record_matches(record: &PersistentStateRecord, search: &str) -> bool {
    record
        .path
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains(search)
        || record
            .emulator
            .as_str()
            .to_ascii_lowercase()
            .contains(search)
        || record.game_identity.iter().any(|identity| {
            identity
                .value
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains(search)
        })
}

/// A save, save state or memory card as a player reads it: the game's cover
/// (or the emulator's icon), the game's name, who keeps it and when it last
/// changed, with one plain line on what it is and its status. Paths, hashes
/// and the long reasons are under Advanced. The actions that change anything
/// (restore, back up, undo) are the existing ones drawn under the row.
fn record_card(ui: &mut egui::Ui, record: &PersistentStateRecord, row: RowContext<'_>) {
    use super::save_centre_rows::{SaveKind, card_save_name, date_label};
    let (restore_state, tone) = compatibility_label(record);
    let kind = SaveKind::of(record);
    let system_file = (kind == SaveKind::SystemStorage && row.game.is_none())
        .then(|| {
            record
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .flatten();
    let title = row.game.map_or_else(
        || {
            if system_file.is_some() {
                return system_storage_name(&record.path).to_string();
            }
            if kind == SaveKind::SaveOnCard
                && let Some(name) = card_save_name(record)
            {
                return name.to_string();
            }
            record
                .path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .filter(|stem| !stem.is_empty())
                .unwrap_or_else(|| kind.heading().to_string())
        },
        |game| game.title.clone(),
    );
    let mut subtitle = vec![
        record.emulator.as_str().to_string(),
        kind.heading().to_string(),
    ];
    if let Some(file) = system_file {
        subtitle.push(file);
    }
    // Which card holds it: the card's own row is listed beside it.
    if kind == SaveKind::SaveOnCard
        && let Some(card) = record
            .container_path
            .as_ref()
            .and_then(|card| card.file_name())
    {
        subtitle.push(format!("on {}", card.to_string_lossy()));
    }
    if let Some(date) = date_label(row.modified, record, row.now) {
        subtitle.push(date);
    }
    use crate::ui::page_kit::{self, Chip};
    page_kit::card_frame(ui, |ui| {
        ui.horizontal_top(|ui| {
            let side = 84.0;
            match row.game {
                Some(game) => {
                    save_cover(ui, row.artwork, game.id, egui::vec2(side * 0.75, side));
                }
                None => {
                    // A memory card with no game to show is drawn as the card
                    // it is (where the emulator has one kind only).
                    // RetroArch keeps cards of several consoles: the worker read
                    // the card's header; a card it could not tell gets the
                    // neutral card picture, never a guess.
                    let card_look = (kind == SaveKind::MemoryCard)
                        .then(|| {
                            super::card_picture::CardLook::for_emulator(record.emulator).or_else(
                                || {
                                    (record.emulator == StateEmulator::RetroArch).then(|| {
                                        row.card_look
                                            .unwrap_or(super::card_picture::CardLook::Other)
                                    })
                                },
                            )
                        })
                        .flatten();
                    if let Some(look) = card_look {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
                        super::card_picture::paint(ui.painter(), rect, look);
                        if look == super::card_picture::CardLook::Other {
                            response.on_hover_text(if row.card_check_pending {
                                "This list is from your last check. The card's console is \
                                 shown when it has been looked at again."
                            } else {
                                "EmuWiz cannot tell which console this card is for from the \
                                 card itself, so it shows a plain memory card."
                            });
                        } else {
                            response.on_hover_text(look.label());
                        }
                    } else if let Some(platform) = emulator_platform_artwork(record.emulator) {
                        row.imagery.platform_icon(ui, platform, side);
                    }
                }
            }
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(&title)
                            .size(page_kit::H3)
                            .strong()
                            .color(crate::ui::theme::blue::PRIMARY_TEXT),
                    );
                    page_kit::status_chip(
                        ui,
                        restore_state,
                        match tone {
                            StatusTone::Success => Chip::Good,
                            StatusTone::Warning => Chip::Attention,
                            StatusTone::Blocked => Chip::Problem,
                            _ => Chip::Neutral,
                        },
                    );
                });
                ui.label(
                    egui::RichText::new(subtitle.join("  ·  "))
                        .size(page_kit::SMALL)
                        .color(crate::ui::theme::blue::SECONDARY_TEXT),
                );
                ui.label(egui::RichText::new(kind.description()).size(page_kit::BODY));
                if kind == SaveKind::SaveOnCard && row.card_needs_review {
                    ui.colored_label(theme::warning(ui), CARD_NEEDS_REVIEW);
                }
                // A save the player confirmed is theirs to vouch for: its card
                // says so (below) instead of "Not matched" (real run 2026-12-22).
                let confirmed_by_player = record
                    .sram_origin
                    .as_ref()
                    .is_some_and(|origin| origin.adopted.is_some());
                if shows_not_matched(row.game.is_some(), confirmed_by_player, row.listed_as)
                    && matches!(kind, SaveKind::GameSave | SaveKind::SaveState)
                {
                    ui.colored_label(theme::warning(ui), NOT_MATCHED)
                        .on_hover_text(NOT_MATCHED_WHY);
                    if let Some(hint) = row.hint {
                        super::save_content_hints::show(ui, hint);
                    }
                }
                if let Some(origin) = record.sram_origin.as_ref() {
                    let (label, good) = match origin.state {
                        _ if origin.adopted.is_some() => {
                            (adopted_card_line(&origin.context.cartridge.path), true)
                        }
                        archivefs_core::sram_provenance::OriginState::Associated => {
                            ("EmuWiz watched this game write it".to_string(), true)
                        }
                        archivefs_core::sram_provenance::OriginState::NeedsReview => (
                            "Needs a look: what tied it to its game has changed".to_string(),
                            false,
                        ),
                    };
                    let colour = if good {
                        theme::muted(ui)
                    } else {
                        theme::warning(ui)
                    };
                    ui.label(egui::RichText::new(label).color(colour));
                    if let Some((label, hover)) = cheat_label(origin) {
                        ui.colored_label(theme::warning(ui), label)
                            .on_hover_text(hover);
                    }
                }
                if matches!(
                    record.portability_class,
                    PortabilityClass::VersionBound | PortabilityClass::EmulatorBound
                ) {
                    ui.label("Check the emulator, version and profile before considering restore.");
                }
            });
        });
        page_kit::advanced_section(ui, ("save-row-advanced", &record.path), |ui| {
            ui.label(format!("Path: {}", record.path.display()));
            ui.label(format!(
                "State type: {}",
                if kind == SaveKind::SaveOnCard {
                    kind.heading()
                } else {
                    state_type_label(record.state_type)
                }
            ));
            ui.label(format!(
                "Portability: {}",
                portability_label(record.portability_class)
            ));
            ui.label(format!("Size: {} bytes", record.size_bytes));
            ui.label(&record.provenance);
            if let Some(version) = &record.emulator_version {
                ui.label(format!("Emulator version: {version}"));
            }
            if let Some(origin) = &record.sram_origin {
                let seen = if origin.adopted.is_some() {
                    "When you confirmed"
                } else {
                    "Observed"
                };
                ui.label(archivefs_core::sram_provenance::plain_origin_explanation(
                    &origin.explanation,
                ));
                ui.label(format!(
                    "{}: {}",
                    if origin.adopted.is_some() {
                        "Game you confirmed it for (SHA-256)"
                    } else {
                        "Game file confirmed (SHA-256)"
                    },
                    origin.context.cartridge.sha256
                ));
                ui.label(format!(
                    "{seen}, installation: {}",
                    origin.context.executable.path.display()
                ));
                ui.label(format!(
                    "{seen}, core: {} · SHA-256 {}",
                    origin.context.core.path.display(),
                    origin.context.core.sha256
                ));
                ui.label(format!(
                    "Settings scope: {} · session {}",
                    origin.context.scope.configuration.path.display(),
                    origin.session
                ));
            } else if !record.game_identity.is_empty() {
                ui.label(format!(
                    "Game identity: {}",
                    record
                        .game_identity
                        .iter()
                        .filter_map(|i| i.value.as_deref())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            for warning in &record.warnings {
                ui.label(warning);
            }
            super::save_state_guidance::show(ui, record, row.state_target);
        });
    });
}

/// What a row needs besides the record: the game it was matched to, when it
/// last changed, "now", and the picture caches.
pub(super) struct RowContext<'a> {
    /// How the open game's page lists this save, when it is a game's page.
    pub listed_as: Option<GameAssociation>,
    pub game: Option<&'a super::save_centre_rows::RowGame>,
    pub hint: Option<&'a super::save_content_hints::ContentHint>,
    pub modified: &'a super::save_centre_rows::Modified,
    /// The card's console, when the worker could tell it from the header.
    pub card_look: Option<super::card_picture::CardLook>,
    /// The list shown is the kept last check: no card has been looked at yet
    /// in this session, so a plain card there says nothing about the console.
    pub card_check_pending: bool,
    pub now: i64,
    pub imagery: &'a mut super::imagery::Imagery,
    pub artwork: &'a mut super::artwork::Artwork,
    /// The open game's Launch selection, for a save state's compatibility
    /// details (under Advanced: owner 2026-12-26, the block was repeated in
    /// full under every state).
    pub state_target: Option<&'a super::save_state_guidance::Context>,
    /// A save inside a card whose own check found a problem.
    pub card_needs_review: bool,
}

/// The game's cover from local artwork only (never a provider request), or
/// a plain panel when there is none. Off-screen covers are not requested.
fn save_cover(
    ui: &mut egui::Ui,
    artwork: &mut super::artwork::Artwork,
    game: i64,
    size: egui::Vec2,
) {
    use super::artwork::Picture;
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.painter().rect_filled(rect, 6.0, theme::deep_fill(ui));
    let key = artwork.request_local(game, super::media_sources::Kind::Cover);
    if let Some(Picture::Ready { texture, .. }) = artwork.pictures.get(&key) {
        let natural = texture.size_vec2();
        let factor = (size.x / natural.x).min(size.y / natural.y);
        ui.painter().image(
            texture.id(),
            egui::Rect::from_center_size(rect.center(), natural * factor),
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
}

fn emulator_platform_artwork(emulator: StateEmulator) -> Option<&'static str> {
    match emulator {
        StateEmulator::DuckStation => Some("PSX"),
        StateEmulator::Pcsx2 => Some("PS2"),
        StateEmulator::Ppsspp => Some("PSP"),
        StateEmulator::Dolphin => Some("GameCube"),
        StateEmulator::Rpcs3 => Some("PS3"),
        StateEmulator::RetroArch
        | StateEmulator::Flycast
        | StateEmulator::Mame
        | StateEmulator::Hatari
        | StateEmulator::FsUae
        | StateEmulator::Xemu
        | StateEmulator::Xenia
        | StateEmulator::Cemu
        | StateEmulator::Vita3k
        | StateEmulator::Snes9x
        | StateEmulator::Unknown => None,
    }
}

fn state_type_label(value: PersistentStateType) -> &'static str {
    match value {
        PersistentStateType::NativeSave => "Game save",
        PersistentStateType::MemoryCard => "Memory card",
        PersistentStateType::SaveState => "Save state",
        PersistentStateType::NandOrVirtualDisk => "System storage",
        PersistentStateType::ConfigBoundState => "Emulator settings/state",
        PersistentStateType::CloudManaged => "Managed externally",
        PersistentStateType::Unknown => "Unknown state",
    }
}

fn portability_label(value: PortabilityClass) -> &'static str {
    match value {
        PortabilityClass::SafeToCopy => "Safe to back up",
        PortabilityClass::CopyWithMetadata => "Back up with emulator/game details",
        PortabilityClass::VersionBound => "Keep with this emulator version",
        PortabilityClass::EmulatorBound => "Tied to this emulator",
        PortabilityClass::NeedsReview => "Needs review",
        PortabilityClass::DoNotTouch => "Do not restore automatically",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// dev.10.3 Saves page hang: the page asked for each listed save's
    /// file-name match several times a frame and, each time, built a
    /// candidate for every library game. The page must use the worker's
    /// answer: here the worker's answer (Unique(7)) differs from what a fresh
    /// look at the library would give (no game is named like the save), so
    /// the old per-frame recomputation fails this.
    /// dev.10.6: a battery save listed only by its file name is checked for
    /// its drive and nothing more: never a snapshot target, never tied.
    #[test]
    fn a_battery_save_matched_by_name_is_only_checked_never_made_the_games() {
        use archivefs_core::save_library::state_names::FilenameMatch;
        let mut state = record_at("/saves/Some Game.state1");
        state.emulator = StateEmulator::RetroArch;
        state.state_type = PersistentStateType::SaveState;
        let mut battery = record_at("/saves/Some Game.srm");
        battery.emulator = StateEmulator::RetroArch;
        battery.state_type = PersistentStateType::NativeSave;
        let game = gb_game(7, "Some Game", "/roms/Some Game.gb", None);
        let library = vec![game.clone()];
        let mut found = NameMatches::new();
        found.insert(state.path.clone(), FilenameMatch::Unique(7));
        found.insert(battery.path.clone(), FilenameMatch::Unique(7));
        let records = vec![&state, &battery];
        let targets = history_targets(&records, &game, &library, &Default::default(), &found, None);
        assert_eq!(targets.len(), 1, "only the state");
        assert_eq!(targets[0].location.path, state.path);
        assert!(targets[0].game_identity.is_empty() && targets[0].owner_unproven);
        assert_eq!(
            untied_battery_saves(&records, &game, &library, &Default::default(), &found, None),
            vec![(StateEmulator::RetroArch, battery.path.clone())]
        );
        assert!(!record_belongs_to_game(&battery, &game));
    }

    #[test]
    fn the_page_takes_a_saves_name_match_from_the_worker_not_the_whole_library() {
        use archivefs_core::save_library::state_names::FilenameMatch;
        let mut record = record_at("/saves/Some Game.state1");
        record.emulator = StateEmulator::RetroArch;
        record.state_type = PersistentStateType::SaveState;
        let game = gb_game(7, "Other", "/roms/Other.gb", None);
        let library = vec![game.clone()];
        let mut found = NameMatches::new();
        found.insert(record.path.clone(), FilenameMatch::Unique(7));
        assert_eq!(
            game_association_listed(&record, &game, &library, &Default::default(), &found, None),
            Some(GameAssociation::MatchedByFilename)
        );
        assert_eq!(
            game_association(&record, &game, &library, &Default::default()),
            None
        );
    }

    /// Real run 2026-12-22: the game's Savestates tab said EmuWiz found none
    /// while a state sat in the folder, untied to the game.
    #[test]
    fn an_empty_tab_says_what_was_found_but_not_tied_to_the_game() {
        let (title, text) = tab_empty_text(Filter::SaveStates, 1, false);
        assert_eq!(title, "None tied to this game");
        assert!(text.contains("found 1 save state in total"), "{text}");
        assert!(text.contains("Some may belong to other games"), "{text}");
        assert!(!text.contains("did not find any") && !text.contains("until you confirm"));
        assert!(!text.contains("Playing this game once"), "{text}");
        let (_, text) = tab_empty_text(Filter::SaveStates, 37, false);
        assert!(text.contains("found 37 save states in total"), "{text}");
        let (title, text) = tab_empty_text(Filter::SaveStates, 0, false);
        assert_eq!(title, "No save states found");
        assert!(text.contains("did not find any"));
    }

    /// #1237 on #1240: a save tied only by "same game contents" is exactly
    /// as uncertain as a file-name match. A save state is backed up without
    /// identity (Try restore); a battery save gets no backups, only the
    /// copy-to-this-computer offer of untied saves.
    #[test]
    fn same_game_contents_is_treated_as_a_file_name_match() {
        use archivefs_core::game_identity::*;
        let key = "ed42628d5cd8c73a6f8c6a8965f19674876a4fa04e616834e26b81b35963ad87";
        let mut record = record_at("/states/Gambatte/Zelda.state");
        record.emulator = StateEmulator::RetroArch;
        record.state_type = PersistentStateType::SaveState;
        record.game_identity.push(IdentityEvidence {
            kind: IdentityKind::LooseRomSha256,
            status: IdentityStatus::Candidate,
            value: Some(key.into()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: record.path.clone(),
                member_path: None,
                member_index: None,
                method: format!(
                    "{}fixture",
                    archivefs_core::save_library::state_origin::RECORDED_BY_RUN
                ),
            },
            diagnostic: String::new(),
        });
        let mut game = gb_game(3, "Zelda", "/roms/Zelda.gb", None);
        game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
            sha256: Some(key.into()),
            ..Default::default()
        }));
        let library = vec![game.clone()];
        let found = NameMatches::default();
        assert_eq!(
            game_association_listed(&record, &game, &library, &Default::default(), &found, None),
            Some(GameAssociation::SameGameContents)
        );
        let targets = history_targets(
            &[&record],
            &game,
            &library,
            &Default::default(),
            &found,
            None,
        );
        assert_eq!(targets.len(), 1);
        assert!(targets[0].owner_unproven && targets[0].game_identity.is_empty());
        assert!(
            untied_battery_saves(
                &[&record],
                &game,
                &library,
                &Default::default(),
                &found,
                None
            )
            .is_empty()
        );

        record.state_type = PersistentStateType::NativeSave;
        assert!(
            history_targets(
                &[&record],
                &game,
                &library,
                &Default::default(),
                &found,
                None
            )
            .is_empty(),
            "a battery save tied only this way gets no backups"
        );
        assert_eq!(
            untied_battery_saves(
                &[&record],
                &game,
                &library,
                &Default::default(),
                &found,
                None
            ),
            vec![(record.emulator, record.path.clone())]
        );
    }

    /// A game known only by its SHA-1 is told how its earlier states appear,
    /// on the tabs that list states only, and never when nothing was found.
    #[test]
    fn an_empty_tab_tells_a_sha1_only_game_to_play_once() {
        let hint = "Playing this game once with this version of EmuWiz may list its earlier save states here.";
        let (_, text) = tab_empty_text(Filter::SaveStates, 2, true);
        assert!(text.ends_with(hint), "{text}");
        let (_, text) = tab_empty_text(Filter::All, 2, true);
        assert!(text.ends_with(hint), "{text}");
        let (_, text) = tab_empty_text(Filter::MemoryCards, 2, true);
        assert!(!text.contains(hint), "{text}");
        let (_, text) = tab_empty_text(Filter::SaveStates, 0, true);
        assert!(!text.contains(hint), "{text}");
    }

    /// Real Zelda LA Rev 2 row, 2026-12-22: a loose file its catalogue
    /// matched on SHA-1 has no SHA-256 anywhere. After one Play with this
    /// version the run record carries the SHA-1 read with the key, and that
    /// lists the state; a different or missing SHA-1, or a SHA-256 of the
    /// game's own that disagrees with the key, lists nothing.
    #[test]
    fn a_state_is_listed_under_a_game_known_only_by_its_sha1_after_one_play() {
        use archivefs_core::game_identity::*;
        use archivefs_core::save_library::state_origin::{RECORDED_BY_RUN, RUN_GAME_SHA1};
        let key = "ed42628d5cd8c73a6f8c6a8965f19674876a4fa04e616834e26b81b35963ad87";
        let sha1 = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
        let state = |diagnostic: String| {
            let mut record = record_at("/states/Gambatte/Zelda.state");
            record.emulator = StateEmulator::RetroArch;
            record.state_type = PersistentStateType::SaveState;
            record.game_identity.push(IdentityEvidence {
                kind: IdentityKind::LooseRomSha256,
                status: IdentityStatus::Candidate,
                value: Some(key.into()),
                confidence: IdentityConfidence::StructuredMetadata,
                provenance: IdentityProvenance {
                    archive_path: record.path.clone(),
                    member_path: None,
                    member_index: None,
                    method: format!("{RECORDED_BY_RUN}fixture"),
                },
                diagnostic,
            });
            record
        };
        let sha1_game = |own: &str, report_sha256: Option<&str>| {
            let mut game = gb_game(3, "Zelda", "/roms/Zelda.gb", report_sha256);
            game.archive.archive_kind = "direct_game_image".into();
            game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
                sha1: Some(own.into()),
                sha256: None,
                ..Default::default()
            }));
            game
        };
        let associate = |record: &PersistentStateRecord, game: &Game| {
            game_association(
                record,
                game,
                std::slice::from_ref(game),
                &Default::default(),
            )
        };
        let played = state(format!("{RUN_GAME_SHA1}{sha1}"));
        let game = sha1_game(&sha1.to_uppercase(), None);
        assert!(known_only_by_sha1(&game));
        assert_eq!(
            associate(&played, &game),
            Some(GameAssociation::SameGameContents)
        );
        assert_eq!(associate(&played, &sha1_game(&"9".repeat(40), None)), None);
        assert_eq!(
            associate(&state(String::new()), &game),
            None,
            "a record from before this version names no SHA-1"
        );
        assert_eq!(
            associate(&state(format!("{RUN_GAME_SHA1}not-a-sha1")), &game),
            None
        );
        // Two library games with this one SHA-1 are the same bytes: the
        // state is listed under each as the same game's contents (never
        // Confirmed), and under a game with another SHA-1 under none.
        let copy = sha1_game(sha1, None);
        let other = sha1_game(&"8".repeat(40), None);
        let library = vec![game.clone(), copy.clone(), other.clone()];
        for (each, expected) in [
            (&game, Some(GameAssociation::SameGameContents)),
            (&copy, Some(GameAssociation::SameGameContents)),
            (&other, None),
        ] {
            assert_eq!(
                game_association(&played, each, &library, &Default::default()),
                expected
            );
        }
        let contradicted = sha1_game(sha1, Some(&"1".repeat(64)));
        assert!(!known_only_by_sha1(&contradicted));
        assert_eq!(
            associate(&played, &contradicted),
            None,
            "the game's own SHA-256 decides when it has one"
        );
    }

    /// Real run 2026-12-22: a state listed on Zelda's page as "Same game
    /// contents" also said "Not matched to a game yet". A card listed on a
    /// game's page by contents, file name or serial, tied to a game or
    /// confirmed by the player never says it; an untied card elsewhere does.
    #[test]
    fn a_card_listed_on_a_games_page_never_says_not_matched() {
        for listed in [
            GameAssociation::SameGameContents,
            GameAssociation::MatchedByFilename,
            GameAssociation::MatchedBySaveSerial,
        ] {
            assert!(!shows_not_matched(false, false, Some(listed)), "{listed:?}");
        }
        assert!(!shows_not_matched(true, false, None));
        assert!(!shows_not_matched(false, true, None));
        assert!(shows_not_matched(false, false, None));
    }

    /// Review of B (F2): the "play once" hint only where one Play can read
    /// the SHA-1: a loose cartridge file of a loose-ROM system, up to 64 MiB.
    /// A ZIP, a disc image or a larger file is never told to play once.
    #[test]
    fn the_play_once_hint_is_only_for_loose_cartridge_files_play_can_read() {
        let sha1_only = |path: &str, kind: &str, platform: &str, size: u64| {
            let mut archive = super::super::tests::archive(9, "Zelda", Some(platform));
            archive.absolute_path = path.into();
            archive.archive_kind = kind.into();
            archive.size_bytes = Some(size);
            let mut game = Game::from_archive(archive);
            game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
                sha1: Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into()),
                sha256: None,
                ..Default::default()
            }));
            known_only_by_sha1(&game)
        };
        let max = archivefs_core::game_identity::MAX_LOOSE_ROM_BYTES;
        assert!(sha1_only(
            "/roms/Zelda.gb",
            "direct_game_image",
            "GB",
            1 << 20
        ));
        assert!(sha1_only("/roms/Zelda.gb", "direct_game_image", "GB", max));
        assert!(!sha1_only("/roms/Zelda.zip", "zip", "GB", 1 << 20), "ZIP");
        assert!(
            !sha1_only(
                "/roms/Game.iso",
                "direct_game_image",
                "PlayStation 2",
                1 << 20
            ),
            "disc"
        );
        assert!(
            !sha1_only(
                "/roms/Game.cue",
                "direct_game_image",
                "PlayStation",
                1 << 10
            ),
            "disc"
        );
        assert!(
            !sha1_only("/roms/Big.z64", "direct_game_image", "N64", max + 1),
            "over 64 MiB"
        );
    }

    /// Real run 2026-12-22: a game verified only by its DAT has no identity
    /// report, so a state Play recorded for it never reached its Saves page.
    /// The DAT's exact SHA-256 is the key Play records; a different key, or
    /// no key at all, still lists nothing.
    #[test]
    fn a_state_recorded_during_play_is_listed_under_a_dat_verified_game() {
        use archivefs_core::game_identity::*;
        let key = "ed42628d5cd8c73a6f8c6a8965f19674876a4fa04e616834e26b81b35963ad87";
        let mut record = record_at("/states/Gambatte/Zelda.state");
        record.emulator = StateEmulator::RetroArch;
        record.state_type = PersistentStateType::SaveState;
        record.game_identity.push(IdentityEvidence {
            kind: IdentityKind::LooseRomSha256,
            status: IdentityStatus::Candidate,
            value: Some(key.into()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: record.path.clone(),
                member_path: None,
                member_index: None,
                method: format!(
                    "{}fixture",
                    archivefs_core::save_library::state_origin::RECORDED_BY_RUN
                ),
            },
            diagnostic: String::new(),
        });
        let with_dat = |sha: Option<&str>| {
            let mut game = gb_game(3, "Zelda", "/roms/Zelda.gb", None);
            game.verified_content = sha.map(|sha| {
                Box::new(super::super::library::VerifiedContent {
                    sha256: Some(sha.into()),
                    ..Default::default()
                })
            });
            game
        };
        let game = with_dat(Some(&key.to_uppercase()));
        let library = vec![game.clone()];
        assert_eq!(
            game_association(&record, &game, &library, &Default::default()),
            Some(GameAssociation::SameGameContents)
        );
        let other = with_dat(Some(&"0".repeat(64)));
        assert_eq!(
            game_association(
                &record,
                &other,
                std::slice::from_ref(&other),
                &Default::default()
            ),
            None
        );
        let unverified = with_dat(None);
        assert_eq!(
            game_association(
                &record,
                &unverified,
                std::slice::from_ref(&unverified),
                &Default::default()
            ),
            None
        );
        let mut disagreeing = gb_game(3, "Zelda", "/roms/Zelda.gb", Some(&"1".repeat(64)));
        disagreeing.verified_content = with_dat(Some(key)).verified_content;
        assert_eq!(
            game_association(
                &record,
                &disagreeing,
                std::slice::from_ref(&disagreeing),
                &Default::default()
            ),
            None,
            "a second, different verified key refuses the match"
        );
        // A zip: Play records the ROM's key; the catalogue's exact hashes are
        // the archive's and must neither count nor refuse (#1240 review).
        let mut zipped = gb_game(3, "Zelda", "/roms/Zelda.zip", Some(key));
        zipped.dat_exact_hashes = Some(
            archivefs_core::dat::library_identity_summary::LibraryItemHashes {
                sha256: Some("2".repeat(64)),
                ..Default::default()
            },
        );
        assert_eq!(
            game_association(
                &record,
                &zipped,
                std::slice::from_ref(&zipped),
                &Default::default()
            ),
            Some(GameAssociation::SameGameContents),
            "the ROM's key from the report matches; the archive's hash is ignored"
        );
        let mut catalogue_only_zip = gb_game(3, "Zelda", "/roms/Zelda.zip", None);
        catalogue_only_zip.dat_exact_hashes = zipped.dat_exact_hashes.clone();
        catalogue_only_zip.verified_content = with_dat(Some(key)).verified_content;
        assert_eq!(
            game_association(
                &record,
                &catalogue_only_zip,
                std::slice::from_ref(&catalogue_only_zip),
                &Default::default()
            ),
            Some(GameAssociation::SameGameContents),
            "a catalogue-only zip matches by the ROM's SHA-256 the catalogue lists"
        );
        catalogue_only_zip.verified_content = None;
        assert_eq!(
            game_association(
                &record,
                &catalogue_only_zip,
                std::slice::from_ref(&catalogue_only_zip),
                &Default::default()
            ),
            None,
            "only the archive's hash known: not listed"
        );
    }

    /// The worker's suggestions are exactly what the page used to work out
    /// per frame: `likely_games` over every game's file stem and title, and
    /// the same-file-name games for a state.
    #[test]
    fn name_suggestions_match_the_per_frame_answers_they_replace() {
        use archivefs_core::save_library::state_names;
        let games = vec![
            gb_game(1, "Tetris", "/roms/Tetris (World).gb", None),
            gb_game(2, "Tetris DX", "/roms/tetris (world).gb", None),
            gb_game(3, "Zelda", "/roms/Zelda.gb", None),
            gb_game(4, "Tetris", "/roms/T.gb", None),
        ];
        let mut save = record_at("/saves/Tetris (Europe).srm");
        save.emulator = StateEmulator::RetroArch;
        let mut state = record_at("/saves/Tetris (World).state");
        state.emulator = StateEmulator::RetroArch;
        state.state_type = PersistentStateType::SaveState;
        let records = vec![save.clone(), state.clone()];
        let titles: Vec<(i64, String)> = games
            .iter()
            .map(|g| (g.archive.id, g.title.clone()))
            .collect();
        let found = name_suggestions(&records, &name_candidates(&games), &titles);
        // The old per-frame computation, verbatim.
        let named: Vec<(i64, String)> = games
            .iter()
            .flat_map(|g| {
                let stem = g
                    .archive
                    .absolute_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                [(g.archive.id, stem), (g.archive.id, g.title.clone())]
            })
            .collect();
        let old_likely = state_names::likely_games(&save.path, &named);
        assert_eq!(old_likely, vec![1, 2, 4]);
        assert_eq!(found.likely.get(&save.path), Some(&old_likely));
        let stem = state_names::retroarch_state_stem("Tetris (World).state")
            .unwrap()
            .to_ascii_lowercase();
        let old_same: Vec<i64> = games
            .iter()
            .filter(|g| {
                g.archive
                    .absolute_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.to_ascii_lowercase() == stem)
            })
            .map(|g| g.archive.id)
            .collect();
        assert_eq!(old_same, vec![1, 2]);
        assert_eq!(found.same_stem.get(&state.path), Some(&old_same));
    }

    /// Owner 2026-12-25 point 2: the console's own files are shown as system
    /// storage with a plain name, and never with a "compatibility" badge.
    #[test]
    fn system_storage_has_a_plain_name_and_no_compatibility_badge() {
        let mut record = record_at("/saves/User/Wii/shared2/sys/SYSCONF");
        record.state_type = PersistentStateType::NandOrVirtualDisk;
        assert_eq!(compatibility_label(&record).0, "Restore not offered");
        for (path, name) in [
            ("/saves/User/GC/SRAM.raw", "GameCube clock and settings"),
            ("/saves/User/Wii/shared2/sys/SYSCONF", "Wii system settings"),
            ("/saves/User/Wii/fst.bin", "Wii file list"),
            (
                "/saves/User/Wii/shared2/wc24/nwc24fl.bin",
                "Wii shared system data",
            ),
            ("/saves/User/Wii/sys/uid.sys", "Wii system files"),
            ("/nand/other.img", "Console system storage"),
        ] {
            assert_eq!(
                system_storage_name(std::path::Path::new(path)),
                name,
                "{path}"
            );
        }
    }

    /// Owner 2026-12-26: a PCSX2 card's save read "Mcd001 · Restore
    /// unavailable · Game save". A save inside a card is named by the card's
    /// own name for it, said to be on that card, and carries no warning chip;
    /// the card itself and a loose game save keep theirs.
    #[test]
    fn a_save_inside_a_memory_card_is_named_for_itself_and_said_to_be_on_the_card() {
        use super::super::save_centre_rows::{SaveKind, card_save_name};
        let card = std::path::PathBuf::from("/saves/memcards/Mcd001.ps2");
        let mut on_card = record_at("/saves/memcards/Mcd001.ps2");
        on_card.emulator = StateEmulator::Pcsx2;
        on_card.container_path = Some(card.clone());
        on_card
            .warnings
            .push("validated PS2 card save directory: BASLUS-21000GAME".into());
        assert_eq!(SaveKind::of(&on_card), SaveKind::SaveOnCard);
        assert_eq!(SaveKind::of(&on_card).heading(), "Save on a memory card");
        assert_eq!(card_save_name(&on_card), Some("BASLUS-21000GAME"));
        assert_eq!(
            compatibility_label(&on_card),
            ("Restore not offered", StatusTone::Info)
        );
        let mut ps1_entry = on_card.clone();
        ps1_entry.warnings = vec!["validated card entry: BESLES-00001SAVE".into()];
        assert_eq!(card_save_name(&ps1_entry), Some("BESLES-00001SAVE"));

        // The card itself and an ordinary save are unchanged.
        let mut whole_card = record_at("/saves/memcards/Mcd001.ps2");
        whole_card.state_type = PersistentStateType::MemoryCard;
        assert_eq!(SaveKind::of(&whole_card), SaveKind::MemoryCard);
        assert_eq!(card_save_name(&whole_card), None);
        let loose = record_at("/saves/Game.srm");
        assert_eq!(SaveKind::of(&loose), SaveKind::GameSave);
        let mut warned = loose.clone();
        warned
            .warnings
            .push("file exceeds bounded hash limit".into());
        assert_eq!(compatibility_label(&warned).0, "Restore unavailable");
    }

    /// dev.10.8-r1 look: "Why this is blocked: No running emulator was
    /// detected" under a greyed card snapshot button while a restore step
    /// was open on another card. A save on a card whose check found a
    /// problem said nothing about it.
    #[test]
    fn blocked_card_snapshot_and_a_damaged_cards_save_say_what_is_really_so() {
        use super::super::card_restore::{ANOTHER_RESTORE_OPEN, create_blocked_reason};
        use archivefs_core::save_snapshots::EmulatorUseStatus;
        assert_eq!(
            create_blocked_reason(false, Some(EmulatorUseStatus::NotDetected)),
            ANOTHER_RESTORE_OPEN
        );
        let running = create_blocked_reason(false, Some(EmulatorUseStatus::Running));
        assert!(running.contains("is running"), "{running}");
        let unknown = create_blocked_reason(true, None);
        assert!(!unknown.contains("No running emulator"), "{unknown}");

        let mut sound = record_at("/saves/memcards/Mcd003.ps2");
        sound.state_type = PersistentStateType::MemoryCard;
        let mut damaged = record_at("/saves/memcards/Mcd004.ps2");
        damaged.state_type = PersistentStateType::MemoryCard;
        damaged
            .warnings
            .push("Some saves on this card have structural warnings".into());
        let mut on_damaged = record_at("/saves/memcards/Mcd004.ps2");
        on_damaged.container_path = Some("/saves/memcards/Mcd004.ps2".into());
        on_damaged
            .warnings
            .push("validated PS2 card save directory: BASLUS-1".into());
        let review = cards_needing_review(&[sound, damaged, on_damaged]);
        assert_eq!(review.len(), 1);
        assert!(review.contains(std::path::Path::new("/saves/memcards/Mcd004.ps2")));
    }

    fn record_at(path: &str) -> PersistentStateRecord {
        PersistentStateRecord {
            sram_origin: None,
            emulator: StateEmulator::DuckStation,
            selected_installation: None,
            state_type: PersistentStateType::NativeSave,
            game_identity: Vec::new(),
            path: path.into(),
            container_path: None,
            slot_profile_account: None,
            emulator_version: None,
            firmware_context: None,
            portability_class: PortabilityClass::SafeToCopy,
            source_path_origin:
                archivefs_core::persistent_state_inventory::StatePathOrigin::Configured,
            provenance: "fixture".into(),
            sha256: None,
            size_bytes: 1,
            warnings: Vec::new(),
        }
    }

    /// Regression test for the "Advanced details flashes open/closed"
    /// symptom: every record card renders an identically-labelled
    /// `ui.collapsing("Advanced details", ...)`. `egui::Frame::show` gives
    /// its content `Ui` the same default id (`"child"`) relative to its
    /// parent, so without a `ui.push_id` keyed on something unique per
    /// record (here, the save's path — always distinct on disk), every
    /// card's "Advanced details" header resolves to the *same* persisted
    /// open/closed id and one record's toggle bleeds into every other
    /// record's card, appearing as a flash when the list repaints.
    #[test]
    fn a_cheat_session_whose_tracking_failed_is_shown_in_view_not_as_a_location_warning() {
        // Owner 2026-12-03: when the closing check fails, the Saves page keeps a
        // visible notice explaining why; it is not folded into the details as if
        // a save folder could not be read.
        let failed = format!(
            "SRAM session b208895d: {}Incomplete observed cartridge lifecycle",
            archivefs_core::sram_provenance::CHEAT_TRACKING_UNVERIFIED
        );
        let location = "Cannot read /saves/elsewhere".to_string();
        let (notices, others) = super::split_cheat_tracking(&[failed.clone(), location.clone()]);
        assert_eq!(notices, vec![failed]);
        assert_eq!(others, vec![location.clone()]);
        assert!(super::split_cheat_tracking(&[]).0.is_empty());
        // Codex on #728: a save made before tracking is never shown as a
        // save location that could not be checked.
        let before = format!(
            "SRAM session 4c1d: {}",
            archivefs_core::sram_provenance::CHEAT_TRACKING_BEFORE_TRACKING
        );
        let (notices, others) = super::split_cheat_tracking(&[before.clone(), location.clone()]);
        assert_eq!(notices, vec![before]);
        assert_eq!(others, vec![location.clone()]);
        // The notice never calls the saves cheat-free or made with cheats.
        assert!(super::CHEAT_TRACKING_NOTICE.contains("not marked as made with cheats"));
        assert!(super::CHEAT_TRACKING_NOTICE.contains("not treated as cheat-free"));
    }

    #[test]
    fn witnessed_sram_joins_exact_content_path_and_never_grants_state_ownership() {
        use archivefs_core::sram_provenance::*;
        let stamp = Stamp {
            device: 1,
            inode: 2,
            size: 8192,
            modified: 0,
            modified_ns: 0,
            changed: 0,
            changed_ns: 0,
            links: 1,
            mode: 0o100600,
            uid: 1,
        };
        let object = Object {
            path: "/games/one/Game.gb".into(),
            stamp,
            sha256: "verified bytes".into(),
        };
        let mut archive = super::super::tests::archive(91, "A cartridge", Some("Game Boy"));
        archive.absolute_path = object.path.clone();
        let mut game = Game::from_archive(archive);
        game.dat_exact_hashes = Some(
            archivefs_core::dat::library_identity_summary::LibraryItemHashes {
                sha256: Some(object.sha256.clone()),
                ..Default::default()
            },
        );
        let mut record = record_at("/saves/arbitrary.srm");
        record.emulator = StateEmulator::RetroArch;
        let identity = archivefs_core::game_identity::IdentityEvidence {
            kind: archivefs_core::game_identity::IdentityKind::LooseRomSha256,
            status: archivefs_core::game_identity::IdentityStatus::Verified,
            value: Some(object.sha256.clone()),
            confidence: archivefs_core::game_identity::IdentityConfidence::StructuredMetadata,
            provenance: archivefs_core::game_identity::IdentityProvenance {
                archive_path: object.path.clone(),
                member_path: None,
                member_index: None,
                method: "worker fixture".into(),
            },
            diagnostic: "fixture".into(),
        };
        record.sram_origin = Some(SramOrigin {
            state: OriginState::Associated,
            session: "session".into(),
            context: Context {
                cartridge: object.clone(),
                container: None,
                cartridge_identity: identity,
                core: object.clone(),
                executable: object.clone(),
                scope: Scope {
                    selected_executable: object.path.clone(),
                    selected_core: object.path.clone(),
                    configuration: object.clone(),
                    saves: "/saves".into(),
                    saves_identity: DirectoryIdentity {
                        device: 1,
                        inode: 3,
                    },
                    profile: "Native/User".into(),
                    effective_settings: None,
                    also_installed: Vec::new(),
                },
            },
            artifact: object,
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: None,
        });
        assert!(record_belongs_to_game(&record, &game));
        game.dat_exact_hashes = None;
        assert!(
            record_belongs_to_game(&record, &game),
            "fresh sealed Gold evidence works without redundant library SHA256"
        );
        game.dat_exact_hashes = Some(
            archivefs_core::dat::library_identity_summary::LibraryItemHashes {
                sha256: Some("an archive's own digest".into()),
                ..Default::default()
            },
        );
        assert!(
            record_belongs_to_game(&record, &game),
            "the catalogue's exact hashes may be an archive's: never compared"
        );
        game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
            sha256: Some("conflicting cached digest".into()),
            ..Default::default()
        }));
        assert!(!record_belongs_to_game(&record, &game));
        game.verified_content = None;
        game.dat_exact_hashes = None;
        game.inspection_incomplete = true;
        assert!(!record_belongs_to_game(&record, &game));
        game.inspection_incomplete = false;
        record
            .sram_origin
            .as_mut()
            .unwrap()
            .context
            .cartridge_identity
            .status = archivefs_core::game_identity::IdentityStatus::Candidate;
        assert!(!record_belongs_to_game(&record, &game));
        record
            .sram_origin
            .as_mut()
            .unwrap()
            .context
            .cartridge_identity
            .status = archivefs_core::game_identity::IdentityStatus::Verified;
        assert!(record.game_identity.is_empty());
        let mut other = game.clone();
        other.archive.absolute_path = "/games/two/Game.gb".into();
        assert!(!record_belongs_to_game(&record, &other));
        record.sram_origin.as_mut().unwrap().state = OriginState::NeedsReview;
        assert!(!record_belongs_to_game(&record, &game));
        record.sram_origin.as_mut().unwrap().state = OriginState::Associated;
        // Only a save from an observed Play with cheats session is labelled.
        assert_eq!(cheat_label(record.sram_origin.as_ref().unwrap()), None);
        record.sram_origin.as_mut().unwrap().made_with_cheats = true;
        assert_eq!(
            cheat_label(record.sram_origin.as_ref().unwrap()).map(|l| l.0),
            Some("Made with cheats")
        );
        // A cheat save later replaced or restored with other bytes needs
        // review: never the definitive label, never "witnessed" wording.
        record.sram_origin.as_mut().unwrap().state = OriginState::NeedsReview;
        let (label, hover) = cheat_label(record.sram_origin.as_ref().unwrap()).unwrap();
        assert_eq!(label, "Was made with cheats; this save has changed since");
        assert!(!hover.contains("observed"), "{hover}");
        record.sram_origin.as_mut().unwrap().made_with_cheats = false;
        assert_eq!(cheat_label(record.sram_origin.as_ref().unwrap()), None);
        record.sram_origin.as_mut().unwrap().state = OriginState::Associated;
        record.sram_origin.as_mut().unwrap().made_with_cheats = false;
        record.state_type = PersistentStateType::SaveState;
        assert!(!record_belongs_to_game(&record, &game));
    }

    #[test]
    fn retroarchs_state_folder_is_added_once_whichever_root_holds_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let states = dir.path().join("states");
        let inner = states.join("Gambatte");
        std::fs::create_dir_all(&inner).unwrap();
        let root = |path: &std::path::Path| {
            PersistentStateRoot::configured(StateEmulator::RetroArch, path, None)
        };
        // A listed root inside the state folder.
        let mut roots = vec![root(&inner)];
        add_state_folder(&mut roots, states.clone());
        // The broader folder replaces the narrower one, so states directly in
        // it and in sibling core folders are inventoried too.
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, states);
        // A contained root of another emulator is left alone.
        let mut roots = vec![PersistentStateRoot::configured(
            StateEmulator::DuckStation,
            &inner,
            None,
        )];
        add_state_folder(&mut roots, states.clone());
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].emulator, StateEmulator::DuckStation);
        // The state folder inside a listed root, reached through a link.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&states, &link).unwrap();
        let mut roots = vec![root(dir.path())];
        add_state_folder(&mut roots, link.join("Gambatte"));
        assert_eq!(roots.len(), 1);
        // Unrelated: added.
        let mut roots = vec![root(&dir.path().join("saves"))];
        add_state_folder(&mut roots, states);
        assert_eq!(roots.len(), 2);
    }

    /// Review of #791 (Codex P2): broadening to the discovered state folder
    /// must not drop the remembered root's profile, which its snapshots are
    /// bound to; roots of different profiles are not merged into one.
    #[test]
    fn broadening_the_state_folder_keeps_the_remembered_profile() {
        let dir = tempfile::tempdir().unwrap();
        let states = dir.path().join("states");
        let (one, two) = (states.join("Gambatte"), states.join("Mesen"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let installation =
            |id: &str| archivefs_core::persistent_state_inventory::StateInstallation {
                installation_id: id.into(),
                executable: None,
                version: None,
                profile: Some(id.into()),
                firmware_context: None,
                selected: true,
            };
        let root = |path: &std::path::Path, id: &str| {
            let mut root = PersistentStateRoot::configured(StateEmulator::RetroArch, path, None);
            root.installation = Some(installation(id));
            root
        };
        // One remembered profile: the broader root is that profile's too.
        let mut roots = vec![root(&one, "profile-1")];
        add_state_folder(&mut roots, states.clone());
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, states);
        assert_eq!(roots[0].installation, Some(installation("profile-1")));
        // Two profiles inside it: nothing is merged, each keeps its own.
        let mut roots = vec![root(&one, "profile-1"), root(&two, "profile-2")];
        add_state_folder(&mut roots, states);
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].installation, Some(installation("profile-1")));
        assert_eq!(roots[1].installation, Some(installation("profile-2")));
    }

    #[test]
    fn clearing_save_filters_keeps_inspection_and_selection_evidence() {
        let mut state = SavesStatesState {
            filter: Filter::SaveStates,
            search: "no match".into(),
            generation: 7,
            ..Default::default()
        };
        assert!(state.filters_active());
        state.clear_filters();
        assert!(!state.filters_active());
        assert_eq!(state.generation, 7);
        assert!(state.job.is_none());
    }

    #[test]
    fn advanced_details_id_is_isolated_per_record() {
        let context = egui::Context::default();
        let record_a = record_at("/fixture/saves/a.bin");
        let record_b = record_at("/fixture/saves/b.bin");
        let mut ids = Vec::new();
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    for record in [&record_a, &record_b] {
                        // Mirrors the caller in `show()`: the record must be
                        // pushed as an id scope *before* `record_card` opens
                        // its `Frame`, or the frame's content `Ui` collapses
                        // every record onto the same default "child" id.
                        ui.push_id(&record.path, |ui| {
                            ids.push(
                                ui.id()
                                    .with(egui::Id::from("child"))
                                    .with("Advanced details"),
                            );
                        });
                    }
                });
            },
        );
        assert_eq!(ids.len(), 2);
        assert_ne!(
            ids[0], ids[1],
            "two records must not share an \"Advanced details\" collapsing id"
        );
    }

    #[test]
    fn friendly_labels_do_not_leak_backend_taxonomy() {
        assert_eq!(
            state_type_label(PersistentStateType::NativeSave),
            "Game save"
        );
        assert_eq!(
            state_type_label(PersistentStateType::SaveState),
            "Save state"
        );
        assert_eq!(
            portability_label(PortabilityClass::SafeToCopy),
            "Safe to back up"
        );
        assert_eq!(
            portability_label(PortabilityClass::EmulatorBound),
            "Tied to this emulator"
        );
    }

    #[test]
    fn restore_readiness_does_not_call_unknown_or_bound_state_ready() {
        let mut record = record_at("/fixture/states/checkpoint.state");
        record.state_type = PersistentStateType::SaveState;
        record.portability_class = PortabilityClass::VersionBound;
        assert_eq!(compatibility_label(&record).0, "Unknown");
        record.portability_class = PortabilityClass::NeedsReview;
        assert_eq!(compatibility_label(&record).0, "Unknown");
    }

    #[test]
    fn verified_cartridge_and_hashed_saves_do_not_manufacture_save_ownership() {
        use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
        use archivefs_core::persistent_state_inventory::inventory_persistent_state;
        use archivefs_core::verified_game_fixture::VerifiedGameFixture;

        let root = tempfile::tempdir().unwrap();
        let rom = archivefs_core::synthetic_media::gameboy(0);
        let fixture = VerifiedGameFixture::build_at_with_game(
            &root.path().join("profile"),
            "Save QA.gb",
            &rom,
            "Nintendo - Game Boy",
            &[],
        )
        .unwrap();
        let library = super::super::verified_game_fixture_tests::load(&fixture);
        let mut game = library.games[0].clone();
        assert_eq!(game.identity_summary(), "Verified");
        // Library DAT verification and selected-game cartridge inspection are
        // separate observations. Inspect real fixture bytes, as Launch does.
        game.archive.identity_report = Some(
            archivefs_core::game_identity::inspect_catalogued_game_identity(
                &fixture.rom_path,
                Some("Game Boy"),
            ),
        );
        assert!(
            game.archive
                .identity_report
                .as_ref()
                .unwrap()
                .evidence
                .iter()
                .any(|evidence| evidence.kind == IdentityKind::LooseRomSha256
                    && evidence.status == IdentityStatus::Verified)
        );

        for (extension, kind, bytes) in [
            ("srm", PersistentStateType::NativeSave, vec![0xff; 8192]),
            (
                "state",
                PersistentStateType::SaveState,
                b"opaque state".to_vec(),
            ),
        ] {
            let path = root.path().join(format!("Save QA.{extension}"));
            std::fs::write(&path, &bytes).unwrap();
            let inventory = inventory_persistent_state(&[PersistentStateRoot::configured(
                StateEmulator::RetroArch,
                &path,
                Some(kind),
            )]);
            let [record] = inventory.records.as_slice() else {
                panic!("the configured save must remain visible in the full inventory");
            };
            assert!(record.sha256.is_some(), "save integrity was checked");
            assert!(record.game_identity.is_empty());
            assert!(!record_belongs_to_game(record, &game));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn ordinary_save_association_survives_auxiliary_invalid_identity() {
        use archivefs_core::game_identity::*;
        let identity = IdentityEvidence {
            kind: IdentityKind::Ps2Serial,
            status: IdentityStatus::Verified,
            value: Some("SCUS-12345".into()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: "synthetic".into(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        };
        let mut invalid = identity.clone();
        invalid.kind = IdentityKind::Pcsx2ExecutableCrc;
        invalid.status = IdentityStatus::Invalid;
        let mut archive = super::super::tests::archive(91, "Synthetic game", Some("PS2"));
        archive.identity_report = Some(GameIdentityReport {
            archive_path: archive.absolute_path.clone(),
            platform: IdentityPlatform::PlayStation2,
            format: IdentityImageFormat::Iso,
            evidence: vec![identity.clone(), invalid],
            warnings: vec![],
            bytes_read: 0,
            archive_members_inspected: 0,
            metadata_paths_inspected: 0,
            nested_container_depth: 0,
            complete: false,
        });
        let game = Game::from_archive(archive);
        let mut record = record_at("/synthetic/save");
        record.game_identity = vec![identity];
        assert!(record_belongs_to_game(&record, &game));
        record.state_type = PersistentStateType::SaveState;
        assert!(!record_belongs_to_game(&record, &game));
    }

    #[test]
    fn warnings_make_restore_unavailable_and_keep_preview_before_apply() {
        let mut record = record_at("/fixture/saves/checkpoint.bin");
        record.warnings.push("source changed".into());
        assert_eq!(compatibility_label(&record).0, "Restore unavailable");
        assert_eq!(
            state_type_label(PersistentStateType::MemoryCard),
            "Memory card"
        );
        assert_eq!(
            state_type_label(PersistentStateType::SaveState),
            "Save state"
        );
    }

    fn ps1_identity(
        value: &str,
        status: archivefs_core::game_identity::IdentityStatus,
    ) -> archivefs_core::game_identity::IdentityEvidence {
        use archivefs_core::game_identity::*;
        IdentityEvidence {
            kind: IdentityKind::Ps1Serial,
            status,
            value: Some(value.into()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: "synthetic".into(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        }
    }

    fn ps1_game(id: i64, serials: &[&str]) -> Game {
        use archivefs_core::game_identity::*;
        let mut archive = super::super::tests::archive(id, "Synthetic PS1 game", Some("PS1"));
        archive.identity_report = Some(GameIdentityReport {
            archive_path: archive.absolute_path.clone(),
            platform: IdentityPlatform::PlayStation,
            format: IdentityImageFormat::Iso,
            evidence: serials
                .iter()
                .map(|serial| ps1_identity(serial, IdentityStatus::Verified))
                .collect(),
            warnings: vec![],
            bytes_read: 0,
            archive_members_inspected: 0,
            metadata_paths_inspected: 0,
            nested_container_depth: 0,
            complete: true,
        });
        Game::from_archive(archive)
    }

    /// A save listed from inside a PS1 card, as the inventory records it:
    /// a native save contained by the card, its product code a candidate.
    fn ps1_card_save(serial: &str) -> PersistentStateRecord {
        let mut record = record_at("/fixture/memcards/Crash Bandicoot (USA)_1.mcd");
        record.emulator = StateEmulator::DuckStation;
        record.state_type = PersistentStateType::NativeSave;
        record.container_path = Some("/fixture/memcards/Crash Bandicoot (USA)_1.mcd".into());
        record.warnings = vec!["validated card entry: BASLUS-00067SAVE".into()];
        record.game_identity = vec![ps1_identity(
            serial,
            archivefs_core::game_identity::IdentityStatus::Candidate,
        )];
        record
    }

    fn gb_game(id: i64, title: &str, path: &str, verified_sha: Option<&str>) -> Game {
        use archivefs_core::game_identity::*;
        let mut archive = super::super::tests::archive(id, title, Some("GB"));
        archive.absolute_path = path.into();
        if let Some(sha) = verified_sha {
            archive.identity_report = Some(GameIdentityReport {
                archive_path: archive.absolute_path.clone(),
                platform: IdentityPlatform::GameBoy,
                format: IdentityImageFormat::LooseCartridgeRom,
                evidence: vec![IdentityEvidence {
                    kind: IdentityKind::LooseRomSha256,
                    status: IdentityStatus::Verified,
                    value: Some(sha.into()),
                    confidence: IdentityConfidence::StructuredMetadata,
                    provenance: IdentityProvenance {
                        archive_path: path.into(),
                        member_path: None,
                        member_index: None,
                        method: "fixture".into(),
                    },
                    diagnostic: String::new(),
                }],
                warnings: vec![],
                bytes_read: 0,
                archive_members_inspected: 0,
                metadata_paths_inspected: 0,
                nested_container_depth: 0,
                complete: true,
            });
        }
        Game::from_archive(archive)
    }

    fn failure(session: &str, sha: &str, cartridge: &str, when: i64) -> CheatTrackingFailure {
        CheatTrackingFailure {
            session: session.into(),
            game_sha256: sha.into(),
            cartridge_path: cartridge.into(),
            core: "/usr/lib/libretro/gambatte_libretro.so".into(),
            when,
            reason: "Incomplete observed cartridge lifecycle".into(),
            kind: CheatTrackingNotice::Failed,
        }
    }

    #[test]
    fn a_save_made_before_tracking_is_noted_once_per_game_not_every_session() {
        // Owner 2026-12-03: no repeated warning about the same existing
        // limitation; a genuine failure still shows per session.
        let zelda = gb_game(1, "zelda", "/lib/zelda.gb", None);
        let before = |session: &str, when: i64| CheatTrackingFailure {
            kind: CheatTrackingNotice::MadeBeforeTracking,
            reason: archivefs_core::sram_provenance::CHEAT_TRACKING_BEFORE_TRACKING.into(),
            ..failure(session, "aa", "/lib/zelda.gb", when)
        };
        let failures = vec![
            failure("s-failed", "aa", "/lib/zelda.gb", 300),
            before("s-before-2", 200),
            before("s-before-1", 100),
        ];
        let none = std::collections::BTreeSet::new();
        let shown: Vec<_> = cheat_notices(&failures, &none, Some(&zelda))
            .into_iter()
            .map(|f| f.session.as_str())
            .collect();
        assert_eq!(shown, ["s-failed", "s-before-2"]);
        // Dismissed once for the game: every later session's note stays
        // hidden, the failure does not.
        let dismissed: std::collections::BTreeSet<String> = [dismiss_key(&failures[1])].into();
        assert_eq!(dismiss_key(&failures[2]), dismiss_key(&failures[1]));
        let mut later = failures.clone();
        later.insert(0, before("s-before-3", 400));
        later.insert(0, failure("s-failed-2", "aa", "/lib/zelda.gb", 500));
        let shown: Vec<_> = cheat_notices(&later, &dismissed, Some(&zelda))
            .into_iter()
            .map(|f| f.session.as_str())
            .collect();
        assert_eq!(shown, ["s-failed-2", "s-failed"]);
        // Another game's note is its own.
        let other = CheatTrackingFailure {
            game_sha256: "bb".into(),
            cartridge_path: "/lib/other.gb".into(),
            ..before("s-other", 50)
        };
        assert_ne!(dismiss_key(&other), dismiss_key(&failures[1]));
    }

    #[test]
    fn cheat_tracking_notices_are_scoped_to_their_game_and_dismissable() {
        // Owner 2026-12-03: a game's Saves page shows only that game's
        // failed cheat sessions; the full inventory names the game, the
        // emulator and the date; a notice can be dismissed without touching
        // its evidence, and a later failure shows again.
        let zelda = gb_game(1, "zelda", "/lib/zelda.gb", None);
        let pokemon = gb_game(2, "pokemon", "/lib/pokemon.gb", Some("bb"));
        // The same cartridge content kept elsewhere, verified by its hash.
        let zelda_copy = gb_game(3, "zelda (copy)", "/other/zelda.gb", Some("aa"));
        // A verified hash that disagrees overrides a matching path.
        let impostor = gb_game(4, "not zelda", "/lib/zelda.gb", Some("cc"));
        let games = vec![
            zelda.clone(),
            pokemon.clone(),
            zelda_copy.clone(),
            impostor.clone(),
        ];
        let failures = vec![
            failure("s-zelda", "aa", "/lib/zelda.gb", 1_764_762_360),
            failure("s-gone", "dd", "/removed/tetris.gb", 1_764_762_000),
        ];
        let none = std::collections::BTreeSet::new();
        let sessions = |v: Vec<&CheatTrackingFailure>| {
            v.into_iter().map(|f| f.session.clone()).collect::<Vec<_>>()
        };
        assert_eq!(
            sessions(cheat_notices(&failures, &none, Some(&zelda))),
            ["s-zelda"]
        );
        assert_eq!(
            sessions(cheat_notices(&failures, &none, Some(&zelda_copy))),
            ["s-zelda"]
        );
        assert!(cheat_notices(&failures, &none, Some(&pokemon)).is_empty());
        assert!(cheat_notices(&failures, &none, Some(&impostor)).is_empty());
        assert_eq!(
            sessions(cheat_notices(&failures, &none, None)),
            ["s-zelda", "s-gone"]
        );
        // Named by game, emulator and date; an unknown cartridge says so.
        let heading = cheat_notice_heading(&failures[0], &games);
        assert!(
            heading.starts_with("zelda · RetroArch · gambatte · "),
            "{heading}"
        );
        assert!(heading.ends_with(" UTC"), "{heading}");
        assert!(
            cheat_notice_heading(&failures[1], &games)
                .starts_with("tetris.gb (not in the library) · RetroArch · gambatte")
        );
        // Dismissed: hidden everywhere, the failures themselves untouched.
        let dismissed: std::collections::BTreeSet<String> = ["s-zelda".to_string()].into();
        assert!(cheat_notices(&failures, &dismissed, Some(&zelda)).is_empty());
        assert_eq!(
            sessions(cheat_notices(&failures, &dismissed, None)),
            ["s-gone"]
        );
        assert_eq!(failures.len(), 2);
        // A new failure for the same game is a new session and shows again.
        let mut later = failures.clone();
        later.push(failure("s-zelda-2", "aa", "/lib/zelda.gb", 1_764_763_000));
        assert_eq!(
            sessions(cheat_notices(&later, &dismissed, Some(&zelda))),
            ["s-zelda-2"]
        );
        // The dismissal lives only in the preferences and survives a reload.
        let saved = super::super::backend::Preferences {
            cheat_tracking_dismissed: dismissed.clone(),
            ..Default::default()
        };
        let reloaded: super::super::backend::Preferences =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(reloaded.cheat_tracking_dismissed, dismissed);
    }

    #[test]
    fn ps1_card_save_is_listed_by_unique_save_serial_but_never_confirmed() {
        let game = ps1_game(1, &["SLUS-00067"]);
        let other = ps1_game(2, &["SCES-00344"]);
        let library = vec![game.clone(), other.clone()];
        let record = ps1_card_save("SLUS-00067");

        assert_eq!(
            game_association(&record, &game, &library, &Default::default()),
            Some(GameAssociation::MatchedBySaveSerial)
        );
        assert_eq!(
            game_association(&record, &other, &library, &Default::default()),
            None
        );
        // Never upgraded: the verified join and everything gated on it
        // (snapshots, restores) still refuse the save.
        assert!(!record_belongs_to_game(&record, &game));
        assert!(
            record
                .game_identity
                .iter()
                .all(|e| e.status == archivefs_core::game_identity::IdentityStatus::Candidate)
        );
        assert!(super::super::save_snapshots::snapshot_target(&record, &game).is_err());
        // Case differences in the code are not a different game.
        assert_eq!(
            game_association(
                &ps1_card_save("slus-00067"),
                &game,
                &library,
                &Default::default()
            ),
            Some(GameAssociation::MatchedBySaveSerial)
        );
        // A multi-disc game matches a save made with any of its discs.
        let multi = ps1_game(3, &["SLUS-00892", "SLUS-00908"]);
        assert_eq!(
            game_association(
                &ps1_card_save("SLUS-00908"),
                &multi,
                std::slice::from_ref(&multi),
                &Default::default()
            ),
            Some(GameAssociation::MatchedBySaveSerial)
        );
    }

    /// A save folder on storage that hangs (a network share that stopped
    /// answering) holds up neither the check nor the other folders: it is
    /// left out and named, never shown as empty.
    #[test]
    fn a_save_folder_that_hangs_is_named_and_the_others_are_read() {
        use archivefs_core::bounded_paths::PathGate;
        use archivefs_core::repair::StorageMap;
        let table =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /net-hang-saves rw - nfs4 server:/x rw\n";
        let gate = PathGate::with(
            StorageMap::from_mountinfo(table),
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(5),
        );
        let local = std::path::PathBuf::from("/tmp/local-saves");
        let hanging = std::path::PathBuf::from("/net-hang-saves/retroarch/saves");
        let roots = vec![
            PersistentStateRoot::configured(StateEmulator::RetroArch, hanging.clone(), None),
            PersistentStateRoot::configured(StateEmulator::DuckStation, local.clone(), None),
        ];
        // The share never answers; the local look returns at once.
        let look = |path: std::path::PathBuf| {
            if path.starts_with("/net-hang-saves") {
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
            archivefs_core::bounded_paths::Storage::Present
        };
        let started = std::time::Instant::now();
        let (answering, silent) = roots_that_answer(roots, &gate, look);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(
            answering
                .iter()
                .map(|root| root.path.clone())
                .collect::<Vec<_>>(),
            [local]
        );
        assert_eq!(silent.folders, [hanging.clone()]);
        assert_eq!(silent.warnings.len(), 1);
        assert!(silent.warnings[0].contains(&hanging.display().to_string()));
        assert!(silent.warnings[0].ends_with(DID_NOT_ANSWER));
    }

    /// Real window 2026-12-24: a RetroArch save-state folder on storage that
    /// stopped answering held the whole check (its real path was asked before
    /// the gated look, 103 s until the drive came back). Asked through the
    /// gate, the folder is compared as written, kept, and then named as not
    /// answering at once; nothing waits.
    #[test]
    fn a_state_folder_that_hangs_is_kept_and_named_without_waiting() {
        use archivefs_core::bounded_paths::PathGate;
        use archivefs_core::repair::StorageMap;
        let table =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /net-hang-saves rw - nfs4 server:/x rw\n";
        let gate = PathGate::with(
            StorageMap::from_mountinfo(table),
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(5),
        );
        let hanging = std::path::PathBuf::from("/net-hang-saves/states");
        let started = std::time::Instant::now();
        let mut roots = Vec::new();
        add_state_folder_with(&mut roots, hanging.clone(), &|path| {
            real_path_through(&gate, path, |_| {
                std::thread::sleep(std::time::Duration::from_secs(30));
                None
            })
        });
        assert_eq!(
            roots
                .iter()
                .map(|root| root.path.clone())
                .collect::<Vec<_>>(),
            std::slice::from_ref(&hanging),
            "kept as written, once"
        );
        let (answering, silent) = roots_that_answer(roots, &gate, |_| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            archivefs_core::bounded_paths::Storage::Present
        });
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the second look at that storage is not waited for"
        );
        assert!(answering.is_empty());
        assert_eq!(silent.folders, [hanging]);
        assert!(
            silent.warnings[0].ends_with(DID_NOT_ANSWER),
            "not answering, never missing"
        );
        // Storage that answers: resolved as before.
        let local = PathGate::with(
            StorageMap::from_mountinfo("1 1 8:1 / / rw - ext4 /dev/a rw\n"),
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(5),
        );
        assert_eq!(
            real_path_through(&local, std::path::Path::new("/a/link"), |_| Some(
                "/a/real".into()
            )),
            std::path::PathBuf::from("/a/real")
        );
    }

    /// ORACLE: a folder that did not answer never makes its saves look gone.
    /// The fresh check keeps what the list before had there, marked as not
    /// checked this time (so the kept list for the next start keeps them
    /// too); saves of folders that answered are as the fresh check found.
    #[test]
    fn saves_in_a_folder_that_did_not_answer_are_kept_marked_not_dropped() {
        use archivefs_core::persistent_state_inventory::PersistentStateInventory;
        let record = |path: &str| {
            let mut record = record_at(path);
            record.warnings.clear();
            record
        };
        let share = std::path::PathBuf::from("/net/share/saves");
        let before = PersistentStateInventory {
            records: vec![
                record("/net/share/saves/zelda.srm"),
                record("/home/me/saves/mario.srm"),
                record("/home/me/saves/deleted.srm"),
            ],
            warnings: vec![],
            roots_inspected: 2,
            read_only: true,
        };
        let before_modified: super::super::save_centre_rows::Modified = [
            (std::path::PathBuf::from("/net/share/saves/zelda.srm"), 100),
            (std::path::PathBuf::from("/home/me/saves/mario.srm"), 50),
        ]
        .into();
        let mut fresh = PersistentStateInventory {
            records: vec![record("/home/me/saves/mario.srm")],
            warnings: vec![format!("RetroArch: {} {DID_NOT_ANSWER}", share.display())],
            roots_inspected: 1,
            read_only: true,
        };
        let mut modified: super::super::save_centre_rows::Modified =
            [(std::path::PathBuf::from("/home/me/saves/mario.srm"), 60)].into();
        let mut matches = NameMatches::default();
        keep_unanswered_saves(
            &mut fresh,
            &mut modified,
            &mut matches,
            Some((&before, &before_modified, &NameMatches::default())),
            std::slice::from_ref(&share),
            &[],
        );
        let paths: Vec<_> = fresh.records.iter().map(|r| r.path.clone()).collect();
        assert_eq!(
            paths,
            [
                std::path::PathBuf::from("/net/share/saves/zelda.srm"),
                std::path::PathBuf::from("/home/me/saves/mario.srm"),
            ],
            "kept from the share (newest first); a save gone from a folder that answered is gone"
        );
        assert!(
            fresh.records[0]
                .warnings
                .iter()
                .any(|w| w == KEPT_FROM_LAST_CHECK)
        );
        assert!(
            fresh.records[1].warnings.is_empty(),
            "checked now: as found"
        );
        assert_eq!(modified.get(&paths[0]), Some(&100));
        // Nothing left out: the fresh check stands as it is.
        let mut alone = fresh.clone();
        let count = alone.records.len();
        keep_unanswered_saves(
            &mut alone,
            &mut modified,
            &mut matches,
            Some((&before, &before_modified, &NameMatches::default())),
            &[],
            &[],
        );
        assert_eq!(alone.records.len(), count);
    }

    /// ORACLE 2026-12-24, the check as a whole over made-up save folders:
    /// three on a drive already set aside as not answering, one on a drive
    /// that answers. The check ends at once; the answering saves are all
    /// there; the others are kept from the last check, marked, named, none
    /// missing or deleted, and offer no actions.
    ///
    /// It cannot catch a raw `std::fs` call made outside the gate (only a
    /// genuinely hung drive shows that: the FUSE window test is that guard);
    /// it does catch wrong conclusions drawn from a drive that does not
    /// answer.
    #[test]
    fn a_check_with_three_folders_on_a_silent_drive_keeps_and_names_them() {
        use archivefs_core::bounded_paths::{PathGate, with_gate};
        use archivefs_core::persistent_state_inventory::{
            PersistentStateInventory, PersistentStateRoot, PersistentStateType, StateEmulator,
            inventory_persistent_state,
        };
        use archivefs_core::repair::duplicate_storage::StorageMap;
        use std::time::{Duration, Instant};
        let base = tempfile::tempdir().unwrap();
        let working = base.path().join("working/saves");
        let silent = base.path().join("silent-drive");
        let silent_folders: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|name| silent.join(name).join("saves"))
            .collect();
        std::fs::create_dir_all(&working).unwrap();
        std::fs::write(working.join("mario.srm"), [1u8; 8192]).unwrap();
        for folder in &silent_folders {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("zelda.srm"), [2u8; 8192]).unwrap();
        }
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:77 / {} rw - nfs4 s:/x rw\n",
            silent.display()
        );
        let gate = || {
            std::sync::Arc::new(PathGate::with(
                StorageMap::from_mountinfo(&table),
                Duration::from_millis(100),
                Duration::MAX,
            ))
        };
        // The drive stops answering: one look is left hanging, and the drive
        // is set aside for every later gate until that look comes back.
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(
            gate().ask(&silent_folders[0], move || held.recv().is_ok()),
            None
        );
        let roots: Vec<_> = std::iter::once(&working)
            .chain(&silent_folders)
            .map(|folder| {
                PersistentStateRoot::configured(
                    StateEmulator::RetroArch,
                    folder.clone(),
                    Some(PersistentStateType::NativeSave),
                )
            })
            .collect();
        let check = gate();
        let started = Instant::now();
        let mut fresh = with_gate(&check, || inventory_persistent_state(&roots));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let mut silent_found = Silent::default();
        silent_found.add_noted(check.not_answering(), &check);
        assert_eq!(silent_found.folders, silent_folders, "each named once");
        fresh.warnings.extend(silent_found.warnings.iter().cloned());
        // The list before: the same saves, all answering then.
        let saves_then = |folder: &std::path::Path, name: &str| {
            let mut record = record_at(&folder.join(name).display().to_string());
            record.warnings.clear();
            record
        };
        let before = PersistentStateInventory {
            records: std::iter::once(saves_then(&working, "mario.srm"))
                .chain(silent_folders.iter().map(|f| saves_then(f, "zelda.srm")))
                .collect(),
            warnings: vec![],
            roots_inspected: 4,
            read_only: true,
        };
        let mut modified = super::super::save_centre_rows::Modified::default();
        keep_unanswered_saves(
            &mut fresh,
            &mut modified,
            &mut NameMatches::default(),
            Some((
                &before,
                &super::super::save_centre_rows::Modified::default(),
                &NameMatches::default(),
            )),
            &silent_found.folders,
            &[],
        );
        let answered: Vec<_> = fresh
            .records
            .iter()
            .filter(|r| !not_checked_now(r))
            .collect();
        assert_eq!(answered.len(), 1, "the working drive's save, as found now");
        assert_eq!(answered[0].path, working.join("mario.srm"));
        for folder in &silent_folders {
            let kept: Vec<_> = fresh
                .records
                .iter()
                .filter(|record| record.path.starts_with(folder))
                .collect();
            assert_eq!(kept.len(), 1, "kept, never missing: {}", folder.display());
            assert!(not_checked_now(kept[0]), "marked: actions off");
            assert!(
                fresh
                    .warnings
                    .iter()
                    .any(|w| w.contains(&folder.display().to_string()) && unreachable_note(w)),
                "named"
            );
            assert!(folder.join("zelda.srm").exists(), "nothing deleted");
        }
        let _ = release.send(());
    }

    /// Review B2: a save folder on a drive whose connection ended answers
    /// with an error: named as disconnected (not "did not answer", not
    /// missing), left out of the reading, and its saves kept, marked.
    #[test]
    fn a_disconnected_save_folder_is_named_and_its_saves_kept() {
        use archivefs_core::bounded_paths::{PathGate, Storage};
        use archivefs_core::persistent_state_inventory::{
            PersistentStateInventory, PersistentStateRoot, StateEmulator,
        };
        use archivefs_core::repair::duplicate_storage::StorageMap;
        let table =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:93 / /net-gone-test rw - fuse.sshfs s:/x rw\n";
        let gate = PathGate::with(
            StorageMap::from_mountinfo(table),
            std::time::Duration::from_millis(300),
            std::time::Duration::MAX,
        );
        let gone = std::path::PathBuf::from("/net-gone-test/saves");
        let here = std::path::PathBuf::from("/tmp/here-saves");
        let roots = vec![
            PersistentStateRoot::configured(StateEmulator::RetroArch, gone.clone(), None),
            PersistentStateRoot::configured(StateEmulator::RetroArch, here.clone(), None),
        ];
        let (answering, silent) = roots_that_answer(roots, &gate, |path| {
            if path.starts_with("/net-gone-test") {
                Storage::from_error(&std::io::Error::from_raw_os_error(libc::ENOTCONN))
            } else {
                Storage::Present
            }
        });
        assert_eq!(answering.len(), 1);
        assert_eq!(silent.folders, std::slice::from_ref(&gone));
        assert!(
            silent.warnings[0].ends_with(DISCONNECTED),
            "{:?}",
            silent.warnings
        );
        assert!(unreachable_note(&silent.warnings[0]));
        let record = |path: &str| {
            let mut record = record_at(path);
            record.warnings.clear();
            record
        };
        let before = PersistentStateInventory {
            records: vec![record("/net-gone-test/saves/zelda.srm")],
            warnings: vec![],
            roots_inspected: 1,
            read_only: true,
        };
        let mut fresh = PersistentStateInventory {
            records: vec![],
            warnings: silent.warnings.clone(),
            roots_inspected: 1,
            read_only: true,
        };
        keep_unanswered_saves(
            &mut fresh,
            &mut Default::default(),
            &mut NameMatches::default(),
            Some((&before, &Default::default(), &NameMatches::default())),
            &silent.folders,
            &[],
        );
        assert_eq!(fresh.records.len(), 1, "kept");
        assert!(not_checked_now(&fresh.records[0]), "marked: actions off");
    }

    /// ORACLE 2026-12-24, a drive pulled out: its mount is gone and the
    /// folder is not there. Remembered on that mount: disconnected, named,
    /// left out of the reading (its saves are then kept). The drive there but
    /// the folder not: missing, as before. Never remembered: as before.
    #[test]
    fn a_folder_whose_whole_mount_has_gone_is_disconnected_not_missing() {
        use archivefs_core::bounded_paths::{PathGate, Storage};
        use archivefs_core::persistent_state_inventory::{PersistentStateRoot, StateEmulator};
        use archivefs_core::repair::duplicate_storage::StorageMap;
        let with_usb =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:49 / /media-usb-test rw - vfat /dev/d rw\n";
        let without_usb = "1 1 8:1 / / rw - ext4 /dev/a rw\n";
        let gate = |table: &str| {
            PathGate::with(
                StorageMap::from_mountinfo(table),
                std::time::Duration::from_millis(300),
                std::time::Duration::MAX,
            )
        };
        let folder = std::path::PathBuf::from("/media-usb-test/retroarch/saves");
        let roots = || {
            vec![PersistentStateRoot::configured(
                StateEmulator::RetroArch,
                folder.clone(),
                None,
            )]
        };
        // It answered once, on the USB drive's mount: remembered.
        let first = gate(with_usb);
        first.note_answered(&folder);
        let known = first.remembered_mounts();
        assert!(!known.is_empty());
        let missing = |_: std::path::PathBuf| Storage::Missing;
        // Pulled out: the mount has gone and the folder is not there.
        let pulled = gate(without_usb);
        pulled.remember_mounts(known.clone());
        let (answering, silent) = roots_that_answer(roots(), &pulled, missing);
        assert!(answering.is_empty());
        assert_eq!(silent.folders, std::slice::from_ref(&folder));
        assert!(
            silent.warnings[0].ends_with(DISCONNECTED),
            "{:?}",
            silent.warnings
        );
        // The drive is there, the folder is not: missing, read as before.
        let there = gate(with_usb);
        there.remember_mounts(known);
        let (answering, silent) = roots_that_answer(roots(), &there, missing);
        assert_eq!(answering.len(), 1);
        assert!(silent.folders.is_empty());
        // Never remembered (an older kept list): as before.
        let (answering, silent) = roots_that_answer(roots(), &gate(without_usb), missing);
        assert_eq!(answering.len(), 1);
        assert!(silent.folders.is_empty());
    }

    /// Review L1: a page other than the Save Centre (Memory cards, Save
    /// manager) given the remembered mounts finds a card folder on a
    /// pulled-out drive disconnected, never "no memory cards".
    #[test]
    fn the_memory_cards_page_knows_a_pulled_out_drive_from_the_saved_record() {
        use archivefs_core::bounded_paths::{PathGate, Storage, with_gate};
        use archivefs_core::repair::duplicate_storage::StorageMap;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save-folder-mounts.json");
        let folder = std::path::PathBuf::from("/media-l1-test/pcsx2/memcards");
        let mut known = std::collections::BTreeMap::new();
        known.insert(folder.clone(), std::path::PathBuf::from("/media-l1-test"));
        folder_mounts::write(&file, &known).unwrap();
        let gate = std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo("1 1 8:1 / / rw - ext4 /dev/a rw\n"),
            std::time::Duration::from_millis(200),
            std::time::Duration::MAX,
        ));
        folder_mounts::remember_into(&gate, Some(&file));
        let cards = with_gate(&gate, || {
            archivefs_core::memory_card_manager::discovery::find_cards_in(&folder, None)
        });
        assert!(cards.is_empty());
        assert_eq!(gate.not_answering(), [(folder, Storage::Disconnected)]);
    }

    /// The remembered mounts survive a restart (written and read back); a
    /// missing file is none.
    #[test]
    fn remembered_folder_mounts_are_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save-folder-mounts.json");
        assert!(folder_mounts::read(&file).is_empty());
        let mut known = std::collections::BTreeMap::new();
        known.insert("/media-usb/saves".into(), "/media-usb".into());
        folder_mounts::write(&file, &known).unwrap();
        assert_eq!(folder_mounts::read(&file), known);
    }

    /// R6 (review C): a PS2 Save Vault restore or a Save Editor Apply/Undo
    /// runs on its own thread. A check that ran beside it is never shown as
    /// the state after it, and the list is checked again once it is done.
    #[test]
    fn a_save_vault_or_save_editor_write_counts_as_a_save_change() {
        let mut saves = SavesStatesState::default();
        let (generation, epoch) = (saves.generation, saves.change_epoch);
        let quiet = (0, 0);
        assert!(saves.accepts_check_given(generation, epoch, quiet));
        // A write starts while a check runs: the check stops and is dropped.
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        saves.cancel = Some(cancel.clone());
        saves.follow_outside_writes((1, 0));
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!saves.accepts_check_given(generation, epoch, (1, 0)));
        let during = saves.change_epoch;
        assert!(
            !saves.accepts_check_given(generation, during, (1, 0)),
            "nothing is taken over while it writes"
        );
        assert!(!saves.wants_recheck(), "no check starts while it writes");
        // Done: the list is from before and is checked again.
        saves.follow_outside_writes((0, 1));
        assert!(saves.changing.is_empty());
        assert!(saves.showing_past_list());
        assert!(saves.wants_recheck());
        assert!(!saves.accepts_check_given(generation, during, (0, 1)));
        let after = saves.change_epoch;
        assert!(saves.accepts_check_given(generation, after, (0, 1)));
        // A write that started and ended between two looks still counts,
        // also for a check finishing before the page looked again.
        saves.fresh_list_shown();
        assert!(
            !saves.accepts_check_given(generation, after, (0, 2)),
            "a write finished since the last look"
        );
        saves.follow_outside_writes((0, 2));
        assert!(saves.wants_recheck());
        assert_ne!(saves.change_epoch, after);
        // Looking again with nothing new changes nothing.
        saves.fresh_list_shown();
        let settled = saves.change_epoch;
        saves.follow_outside_writes((0, 2));
        assert_eq!(saves.change_epoch, settled);
        assert!(!saves.wants_recheck());
    }

    /// L2 (review C): the page asks for every listed save several times a
    /// frame; the serial claims are worked out once per game and library
    /// and must give exactly what working them out afresh gives.
    #[test]
    fn worked_out_serial_claims_match_a_fresh_look() {
        let game = ps1_game(1, &["SLUS-00067", "SLUS-00908"]);
        // Shares SLUS-00908 with `game`; lists its own code twice.
        let twin = ps1_game(2, &["slus-00908", "SCES-00344", "SCES-00344"]);
        let library = vec![game.clone(), twin.clone()];
        let unique = ps1_unique_serials(&game, &library);
        assert_eq!(
            unique.iter().map(String::as_str).collect::<Vec<_>>(),
            ["SLUS-00067"]
        );
        let twin_unique = ps1_unique_serials(&twin, &library);
        assert_eq!(
            twin_unique.iter().map(String::as_str).collect::<Vec<_>>(),
            ["SCES-00344"],
            "a game listing its own code twice still claims it once"
        );
        let found = NameMatches::default();
        for serial in [
            "SLUS-00067",
            "slus-00067",
            "SLUS-00908",
            "SCES-00344",
            "SLUS-99999",
        ] {
            let record = ps1_card_save(serial);
            for (each, worked_out) in [(&game, &unique), (&twin, &twin_unique)] {
                assert_eq!(
                    game_association_listed(
                        &record,
                        each,
                        &library,
                        &Default::default(),
                        &found,
                        Some(worked_out)
                    ),
                    game_association(&record, each, &library, &Default::default()),
                    "{serial} for game {}",
                    each.archive.id
                );
            }
        }
    }

    #[test]
    fn missing_ambiguous_or_shared_serials_stay_in_the_full_list_only() {
        use archivefs_core::game_identity::IdentityStatus;
        let game = ps1_game(1, &["SLUS-00067"]);
        let library = vec![game.clone()];

        let mut missing = ps1_card_save("SLUS-00067");
        missing.game_identity.clear();
        assert_eq!(
            game_association(&missing, &game, &library, &Default::default()),
            None
        );

        let mut unknown = ps1_card_save("SLUS-00067");
        unknown.game_identity[0].status = IdentityStatus::Missing;
        assert_eq!(
            game_association(&unknown, &game, &library, &Default::default()),
            None
        );

        let mut conflicting = ps1_card_save("SLUS-00067");
        conflicting
            .game_identity
            .push(ps1_identity("SCES-00344", IdentityStatus::Candidate));
        assert_eq!(
            game_association(&conflicting, &game, &library, &Default::default()),
            None
        );

        // Two library games share the serial: no guess between them.
        let twin = ps1_game(2, &["SLUS-00067"]);
        let shared = vec![game.clone(), twin.clone()];
        let record = ps1_card_save("SLUS-00067");
        assert_eq!(
            game_association(&record, &game, &shared, &Default::default()),
            None
        );
        assert_eq!(
            game_association(&record, &twin, &shared, &Default::default()),
            None
        );

        // Only saves inside a card qualify: not the card itself, and not a
        // loose save file that merely carries a serial.
        let mut card = ps1_card_save("SLUS-00067");
        card.state_type = PersistentStateType::MemoryCard;
        assert_eq!(
            game_association(&card, &game, &library, &Default::default()),
            None
        );
        let mut loose = ps1_card_save("SLUS-00067");
        loose.container_path = None;
        assert_eq!(
            game_association(&loose, &game, &library, &Default::default()),
            None
        );

        // A game whose serial is not verified offers nothing to match.
        let mut unverified = ps1_game(4, &["SLUS-00067"]);
        if let Some(report) = unverified.archive.identity_report.as_mut() {
            report.evidence[0].status = IdentityStatus::Candidate;
        }
        assert_eq!(
            game_association(
                &record,
                &unverified,
                std::slice::from_ref(&unverified),
                &Default::default()
            ),
            None
        );
    }

    #[test]
    fn the_game_search_ignores_case_and_needs_the_whole_text() {
        assert!(contains_ignore_case("Banjo-Kazooie (U) [!]", "kazooie"));
        assert!(contains_ignore_case("Banjo-Kazooie", "BANJO-K"));
        assert!(!contains_ignore_case("Banjo", "banjo-tooie"));
        assert!(!contains_ignore_case("Banjo", ""));
    }

    #[test]
    fn a_state_named_after_the_file_inside_an_archive_finds_its_game() {
        use archivefs_core::save_library::state_names::{Candidate, FilenameMatch, match_state};
        use archivefs_core::{MemberKeyEvidence, MemberKeyScope, StoredMemberKey};
        let key = |id: i64, name: &str, scope| StoredMemberKey {
            key: archivefs_core::archive_member::MemberKey {
                archive_id: Some(id),
                member_name: name.into(),
                sha1: None,
            },
            evidence: MemberKeyEvidence::NameOnly,
            scope,
        };
        let candidate = |id: i64, path: &str| Candidate {
            id,
            content: path.into(),
            members: Vec::new(),
        };
        let mut games = vec![
            candidate(1, "/roms/Pack 7.zip"),
            candidate(2, "/roms/Other.sfc"),
        ];
        let state = std::path::Path::new("/saves/Hero Quest (USA).srm");
        assert_eq!(match_state(state, &games), FilenameMatch::Unmatched);
        let keys = std::collections::HashMap::from([
            (
                1,
                key(1, "Hero Quest (USA).sfc", MemberKeyScope::ArchiveMember),
            ),
            // A loose file adds nothing: its name is already the game's own.
            (2, key(2, "Other.sfc", MemberKeyScope::WholeFile)),
        ]);
        fill_member_names(&mut games, &keys);
        fill_member_names(&mut games, &keys);
        assert_eq!(games[0].members, ["Hero Quest (USA).sfc"]);
        assert!(games[1].members.is_empty());
        assert_eq!(match_state(state, &games), FilenameMatch::Unique(1));
    }
}

#[cfg(test)]
mod save_centre_note_tests {
    use super::*;

    /// ORACLE 2026-12-23: the note above a past list says what happens next
    /// in each state; it never asks for Refresh while the check will start
    /// by itself.
    #[test]
    fn the_past_list_note_says_what_happens_next() {
        let what = "These are your saves from 2 minutes ago.";
        assert_eq!(
            past_list_words(what, false, None, false),
            "These are your saves from 2 minutes ago. They are checked again as soon as your library is ready."
        );
        assert!(past_list_words(what, true, None, true).contains("checking them again"));
        let failed = past_list_words(what, false, Some("drive gone"), true);
        assert!(failed.contains("did not finish (drive gone)"));
        assert!(past_list_words(what, false, None, true).contains("Press Refresh"));
    }

    /// The icon of an icon button ends before the text begins (it lay on
    /// the first letter of every button in the row).
    #[test]
    fn an_icon_button_s_icon_never_covers_its_text() {
        let button = egui::Rect::from_min_size(egui::pos2(100.0, 0.0), egui::vec2(200.0, 40.0));
        let icon = icon_slot(button);
        assert!(icon.right() + 4.0 <= button.left() + ICON_BUTTON_PADDING);
        assert!(icon.left() >= button.left() + 4.0);
    }

    /// A row of icon buttons in a narrow room wraps whole buttons onto the
    /// next line: none is cut by the edge or squeezed into what is left.
    #[test]
    fn icon_buttons_that_do_not_fit_the_line_wrap_whole() {
        let ctx = egui::Context::default();
        let room = 420.0_f32;
        let mut rects = Vec::new();
        for _ in 0..2 {
            rects.clear();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(room, 400.0), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for label in [
                                    "Save Editor",
                                    "Memory Cards",
                                    "PS2 Save Vault",
                                    "Save Manager",
                                    "Emulator Setup",
                                ] {
                                    let response = icon_button(ui, NavIcon::Card, label, false);
                                    rects.push((label, response.rect));
                                }
                            });
                        });
                    });
                },
            );
        }
        let left = rects[0].1.left();
        for (label, rect) in &rects {
            assert!(
                rect.right() <= left + room + 0.5,
                "{label} ends at {} past the room's edge {}",
                rect.right(),
                left + room
            );
        }
        assert!(
            rects.last().unwrap().1.top() > rects[0].1.top(),
            "the last button moved to a later line"
        );
    }
}

//! "Organise my games": preview, one approval, move, verify, Undo.
//!
//! Planning runs on a worker and only reads. Nothing moves until the person
//! presses the approval button on the preview (or has explicitly switched on
//! automatic organising of confirmed games). Moves go through the shared
//! journalled organiser, so every batch appears in History with Undo.

use archivefs_core::dat::rename_apply::EntryState;
use archivefs_core::folder_platform_check::Finding;
pub(super) use archivefs_core::folder_platform_check::organise::RETROARCH_UNSURE;
use archivefs_core::folder_platform_check::organise::folder_move::{
    self, FolderMoveRecord, FolderPreview,
};
use archivefs_core::folder_platform_check::organise::{
    self as org, ChosenGame, FolderCandidate, RootPlan, Summary, UnknownGame,
};
use archivefs_core::retroarch_playlist_relink::{self as relink, RelinkReport};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Preferences kept beside the library database. Automatic organising is
/// off unless the person switches it on.
pub(super) const PREFERENCES_FILE: &str = "organise-preferences.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Preferences {
    #[serde(default)]
    pub auto_organise_confirmed: bool,
}

pub(super) fn preferences_path() -> Option<PathBuf> {
    archivefs_core::default_database_path()
        .ok()
        .map(|db| db.with_file_name(PREFERENCES_FILE))
}

pub(super) fn load_preferences(path: Option<&Path>) -> Preferences {
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub(super) fn save_preferences(path: &Path, preferences: &Preferences) -> Result<(), String> {
    let text = serde_json::to_string_pretty(preferences).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// What one approved run did, in the person's terms.
#[derive(Debug, Clone, Default)]
pub(super) struct Report {
    pub organised: usize,
    pub to_unknown: usize,
    pub already_correct: usize,
    pub collisions: usize,
    pub left_alone: usize,
    pub failed: Vec<String>,
    /// Stop was pressed during the run.
    pub stopped: bool,
    /// Games and folders Stop left where they were, untouched (not failures).
    pub not_reached: usize,
    /// Destination folders that the run created.
    pub created_folders: Vec<PathBuf>,
    pub retroarch: RelinkReport,
    /// What happened to ES-DE's gamelists, if they were involved.
    pub es_de: Option<String>,
    /// What RomM is predicted to do with each moved game's entry (nothing
    /// is sent to RomM).
    pub romm: Option<String>,
    /// Systems RomM should rescan (old and new folders).
    pub romm_platforms: BTreeSet<String>,
    pub transactions: Vec<String>,
    /// Whole game folders moved.
    pub folders_moved: usize,
    /// Set members (tracks, discs) that moved with their set.
    pub set_members_moved: usize,
    /// Saves beside games that moved with them (never counted as games).
    pub saves_moved: usize,
    /// RetroArch was open during Apply and EmuWiz could not tell which game.
    pub retroarch_notice: Option<&'static str>,
    /// Interrupted earlier folder moves settled before this run.
    pub recovered: Vec<String>,
}

impl Report {
    /// What Stop did, in plain words: what is finished, what stays as it was,
    /// and whether Undo can put it back. Empty when Stop was not pressed.
    pub(super) fn stop_lines(&self) -> Vec<String> {
        if !self.stopped {
            return Vec::new();
        }
        let moved = self.organised + self.to_unknown;
        let games = |n: usize| format!("{n} game{}", if n == 1 { "" } else { "s" });
        vec![
            format!(
                "You pressed Stop. {} {} already moved and stay{} in {}.",
                games(moved),
                if moved == 1 { "was" } else { "were" },
                if moved == 1 { "s" } else { "" },
                if moved == 1 {
                    "its new place"
                } else {
                    "their new places"
                },
            ),
            format!(
                "{} not touched and still where {} {}.",
                if self.not_reached == 1 {
                    "1 more was".to_string()
                } else {
                    format!("{} more were", self.not_reached)
                },
                if self.not_reached == 1 { "it" } else { "they" },
                if self.not_reached == 1 { "was" } else { "were" },
            ),
            if self.transactions.is_empty() && self.folders_moved == 0 {
                "Nothing was moved, so there is nothing to undo.".to_string()
            } else {
                "Undo puts back what was moved; run Organise again to do the rest.".to_string()
            },
        ]
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "Organised {} game{} into their system folders; {} moved to Unnamed/Unknown.",
            self.organised,
            if self.organised == 1 { "" } else { "s" },
            self.to_unknown
        )];
        lines.extend(self.stop_lines());
        lines.push(format!(
            "Already correct: {}. Collisions left untouched: {}. Left for you to review: {}. Failed: {}.",
            self.already_correct,
            self.collisions,
            self.left_alone,
            self.failed.len()
        ));
        if self.folders_moved > 0 {
            lines.push(format!(
                "{} of these {} whole game folder{}, moved as one unit with every file inside unchanged.",
                self.folders_moved,
                if self.folders_moved == 1 { "is a" } else { "are" },
                if self.folders_moved == 1 { "" } else { "s" }
            ));
        }
        if let Some(notice) = self.retroarch_notice {
            lines.push(notice.to_string());
        }
        if self.saves_moved > 0 {
            lines.push(format!(
                "{} save{} beside {} moved with {}, keeping {} name{}.",
                self.saves_moved,
                if self.saves_moved == 1 { "" } else { "s" },
                if self.saves_moved == 1 {
                    "its game"
                } else {
                    "their games"
                },
                if self.saves_moved == 1 { "it" } else { "them" },
                if self.saves_moved == 1 {
                    "its"
                } else {
                    "their"
                },
                if self.saves_moved == 1 { "" } else { "s" },
            ));
        }
        if self.set_members_moved > 0 {
            lines.push(format!(
                "{} track or disc file{} moved together with {} set.",
                self.set_members_moved,
                if self.set_members_moved == 1 { "" } else { "s" },
                if self.set_members_moved == 1 {
                    "its"
                } else {
                    "their"
                }
            ));
        }
        for line in &self.recovered {
            lines.push(line.clone());
        }
        for folder in &self.created_folders {
            lines.push(format!("Created folder {}.", folder.display()));
        }
        for failure in self.failed.iter().take(20) {
            lines.push(format!("Not moved: {failure}"));
        }
        if self.retroarch.retroarch_running {
            lines.push("RetroArch is open, so its playlists were not updated. Close RetroArch and run Organise again to re-link them; nothing else is affected.".into());
        } else if !self.retroarch.rewritten.is_empty() {
            lines.push(format!(
                "RetroArch: re-linked {} playlist entr{} in {} file{} (the previous version of each is kept beside it).",
                self.retroarch.items,
                if self.retroarch.items == 1 { "y" } else { "ies" },
                self.retroarch.rewritten.len(),
                if self.retroarch.rewritten.len() == 1 { "" } else { "s" },
            ));
        }
        for (file, why) in &self.retroarch.skipped {
            lines.push(format!(
                "RetroArch playlist {} was not changed: {why}.",
                file.display()
            ));
        }
        lines.extend(self.es_de.clone());
        lines.extend(self.romm.clone());
        if !self.romm_platforms.is_empty() && self.organised + self.to_unknown > 0 {
            lines.push(format!(
                "RomM: run a Quick scan of {} so it sees the new locations. EmuWiz never edits RomM's database.",
                self.romm_platforms.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        if !self.transactions.is_empty() {
            lines.push(
                "Every move is journalled. To put everything back, use Undo here or in History."
                    .into(),
            );
        }
        lines
    }
}

/// Game folders in a preview, with what will happen to each.
pub(super) type FolderPreviews = Vec<(FolderCandidate, FolderPreview)>;

/// A finished preview: plans, folder moves, and games no plan covers.
/// Plans, folder previews, games no plan covers, and which destination
/// folders already exist (asked once on the worker, kept in the preview).
type Planned = (
    Vec<RootPlan>,
    FolderPreviews,
    Vec<(PathBuf, String)>,
    FolderLooks,
);

/// What the worker found at the preview's destination folders.
#[derive(Default)]
struct FolderLooks {
    existing: std::collections::HashSet<PathBuf>,
    /// The drive did not answer, was not looked at, or may not be read.
    unchecked: std::collections::HashSet<PathBuf>,
}

enum Message {
    Planned(Result<Planned, String>, bool),
    Applied(
        Box<Report>,
        Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
        Vec<FolderMoveRecord>,
    ),
    /// Only interrupted folder moves were settled; nothing new was moved.
    Settled(Box<Report>),
    /// An Undo on the worker finished, or stopped between two records.
    Undone(Box<UndoOutcome>),
}

/// Folder-move records left for this release to finish or a person to
/// review: (interrupted moves or Undos, unreadable records).
pub(super) fn pending_folder_moves() -> (usize, usize) {
    match archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir() {
        Ok(journal) => (
            folder_move::interrupted(&journal).len(),
            folder_move::unreadable(&journal).len(),
        ),
        Err(_) => (0, 0),
    }
}

/// Reports unreadable folder-move records (left untouched) and settles
/// every interrupted folder move or Undo from the files and the library.
fn settle_folder_moves(journal: &Path, report: &mut Report) {
    // A folder-move record this release cannot read (damaged, or written by
    // a newer EmuWiz) is reported and left untouched, never skipped silently.
    for (path, why) in folder_move::unreadable(journal) {
        report.failed.push(format!(
            "A folder-move record cannot be read and was left untouched: {} ({why}). Review it before moving that folder again.",
            path.display()
        ));
    }
    for mut record in folder_move::interrupted(journal) {
        match folder_move::recover(&mut record, journal) {
            Ok(state) => report.recovered.push(format!(
                "An interrupted earlier move of {} was settled: {state:?}.",
                record.source.display()
            )),
            Err(why) => report.failed.push(format!(
                "An interrupted earlier move of {} needs review: {why}",
                record.source.display()
            )),
        }
    }
    // Games that were trading names when the program stopped.
    for settled in archivefs_core::dat::rom_organisation::swap_groups::settle_unfinished(journal) {
        use archivefs_core::dat::rom_organisation::swap_groups::Settled;
        match settled {
            Settled::Finished(_) => report.recovered.push(
                "A swap of game names that was being finished when the program stopped was already complete."
                    .into(),
            ),
            Settled::PutBack(_) => report.recovered.push(
                "A swap of game names was interrupted. Every game has its earlier name again."
                    .into(),
            ),
            Settled::Waiting(_, why) => report.failed.push(format!(
                "A swap of game names was interrupted and is not settled yet: {why}. Undo it in History to put every name back."
            )),
        }
    }
}

/// What the worker has done so far, read by the page every frame. The worker
/// writes; the page only reads, and never waits on it.
#[derive(Default)]
pub(super) struct Progress {
    /// Games and game folders the approved run will move.
    pub total: AtomicUsize,
    /// Of those, how many have been dealt with (moved, or refused with a reason).
    pub done: AtomicUsize,
    /// Stop asked for: the run finishes the move it is on and goes no further.
    pub cancel: Arc<AtomicBool>,
}

impl Progress {
    pub(super) fn counts(&self) -> (usize, usize) {
        let total = self.total.load(Ordering::Relaxed);
        (self.done.load(Ordering::Relaxed).min(total), total)
    }
}

/// Plain lines for the working panel: what has happened, what is left, what
/// comes next. Pure so it can be tested.
pub(super) fn progress_lines(
    moving: bool,
    done: usize,
    total: usize,
    stopping: bool,
) -> Vec<String> {
    if !moving {
        return vec![
            "Step 1 of 2: working out where each game belongs. Nothing is moved in this step."
                .into(),
            "Next: your preview, or the moves you switched on automatic organising for.".into(),
        ];
    }
    let left = total.saturating_sub(done);
    let mut lines = vec![
        format!("Step 2 of 2: moved {done} of {total}. {left} left."),
        if stopping {
            "Stopping after the move in progress. Everything already moved stays journalled, with Undo.".into()
        } else if left == 0 {
            "Next: checking the results and updating your library.".into()
        } else {
            format!("Next: the remaining {left}, then your library is updated.")
        },
    ];
    lines.push("Protected: nothing is overwritten, renamed or recompressed; each move is journalled and Undo puts it back.".into());
    lines
}

/// Plain lines for the working panel while an Undo runs. Pure so it can be tested.
pub(super) fn undo_progress_lines(done: usize, total: usize, stopping: bool) -> Vec<String> {
    let left = total.saturating_sub(done);
    vec![
        format!("Put back {done} of {total} record(s). {left} left."),
        if stopping {
            "Stopping after the record in progress. What is not put back yet stays journalled: press Undo again to finish it.".into()
        } else {
            "You can keep using EmuWiz. Each record is journalled; nothing is overwritten.".into()
        },
    ]
}

#[derive(Default)]
pub(super) enum Phase {
    #[default]
    Idle,
    Working(&'static str),
    /// Plans, folder moves, counts, and picked games no plan covers (outside
    /// every source folder, or nothing to plan), each with its reason.
    Preview(
        Vec<RootPlan>,
        FolderPreviews,
        Summary,
        Vec<(PathBuf, String)>,
    ),
    Done(Box<Report>),
    Failed(String),
}

/// Preview lines for picked games that no plan covers, so a preview of only
/// such games explains itself instead of showing zero. Lists at most 50.
pub(super) fn excluded_lines(excluded: &[(PathBuf, String)]) -> Vec<String> {
    if excluded.is_empty() {
        return Vec::new();
    }
    let n = excluded.len();
    let mut lines = vec![format!(
        "{n} picked game{} not included in this preview and will not be moved:",
        if n == 1 { " is" } else { "s are" }
    )];
    for (path, why) in excluded.iter().take(50) {
        lines.push(format!("Not moved: {} - {why}", path.display()));
    }
    if n > 50 {
        lines.push(format!("...and {} more.", n - 50));
    }
    lines
}

/// Folder moves in a preview: (to move, already in place, refused).
pub(super) fn folder_counts(folders: &FolderPreviews) -> (usize, usize, usize) {
    let mut counts = (0, 0, 0);
    for (_, preview) in folders {
        match preview {
            FolderPreview::Move(_) => counts.0 += 1,
            FolderPreview::AlreadyInPlace => counts.1 += 1,
            FolderPreview::Refused(_) => counts.2 += 1,
        }
    }
    counts
}

#[derive(Default)]
pub(super) struct State {
    pub phase: Phase,
    /// Also move checked games with no identifiable system to Unnamed/Unknown.
    pub include_unknown: bool,
    /// Set after a run changed the library, so Blue reloads it.
    pub library_changed: bool,
    /// The last applied transactions, for Undo.
    pub applied: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
    /// The last run's folder moves, for Undo.
    pub applied_folders: Vec<FolderMoveRecord>,
    pub undo_message: Option<String>,
    /// Interrupted and unreadable folder-move records, as of the last
    /// preview or run (read once when the page first shows, if unknown).
    pub pending_folder_moves: Option<(usize, usize)>,
    receiver: Option<Receiver<Message>>,
    /// Counts and the stop request of the run in progress.
    pub progress: Arc<Progress>,
    /// The working phase is the moving step (not the preview step).
    pub moving: bool,
    /// The working phase is an Undo (its own words; the page stays locked).
    pub undoing: bool,
    /// Destination folders that already exist, as the preview found them
    /// (Apply checks again): the preview never asks the disk while drawing.
    pub existing_folders: std::collections::HashSet<PathBuf>,
    /// Destination folders the preview could not check (a drive that did not
    /// answer): never called "new".
    pub unchecked_folders: std::collections::HashSet<PathBuf>,
    /// What the running Undo is for: None = the last run, Some(id) = one folder move.
    undo_scope: Option<String>,
    /// The working phase is settling interrupted folder moves.
    pub settling: bool,
    /// The person asked to close while a change runs: close once it has ended.
    pub close_when_done: bool,
    /// "Close anyway" was chosen after a stuck step: the close goes through.
    pub close_anyway: bool,
    /// What else is changing the library now (a scan, a rename, a History
    /// Undo), set by the app every frame. Moving and Undo never start beside it.
    pub other_change: Option<&'static str>,
    /// The completed (Committed) folder moves in the journal, newest first:
    /// only a view, read again after every run or Undo. None = not read yet.
    pub committed: Option<Vec<ListedFolderMove>>,
    listing: Option<Receiver<(Vec<ListedFolderMove>, Vec<StoppedRun>)>>,
    /// Organisations that stopped part-way (or whose Undo did) with games
    /// still moved, from the journal, newest first. Read with `committed`.
    pub stopped_runs: Vec<StoppedRun>,
    /// Show every older folder move, not only the newest few.
    pub show_all_folder_moves: bool,
}

/// How long after the wish to stop or close (and after the last sign of
/// progress, whichever is later) "Close anyway" is offered. Progress moves per
/// library folder or record, not per game, so a long healthy step looks quiet:
/// the wait is long and the words say EmuWiz cannot tell.
pub(super) const CLOSE_ANYWAY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether "Close anyway" is offered. `since_wish` = how long ago the person
/// asked to stop or to close (None = never asked: the ordinary close just
/// keeps waiting); `quiet` = how long ago progress last moved.
pub(super) fn close_anyway_offered(
    since_wish: Option<std::time::Duration>,
    quiet: std::time::Duration,
) -> bool {
    since_wish.is_some_and(|wish| wish >= CLOSE_ANYWAY_AFTER && quiet >= CLOSE_ANYWAY_AFTER)
}

/// An organisation the journal shows as stopped part-way, with games still moved.
#[derive(Clone)]
pub(super) struct StoppedRun {
    pub transaction: archivefs_core::dat::rename_apply::RenameTransaction,
    /// Games still moved (what Undo would put back).
    pub moved: usize,
}

/// How many completed folder moves the page lists before "More".
pub(super) const FOLDER_MOVES_SHOWN: usize = 3;

/// One completed folder move the journal still holds, with what a look at
/// its places found (read on the worker, never while drawing).
#[derive(Clone)]
pub(super) struct ListedFolderMove {
    pub record: FolderMoveRecord,
    pub place: Place,
}

/// Where the moved folder is now, as far as a look could tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Found,
    /// Not where the move left it (Undo will refuse and say why).
    NotThere,
    /// The drive did not answer in time: not gone, only not checkable now.
    CannotCheckNow,
    /// Not looked at, because another place on the same drive did not answer.
    NotChecked,
    /// The place is there but this account may not look (a permission error):
    /// not a silent drive.
    NoAccess,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.receiver.is_some()
    }

    /// Tests only: a worker is "running" an Undo until `stop_pretending`.
    #[cfg(test)]
    pub(super) fn pretend_undo_running(&mut self) {
        let (sender, receiver) = mpsc::channel();
        // Kept alive for the test's length, so the receiver stays connected.
        std::mem::forget(sender);
        self.receiver = Some(receiver);
        self.undoing = true;
    }

    #[cfg(test)]
    pub(super) fn stop_pretending(&mut self) {
        self.receiver = None;
        self.undoing = false;
    }

    /// A change to the library's files is running (not only a preview):
    /// closing the window asks first.
    pub(super) fn changing(&self) -> bool {
        self.receiver.is_some() && (self.moving || self.undoing || self.settling)
    }

    /// Reads the journal's completed folder moves on a worker (never while
    /// drawing). Called by the page when it has no list yet.
    pub(super) fn list_committed(&mut self) {
        if self.committed.is_some() || self.listing.is_some() {
            return;
        }
        let Ok(journal) =
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        else {
            self.committed = Some(Vec::new());
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.listing = Some(receiver);
        // The last run is offered by its own button, not twice.
        let last_run: Vec<String> = self
            .applied
            .iter()
            .map(|t| t.transaction_id.clone())
            .collect();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send((
                list_committed_in(&journal),
                list_stopped_in(&journal, &last_run),
            ));
        });
    }

    /// Builds the preview on a worker. With `then_apply`, applies it straight
    /// away (only used when the person enabled automatic organising, and then
    /// only for confirmed games).
    pub(super) fn plan(
        &mut self,
        findings: Vec<Finding>,
        chosen: Vec<ChosenGame>,
        unknown: Vec<UnknownGame>,
        picked_folders: Vec<FolderCandidate>,
        then_apply: bool,
    ) {
        if self.busy() {
            return;
        }
        self.undo_message = None;
        self.phase = Phase::Working("Preparing the preview. Nothing is moved yet.");
        self.moving = false;
        self.progress = Arc::new(Progress::default());
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let result = (|| {
                let config = archivefs_core::Config::load_default().map_err(|e| e.to_string())?;
                let roots = config.source_folders.clone();
                let refs: Vec<&Finding> = findings.iter().filter(|f| f.tier.is_movable()).collect();
                // Games that are folders move as whole folders.
                let (chosen_folders, chosen_files): (Vec<ChosenGame>, Vec<ChosenGame>) = chosen
                    .into_iter()
                    .partition(|g| std::fs::symlink_metadata(&g.path).is_ok_and(|m| m.is_dir()));
                let mut folders: Vec<FolderCandidate> = picked_folders;
                folders.extend(chosen_folders.into_iter().map(|g| FolderCandidate {
                    path: g.path,
                    platform: g.platform,
                    evidence: "your system choice".into(),
                    chosen: true,
                }));
                // Automatic runs only ever move confirmed single games.
                if !then_apply {
                    for found in org::found_game_folders(&roots) {
                        if !folders.iter().any(|f| f.path == found.path) {
                            folders.push(found);
                        }
                    }
                }
                let (mut plans, mut excluded) = org::plan_organisation_with_exclusions(
                    &refs,
                    &chosen_files,
                    &unknown,
                    &roots,
                    1,
                );
                for f in findings.iter().filter(|f| !f.tier.is_movable()) {
                    let note = (
                        f.path.clone(),
                        format!("{}: not moved ({}).", f.title, f.tier.label()),
                    );
                    match plans.first_mut() {
                        Some(first) => first.left_alone.push(note),
                        None => excluded.push(note),
                    }
                }
                let database = archivefs_core::default_database_path()
                    .and_then(archivefs_core::Database::open_read_only)
                    .map_err(|e| e.to_string())?;
                for plan in &mut plans {
                    if plan.plan.suggested().next().is_some() {
                        org::prepare(plan, &database).map_err(|reason| {
                            format!("The preview for {} could not be sealed: {reason}. Nothing was moved.", plan.root.display())
                        })?;
                    }
                }
                let mut folder_previews = org::preview_folders(&database, &roots, &folders);
                // Names an unfinished Undo still needs stay unused (EXCALIBUR).
                let journal =
                    archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                        .map_err(|e| e.to_string())?;
                org::hold_reserved_names(&mut plans, &mut folder_previews, &journal)?;
                // A game whose saves the move would leave behind stays put,
                // with the reason (PANTHEON-SAVES); Apply asks again.
                org::hold_for_saves(&mut plans, &database);
                // Ask the disk once, here: drawing the preview never does.
                let mut watch = DriveWatch::new();
                let mut looks = FolderLooks::default();
                for plan in &plans {
                    for entry in plan.plan.suggested() {
                        let Some(parent) = entry.destination_path.parent() else {
                            continue;
                        };
                        if looks.existing.contains(parent) || looks.unchecked.contains(parent) {
                            continue;
                        }
                        match watch.look(parent) {
                            Look::Answer(Ok(())) => {
                                looks.existing.insert(parent.to_path_buf());
                            }
                            Look::Answer(Err(error))
                                if error.kind() == std::io::ErrorKind::NotFound => {}
                            _ => {
                                looks.unchecked.insert(parent.to_path_buf());
                            }
                        }
                    }
                }
                Ok((plans, folder_previews, excluded, looks))
            })();
            let _ = sender.send(Message::Planned(result, then_apply));
        });
    }

    /// The person's one approval for every Suggested entry in the preview.
    pub(super) fn approve(&mut self) {
        // The preview stays on screen when this refuses, with the reason.
        if self.refuse_beside_other_change() {
            return;
        }
        let Phase::Preview(plans, folders, _, _) = std::mem::take(&mut self.phase) else {
            return;
        };
        self.start_apply(plans, folders);
    }

    /// The one check for every start (Move, automatic organising after
    /// identifying, Undo, finishing interrupted moves): refuses with a visible
    /// reason while a scan, a rename or a History Undo runs.
    fn refuse_beside_other_change(&mut self) -> bool {
        let Some(why) = self.other_change else {
            return false;
        };
        self.undo_message = Some(format!(
            "Nothing was changed: {why} is running. Try again when it has finished."
        ));
        true
    }

    fn start_apply(&mut self, plans: Vec<RootPlan>, folders: FolderPreviews) {
        if self.refuse_beside_other_change() {
            self.phase = Phase::Failed(self.undo_message.clone().unwrap_or_default());
            return;
        }
        // A refusal from an earlier press is over once a run really starts.
        self.undo_message = None;
        self.phase = Phase::Working("Moving the approved games. Each move is journalled.");
        self.moving = true;
        let progress = Arc::new(Progress::default());
        progress.total.store(
            plans
                .iter()
                .map(|plan| plan.plan.suggested().count())
                .sum::<usize>()
                + folders
                    .iter()
                    .filter(|(_, preview)| matches!(preview, FolderPreview::Move(_)))
                    .count(),
            Ordering::Relaxed,
        );
        self.progress = progress.clone();
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            // A writer gate closed by another EmuWiz program pauses the
            // journal writes (Cancel stops waiting), as in Rename Games.
            let (mut report, transactions, records) =
                archivefs_core::dat::rename_apply::gate_pause::during(
                    gate_pause_for(&progress),
                    || apply_plans(&plans, &folders, &progress),
                );
            report.stopped = progress.cancel.load(Ordering::Relaxed);
            let _ = sender.send(Message::Applied(Box::new(report), transactions, records));
        });
    }

    /// Settles interrupted folder moves and Undos without moving anything
    /// new, for when no preview has anything to organise.
    pub(super) fn finish_interrupted(&mut self) {
        if self.busy() || self.refuse_beside_other_change() {
            return;
        }
        self.undo_message = None;
        self.phase = Phase::Working("Finishing interrupted folder moves. Nothing new is moved.");
        self.settling = true;
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let mut report = Report::default();
            match archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir() {
                Ok(journal) => settle_folder_moves(&journal, &mut report),
                Err(error) => report
                    .failed
                    .push(format!("the journal folder is not available: {error}")),
            }
            let _ = sender.send(Message::Settled(Box::new(report)));
        });
    }

    /// "Look again": forget the list so the next frame reads it and every
    /// place afresh.
    pub(super) fn look_again(&mut self) {
        self.forget_listing();
    }

    /// The journal's list is out of date (a run, an Undo or a settle changed
    /// it): drop it and any look still in flight, so the next frame reads it again.
    fn forget_listing(&mut self) {
        self.committed = None;
        self.listing = None;
    }

    pub(super) fn poll(&mut self) {
        if let Some(listing) = &self.listing {
            match listing.try_recv() {
                Ok((list, stopped)) => {
                    self.committed = Some(list);
                    self.stopped_runs = stopped;
                    self.listing = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.committed = Some(Vec::new());
                    self.stopped_runs = Vec::new();
                    self.listing = None;
                }
            }
        }
        let Some(receiver) = &self.receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Message::Planned(result, then_apply)) => {
                self.receiver = None;
                if self.progress.cancel.load(Ordering::Relaxed) {
                    // Stopped before anything moved: the preview is dropped.
                    self.phase = Phase::Idle;
                    return;
                }
                match result {
                    Ok((plans, folders, _, _)) if then_apply => self.start_apply(plans, folders),
                    Ok((plans, folders, excluded, looks)) => {
                        self.existing_folders = looks.existing;
                        self.unchecked_folders = looks.unchecked;
                        self.pending_folder_moves = Some(pending_folder_moves());
                        let summary = org::summarise(&plans);
                        self.phase = Phase::Preview(plans, folders, summary, excluded);
                    }
                    Err(error) => self.phase = Phase::Failed(error),
                }
            }
            Ok(Message::Applied(report, transactions, records)) => {
                self.receiver = None;
                if report.organised + report.to_unknown > 0 {
                    self.library_changed = true;
                }
                // "Undo this organisation" is the last run only. An earlier
                // run's folder moves stay in the journal's list on this page
                // and its games in History, each as an entry of its own.
                self.applied = transactions;
                self.applied_folders = records;
                self.forget_listing();
                self.pending_folder_moves = Some(pending_folder_moves());
                self.phase = Phase::Done(report);
            }
            Ok(Message::Undone(outcome)) => {
                self.receiver = None;
                self.moving = false;
                self.undoing = false;
                let UndoOutcome {
                    message,
                    left_folders,
                    left_transactions,
                } = *outcome;
                match self.undo_scope.take() {
                    // The last run: what was not put back is what is left.
                    None => {
                        self.applied_folders = left_folders;
                        self.applied = left_transactions;
                    }
                    // One folder move: only that id may leave the last run's
                    // list, and only when it is back; a long Undo that was
                    // stopped earlier is not forgotten.
                    Some(id) => {
                        if left_folders.iter().all(|r| r.id != id) {
                            self.applied_folders.retain(|r| r.id != id);
                        }
                    }
                }
                self.forget_listing();
                self.library_changed = true;
                // An Undo that failed part-way leaves a record open: read it again.
                self.pending_folder_moves = None;
                self.undo_message = Some(message);
                self.phase = Phase::Idle;
            }
            Ok(Message::Settled(report)) => {
                self.receiver = None;
                self.settling = false;
                self.forget_listing();
                if !report.recovered.is_empty() {
                    self.library_changed = true;
                }
                self.pending_folder_moves = Some(pending_folder_moves());
                self.phase = Phase::Done(report);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.moving = false;
                self.undoing = false;
                self.settling = false;
                // The worker may have changed things before it stopped: read
                // the library and the journal again. The page's own lists
                // were not taken, so nothing that was undoable is lost.
                self.library_changed = true;
                self.pending_folder_moves = None;
                self.forget_listing();
                self.phase = Phase::Failed(
                    "Organising stopped unexpectedly. Any move already made is journalled; open History to review or Undo it.".into(),
                );
            }
        }
    }

    pub(super) fn take_library_changed(&mut self) -> bool {
        std::mem::take(&mut self.library_changed)
    }

    /// Undo of the last run, newest transaction first, on a worker: the
    /// window stays usable, the page is locked for these records, and
    /// "Stop after this move" ends it between two records. What was not put
    /// back stays in `applied`/`applied_folders`, so a second press finishes it.
    pub(super) fn undo(&mut self) {
        let ids: Vec<String> = self.applied_folders.iter().map(|r| r.id.clone()).collect();
        let transactions = self.applied.clone();
        self.start_undo(&ids, transactions, None);
    }

    /// How many games and folders "Undo this organisation" would put back.
    pub(super) fn last_run_count(&self) -> usize {
        undo_total(&self.applied_folders, &self.applied)
    }

    /// Puts back the games a stopped organisation left moved, chosen from the list.
    pub(super) fn undo_stopped_run(&mut self, id: &str) {
        let Some(run) = self
            .stopped_runs
            .iter()
            .find(|run| run.transaction.transaction_id == id)
        else {
            return;
        };
        let transaction = run.transaction.clone();
        self.start_undo(&[], vec![transaction], Some(id.to_string()));
    }

    /// Puts one completed folder move back, chosen from the journal's list.
    pub(super) fn undo_folder_move(&mut self, id: &str) {
        self.start_undo(&[id.to_string()], Vec::new(), Some(id.to_string()));
    }

    /// `scope`: None = the last run; Some(id) = that one folder move only
    /// (the last run's own lists are then touched only to drop that id).
    fn start_undo(
        &mut self,
        folder_ids: &[String],
        transactions: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
        scope: Option<String>,
    ) {
        if self.busy() || self.refuse_beside_other_change() {
            return;
        }
        let Ok(journal) =
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        else {
            self.undo_message = Some(
                "The journal folder cannot be read, so nothing was changed. Try again later."
                    .into(),
            );
            return;
        };
        self.undo_message = None;
        self.phase = Phase::Working("Putting the moves back. Each one is journalled.");
        self.moving = true;
        self.undoing = true;
        self.undo_scope = scope;
        let progress = Arc::new(Progress::default());
        progress.total.store(
            undo_total(&self.applied_folders, &transactions),
            Ordering::Relaxed,
        );
        self.progress = progress.clone();
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        let folder_ids = folder_ids.to_vec();
        crate::gui_v2::backend::spawn_worker(move || {
            // The journal is the truth, read here and never on the window
            // thread: a record it cannot give is named and left untouched,
            // never planned from the page's copy (which could overwrite it).
            let (folders, mut notes) = journal_folders(&journal, &folder_ids);
            let (fresh, more) = journal_transactions(&journal, transactions);
            notes.extend(more);
            progress
                .total
                .store(undo_total(&folders, &fresh), Ordering::Relaxed);
            let outcome = archivefs_core::dat::rename_apply::gate_pause::during(
                gate_pause_for(&progress),
                || run_undo(folders, fresh, notes, &journal, &progress),
            );
            let _ = sender.send(Message::Undone(Box::new(outcome)));
        });
    }
}

/// The journal's folder-move records for `ids`, oldest first (the worker takes
/// the newest first), and a note for each id the journal cannot give.
fn journal_folders(journal: &Path, ids: &[String]) -> (Vec<FolderMoveRecord>, Vec<String>) {
    let mut folders: Vec<FolderMoveRecord> = folder_move::records(journal)
        .into_iter()
        .filter(|r| ids.contains(&r.id))
        .collect();
    let notes = ids
        .iter()
        .filter(|id| !folders.iter().any(|r| &r.id == *id))
        .map(|id| {
            format!(
                "folder move {id} cannot be read from the journal and was left untouched (it is never overwritten)"
            )
        })
        .collect();
    folders.reverse();
    (folders, notes)
}

/// A game of an organisation entry: anything that is neither a companion
/// (a track or disc of a set, even one with its own library row) nor a save.
/// A picked file or a link without a library row is a game too.
fn is_game_entry(entry: &archivefs_core::dat::rename_apply::TransactionEntry) -> bool {
    use archivefs_core::dat::rom_organisation::{COMPANION_KEY, SAVE_KEY};
    !entry.unknown.contains_key(COMPANION_KEY) && !entry.unknown.contains_key(SAVE_KEY)
}

/// Whether any game of `transaction` is still moved (or half-moved) and so has
/// something to put back.
fn still_to_undo(transaction: &archivefs_core::dat::rename_apply::RenameTransaction) -> bool {
    transaction.entries.iter().any(|entry| {
        matches!(
            entry.state,
            EntryState::Applied
                | EntryState::Applying
                | EntryState::RollingBack
                | EntryState::RollbackFailed
        )
    })
}

/// Each page transaction as the journal holds it now. One already put back is
/// dropped (it must never be recorded as applied again); one the journal
/// cannot give is named and left untouched.
fn journal_transactions(
    journal: &Path,
    held: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
) -> (
    Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
    Vec<String>,
) {
    use archivefs_core::dat::rename_apply::journal::{journal_path, read_journal};
    use archivefs_core::dat::rename_apply::model::TransactionState;
    let mut fresh = Vec::new();
    let mut notes = Vec::new();
    for transaction in held {
        let id = transaction.transaction_id;
        match journal_path(journal, &id).map(|path| read_journal(&path)) {
            // Fully put back, or finalised: nothing left to undo.
            Some(Ok(now))
                if matches!(
                    now.state,
                    TransactionState::RolledBack | TransactionState::Finalised
                ) => {}
            // Undo is unavailable for it: said, never dropped quietly.
            Some(Ok(now)) if now.state == TransactionState::Finalising => notes.push(format!(
                "organisation {id} is being finalised, so Undo is not available for it here"
            )),
            // A stopped or partly failed run (ApplyFailed), a rollback a dead
            // worker left (RollingBack), a failed rollback: anything with a
            // game still moved goes to the rollback.
            Some(Ok(now)) if still_to_undo(&now) => fresh.push(now),
            // Nothing was ever moved (planned, or every entry refused).
            Some(Ok(_)) => {}
            _ => notes.push(format!(
                "organisation {id} cannot be read from the journal and was left untouched"
            )),
        }
    }
    (fresh, notes)
}

/// Games the Undo will put back: every applied entry, and each folder move
/// as one (it moves whole).
fn undo_total(
    folders: &[FolderMoveRecord],
    transactions: &[archivefs_core::dat::rename_apply::RenameTransaction],
) -> usize {
    folders.len()
        + transactions
            .iter()
            .map(|t| {
                t.entries
                    .iter()
                    .filter(|e| e.state == EntryState::Applied && is_game_entry(e))
                    .count()
                    .max(1)
            })
            .sum::<usize>()
}

/// How long one look at a folder's place may take before its drive counts as
/// not answering.
const PLACE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// `symlink_metadata` that gives up after `wait`: None = no answer in time
/// (the stuck look is left to finish on its own thread).
fn stat_bounded(path: &Path, wait: std::time::Duration) -> Option<std::io::Result<()>> {
    let (sender, receiver) = mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = sender.send(std::fs::symlink_metadata(&path).map(|_| ()));
    });
    receiver.recv_timeout(wait).ok()
}

/// What one bounded look found.
enum Look {
    Answer(std::io::Result<()>),
    /// No answer in time: this drive is now silent.
    TimedOut,
    /// Not looked at: the drive already did not answer.
    Skipped,
}

/// Bounded looks at places, remembering which DRIVE (mount) did not answer:
/// the places on it are then "cannot check now" without another wait, while
/// places on a healthy drive are still looked at.
struct DriveWatch {
    mounts: Vec<PathBuf>,
    silent: std::collections::HashSet<PathBuf>,
}

impl DriveWatch {
    fn new() -> Self {
        Self {
            mounts: mount_points(),
            silent: Default::default(),
        }
    }

    /// The mount a path is on: the longest mount point that is its prefix
    /// (read from the mount table, never from the drive itself).
    fn mount_of(&self, path: &Path) -> PathBuf {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(mount))
            .max_by_key(|mount| mount.components().count())
            .cloned()
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// One bounded look. Only a TIMEOUT makes a drive silent; a permission
    /// error is an answer. A place on a drive that went silent is not looked at.
    fn look(&mut self, path: &Path) -> Look {
        let mount = self.mount_of(path);
        if self.silent.contains(&mount) {
            return Look::Skipped;
        }
        match stat_bounded(path, PLACE_WAIT) {
            Some(answer) => Look::Answer(answer),
            None => {
                self.silent.insert(mount);
                Look::TimedOut
            }
        }
    }
}

/// Mount points from the kernel's table (a read of /proc, which a dead drive
/// cannot hang). Empty where there is no such table.
fn mount_points() -> Vec<PathBuf> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(field.replace("\\040", " ")))
        .collect()
}

/// Organisations the journal shows as stopped or half undone with games still
/// moved, newest first (History only says "review before undoing" for them).
fn list_stopped_in(journal: &Path, skip: &[String]) -> Vec<StoppedRun> {
    use archivefs_core::dat::rename_apply::model::TransactionState as T;
    let (transactions, _unreadable) =
        archivefs_core::dat::rename_apply::journal::list_journals(journal);
    let mut found: Vec<StoppedRun> = transactions
        .into_iter()
        .filter(|t| {
            // Applying = EmuWiz was closed during a move; offered unless a run
            // in this process is working on it right now.
            let state_ok = matches!(t.state, T::ApplyFailed | T::RollingBack | T::RollbackFailed)
                || (t.state == T::Applying
                    && !archivefs_core::dat::rename_apply::journal::is_transaction_live(
                        journal,
                        &t.transaction_id,
                    ));
            state_ok
                && still_to_undo(t)
                // Only a real organisation (games change folder): never a
                // rename in place or a step of a bulk rename.
                && archivefs_core::dat::rom_organisation::is_organisation_transaction(t)
                && archivefs_core::dat::rom_organisation::bulk_request::request_id_of(t).is_none()
                && t.entries.iter().any(|e| e.source_path.parent() != e.destination_path.parent())
                // The person has already decided about it.
                && t.recovery_resolution.is_none()
                && !skip.contains(&t.transaction_id)
        })
        .map(|transaction| {
            let moved = transaction
                .entries
                .iter()
                .filter(|e| {
                    is_game_entry(e)
                        && matches!(
                            e.state,
                            EntryState::Applied
                                | EntryState::Applying
                                | EntryState::RollingBack
                                | EntryState::RollbackFailed
                        )
                })
                .count();
            StoppedRun { transaction, moved }
        })
        .collect();
    found.sort_by(|a, b| {
        b.transaction
            .created_at_unix
            .cmp(&a.transaction.created_at_unix)
    });
    found
}

/// A rename EmuWiz ended in the middle of (closed, crashed, power cut), with
/// names still changed: told once after start and offered on Rename Games.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InterruptedRename {
    pub transaction_id: String,
    /// The sentence for the person, from what the journal can say.
    pub line: String,
    /// Every unfinished batch of it (a bulk rename's steps that were left
    /// part-way; else just this one): what Undo of this rename covers.
    pub batches: Vec<String>,
    /// Games the journal records with their new names.
    pub renamed: usize,
    /// Games of the left batches the run never reached (old names).
    pub not_reached: usize,
    /// When it stopped: its last recorded step, else when it started.
    pub stopped_at_unix: u64,
    /// It is an Undo that was itself interrupted.
    pub undo_interrupted: bool,
    /// Of `renamed`, the games of steps of this rename that had finished:
    /// Undo puts them back too.
    pub finished_renamed: usize,
    /// Games EmuWiz was renaming when it stopped: the record cannot say
    /// whether each has its new name or its old one (Undo checks each).
    pub in_flight: usize,
    /// Its Undo ran and was stopped by something in the way: the games that
    /// still have their new names.
    pub undo_stopped: Option<Vec<PathBuf>>,
    /// The run's own totals (one source for the card, History and Resume);
    /// `renamed`, `not_reached` and `in_flight` above come from it.
    pub counts: Option<archivefs_core::dat::rom_organisation::game_rename::RunCounts>,
    /// The whole rename as it was approved, when it can be finished instead
    /// of undone (never for an Undo that was interrupted).
    pub open: Option<archivefs_core::dat::rom_organisation::bulk_request::OpenRequest>,
}

/// One sentence of a run's totals, the same on the recovery card, in History
/// and in the resume note: "704 of 740 games renamed; 36 not started
/// (stopped after 4 of 36 parts)."
pub(crate) fn run_words(
    counts: &archivefs_core::dat::rom_organisation::game_rename::RunCounts,
) -> String {
    let mut text = format!(
        "{} of {} {} renamed",
        counts.renamed,
        counts.total,
        if counts.total == 1 { "game" } else { "games" }
    );
    if counts.in_flight > 0 {
        text.push_str(&format!("; {} being renamed", counts.in_flight));
    }
    if counts.put_back > 0 {
        text.push_str(&format!("; {} put back", counts.put_back));
    }
    let never = counts.not_started.saturating_sub(counts.put_back);
    if never > 0 {
        text.push_str(&format!("; {never} not started"));
    }
    if counts.parts_total > 1 && counts.parts_done < counts.parts_total {
        text.push_str(&format!(
            " (stopped after {} of {} parts)",
            counts.parts_done, counts.parts_total
        ));
    }
    text.push('.');
    text
}

/// The card's first line for an Undo that was itself interrupted.
pub(crate) const INTERRUPTED_UNDO: &str = "An Undo of a rename was interrupted.";

/// The card's first line for an Undo that something stopped.
pub(crate) const STOPPED_UNDO: &str = "An Undo of a rename could not finish.";

/// The general sentence when the journal cannot say which games or saves.
pub(crate) const INTERRUPTED_RENAME_GENERAL: &str =
    "A rename was interrupted. Undo puts the names back.";

/// Renames (in place, or a step of a bulk rename) EmuWiz ended during, with
/// names still changed, newest first, from the journals History has just
/// read (bounded): no journal is read again here. Never one running now, in
/// this window or another (it holds the lock beside its journal in
/// `journal`, EmuWiz's own data folder). Call it off the window thread.
pub(crate) fn interrupted_renames(
    journal: &Path,
    read: &[archivefs_core::dat::rename_apply::RenameTransaction],
) -> Vec<InterruptedRename> {
    use archivefs_core::dat::rename_apply::journal as j;
    use archivefs_core::dat::rename_apply::model::TransactionState as T;
    use archivefs_core::dat::rom_organisation::game_rename::rename_group_of;
    let mut transactions: Vec<&archivefs_core::dat::rename_apply::RenameTransaction> =
        read.iter().collect();
    transactions.sort_by_key(|t| std::cmp::Reverse(t.created_at_unix));
    let group_key = |t: &archivefs_core::dat::rename_apply::RenameTransaction| {
        rename_group_of(t).map(|group| group.id)
    };
    // Every rename the lock of unfinished_rename_paths holds, so none is a
    // dead end nobody can see: one left part-way, one stopped before any game
    // was renamed (its games wait), and an Undo that was itself interrupted.
    // ORACLE review B1: every record whose lock sends the person to the card
    // (rename_lock, the same decision the refusal reads) is on the card; and
    // a rename stopped before any game, which locks nothing, so the person
    // can close it with one press.
    use archivefs_core::dat::rom_organisation::game_rename::{
        WayOut, is_rename_in_place, rename_lock,
    };
    // ORACLE F1: a rename in place only, in both halves (an Organise move
    // is listed by Organise Library, where rename_lock sends it).
    // Window demonstration 2026-12-27: after a restart Rename Games said
    // nothing of an Undo that another file had stopped; only History did.
    let still_renamed = |e: &archivefs_core::dat::rename_apply::TransactionEntry| {
        matches!(
            e.state,
            EntryState::Applied | EntryState::RollingBack | EntryState::RollbackFailed
        )
    };
    let undo_stopped = |t: &archivefs_core::dat::rename_apply::RenameTransaction| {
        t.state == T::RollbackFailed
            && is_rename_in_place(t)
            && t.recovery_resolution.is_none()
            && t.entries.iter().any(still_renamed)
            && !archivefs_core::dat::rom_organisation::bulk_request::undo_left(
                journal,
                &t.transaction_id,
            )
    };
    let unfinished = |t: &archivefs_core::dat::rename_apply::RenameTransaction| {
        rename_lock(t).is_some_and(|(_, way)| way == WayOut::Card)
            || (is_rename_in_place(t)
                && matches!(t.state, T::Applying | T::RollingBack)
                && t.recovery_resolution.is_none()
                && t.entries
                    .iter()
                    .any(|e| is_game_entry(e) && e.state == EntryState::Planned))
            || undo_stopped(t)
    };
    // A bulk rename is told once, however many of its steps were left.
    let mut groups_told: std::collections::BTreeSet<String> = Default::default();
    let mut found: Vec<InterruptedRename> = transactions
        .iter()
        .filter(|t| {
            unfinished(t)
                && archivefs_core::dat::rom_organisation::is_organisation_transaction(t)
                && !j::is_transaction_live(journal, &t.transaction_id)
                && !j::running_elsewhere(journal, &t.transaction_id)
        })
        .filter(|t| match group_key(t) {
            Some(group) => groups_told.insert(group),
            None => true,
        })
        .map(|t| {
            // A bulk rename is batches in one group: say what the whole
            // group did (Undo puts back the whole group).
            let key = group_key(t);
            let batches: Vec<_> = match &key {
                Some(_) => transactions
                    .iter()
                    .copied()
                    .filter(|o| group_key(o) == key)
                    .collect(),
                None => vec![*t],
            };
            let left: Vec<_> = batches.iter().filter(|b| unfinished(b)).collect();
            let entries = || batches.iter().flat_map(|b| b.entries.iter());
            let undo_interrupted = left.iter().any(|b| b.state == T::RollingBack);
            let stopped = !undo_interrupted && left.iter().any(|b| undo_stopped(b));
            let finished_renamed = batches
                .iter()
                .filter(|b| !unfinished(b))
                .flat_map(|b| b.entries.iter())
                .filter(|e| is_game_entry(e) && e.state == EntryState::Applied)
                .count();
            let counts = key.as_deref().map(|group| {
                archivefs_core::dat::rom_organisation::game_rename::run_counts(read, group, None)
            });
            let from_counts = |own: usize,
                               pick: fn(
                &archivefs_core::dat::rom_organisation::game_rename::RunCounts,
            ) -> usize| { counts.as_ref().map_or(own, pick) };
            InterruptedRename {
                counts,
                line: if undo_interrupted {
                    INTERRUPTED_UNDO.into()
                } else if stopped {
                    STOPPED_UNDO.into()
                } else {
                    interrupted_rename_line(&batches)
                },
                undo_interrupted,
                undo_stopped: stopped.then(|| {
                    let mut files: Vec<PathBuf> = entries()
                        .filter(|e| is_game_entry(e) && still_renamed(e))
                        .map(|e| e.destination_path.clone())
                        .collect();
                    if files.is_empty() {
                        // Every game is back; saves of some are not.
                        files.extend(
                            entries()
                                .filter(|e| still_renamed(e))
                                .map(|e| e.destination_path.clone()),
                        );
                    }
                    files
                }),
                finished_renamed,
                transaction_id: t.transaction_id.clone(),
                batches: left.iter().map(|b| b.transaction_id.clone()).collect(),
                renamed: from_counts(
                    entries()
                        .filter(|e| is_game_entry(e) && e.state == EntryState::Applied)
                        .count(),
                    |c| c.renamed,
                ),
                // Games of the parts that were never journaled count too.
                not_reached: from_counts(
                    left.iter()
                        .flat_map(|b| b.entries.iter())
                        .filter(|e| is_game_entry(e) && e.state == EntryState::Planned)
                        .count(),
                    |c| c.not_started,
                ),
                in_flight: from_counts(
                    left.iter()
                        .flat_map(|b| b.entries.iter())
                        .filter(|e| is_game_entry(e) && e.state == EntryState::Applying)
                        .count(),
                    |c| c.in_flight,
                ),
                stopped_at_unix: entries()
                    .flat_map(|e| [e.applied_at_unix, e.rolled_back_at_unix])
                    .flatten()
                    .max()
                    .unwrap_or(t.created_at_unix),
                open: None,
            }
        })
        .collect();
    // What can be finished: with the stopped part it belongs to, or on its own
    // (the run was cancelled between parts, or some games were left out).
    for open in archivefs_core::dat::rom_organisation::bulk_request::open_requests(journal, read) {
        if let Some(rename) = found
            .iter_mut()
            .find(|rename| open.parts.contains(&rename.transaction_id))
        {
            if !rename.undo_interrupted && rename.undo_stopped.is_none() {
                rename.open = Some(open);
            }
            continue;
        }
        let parts: Vec<_> = transactions
            .iter()
            .filter(|t| open.parts.contains(&t.transaction_id))
            .collect();
        let with_games = parts.iter().find(|t| t.applied_count() > 0);
        found.push(InterruptedRename {
            counts: None,
            transaction_id: with_games.map_or_else(String::new, |t| t.transaction_id.clone()),
            line: String::new(),
            batches: Vec::new(),
            renamed: open.renamed,
            not_reached: open.left,
            stopped_at_unix: parts
                .iter()
                .flat_map(|t| t.entries.iter())
                .filter_map(|e| e.applied_at_unix)
                .max()
                .unwrap_or(open.created_at_unix),
            undo_interrupted: false,
            undo_stopped: None,
            finished_renamed: open.renamed,
            in_flight: 0,
            open: Some(open),
        });
    }
    found
}

/// What the journal can say about an interrupted rename. Counts only what it
/// records as done; anything still in flight means it cannot say, and the
/// general sentence is used. Never promises that every save comes back: a
/// save made since keeps its game where it is (Undo then says so).
pub(crate) fn interrupted_rename_line(
    batches: &[&archivefs_core::dat::rename_apply::RenameTransaction],
) -> String {
    use archivefs_core::dat::rom_organisation::SAVE_KEY;
    let entries = || batches.iter().flat_map(|t| t.entries.iter());
    if entries().any(|e| matches!(e.state, EntryState::Applying | EntryState::RollingBack)) {
        return INTERRUPTED_RENAME_GENERAL.into();
    }
    let renamed: Vec<_> = entries()
        .filter(|e| is_game_entry(e) && e.state == EntryState::Applied)
        .collect();
    let save_of = |e: &archivefs_core::dat::rename_apply::TransactionEntry| {
        e.unknown
            .get(SAVE_KEY)
            .and_then(|value| value.get("game"))
            .and_then(|value| value.as_str())
            .map(std::path::PathBuf::from)
    };
    let pending = entries()
        .filter(|e| e.state != EntryState::Applied)
        .filter_map(save_of)
        .filter(|game| {
            renamed
                .iter()
                .any(|r| &r.source_path == game || &r.destination_path == game)
        })
        .count();
    match (renamed.len(), pending) {
        (0, _) => INTERRUPTED_RENAME_GENERAL.into(),
        (games, 0) => format!(
            "A rename was interrupted. {games} game(s) were renamed before it stopped. Undo puts the names back."
        ),
        (games, saves) => format!(
            "A rename was interrupted. {games} game(s) were renamed, {saves} of their saves were not yet. Undo puts the names back."
        ),
    }
}

/// One line saying what a stopped organisation is. Pure so it can be tested.
pub(super) fn stopped_run_line(run: &StoppedRun) -> String {
    format!(
        "Stopped organisation of {}: {} game(s) moved",
        when_text(run.transaction.created_at_unix),
        run.moved
    )
}

/// One line saying what a completed folder move is: from, to, when, how many
/// games. Pure so it can be tested.
pub(super) fn folder_move_line(record: &FolderMoveRecord) -> String {
    format!(
        "{} to {} · {} game(s) · {}",
        record.source.display(),
        record.destination.display(),
        record.entries,
        when_text(record.at_unix)
    )
}

fn when_text(at_unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = now.saturating_sub(at_unix) / 86_400;
    match days {
        0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

/// The completed folder moves in `journal`, newest first, each with a look at
/// where its folder is now. A place that cannot be read is "cannot check now",
/// never "gone".
fn list_committed_in(journal: &Path) -> Vec<ListedFolderMove> {
    let mut watch = DriveWatch::new();
    folder_move::records(journal)
        .into_iter()
        .filter(|record| record.state == folder_move::FolderMoveState::Committed)
        .map(|record| {
            // The list comes first; a place that does not answer in time (a
            // hanging drive) is "cannot check now", and so are the other
            // places on that same drive. A healthy drive is still looked at.
            let place = match watch.look(&record.destination) {
                Look::Answer(Ok(())) => Place::Found,
                Look::Answer(Err(error)) => match error.kind() {
                    std::io::ErrorKind::NotFound => Place::NotThere,
                    std::io::ErrorKind::PermissionDenied => Place::NoAccess,
                    _ => Place::CannotCheckNow,
                },
                Look::TimedOut => Place::CannotCheckNow,
                Look::Skipped => Place::NotChecked,
            };
            ListedFolderMove { record, place }
        })
        .collect()
}

/// Where something that was not put back can be found again.
const WHERE_LEFT: &str =
    "Nothing is lost: folder moves stay listed on this page, and games are in History.";

/// What a worker's Undo gives back: the message for the page and the records
/// it did not get to (a stop between two records), in their original order.
struct UndoOutcome {
    message: String,
    left_folders: Vec<FolderMoveRecord>,
    left_transactions: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
}

/// The pause a run's journal writes take while another EmuWiz program keeps
/// the writer gate closed: stopped by the run's own Cancel.
fn gate_pause_for(progress: &Progress) -> archivefs_core::dat::rename_apply::gate_pause::GatePause {
    archivefs_core::dat::rename_apply::gate_pause::GatePause {
        cancel: progress.cancel.clone(),
        ..Default::default()
    }
}

/// The Undo itself, unchanged in what it does: folder moves first (they ran
/// last), then each transaction, newest first. Only the stop check between
/// records and the report of what was left are new.
fn run_undo(
    folders: Vec<FolderMoveRecord>,
    transactions: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
    notes: Vec<String>,
    journal: &std::path::Path,
    progress: &Progress,
) -> UndoOutcome {
    let mut restored = 0;
    // Whether anything was really put back (never decided by a count, which
    // can be zero for a game that has no catalogue row).
    let mut rolled_any = false;
    let mut problems = notes;
    // Games a stop left alone: counted, never listed by name.
    let mut not_reached_games = 0usize;
    // What this Undo put back, for RetroArch's playlists.
    let mut back: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut history_ids: Vec<String> = Vec::new();
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
    // `pending` keeps the original order; popping takes the newest first.
    let mut pending_folders = folders;
    let mut kept_folders: Vec<FolderMoveRecord> = Vec::new();
    while let Some(mut record) = pending_folders.pop() {
        if progress.cancel.load(Ordering::Relaxed) {
            pending_folders.push(record);
            break;
        }
        match folder_move::undo(&mut record, journal) {
            Ok(()) => {
                restored += 1;
                rolled_any = true;
                history_ids.push(record.id.clone());
                if follow::is_back(&record.destination, &record.source) {
                    back.insert(record.destination.clone(), record.source.clone());
                }
            }
            // Not put back: it keeps its place in the last run's list.
            Err(why) => {
                problems.push(format!("{}: {why}", record.destination.display()));
                kept_folders.push(record);
            }
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    let mut pending = transactions;
    // A transaction not fully put back (stopped between two games, or a game
    // that could not be) is kept, with the journal's record of what was done,
    // so a second press finishes it.
    let mut kept: Vec<archivefs_core::dat::rename_apply::RenameTransaction> = Vec::new();
    // Folder moves left over mean the transactions were not reached either.
    while pending_folders.is_empty()
        && let Some(mut transaction) = pending.pop()
    {
        if progress.cancel.load(Ordering::Relaxed) {
            pending.push(transaction);
            break;
        }
        let root = PathBuf::from(&transaction.source_scan_root);
        let moved = transaction
            .entries
            .iter()
            .filter(|e| e.state == EntryState::Applied && is_game_entry(e))
            .count();
        let before = transaction.clone();
        let mut keep = false;
        use archivefs_core::dat::rename_apply::RollbackResult;
        let noted = follow::NotedBefore::note(journal, &transaction.transaction_id);
        let undone = archivefs_core::dat::rom_organisation::rollback_organisation_transaction(
            &mut transaction,
            journal,
            &progress.cancel,
            &root,
        );
        if follow::undone_moves(&before, &transaction).is_empty() {
            noted.nothing_moved();
        }
        match undone {
            Ok(outcome) => match outcome.rollback.result {
                RollbackResult::FullyRolledBack => {
                    rolled_any = true;
                    restored += moved;
                    progress.done.fetch_add(moved.max(1), Ordering::Relaxed);
                }
                RollbackResult::PartiallyRolledBack {
                    rolled_back,
                    failed,
                } => {
                    restored += rolled_back.len();
                    rolled_any |= !rolled_back.is_empty();
                    progress
                        .done
                        .fetch_add(rolled_back.len().max(1), Ordering::Relaxed);
                    keep = true;
                    // A game a stop did not reach is counted, never named
                    // (thousands of paths); only a real failure is named.
                    for (path, why) in failed {
                        if why.starts_with("rollback cancelled") {
                            not_reached_games += 1;
                        } else {
                            problems.push(format!("{}: {why}", path.display()));
                        }
                    }
                }
                RollbackResult::RollbackFailed { failed } => {
                    keep = true;
                    progress.done.fetch_add(1, Ordering::Relaxed);
                    for (path, why) in failed {
                        if why.starts_with("rollback cancelled") {
                            not_reached_games += 1;
                        } else {
                            problems.push(format!("{}: {why}", path.display()));
                        }
                    }
                }
            },
            Err(error) => {
                keep = true;
                progress.done.fetch_add(1, Ordering::Relaxed);
                problems.push(error);
            }
        }
        back.extend(follow::undone_moves(&before, &transaction));
        history_ids.push(transaction.transaction_id.clone());
        if keep {
            kept.push(transaction);
        }
    }
    // Never part of the Undo: a playlist failure is only reported.
    let home = (!cfg!(test)).then(follow::home_folder).flatten();
    let ids: Vec<&str> = history_ids.iter().map(String::as_str).collect();
    let playlists = follow::follow_in_home(
        home.as_deref(),
        journal,
        &ids,
        follow::FollowKind::Undo,
        &back,
    )
    .map(|line| format!(" {line}"))
    .unwrap_or_default();
    // What is still to do on a second press: the unreached ones (original
    // order) then the partly done ones (the newest last, taken first).
    kept.reverse();
    pending.extend(kept);
    kept_folders.reverse();
    let not_put_back = pending_folders.len() + pending.len() + kept_folders.len();
    let mut message = if problems.is_empty() && !rolled_any {
        // Never "everything is back" when nothing was put back.
        format!("Nothing was left to put back.{playlists}")
    } else if problems.is_empty() {
        format!(
            "Undo reversed {restored} move(s): every game, set and game folder is back where it was, with its previous system.{playlists}"
        )
    } else {
        format!(
            "Undo reversed {restored} move(s); some could not be put back: {}. {WHERE_LEFT}{playlists}",
            problems.join("; ")
        )
    };
    if not_put_back > 0 {
        let why = if progress.cancel.load(Ordering::Relaxed) {
            "Undo stopped when you asked"
        } else {
            "Undo could not put everything back"
        };
        // The bracket only when games were left out: never "(0 game(s) not reached)".
        let not_reached = if not_reached_games > 0 {
            format!(" ({not_reached_games} game(s) not reached)")
        } else {
            String::new()
        };
        message = format!(
            "{why}: {restored} move(s) are back, {not_put_back} record(s){not_reached} are not put back yet and stay journalled. Press Undo again to finish them.{}",
            if problems.is_empty() {
                String::new()
            } else {
                format!(
                    " Some could not be put back: {}. {WHERE_LEFT}",
                    problems.join("; ")
                )
            }
        );
    }
    UndoOutcome {
        message,
        left_folders: {
            pending_folders.extend(kept_folders);
            pending_folders
        },
        left_transactions: pending,
    }
}

/// Applies every root's approved entries, then re-links RetroArch playlists
/// for what actually moved.
fn apply_plans(
    plans: &[RootPlan],
    folders: &FolderPreviews,
    progress: &Progress,
) -> (
    Report,
    Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
    Vec<FolderMoveRecord>,
) {
    let mut report = Report::default();
    let mut transactions = Vec::new();
    let mut records = Vec::new();
    let summary = org::summarise(plans);
    report.already_correct = summary.already_correct;
    report.collisions = summary.collisions;
    report.left_alone = summary.left_alone + summary.blocked;
    let database = match archivefs_core::default_database_path()
        .and_then(archivefs_core::Database::open_read_only)
    {
        Ok(db) => db,
        Err(error) => {
            report
                .failed
                .push(format!("the library database could not be opened: {error}"));
            return (report, transactions, records);
        }
    };
    let journal = match archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
    {
        Ok(dir) => dir,
        Err(error) => {
            report
                .failed
                .push(format!("the journal folder is not available: {error}"));
            return (report, transactions, records);
        }
    };
    // Settle any folder move or Undo an earlier run left interrupted.
    settle_folder_moves(&journal, &mut report);
    let mut moves: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    for plan in plans {
        let approved: BTreeSet<String> = plan
            .plan
            .suggested()
            .map(|e| e.source_path.to_string_lossy().into_owned())
            .collect();
        if approved.is_empty() {
            continue;
        }
        if progress.cancel.load(Ordering::Relaxed) {
            report.not_reached += approved.len();
            progress.done.fetch_add(approved.len(), Ordering::Relaxed);
            continue;
        }
        let platforms: BTreeMap<&Path, (&Option<String>, &str)> = plan
            .plan
            .entries
            .iter()
            .map(|e| {
                (
                    e.source_path.as_path(),
                    (&e.platform, e.platform_display_name.as_str()),
                )
            })
            .collect();
        let applied = org::apply(plan, &approved, &database, &journal, &progress.cancel);
        if let Some(notice) = org::take_apply_notice() {
            report.retroarch_notice = Some(notice);
        }
        let mut stopped_in_root = false;
        progress.done.fetch_add(approved.len(), Ordering::Relaxed);
        let transaction = match applied {
            Ok(outcome) => outcome.transaction,
            Err((error, transaction)) => {
                // Stop pressed in the middle of a root: not a failure. The
                // games after the stop point were never touched.
                stopped_in_root = progress.cancel.load(Ordering::Relaxed)
                    && error.to_string() == "the apply was cancelled";
                if !stopped_in_root {
                    report
                        .failed
                        .push(format!("{}: {error}", plan.root.display()));
                }
                match transaction {
                    Some(t) => *t,
                    None => continue,
                }
            }
        };
        report
            .created_folders
            .extend(transaction.created_directories.iter().cloned());
        for entry in &transaction.entries {
            if entry.state == EntryState::Applied
                && entry
                    .unknown
                    .contains_key(archivefs_core::dat::rom_organisation::SAVE_KEY)
            {
                // A save went along with its game: not a game, and nothing
                // (playlists, gamelists, RomM) follows it.
                report.saves_moved += 1;
            } else if entry.state == EntryState::Applied
                && entry.unknown.contains_key("organisation_companion_v1")
            {
                report.set_members_moved += 1;
                moves.insert(entry.source_path.clone(), entry.destination_path.clone());
            } else if entry.state == EntryState::Applied {
                match platforms.get(entry.source_path.as_path()) {
                    Some((Some(_), name)) => {
                        report.organised += 1;
                        report.romm_platforms.insert((*name).to_string());
                    }
                    _ => report.to_unknown += 1,
                }
                moves.insert(entry.source_path.clone(), entry.destination_path.clone());
            } else if let Some(reason) = &entry.failure_reason {
                report
                    .failed
                    .push(format!("{}: {reason}", entry.source_path.display()));
            } else if stopped_in_root && entry.state != EntryState::Applied {
                report.not_reached += 1;
            }
        }
        // Only a transaction that moved something has anything to undo.
        if transaction.applied_count() > 0 {
            report.transactions.push(transaction.transaction_id.clone());
            transactions.push(transaction);
        }
    }
    let database_path = database.path().to_path_buf();
    drop(database);
    for (candidate, preview) in folders {
        let FolderPreview::Move(plan) = preview else {
            continue;
        };
        if progress.cancel.load(Ordering::Relaxed) {
            report.not_reached += 1;
            progress.done.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let moved = folder_move::apply(plan, &database_path, &journal);
        progress.done.fetch_add(1, Ordering::Relaxed);
        match moved {
            Ok(record) => {
                report.organised += 1;
                report.folders_moved += 1;
                report.romm_platforms.insert(
                    archivefs_core::platform::display_name_for(&candidate.platform).to_string(),
                );
                report
                    .created_folders
                    .extend(record.created_dirs.iter().cloned());
                moves.insert(record.source.clone(), record.destination.clone());
                records.push(record);
            }
            Err(why) => report
                .failed
                .push(format!("{}: {why}", candidate.path.display())),
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        report.retroarch = relink::relink_playlists(&relink::playlist_dirs(&home), &moves);
        // Recorded for History under every transaction and folder move of
        // this run; never blocks the moves.
        let ids: Vec<&str> = transactions
            .iter()
            .map(|transaction| transaction.transaction_id.as_str())
            .chain(records.iter().map(|record| record.id.as_str()))
            .collect();
        use archivefs_core::dat::rom_organisation::playlist_follow as follow;
        if let Some(problem) = follow::record_event(
            &journal,
            &ids,
            follow::FollowKind::Follow,
            &moves,
            &report.retroarch,
        ) {
            report.failed.push(problem);
        }
        // ES-DE's gamelists follow too (never the person's own in tests).
        if !cfg!(test) {
            use archivefs_core::es_de_gamelist_relink as es_de;
            let es_de_root = es_de::es_de_root(&home);
            let roots = es_de::rom_roots(&home);
            let running = es_de::es_de_may_be_running();
            let gamelists = follow::follow_gamelists_and_record(
                &es_de_root,
                &roots,
                running,
                &journal,
                &ids,
                follow::FollowKind::Follow,
                &moves,
            );
            let artwork = follow::follow_media_and_record(
                &archivefs_core::es_de_media_follow::media_root(&home),
                &es_de_root.join("gamelists"),
                &roots,
                running,
                &journal,
                &ids,
                follow::FollowKind::Follow,
                &moves,
            );
            let lines: Vec<String> = gamelists.into_iter().chain(artwork).collect();
            report.es_de = (!lines.is_empty()).then(|| lines.join(" "));
            report.romm = follow::romm_cache().and_then(|cache| {
                follow::record_romm_predictions(
                    &cache,
                    &journal,
                    &ids,
                    follow::FollowKind::Follow,
                    &moves,
                )
            });
        }
    }
    (report, transactions, records)
}

/// Games the person assigned to a system that sit outside that system's
/// folder, so "Organise my games" can offer to move them too.
pub(super) fn chosen_games(games: &[super::library::Game]) -> Vec<ChosenGame> {
    games
        .iter()
        .filter(|g| g.archive.platform_source.as_deref() == Some("manual"))
        // An installed game is never offered a move.
        .filter(|g| !g.is_installed_game())
        .filter_map(|g| {
            let platform = archivefs_core::canonical_platform_for_alias(&g.platform)?;
            let folder = g
                .archive
                .absolute_path
                .parent()?
                .file_name()?
                .to_string_lossy()
                .into_owned();
            let in_place = archivefs_core::platform::detect::platform_for_folder_name(&folder)
                .is_some_and(|p| p.id == platform);
            (!in_place).then(|| ChosenGame {
                archive_id: g.archive.id,
                path: g.archive.absolute_path.clone(),
                platform: platform.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_says_what_is_done_left_next_and_protected() {
        let progress = Progress::default();
        progress.total.store(10, Ordering::Relaxed);
        progress.done.store(25, Ordering::Relaxed);
        assert_eq!(progress.counts(), (10, 10), "never more done than total");
        progress.done.store(4, Ordering::Relaxed);
        let lines = progress_lines(true, 4, 10, false);
        assert!(lines[0].contains("moved 4 of 10") && lines[0].contains("6 left"));
        assert!(lines[1].contains("remaining 6"));
        assert!(lines[2].contains("journalled") && lines[2].contains("Undo"));
        let stopping = progress_lines(true, 4, 10, true);
        assert!(stopping[1].starts_with("Stopping after the move in progress"));
        let preparing = progress_lines(false, 0, 0, false);
        assert!(preparing[0].contains("Nothing is moved in this step"));
    }

    #[test]
    fn undo_progress_says_what_is_back_what_is_left_and_how_to_finish() {
        let lines = undo_progress_lines(3, 10, false);
        assert!(lines[0].contains("Put back 3 of 10") && lines[0].contains("7 left"));
        assert!(lines[1].contains("keep using EmuWiz"));
        let stopping = undo_progress_lines(3, 10, true);
        assert!(stopping[0].contains("7 left"));
        assert!(stopping[1].contains("press Undo again to finish it"));
    }

    fn folder_record(id: &str) -> FolderMoveRecord {
        FolderMoveRecord {
            version: 1,
            id: id.into(),
            source: PathBuf::from("/nonexistent/source"),
            destination: PathBuf::from("/nonexistent/destination"),
            root: PathBuf::from("/nonexistent"),
            platform: "Test".into(),
            database: PathBuf::from("/nonexistent/db"),
            layout_digest: String::new(),
            entries: 0,
            total_bytes: 0,
            rows: Vec::new(),
            created_dirs: Vec::new(),
            state: folder_move::FolderMoveState::Committed,
            at_unix: 0,
        }
    }

    /// A completed folder move exactly as dev.10.5 (f858b014) writes it, with
    /// made-up places: version 1, state Committed, the fourteen fields.
    const DEV_10_5_RECORD: &str = r#"{
        "version": 1, "id": "1766000000000-made-up", "source": "/nonexistent/old/Made Up Game",
        "destination": "/nonexistent/new/Made Up Game", "root": "/nonexistent/old",
        "platform": "Made Up System", "database": "/nonexistent/library.sqlite3",
        "layout_digest": "00", "entries": 4, "total_bytes": 0, "rows": [],
        "created_dirs": [], "state": "Committed", "at_unix": 1766000000
    }"#;

    fn journal_with_dev_10_5_record() -> tempfile::TempDir {
        let journal = tempfile::tempdir().unwrap();
        let dir = journal.path().join(folder_move::JOURNAL_SUBDIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1766000000000-made-up.json"), DEV_10_5_RECORD).unwrap();
        journal
    }

    /// After a restart the page holds nothing, but a completed folder move
    /// in the journal (in dev.10.5's form) is listed and can be put back.
    #[test]
    fn a_committed_folder_move_in_the_journal_is_offered_without_the_page_holding_it() {
        let journal = journal_with_dev_10_5_record();
        let listed = list_committed_in(journal.path());
        assert_eq!(listed.len(), 1, "listed from the journal alone");
        assert_eq!(listed[0].record.entries, 4);
        assert_eq!(listed[0].place, Place::NotThere, "its folder is not there");
        let line = folder_move_line(&listed[0].record);
        assert!(
            line.contains("Made Up Game") && line.contains("4 game(s)"),
            "{line}"
        );
    }

    /// A folder Undo that is refused leaves the record in the journal, so the
    /// move is listed again and a second press can try once more.
    #[test]
    fn a_refused_folder_undo_leaves_the_move_listed_for_a_second_press() {
        let journal = journal_with_dev_10_5_record();
        let record = list_committed_in(journal.path()).remove(0).record;
        let progress = Progress::default();
        let outcome = run_undo(
            vec![record],
            Vec::new(),
            Vec::new(),
            journal.path(),
            &progress,
        );
        assert!(
            outcome.message.contains("could not be put back"),
            "{}",
            outcome.message
        );
        assert_eq!(list_committed_in(journal.path()).len(), 1, "still offered");
    }

    fn send_applied(state: &mut State, folder_id: &str) {
        let (sender, receiver) = mpsc::channel();
        state.receiver = Some(receiver);
        sender
            .send(Message::Applied(
                Box::default(),
                Vec::new(),
                vec![folder_record(folder_id)],
            ))
            .unwrap();
        state.poll();
    }

    /// "Undo this organisation" is the last run only: 3,000 games in the
    /// morning and 20 in the evening must not both go back on one press.
    #[test]
    fn undo_this_organisation_is_the_last_run_only_and_says_how_many() {
        let mut state = State::default();
        send_applied(&mut state, "morning");
        send_applied(&mut state, "evening");
        let ids: Vec<_> = state
            .applied_folders
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(ids, ["evening"], "only the last run");
        assert_eq!(state.last_run_count(), 1);
    }

    /// Putting one folder move back from the list forgets only that move:
    /// a long Undo that was stopped earlier is still waiting.
    #[test]
    fn putting_one_folder_back_forgets_only_that_one() {
        let mut state = State {
            applied_folders: vec![folder_record("a"), folder_record("b")],
            undo_scope: Some("a".into()),
            ..State::default()
        };
        let (sender, receiver) = mpsc::channel();
        state.receiver = Some(receiver);
        sender
            .send(Message::Undone(Box::new(UndoOutcome {
                message: "done".into(),
                left_folders: Vec::new(),
                left_transactions: Vec::new(),
            })))
            .unwrap();
        state.poll();
        let ids: Vec<_> = state
            .applied_folders
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(ids, ["b"], "the stopped Undo's rest is kept");
    }

    /// A record the journal cannot give (missing or unreadable) is named and
    /// never planned from the page's copy, so it is never overwritten.
    #[test]
    fn an_unreadable_folder_record_is_named_and_never_planned() {
        let journal = journal_with_dev_10_5_record();
        let dir = journal.path().join(folder_move::JOURNAL_SUBDIR);
        std::fs::write(dir.join("1766000000001-broken.json"), "{ not a record").unwrap();
        let ids = vec![
            "1766000000000-made-up".to_string(),
            "1766000000001-broken".to_string(),
        ];
        let (folders, notes) = journal_folders(journal.path(), &ids);
        assert_eq!(folders.len(), 1, "only the readable one is planned");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("1766000000001-broken") && notes[0].contains("left untouched"));
        let text = std::fs::read_to_string(dir.join("1766000000001-broken.json")).unwrap();
        assert_eq!(text, "{ not a record", "never overwritten");
    }

    fn transaction_in(
        state: archivefs_core::dat::rename_apply::model::TransactionState,
        entry_state: EntryState,
    ) -> archivefs_core::dat::rename_apply::RenameTransaction {
        use archivefs_core::dat::rename_apply::model::{
            ObjectIdentity, ObjectKind, TransactionEntry,
        };
        let entry = TransactionEntry {
            source_path: PathBuf::from("/nonexistent/roms/a.nes"),
            destination_path: PathBuf::from("/nonexistent/roms/NES/a.nes"),
            original_basename: "a.nes".into(),
            proposed_basename: "a.nes".into(),
            identity: ObjectIdentity {
                size_bytes: 1,
                modified_unix: 1,
                kind: ObjectKind::RegularFile,
                ino: 1,
                dev: 1,
                freshness: None,
            },
            operation: Default::default(),
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state: entry_state,
            failure_reason: None,
            applied_at_unix: Some(1),
            rolled_back_at_unix: None,
            unknown: Default::default(),
        };
        archivefs_core::dat::rename_apply::RenameTransaction {
            transaction_id: "1766000000002-made-up".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: "/nonexistent/roms".into(),
            state,
            entries: vec![entry],
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        }
    }

    /// A stopped or partly failed run (ApplyFailed with a game already moved)
    /// and a rollback a dead worker left (RollingBack) still have something to
    /// put back: they go to the rollback, never dropped without a word.
    #[test]
    fn a_stopped_run_is_told_in_the_numbers_of_the_whole_run() {
        use archivefs_core::dat::rom_organisation::game_rename::RunCounts;
        let words = run_words(&RunCounts {
            total: 740,
            renamed: 704,
            in_flight: 0,
            not_started: 36,
            put_back: 0,
            parts_done: 4,
            parts_total: 36,
        });
        assert_eq!(
            words,
            "704 of 740 games renamed; 36 not started (stopped after 4 of 36 parts)."
        );
        let done = run_words(&RunCounts {
            total: 1,
            renamed: 1,
            ..RunCounts::default()
        });
        assert_eq!(done, "1 of 1 game renamed.");
        let partly_undone = run_words(&RunCounts {
            total: 5,
            renamed: 2,
            not_started: 3,
            put_back: 2,
            ..RunCounts::default()
        });
        assert_eq!(
            partly_undone,
            "2 of 5 games renamed; 2 put back; 1 not started."
        );
    }

    #[test]
    fn a_stopped_run_and_a_half_done_rollback_are_still_undone() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        for (state, entry) in [
            (T::ApplyFailed, EntryState::Applied),
            (T::RollingBack, EntryState::RollingBack),
            (T::RollbackFailed, EntryState::RollbackFailed),
            (T::Applied, EntryState::Applied),
        ] {
            let journal = tempfile::tempdir().unwrap();
            let held = transaction_in(state, entry);
            archivefs_core::dat::rename_apply::journal::write_journal(journal.path(), &held)
                .unwrap();
            let (fresh, notes) = journal_transactions(journal.path(), vec![held]);
            assert_eq!(fresh.len(), 1, "{state:?} goes to the rollback");
            assert!(notes.is_empty(), "{notes:?}");
        }
    }

    /// An organisation as the engine writes it: every game entry carries its
    /// catalogue binding, and the games change folder.
    fn organisation_in(
        id: &str,
        state: archivefs_core::dat::rename_apply::model::TransactionState,
        entry_state: EntryState,
    ) -> archivefs_core::dat::rename_apply::RenameTransaction {
        let mut t = transaction_in(state, entry_state);
        t.transaction_id = id.into();
        for e in &mut t.entries {
            e.unknown
                .insert("organisation_catalogue_v1".into(), serde_json::json!({}));
        }
        t
    }

    fn listed_ids(journal: &Path) -> Vec<String> {
        list_stopped_in(journal, &[])
            .into_iter()
            .map(|run| run.transaction.transaction_id)
            .collect()
    }

    fn write(journal: &Path, t: &archivefs_core::dat::rename_apply::RenameTransaction) {
        archivefs_core::dat::rename_apply::journal::write_journal(journal, t).unwrap();
    }

    /// The finder as History calls it, on the journals of `journal`.
    fn interrupted_renames_in(journal: &Path) -> Vec<InterruptedRename> {
        let (read, _) = archivefs_core::dat::rename_apply::journal::list_journals(journal);
        interrupted_renames(journal, &read)
    }

    /// A rename in place EmuWiz ended during: one game renamed, its save not
    /// yet (or, with `in_flight`, a step the journal cannot say ended).
    fn interrupted_rename_in(
        id: &str,
        in_flight: bool,
    ) -> archivefs_core::dat::rename_apply::RenameTransaction {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        use archivefs_core::dat::rom_organisation::SAVE_KEY;
        let mut t = organisation_in(id, T::Applying, EntryState::Applied);
        t.entries[0].destination_path = PathBuf::from("/nonexistent/roms/A (USA).nes");
        let mut save = t.entries[0].clone();
        save.source_path = PathBuf::from("/nonexistent/roms/a.srm");
        save.destination_path = PathBuf::from("/nonexistent/roms/A (USA).srm");
        save.state = if in_flight {
            EntryState::Applying
        } else {
            EntryState::Planned
        };
        save.unknown.clear();
        save.unknown.insert(
            SAVE_KEY.into(),
            serde_json::json!({"game": "/nonexistent/roms/a.nes"}),
        );
        t.entries.push(save);
        t
    }

    /// Review B4 (2026-12-24): the card's list comes from the journals
    /// History has just read (bounded), never from a second read of the
    /// folder: given no journals it lists none, whatever the folder holds.
    #[test]
    fn interrupted_renames_read_no_journal_themselves() {
        let journal = tempfile::tempdir().unwrap();
        write(
            journal.path(),
            &interrupted_rename_in("1766000000040-renamed", false),
        );
        assert!(interrupted_renames(journal.path(), &[]).is_empty());
        assert_eq!(interrupted_renames_in(journal.path()).len(), 1);
    }

    /// Review B4: the drive of an interrupted rename's games does not
    /// answer. History still comes back at once (the journal unavailable,
    /// not damaged) and no card is offered for what could not be read.
    #[test]
    fn history_with_a_silent_drive_comes_back_without_offering_its_rename() {
        use archivefs_core::dat::rename_apply::journal::display_read::DisplayRead;
        let journal = tempfile::tempdir().unwrap();
        write(
            journal.path(),
            &interrupted_rename_in("1766000000041-renamed", false),
        );
        let table = "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /nonexistent/roms rw - nfs4 server:/x rw\n";
        let gate = || {
            archivefs_core::bounded_paths::PathGate::with(
                archivefs_core::repair::duplicate_storage::StorageMap::from_mountinfo(table),
                std::time::Duration::from_millis(100),
                std::time::Duration::from_secs(5),
            )
        };
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(
            gate().ask(Path::new("/nonexistent/roms/a"), move || held
                .recv()
                .is_ok()),
            None,
            "the drive does not answer"
        );
        let started = std::time::Instant::now();
        let payload = {
            let _read = DisplayRead::begin_with(gate());
            crate::gui_v2::backend::load_repair_history(journal.path(), &[])
        };
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let crate::gui_v2::backend::Payload::RepairHistory {
            organisations,
            evidence,
            interrupted_renames,
            ..
        } = payload
        else {
            unreachable!("the history payload")
        };
        assert!(organisations.is_empty(), "not read while silent");
        assert_eq!(evidence.len(), 1, "shown as not available now");
        assert!(interrupted_renames.is_empty(), "{interrupted_renames:?}");
        release.send(()).unwrap();
    }

    /// ORACLE (2026-12-24): after a crash mid-rename EmuWiz says, from the
    /// journal, what was renamed and that its saves were not yet; never for a
    /// rename running now (here or in another window), never for an
    /// organisation (that has its own list), and the general sentence when the
    /// journal cannot say.
    #[test]
    fn a_rename_ended_mid_run_is_told_from_its_journal_unless_it_is_running() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        write(
            journal.path(),
            &interrupted_rename_in("1766000000020-renamed", false),
        );
        write(
            journal.path(),
            &organisation_in("1766000000021-moved", T::Applying, EntryState::Applied),
        );
        let found = interrupted_renames_in(journal.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].transaction_id, "1766000000020-renamed");
        assert_eq!(
            found[0].line,
            "A rename was interrupted. 1 game(s) were renamed, 1 of their saves were not yet. Undo puts the names back."
        );
        assert!(
            !found[0].line.contains("every"),
            "never promises everything comes back"
        );
        assert_eq!(
            listed_ids(journal.path()),
            vec!["1766000000021-moved"],
            "and the reverse"
        );

        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(journal.path().join(format!(
                "1766000000020-renamed{}",
                archivefs_core::dat::rename_apply::journal::LIVE_LOCK_SUFFIX
            )))
            .unwrap();
        other.try_lock().unwrap();
        assert!(
            interrupted_renames_in(journal.path()).is_empty(),
            "running in another window"
        );
        drop(other);
        let guard = archivefs_core::dat::rename_apply::journal::mark_transaction_live(
            journal.path(),
            "1766000000020-renamed",
        )
        .unwrap();
        assert!(
            interrupted_renames_in(journal.path()).is_empty(),
            "running here"
        );
        drop(guard);
        assert_eq!(interrupted_renames_in(journal.path()).len(), 1);

        assert_eq!(
            interrupted_rename_line(&[&interrupted_rename_in("x", true)]),
            INTERRUPTED_RENAME_GENERAL
        );
        // A bulk rename: batch 1 finished (game and save), batch 2 was
        // interrupted. The sentence counts the whole group; one card.
        use archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY;
        let group = |t: &mut archivefs_core::dat::rename_apply::RenameTransaction, step: usize| {
            for e in &mut t.entries {
                e.unknown.insert(
                    RENAME_GROUP_KEY.into(),
                    serde_json::json!({"id": "g1", "step": step, "of": 2, "games": 2}),
                );
            }
        };
        let bulk = tempfile::tempdir().unwrap();
        let mut first = interrupted_rename_in("1766000000030-step1", false);
        first.state = T::Applied;
        first.entries[1].state = EntryState::Applied;
        group(&mut first, 1);
        let mut second = interrupted_rename_in("1766000000031-step2", false);
        second.created_at_unix = 1;
        for e in &mut second.entries {
            e.source_path = e.source_path.with_file_name(format!(
                "b{}",
                e.source_path.file_name().unwrap().to_string_lossy()
            ));
        }
        let b_game = second.entries[0].source_path.clone();
        second.entries[1].unknown.insert(
            archivefs_core::dat::rom_organisation::SAVE_KEY.into(),
            serde_json::json!({"game": b_game}),
        );
        group(&mut second, 2);
        write(bulk.path(), &first);
        write(bulk.path(), &second);
        let found = interrupted_renames_in(bulk.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].transaction_id, "1766000000031-step2");
        assert_eq!(
            found[0].line,
            "A rename was interrupted. 2 game(s) were renamed, 1 of their saves were not yet. Undo puts the names back."
        );
    }

    /// Owner point 4 (2026-12-25): an interrupted bulk rename left in two
    /// steps is ONE card; its words say how many games have new names, how
    /// many were not reached, and what Undo does.
    /// ORACLE F1 (2026-12-25): an Organise MOVE into other folders that was
    /// interrupted with one game moved and one not reached is listed by
    /// Organise Library (where the refusal sends the person), never on the
    /// Rename Games card.
    #[test]
    fn an_interrupted_move_with_a_game_not_reached_is_not_on_the_rename_card() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let mut t = organisation_in("1766000000090-move", T::Applying, EntryState::Applied);
        let mut second = t.entries[0].clone();
        second.source_path = PathBuf::from("/nonexistent/roms/b.nes");
        second.destination_path = PathBuf::from("/nonexistent/roms/NES/b.nes");
        second.state = EntryState::Planned;
        second.applied_at_unix = None;
        t.entries.push(second);
        write(journal.path(), &t);
        let found = interrupted_renames_in(journal.path());
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(
            listed_ids(journal.path()),
            vec!["1766000000090-move".to_string()]
        );
        assert_eq!(
            archivefs_core::dat::rom_organisation::game_rename::rename_lock(&t).map(|(_, way)| way),
            Some(archivefs_core::dat::rom_organisation::game_rename::WayOut::Organise)
        );
    }

    /// Window demonstration 2026-12-25: the start notice that sends the
    /// person to the card goes once History shows nothing left to undo.
    #[test]
    fn the_interrupted_rename_notice_goes_when_nothing_is_left() {
        let journal = tempfile::tempdir().unwrap();
        write(
            journal.path(),
            &interrupted_rename_in("1766000000080-notice", false),
        );
        let found = interrupted_renames_in(journal.path());
        assert_eq!(found.len(), 1, "{found:?}");
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.notice = None;
        app.interrupted_renames_read(found);
        assert!(app.notice.is_some(), "told once at start");
        app.interrupted_renames_read(Vec::new());
        assert!(app.notice.is_none(), "gone once nothing is left");
    }

    /// Owner's real-use test of dev.10.7: the banner must be dismissible, and
    /// dismissing it must not delete the recovery record behind it.
    #[test]
    fn dismissing_the_interrupted_rename_notice_keeps_its_recovery_record() {
        let journal = tempfile::tempdir().unwrap();
        write(
            journal.path(),
            &interrupted_rename_in("1766000000090-dismiss", false),
        );
        let files_before = std::fs::read_dir(journal.path()).unwrap().count();
        let found = interrupted_renames_in(journal.path());
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.notice = None;
        app.interrupted_renames_read(found);
        assert!(app.notice.is_some() && app.notice_action.is_some());
        app.dismiss_notice();
        assert!(app.notice.is_none() && app.notice_action.is_none());
        assert_eq!(app.interrupted_renames.len(), 1, "the card's record stays");
        assert_eq!(
            std::fs::read_dir(journal.path()).unwrap().count(),
            files_before,
            "the journal is untouched"
        );
        // Told once per start: it does not come back by itself.
        let again = interrupted_renames_in(journal.path());
        app.interrupted_renames_read(again);
        assert!(app.notice.is_none());
        assert_eq!(app.interrupted_renames.len(), 1);
    }

    /// Window demonstration 2026-12-25: a game the record shows in flight is
    /// counted on its own, never as renamed or not reached.
    #[test]
    fn a_game_in_flight_is_counted_on_its_own_on_the_card() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let mut t = interrupted_rename_in("1766000000070-inflight", false);
        assert_eq!(t.state, T::Applying);
        // A second game, in flight when EmuWiz stopped.
        let mut second = t.entries[0].clone();
        second.source_path = PathBuf::from("/nonexistent/roms/b.nes");
        second.destination_path = PathBuf::from("/nonexistent/roms/B (USA).nes");
        second.state = EntryState::Applying;
        second.applied_at_unix = None;
        t.entries.push(second);
        assert!(is_game_entry(t.entries.last().unwrap()));
        write(journal.path(), &t);
        let found = interrupted_renames_in(journal.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].in_flight, 1);
        let words = super::super::rename_by_rule::interrupted_choice_words(&found[0]);
        assert!(
            words.contains("1 game was being renamed when it stopped"),
            "{words}"
        );
    }

    #[test]
    fn an_interrupted_bulk_rename_in_two_steps_is_one_card_with_plain_words() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        use archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY;
        let journal = tempfile::tempdir().unwrap();
        for (step, id) in [(2, "1766000000040-step2"), (3, "1766000000041-step3")] {
            let mut t = interrupted_rename_in(id, false);
            t.created_at_unix = step as u64;
            for e in &mut t.entries {
                e.source_path = e.source_path.with_file_name(format!(
                    "s{step}{}",
                    e.source_path.file_name().unwrap().to_string_lossy()
                ));
                e.unknown.insert(
                    RENAME_GROUP_KEY.into(),
                    serde_json::json!({"id": "g2", "step": step, "of": 12, "games": 24}),
                );
            }
            assert_eq!(t.state, T::Applying);
            write(journal.path(), &t);
        }
        let found = interrupted_renames_in(journal.path());
        assert_eq!(found.len(), 1, "one card for the bulk rename: {found:?}");
        let mut batches = found[0].batches.clone();
        batches.sort();
        assert_eq!(batches, vec!["1766000000040-step2", "1766000000041-step3"]);
        assert_eq!(found[0].renamed, 2);
        let words = super::super::rename_by_rule::interrupted_choice_words(&found[0]);
        // How many are done is said once, by the line about Resume.
        let open = found[0].open.as_ref().unwrap();
        assert!(open.left > 0, "{open:?}");
        let offer = super::super::rename_by_rule::resume::offer_words(open);
        assert!(offer.contains(" still to do."), "{offer}");
        assert!(!words.contains("new names"), "{words}");
        assert!(words.contains("the old names come back"), "{words}");
        assert!(
            words.contains("UTC"),
            "the time as History shows it: {words}"
        );
        assert!(!words.contains("game(s)"), "{words}");
    }

    /// ORACLE 2026-12-25 A: a bulk rename with a finished step and an
    /// unfinished one: the card's number is every game Undo would put back,
    /// and it says how many of them had finished, before the press.
    #[test]
    fn the_card_says_undo_also_puts_back_the_finished_steps_with_the_total() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        use archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY;
        let journal = tempfile::tempdir().unwrap();
        for (step, id, finished) in [
            (1, "1766000000060-step1", true),
            (2, "1766000000061-step2", false),
        ] {
            let mut t = interrupted_rename_in(id, false);
            t.created_at_unix = step as u64;
            if finished {
                t.state = T::Applied;
                t.entries[1].state = EntryState::Applied;
            }
            for e in &mut t.entries {
                e.source_path = e.source_path.with_file_name(format!(
                    "f{step}{}",
                    e.source_path.file_name().unwrap().to_string_lossy()
                ));
                e.unknown.insert(
                    RENAME_GROUP_KEY.into(),
                    serde_json::json!({"id": "g3", "step": step, "of": 2, "games": 2}),
                );
            }
            write(journal.path(), &t);
        }
        let found = interrupted_renames_in(journal.path());
        assert_eq!(found.len(), 1, "{found:?}");
        // One game renamed in each step: Undo touches both.
        assert_eq!(found[0].renamed, 2);
        assert_eq!(found[0].finished_renamed, 1);
        assert_eq!(found[0].batches, vec!["1766000000061-step2"]);
        let words = super::super::rename_by_rule::interrupted_choice_words(&found[0]);
        assert!(
            words.contains("Undo gives all 2 games of this rename their old names back, including the 1 whose part had finished"),
            "{words}"
        );
    }

    /// Owner records of 18 Dec 2026: a rename stopped before any game was
    /// renamed, and an Undo that was itself interrupted, lock their games;
    /// both are on the card (never a lock nobody can see).
    #[test]
    fn a_rename_stopped_before_any_game_and_an_interrupted_undo_are_on_the_card() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let mut none_renamed = interrupted_rename_in("1766000000050-none", false);
        for e in &mut none_renamed.entries {
            e.state = EntryState::Planned;
        }
        let mut undoing = interrupted_rename_in("1766000000051-undoing", false);
        undoing.state = T::RollingBack;
        for (index, e) in undoing.entries.iter_mut().enumerate() {
            e.source_path = e.source_path.with_file_name(format!("u{index}.nes"));
        }
        write(journal.path(), &none_renamed);
        write(journal.path(), &undoing);
        let found = interrupted_renames_in(journal.path());
        let ids: Vec<&str> = found.iter().map(|f| f.transaction_id.as_str()).collect();
        assert!(ids.contains(&"1766000000050-none"), "{found:?}");
        assert!(ids.contains(&"1766000000051-undoing"), "{found:?}");
        let undo = found
            .iter()
            .find(|f| f.transaction_id == "1766000000051-undoing")
            .unwrap();
        assert!(undo.undo_interrupted);
        assert_eq!(undo.line, INTERRUPTED_UNDO);
    }

    /// B2: EmuWiz closed during a move leaves `Applying`; it is offered, but
    /// not while a run in this process is working on that very transaction.
    #[test]
    fn an_organisation_closed_during_a_move_is_listed_unless_it_is_live() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let t = organisation_in("1766000000010-closed", T::Applying, EntryState::Applied);
        write(journal.path(), &t);
        assert_eq!(listed_ids(journal.path()), vec!["1766000000010-closed"]);
        let guard = archivefs_core::dat::rename_apply::journal::mark_transaction_live(
            journal.path(),
            "1766000000010-closed",
        )
        .unwrap();
        assert!(listed_ids(journal.path()).is_empty(), "live: not offered");
        drop(guard);
        assert_eq!(listed_ids(journal.path()).len(), 1);
    }

    /// Requirements 2 and 4: only a real organisation (games change folder, not
    /// one step of a bulk rename), and not one the person already decided on.
    #[test]
    fn only_real_undecided_organisations_are_listed() {
        use archivefs_core::dat::rename_apply::model::{RecoveryResolution, TransactionState as T};
        let journal = tempfile::tempdir().unwrap();
        // A rename in the same folder.
        let mut same = organisation_in("1766000000011-same", T::ApplyFailed, EntryState::Applied);
        same.entries[0].destination_path = PathBuf::from("/nonexistent/roms/b.nes");
        write(journal.path(), &same);
        // One step of a bulk rename.
        let mut grouped =
            organisation_in("1766000000012-group", T::ApplyFailed, EntryState::Applied);
        grouped.entries[0].unknown.insert(
            archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY.into(),
            serde_json::json!({"id": "g", "step": 1, "of": 2, "games": 2}),
        );
        write(journal.path(), &grouped);
        // Already decided: left untouched on purpose.
        let mut decided =
            organisation_in("1766000000013-decided", T::ApplyFailed, EntryState::Applied);
        decided.recovery_resolution = Some(RecoveryResolution::LeaveUntouched);
        write(journal.path(), &decided);
        // The one that is offered.
        write(
            journal.path(),
            &organisation_in("1766000000014-real", T::ApplyFailed, EntryState::Applied),
        );
        assert_eq!(listed_ids(journal.path()), vec!["1766000000014-real"]);
    }

    /// Requirement 3: a disc set's tracks are not games ("1 game", not 21).
    #[test]
    fn a_disc_set_counts_as_one_game() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let mut t = organisation_in("1766000000015-set", T::ApplyFailed, EntryState::Applied);
        for n in 0..20 {
            let mut track = t.entries[0].clone();
            track.unknown.clear();
            track.unknown.insert(
                "organisation_companion_v1".into(),
                serde_json::json!({"lead": "/nonexistent/roms/a.nes"}),
            );
            track.source_path = PathBuf::from(format!("/nonexistent/roms/a{n}.bin"));
            track.destination_path = PathBuf::from(format!("/nonexistent/roms/NES/a{n}.bin"));
            t.entries.push(track);
        }
        write(journal.path(), &t);
        let listed = list_stopped_in(journal.path(), &[]);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].moved, 1,
            "one game, its 20 tracks are not counted"
        );
        assert_eq!(undo_total(&[], &[t]), 1);
    }

    /// R1: a picked file (only the uncatalogued marker) is a game; a set
    /// member with its own library row is not.
    #[test]
    fn a_picked_file_is_a_game_and_a_set_member_with_a_row_is_not() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let mut picked =
            organisation_in("1766000000017-picked", T::ApplyFailed, EntryState::Applied);
        picked.entries[0].unknown.clear();
        picked.entries[0]
            .unknown
            .insert("organisation_uncatalogued_v1".into(), serde_json::json!({}));
        assert_eq!(undo_total(&[], std::slice::from_ref(&picked)), 1);
        let journal = tempfile::tempdir().unwrap();
        write(journal.path(), &picked);
        assert_eq!(
            list_stopped_in(journal.path(), &[])[0].moved,
            1,
            "not 0 games"
        );
        // A set member that has a library row of its own is still a member.
        let mut set = organisation_in("1766000000018-set", T::ApplyFailed, EntryState::Applied);
        let mut member = set.entries[0].clone();
        member.source_path = PathBuf::from("/nonexistent/roms/t1.bin");
        member.destination_path = PathBuf::from("/nonexistent/roms/NES/t1.bin");
        member.unknown.insert(
            "organisation_companion_v1".into(),
            serde_json::json!({"lead": "/nonexistent/roms/a.nes"}),
        );
        set.entries.push(member);
        assert_eq!(undo_total(&[], std::slice::from_ref(&set)), 1, "one game");
    }

    /// Requirement 1: nothing starts beside a scan, a rename or a History
    /// Undo, and the reason is on screen (never a silent return).
    #[test]
    fn moving_and_undo_refuse_beside_another_change_with_a_reason() {
        let mut state = State {
            other_change: Some("a library scan"),
            ..State::default()
        };
        state.undo_folder_move("1766000000016-x");
        assert!(!state.busy(), "no worker was started");
        assert!(
            state
                .undo_message
                .as_deref()
                .is_some_and(|m| m.contains("Nothing was changed: a library scan is running")),
            "{:?}",
            state.undo_message
        );
        state.undo_message = None;
        state.finish_interrupted();
        assert!(!state.busy());
        assert!(state.undo_message.is_some());
        // The automatic path (identify, then organise) ends in start_apply.
        state.undo_message = None;
        state.start_apply(Vec::new(), Vec::new());
        assert!(matches!(state.phase, Phase::Failed(_)));
        assert!(!state.busy());
    }

    /// A stopped run (ApplyFailed with a moved game) is listed from the
    /// journal alone, also after a restart; a rolled-back one and the last
    /// run (offered by its own button) are not.
    #[test]
    fn a_stopped_run_is_listed_from_the_journal_with_its_moved_games() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        for (id, state, entry) in [
            ("1766000000003-stopped", T::ApplyFailed, EntryState::Applied),
            ("1766000000004-done", T::RolledBack, EntryState::RolledBack),
        ] {
            let mut t = transaction_in(state, entry);
            t.transaction_id = id.into();
            // The marker every organisation entry carries.
            for e in &mut t.entries {
                e.unknown
                    .insert("organisation_catalogue_v1".into(), serde_json::json!({}));
            }
            archivefs_core::dat::rename_apply::journal::write_journal(journal.path(), &t).unwrap();
        }
        let listed = list_stopped_in(journal.path(), &[]);
        assert_eq!(listed.len(), 1, "only the stopped one, not the rolled back");
        assert_eq!(listed[0].moved, 1);
        assert!(stopped_run_line(&listed[0]).contains("1 game(s) moved"));
        let skipped = list_stopped_in(journal.path(), &["1766000000003-stopped".to_string()]);
        assert!(skipped.is_empty(), "the last run is not listed twice");
    }

    /// Only a rolled-back (or never-moved) transaction is dropped, and the
    /// message never claims games are back when none was put back.
    #[test]
    fn only_a_fully_rolled_back_transaction_is_dropped_and_nothing_is_claimed() {
        use archivefs_core::dat::rename_apply::model::TransactionState as T;
        let journal = tempfile::tempdir().unwrap();
        let done = transaction_in(T::RolledBack, EntryState::RolledBack);
        archivefs_core::dat::rename_apply::journal::write_journal(journal.path(), &done).unwrap();
        let (fresh, notes) = journal_transactions(journal.path(), vec![done]);
        assert!(fresh.is_empty() && notes.is_empty());
        let outcome = run_undo(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            journal.path(),
            &Progress::default(),
        );
        assert_eq!(outcome.message, "Nothing was left to put back.");
        assert!(!outcome.message.contains("every game"));
    }

    /// A folder that could not be put back keeps its place in the last run.
    #[test]
    fn a_folder_that_could_not_be_put_back_stays_in_the_list() {
        let journal = journal_with_dev_10_5_record();
        let record = list_committed_in(journal.path()).remove(0).record;
        let outcome = run_undo(
            vec![record],
            Vec::new(),
            Vec::new(),
            journal.path(),
            &Progress::default(),
        );
        assert_eq!(outcome.left_folders.len(), 1, "refused, so still listed");
    }

    #[test]
    fn close_anyway_is_offered_only_after_a_stop_and_a_long_quiet() {
        let long = CLOSE_ANYWAY_AFTER;
        let short = std::time::Duration::from_secs(5);
        assert!(!close_anyway_offered(None, long), "no wish: keep waiting");
        assert!(
            !close_anyway_offered(Some(short), long),
            "asked a moment ago: keep waiting (a long healthy step is not stuck)"
        );
        assert!(
            !close_anyway_offered(Some(long), short),
            "progress moved a moment ago: keep waiting"
        );
        assert!(close_anyway_offered(Some(long), long));
    }

    /// One drive that does not answer does not silence a healthy one: the
    /// places on the silent mount are "cannot check now" with no new wait,
    /// the places on the other mount are still looked at.
    #[test]
    fn a_silent_drive_silences_only_its_own_places() {
        let mut watch = DriveWatch {
            mounts: vec![PathBuf::from("/mnt/a"), PathBuf::from("/mnt/b")],
            silent: [PathBuf::from("/mnt/a")].into_iter().collect(),
        };
        assert_eq!(
            watch.mount_of(Path::new("/mnt/a/x/y")),
            PathBuf::from("/mnt/a")
        );
        assert_eq!(
            watch.mount_of(Path::new("/mnt/b/x")),
            PathBuf::from("/mnt/b")
        );
        assert!(
            matches!(watch.look(Path::new("/mnt/a/x")), Look::Skipped),
            "silent: not asked"
        );
        assert!(
            matches!(watch.look(Path::new("/mnt/b/none-such")), Look::Answer(_)),
            "a healthy drive still answers"
        );
    }

    /// A worker that dies leaves the page's lists as they were and asks for
    /// the library and the journal to be read again.
    #[test]
    fn a_dead_worker_leaves_the_undoable_lists_and_asks_for_a_fresh_read() {
        let mut state = State::default();
        state.applied_folders.push(folder_record("first"));
        let (sender, receiver) = mpsc::channel::<Message>();
        state.receiver = Some(receiver);
        state.undoing = true;
        drop(sender);
        state.poll();
        assert_eq!(state.applied_folders.len(), 1, "nothing undoable is lost");
        assert!(state.library_changed && state.pending_folder_moves.is_none());
        assert!(!state.undoing && !state.busy());
    }

    /// A stop asked for before the worker starts touches nothing, keeps every
    /// record in its original order for a second press, and says so by name.
    #[test]
    fn a_stopped_undo_keeps_every_unreached_record_in_order_and_says_so() {
        let journal = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let outcome = run_undo(
            vec![folder_record("a"), folder_record("b")],
            Vec::new(),
            Vec::new(),
            journal.path(),
            &progress,
        );
        let ids: Vec<_> = outcome.left_folders.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"], "order kept, nothing dropped");
        assert!(outcome.message.contains("2 record(s) are not put back yet"));
        assert!(
            !outcome.message.contains("not reached"),
            "no bracket when no game was left out"
        );
        assert!(outcome.message.contains("Press Undo again"));
        assert_eq!(progress.done.load(Ordering::Relaxed), 0);
    }

    /// Stop in plain words: what is finished, what stays as it was, whether
    /// Undo can put it back; and games Stop left alone are not "Failed".
    #[test]
    fn stop_says_what_is_finished_what_stays_and_that_undo_is_possible() {
        let mut report = Report {
            stopped: true,
            organised: 2,
            not_reached: 3,
            transactions: vec!["t1".into()],
            ..Report::default()
        };
        let text = report.lines().join("\n");
        assert!(
            text.contains(
                "You pressed Stop. 2 games were already moved and stay in their new places."
            ),
            "{text}"
        );
        assert!(
            text.contains("3 more were not touched and still where they were."),
            "{text}"
        );
        assert!(text.contains("Undo puts back what was moved"), "{text}");
        assert!(text.contains("Failed: 0."), "Stop is not a failure: {text}");
        report.organised = 0;
        report.not_reached = 1;
        report.transactions.clear();
        let text = report.lines().join("\n");
        assert!(
            text.contains("Nothing was moved, so there is nothing to undo."),
            "{text}"
        );
        assert!(
            text.contains("1 more was not touched and still where it was."),
            "{text}"
        );
        // No Stop, no Stop words.
        assert!(Report::default().stop_lines().is_empty());
    }

    #[test]
    fn automatic_organising_is_off_until_switched_on() {
        assert!(!load_preferences(None).auto_organise_confirmed);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PREFERENCES_FILE);
        assert!(!load_preferences(Some(&path)).auto_organise_confirmed);
        save_preferences(
            &path,
            &Preferences {
                auto_organise_confirmed: true,
            },
        )
        .unwrap();
        assert!(load_preferences(Some(&path)).auto_organise_confirmed);
    }

    #[test]
    fn report_counts_saves_apart_from_games_and_says_retroarch_once() {
        let report = Report {
            organised: 1,
            saves_moved: 2,
            retroarch_notice: Some(RETROARCH_UNSURE),
            ..Default::default()
        };
        let text = report.lines().join("\n");
        assert!(text.contains("Organised 1 game into"), "{text}");
        assert!(
            text.contains("2 saves beside their games moved with them"),
            "{text}"
        );
        assert_eq!(text.matches("cannot tell which game").count(), 1, "{text}");
    }

    #[test]
    fn report_states_every_outcome_and_the_romm_next_step() {
        let report = Report {
            organised: 3,
            to_unknown: 1,
            already_correct: 2,
            collisions: 1,
            left_alone: 4,
            failed: vec!["x: busy".into()],
            romm_platforms: BTreeSet::from(["Nintendo Entertainment System".to_string()]),
            transactions: vec!["t".into()],
            ..Default::default()
        };
        let text = report.lines().join("\n");
        assert!(text.contains("Organised 3 games"));
        assert!(text.contains("1 moved to Unnamed/Unknown"));
        assert!(text.contains("Already correct: 2. Collisions left untouched: 1. Left for you to review: 4. Failed: 1."));
        assert!(text.contains("RomM: run a Quick scan of Nintendo Entertainment System"));
        assert!(text.contains("Undo"));
    }

    #[test]
    fn excluded_games_are_named_with_their_reason() {
        assert!(excluded_lines(&[]).is_empty());
        let one = excluded_lines(&[(
            PathBuf::from("/tmp/Game.zip"),
            "Outside every library source folder.".into(),
        )]);
        assert_eq!(
            one[0],
            "1 picked game is not included in this preview and will not be moved:"
        );
        assert_eq!(
            one[1],
            "Not moved: /tmp/Game.zip - Outside every library source folder."
        );
        let many: Vec<(PathBuf, String)> = (0..52)
            .map(|i| (PathBuf::from(format!("/x/{i}.zip")), "why".into()))
            .collect();
        let lines = excluded_lines(&many);
        assert!(lines[0].starts_with("52 picked games are"));
        assert_eq!(lines.len(), 1 + 50 + 1);
        assert_eq!(lines.last().unwrap(), "...and 2 more.");
    }
}

//! Blue page: the Save Manager. Every PS1, PS2 and Dreamcast save and save state on this
//! machine, by game, with the library game it belongs to, and verified
//! backups and exports.
//!
//! Originals are only read, except a memory card the person restores from its
//! backup or undoes: that goes through the guarded restore. Everything that looks at storage, even only to
//! tell where a file is kept, happens on a worker thread that can be given up
//! on; this module owns the page state and its drawing. Nothing here needs the
//! library database: the page hands its games over.

use super::keep_progress_view::{KeptRow, RecoveryAction, RecoveryChoice, RecoveryRow, UndoChoice};
use crate::ui::components::{
    ActionStyle, StatusTone, action_button, banner, card, format_size, status_badge, tab_row,
};
use archivefs_core::cheat_finder::pine::keep;
use archivefs_core::memory_card_inventory::restore_guard::{
    ProcScanQuiescence, Ps2RestoreDiscovery, Ps2RestorePhase,
};
use archivefs_core::memory_card_manager::{
    CardHealth, CardPlatform,
    backup::{self as card_backup, CardBackup, CardRepair},
    restore::{self, Places, RestorePreview},
    retention,
};
use archivefs_core::save_library::{
    self as saves, EntryKind, GameSaves, SaveEntry, SaveLibrary, SearchRoots, StateEmulator,
    associate::{
        self, Association, DiscCheck, LibraryGame, LibraryIndex, Links, Strength, may_belong,
        not_checkable,
    },
    disc_check::{CheckFailure, DiscChecker},
    preserve::{self, Describe, SaveBackup},
    states,
    storage::{Guard, Storage},
};
use archivefs_core::save_snapshots::tree_restore::safety::{FilesystemSpace, QuiescenceProvider};
use eframe::egui;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

mod view;
pub(super) use view::show;

/// Where this page writes. All are EmuWiz's own folders, except the export
/// folder, which the person may change.
#[derive(Clone, Debug)]
pub(super) struct Folders {
    pub card_backups: PathBuf,
    pub backups: PathBuf,
    pub exports: PathBuf,
    pub links: PathBuf,
    pub journals: PathBuf,
    /// Saves a Cheat Finder session with Keep Progress left waiting.
    pub recoveries: PathBuf,
    /// Where Cheat Finder sessions have their folders: one that never
    /// reached its close may still hold saves to offer.
    pub finder_sessions: Option<PathBuf>,
}

impl Folders {
    fn places(&self) -> Places {
        Places {
            backups: self.card_backups.clone(),
            journals: self.journals.clone(),
        }
    }

    fn live() -> Result<Self, String> {
        let text = |error: archivefs_core::ArchiveFsError| error.to_string();
        Ok(Self {
            card_backups: card_backup::default_backup_root().map_err(text)?,
            backups: preserve::default_backup_root().map_err(text)?,
            exports: preserve::default_export_root().map_err(text)?,
            links: Links::default_path().map_err(text)?,
            journals: Places::standard().map_err(text)?.journals,
            recoveries: keep::default_records_dir()?,
            finder_sessions: archivefs_core::cheat_finder::finder::default_scratch_parent()
                .ok()
                .and_then(|parent| std::fs::canonicalize(parent).ok()),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PlatformFilter {
    #[default]
    All,
    Ps1,
    Ps2,
    Dreamcast,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LinkFilter {
    #[default]
    All,
    Linked,
    Unlinked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Games,
    Cards,
    Backups,
    /// Saves from Cheat Finder sessions waiting for a decision.
    Recovery,
}

/// What the page asks its owner to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Request {
    OpenGame(i64),
    OpenCard(PathBuf),
}

/// What the person asked of one save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Act {
    BackUp(Vec<usize>),
    ExportOne(usize),
    ExportWhole(PathBuf),
    BackUpCard(PathBuf),
    /// Put the card as it was in this backup back, as just shown.
    Restore(Box<RestorePreview>),
    /// Take back the change this journal records.
    Undo(PathBuf),
    /// A decision about saves a Cheat Finder session left waiting.
    Recovery(RecoveryAction),
    /// Delete this card backup (its file), as just confirmed.
    DeleteBackup(PathBuf),
    /// Delete a backup something still needs: the person confirmed against
    /// exactly these holds.
    DeleteProtected(PathBuf, Vec<retention::Hold>),
    /// A repair was not confirmed: drop the repaired copy made for it.
    DropRepair(Box<CardBackup>),
}

/// What EmuWiz keeps: backups, and the changes made to cards.
#[derive(Default)]
struct Kept {
    card_backups: Vec<CardBackup>,
    backups: Vec<SaveBackup>,
    changes: Ps2RestoreDiscovery,
    recoveries: Vec<RecoveryRow>,
    /// Session folders kept because their card could not be read in full:
    /// the folder and why. Never removed by EmuWiz.
    preserved_cards: Vec<(PathBuf, String)>,
    /// What keeps each card backup (by its file); none: it may be deleted.
    holds: HashMap<PathBuf, Vec<retention::Hold>>,
    /// Card changes whose Undo can succeed now.
    undo_ok: HashSet<PathBuf>,
    /// Merges Keep Progress made, for Undo of single saves.
    kept_saves: Vec<KeptRow>,
}

struct Loaded {
    library: SaveLibrary,
    kept: Kept,
    links: Result<Links, String>,
    /// The links this page had when the file was read, if all were saved.
    links_turn: Option<u64>,
    folders: Folders,
}

struct Done {
    text: Result<String, String>,
    kept: Kept,
    /// A card was changed, so the saves are looked for again.
    changed: bool,
}

enum Outcome {
    Loaded(Box<Loaded>),
    Done(Box<Done>),
    Checked(PathBuf, String),
    Preview(Result<Box<RestorePreview>, String>),
    Failed(String),
    OpenCard(Result<PathBuf, String>),
    Folder(Option<PathBuf>),
}

/// Work on a thread of its own.
struct Worker<T> {
    receiver: Receiver<T>,
    started: Instant,
    /// Gone when the thread is.
    alive: Weak<()>,
    /// Waits for the person, not for storage.
    unhurried: bool,
}

impl<T: Send + 'static> Worker<T> {
    fn start(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        Self::run(receiver, move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        })
    }

    fn run(receiver: Receiver<T>, work: impl FnOnce() + Send + 'static) -> Self {
        let token = Arc::new(());
        let alive = Arc::downgrade(&token);
        std::thread::spawn(move || {
            work();
            drop(token);
        });
        Self {
            receiver,
            started: Instant::now(),
            alive,
            unhurried: false,
        }
    }

    fn slow(&self) -> bool {
        !self.unhurried && self.started.elapsed() >= SLOW
    }
}

/// Writes the links, and whatever they have become meanwhile, until there is
/// nothing more to write.
struct LinksJob {
    /// The links as the file now has them.
    worker: Worker<Result<Links, String>>,
    next: Arc<Mutex<NextLinks>>,
}

struct NextLinks {
    open: bool,
    links: Option<Links>,
}

impl LinksJob {
    /// False if the writer is done already.
    fn add(&self, links: &Links) -> bool {
        let Ok(mut next) = self.next.lock() else {
            return false;
        };
        if next.open {
            next.links = Some(links.clone());
        }
        next.open
    }
}

impl Drop for LinksJob {
    /// When EmuWiz closes: a moment for the last change.
    fn drop(&mut self) {
        if self.worker.alive.strong_count() > 0 {
            let _ = self.worker.receiver.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// How long work goes on before the person is offered to give up on it.
const SLOW: Duration = Duration::from_secs(10);
/// With this many threads given up on and still not back, no more are started.
const MAX_GIVEN_UP: usize = 3;

/// Drops those that are back; says whether there are too many left.
fn crowded(given_up: &mut Vec<Weak<()>>) -> bool {
    given_up.retain(|alive| alive.strong_count() > 0);
    given_up.len() >= MAX_GIVEN_UP
}

const NOT_ANSWERING: &str = "Not started, because earlier work is still waiting for storage that does not answer. Reconnect that storage, or restart EmuWiz.";

/// Which game each group of saves belongs to, and what that rests on.
struct Matched {
    turn: u64,
    associations: Vec<Association>,
    storage: HashMap<i64, Storage>,
    checked: HashMap<i64, String>,
}

/// One screenshot of the selected game.
type Shot = (PathBuf, Option<states::Screenshot>);
/// Screenshots shown for one game, newest first: what bounds their memory.
const MAX_SHOTS: usize = 48;

/// Checks at once on local storage, and on any other. Apart, so that storage
/// that does not answer never holds up a local check.
const LOCAL_CHECKS: usize = 4;
const OTHER_CHECKS: usize = 2;

/// A disc check under way. Stopped when dropped.
struct DiscJob {
    id: i64,
    path: PathBuf,
    storage: Storage,
    /// The code of the saves it was checked for.
    wanted: Option<String>,
    started: Instant,
    cancel: Arc<AtomicBool>,
    receiver: Receiver<Result<DiscCheck, CheckFailure>>,
}

impl DiscJob {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for DiscJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct State {
    folders: Option<Folders>,
    /// Fixed places to look (tests); otherwise this user's emulators.
    roots: Option<SearchRoots>,
    started: bool,
    /// The last look for saves finished: false while one runs and after one
    /// was stopped, so a stopped look is never taken for "no saves".
    looked: bool,
    job: Option<Worker<Outcome>>,
    busy: Option<String>,
    /// Threads the page stopped waiting for.
    given_up: Vec<Weak<()>>,
    /// Asked of the page by work that has ended.
    request: Option<Request>,
    /// When the page was last shown.
    shown: Option<Instant>,
    library: Arc<SaveLibrary>,
    games: Vec<GameSaves>,
    links: Links,
    /// Counts changes to the links; `links_unsaved` while one is not on disk.
    links_turn: u64,
    links_unsaved: bool,
    links_job: Option<LinksJob>,
    /// What the links file was last seen to hold.
    links_on_disk: Links,
    /// Why links cannot be saved, if they could not be read.
    links_problem: Option<String>,
    seen_library: std::sync::Weak<super::library::Library>,
    /// Whether the app has any games yet; until then nothing is "not matched".
    library_known: bool,
    library_games: Arc<Vec<LibraryGame>>,
    /// Empty until matched; otherwise one for each of `games`.
    associations: Vec<Association>,
    /// Where each library file was kept when last matched.
    storage: HashMap<i64, Storage>,
    /// The code each library file was checked to have.
    checked: HashMap<i64, String>,
    /// Counts what matching depends on; `match_wanted` while it is behind.
    match_turn: u64,
    match_wanted: bool,
    match_job: Option<Worker<Matched>>,
    guard: Guard,
    /// Each has its own reader, so none can hold up the page or the others.
    disc_jobs: Vec<DiscJob>,
    checker: Option<DiscChecker>,
    kept: Kept,
    /// What is ticked in each waiting Cheat Finder recovery.
    recovery_choices: HashMap<PathBuf, RecoveryChoice>,
    undo_choices: HashMap<PathBuf, UndoChoice>,
    /// The backup whose Delete is being confirmed.
    confirm_delete: Option<PathBuf>,
    /// Shown before a card is replaced, until it is or is not.
    restoring: Option<Box<RestorePreview>>,
    /// A card changed and its saves are to be read again.
    look_again: bool,
    /// Tells whether an emulator uses a card; the running system's if none.
    emulators: Option<Arc<dyn QuiescenceProvider + Send + Sync>>,
    checks: HashMap<PathBuf, String>,
    selected: Option<String>,
    tab: Tab,
    platform: PlatformFilter,
    link: LinkFilter,
    search: String,
    /// The game whose title already pre-filled the search, so it happens once.
    started_on: Option<i64>,
    /// The title that pre-filled the search, so a later game may replace it
    /// while words the person typed themselves are never overwritten.
    seeded_title: Option<String>,
    linking: Option<String>,
    link_search: String,
    disc_notes: BTreeMap<i64, String>,
    message: Option<(bool, String)>,
    shots_job: Option<Worker<Shot>>,
    old_shots: Vec<Weak<()>>,
    shots_for: Option<String>,
    textures: HashMap<PathBuf, Option<egui::TextureHandle>>,
    icons: super::save_icon::SaveIcons,
    /// Holds every worker up, like storage that does not answer.
    #[cfg(test)]
    hold: Arc<Mutex<()>>,
}

impl State {
    /// Opens on the game the person came from: its title goes in the search
    /// box once, and clearing the box shows every save again.
    /// "Where are my saves?" for a library game, from what this page holds:
    /// nothing is read. `None` until a look for saves has finished and been
    /// matched to the library in this session (then say "open Saves first",
    /// never "no saves"), while it is looking again, and after a look that
    /// was stopped. A game of a system the page does not look after answers
    /// "not covered".
    pub(super) fn where_are_saves(
        &self,
        game_id: i64,
        installations: &[archivefs_core::save_library::by_game::InstallationLabel],
    ) -> Option<archivefs_core::save_library::by_game::SavesAnswer> {
        let settled = self.looked
            && self.job.is_none()
            && self.match_job.is_none()
            && !self.match_wanted
            && self.associations.len() == self.games.len();
        settled.then(|| {
            archivefs_core::save_library::by_game::where_are_saves(
                &self.library,
                &self.games,
                &self.associations,
                &self.library_games,
                game_id,
                installations,
            )
        })
    }

    pub(super) fn start_on_game(&mut self, id: i64, title: &str) {
        if self.started_on == Some(id) {
            return;
        }
        self.started_on = Some(id);
        let ours = self.seeded_title.as_deref() == Some(self.search.as_str());
        if self.search.trim().is_empty() || ours {
            self.search = title.to_string();
            self.seeded_title = Some(title.to_string());
        }
    }

    #[cfg(test)]
    pub(super) fn search_text(&self) -> &str {
        &self.search
    }

    #[cfg(test)]
    pub(super) fn type_search(&mut self, text: &str) {
        self.search = text.to_string();
    }

    /// For workers to pass first; only tests can hold it shut.
    fn gate(&self) -> impl FnOnce() + Send + 'static {
        #[cfg(test)]
        let hold = Arc::clone(&self.hold);
        move || {
            #[cfg(test)]
            drop(hold.lock());
        }
    }

    #[cfg(test)]
    fn for_test(roots: SearchRoots, folders: Folders) -> Self {
        Self {
            roots: Some(roots),
            folders: Some(folders),
            ..Self::default()
        }
    }

    /// Takes the games from `library` when it is not the one seen last. A
    /// weak handle only, so the page never makes the app copy its library.
    pub(super) fn follow(&mut self, library: &super::SharedLibrary) {
        if !std::ptr::eq(self.seen_library.as_ptr(), Arc::as_ptr(library)) {
            self.seen_library = Arc::downgrade(library);
            self.library_known = !library.games.is_empty();
            self.set_library(library_games(&library.games));
        }
    }

    fn set_library(&mut self, games: Vec<LibraryGame>) {
        if games != *self.library_games {
            self.library_games = Arc::new(games);
            self.forget_matches();
        }
    }

    /// Matches again; what is known until then stays shown.
    fn match_again(&mut self) {
        self.match_turn += 1;
        self.match_wanted = true;
    }

    /// Matches again, and shows nothing that may not hold any more.
    fn forget_matches(&mut self) {
        self.associations.clear();
        self.storage.clear();
        self.match_again();
    }

    fn matching(&self) -> bool {
        self.match_wanted || self.match_job.is_some()
    }

    fn poll_matching(&mut self, ctx: &egui::Context) {
        if self.links.forget_lapsed() {
            self.forget_matches();
        }
        let result = self
            .match_job
            .as_ref()
            .map(|job| (job.receiver.try_recv(), job.slow()));
        match result {
            Some((Ok(matched), _)) => {
                self.match_job = None;
                if matched.turn == self.match_turn {
                    self.associations = matched.associations;
                    self.storage = matched.storage;
                    self.checked = matched.checked;
                }
            }
            Some((Err(TryRecvError::Disconnected), _)) => {
                self.match_job = None;
                self.message = Some((false, "Matching saves to games stopped.".into()));
            }
            // Given up on for a newer turn only.
            Some((Err(TryRecvError::Empty), true))
                if self.match_wanted && !crowded(&mut self.given_up) =>
            {
                self.given_up
                    .extend(self.match_job.take().map(|job| job.alive));
            }
            Some((Err(TryRecvError::Empty), _)) | None => {}
        }
        if self.match_wanted && self.match_job.is_none() && !crowded(&mut self.given_up) {
            self.match_wanted = false;
            let turn = self.match_turn;
            let (games, library) = (self.games.clone(), Arc::clone(&self.library));
            let (library_games, links) = (Arc::clone(&self.library_games), self.links.clone());
            let (guard, gate) = (self.guard.clone(), self.gate());
            self.match_job = Some(Worker::start(ctx, move || {
                gate();
                let mounts = guard.mounts();
                let storage = library_games
                    .iter()
                    .map(|game| (game.id, mounts.place(&game.path).storage))
                    .collect();
                let index = LibraryIndex::new(&library_games, &links, mounts);
                Matched {
                    turn,
                    storage,
                    associations: games
                        .iter()
                        .map(|game| associate::associate(&library, game, &index, &links))
                        .collect(),
                    checked: index
                        .checked_codes()
                        .map(|(id, code)| (id, code.to_string()))
                        .collect(),
                }
            }));
        }
        if self.matching() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Where a library file is kept, once that is known.
    fn storage_of(&self, id: i64) -> Option<Storage> {
        self.storage.get(&id).copied()
    }

    /// Whether these saves may be tied to this game at all.
    fn offered(&self, game: &GameSaves, candidate: &LibraryGame) -> bool {
        candidate.platform == game.platform
            && game.product_code.as_deref().is_some_and(|code| {
                let checked = self.checked.get(&candidate.id).map(String::as_str);
                may_belong(code, candidate, checked)
            })
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        busy: impl Into<String>,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        if crowded(&mut self.given_up) {
            self.message = Some((false, NOT_ANSWERING.into()));
            return;
        }
        let gate = self.gate();
        self.busy = Some(busy.into());
        self.job = Some(Worker::start(ctx, move || {
            gate();
            work()
        }));
    }

    /// Frees the page from work that does not come back.
    fn stop_waiting(&mut self) {
        let Some(job) = self.job.take() else { return };
        self.given_up.push(job.alive);
        self.busy = None;
        self.message = Some((
            false,
            "Stopped waiting for storage that does not answer. If a copy or a restore was being made, it \
             may still be finished later; “Look again” shows what there is."
                .into(),
        ));
    }

    pub(super) fn refresh(&mut self, ctx: &egui::Context) {
        let folders = self.folders.clone();
        let roots = self.roots.clone();
        let guard = self.guard.clone();
        let links_turn =
            (!self.links_unsaved && self.links_job.is_none()).then_some(self.links_turn);
        self.looked = false;
        self.start(ctx, "Looking for saves…", move || {
            let folders = match folders.map_or_else(Folders::live, Ok) {
                Ok(folders) => folders,
                Err(error) => return Outcome::Failed(error),
            };
            // Every look through one gate (owner 2026-12-24): a silent or
            // disconnected drive holds up nothing and is named as skipped.
            let gate = std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new());
            super::saves_states::folder_mounts::remember_saved(&gate);
            let search_guard = guard.clone();
            let mut library = search_through_gate(&gate, move || match roots {
                Some(roots) => SearchRoots {
                    guard: search_guard,
                    ..roots
                },
                None => SearchRoots::live(search_guard),
            });
            archivefs_core::save_library::note_unreachable_as_skipped(
                &gate,
                &guard,
                &mut library.skipped,
            );
            let kept = kept_in(&folders, &guard, &mut library.skipped);
            Outcome::Loaded(Box::new(Loaded {
                library,
                kept,
                links: guard
                    .require_local_destination(&folders.links)
                    .and_then(|()| Links::load(&folders.links)),
                links_turn,
                folders,
            }))
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.job.is_none() && std::mem::take(&mut self.look_again) {
            self.refresh(ctx);
        }
        // Not drawn for a while: the person went to another page.
        let away = self
            .shown
            .replace(Instant::now())
            .is_some_and(|shown| shown.elapsed() > Duration::from_secs(3));
        self.poll_shots(ctx);
        if let Some(job) = &self.job {
            ctx.request_repaint_after(Duration::from_millis(500));
            let outcome = match job.receiver.try_recv() {
                Ok(outcome) => Some(Ok(outcome)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(())),
            };
            if let Some(outcome) = outcome {
                self.job = None;
                self.busy = None;
                match outcome {
                    Ok(Outcome::OpenCard(Ok(_))) if away => {}
                    Ok(outcome) => self.finish(outcome),
                    Err(()) => {
                        self.message = Some((false, "The save worker stopped. Try again.".into()));
                    }
                }
            }
        }
        let mut at = 0;
        while at < self.disc_jobs.len() {
            let result = match self.disc_jobs[at].receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => {
                    at += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(CheckFailure::Unreadable(
                    "the check stopped unexpectedly".into(),
                )),
            };
            let job = self.disc_jobs.remove(at);
            self.finish_disc(&job, result);
        }
        if !self.disc_jobs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        self.poll_links(ctx);
        self.poll_matching(ctx);
    }

    fn finish_disc(&mut self, job: &DiscJob, result: Result<DiscCheck, CheckFailure>) {
        let file = located(&job.path, job.storage);
        let check = match result {
            Ok(check) => check,
            Err(failure) => {
                let note = format!("{file}: {}", failure.explanation());
                // The page may be showing another game by now.
                if !matches!(failure, CheckFailure::Unreadable(_)) {
                    self.message = Some((false, note.clone()));
                }
                self.disc_notes.insert(job.id, note);
                return;
            }
        };
        let other = job
            .wanted
            .as_ref()
            .filter(|wanted| saves::plain_code(wanted) != saves::plain_code(&check.code));
        let kept = self.links.remember(&check);
        let mut note = match &other {
            Some(wanted) => format!(
                "The disc code in {file} is {}, not {wanted}: that file is not this game.",
                check.code
            ),
            None => format!(
                "The disc code in {file} is {}. This says nothing of other copies.",
                check.code
            ),
        };
        if !kept {
            note.push_str(" Storage was mounted or unmounted meanwhile, so this was not kept; check it again.");
        }
        // The file then leaves the suggestions, and its note with it.
        if other.is_some() {
            self.message = Some((false, note.clone()));
        }
        self.disc_notes.insert(job.id, note);
        self.save_links();
        self.match_again();
    }

    fn finish(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Loaded(loaded) => {
                self.looked = true;
                self.games = saves::by_game(&loaded.library);
                self.library = Arc::new(loaded.library);
                self.icons.clear();
                self.kept = loaded.kept;
                self.restoring = None;
                self.folders.get_or_insert(loaded.folders);
                match loaded.links {
                    Ok(mut links) => {
                        // Not over a change made while it was read, unless
                        // that was not to be remembered anyway.
                        let mended = self.links_problem.take().is_some();
                        if mended || loaded.links_turn == Some(self.links_turn) {
                            self.links_on_disk = links.clone();
                            links.keep_session(&self.links);
                            self.links = links;
                        }
                    }
                    Err(error) => {
                        // Nothing is written over it, not even what waits.
                        if let Some(job) = &self.links_job
                            && let Ok(mut next) = job.next.lock()
                        {
                            next.links = None;
                        }
                        if std::mem::take(&mut self.links_unsaved) {
                            self.message = Some((
                                false,
                                format!("The last change was not remembered: {error}"),
                            ));
                        }
                        self.links_problem = Some(error);
                    }
                }
                self.forget_matches();
                // States may have been written again.
                self.drop_shots();
                if self
                    .selected
                    .as_ref()
                    .is_none_or(|key| !self.games.iter().any(|game| &game.key() == key))
                {
                    self.selected = self.games.first().map(GameSaves::key);
                }
            }
            Outcome::Done(done) => {
                self.kept = done.kept;
                self.look_again = done.changed;
                self.message = Some(match done.text {
                    Ok(text) => (true, text),
                    Err(text) => (false, text),
                });
            }
            Outcome::Checked(location, text) => {
                self.checks.insert(location, text);
            }
            Outcome::Preview(Ok(preview)) => self.restoring = Some(preview),
            Outcome::Preview(Err(why)) | Outcome::Failed(why) => {
                self.message = Some((false, why));
            }
            Outcome::OpenCard(Ok(path)) => self.request = Some(Request::OpenCard(path)),
            Outcome::OpenCard(Err(why)) => self.message = Some((false, why)),
            Outcome::Folder(folder) => {
                if let (Some(folder), Some(folders)) = (folder, &mut self.folders) {
                    folders.exports = folder;
                }
            }
        }
    }

    fn poll_shots(&mut self, ctx: &egui::Context) {
        while let Some(job) = &self.shots_job {
            match job.receiver.try_recv() {
                Ok((path, shot)) => {
                    let texture = shot.map(|shot| {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [shot.width as usize, shot.height as usize],
                            &shot.rgba,
                        );
                        ctx.load_texture(
                            format!("save-state:{}", path.display()),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.textures.insert(path, texture);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.shots_job = None,
            }
        }
    }

    /// Lets go of every screenshot. A reader ends at its next one.
    fn drop_shots(&mut self) {
        self.old_shots
            .extend(self.shots_job.take().map(|job| job.alive));
        self.textures.clear();
        self.shots_for = None;
    }

    /// Reads the selected game's newest screenshots once. Only that game's
    /// are held, and one at a time is on its way.
    fn want_shots(&mut self, ctx: &egui::Context, game: &GameSaves) {
        let key = game.key();
        if self.shots_for.as_ref() == Some(&key) {
            return;
        }
        self.drop_shots();
        if crowded(&mut self.old_shots) {
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }
        let wanted: Vec<(StateEmulator, PathBuf)> = game
            .entries
            .iter()
            .map(|index| &self.library.entries[*index])
            .filter(|entry| entry.is_state())
            .filter_map(|entry| Some((state_emulator(entry)?, entry.source.clone())))
            .take(MAX_SHOTS)
            .collect();
        self.shots_for = Some(key);
        if wanted.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let (ctx, guard, gate) = (ctx.clone(), self.guard.clone(), self.gate());
        self.shots_job = Some(Worker::run(receiver, move || {
            gate();
            for (emulator, path) in wanted {
                let shot = guard
                    .is_local(&path)
                    .then(|| states::screenshot(emulator, &path).ok().flatten())
                    .flatten();
                if sender.send((path, shot)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
            drop(sender);
            ctx.request_repaint();
        }));
    }

    fn save_links(&mut self) {
        self.links_turn += 1;
        if let Some(problem) = &self.links_problem {
            self.message = Some((
                false,
                format!(
                    "This was not remembered, so the existing file is kept as it is: {problem}"
                ),
            ));
            return;
        }
        self.links_unsaved = true;
    }

    /// Writes changed links, one version after the other.
    fn poll_links(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.links_job {
            let failed = match job.worker.receiver.try_recv() {
                Ok(Ok(saved)) => {
                    self.links_on_disk = saved;
                    None
                }
                Err(TryRecvError::Empty) => {
                    if self.links_unsaved && job.add(&self.links) {
                        self.links_unsaved = false;
                    }
                    ctx.request_repaint_after(Duration::from_millis(500));
                    return;
                }
                Ok(Err(error)) => Some(error),
                Err(TryRecvError::Disconnected) => Some("the writer stopped".into()),
            };
            self.links_job = None;
            if let Some(error) = failed {
                self.message = Some((false, format!("This was not remembered: {error}")));
                self.links_unsaved = false;
                self.links_problem = Some(error);
            }
        }
        if !self.links_unsaved || self.links_problem.is_some() {
            return;
        }
        let Some(folders) = &self.folders else { return };
        self.links_unsaved = false;
        let (path, guard, gate) = (folders.links.clone(), self.guard.clone(), self.gate());
        let mut known = self.links_on_disk.clone();
        let next = Arc::new(Mutex::new(NextLinks {
            open: true,
            links: Some(self.links.clone()),
        }));
        let waiting = Arc::clone(&next);
        let worker = Worker::start(ctx, move || {
            gate();
            let shut = |why: String| {
                if let Ok(mut next) = waiting.lock() {
                    next.open = false;
                }
                why
            };
            loop {
                let links = {
                    let mut next = waiting.lock().map_err(|_| "the writer stopped")?;
                    next.open = next.links.is_some();
                    next.links.take()
                };
                let Some(links) = links else { return Ok(known) };
                guard.require_local_destination(&path).map_err(shut)?;
                links.save_over(&known, &path).map_err(shut)?;
                known = links;
            }
        });
        self.links_job = Some(LinksJob { worker, next });
    }

    /// Why a check of this file cannot start now.
    fn check_blocked(&self, id: i64, storage: Storage) -> Option<&'static str> {
        if self.disc_jobs.iter().any(|job| job.id == id) {
            return Some("This file is being checked.");
        }
        if let Some(why) = self
            .library_game(id)
            .and_then(|game| not_checkable(&game.path))
        {
            return Some(why);
        }
        let local = storage == Storage::Local;
        let running = self
            .disc_jobs
            .iter()
            .filter(|job| (job.storage == Storage::Local) == local)
            .count();
        (running >= if local { LOCAL_CHECKS } else { OTHER_CHECKS })
            .then_some("Enough checks are running on such storage. Wait, or cancel one.")
    }

    /// Reads the disc code of exactly this file, on the storage shown.
    fn check_disc(&mut self, ctx: &egui::Context, game: &LibraryGame, wanted: Option<String>) {
        let Some(storage) = self.storage_of(game.id) else {
            return;
        };
        if self.check_blocked(game.id, storage).is_some() {
            return;
        }
        if self.checker.is_none() {
            match DiscChecker::live() {
                Ok(checker) => self.checker = Some(checker),
                Err(error) => {
                    self.message = Some((false, format!("The disc cannot be checked: {error}")));
                    return;
                }
            }
        }
        let checker = self.checker.clone().expect("set above");
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        self.disc_notes.remove(&game.id);
        self.disc_jobs.push(DiscJob {
            id: game.id,
            path: game.path.clone(),
            storage,
            wanted,
            started: Instant::now(),
            cancel: Arc::clone(&cancel),
            receiver,
        });
        let (platform, path, ctx) = (game.platform, game.path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = sender.send(checker.check(platform, &path, storage, &cancel));
            ctx.request_repaint();
        });
    }

    fn link(&mut self, game: &GameSaves, file: &Path) {
        self.linking = None;
        let known = self.library_games.iter().find(|known| known.path == file);
        if known.is_some_and(|known| !self.offered(game, known)) {
            self.message = Some((
                false,
                "That file is known to be another game, so it was not linked.".into(),
            ));
            return;
        }
        self.links.choose(game, file);
        self.save_links();
        self.match_again();
    }

    fn unlink(&mut self, game: &GameSaves) {
        self.links.unlink(game);
        self.save_links();
        self.forget_matches();
    }

    /// Opens a card on the Memory cards page, if it is still on local storage.
    fn open_card(&mut self, ctx: &egui::Context, path: PathBuf) {
        let guard = self.guard.clone();
        self.start(ctx, "Looking for the card…", move || {
            Outcome::OpenCard(guard.require_local(&path).map(|()| path))
        });
    }

    fn choose_export_folder(&mut self, ctx: &egui::Context) {
        if self.job.is_some() {
            return;
        }
        self.start(ctx, "Choosing a folder…", || {
            Outcome::Folder(
                rfd::FileDialog::new()
                    .set_title("Choose a folder for exported saves")
                    .pick_folder(),
            )
        });
        if let Some(job) = &mut self.job {
            job.unhurried = true;
        }
    }

    pub(super) fn act(&mut self, ctx: &egui::Context, act: Act) {
        // Known since the saves were first looked for.
        let Some(folders) = self.folders.clone() else {
            return;
        };
        let library = Arc::clone(&self.library);
        let titles = self.display_titles();
        let guard = self.guard.clone();
        let busy = match &act {
            Act::BackUp(_) | Act::BackUpCard(_) => "Backing up and verifying…",
            Act::ExportOne(_) | Act::ExportWhole(_) => "Exporting and verifying…",
            Act::Restore(_) => "Backing up the card, then restoring and verifying…",
            Act::Undo(_) => "Undoing and verifying…",
            Act::Recovery(RecoveryAction::Discard(_)) => "Closing the recovery…",
            Act::Recovery(RecoveryAction::UndoSaves { .. }) => {
                "Backing up the card, then undoing and verifying…"
            }
            Act::DeleteBackup(_) | Act::DeleteProtected(..) => "Deleting the backup…",
            Act::Recovery(_) => "Backing up the card, then merging and verifying…",
            Act::DropRepair(_) => "Removing the unused repaired copy…",
        };
        let emulators = self.emulators();
        self.start(ctx, busy, move || {
            let mut changed = false;
            let text = match act {
                Act::BackUp(indexes) => back_up(&library, &indexes, &titles, &folders, &guard),
                Act::BackUpCard(path) => back_up_source(&library, &path, None, &folders, &guard)
                    .map(|_| "Backup saved and verified. The card was only read.".to_string())
                    .map_err(|error| format!("No backup was made: {error}")),
                Act::ExportOne(index) => export_one(&library, index, &folders, &guard),
                Act::ExportWhole(path) => {
                    preserve::export_copy(&path, &folders.exports, &library.save_folders, &guard)
                        .map(|copy| format!("Copied and verified: {}", copy.display()))
                        .map_err(|error| format!("Nothing was exported: {error}"))
                }
                Act::Restore(preview) => {
                    let repaired = preview.backup.repair.clone();
                    let repaired_copy = repaired.is_some().then(|| preview.backup.clone());
                    restore::restore_with(&preview, &folders.places(), &guard, &*emulators)
                        .map(|done| {
                            changed = true;
                            if let Some(repair) = &repaired {
                                return format!(
                                    "Repaired and verified: {} on {}. Games can find it again. \
                                     The card as it was is kept as a backup; Undo is under \
                                     “Card changes”.",
                                    repair.save_name,
                                    done.card.display()
                                );
                            }
                            let notice = done.notice.unwrap_or_default();
                            let kept = if done.previous.is_some() {
                                "The card as it was is kept as a backup; "
                            } else {
                                ""
                            };
                            format!(
                                "Restored and verified: {}. {kept}Undo is under “Card changes”. \
                                 {notice}",
                                done.card.display()
                            )
                        })
                        .map_err(|error| {
                            // A repair that did not happen leaves no copy among the backups.
                            if let Some(copy) = &repaired_copy {
                                let _ = card_backup::discard_unused_repair(
                                    copy,
                                    &folders.card_backups,
                                    &folders.journals,
                                );
                            }
                            format!("The restore did not finish: {error}")
                        })
                }
                Act::DropRepair(copy) => {
                    card_backup::discard_unused_repair(
                        &copy,
                        &folders.card_backups,
                        &folders.journals,
                    )
                    .map(|_| "Repair cancelled. Your card was not changed.".to_string())
                    .map_err(|error| format!("The unused repaired copy was not removed: {error}"))
                }
                Act::Undo(journal) => {
                    // What it undoes, for saying so; Undo reads the journal itself.
                    let recorded =
                        archivefs_core::memory_card_inventory::restore_guard::load_ps2_restore_journal(
                            &journal,
                        )
                        .ok();
                    restore::undo_with(&journal, &guard, &*emulators)
                        .map(|()| {
                            changed = true;
                            undone_text(recorded.as_ref())
                        })
                        .map_err(|error| format!("Undo did not finish: {error}"))
                }
                Act::Recovery(asked) => {
                    let done = recover(asked, &folders, &guard, &*emulators);
                    changed = done.is_ok();
                    done
                }
                Act::DeleteBackup(file) => delete_backup(&file, None, &folders),
                Act::DeleteProtected(file, understood) => {
                    delete_backup(&file, Some(&understood), &folders)
                }
            };
            Outcome::Done(Box::new(Done {
                text,
                kept: kept_in(&folders, &guard, &mut Vec::new()),
                changed,
            }))
        });
    }

    fn emulators(&self) -> Arc<dyn QuiescenceProvider + Send + Sync> {
        self.emulators
            .clone()
            .unwrap_or_else(|| Arc::new(ProcScanQuiescence::new()))
    }

    /// Looks at the backup and at the card it would replace; changes nothing.
    fn preview_restore(
        &mut self,
        ctx: &egui::Context,
        backup: &CardBackup,
        place: Option<PathBuf>,
    ) {
        let record = backup.record_file();
        let guard = self.guard.clone();
        self.restoring = None;
        self.start(ctx, "Looking at the backup and the card…", move || {
            preview_at(&record, place.as_deref(), &guard)
        });
    }

    /// Makes a repaired copy of the card for one save games cannot find, keeps
    /// it like a backup, and shows the restore of it; the card is only read.
    fn prepare_repair(&mut self, ctx: &egui::Context, card: PathBuf, save: String) {
        if self.job.is_some() {
            return;
        }
        let Some(folders) = self.folders.clone() else {
            return;
        };
        let guard = self.guard.clone();
        self.restoring = None;
        self.start(
            ctx,
            "Making a repaired copy of the card and checking it…",
            move || {
                if let Err(why) = guard.require_local(&card) {
                    return Outcome::Preview(Err(why));
                }
                match card_backup::repaired_backup(&card, &save, &folders.card_backups) {
                    Ok(repaired) => Outcome::Preview(
                        restore::preview(&repaired.record_file(), None, &guard)
                            .map(Box::new)
                            .map_err(|error| {
                                let _ = card_backup::discard_unused_repair(
                                    &repaired,
                                    &folders.card_backups,
                                    &folders.journals,
                                );
                                format!("The repaired copy cannot be put on the card now: {error}")
                            }),
                    ),
                    Err(error) => Outcome::Preview(Err(format!(
                        "The save was not repaired: {error}. Your card was not changed."
                    ))),
                }
            },
        );
    }

    /// The same, for a place the person chooses.
    fn preview_restore_to(&mut self, ctx: &egui::Context, backup: &CardBackup) {
        if self.job.is_some() {
            return;
        }
        let record = backup.record_file();
        let name = backup.source.file_name().unwrap_or_default();
        let name = name.to_string_lossy().into_owned();
        let guard = self.guard.clone();
        self.restoring = None;
        self.start(ctx, "Choosing a place…", move || {
            let place = rfd::FileDialog::new()
                .set_title("Choose where the memory card goes")
                .set_file_name(name)
                .save_file();
            match place {
                Some(place) => preview_at(&record, Some(&place), &guard),
                None => Outcome::Folder(None),
            }
        });
        if let Some(job) = &mut self.job {
            job.unhurried = true;
        }
    }

    fn check_card_backup(&mut self, ctx: &egui::Context, backup: &CardBackup) {
        let record = backup.record_file();
        let guard = self.guard.clone();
        self.start(ctx, "Checking the backup…", move || {
            let text = match preserve::check_card_backup(&record, &guard) {
                Ok(check) => check.detail,
                Err(error) => format!("Could not check this backup: {error}"),
            };
            Outcome::Checked(record, text)
        });
    }

    fn check_backup(&mut self, ctx: &egui::Context, backup: &SaveBackup) {
        let backup = backup.clone();
        let guard = self.guard.clone();
        self.start(ctx, "Checking the backup…", move || {
            let text = match preserve::check_backup(&backup, &guard) {
                Ok(check) => check.detail(),
                Err(error) => format!("Could not check this backup: {error}"),
            };
            Outcome::Checked(backup.location, text)
        });
    }

    /// Group key to the title shown.
    fn display_titles(&self) -> HashMap<String, String> {
        self.games
            .iter()
            .enumerate()
            .map(|(at, game)| (game.key(), self.title(at).to_string()))
            .collect()
    }

    /// The picture of a Dreamcast save that belongs to library game `id`, only
    /// where the saves are linked to that game (never a guess). `None` until
    /// the saves have been matched, or when the game has no card save yet.
    pub(super) fn picture_for_game(
        &self,
        id: i64,
    ) -> Option<(String, &archivefs_core::memory_card_manager::vmu::VmuIcon)> {
        let at = self.associations.iter().position(|association| {
            association.strength.is_link() && association.copies.iter().any(|copy| copy.id == id)
        })?;
        self.games.get(at)?.entries.iter().find_map(|&index| {
            let entry = self.library.entries.get(index)?;
            let EntryKind::CardSave { name, .. } = &entry.kind else {
                return None;
            };
            let icon = self
                .library
                .icons
                .get(&(entry.source.clone(), name.clone()))?;
            Some((format!("{}:{name}", entry.source.display()), icon))
        })
    }

    /// The library's title where the game is linked, else the saves' own.
    fn title(&self, at: usize) -> &str {
        let game = &self.games[at];
        self.associations
            .get(at)
            .filter(|association| association.strength.is_link())
            .and_then(|association| association.copies.first())
            .and_then(|copy| self.library_game(copy.id))
            .map_or(game.title.as_str(), |game| game.title.as_str())
    }

    fn library_game(&self, id: i64) -> Option<&LibraryGame> {
        self.library_games.iter().find(|game| game.id == id)
    }

    fn strength(&self, at: usize) -> Strength {
        self.associations
            .get(at)
            .map_or(Strength::NotInLibrary, |association| association.strength)
    }

    fn visible(&self) -> Vec<usize> {
        let needle = self.search.trim().to_lowercase();
        (0..self.games.len())
            .filter(|at| {
                let game = &self.games[*at];
                let platform = match self.platform {
                    PlatformFilter::All => true,
                    PlatformFilter::Ps1 => game.platform == CardPlatform::PlayStation,
                    PlatformFilter::Ps2 => game.platform == CardPlatform::PlayStation2,
                    PlatformFilter::Dreamcast => game.platform == CardPlatform::Dreamcast,
                };
                let linked = self.strength(*at).is_link();
                let link = match self.link {
                    LinkFilter::All => true,
                    LinkFilter::Linked => linked,
                    LinkFilter::Unlinked => !linked,
                };
                let found = needle.is_empty()
                    || self.title(*at).to_lowercase().contains(&needle)
                    || game.title.to_lowercase().contains(&needle)
                    || game
                        .product_code
                        .as_deref()
                        .is_some_and(|code| code.to_lowercase().contains(&needle));
                platform && link && found
            })
            .collect()
    }
}

fn preview_at(record: &Path, place: Option<&Path>, guard: &Guard) -> Outcome {
    Outcome::Preview(
        restore::preview(record, place, guard)
            .map(Box::new)
            .map_err(|error| {
                format!(
                    "This backup cannot be restored there now: {error}. “Restore to…” puts it \
                     somewhere else."
                )
            }),
    )
}

/// What EmuWiz keeps, where that is on local storage. A folder not made yet
/// there is simply empty: it must not hide what the other folders hold. A
/// change that was interrupted is judged first; that never writes a card.
fn kept_in(folders: &Folders, guard: &Guard, skipped: &mut Vec<saves::SkippedFolder>) -> Kept {
    let mut local = |folder: &Path| {
        let place = guard.place(folder);
        let local = place.storage == Storage::Local;
        if !local && (!place.absent || place.through_link) {
            skipped.push(saves::SkippedFolder {
                path: folder.to_path_buf(),
                what: "EmuWiz backups".into(),
                storage: place.storage,
                because: place.because(),
            });
        }
        local || (place.absent && !place.through_link)
    };
    let card_backups = if local(&folders.card_backups) {
        card_backup::list_backups(&folders.card_backups)
    } else {
        Vec::new()
    };
    let backups = if local(&folders.backups) {
        preserve::list_backups(&folders.backups)
    } else {
        Vec::new()
    };
    let changes = if local(&folders.journals) {
        let places = folders.places();
        for change in restore::changes(&places).records {
            if change.needs_recovery {
                // What cannot be judged stays listed as it is.
                let _ = restore::recover(&change.path, guard);
            }
        }
        restore::changes(&places)
    } else {
        Ps2RestoreDiscovery::default()
    };
    let recoveries = if local(&folders.recoveries) {
        // A session that was keeping progress and never reached its close:
        // its saves join those waiting. No card is written.
        if let Some(sessions) = &folders.finder_sessions
            && local(&folders.card_backups)
        {
            for said in archivefs_core::cheat_finder::pine::player::offer_leftover_progress(
                sessions,
                &folders.places(),
                &folders.recoveries,
            ) {
                log::info!("save manager: {said}");
            }
        }
        keep::waiting_recoveries(&folders.recoveries)
            .into_iter()
            .map(|listed| RecoveryRow {
                losses: match &listed.state {
                    Ok(_) => keep::whole_card_losses(&listed.record),
                    Err(why) => Err(why.clone()),
                },
                discard_removes: keep::discard_removes(
                    &listed.record,
                    &folders.places(),
                    &folders.recoveries,
                ),
                listed,
            })
            .collect()
    } else {
        Vec::new()
    };
    // Session cards kept because they could not be read in full: read-only,
    // so listed whether or not EmuWiz's own folders exist yet.
    let preserved_cards = match &folders.finder_sessions {
        Some(sessions) if local(sessions) => {
            archivefs_core::cheat_finder::pine::player::preserved_session_cards(sessions)
        }
        _ => Vec::new(),
    };
    let (holds, undo_ok, kept_saves) = if local(&folders.card_backups) && local(&folders.recoveries)
    {
        let places = folders.places();
        let holds = retention::survey(&places, &keep::all_holds(&folders.recoveries))
            .into_iter()
            .map(|used| (used.backup.backup_file, used.holds))
            .collect();
        let undo_ok = changes
            .records
            .iter()
            .filter(|change| change.undo_available && retention::undo_can_succeed(&change.path))
            .map(|change| change.path.clone())
            .collect();
        let kept_saves = keep::kept_history(&folders.recoveries)
            .into_iter()
            .map(|(record, status)| KeptRow { record, status })
            .collect();
        (holds, undo_ok, kept_saves)
    } else {
        Default::default()
    };
    Kept {
        card_backups,
        backups,
        changes,
        recoveries,
        preserved_cards,
        holds,
        undo_ok,
        kept_saves,
    }
}

/// Carries out a decision about waiting Cheat Finder saves through the
/// core's keep-saves functions.
fn recover(
    asked: RecoveryAction,
    folders: &Folders,
    guard: &Guard,
    emulators: &dyn QuiescenceProvider,
) -> Result<String, String> {
    let now = archivefs_core::memory_card_inventory::restore_guard::unix_now();
    let space = FilesystemSpace;
    let keep_automatic = keep::keep_setting();
    let keeping = |work: &Path| keep::Keeping {
        serial: String::new(),
        work: work.to_path_buf(),
        card_backups: folders.card_backups.clone(),
        journals: folders.journals.clone(),
        records: folders.recoveries.clone(),
        guard,
        quiescence: emulators,
        space: &space,
        keep_automatic,
        unix_seconds: now,
    };
    let kept_text = |kept: &keep::Kept| {
        format!(
            "Kept {} on {}. The card as it was is kept as a backup; each kept save can be undone \
             on its own under “Cheat Finder saves”. {}",
            kept.saves.join(", "),
            kept.card.display(),
            kept.note.clone().unwrap_or_default()
        )
    };
    match asked {
        RecoveryAction::Keep {
            record,
            names,
            session_copy,
        } => keep::with_work_folder(&folders.recoveries, now, |work| {
            keep::recover_saves(&record, &names, &session_copy, &keeping(work))
        })
        .map(|kept| kept_text(&kept))
        .map_err(|why| format!("Nothing was kept: {why}")),
        RecoveryAction::Discard(record) => keep::discard(&record, &keeping(&folders.recoveries))
            .map_err(|why| format!("The recovery was not closed: {why}")),
        RecoveryAction::UndoSaves {
            record,
            names,
            even_if_changed,
        } => keep::with_work_folder(&folders.recoveries, now, |work| {
            keep::undo_saves(&record, &names, &even_if_changed, &keeping(work))
        })
        .map(|kept| {
            format!(
                "Undone: {} on {}. Every other save on the card is as it was; the card before the \
                 Undo is kept as a backup.",
                kept.saves.join(", "),
                kept.card.display()
            )
        })
        .map_err(|why| format!("Nothing was undone: {why}")),
        RecoveryAction::WholeCard { record, losses } => {
            keep::with_work_folder(&folders.recoveries, now, |work| {
                keep::replace_whole_card(&record, &losses, &keeping(work))
            })
            .map(|kept| format!("The whole card was replaced. {}", kept_text(&kept)))
            .map_err(|why| format!("The card was not replaced: {why}"))
        }
    }
}

/// Deletes one card backup the person chose, if nothing holds it now (looked
/// at again here, not taken from the page).
fn delete_backup(
    file: &Path,
    understood: Option<&[retention::Hold]>,
    folders: &Folders,
) -> Result<String, String> {
    let uses = retention::survey(&folders.places(), &keep::all_holds(&folders.recoveries));
    let used = uses
        .iter()
        .find(|u| u.backup.backup_file == file)
        .ok_or_else(|| {
            format!(
                "{} is no longer listed; nothing was deleted",
                file.display()
            )
        })?;
    match understood {
        None => retention::delete(&folders.card_backups, used),
        Some(holds) => retention::delete_protected(&folders.card_backups, used, holds),
    }
    .map(|bytes| {
        format!(
            "Deleted {} ({:.1} MB freed).",
            file.display(),
            bytes as f64 / 1_048_576.0
        )
    })
    .map_err(|why| format!("Nothing was deleted: {why}"))
}

/// What an Undo did, as the question promised it: a card that was put where
/// there was none is taken away again and its folder stays.
fn undone_text(
    recorded: Option<&archivefs_core::memory_card_inventory::restore_guard::Ps2RestoreJournal>,
) -> String {
    match recorded {
        Some(recorded) if recorded.created => format!(
            "Undone: the card at {} was taken away again; its folder stays.",
            recorded.card_path.display()
        ),
        Some(recorded) => format!(
            "Undone: {} is as it was before the restore.",
            recorded.card_path.display()
        ),
        None => "Undone: the card is as it was before the restore.".into(),
    }
}

/// `/path/to/file (Local)`.
fn located(path: &Path, storage: Storage) -> String {
    format!("{} ({})", path.display(), storage.label())
}

fn state_emulator(entry: &SaveEntry) -> Option<StateEmulator> {
    [StateEmulator::DuckStation, StateEmulator::Pcsx2]
        .into_iter()
        .find(|emulator| emulator.label() == entry.emulator)
}

/// Backs up one card or state, with whichever mechanism its kind has.
fn back_up_source(
    library: &SaveLibrary,
    source: &Path,
    title: Option<String>,
    folders: &Folders,
    guard: &Guard,
) -> Result<PathBuf, String> {
    guard.require_local(source)?;
    let state = library
        .entries
        .iter()
        .find(|entry| entry.is_state() && entry.source == source);
    let folder_card = source.is_dir();
    if state.is_none() && !folder_card {
        return preserve::back_up_card(source, &folders.card_backups, &library.save_folders, guard)
            .map(|backup| backup.backup_file)
            .map_err(|error| error.to_string());
    }
    let describe = match state {
        Some(state) => Describe {
            what: "Save state".into(),
            emulator: state.emulator.clone(),
            product_code: state.product_code.clone(),
            title,
        },
        None => Describe {
            what: "PS2 folder card".into(),
            emulator: "PCSX2".into(),
            ..Describe::default()
        },
    };
    preserve::back_up(
        source,
        &describe,
        &folders.backups,
        &library.save_folders,
        guard,
    )
    .map(|backup| backup.location)
    .map_err(|error| error.to_string())
}

/// Backs up everything the given saves live in: each card once, each state.
fn back_up(
    library: &SaveLibrary,
    indexes: &[usize],
    titles: &HashMap<String, String>,
    folders: &Folders,
    guard: &Guard,
) -> Result<String, String> {
    let mut sources: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    for index in indexes {
        let Some(entry) = library.entries.get(*index) else {
            continue;
        };
        let title = entry.product_code.as_deref().and_then(|code| {
            titles
                .get(&format!(
                    "{}:{}",
                    entry.platform.label(),
                    saves::plain_code(code)
                ))
                .cloned()
        });
        sources.insert(entry.source.clone(), title);
    }
    let mut made = 0;
    let mut failed = Vec::new();
    for (source, title) in &sources {
        match back_up_source(library, source, title.clone(), folders, guard) {
            Ok(_) => made += 1,
            Err(error) => failed.push(format!(
                "{}: {error}",
                source
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )),
        }
    }
    if failed.is_empty() {
        Ok(format!(
            "{made} verified backup(s) saved. A memory card is backed up whole. The originals \
             were only read."
        ))
    } else {
        Err(format!(
            "{made} backup(s) saved and verified; {} not made. {}",
            failed.len(),
            failed.join("  ")
        ))
    }
}

fn export_one(
    library: &SaveLibrary,
    index: usize,
    folders: &Folders,
    guard: &Guard,
) -> Result<String, String> {
    let entry = library
        .entries
        .get(index)
        .ok_or("that save is no longer listed")?;
    let exported = match &entry.kind {
        EntryKind::CardSave {
            name,
            export_format: Some(format),
            ..
        } => preserve::export_card_save(
            &entry.source,
            name,
            format,
            &folders.exports,
            &library.save_folders,
            guard,
        ),
        EntryKind::CardSave { .. } => {
            return Err("This save cannot be exported on its own; export the whole card.".into());
        }
        EntryKind::State { .. } => preserve::export_copy(
            &entry.source,
            &folders.exports,
            &library.save_folders,
            guard,
        ),
    };
    exported
        .map(|path| format!("Exported and verified: {}", path.display()))
        .map_err(|error| format!("Nothing was exported: {error}"))
}

/// The library's PS1 and PS2 games, as the association needs them.
fn library_games(games: &[super::library::Game]) -> Vec<LibraryGame> {
    use archivefs_core::game_identity::IdentityKind;
    use archivefs_core::game_identity_view::GameIdentityView;
    games
        .iter()
        .filter_map(|game| {
            let platform = match archivefs_core::canonical_platform_for_alias(&game.platform)
                .unwrap_or(&game.platform)
            {
                "PSX" => CardPlatform::PlayStation,
                "PS2" => CardPlatform::PlayStation2,
                _ => return None,
            };
            // The shared identity view: a report an unfinished scan left
            // behind is history, and two different verified serials are a
            // conflict, so neither is offered.
            let verified_codes = GameIdentityView::build(
                game.archive.identity_report.as_ref(),
                !game.inspection_incomplete,
                &[],
                &[],
            )
            .verified_values(&[IdentityKind::Ps1Serial, IdentityKind::Ps2Serial]);
            Some(LibraryGame {
                id: game.archive.id,
                title: game.title.clone(),
                path: game.archive.absolute_path.clone(),
                platform,
                verified_codes,
            })
        })
        .collect()
}

/// The saves, read through `gate`: where to look is found inside it too
/// (review L2: a launcher in ~/.local/bin linked onto a local disk that
/// hangs must not hold the page before the gate exists).
fn search_through_gate(
    gate: &std::sync::Arc<archivefs_core::bounded_paths::PathGate>,
    roots: impl FnOnce() -> SearchRoots,
) -> saves::SaveLibrary {
    archivefs_core::bounded_paths::with_gate(gate, || {
        let roots = roots();
        // One read-only search: the mount table is not read again for
        // every file (review).
        archivefs_core::save_library::storage::for_one_search(|| saves::load(&roots))
    })
}

#[cfg(test)]
#[path = "save_manager_tests.rs"]
mod tests;

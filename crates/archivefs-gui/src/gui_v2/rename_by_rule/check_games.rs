//! "Check these games": the games the catalogue rename cannot name yet (never
//! checked, or their saved check is out of date) are checked against their
//! catalogue right from the Rename page, only those games, on a worker. The
//! same engine as Identify Games does the work (first-time matching and the
//! re-check of out-of-date results; a match is only ever a hash match), and
//! when it finishes the rename preview is rebuilt with the selection intact.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::bulk_verify::GameVerdict;
use archivefs_core::dat::rom_organisation::name_sources::{RuleRow, waits_for_a_check};
use eframe::egui;

use super::RuleState;
use crate::ui::page_kit;

/// What a finished check found, in counts and plain reasons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub asked: usize,
    pub verified: usize,
    /// Of the verified games, those whose saved check was current: not read.
    pub already_current: usize,
    /// Of those, the discs whose content matches exactly and only the cue
    /// sheet differs.
    pub cue_sheet_differs: usize,
    pub not_in_catalogue: usize,
    /// Of those, the games an installed list that is not in use may name.
    pub in_unused_catalogue: usize,
    pub need_choice: usize,
    /// Read and compared, but the installed lists of their system do not
    /// list this kind of file (a disc image a cartridge-style list lacks).
    pub kind_not_listed: usize,
    /// Plain reasons a game could not be checked, with how many.
    pub waiting: Vec<(String, usize)>,
    pub stopped: bool,
    /// What the check found for each game that is still not named, so its row
    /// can say plainly which case it is.
    pub per_game: Vec<(PathBuf, GameOutcome)>,
}

/// Why a game is still without a catalogue name after a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GameOutcome {
    /// Checked against its catalogue: no entry matches the file.
    NotInCatalogue,
    /// The file fits more than one catalogue entry; EmuWiz never guesses.
    FitsSeveral,
    /// No list in use names it, but installed lists that only a person
    /// chooses have an entry with its title (cover discs, multimedia...).
    InUnusedCatalogue(Vec<String>),
    /// Read and compared with the installed lists of its system, which do
    /// not list this kind of file, or list only part of it.
    KindNotListed,
    /// Read and compared with the installed lists of its system, which can
    /// neither name it nor rule it out: no entry is a definitive match.
    NotProvenByLists,
    /// Could not be checked, in plain words (a catalogue is missing, the
    /// drive is away, ...).
    Waiting(String),
    /// No installed catalogue can check this game's system yet.
    NeedsCatalogue(String),
    /// An earlier check is out of date and could not be refreshed now.
    Outdated(String),
}

impl GameOutcome {
    /// The row's sentence for a game of `system`. A game not found in the
    /// lists of the system it was checked against is not proven absent: the
    /// game may belong to another system, so the words never say "any".
    pub fn row_text_for(&self, system: Option<&str>) -> String {
        match self {
            Self::NotInCatalogue => match system {
                Some(system) => format!(
                    "Checked: not found in the {system} lists, so it is not renamed"
                ),
                None => "Checked: not found in the lists for its system, so it is not renamed"
                    .into(),
            },
            Self::InUnusedCatalogue(lists) => format!(
                "Not named: the lists EmuWiz uses for this system do not have it. {} an installed list you have not chosen, so it may be named once you choose it in DAT Catalogues",
                match lists.as_slice() {
                    [one] => format!("\u{201c}{one}\u{201d} is"),
                    _ => format!("{} installed lists you have not chosen are", lists.len()),
                }
            ),
            Self::FitsSeveral => {
                "Checked: the file fits more than one catalogue entry, so it is not renamed".into()
            }
            Self::KindNotListed => "Checked: the lists you have for its system do not list this kind of file, or match it only in part, so it is not renamed".into(),
            Self::NotProvenByLists => "Checked: the lists you have for its system do not list it with certainty, so it is not renamed".into(),
            Self::Waiting(why) => format!("Could not be checked: {why}"),
            Self::NeedsCatalogue(why) => format!("Needs a catalogue: {why}"),
            Self::Outdated(why) => format!("Check out of date: {why}. Check again"),
        }
    }
}

impl Summary {
    /// One plain sentence for the page.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        // Everything asked was checked before: nothing was read, and the line
        // says so instead of inviting another press.
        if self.asked > 0 && self.already_current == self.asked && self.verified == self.asked {
            let head = if self.stopped { "Stopped. " } else { "" };
            return if self.asked == 1 {
                format!("{head}This game is already checked; nothing to read.")
            } else {
                format!(
                    "{head}All {} are already checked; nothing to read.",
                    self.asked
                )
            };
        }
        if self.verified > 0 {
            let new = self.verified.saturating_sub(self.already_current);
            if new > 0 {
                parts.push(format!("{} checked and named", games(new)));
            }
            if self.already_current > 0 {
                parts.push(format!(
                    "{} already checked and not read again",
                    games(self.already_current)
                ));
            }
        }
        if self.cue_sheet_differs > 0 {
            parts.push(format!(
                "{} of them: {} (the cue sheet is left as it is)",
                self.cue_sheet_differs,
                archivefs_core::dat::library_identity_summary::CUE_SHEET_DIFFERS_WORDS
                    .to_lowercase()
            ));
        }
        if self.not_in_catalogue > 0 {
            parts.push(format!(
                "{} not found in the catalogue",
                games(self.not_in_catalogue)
            ));
        }
        if self.in_unused_catalogue > 0 {
            parts.push(format!(
                "{} may be named by an installed list you have not chosen (DAT Catalogues)",
                games(self.in_unused_catalogue)
            ));
        }
        if self.kind_not_listed > 0 {
            parts.push(format!(
                "{} not listed with certainty by the lists you have for {}",
                games(self.kind_not_listed),
                if self.kind_not_listed == 1 {
                    "its system"
                } else {
                    "their system"
                }
            ));
        }
        if self.need_choice > 0 {
            parts.push(format!(
                "{} fit more than one catalogue entry",
                games(self.need_choice)
            ));
        }
        for (why, n) in &self.waiting {
            parts.push(format!("{} could not be checked: {why}", games(*n)));
        }
        let head = if self.stopped { "Stopped. " } else { "" };
        if parts.is_empty() {
            format!("{head}Nothing new was found for these games.")
        } else {
            format!("{head}{}.", parts.join("; "))
        }
    }
}

fn games(n: usize) -> String {
    if n == 1 {
        "1 game".into()
    } else {
        format!("{n} games")
    }
}

#[derive(Default)]
pub(super) struct CheckGames {
    running: Option<Running>,
    /// What the last check found, with the selection it was made for. Read it
    /// only through [`Self::summary_for`]: a result made for one selection
    /// (a system, a set of games) is never shown for another.
    summary: Option<(ScopeKey, Summary)>,
    /// What every check on this page found for each game that is still not
    /// named, so a later check of other games does not lose it.
    outcomes: std::collections::HashMap<PathBuf, GameOutcome>,
    /// Bumped whenever an outcome changes: a check done again can end with as
    /// many outcomes as before, and other ones.
    revision: u64,
    /// The start's count has not yet carried the saved checks over to the
    /// installed lists: games may look unchecked only because their results
    /// still wait under an older list id. Nothing is offered meanwhile.
    carrying_over: bool,
    /// Results just moved to other list ids and the rows have not followed yet.
    settling: bool,
}

/// See [`CheckGames::memo_key`].
pub(super) type MemoKey = (usize, u64, bool, bool, bool);

/// The selection a check was made for: the games on the page, as a set.
pub(super) type ScopeKey = u64;

/// The key of the selection `rows` are: the same games give the same key, any
/// other selection a different one.
pub(super) fn scope_key(rows: &[RuleRow]) -> ScopeKey {
    key_of(rows.iter().map(|row| &row.source).collect())
}

fn key_of(mut sources: Vec<&PathBuf>) -> ScopeKey {
    use std::hash::{Hash, Hasher};
    sources.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    sources.hash(&mut hasher);
    hasher.finish()
}

struct Running {
    scope: ScopeKey,
    asked: Vec<PathBuf>,
    receiver: Receiver<Result<Summary, String>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    total: usize,
    told: Arc<Told>,
    /// How many of [`Told::sets_saved`] the page has acted on.
    seen: usize,
}

/// What a running check tells the page besides its count.
#[derive(Default)]
pub(super) struct Told {
    /// Sets of games whose results are saved: their names can be shown now.
    pub sets_saved: AtomicUsize,
    /// The last game is read and saved; the run is putting discs in order.
    pub finishing: AtomicBool,
    /// The system whose games are being read now.
    system: std::sync::Mutex<Option<String>>,
    /// Games read in the running set, whose results are saved together once all
    /// are read, and how many that set has.
    reading: AtomicUsize,
    set_games: AtomicUsize,
    /// Where the running set ends, and all games of the run.
    set_end: AtomicUsize,
    planned: AtomicUsize,
}

impl Told {
    pub fn note(&self, event: &archivefs_core::dat::reaudit::ReauditProgress) {
        use archivefs_core::dat::reaudit::ReauditProgress as P;
        use archivefs_core::dat::sources::audit_run::DatAuditProgress as A;
        match event {
            // Every list goes through the set's games once more: never back.
            P::Audit(A::Hashing { index, .. }) => {
                self.reading.fetch_max(*index, Ordering::Relaxed);
            }
            P::SetStarted {
                games,
                done,
                planned,
                platform,
                ..
            } => {
                if let Ok(mut system) = self.system.lock() {
                    *system = Some(platform.clone());
                }
                self.reading.store(0, Ordering::Relaxed);
                self.set_games.store(*games, Ordering::Relaxed);
                self.set_end.store(done + games, Ordering::Relaxed);
                self.planned.store(*planned, Ordering::Relaxed);
                self.finishing.store(false, Ordering::Relaxed);
            }
            P::SetSaved { .. } => {
                self.set_games.store(0, Ordering::Relaxed);
                self.sets_saved.fetch_add(1, Ordering::Relaxed);
                let all =
                    self.set_end.load(Ordering::Relaxed) >= self.planned.load(Ordering::Relaxed);
                self.finishing.store(all, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl CheckGames {
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    pub fn progress(&self) -> Option<(usize, usize)> {
        self.running
            .as_ref()
            .map(|r| (r.done.load(Ordering::Relaxed), r.total))
    }

    /// What the running check is doing, always naming the system it reads: the
    /// page may show another one.
    pub fn running_line(&self) -> Option<String> {
        let running = self.running.as_ref()?;
        let total = running.total;
        let games = if total == 1 { "game" } else { "games" };
        let system = running.told.system.lock().ok().and_then(|s| s.clone());
        let system = system.map(|s| archivefs_core::platform::display_name_for(&s).to_owned());
        let stopping = running.cancel.load(Ordering::Relaxed);
        Some(match system {
            Some(system) if stopping => {
                format!("Stopping the check of {system}: saving the games already read\u{2026}")
            }
            None if stopping => "Stopping the check\u{2026}".to_owned(),
            None => format!("Getting ready to check {total} {games}\u{2026}"),
            Some(system) => {
                let done = running.done.load(Ordering::Relaxed);
                let set = running.told.set_games.load(Ordering::Relaxed);
                let reading = running
                    .told
                    .reading
                    .load(Ordering::Relaxed)
                    .clamp(1, set.max(1));
                let now = match set {
                    0 => "\u{2026}".to_owned(),
                    1 => ", reading the next game\u{2026}".to_owned(),
                    _ => format!(", reading game {reading} of the next {set}\u{2026}"),
                };
                format!("Checking {system}: {done} of {total} {games} checked and saved{now}")
            }
        })
    }

    /// Whether the running check saved more results since this was last asked.
    pub fn take_saved(&mut self) -> bool {
        self.running.as_mut().is_some_and(|running| {
            let now = running.told.sets_saved.load(Ordering::Relaxed);
            std::mem::replace(&mut running.seen, now) != now
        })
    }

    /// Every game is read and saved, and the run is not over yet.
    pub fn finishing(&self) -> bool {
        let running = self.running.as_ref();
        running.is_some_and(|running| running.told.finishing.load(Ordering::Relaxed))
    }

    /// A check that runs until its sender is dropped.
    #[cfg(test)]
    pub fn start_held(
        &mut self,
        paths: Vec<PathBuf>,
        scope: ScopeKey,
    ) -> (std::sync::mpsc::Sender<Result<Summary, String>>, Arc<Told>) {
        let (sender, receiver) = channel();
        let told = Arc::new(Told::default());
        self.running = Some(Running {
            scope,
            total: paths.len(),
            asked: paths,
            receiver,
            cancel: Default::default(),
            done: Default::default(),
            told: told.clone(),
            seen: 0,
        });
        (sender, told)
    }

    /// What the page's whole-list answers read of the checks, as a number
    /// that changes when it does.
    pub fn memo_key(&self) -> MemoKey {
        (
            self.outcomes.len(),
            self.revision,
            self.carrying_over,
            self.settling,
            self.running.is_some(),
        )
    }

    /// What the last check found for this game, if it was checked.
    pub fn outcome_of(&self, path: &Path) -> Option<&GameOutcome> {
        self.outcomes.get(path)
    }

    /// The window says whether the start still carries earlier checks over.
    pub fn set_carrying_over(&mut self, carrying: bool) -> bool {
        std::mem::replace(&mut self.carrying_over, carrying) != carrying
    }

    pub fn set_settling(&mut self, settling: bool) {
        self.settling = settling;
    }

    pub fn settling(&self) -> bool {
        self.settling
    }

    pub fn carrying_over(&self) -> bool {
        self.carrying_over || self.settling
    }

    /// The last check read this game and found a firm answer (no entry
    /// matches, or several do). Checking it again would say the same until a
    /// catalogue changes, so it is not offered again; games that could not be
    /// checked (a drive away, no catalogue yet) still are.
    pub fn is_settled(&self, path: &Path) -> bool {
        matches!(
            self.outcome_of(path),
            Some(
                GameOutcome::NotInCatalogue
                    | GameOutcome::KindNotListed
                    | GameOutcome::NotProvenByLists
                    | GameOutcome::FitsSeveral
                    | GameOutcome::InUnusedCatalogue(_)
            )
        )
    }

    /// What the last check found, only when it was made for the selection
    /// `now` is.
    pub fn summary_for(&self, now: ScopeKey) -> Option<&Summary> {
        self.summary
            .as_ref()
            .filter(|(made_for, _)| *made_for == now)
            .map(|(_, summary)| summary)
    }

    /// What a check, now or earlier, found for one game.
    pub fn set_outcome(&mut self, path: PathBuf, outcome: GameOutcome) {
        self.outcomes.insert(path, outcome);
        self.revision += 1;
    }

    /// Forgets what the last check found for these games: their list has
    /// changed, so it no longer holds and they may be checked again.
    pub fn forget(&mut self, paths: &[PathBuf]) {
        let before = self.outcomes.len();
        for path in paths {
            self.outcomes.remove(path);
        }
        if self.outcomes.len() != before {
            self.revision += 1;
        }
    }

    pub fn cancel(&self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts the check for exactly `paths` on a worker, and says whether it
    /// did, so a press never ends in silence.
    pub fn start(&mut self, database: PathBuf, paths: Vec<PathBuf>, scope: ScopeKey) -> Started {
        self.start_as(database, paths, scope, false)
    }

    /// [`Self::start`], but every one of these files is read, also where a
    /// saved check still holds ([`READ_AGAIN`]).
    pub fn start_reading_again(
        &mut self,
        database: PathBuf,
        paths: Vec<PathBuf>,
        scope: ScopeKey,
    ) -> Started {
        self.start_as(database, paths, scope, true)
    }

    fn start_as(
        &mut self,
        database: PathBuf,
        paths: Vec<PathBuf>,
        scope: ScopeKey,
        read_again: bool,
    ) -> Started {
        if let Some(line) = self.running_line() {
            return Started::AlreadyRunning(line);
        }
        if paths.is_empty() {
            return Started::NothingToCheck;
        }
        self.summary = None;
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicUsize::new(0));
        let total = paths.len();
        let (c, d) = (cancel.clone(), done.clone());
        let told = Arc::new(Told::default());
        let theirs = told.clone();
        let asked = paths.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(check_now(&database, &paths, &c, &d, &theirs, read_again));
        });
        self.running = Some(Running {
            scope,
            asked,
            receiver,
            cancel,
            done,
            total,
            told,
            seen: 0,
        });
        Started::Yes
    }

    /// The games that were checked, once, when the worker has finished.
    pub fn poll(&mut self) -> Option<Result<Vec<PathBuf>, String>> {
        let running = self.running.as_ref()?;
        let result = match running.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("The check stopped unexpectedly. Nothing new was confirmed.".into())
            }
        };
        let (scope, asked) = self
            .running
            .take()
            .map(|running| (running.scope, running.asked))
            .unzip();
        if let Ok(summary) = &result {
            for path in asked.iter().flatten() {
                self.outcomes.remove(path);
            }
            for (path, outcome) in &summary.per_game {
                self.outcomes.insert(path.clone(), outcome.clone());
            }
            self.revision += 1;
            self.summary = scope.map(|scope| (scope, summary.clone()));
        }
        Some(result.map(|_| asked.unwrap_or_default()))
    }
}

/// The games on the page that only a check can name: the catalogue source
/// found no current check for them, and they are still part of the rename.
pub(super) fn unchecked_paths(
    rows: &[RuleRow],
    excluded: &std::collections::HashSet<PathBuf>,
    checks: &CheckGames,
) -> Vec<PathBuf> {
    // Not before the start has carried the earlier checks over: a check now
    // could only repeat work that is saved.
    if checks.carrying_over || checks.settling {
        return Vec::new();
    }
    unchecked_paths_whenever(rows, excluded, checks)
}

/// [`unchecked_paths`] whether or not the earlier checks are still being
/// carried over: what would be offered afterwards.
pub(super) fn unchecked_paths_whenever(
    rows: &[RuleRow],
    excluded: &std::collections::HashSet<PathBuf>,
    checks: &CheckGames,
) -> Vec<PathBuf> {
    rows.iter()
        .filter(|row| {
            !excluded.contains(&row.source)
                && !checks.is_settled(&row.source)
                && row
                    .preview
                    .as_ref()
                    .err()
                    .is_some_and(|why| waits_for_a_check(why))
        })
        .map(|row| row.source.clone())
        .collect()
}

/// What a check's verdict means for one game's row; `None` when it was
/// verified. A disc the installed lists were compared with but do not list in
/// its form was checked: it is not "waiting" for a check that cannot help.
pub(super) fn outcome_for(verdict: Option<&GameVerdict>) -> Option<GameOutcome> {
    use archivefs_core::dat::library_verification::{
        NO_DEFINITIVE_RESULT, NOT_IN_CATALOGUE_FORMATS,
    };
    Some(match verdict {
        None => GameOutcome::Waiting("it is not in the library".into()),
        Some(GameVerdict::Verified { .. }) => return None,
        Some(GameVerdict::NoMatchInInstalled) => GameOutcome::NotInCatalogue,
        Some(GameVerdict::InUnusedCatalogue { catalogues }) => {
            GameOutcome::InUnusedCatalogue(catalogues.clone())
        }
        Some(GameVerdict::NeedsChoice) => GameOutcome::FitsSeveral,
        Some(GameVerdict::NeedsCatalogue { reason }) => GameOutcome::NeedsCatalogue(reason.clone()),
        Some(GameVerdict::Outdated { reason }) => GameOutcome::Outdated(reason.clone()),
        Some(GameVerdict::NotChecked { reason }) if reason == NOT_IN_CATALOGUE_FORMATS => {
            GameOutcome::KindNotListed
        }
        Some(GameVerdict::NotChecked { reason }) if reason == NO_DEFINITIVE_RESULT => {
            GameOutcome::NotProvenByLists
        }
        Some(GameVerdict::NotChecked { reason }) => GameOutcome::Waiting(reason.clone()),
    })
}

/// What a game says when its results were read but the library stayed busy:
/// it is not a fault of the game and nothing was saved for it.
pub(super) const NOT_SAVED_BUSY: &str =
    "its result was read but not saved, because your library was busy: press Check again";

fn note_waiting(summary: &mut Summary, why: String) {
    let why = if archivefs_core::says_library_is_busy(&why) || why.starts_with("Not saved:") {
        NOT_SAVED_BUSY.to_string()
    } else {
        why
    };
    match summary.waiting.iter_mut().find(|(w, _)| *w == why) {
        Some((_, n)) => *n += 1,
        None => summary.waiting.push((why, 1)),
    }
}

/// The worker: one bulk verification of exactly these games through the
/// engine Identify Games uses. Each game is read against every usable
/// installed catalogue together, games with current results are not read
/// again, and only exact content matches are saved. It stops between sets
/// when cancelled.
fn check_now(
    database: &Path,
    paths: &[PathBuf],
    cancel: &AtomicBool,
    done: &AtomicUsize,
    told: &Told,
    read_again: bool,
) -> Result<Summary, String> {
    let inputs = crate::gui_v2::game_dat_check::load_inputs()?;
    let trusted = inputs.trusted.clone();
    let ids: Vec<(PathBuf, Option<i64>)> = {
        let db = archivefs_core::Database::open_read_only(database)
            .map_err(|error| error.to_string())?;
        paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    db.find_archive_id_by_absolute_path(path).ok().flatten(),
                )
            })
            .collect()
    };
    let mut summary = Summary {
        asked: paths.len(),
        ..Default::default()
    };
    let wanted: std::collections::BTreeSet<i64> = ids.iter().filter_map(|(_, id)| *id).collect();
    let limit = wanted.len();
    let progress = |event: archivefs_core::dat::reaudit::ReauditProgress| {
        advance_done(&event, done, limit);
        told.note(&event);
    };
    use archivefs_core::dat::bulk_verify::{read_games_again, verify_games};
    let check = if read_again {
        read_games_again
    } else {
        verify_games
    };
    let result = check(
        database,
        &wanted,
        inputs.inventory.inputs(),
        &trusted,
        cancel,
        &progress,
    )?;
    summary.stopped = result.stopped;
    summary.already_current = result.already_current;
    summary.cue_sheet_differs = ids
        .iter()
        .filter_map(|(_, id)| *id)
        .filter(|id| result.cue_sheet_differs.contains(id))
        .count();
    for (path, id) in &ids {
        let outcome = outcome_for(id.and_then(|id| result.games.get(&id)));
        match &outcome {
            None => summary.verified += 1,
            Some(GameOutcome::NotInCatalogue) => summary.not_in_catalogue += 1,
            Some(GameOutcome::KindNotListed | GameOutcome::NotProvenByLists) => {
                summary.kind_not_listed += 1
            }
            Some(GameOutcome::InUnusedCatalogue(_)) => summary.in_unused_catalogue += 1,
            Some(GameOutcome::FitsSeveral) => summary.need_choice += 1,
            Some(_) => {}
        }
        if let Some(outcome) = outcome {
            if let GameOutcome::Waiting(why)
            | GameOutcome::NeedsCatalogue(why)
            | GameOutcome::Outdated(why) = &outcome
            {
                note_waiting(&mut summary, why.clone());
            }
            summary.per_game.push((path.clone(), outcome));
        }
    }
    done.store(paths.len(), Ordering::Relaxed);
    Ok(summary)
}

/// Moves the "checked and saved" count on from one progress event. Only games
/// whose results are in the library count: what the page calls checked is there
/// after Stop, a close or a power cut (owner, 2027-01-02). The games read in
/// the running set are told apart ([`Told::reading`]).
fn advance_done(
    event: &archivefs_core::dat::reaudit::ReauditProgress,
    done: &AtomicUsize,
    limit: usize,
) {
    use archivefs_core::dat::reaudit::ReauditProgress as P;
    if let P::SetSaved {
        verified,
        no_match,
        ambiguous,
        ..
    } = event
    {
        let saved = done.load(Ordering::Relaxed) + verified + no_match + ambiguous;
        done.store(saved.min(limit), Ordering::Relaxed);
    }
}

/// What Mr Wizzy says while the start carries the earlier checks over.
pub(super) const CARRYING_OVER: &str = "Carrying your earlier checks over\u{2026} the games will show their catalogue names in a moment; there is nothing to check yet.";

/// What Mr Wizzy says when games wait for a check, in plain words.
/// `all_before`: every one of them was checked before.
pub(super) fn wizzy_line(unchecked: usize, platform: Option<&str>, all_before: bool) -> String {
    if all_before {
        let (subject, them) = match (unchecked, platform) {
            (1, _) => ("This game was".to_owned(), "it"),
            (n, Some(platform)) => (format!("These {n} {platform} games were"), "them"),
            (n, None) => (format!("These {n} games were"), "them"),
        };
        return format!(
            "{subject} checked before, but the lists or the files have changed since. Check {them} again, then rename."
        );
    }
    let subject = match (unchecked, platform) {
        (1, _) => "This game isn't".to_owned(),
        (n, Some(platform)) => format!("These {n} {platform} games aren't"),
        (n, None) => format!("These {n} games aren't"),
    };
    format!(
        "{subject} checked against a catalogue yet, so I can't give {} their catalogue {}. Check {} now, then rename.",
        if unchecked == 1 { "it" } else { "them" },
        if unchecked == 1 { "name" } else { "names" },
        if unchecked == 1 { "it" } else { "them" },
    )
}

/// The same check as a compact button for the toolbar above the list, so the
/// action sits right where the "needs review" games are. Returns true when pressed.
pub(super) fn toolbar_button(
    ui: &mut egui::Ui,
    state: &RuleState,
    unchecked: usize,
    busy: bool,
) -> bool {
    if let Some(line) = state.check_games.running_line() {
        ui.spinner();
        ui.label(line);
        if ui.button("Stop").clicked() {
            state.check_games.cancel();
        }
        return false;
    }
    if unchecked == 0 {
        return false;
    }
    let label = if unchecked == 1 {
        "Check this game".to_owned()
    } else {
        format!("Check these {unchecked} games")
    };
    ui.add_enabled(!busy, egui::Button::new(label))
        .on_hover_text(
            "Compares only the games that have no catalogue name yet with your catalogue, here, then shows the new names. Nothing is renamed.",
        )
        .clicked()
}

pub(super) const READ_AGAIN: &str = "Read these files again";

/// Where the Check button was, once no game waits for a check: reads the
/// files of the listed games that are part of the rename from start to end.
/// Returns true when pressed.
pub(super) fn read_again_button(ui: &mut egui::Ui, games: usize, busy: bool) -> bool {
    if games == 0 {
        return false;
    }
    let which = if games == 1 {
        "Reads this game's file".to_owned()
    } else {
        format!("Reads the files of all {games} listed games")
    };
    ui.add_enabled(!busy, egui::Button::new(READ_AGAIN))
        .on_hover_text(format!(
            "{which} from start to end and compares what is in them now with your catalogues, instead of relying on the last check. This takes as long as the drive needs to read them: seconds for small games, hours for many disc games. You can stop it at any time; what was finished is kept. Nothing is renamed."
        ))
        .clicked()
}

/// The Check button, drawn under Mr Wizzy's line. Returns true when it was
/// pressed. A running check has its progress and Stop above the list
/// ([`toolbar_button`]), once.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState, unchecked: usize, busy: bool) -> bool {
    let mut pressed = false;
    if state.check_games.running_line().is_none() && unchecked > 0 {
        let label = if unchecked == 1 {
            "Check this game".to_owned()
        } else {
            format!("Check these {unchecked} games")
        };
        if ui
            .add_enabled(!busy, egui::Button::new(label))
            .on_hover_text(
                "Reads only these games and compares them with your catalogue, the same matching as Identify Games. A game is named only when its content matches an entry exactly. Nothing is renamed.",
            )
            .clicked()
        {
            pressed = true;
        }
    }
    pressed
}

/// The systems whose games a finished check could not name because no
/// installed catalogue covers them, in the words a person uses.
pub(super) fn systems_without_catalogue(state: &RuleState) -> Vec<String> {
    let name = format!(
        "systems-without-catalogue:{}:{}:{}",
        state.no_catalogue_for.len(),
        state.needed_lists.len(),
        state.platforms.len()
    );
    state.memoised(name, || systems_without_catalogue_now(state))
}

fn systems_without_catalogue_now(state: &RuleState) -> Vec<String> {
    let from_check = state.shown_summary().into_iter().flat_map(|summary| {
        summary
            .per_game
            .iter()
            .filter(|(_, outcome)| matches!(outcome, GameOutcome::NeedsCatalogue(_)))
            .map(|(path, _)| state.platform_of(path))
    });
    let known = state.no_catalogue_for.iter().map(String::as_str);
    let mut systems: Vec<String> = from_check
        .chain(known)
        .filter(|platform| !platform.is_empty())
        // Named in a box of its own, with its way to the list.
        .filter(|platform| !super::catalogue_route::has_box(state, platform))
        .map(|platform| archivefs_core::platform::display_name_for(platform).to_owned())
        .collect();
    systems.sort();
    systems.dedup();
    systems
}

/// The first such system as the library stores it, to open the catalogue page
/// on exactly that system.
pub(super) fn first_system_without_catalogue(state: &RuleState) -> Option<String> {
    let from_check = state.shown_summary().into_iter().flat_map(|summary| {
        summary
            .per_game
            .iter()
            .filter(|(_, outcome)| matches!(outcome, GameOutcome::NeedsCatalogue(_)))
            .map(|(path, _)| state.platform_of(path))
    });
    let known = state.no_catalogue_for.iter().map(String::as_str);
    let mut systems: Vec<&str> = from_check
        .chain(known)
        .filter(|platform| !platform.is_empty())
        .filter(|platform| !super::catalogue_route::has_box(state, platform))
        .collect();
    systems.sort_unstable();
    systems.first().map(|system| (*system).to_owned())
}

/// One sentence for a dead end (no catalogue for these games' system) and the
/// way out: the page where catalogues are added. The rename choices stay
/// here, so the way back is the sidebar's Rename Games.
pub(super) fn no_catalogue_sentence(systems: &[String]) -> String {
    let which = match systems {
        [] => "these games' systems".to_owned(),
        [one] => one.clone(),
        several => several.join(", "),
    };
    format!(
        "EmuWiz needs a list of exact game names for {which} to name these games. Add it in DAT Catalogues, then come back to Rename Games; your choices here are kept."
    )
}

/// Shows that sentence with the button; true when the button is pressed.
pub(super) fn show_no_catalogue(ui: &mut egui::Ui, state: &RuleState) -> bool {
    let systems = systems_without_catalogue(state);
    let boxed = state
        .needed_lists
        .keys()
        .any(|platform| super::catalogue_route::has_box(state, platform));
    if systems.is_empty() && (boxed || !needs_a_catalogue(state)) {
        return false;
    }
    ui.label(no_catalogue_sentence(&systems));
    let label = match systems.as_slice() {
        [one] => format!("Open DAT Catalogues for {one}"),
        _ => "Open DAT Catalogues".to_owned(),
    };
    page_kit::primary_button(ui, &label).clicked()
}

/// What works without a catalogue, next to the way to get one: naming by
/// tidying the names the files already have. True when pressed.
pub(super) fn show_tidy_alternative(ui: &mut egui::Ui, state: &RuleState) -> bool {
    if !needs_a_catalogue(state) {
        return false;
    }
    ui.label(TIDY_SENTENCE);
    page_kit::secondary_button(ui, "Tidy up names instead").clicked()
}

/// Said with the alternative: it needs no list, and changes only what is
/// typed wrong in the names, never which game a file is.
pub(super) const TIDY_SENTENCE: &str = "Without a catalogue EmuWiz cannot give these games their exact names. You can still tidy the names they have (spacing, underscores, stray marks); nothing is looked up and nothing is guessed.";

/// A check already found that these games' system has no catalogue: checking
/// again would say the same, so the page offers the way to get one instead.
pub(super) fn needs_a_catalogue(state: &RuleState) -> bool {
    // Asked several times a frame, and each time looked through every game.
    let name = format!(
        "needs-a-catalogue:{}:{}:{}:{}",
        state.no_catalogue_for.len(),
        state.needed_lists.len(),
        state.unusable_lists.len(),
        state.platforms.len()
    );
    state.memoised(name, || {
        state_has_needs_catalogue(state) || known_without_catalogue(state)
    })
}

/// A catalogue has already named this game: a saved check offers its name
/// (a lookup service's suggestion does not count). Such a game never needs a
/// catalogue, whatever is known about its system.
pub(super) fn has_verified_name(row: &RuleRow) -> bool {
    use archivefs_core::dat::rom_organisation::name_sources::CandidateStatus;
    row.agreed.is_some()
        || row
            .candidates
            .iter()
            .any(|candidate| candidate.status != CandidateStatus::SuggestionOnly)
}

/// This game waits only for a catalogue: none covers its system and no
/// catalogue has named it.
pub(super) fn waits_for_catalogue(state: &RuleState, row: &RuleRow) -> bool {
    state
        .no_catalogue_for
        .contains(state.platform_of(&row.source))
        && !has_verified_name(row)
}

/// What is installed already says that no catalogue covers any of these
/// games' systems: said before the check, which could only say the same. A
/// game a catalogue has named already is never counted.
fn known_without_catalogue(state: &RuleState) -> bool {
    let named: std::collections::HashSet<&PathBuf> = state
        .rows
        .iter()
        .filter(|row| has_verified_name(row))
        .map(|row| &row.source)
        .collect();
    // Games whose system is not known yet cannot have a catalogue named for
    // them: they are left out of the count either way.
    let mut known = state
        .platforms
        .iter()
        .filter(|(path, platform)| {
            !platform.is_empty()
                && *platform != crate::gui_v2::library::UNKNOWN_PLATFORM
                && !named.contains(path)
        })
        .peekable();
    known.peek().is_some() && known.all(|(_, platform)| state.no_catalogue_for.contains(platform))
}

/// Mr Wizzy's line for that dead end: it agrees with what the check just said.
pub(super) fn no_catalogue_wizzy_line(unchecked: usize) -> String {
    format!(
        "I can't name {} yet: there is no catalogue for {} system. Add a list under DAT Catalogues; {} then {} first check.",
        if unchecked == 1 {
            "this game"
        } else {
            "these games"
        },
        if unchecked == 1 { "its" } else { "their" },
        if unchecked == 1 { "it" } else { "they" },
        if unchecked == 1 {
            "gets its"
        } else {
            "get their"
        },
    )
}

fn state_has_needs_catalogue(state: &RuleState) -> bool {
    state.shown_summary().is_some_and(|summary| {
        summary
            .per_game
            .iter()
            .any(|(_, outcome)| matches!(outcome, GameOutcome::NeedsCatalogue(_)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::name_sources::NO_VERIFIED_NAME;

    #[test]
    fn the_summary_is_plain_words() {
        let summary = Summary {
            asked: 32,
            verified: 30,
            not_in_catalogue: 1,
            waiting: vec![("no catalogue is set up for its system".into(), 1)],
            ..Default::default()
        };
        let line = summary.line();
        assert!(line.contains("30 games checked and named"), "{line}");
        assert!(line.contains("1 game not found in the catalogue"), "{line}");
        assert!(line.contains("no catalogue is set up"), "{line}");
        assert_eq!(
            Summary::default().line(),
            "Nothing new was found for these games."
        );
    }

    /// A game that only an unchosen installed list names is told so, in words
    /// that say what to do; it is settled (not offered for checking again).
    #[test]
    fn a_game_an_unchosen_list_names_says_which_list() {
        let one = GameOutcome::InUnusedCatalogue(vec!["Amiga CD32 - Coverdiscs".into()]);
        let text = one.row_text_for(None);
        assert!(
            text.contains(
                "\u{201c}Amiga CD32 - Coverdiscs\u{201d} is an installed list you have not chosen"
            ),
            "{text}"
        );
        assert!(!text.contains("no catalogue entry matches"), "{text}");
        let mut checks = CheckGames::default();
        let path = PathBuf::from("/g/x.zip");
        checks.outcomes.insert(path.clone(), one);
        assert!(checks.is_settled(&path));
        let line = Summary {
            in_unused_catalogue: 9,
            not_in_catalogue: 4,
            ..Default::default()
        }
        .line();
        assert!(
            line.contains("9 games may be named by an installed list you have not chosen"),
            "{line}"
        );
    }

    #[test]
    fn discs_that_differ_only_in_the_cue_sheet_are_counted_apart() {
        let line = Summary {
            verified: 55,
            cue_sheet_differs: 52,
            ..Default::default()
        }
        .line();
        assert!(line.contains("55 games checked and named"), "{line}");
        assert!(
            line.contains(
                "52 of them: disc content matches the catalogue exactly; only the cue sheet differs"
            ),
            "{line}"
        );
        let none = Summary {
            verified: 3,
            ..Default::default()
        }
        .line();
        assert!(!none.contains("cue sheet"), "{none}");
    }

    /// Owner, 2027-01-02: completed results must not be lost. A game that was
    /// only read is not called checked; the line shows it is being read.
    #[test]
    fn only_saved_games_count_as_checked_and_the_games_being_read_are_shown() {
        use archivefs_core::dat::reaudit::ReauditProgress as P;
        use archivefs_core::dat::sources::audit_run::DatAuditProgress as A;
        let mut checks = CheckGames::default();
        let (_held, told) = checks.start_held(vec![PathBuf::from("/g/a.gb"); 200], 1);
        let done = checks.running.as_ref().unwrap().done.clone();
        let tell = |event: P| {
            advance_done(&event, &done, 200);
            told.note(&event);
        };
        let hashing = |index| {
            P::Audit(A::Hashing {
                index,
                total: 25,
                file_name: "game.zip".into(),
            })
        };
        let set = |done| P::SetStarted {
            source_id: "set".into(),
            platform: "Sharp X68000".into(),
            games: 25,
            done,
            planned: 200,
        };
        tell(set(0));
        tell(hashing(20));
        // The next list starts over with the same games.
        tell(hashing(2));
        let line = checks.running_line().unwrap();
        assert!(line.contains("0 of 200 games checked and saved"), "{line}");
        assert!(line.contains("reading game 20 of the next 25"), "{line}");
        assert_eq!(checks.progress(), Some((0, 200)));
        tell(P::SetSaved {
            verified: 20,
            no_match: 3,
            ambiguous: 1,
            not_checked: 1,
        });
        assert_eq!(checks.progress(), Some((24, 200)));
        // A set that was not saved never counts.
        tell(set(25));
        tell(hashing(25));
        tell(P::SetNotSaved {
            reason: "busy".into(),
            retrying: false,
        });
        tell(set(50));
        let line = checks.running_line().unwrap();
        assert!(line.contains("24 of 200 games checked and saved"), "{line}");
        assert!(line.contains("reading game 1 of the next 25"), "{line}");
    }

    #[test]
    fn a_check_that_starts_nothing_says_why() {
        let mut checks = CheckGames::default();
        let database = PathBuf::from("/nonexistent/library.sqlite3");
        let nothing = checks.start(database.clone(), Vec::new(), 1);
        assert_eq!(nothing, Started::NothingToCheck);
        assert!(nothing.message().unwrap().contains("Nothing new to check"));
        assert!(checks.running.is_none());
        let (_held, _told) = checks.start_held(vec![PathBuf::from("/g/a.dsk")], 1);
        let busy = checks.start(database, vec![PathBuf::from("/g/b.dsk")], 1);
        assert!(matches!(busy, Started::AlreadyRunning(_)));
        let said = busy.message().unwrap();
        assert!(said.starts_with("Not started"), "{said}");
        assert_eq!(
            checks.running.as_ref().unwrap().total,
            1,
            "the running check is untouched"
        );
    }

    /// Owner, 2027-01-02: "Never silently display another system's progress as
    /// though it belongs to the current page."
    #[test]
    fn the_progress_line_and_a_refused_press_name_the_system_being_checked() {
        use archivefs_core::dat::reaudit::ReauditProgress as P;
        let mut checks = CheckGames::default();
        assert_eq!(checks.running_line(), None);
        let (_held, told) = checks.start_held(vec![PathBuf::from("/g/a.gb"); 3], 1);
        let line = checks.running_line().unwrap();
        assert!(line.contains("Getting ready to check 3 games"), "{line}");
        told.note(&P::SetStarted {
            source_id: "s".into(),
            platform: "Game Boy".into(),
            games: 3,
            done: 0,
            planned: 3,
        });
        let line = checks.running_line().unwrap();
        assert!(
            line.contains("Game Boy") && line.contains("reading game 1 of the next 3"),
            "{line}"
        );
        let refused = checks.start(PathBuf::from("/none"), vec![PathBuf::from("/g/b.pce")], 2);
        let said = refused.message().unwrap();
        assert!(
            said.starts_with("Not started") && said.contains("Game Boy"),
            "{said}"
        );
        checks.cancel();
        let line = checks.running_line().unwrap();
        assert!(
            line.contains("saving") && line.contains("Game Boy"),
            "{line}"
        );
    }

    #[test]
    fn each_checked_game_says_which_case_it_is() {
        let mut checks = CheckGames::default();
        let missing = PathBuf::from("/g/a.dsk");
        let none = PathBuf::from("/g/b.dsk");
        checks.outcomes.insert(
            missing.clone(),
            GameOutcome::Waiting("no catalogue is set up for its system".into()),
        );
        checks
            .outcomes
            .insert(none.clone(), GameOutcome::NotInCatalogue);
        assert!(checks.is_settled(&none));
        assert!(!checks.is_settled(&missing));
        assert!(
            checks
                .outcome_of(&missing)
                .unwrap()
                .row_text_for(None)
                .contains("no catalogue is set up")
        );
        assert!(
            checks
                .outcome_of(&none)
                .unwrap()
                .row_text_for(None)
                .starts_with("Checked: not found in the lists for its system")
        );
        assert_eq!(
            GameOutcome::NotInCatalogue.row_text_for(Some("Microsoft Xbox")),
            "Checked: not found in the Microsoft Xbox lists, so it is not renamed"
        );
        assert!(
            !GameOutcome::NotInCatalogue
                .row_text_for(Some("Microsoft Xbox"))
                .contains("any")
        );
        assert!(checks.outcome_of(Path::new("/g/other.dsk")).is_none());
    }

    /// A game the check settled (no entry matches) is not offered for checking
    /// again; one that could not be checked still is.
    #[test]
    fn settled_games_are_not_offered_for_checking_again() {
        let row = |name: &str| RuleRow {
            source: PathBuf::from(name),
            title: name.into(),
            current: name.into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(NO_VERIFIED_NAME.into()),
            refusal: None,
        };
        let rows = vec![row("/g/a.gbc"), row("/g/b.gbc"), row("/g/c.gbc")];
        let none = std::collections::HashSet::new();
        let mut checks = CheckGames::default();
        assert_eq!(unchecked_paths(&rows, &none, &checks).len(), 3);
        checks
            .outcomes
            .insert(PathBuf::from("/g/a.gbc"), GameOutcome::NotInCatalogue);
        checks.outcomes.insert(
            PathBuf::from("/g/b.gbc"),
            GameOutcome::Waiting("the drive is away".into()),
        );
        let left = unchecked_paths(&rows, &none, &checks);
        assert_eq!(
            left,
            vec![PathBuf::from("/g/b.gbc"), PathBuf::from("/g/c.gbc")]
        );
    }

    /// While the start carries the earlier checks over, the games only look
    /// unchecked (their results wait under an older list id): none is offered,
    /// and Mr Wizzy says what is happening instead of advising a check.
    #[test]
    fn nothing_is_offered_while_the_earlier_checks_are_carried_over() {
        let row = |name: &str| RuleRow {
            source: PathBuf::from(name),
            title: name.into(),
            current: name.into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(NO_VERIFIED_NAME.into()),
            refusal: None,
        };
        let rows = vec![row("/g/a.tap"), row("/g/b.tap")];
        let none = std::collections::HashSet::new();
        let mut checks = CheckGames::default();
        checks.set_carrying_over(true);
        assert!(unchecked_paths(&rows, &none, &checks).is_empty());
        assert_eq!(unchecked_paths_whenever(&rows, &none, &checks).len(), 2);
        assert!(CARRYING_OVER.starts_with("Carrying your earlier checks over"));
        // Once the start has reported, the same games are offered as before,
        // but not while the rows have yet to follow results that moved.
        assert!(checks.set_carrying_over(false), "a change is reported");
        assert!(
            !checks.set_carrying_over(false),
            "no change, nothing to say"
        );
        checks.set_settling(true);
        assert!(unchecked_paths(&rows, &none, &checks).is_empty());
        assert!(checks.carrying_over());
        checks.set_settling(false);
        assert_eq!(unchecked_paths(&rows, &none, &checks).len(), 2);
    }

    /// Games a check finds already checked are not read, and the line says so
    /// instead of a count that invites another press.
    #[test]
    fn a_check_that_finds_everything_already_checked_says_nothing_was_read() {
        let all = Summary {
            asked: 5,
            verified: 5,
            already_current: 5,
            ..Default::default()
        };
        assert_eq!(all.line(), "All 5 are already checked; nothing to read.");
        let some = Summary {
            asked: 5,
            verified: 5,
            already_current: 3,
            ..Default::default()
        };
        assert_eq!(
            some.line(),
            "2 games checked and named; 3 games already checked and not read again."
        );
    }

    /// A game the saved check already settled as "no catalogue could settle
    /// it" is an answer: it is not counted in "Check all N unchecked games".
    #[test]
    fn games_whose_save_met_a_busy_library_say_so_in_one_plain_line() {
        let mut summary = Summary::default();
        note_waiting(
            &mut summary,
            "database error: failed to commit library DAT identity transaction: your library is busy right now because another task is saving to it (database is locked)".into(),
        );
        note_waiting(
            &mut summary,
            "Not saved: your library stayed busy because another task was saving to it, so the results of 9 checked game(s) were not saved.".into(),
        );
        note_waiting(&mut summary, "no catalogue is set up for its system".into());
        assert_eq!(
            summary.waiting,
            vec![
                (NOT_SAVED_BUSY.to_string(), 2),
                ("no catalogue is set up for its system".to_string(), 1)
            ]
        );
    }

    #[test]
    fn a_game_checked_before_with_no_answer_is_not_waiting_for_a_check() {
        use archivefs_core::dat::rom_organisation::name_sources::checked_no_answer;
        let row = |name: &str, why: String| RuleRow {
            source: PathBuf::from(name),
            title: name.into(),
            current: name.into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(why),
            refusal: None,
        };
        let rows = vec![
            row("/g/never.adf", NO_VERIFIED_NAME.into()),
            row("/g/before.adf", checked_no_answer("2026-12-26")),
        ];
        let none = std::collections::HashSet::new();
        let left = unchecked_paths(&rows, &none, &CheckGames::default());
        assert_eq!(left, vec![PathBuf::from("/g/never.adf")]);
        assert!(
            checked_no_answer("2026-12-26").contains("checked 2026-12-26"),
            "the reason carries the date"
        );
    }

    #[test]
    fn wizzy_says_what_to_do() {
        let line = wizzy_line(32, Some("Dreamcast"), false);
        assert!(
            line.starts_with("These 32 Dreamcast games aren't checked"),
            "{line}"
        );
        assert!(line.contains("Check them now, then rename."), "{line}");
        assert!(wizzy_line(1, None, false).starts_with("This game isn't checked"));
        let before = wizzy_line(3066, Some("NEC PC-8801"), true);
        assert!(before.starts_with("These 3066 NEC PC-8801 games were checked before"));
    }
}

#[cfg(test)]
mod no_catalogue_tests {
    use super::*;

    #[test]
    fn the_dead_end_sentence_names_the_system_and_the_way_back() {
        let said = no_catalogue_sentence(&["Game Boy".to_owned()]);
        assert!(said.contains("Game Boy"), "{said}");
        assert!(said.contains("DAT Catalogues"), "{said}");
        assert!(said.contains("come back to Rename Games"), "{said}");
        assert!(no_catalogue_sentence(&[]).contains("these games' systems"));
        let several = no_catalogue_sentence(&["Game Boy".into(), "NES".into()]);
        assert!(several.contains("Game Boy, NES"), "{several}");
    }

    #[test]
    fn nothing_is_said_before_a_check_found_a_missing_catalogue() {
        let state = RuleState::default();
        assert!(systems_without_catalogue(&state).is_empty());
        assert!(!state_has_needs_catalogue(&state));
    }
}

#[cfg(test)]
mod first_system_tests {
    use super::*;

    #[test]
    fn no_system_is_named_before_a_check_found_a_missing_catalogue() {
        assert_eq!(first_system_without_catalogue(&RuleState::default()), None);
    }
}

#[cfg(test)]
mod dead_end_words_tests {
    use super::*;

    #[test]
    fn mr_wizzy_agrees_with_the_check_instead_of_asking_for_it_again() {
        let line = no_catalogue_wizzy_line(3);
        assert!(
            line.contains("there is no catalogue for their system"),
            "{line}"
        );
        assert!(!line.contains("Check them now"), "{line}");
        assert!(no_catalogue_wizzy_line(1).contains("its system"));
    }

    #[test]
    fn nothing_needs_a_catalogue_before_a_check_has_run() {
        assert!(!needs_a_catalogue(&RuleState::default()));
    }

    #[test]
    fn the_not_ready_hint_does_not_name_a_button_that_is_not_there() {
        let hint = super::super::view::rename_blocked_reason_for_tests();
        assert!(!hint.contains("Press Check names"), "{hint}");
    }
}

#[cfg(test)]
mod tidy_alternative_tests {
    use super::*;

    #[test]
    fn the_alternative_is_plain_about_what_it_does_and_does_not_do() {
        assert!(TIDY_SENTENCE.contains("nothing is guessed"));
        assert!(TIDY_SENTENCE.contains("Without a catalogue"));
    }
}

#[cfg(test)]
mod known_before_the_check_tests {
    use super::*;

    #[test]
    fn nothing_is_claimed_when_no_game_is_listed() {
        assert!(!needs_a_catalogue(&RuleState::default()));
        assert!(systems_without_catalogue(&RuleState::default()).is_empty());
    }

    #[test]
    fn a_system_known_to_have_none_is_named_before_any_check() {
        let mut state = RuleState::default();
        state.platforms.insert(
            std::path::PathBuf::from("/g/a.zip"),
            "Amiga CD32".to_owned(),
        );
        state.no_catalogue_for.insert("Amiga CD32".to_owned());
        assert!(needs_a_catalogue(&state));
        assert_eq!(
            first_system_without_catalogue(&state).as_deref(),
            Some("Amiga CD32")
        );
        state.platforms.insert(
            std::path::PathBuf::from("/g/b.nes"),
            "Nintendo Entertainment System".to_owned(),
        );
        assert!(
            !needs_a_catalogue(&state),
            "a system with a catalogue still gets its check"
        );
    }
    #[test]
    fn a_game_a_catalogue_has_named_never_needs_a_catalogue() {
        use archivefs_core::dat::rom_organisation::name_sources::{CandidateName, CandidateStatus};
        let path = std::path::PathBuf::from("/g/Club Drive (World).j64");
        let mut state = RuleState::default();
        state
            .platforms
            .insert(path.clone(), "Atari Jaguar".to_owned());
        state.no_catalogue_for.insert("Atari Jaguar".to_owned());
        let mut row = RuleRow {
            source: path,
            title: "Club Drive".into(),
            current: "Club Drive (World)".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err("Type the text to find.".into()),
            refusal: None,
        };
        state.rows.push(row.clone());
        assert!(waits_for_catalogue(&state, &row));
        assert!(needs_a_catalogue(&state));
        // A lookup service's suggestion is not a catalogue's name.
        let suggestion = CandidateName {
            stem: "Club Drive (World)".into(),
            label: "suggestion".into(),
            status: CandidateStatus::SuggestionOnly,
            audited: None,
            disc_tracks: Vec::new(),
        };
        row.candidates.push(suggestion.clone());
        state.rows = vec![row.clone()];
        assert!(waits_for_catalogue(&state, &row));
        // A name a saved check offers: verified, never "needs a catalogue".
        row.candidates.push(CandidateName {
            status: CandidateStatus::Applicable,
            label: "catalogue No-Intro".into(),
            ..suggestion
        });
        state.rows = vec![row.clone()];
        assert!(!waits_for_catalogue(&state, &row));
        assert!(!needs_a_catalogue(&state));
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(format!("/games/{name}"))
    }

    /// A check's account made for one selection is never shown for another
    /// (the old account used to stay above the next system's games).
    #[test]
    fn a_result_made_for_one_selection_is_never_shown_for_another() {
        let (a1, a2, b1) = (path("nes/a1.nes"), path("nes/a2.nes"), path("snes/b1.sfc"));
        let for_a = key_of(vec![&a1, &a2]);
        let for_b = key_of(vec![&b1]);
        assert_ne!(for_a, for_b);
        assert_eq!(for_a, key_of(vec![&a2, &a1]), "the same games, any order");
        let checks = CheckGames {
            summary: Some((
                for_a,
                Summary {
                    asked: 2,
                    verified: 2,
                    ..Summary::default()
                },
            )),
            ..CheckGames::default()
        };
        assert!(
            checks.summary_for(for_a).is_some(),
            "shown for its own games"
        );
        assert!(
            checks.summary_for(for_b).is_none(),
            "not shown once another system's games are on the page"
        );
        assert!(
            checks.summary_for(key_of(vec![&a1])).is_none(),
            "nor for a different set of games"
        );
    }
}

/// What pressing a check did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Started {
    Yes,
    /// One check runs at a time; this press started nothing. Holds what the
    /// running one is doing ([`CheckGames::running_line`]).
    AlreadyRunning(String),
    /// Every game asked about already has an answer that a new check would
    /// only repeat (or none was asked about).
    NothingToCheck,
}

impl Started {
    /// What the page says after the press; nothing when a check started (its
    /// progress shows instead).
    pub fn message(self) -> Option<String> {
        match self {
            Self::Yes => None,
            Self::AlreadyRunning(line) => Some(format!(
                "Not started, because a check is already running ({}). Press Check again when it has finished.",
                line.trim_end_matches('\u{2026}')
            )),
            Self::NothingToCheck => Some(
                "Nothing new to check: every game on show already has its answer. A game is offered again when its catalogue changes or its drive comes back.".into(),
            ),
        }
    }
}

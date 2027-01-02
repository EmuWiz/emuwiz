//! Automatic background identification against the installed catalogues.
//!
//! Runs the core pass ([`archivefs_core::dat::auto_identify`]) on its own
//! low-priority worker after the library loads, after a scan or a catalogue
//! change reloads it, and again while a pass leaves games for later. It never
//! starts before the saved preferences are read (so "off" is honoured before
//! any work), while other library work runs (a scan, a load, a rename or
//! Undo, a manual check, ...), or after the person stopped it for this
//! session; when other work begins it stops at once, giving up only the set
//! it was reading, and tries again later. Results land where Check Games puts
//! them, so every page reads them in the usual way.
use archivefs_core::dat::auto_identify::{
    AutoPassHeld, AutoPassInputs, AutoPassLimits, AutoPassPlans, AutoPassProgress, AutoPassReport,
    AutoPhase, PlannedGames, lower_this_thread_priority, run_background_pass_reusing,
};
use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts, WaitingFor};
use archivefs_core::dat::configured_catalogues::same_catalogues;
use archivefs_core::dat::reaudit::{ReauditCatalogues, ReauditProgress, show_progress_in};
use archivefs_core::dat::workflow_status::{
    CountAt, GameCounts, HoldReason, LastCount, VerifiedNow, Work, WorkKind,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "auto_identify_tests.rs"]
mod tests;

/// After the library loads, before the first pass: let the interface settle.
pub(super) const FIRST_DELAY: Duration = Duration::from_secs(20);
/// A first count that has looked at nothing new for this long (its storage does
/// not answer, say) does not hold the first pass back any more.
/// How long after the start a page waits for the count's report on carrying
/// saved results over; a count that never starts must not hold a page for ever.
pub(super) const CARRY_OVER_WAIT: Duration = Duration::from_secs(180);
pub(super) const COUNT_STANDS_STILL: Duration = Duration::from_secs(120);
/// Counts the first pass waits for: at most two per start, whatever the reason
/// the first one's plan does not hold (the library was read again, a Pause).
const PLANNING_COUNTS: u8 = 2;
/// How often the window looks again by itself while a pass runs or waits.
pub(super) const WHILE_RUNNING: Duration = Duration::from_millis(500);
/// Between passes while games are left for later.
pub(super) const NEXT_PASS: Duration = Duration::from_secs(2);
/// After other work held or stopped a pass.
pub(super) const AFTER_OTHER_WORK: Duration = Duration::from_secs(30);
/// After a library backup could not be made, or a pass could not run (the
/// closed gate looks again after [`AFTER_OTHER_WORK`]).
pub(super) const AFTER_REFUSAL: Duration = Duration::from_secs(300);

/// How often the running programs are looked at for a game or a stream.
pub(super) const GAMING_LOOK: Duration = Duration::from_secs(5);

pub(super) const ANYWAY: &str = "Identify now anyway";

/// The switch for a game EmuWiz cannot see, in the header of every page.
pub(super) const GAMING_MODE_ON: &str = "Gaming mode";
pub(super) const GAMING_MODE_OFF: &str = "End";
/// Beside the gaming mode button while EmuWiz itself found a reason to wait.
pub(super) const PAUSED_BUSY: &str = "Paused: busy";
pub(super) const PAUSED_GAME: &str = "Paused: game on";

/// How long gaming mode can be switched on for.
pub(super) fn gaming_mode_choices() -> [(
    &'static str,
    archivefs_core::dat::gaming_guard::GamingModeFor,
); 4] {
    use archivefs_core::dat::gaming_guard::GamingModeFor::{Time, UntilSwitchedOff};
    let hours = |hours: u64| Time(Duration::from_secs(hours * 3600));
    [
        ("1 hour", hours(1)),
        ("2 hours", hours(2)),
        ("4 hours", hours(4)),
        ("Until I switch it off", UntilSwitchedOff),
    ]
}

pub(super) const REMOTE_TOGGLE: &str =
    "Identify games on archive-mounted and network storage automatically in the background";
pub(super) const TOGGLE: &str = "Identify games automatically in the background";
/// The standing setting for local archive collections: archive mounts whose
/// archives are on this computer's own drives (Ratarmount and the like).
pub const LOCAL_ARCHIVES_TOGGLE: &str =
    "Include games in local archive collections in background identification";

/// The plans a run keeps between passes, and how often they were dropped:
/// a pass puts back what is left only when nothing dropped them meanwhile.
#[derive(Default)]
pub(super) struct KeptPlans {
    plans: Option<AutoPassPlans>,
    /// What the first count planned, for the first pass.
    counted: Option<PlannedGames>,
    /// Identification is switched off: a count's plan would only be held.
    counted_unwanted: bool,
    generation: u64,
}

/// Where the first count puts its plan, with the generation it began in.
pub(super) type HandOver = (Arc<Mutex<KeptPlans>>, u64);

impl KeptPlans {
    /// Takes the plans out for one pass, with the generation that pass belongs
    /// to. A count that began before it cannot hand its plan over any more:
    /// the pass may have read those games.
    fn take(&mut self) -> (Option<AutoPassPlans>, u64) {
        self.counted = None;
        self.generation = self.generation.wrapping_add(1);
        (self.plans.take(), self.generation)
    }

    /// Keeps what a count planned, unless the library was read again or a pass
    /// began since that count did.
    fn offer(&mut self, counted: Option<PlannedGames>, generation: u64) {
        if self.generation == generation && !self.counted_unwanted {
            self.counted = counted;
        }
    }

    /// Puts back what a pass left, unless they were dropped since it began.
    fn put_back(&mut self, plans: Option<AutoPassPlans>, generation: u64) {
        if self.generation == generation {
            self.plans = plans;
        }
    }

    #[cfg(test)]
    pub(super) fn is_kept(&self) -> bool {
        self.plans.is_some()
    }
}

pub(super) enum Message {
    Progress(AutoPassProgress),
    Done(Box<Result<AutoPassReport, String>>),
}

/// Totals for this session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub read: usize,
    pub verified: usize,
    pub no_match: usize,
    pub need_choice: usize,
    /// Tried, and without an answer: each has its reason in its own list.
    pub no_answer: usize,
}

#[path = "auto_identify_one_system.rs"]
mod one_system;
pub(super) use one_system::SystemCheck;
#[path = "auto_identify_whole_library.rs"]
mod whole_library;
pub(super) use whole_library::{ToIdentify, WHOLE_LIBRARY};

/// The pass that is running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Running {
    pub phase: Option<AutoPhase>,
    pub planned: usize,
    pub done: usize,
    /// The system whose games are read now.
    pub at: Option<String>,
}

/// What background passes saved that the library on screen does not show yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Saved {
    Nothing,
    /// Results of these games only, and any titles read from inside files.
    Games(Vec<i64>),
    /// More than single games: the library is read as a whole.
    Anything,
}

impl Saved {
    fn add(&mut self, games: Option<Vec<i64>>) {
        *self = match (std::mem::replace(self, Self::Nothing), games) {
            (Self::Nothing, Some(new)) if !new.is_empty() => Self::Games(new),
            (Self::Games(mut all), Some(new)) if !new.is_empty() => {
                all.extend(new);
                Self::Games(all)
            }
            _ => Self::Anything,
        };
    }
}

pub(super) struct State {
    /// The person's setting (saved with the Blue preferences; on by default).
    pub enabled: bool,
    /// The person's standing opt-in (saved with the Blue preferences; off by
    /// default) to also identify games on network storage and on archive
    /// mounts not backed by local storage, in the same bounded pass.
    pub include_remote: bool,
    /// The person's standing setting (saved with the Blue preferences; on by
    /// default) to read games in local archive collections: archive mounts
    /// proven to serve archives on local storage, and answering.
    pub include_local_archives: bool,
    /// The person asked for the whole library, and that has not ended.
    pub(super) whole: Option<whole_library::WholeLibrary>,
    /// What came of the last one, in words.
    whole_result: Option<String>,
    whole_changed: bool,
    /// The tick before the press: network storage too.
    whole_with_network: bool,
    /// The person stopped it until EmuWiz is opened again.
    pub stopped_for_session: bool,
    /// Paused, but a check the person asked for since then changed the
    /// numbers: they are counted once all the same.
    count_once: bool,
    /// The last pass found a drive too slow to answer (games not read):
    /// the next one waits longer each time, and says why.
    slow_storage: Option<usize>,
    slow_backoff: archivefs_core::storage_state::Backoff,
    /// Something asked for a pass, not before this moment.
    pub due: Option<Instant>,
    pub running: Option<Running>,
    pub totals: Totals,
    /// Why the latest games had no answer, for most of them.
    no_answer_why: Option<String>,
    /// Why the last pass could not run (shown until the next one does).
    pub problem: Option<String>,
    /// The profile has no library yet (never scanned): not a problem.
    pub nothing_scanned: bool,
    /// The exact technical reason behind `problem`, shown under Advanced.
    pub problem_details: Option<String>,
    /// The Activity entry of the running pass, so a background pass shows up
    /// there (start, how many done, paused, finished).
    pub(super) activity_job: Option<u64>,
    /// The last finished pass left nothing for later.
    pub up_to_date: bool,
    /// The verified library backup taken this session before the first save.
    pub backup_taken: Option<std::path::PathBuf>,
    /// Other library work holds the next pass back.
    pub waiting_for_other_work: bool,
    receiver: Option<Receiver<Message>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Told to the worker every frame; the core pass reads it between sets
    /// and from its watcher while a set is read.
    others_busy: Arc<AtomicBool>,
    /// What the other library work holding identification is ("a library
    /// scan", "a rename …"), when known: the card and the shared list of
    /// running work name it instead of showing an unexplained zero.
    other_work: Option<&'static str>,
    /// The person's own stop for the running pass: the only thing that stops
    /// its planning (other work only keeps it from reading).
    person_stop: Arc<AtomicBool>,
    /// What the passes of this run still have to read, so that a run of many
    /// passes plans once. Dropped whenever the library is read again for any
    /// other reason than this run's own results.
    plans: Arc<Mutex<KeptPlans>>,
    /// Rows were saved: the library must show them.
    saved: Saved,
    /// The running pass has already named the games it saved.
    games_named: bool,
    /// The next library load is the reload this asked for; it is not a new
    /// reason to look again.
    own_reload: bool,
    was_loading: bool,
    seen_first_load: bool,
    /// Counts begun for the first pass to use their plan.
    planning_counts: u8,
    /// The count under way hands its plan to the first pass.
    count_plans: bool,
    /// A pass has begun: later ones plan for themselves.
    pass_began: bool,
    /// The game or emulator that is running: nothing is read meanwhile.
    pub gaming: Option<String>,
    /// The person chose to identify beside this one, until it ends.
    beside: Option<String>,
    gaming_checked: Option<Instant>,
    /// A look for a game has answered at least once this session.
    gaming_known: bool,
    /// The look for a running game that is under way.
    gaming_look: Option<Receiver<Option<String>>>,
    /// The collection counted once (see [`CollectionCounts`]); kept while a
    /// newer count is being made so the line never blinks away.
    pub counts: Option<CollectionCounts>,
    /// Its parts by system, shared with the page that shows them.
    by_system: Option<Arc<BTreeMap<String, Buckets>>>,
    /// Every system as Identify Games counts it, for DAT Catalogues.
    pub(super) tallies: Option<Arc<BTreeMap<String, super::Tally>>>,
    /// Goes up with each new count, for what is worked out from one.
    pub counts_made: u64,
    /// The count already told to the pages that follow it.
    counts_told: u64,
    /// The same count as the shared status shows it.
    status_counts: Option<LastCount>,
    /// The last count of an earlier run, read from its small file.
    last_count: Option<Receiver<Option<LastCount>>>,
    counts_error: Option<String>,
    /// What the loaded library says about its verified games, as on Home.
    pub(super) library_numbers: VerifiedNow,
    counts_receiver: Option<Receiver<Result<CollectionCounts, String>>>,
    /// Raised by Pause: the count under way gives up.
    counts_cancel: Option<Arc<AtomicBool>>,
    /// Goes up with everything the count looks at.
    counts_progress: Arc<AtomicU64>,
    /// The last progress of the count that was seen, and when it was new.
    counts_moved: Option<(u64, Instant)>,
    /// The count has not moved for [`COUNT_STANDS_STILL`].
    counts_stand_still: bool,
    /// An extras list the person asked to use (source id, system), and the
    /// last answer about one. Never set by the program itself.
    pub(super) extras_request: Option<(String, String)>,
    pub(super) extras_answer: Option<Result<String, String>>,
    /// The lists the person has applied here, so each can be taken back.
    extras_applied: Vec<(String, String)>,
    /// The library or the results changed since the last count.
    counts_stale: bool,
    /// A running pass saved some games.
    set_saved: bool,
    /// A count carried saved results to the ids of the installed lists: the
    /// pages that read results (Rename Games) read them again.
    results_moved: Arc<AtomicBool>,
    /// Results moved to other lists since the library was last read for a check.
    moved_unshown: bool,
    /// The start's count has reported on carrying saved results over (done or
    /// nothing to do), or ended without doing so.
    relink_reported: Arc<AtomicBool>,
    /// The early step that carries results over has been started.
    relink_started: bool,
    /// When this state was made: the wait for the report has a limit.
    born: Instant,
    /// Which catalogues are without a system, as the catalogue page last said.
    lists_seen: Option<u64>,
    /// How often the catalogues changed, and how often something else loaded
    /// the library again.
    lists_changed: u64,
    library_loaded: u64,
    /// How often storage that was away answered again. Nothing is written
    /// then, so the library files alone would say that nothing changed.
    storage_returns: u64,
    /// Both when the running count began, and when the one that is shown did.
    /// `None` before the first count of this run.
    counting_lists: (u64, u64),
    lists_counted: Option<(u64, u64)>,
    /// What the library, the catalogues and the settings were when a pass
    /// last found nothing left to do. A reload that finds the same is not a
    /// reason to plan the whole library again (measured: a plan that selects
    /// nothing still reads about 1.5 GB). `None` whenever unsure.
    idle_key: Option<u64>,
    /// The state of the library files, the catalogue lists and the network
    /// opt-in when the last count finished: a reload that finds the same state
    /// has changed nothing the count or the plans read.
    counted_key: Option<u64>,
    /// [`Self::idle_key_now`] when the running count began: a reload that
    /// finds the same lets it run on (owner r9: a finished 82 s count was
    /// thrown away by a reload that changed nothing it reads).
    counting_key: Option<u64>,
    /// Reads the library's current state; replaced by tests.
    library_state: fn() -> Option<u64>,
    /// The system the person asked to have checked, until that has ended.
    wanted: Option<String>,
    /// Not before this moment (it gave way to other work).
    wanted_from: Option<Instant>,
    /// `wanted` was not pressed in this session: its check was cut off when
    /// EmuWiz last ended, and goes on first.
    going_on: bool,
    /// The system such a check was cut off in; replaced by tests.
    cut_off: fn() -> Option<String>,
    /// Notes that system for the next start, or that there is none; replaced
    /// by tests.
    note_cut_off: fn(Option<&str>),
    /// The system the running pass is for; `None`: an automatic pass.
    system_now: Option<String>,
    /// What the check of `wanted` has read so far, over all its passes.
    system_read: Totals,
    /// The last such check that ended, and what came of it.
    system_result: Option<(String, String)>,
    /// The system the Activity entry is for.
    activity_system: Option<String>,
    /// Tests of the window set a count without making one.
    #[cfg(test)]
    counted_for_test: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            enabled: true,
            include_remote: false,
            whole: None,
            whole_result: None,
            whole_changed: false,
            whole_with_network: true,
            include_local_archives: true,
            stopped_for_session: false,
            count_once: false,
            slow_storage: None,
            slow_backoff: Default::default(),
            due: None,
            running: None,
            totals: Totals::default(),
            no_answer_why: None,
            problem: None,
            nothing_scanned: false,
            problem_details: None,
            backup_taken: None,
            up_to_date: false,
            activity_job: None,
            waiting_for_other_work: false,
            receiver: None,
            cancel: None,
            others_busy: Arc::new(AtomicBool::new(false)),
            person_stop: Arc::default(),
            other_work: None,
            plans: Arc::default(),
            set_saved: false,
            results_moved: Arc::new(AtomicBool::new(false)),
            moved_unshown: false,
            // A test has no start to wait for.
            relink_reported: Arc::new(AtomicBool::new(cfg!(test))),
            relink_started: false,
            born: Instant::now(),
            saved: Saved::Nothing,
            games_named: false,
            own_reload: false,
            was_loading: false,
            seen_first_load: false,
            planning_counts: 0,
            count_plans: false,
            pass_began: false,
            idle_key: None,
            counted_key: None,
            counting_key: None,
            library_state: library_state_now,
            gaming: None,
            beside: None,
            gaming_checked: None,
            gaming_known: false,
            gaming_look: None,
            counts: None,
            by_system: None,
            tallies: None,
            counts_made: 0,
            counts_told: 0,
            status_counts: None,
            last_count: None,
            counts_error: None,
            library_numbers: VerifiedNow::default(),
            counts_receiver: None,
            counts_cancel: None,
            counts_progress: Arc::default(),
            counts_moved: None,
            counts_stand_still: false,
            extras_request: None,
            extras_answer: None,
            extras_applied: Vec::new(),
            counts_stale: true,
            lists_seen: None,
            lists_changed: 0,
            library_loaded: 0,
            storage_returns: 0,
            counting_lists: (0, 0),
            lists_counted: None,
            wanted: None,
            wanted_from: None,
            going_on: false,
            cut_off: one_system::cut_off_now,
            note_cut_off: one_system::note_cut_off,
            system_now: None,
            system_read: Totals::default(),
            system_result: None,
            activity_system: None,
            #[cfg(test)]
            counted_for_test: false,
        }
    }
}

/// What the rest of the application looks like this frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Frame {
    /// The library has loaded once and the saved preferences have been read.
    pub ready: bool,
    pub loading: bool,
    pub others_busy: bool,
    /// A game or emulator is running (its name is `State::gaming`).
    pub gaming: bool,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.receiver.is_some()
    }

    /// Whether new evidence was saved since this was last asked. The reload
    /// that follows is not a new reason to look again.
    #[cfg(test)]
    pub(super) fn take_saved(&mut self) -> bool {
        match self.take_what_was_saved() {
            Saved::Nothing => false,
            Saved::Games(_) => {
                self.library_is_read_for_it();
                true
            }
            Saved::Anything => true,
        }
    }

    /// What was saved since this was last asked.
    pub(super) fn take_what_was_saved(&mut self) -> Saved {
        let mut saved = std::mem::replace(&mut self.saved, Saved::Nothing);
        // Results moved to other lists are about games no check named.
        self.moved_unshown |= self.results_moved.load(Ordering::Relaxed);
        if saved != Saved::Nothing && std::mem::take(&mut self.moved_unshown) {
            saved = Saved::Anything;
        }
        if saved == Saved::Anything {
            self.library_is_read_for_it();
        }
        saved
    }

    /// The whole library is read for what was saved here: that read is not a
    /// new reason to look again.
    pub(super) fn library_is_read_for_it(&mut self) {
        self.own_reload = true;
    }

    /// Whether a running pass saved some games since this was last asked: a
    /// page that lists games need not wait for the end of the pass.
    pub(super) fn take_set_saved(&mut self) -> bool {
        std::mem::take(&mut self.set_saved)
    }

    /// Whether saved results were moved to the installed lists since this was
    /// last asked: a page that read them before read "not checked" for games
    /// whose checks were only waiting under an older list id.
    /// A count has finished since this was last asked (once per count).
    pub(super) fn take_count_arrived(&mut self) -> bool {
        std::mem::replace(&mut self.counts_told, self.counts_made) != self.counts_made
    }

    pub(super) fn take_results_moved(&mut self) -> bool {
        let moved = self.results_moved.swap(false, Ordering::Relaxed);
        self.moved_unshown |= moved;
        moved
    }

    /// Whether the early step that carries saved results over should start
    /// now: once per run, when the window is ready.
    pub(super) fn relink_due(&mut self, ready: bool) -> bool {
        let due = ready && !self.relink_started;
        self.relink_started |= due;
        due
    }

    /// Whether the start is still carrying saved results over to the installed
    /// lists: until its count has reported, games can look unchecked that are
    /// only waiting under an older list id. Ends when the count reports or
    /// ends, or after [`CARRY_OVER_WAIT`] with none running.
    pub(super) fn carrying_over(&self) -> bool {
        !self.relink_reported.load(Ordering::Relaxed) && self.born.elapsed() < CARRY_OVER_WAIT
    }

    /// A start whose carry-over has not reported yet (tests start as reported).
    #[cfg(test)]
    pub(super) fn carry_over_running(&self) {
        self.relink_reported.store(false, Ordering::Relaxed);
    }

    /// The flag a count sets when it moved saved results (test seam too).
    #[cfg(test)]
    pub(super) fn results_moved_flag(&self) -> Arc<AtomicBool> {
        self.results_moved.clone()
    }

    /// When the application must look again by itself, with no input: soon
    /// while a pass runs (its messages do not wake the window), and when the
    /// next pass is due. `None` when nothing is pending.
    pub(super) fn wake_after(&self, now: Instant) -> Option<Duration> {
        // A count shows how far it is, and its end, also in a window left alone.
        if self.busy() || self.pausing() || self.counts_receiver.is_some() {
            return Some(WHILE_RUNNING);
        }
        if self.wanted.is_some() {
            return Some(WHILE_RUNNING);
        }
        if !self.runs_by_itself() || self.stopped_for_session {
            // Only the person's own click starts it again.
            return None;
        }
        // A due pass waiting for other work to end is looked at again at the
        // same calm pace, never every frame.
        self.due
            .map(|due| due.saturating_duration_since(now).max(WHILE_RUNNING))
    }

    fn ask(&mut self, at: Instant) {
        self.due = Some(self.due.map_or(at, |due| due.min(at)));
    }

    /// Notes what happened this frame and says whether a pass should start
    /// now. Stops a running pass as soon as other work begins.
    pub(super) fn tick(&mut self, now: Instant, frame: Frame) -> bool {
        // Somebody playing counts as other work: nothing is read meanwhile.
        let frame = Frame {
            others_busy: frame.others_busy || (frame.gaming && !self.allowed_beside()),
            ..frame
        };
        self.others_busy.store(frame.others_busy, Ordering::Relaxed);
        self.watch_the_count(now);
        self.note_library(now, frame);
        if self.busy() {
            if frame.others_busy || !self.pass_is_wanted() {
                self.request_stop();
                self.give_way_to_the_system();
            }
            return false;
        }
        self.waiting_for_other_work =
            (self.due.is_some() || self.wanted.is_some()) && frame.others_busy;
        let due = if self.wanted.is_some() {
            self.system_is_due(now)
        } else {
            self.runs_by_itself()
                && !self.stopped_for_session
                && !self.waits_for_the_plan()
                && self.due.is_some_and(|due| now >= due)
        };
        frame.ready
            && due
            && !frame.others_busy
            && !frame.loading
            // Not before the saved results are on the installed lists: a pass
            // would plan the games that only look unchecked.
            && !self.carrying_over()
    }

    /// Notices that the library was loaded. The second call in one frame finds
    /// nothing new.
    fn note_library(&mut self, now: Instant, frame: Frame) {
        if frame.ready && !self.seen_first_load {
            // The first load is what the first count reads, not a reload.
            self.seen_first_load = true;
            self.ask(now + FIRST_DELAY);
            self.go_on_with_what_was_cut_off(now);
        } else if self.was_loading && !frame.loading && self.seen_first_load {
            // A scan, a catalogue change or another page reloaded the library.
            if !std::mem::take(&mut self.own_reload) {
                let now_key = self.idle_key_now();
                if (self.idle_key.is_some() && self.idle_key == now_key)
                    || (!self.counts_stale
                        && self.counts_receiver.is_none()
                        && self.counted_key.is_some()
                        && self.counted_key == now_key)
                    || (self.counts_receiver.is_some()
                        && !self.counts_stale
                        && self.counting_key.is_some()
                        && self.counting_key == now_key)
                {
                    // Reloaded, but nothing a pass or a count reads has
                    // changed since a pass found nothing left to do, since
                    // the last count or since the running count began: it
                    // is not counted again, and the plans made from it stay.
                    self.was_loading = frame.loading;
                    return;
                }
                self.make_stale();
                self.library_loaded += 1;
                self.idle_key = None;
                self.forget_plans();
                // A person's own work reloads the library again and again:
                // the next pass waits for it to go quiet, not for the first
                // reload.
                // (A pass already due stays due.)
                if !self.due.is_some_and(|due| due <= now) {
                    self.due = Some(now + FIRST_DELAY);
                }
            } else {
                self.make_stale();
            }
        }
        self.was_loading = frame.loading;
    }

    /// The state a pass found nothing to do in, now: the library files, the
    /// catalogue lists seen, storage that came back and whether network
    /// storage is included.
    fn idle_key_now(&self) -> Option<u64> {
        let library = (self.library_state)()?;
        Some(
            library
                .rotate_left(17)
                .wrapping_add(self.lists_changed.wrapping_mul(0x9E37_79B9_7F4A_7C15))
                .wrapping_add(self.storage_returns.wrapping_mul(0xC2B2_AE3D_27D4_EB4F))
                .wrapping_add(u64::from(self.reads_remote()))
                .wrapping_add(u64::from(self.include_local_archives) << 1),
        )
    }

    /// Storage that was away answers again: once the library is read again its
    /// games are counted anew and can be checked.
    pub(super) fn storage_came_back(&mut self) {
        self.storage_returns += 1;
    }

    /// The count shown no longer holds. The place that said so is logged, so
    /// a count that runs again can be told from the reason for it.
    #[track_caller]
    fn make_stale(&mut self) {
        if !self.counts_stale {
            log::info!(
                "the count no longer holds (auto_identify.rs line {})",
                std::panic::Location::caller().line()
            );
        }
        self.counts_stale = true;
    }

    /// Whether a count should start in this frame, and where it puts its plan:
    /// only a count before the first pass is followed by one that has no plan
    /// yet. A library that was just read again is noticed before the plans'
    /// generation is read, or the count's plan would count as made before it.
    pub(super) fn count_due(&mut self, now: Instant, frame: Frame) -> Option<Option<HandOver>> {
        self.note_library(now, frame);
        if !self.counts_wanted(frame) {
            return None;
        }
        self.count_plans =
            self.enabled && !self.pass_began && self.planning_counts < PLANNING_COUNTS;
        Some(self.count_plans.then(|| {
            self.planning_counts += 1;
            let plans = self.plans();
            let generation = super::frame_watch::lock_named(&plans, "the kept plans")
                .map_or(0, |plans| plans.generation);
            (plans, generation)
        }))
    }

    /// The first count of a run looks at every game, and so does planning a
    /// pass: the pass waits those minutes and uses what the count planned.
    /// Only for a count that plans: not for one that began while
    /// identification was off.
    /// A count does not plan for the games `include_remote` adds. One that
    /// failed or was given up is waited for no longer, nor is one that stands
    /// still; its plan is not used if it does arrive after the pass began.
    fn waits_for_the_plan(&self) -> bool {
        self.count_plans
            && self.counts_receiver.is_some()
            && !self.reads_remote()
            // The count plans local archive collections in; without them its
            // plan is not this pass's.
            && self.include_local_archives
            && !self.counts_stand_still
    }

    fn watch_the_count(&mut self, now: Instant) {
        if self.counts_receiver.is_none() {
            return;
        }
        let progress = self.counts_progress.load(Ordering::Relaxed);
        match self.counts_moved {
            Some((seen, since)) if seen == progress => {
                self.counts_stand_still =
                    now.saturating_duration_since(since) >= COUNT_STANDS_STILL;
            }
            _ => {
                self.counts_moved = Some((progress, now));
                self.counts_stand_still = false;
            }
        }
    }

    /// The next pass plans afresh.
    pub(super) fn forget_plans(&self) {
        if let Ok(mut kept) = super::frame_watch::lock_named(&self.plans, "the kept plans") {
            kept.plans = None;
            kept.counted = None;
            kept.generation = kept.generation.wrapping_add(1);
        }
    }

    /// What the other library work is, told every frame before [`Self::tick`].
    pub(super) fn note_other_work(&mut self, what: Option<&'static str>) {
        self.other_work = what;
    }

    /// For the shared list of running work (Activity and the status bar):
    /// identification is due but waits for other library work, and what
    /// that work is. `None` when it is not waiting.
    /// Read by the shared running-work list (MORPHEUS, unlisted_waiting).
    #[allow(dead_code)]
    pub(super) fn waiting_line(&self) -> Option<String> {
        (self.runs_by_itself() && !self.stopped_for_session && self.waiting_for_other_work).then(
            || match (self.held_by_game(), self.other_work) {
                (Some(game), _) if archivefs_core::dat::gaming_guard::is_gaming_mode(game) => {
                    format!("Identifying games waits: {game}")
                }
                (Some(game), _) => {
                    format!("Identifying games waits while {game} is running")
                }
                (None, Some(what)) => format!("Identifying games waits for {what} to finish"),
                (None, None) => "Identifying games waits for other library work to finish".into(),
            },
        )
    }

    /// A fresh "the person stopped it" flag for the pass about to start.
    pub(super) fn person_stop_for_pass(&mut self) -> Arc<AtomicBool> {
        self.person_stop = Arc::default();
        self.person_stop.clone()
    }

    /// The plans kept for the next pass, shared with its worker.
    pub(super) fn plans(&self) -> Arc<Mutex<KeptPlans>> {
        self.plans.clone()
    }

    fn request_stop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts a pass with `job` on a worker. `job` gets the cancel flag and
    /// the shared "other work is running" flag.
    pub(super) fn start_with(
        &mut self,
        job: impl FnOnce(
            &AtomicBool,
            &AtomicBool,
            &dyn Fn(AutoPassProgress),
        ) -> Result<AutoPassReport, String>
        + Send
        + 'static,
    ) {
        if self.busy() {
            return;
        }
        let (sender, receiver): (Sender<Message>, _) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let others = self.others_busy.clone();
        self.receiver = Some(receiver);
        self.cancel = Some(cancel.clone());
        self.due = None;
        self.pass_began = true;
        self.running = Some(Running::default());
        self.whole_pass_begins();
        crate::gui_v2::backend::spawn_worker(move || {
            let progress = sender.clone();
            let result = job(&cancel, &others, &move |p| {
                let _ = progress.send(Message::Progress(p));
            });
            let _ = sender.send(Message::Done(Box::new(result)));
        });
    }

    /// Stops the running pass (its current set is finished and saved, earlier sets stay
    /// saved) and starts no other until EmuWiz is opened again.
    pub(super) fn stop_for_session(&mut self) {
        self.stopped_for_session = true;
        self.stop_system_check();
        self.count_once = false;
        self.person_stop.store(true, Ordering::Relaxed);
        self.request_stop();
        if let Some(cancel) = &self.counts_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Gives a count up while a person's check saves: one of the other pages',
    /// or the check of one system once it runs (not while it still waits).
    pub(super) fn count_gives_way(&mut self, person_is_saving: bool) {
        if person_is_saving || self.person_checks_a_system() {
            self.give_up_the_count_for_a_check();
        }
    }

    /// How many games this pass could not compare, and why most of them.
    fn note_games_without_an_answer(&mut self, report: &AutoPassReport) {
        let mut reasons = std::collections::BTreeMap::<&str, usize>::new();
        for note in report.reports().flat_map(|run| &run.not_checked) {
            *reasons.entry(note.reason.as_str()).or_default() += 1;
        }
        self.totals.no_answer += reasons.values().sum::<usize>();
        if let Some((why, _)) = reasons.iter().max_by_key(|(_, games)| **games) {
            self.no_answer_why = Some(why.trim_end_matches('.').to_string());
        }
    }

    /// The running pass is for a system the person asked for just now.
    fn person_checks_a_system(&self) -> bool {
        self.system_now.is_some() && !self.going_on
    }

    /// A person's check has started: a count under way stops at its next
    /// look at the stop flag and is made again once the check has ended.
    pub(super) fn give_up_the_count_for_a_check(&mut self) {
        if self.counts_receiver.is_some()
            && let Some(cancel) = &self.counts_cancel
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Whether nothing is counted now because of the Pause.
    fn counting_paused(&self) -> bool {
        self.stopped_for_session
            && !(self.count_once && self.wanted.is_none() && self.system_now.is_none())
    }

    /// Paused, but the work under way has not ended yet (it stops at its next
    /// check, within a few seconds).
    pub(super) fn pausing(&self) -> bool {
        self.stopped_for_session
            && self.system_now.is_none()
            && (self.busy() || (self.counts_receiver.is_some() && self.counting_paused()))
    }

    /// Looks for a running game now and then, on a worker: reading about a
    /// process that is stuck can take as long as it is stuck. Until a look
    /// has answered, the last answer stands and no second one is started.
    pub(super) fn look_for_game(
        &mut self,
        now: Instant,
        look: impl FnOnce() -> Option<String> + Send + 'static,
    ) {
        if let Some(receiver) = &self.gaming_look {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(gaming) => {
                    self.gaming_look = None;
                    self.note_gaming(gaming);
                }
                Err(TryRecvError::Disconnected) => self.gaming_look = None,
            }
        }
        if self
            .gaming_checked
            .is_some_and(|at| now.duration_since(at) < GAMING_LOOK)
        {
            return;
        }
        self.gaming_checked = Some(now);
        let (sender, receiver) = mpsc::channel();
        self.gaming_look = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(look());
        });
    }

    /// Notes which game is running. The choice to go on beside one ends with it.
    pub(super) fn note_gaming(&mut self, gaming: Option<String>) {
        self.gaming_known = true;
        if self.beside != gaming {
            self.beside = None;
        }
        self.gaming = gaming;
    }

    /// Whether other background work that is not urgent (the session's
    /// catalogue update) may start: a look for a game has answered, and
    /// nobody is playing, or the person let work run beside this game.
    pub(super) fn free_of_games(&self) -> bool {
        self.gaming_known && (self.gaming.is_none() || self.allowed_beside())
    }

    fn allowed_beside(&self) -> bool {
        self.beside.is_some() && self.beside == self.gaming
    }

    /// The running game that holds identification back, when one does.
    pub(super) fn held_by_game(&self) -> Option<&str> {
        if (self.wanted.is_none() && (!self.runs_by_itself() || self.stopped_for_session))
            || !self.waiting_for_other_work
            || self.allowed_beside()
        {
            return None;
        }
        self.gaming.as_deref()
    }

    /// Whether what holds the background work is gaming mode, switched on by
    /// hand, and not a game that was found.
    pub(super) fn in_gaming_mode(&self) -> bool {
        self.gaming
            .as_deref()
            .is_some_and(archivefs_core::dat::gaming_guard::is_gaming_mode)
    }

    /// The gaming mode switch. Shown at once; the small file that other
    /// programs (and the next look) read is written off this thread.
    pub(super) fn set_gaming_mode(
        &mut self,
        long: Option<archivefs_core::dat::gaming_guard::GamingModeFor>,
        now: Instant,
    ) {
        use archivefs_core::dat::gaming_guard::{gaming_mode_words, set_gaming_mode};
        self.note_gaming(long.map(gaming_mode_words));
        // The next look reads the file; not before it is written.
        self.gaming_checked = Some(now);
        // A test never writes into a data folder.
        if cfg!(test) {
            return;
        }
        crate::gui_v2::backend::spawn_worker(move || {
            let written = archivefs_core::app_dirs::data_dir()
                .map_err(|error| error.to_string())
                .and_then(|data| {
                    set_gaming_mode(&data, long, std::time::SystemTime::now())
                        .map_err(|error| error.to_string())
                });
            if let Err(why) = written {
                log::warn!("gaming mode could not be switched: {why}");
            }
        });
    }

    /// The gaming mode control for the header of every page. Off: one
    /// button that asks for how long. On: what is on, how much longer, what
    /// waits meanwhile, and the way to end it.
    pub(super) fn gaming_mode_control(&mut self, ui: &mut egui::Ui, now: Instant) {
        use archivefs_core::dat::gaming_guard::{NOT_PAUSED, PAUSED_WORK};
        let meanwhile = format!("Waiting meanwhile: {PAUSED_WORK}.\nAs usual: {NOT_PAUSED}.");
        if self.in_gaming_mode() {
            // Right to left in the header: the button first, then what is on.
            if ui
                .button(GAMING_MODE_OFF)
                .on_hover_text("Ends gaming mode. Background work goes on where it stopped.")
                .clicked()
            {
                self.set_gaming_mode(None, now);
                return;
            }
            let on = self.gaming.as_deref().unwrap_or_default();
            let left = on
                .split_once("in ")
                .map(|(_, time)| time.trim_end_matches(')'));
            let text = match left {
                Some(time) => format!("Gaming mode on · {time} left"),
                None => "Gaming mode on".to_string(),
            };
            ui.label(
                egui::RichText::new(text)
                    .strong()
                    .color(egui::Color32::from_rgb(0xf5, 0xc5, 0x42)),
            )
            .on_hover_text(format!("Heavy background work is paused.\n{meanwhile}"));
            return;
        }
        ui.menu_button(GAMING_MODE_ON, |ui| {
            ui.label("Pause heavy background work for:");
            for (label, long) in gaming_mode_choices() {
                if ui.button(label).clicked() {
                    self.set_gaming_mode(Some(long), now);
                    ui.close();
                }
            }
            ui.separator();
            ui.weak(meanwhile.as_str());
        })
        .response
        .on_hover_text(
            "For a game EmuWiz cannot see by itself, such as one on another computer that uses these drives.",
        );
        // Found by EmuWiz itself: said beside the button, short enough for the
        // header. A stream on a busy computer is not called a game.
        if let Some(game) = self.gaming.as_deref().filter(|_| !self.allowed_beside()) {
            let (text, why) = if archivefs_core::dat::gaming_guard::is_busy_stream(game) {
                (
                    PAUSED_BUSY,
                    format!(
                        "Heavy background work waits {}",
                        archivefs_core::dat::gaming_guard::paused_because(game)
                    ),
                )
            } else {
                (
                    PAUSED_GAME,
                    format!("{game} is running, so heavy background work waits."),
                )
            };
            ui.weak(text).on_hover_text(format!("{why}\n{meanwhile}"));
        }
    }

    /// "Identify now anyway": goes on beside the game that is running now.
    pub(super) fn identify_anyway(&mut self, now: Instant) {
        if self.in_gaming_mode() {
            return;
        }
        self.beside = self.gaming.clone();
        self.due = Some(now);
    }

    pub(super) fn resume(&mut self, now: Instant) {
        self.stopped_for_session = false;
        self.count_once = false;
        self.ask(now);
    }

    /// Whether a count should be started now: the library is loaded, nothing
    /// else is reading it, and the last count is out of date.
    /// Records the answer to the person's request, and counts again when a
    /// list was applied or taken back.
    pub(super) fn note_extras_answer(
        &mut self,
        source_id: &str,
        platform: &str,
        answer: Result<String, String>,
    ) {
        if answer.is_ok() {
            self.extras_applied.retain(|(id, _)| id != source_id);
            if !platform.is_empty() {
                self.extras_applied
                    .push((source_id.to_string(), platform.to_string()));
            }
            self.make_stale();
            self.lists_changed += 1;
            // The list belongs to another system now; what was planned with it
            // does not hold, although the lists themselves are the same.
            self.forget_plans();
        }
        self.extras_answer = Some(answer);
    }

    /// The catalogue page says which catalogues are without a system. That
    /// changes at once, for example with Undo; how many of them the games wait
    /// for is known only after the next count.
    pub(super) fn note_lists(&mut self, lists: Option<u64>) {
        let Some(lists) = lists else {
            return;
        };
        let seen = self.lists_seen.replace(lists);
        if seen.is_some_and(|seen| seen != lists) {
            self.lists_changed += 1;
            self.make_stale();
        }
    }

    /// The catalogues changed after the count that is shown began. One from
    /// before this start counts as made with the catalogues as they were then.
    fn lists_outdated(&self) -> bool {
        #[cfg(test)]
        if self.counted_for_test {
            return false;
        }
        let counted = self.lists_counted.map_or(0, |(lists, _)| lists);
        !self.nothing_scanned && counted != self.lists_changed
    }

    /// The catalogues are the same, but the library was loaded again after
    /// that count, or it is from before this start.
    fn lists_last_known(&self) -> bool {
        #[cfg(test)]
        if self.counted_for_test {
            return false;
        }
        let library = self.lists_counted.map(|(_, library)| library);
        !self.nothing_scanned && !self.lists_outdated() && library != Some(self.library_loaded)
    }

    pub(super) fn counts_wanted(&self, frame: Frame) -> bool {
        frame.ready
            && !frame.loading
            && !frame.others_busy
            && (!frame.gaming || self.allowed_beside())
            // The first count of a run never waits for identification, which can
            // take hours; later ones do.
            && (!self.busy() || self.counts.is_none())
            // A check the person asked for is not held up by a count, the
            // first one included. One that only goes on by itself can take
            // hours and must not leave the pages without their numbers.
            && !self.person_checks_a_system()
            && self.counts_receiver.is_none()
            // Paused means nothing is read: Resume counts again.
            && !self.counting_paused()
            && self.counts_stale
    }

    pub(super) fn start_counts(
        &mut self,
        work: impl FnOnce(&AtomicBool) -> Result<CollectionCounts, String> + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.counts_cancel = Some(cancel.clone());
        self.counts_receiver = Some(receiver);
        self.counts_stale = false;
        self.counting_key = self.idle_key_now();
        self.counting_lists = (self.lists_changed, self.library_loaded);
        let progress = Arc::new(AtomicU64::new(0));
        self.counts_progress = progress.clone();
        self.counts_moved = None;
        self.counts_stand_still = false;
        crate::gui_v2::backend::spawn_worker(move || {
            crate::gui_v2::backend::name_this_worker(c"count-games");
            show_progress_in(progress);
            lower_this_thread_priority();
            let _ = sender.send(work(&cancel));
        });
    }

    /// Shows what an earlier run counted, until this one has counted.
    pub(super) fn read_last_count(
        &mut self,
        read: impl FnOnce() -> Option<LastCount> + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.last_count = Some(receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(read());
        });
    }

    pub(super) fn poll_counts(&mut self) {
        if let Some(receiver) = &self.last_count
            && let Ok(last) = receiver.try_recv()
            && self.status_counts.is_none()
        {
            self.status_counts = last;
        }
        let Some(receiver) = self.counts_receiver.as_ref() else {
            return;
        };
        let received = receiver.try_recv();
        // However it ended, the count no longer holds the pages back.
        if !matches!(received, Err(TryRecvError::Empty)) {
            self.relink_reported.store(true, Ordering::Relaxed);
        }
        match received {
            Err(TryRecvError::Empty) => {}
            // Given up for a Pause: what was counted before stays shown.
            Ok(Err(_))
                if self
                    .counts_cancel
                    .as_ref()
                    .is_some_and(|cancel| cancel.load(Ordering::Relaxed)) =>
            {
                self.make_stale();
                self.counts_receiver = None;
            }
            Ok(Ok(counts)) => {
                self.status_counts = Some(LastCount::from_collection(&counts));
                // What a list EmuWiz keeps did is not to be told apart from
                // what the person's own did.
                let own_lists_only = counts.by_system.iter().filter(|(system, _)| {
                    counts.lists_for(system).is_none_or(|lists| !lists.managed)
                });
                let own_lists_only = own_lists_only.map(|(one, part)| (one.clone(), part.clone()));
                self.by_system = Some(Arc::new(own_lists_only.collect()));
                self.tallies = Some(Arc::new(super::identify_games_page::every_tally(&counts)));
                // An update of the catalogues arrived meanwhile: nobody has to ask.
                if counts.catalogues_changed {
                    self.make_stale();
                }
                self.lists_changed += u64::from(counts.catalogues_changed);
                self.lists_counted = Some(self.counting_lists);
                // A library that can be counted has been scanned.
                self.nothing_scanned = false;
                self.counts = Some(counts);
                self.counted_key = self.idle_key_now();
                self.counts_made += 1;
                self.count_once &= self.counts_stale;
                self.counts_error = None;
                self.counts_receiver = None;
            }
            // A save held the library while it was read: not an unreadable library.
            // What was counted before stays shown, as "counting again".
            Ok(Err(error))
                if error.contains(archivefs_core::dat::collection_counts::STILL_BEING_UPDATED) =>
            {
                self.make_stale();
                self.counts_receiver = None;
            }
            Ok(Err(error)) => {
                self.nothing_scanned = is_never_scanned(&error);
                if !self.nothing_scanned {
                    log::warn!("the collection could not be counted: {error}");
                }
                self.counts_error = (!self.nothing_scanned).then_some(error);
                self.count_once &= self.counts_stale;
                self.counts_receiver = None;
            }
            Err(TryRecvError::Disconnected) => {
                self.count_once &= self.counts_stale;
                self.counts_receiver = None;
            }
        }
    }

    /// The collection in plain words: current games only, never old
    /// locations or the several results one game may have.
    pub(super) fn counts_line(&self) -> Option<String> {
        if let Some(counts) = &self.counts {
            let mut text = counts_text(counts);
            if self.counting_paused() && self.counts_stale {
                text.push_str(" Counted before you paused; Resume counts again.");
            }
            if let Some(damaged) = self.choices_damaged() {
                text = format!("{damaged} Counted before that: {text}");
            }
            return Some(text);
        }
        if self.counts_receiver.is_some() && !self.counting_paused() {
            return Some("Counting your collection…".into());
        }
        self.counts_error.as_ref()?;
        Some(self.choices_damaged().unwrap_or(LIBRARY_AWAY).to_string())
    }

    /// The library is there, but the small file with the choices of name is
    /// damaged: what it says itself, with what to do.
    fn choices_damaged(&self) -> Option<&str> {
        use archivefs_core::CHOICES_DAMAGED;
        let error = self.counts_error.as_deref()?;
        error.find(CHOICES_DAMAGED).map(|at| &error[at..])
    }

    /// The collection is being counted right now (the first count or a fresh one). The status bar
    /// and the Activity page say so: work is running even though no job is listed.
    pub(super) fn counting_now(&self) -> bool {
        self.counts_receiver.is_some() && !self.counting_paused()
    }

    /// A count that never finishes, for a page test that needs one running.
    #[cfg(test)]
    pub(super) fn pretend_counting_for_test(
        &mut self,
    ) -> std::sync::mpsc::Sender<Result<CollectionCounts, String>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.counts_receiver = Some(receiver);
        sender
    }

    /// The numbers shown are being counted again.
    pub(super) fn counting_again(&self) -> bool {
        self.counts.is_some()
            && !self.counting_paused()
            && (self.counts_stale || self.counts_receiver.is_some())
    }

    /// Counts again, when the last count could not be made.
    pub(super) fn count_again(&mut self) {
        self.counts_error = None;
        self.make_stale();
    }

    /// Its part of the one status that the catalogue page and Activity show.
    pub(super) fn status_part(&self) -> crate::workflow_status_view::Identification {
        let work = self.running.as_ref().map(|running| Work {
            kind: match running.phase {
                Some(AutoPhase::Recheck) => WorkKind::CheckingSavedResults,
                Some(AutoPhase::FirstMatch) => WorkKind::IdentifyingGames,
                None => WorkKind::Other {
                    what: "Finding out which games to identify".into(),
                },
            },
            done: running.done,
            total: (running.planned > 0).then_some(running.planned),
            at: running.at.clone(),
            can_cancel: true,
            stopping: self.pausing(),
        });
        let hold = if work.is_some() {
            None
        } else if !self.runs_by_itself() {
            Some(HoldReason::SwitchedOff)
        } else if self.stopped_for_session {
            Some(HoldReason::PausedByYou)
        } else if let Some(game) = self.held_by_game() {
            Some(HoldReason::GameRunning { game: game.into() })
        } else if let Some(why) = &self.problem {
            Some(HoldReason::TriesAgain { why: why.clone() })
        } else if self.waiting_for_other_work {
            Some(HoldReason::OtherLibraryWork)
        } else {
            None
        };
        let last = self.status_counts.clone();
        // Nothing is counted while paused, so nothing is on its way.
        let updating = !self.counting_paused()
            && !self.nothing_scanned
            && (self.counts.is_none() || self.counts_stale || self.counts_receiver.is_some());
        let waits_for_game = updating
            && self.counts_receiver.is_none()
            && self.gaming.is_some()
            && !self.allowed_beside();
        crate::workflow_status_view::Identification {
            work,
            hold,
            // Without a library there is nothing to count, and that is known.
            games: if self.nothing_scanned {
                Some(GameCounts::default())
            } else {
                last.as_ref().map(|last| GameCounts {
                    checked_now: self.totals.read,
                    verified_now: self.totals.verified,
                    ..last.games.clone()
                })
            },
            updating: updating && !waits_for_game,
            count_at: self.counts_receiver.is_some().then(|| {
                if self.counts_stand_still {
                    CountAt::StandsStill
                } else {
                    CountAt::LookedAt(self.counts_progress.load(Ordering::Relaxed))
                }
            }),
            waits_for_game,
            last_known: self.counts.is_none() && last.is_some() && !self.nothing_scanned,
            lists_outdated: self.lists_outdated(),
            lists_last_known: self.lists_last_known(),
            change: last.as_ref().and_then(|last| last.change),
            systems_without_catalogue: last
                .map(|last| last.systems_without_catalogue)
                .unwrap_or_default(),
            by_system: self.by_system.clone(),
            tallies: self.tallies.clone(),
            unreadable: self.counts_error.is_some(),
            library: self.library_numbers,
        }
    }

    /// The count set for a test is an old one from now on: of other
    /// catalogues, or only of the library before it was loaded again.
    #[cfg(test)]
    pub(super) fn count_is_old_for_test(&mut self, other_catalogues: bool) {
        self.counted_for_test = false;
        // The page may have opened its list after the count was set.
        self.lists_counted = Some((self.lists_changed, self.library_loaded));
        self.lists_changed += u64::from(other_catalogues);
        self.library_loaded += 1;
    }

    #[cfg(test)]
    pub(super) fn last_count_for_test(&mut self, last: Option<LastCount>) {
        self.status_counts = last;
    }

    #[cfg(test)]
    pub(super) fn games_wait_for_a_catalogue_for_test(&mut self, systems: &[&str]) {
        use archivefs_core::dat::workflow_status::SystemWithoutCatalogue;
        let waits = |system: &&str| SystemWithoutCatalogue {
            system: (*system).into(),
            games: 3,
            ..Default::default()
        };
        self.counted_for_test = true;
        self.lists_counted = Some((self.lists_changed, self.library_loaded));
        self.status_counts = Some(LastCount {
            systems_without_catalogue: systems.iter().map(waits).collect(),
            ..Default::default()
        });
    }

    pub(super) fn set_enabled(&mut self, enabled: bool, now: Instant) {
        self.enabled = enabled;
        if let Ok(mut kept) = super::frame_watch::lock_named(&self.plans, "the kept plans") {
            kept.counted_unwanted = !enabled;
            if !enabled {
                kept.counted = None;
            }
        }
        if enabled {
            self.ask(now);
        } else if self.going_on {
            // It was never asked for in this session.
            self.stop_system_check();
        } else if self.system_now.is_none() && self.whole.is_none() {
            // A check the person asked for goes on.
            self.request_stop();
        }
    }

    /// The standing opt-in for network and archive-mounted storage. Plans
    /// made without it are dropped, so the next pass includes (or leaves out)
    /// those games; results already saved are kept and never read again.
    /// The local archive collections setting changed: plans made with the
    /// other choice are dropped, and a pass is asked for when it was
    /// switched on (a running one is stopped when it was switched off).
    pub(super) fn set_include_local_archives(&mut self, include: bool, now: Instant) {
        if self.include_local_archives == include {
            return;
        }
        self.include_local_archives = include;
        self.forget_plans();
        self.make_stale();
        if include && self.enabled {
            self.ask(now);
        } else if !include {
            self.request_stop();
        }
    }

    pub(super) fn set_include_remote(&mut self, include: bool, now: Instant) {
        if self.include_remote == include {
            return;
        }
        self.include_remote = include;
        self.forget_plans();
        self.make_stale();
        if include && self.enabled {
            self.ask(now);
        } else if !include {
            self.request_stop();
        }
    }

    pub(super) fn poll(&mut self, now: Instant) {
        loop {
            let message = match self.receiver.as_ref().map(Receiver::try_recv) {
                Some(Ok(message)) => message,
                Some(Err(TryRecvError::Empty)) | None => return,
                Some(Err(TryRecvError::Disconnected)) => {
                    // Finished sets are in the library whatever happened.
                    self.saved = Saved::Anything;
                    self.finish(
                        now,
                        Err("the background worker stopped unexpectedly".into()),
                    );
                    return;
                }
            };
            match message {
                Message::Progress(AutoPassProgress::Phase { phase, games }) => {
                    if let Some(running) = &mut self.running {
                        *running = Running {
                            phase: Some(phase),
                            planned: games,
                            done: 0,
                            at: None,
                        };
                    }
                }
                Message::Progress(AutoPassProgress::Run(ReauditProgress::SetStarted {
                    platform,
                    ..
                })) => {
                    if let Some(running) = &mut self.running {
                        running.at = Some(platform);
                    }
                }
                Message::Progress(AutoPassProgress::Run(ReauditProgress::SetSaved {
                    verified,
                    no_match,
                    ambiguous,
                    not_checked,
                })) => {
                    self.whole_saved(verified, no_match, ambiguous, not_checked);
                    self.set_saved |= verified + no_match + ambiguous + not_checked > 0;
                    if let Some(running) = &mut self.running {
                        running.done += verified + no_match + ambiguous + not_checked;
                    }
                }
                Message::Progress(AutoPassProgress::Planned { left }) => self.whole_planned(left),
                Message::Progress(AutoPassProgress::GamesSaved(games)) => {
                    self.saved.add(games);
                    self.games_named = true;
                }
                Message::Progress(_) => {}
                Message::Done(result) => {
                    self.finish(now, *result);
                    return;
                }
            }
        }
    }

    fn finish(&mut self, now: Instant, result: Result<AutoPassReport, String>) {
        // Finished, stopped or failed: a pass leaves much free memory behind.
        super::free_later::hand_back_soon();
        let named = std::mem::take(&mut self.games_named);
        self.receiver = None;
        self.cancel = None;
        self.running = None;
        if let Some(system) = self.system_now.take() {
            self.finish_system(now, system, named, result);
            return;
        }
        let some_saved = named || self.saved == Saved::Anything;
        match result {
            Ok(report) => {
                self.nothing_scanned = false;
                self.problem = None;
                self.problem_details = None;
                if let Some(backup) = &report.backup_taken {
                    self.backup_taken = Some(backup.backup_path.clone());
                }
                if report.saved() > 0 && !named {
                    self.saved.add(report.games_saved());
                } else if report.titles_read > 0 && self.saved == Saved::Nothing {
                    self.saved = Saved::Games(Vec::new());
                }
                // An update is no game of its own: every total can change.
                if report.switch_contents_read > 0 {
                    self.saved = Saved::Anything;
                }
                if report.saved() > 0
                    || report.catalogues_changed
                    || report.switch_contents_read > 0
                {
                    self.make_stale();
                }
                self.lists_changed += u64::from(report.catalogues_changed);
                self.totals.read += report.read();
                self.totals.verified += report.verified();
                self.totals.no_match += report.no_match();
                self.totals.need_choice += report.need_choice();
                self.note_games_without_an_answer(&report);
                self.up_to_date = false;
                let slow = report.storage_slow();
                self.slow_storage = (slow > 0).then_some(slow);
                self.slow_backoff = if slow > 0 {
                    self.slow_backoff
                        .after(archivefs_core::storage_state::StorageState::TimedOut)
                } else {
                    Default::default()
                };
                match &report.held {
                    // A drive that did not answer is not asked again at once:
                    // the wait grows (5 s doubling to 2 min) while it stays slow.
                    None if report.more_to_do() && slow > 0 => {
                        self.ask(now + self.slow_backoff.wait())
                    }
                    None if report.more_to_do() => self.ask(now + NEXT_PASS),
                    None => {
                        self.up_to_date = true;
                        self.whole_library_ends(report.retry_later);
                        self.idle_key = self.idle_key_now();
                    }
                    Some(AutoPassHeld::Busy | AutoPassHeld::Cancelled) => {
                        // Other work, a switch-off or a stop: look again later
                        // (tick never starts while switched off or stopped).
                        self.ask(now + AFTER_OTHER_WORK);
                    }
                    Some(AutoPassHeld::Backup(why)) => {
                        self.problem = Some(format!(
                            "a library backup is needed before results are saved and it could not be made ({why}). Nothing was read or saved"
                        ));
                        self.ask(now + AFTER_REFUSAL);
                    }
                    Some(AutoPassHeld::Failed(why)) => {
                        self.problem = Some(format!(
                            "the last run could not go on because {why}. Results saved before that are kept"
                        ));
                        self.problem_details = None;
                        self.ask(now + AFTER_REFUSAL);
                    }
                    Some(AutoPassHeld::Gate(why)) => {
                        // A reason already in plain words is shown as it is; the
                        // operating-system wording is replaced, and kept under
                        // Advanced.
                        match gate_plain_text(why) {
                            Some(plain) => {
                                self.problem = Some(plain);
                                self.problem_details = Some(why.clone());
                            }
                            None => {
                                self.problem = Some(why.clone());
                                self.problem_details = None;
                            }
                        }
                        // A closed gate is looked at again soon: the look is
                        // cheap, a closed gate is never remembered, and it
                        // opens as soon as the other program is gone.
                        self.ask(now + AFTER_OTHER_WORK);
                    }
                }
            }
            Err(error) => {
                if some_saved {
                    self.make_stale();
                    self.forget_plans();
                }
                self.nothing_scanned = is_never_scanned(&error);
                if self.nothing_scanned {
                    // No library: nothing to go on with.
                    self.whole_changed |= self.whole.take().is_some();
                }
                self.problem = (!self.nothing_scanned).then_some(error);
                self.problem_details = None;
                self.ask(now + AFTER_REFUSAL);
            }
        }
    }

    pub(super) fn status_line(&self) -> String {
        let totals = |t: &Totals| {
            let mut said = format!(
                "{} verified, {} in no installed catalogue, {} need a choice",
                count(t.verified),
                count(t.no_match),
                count(t.need_choice)
            );
            if t.no_answer > 0 {
                said += &format!(", {} could not be compared", count(t.no_answer));
                if let Some(why) = &self.no_answer_why {
                    said += &format!(" ({why})");
                }
            }
            said
        };
        if let (Some(system), Some(running)) = (&self.system_now, &self.running) {
            if self.going_on {
                return format!(
                    "Going on with {}, which was being checked when EmuWiz last closed: {} of the {} games left. What was checked before is kept.",
                    archivefs_core::platform::display_name_for(system),
                    count(running.done),
                    count(running.planned)
                );
            }
            return format!(
                "Checking {} because you asked: {} of {}.",
                archivefs_core::platform::display_name_for(system),
                count(running.done),
                count(running.planned)
            );
        }
        if !self.runs_by_itself() {
            return "Off. Games are only checked when you ask (Check Games below).".into();
        }
        if self.pausing() {
            return "Pausing… it stops in a moment. Finished results are kept.".into();
        }
        if let Some(running) = &self.running {
            let what = match running.phase {
                Some(AutoPhase::Recheck) => "Checking saved results again",
                Some(AutoPhase::FirstMatch) => "Identifying games not checked before",
                None => "Getting ready",
            };
            let of = if running.planned > 0 {
                format!(": {} of {}", count(running.done), count(running.planned))
            } else {
                String::new()
            };
            // Which system and why (owner, r14): the systems expected to give
            // the most names for the least reading are checked first.
            let why = match (&running.phase, &running.at) {
                (Some(AutoPhase::FirstMatch), Some(system)) => format!(
                    " Checking {system} now: the systems likely to give the most names for the least reading go first."
                ),
                _ => String::new(),
            };
            return format!(
                "{what}{of}.{why} Runs at low priority and pauses for anything else you do. This session: {}.",
                totals(&self.totals)
            );
        }
        if self.stopped_for_session {
            return "Paused. Finished results are kept; Resume carries on with the games that are left. It also starts again by itself the next time EmuWiz opens.".into();
        }
        if let Some(problem) = &self.problem {
            return format!("Waiting to try again: {problem}");
        }
        if self.nothing_scanned {
            return NOTHING_SCANNED_SUMMARY.into();
        }
        if self.waiting_for_other_work {
            if let Some(game) = self.held_by_game() {
                return format!(
                    "Paused {}",
                    archivefs_core::dat::gaming_guard::paused_because(game)
                );
            }
            if let Some(what) = self.other_work {
                return format!(
                    "Waiting for {what} to finish: nothing can be checked while it runs. It carries on by itself when that is done."
                );
            }
            return "Paused while you work on your library. It carries on by itself when that is done.".into();
        }
        let backup = self
            .backup_taken
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| {
                format!(
                    " A verified library backup was taken first: {}.",
                    name.to_string_lossy()
                )
            })
            .unwrap_or_default();
        // Nothing more to read now, but some games still wait: not "up to date".
        let waiting = (self.counts.as_ref().filter(|_| !self.counts_stale)).map_or(0, |counts| {
            counts.all.ready_to_check
                + counts.all.tried_again_later
                + counts.all.needs_checking_again
        });
        if self.up_to_date && waiting > 0 {
            return format!(
                "Done for now: {} games that could not be settled yet are tried again later. This session: {}.{backup}",
                count(waiting),
                totals(&self.totals)
            );
        }
        if self.up_to_date {
            return format!(
                "Up to date: every game EmuWiz can check on local storage has a current result. This session: {}.{backup}",
                totals(&self.totals)
            );
        }
        if let Some(slow) = self.slow_storage
            && self.due.is_some()
        {
            return format!(
                "Waiting a little: {} games were on a drive that did not answer in time (it may be asleep or busy). Nothing is marked missing; they are tried again later, with longer waits while the drive stays slow. This session: {}.",
                count(slow),
                totals(&self.totals)
            );
        }
        if let Some(system) = self.wanted.as_deref().filter(|_| self.going_on) {
            return format!(
                "Going on with {} in a moment: its check was cut off when EmuWiz last closed.",
                archivefs_core::platform::display_name_for(system)
            );
        }
        if self.due.is_some() && self.waits_for_the_plan() {
            return "Counting your games first: EmuWiz looks at every game's file once, which can take several minutes on a slow or busy drive. Checking starts by itself right after that.".into();
        }
        "Starts shortly after the library loads.".into()
    }

    /// The card's controls. Returns the new setting when the person changed it.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, now: Instant) -> Option<bool> {
        // One quiet line: it works by itself, so it should not push the
        // platform list down the page.
        let mut changed = None;
        ui.horizontal_wrapped(|ui| {
            let mut enabled = self.enabled;
            if ui.checkbox(&mut enabled, TOGGLE).changed() {
                self.set_enabled(enabled, now);
                changed = Some(enabled);
            }
            if self.enabled {
                if self.pausing() {
                    ui.add_enabled(false, egui::Button::new("Pausing…").small());
                } else if self.busy() {
                    if ui.small_button("Pause").clicked() {
                        self.stop_for_session();
                    }
                } else if self.stopped_for_session && ui.small_button("Resume").clicked() {
                    self.resume(now);
                } else if self.in_gaming_mode() {
                    // Never "Identify now anyway" here: the person said so.
                } else if self.held_by_game().is_some()
                    && ui
                        .small_button(ANYWAY)
                        .on_hover_text(
                            "Runs beside your game at the lowest priority. The game may load more slowly if both use the same drive.",
                        )
                        .clicked()
                {
                    self.identify_anyway(now);
                }
            }
            ui.weak(self.status_line());
        });
        let last = self.status_counts.as_ref().map(|last| &last.games);
        let verified = self
            .library_numbers
            .sentence(last.map(|games| (games.verified, games.games)));
        if let Some(verified) = &verified {
            ui.label(verified);
        }
        if let Some(line) = self.counts_line() {
            if self.counts.is_some() && verified.is_some() {
                egui::CollapsingHeader::new("What about the others?")
                    .id_salt("identify-parts")
                    .default_open(cfg!(test))
                    .show(ui, |ui| ui.weak(line));
            } else {
                ui.weak(line);
            }
        }
        if self.enabled && self.whole.is_none() && self.show_remote_offer(ui, now) {
            changed = Some(self.enabled);
        }
        if let Some(counts) = &self.counts {
            for proposal in &counts.extras {
                if self
                    .extras_applied
                    .iter()
                    .any(|(id, _)| *id == proposal.source_id)
                {
                    continue;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} more games match \"{}\", a list you have installed that is not used for {} yet. Using it names those games from that list; nothing else changes and you can take it back.",
                        count(proposal.games),
                        proposal.list_name,
                        proposal.platform
                    ));
                    if ui
                        .small_button(format!("Use it for {}", proposal.platform))
                        .clicked()
                    {
                        self.extras_request =
                            Some((proposal.source_id.clone(), proposal.platform.clone()));
                    }
                });
            }
            for (id, platform) in self.extras_applied.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!(
                        "A list is used for {platform} because you chose it."
                    ));
                    if ui.small_button("Stop using it").clicked() {
                        self.extras_request = Some((id.clone(), String::new()));
                    }
                });
            }
            if let Some(answer) = &self.extras_answer {
                match answer {
                    Ok(text) => ui.weak(text),
                    Err(text) => ui.colored_label(ui.visuals().warn_fg_color, text),
                };
            }
            let lines = system_lines(counts);
            if !lines.is_empty() {
                ui.collapsing("Why some games are not verified yet, by system", |ui| {
                    for line in &lines {
                        ui.weak(line);
                    }
                });
            }
        }
        if let Some(details) = &self.problem_details {
            ui.collapsing("Advanced: technical details", |ui| {
                ui.label(details);
            });
        }
        changed
    }
}

/// The games waiting only because they are on network or archive-mounted
/// storage (a catalogue lists their kind, so reading them can verify them).
pub(super) fn remote_waiting(counts: &CollectionCounts) -> usize {
    counts
        .all
        .waiting
        .get(&WaitingFor::NetworkStorage)
        .copied()
        .unwrap_or(0)
}

/// The plain wording of the standing opt-in.
pub(super) fn remote_offer_text(games: usize, on: bool) -> String {
    if on {
        format!(
            "On: games on network storage and archive mounts are identified in the background too, only when EmuWiz is idle, one drive at a time and at low priority. Results already saved are not read again, and a match that is only probable is never made verified. {} still waiting.",
            count(games)
        )
    } else {
        format!(
            "{} games on network storage or archive mounts are only read when you ask. Games whose kind no catalogue lists are not counted here: reading them could not verify them.",
            count(games)
        )
    }
}

impl State {
    /// The same stored choice, in Settings: always shown, in plain words.
    /// Returns whether it changed.
    pub(super) fn show_remote_setting(&mut self, ui: &mut egui::Ui, now: Instant) -> bool {
        let mut include = self.include_remote;
        let mut changed = false;
        if ui.checkbox(&mut include, REMOTE_TOGGLE).changed() {
            self.set_include_remote(include, now);
            changed = true;
        }
        ui.weak(remote_offer_text(
            self.counts.as_ref().map_or(0, remote_waiting),
            self.include_remote,
        ));
        ui.weak("Off by default. You can pause or stop it any time from Activity.");
        let mut local = self.include_local_archives;
        if ui.checkbox(&mut local, LOCAL_ARCHIVES_TOGGLE).changed() {
            self.set_include_local_archives(local, now);
            changed = true;
        }
        ui.weak("On by default. Archive collections mounted from archives on this computer's own drives are read like other local games: slowly, in the background, and never changed.");
        changed
    }

    /// The one-time offer / standing setting. Returns whether it changed.
    fn show_remote_offer(&mut self, ui: &mut egui::Ui, now: Instant) -> bool {
        let games = self.counts.as_ref().map_or(0, remote_waiting);
        if games == 0 && !self.include_remote {
            return false;
        }
        let mut include = self.include_remote;
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut include, REMOTE_TOGGLE).changed() {
                self.set_include_remote(include, now);
                changed = true;
            }
            ui.weak(remote_offer_text(games, self.include_remote));
        });
        changed
    }
}

/// The plain sentence for a closed journal-writer gate. The gate's own wording
/// names a process and an operating-system error, which belongs under Advanced.
fn gate_plain_text(why: &str) -> Option<String> {
    use archivefs_core::dat::rename_apply::writer_gate::{
        HIDDEN_WRITER_RUNNING, OLDER_WRITER_RUNNING,
    };
    if why.contains(HIDDEN_WRITER_RUNNING)
        || (why.contains(OLDER_WRITER_RUNNING) && why.contains("(PID "))
    {
        return Some(format!(
            "Another copy of EmuWiz seems to be running{}. Close that EmuWiz window or terminal copy, then try again. Nothing was changed.",
            running_process_words(why)
        ));
    }
    why.contains("cannot inspect running process").then(|| {
        "EmuWiz cannot check whether another copy of it is running from here (this often happens inside a restricted test sandbox). It is waiting rather than risk your library. Nothing was changed.".to_string()
    })
}

/// " (process 123, named emuwiz)" for the first process the gate's own wording
/// names ("PID 123"), so the person can find the copy that is in the way. The
/// name is read from the live process table when it is still readable.
fn running_process_words(why: &str) -> String {
    let Some(rest) = why.split("PID ").nth(1) else {
        return String::new();
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(pid) = digits.parse::<u32>() else {
        return String::new();
    };
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(name) if !name.trim().is_empty() => {
            format!(" (process {pid}, named {})", name.trim())
        }
        _ => format!(" (process {pid})"),
    }
}

/// One plain sentence of the counts, each game in exactly one part.
pub(super) fn counts_text(c: &CollectionCounts) -> String {
    let a = &c.all;
    let verified = a.verified.saturating_sub(a.verified_unconfirmed);
    let mut parts = vec![format!("{} verified", count(verified))];
    if a.verified_unconfirmed > 0 {
        parts.push(format!(
            "{} matched before, on storage that cannot show whether the file changed since",
            count(a.verified_unconfirmed)
        ));
    }
    if a.verified_by_older > 0 {
        parts.push(format!(
            "{} of these by an earlier revision of their catalogue, to be checked again",
            count(a.verified_by_older)
        ));
    }
    if a.arcade_sets_checked > 0 {
        parts.push(format!(
            "{} arcade sets checked",
            count(a.arcade_sets_checked)
        ));
    }
    let (no_match, unsettled) = c.compared_with_special_lists();
    if a.checked_no_match > no_match {
        parts.push(format!(
            "{} checked, no catalogue entry",
            count(a.checked_no_match - no_match)
        ));
    }
    if a.checked_unsettled > unsettled {
        parts.push(format!(
            "{} checked but not settled",
            count(a.checked_unsettled - unsettled)
        ));
    }
    if no_match + unsettled > 0 {
        parts.push(format!(
            "{} checked with special lists only, no normal game list yet",
            count(no_match + unsettled)
        ));
    }
    if a.needs_choice > 0 {
        parts.push(format!("{} need your choice", count(a.needs_choice)));
    }
    if a.needs_checking_again > 0 {
        parts.push(format!(
            "{} checked before, to be checked again",
            count(a.needs_checking_again)
        ));
    }
    if a.ready_to_check > 0 {
        parts.push(format!(
            "{} awaiting first check, ready",
            count(a.ready_to_check)
        ));
    }
    if a.tried_again_later > 0 {
        parts.push(format!(
            "{} awaiting first check, tried again by itself",
            count(a.tried_again_later)
        ));
    }
    for (why, n) in &a.waiting {
        let why = match why {
            WaitingFor::SystemKnown => "system not known yet",
            WaitingFor::Catalogue => {
                "no catalogue available for this kind of game, nothing is read"
            }
            WaitingFor::KindNotListed => {
                "no installed catalogue covers this kind of file, nothing is read"
            }
            WaitingFor::FileAccess => "file not reachable now",
            WaitingFor::NetworkStorage => {
                "on network storage or an archive mount, read only when you opt in below or ask"
            }
        };
        parts.push(format!("{} waiting ({why})", count(*n)));
    }
    if a.unplaced > 0 {
        parts.push(format!("{} not placed", count(a.unplaced)));
    }
    if c.installed_games > 0 {
        parts.push(archivefs_core::dat::workflow_status::installed_games(
            c.installed_games,
        ));
    }
    let history = if c.historical_records > 0 {
        format!(
            " {} old locations kept from renames and moves are not counted.",
            count(c.historical_records)
        )
    } else {
        String::new()
    };
    let moved = if a.file_moved > 0 {
        format!(
            " {} old locations, file moved, are not counted either; Clean Up Library can tidy these.",
            count(a.file_moved)
        )
    } else {
        String::new()
    };
    format!(
        "Your collection: {} current games{}: {}.{history}{moved}",
        count(a.current_games.saturating_sub(a.file_moved) + c.installed_games),
        archivefs_core::dat::workflow_status::plus_updates_and_dlc(
            c.updates_and_dlc.saturating_sub(c.updates_and_dlc_missing)
        ),
        parts.join(", ")
    )
}

/// One line per system that still has games without a result, saying why
/// and what to do. Systems fully settled are left out.
pub(super) fn system_lines(c: &CollectionCounts) -> Vec<String> {
    let mut lines: Vec<(usize, String)> = Vec::new();
    for (system, b) in &c.by_system {
        let open = b.unchecked() + b.checked_unsettled;
        if open == 0 {
            continue;
        }
        let mut why: Vec<String> = Vec::new();
        if b.ready_to_check > 0 {
            why.push(format!(
                "{} queued for automatic checking",
                count(b.ready_to_check)
            ));
        }
        if b.tried_again_later > 0 {
            why.push(format!(
                "{} awaiting first check, tried again by itself",
                count(b.tried_again_later)
            ));
        }
        if let Some(n) = b.waiting.get(&WaitingFor::Catalogue) {
            why.push(format!(
                "{} have no catalogue available for their system or kind of file: import one under Sources and Providers (nothing is read until one lists them)",
                count(*n)
            ));
        }
        if let Some(n) = b.waiting.get(&WaitingFor::KindNotListed) {
            why.push(format!(
                "{} are of a kind of file none of the installed catalogues covers: another list can change that, another check cannot",
                count(*n)
            ));
        }
        if let Some(n) = b.waiting.get(&WaitingFor::SystemKnown) {
            why.push(format!("{} need their system set", count(*n)));
        }
        if let Some(n) = b.waiting.get(&WaitingFor::FileAccess) {
            why.push(format!("{} not reachable now", count(*n)));
        }
        if let Some(n) = b.waiting.get(&WaitingFor::NetworkStorage) {
            why.push(format!(
                "{} on network or archive-mounted storage, read only when you opt in or ask",
                count(*n)
            ));
        }
        if b.needs_checking_again > 0 {
            why.push(format!(
                "{} checked before, to be checked again",
                count(b.needs_checking_again)
            ));
        }
        for (reason, n) in &b.unsettled_reasons {
            why.push(format!("{} checked but not settled: {reason}", count(*n)));
        }
        let compared = b.checked_no_match + b.checked_unsettled > 0;
        if compared && c.lists_for(system).is_some_and(|lists| !lists.normal) {
            why.push("no normal game list is in use yet".into());
        }
        lines.push((open, format!("{system}: {}.", why.join("; "))));
    }
    lines.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    lines.into_iter().map(|(_, line)| line).take(12).collect()
}

/// Said when the library cannot be read. It is counted again as soon as the
/// library loads; the technical reason is in the log.
const LIBRARY_AWAY: &str = "EmuWiz cannot count your games right now, because your library cannot be read. It may still be checking or repairing it. The games are counted by themselves when it is back.";

/// What is said while the profile has not scanned a game folder.
pub(super) const NOTHING_SCANNED_SUMMARY: &str =
    "Nothing is scanned yet. This starts by itself once you add a game folder and scan it.";

/// True when `error` is only "there is no library database" and nothing
/// suggests a library ever existed: a profile that has not scanned yet. Any
/// other error, or a library that may have gone missing, stays an error.
fn is_never_scanned(error: &str) -> bool {
    archivefs_core::default_database_path().is_ok_and(|path| never_scanned_at(error, &path))
}

fn never_scanned_at(error: &str, database: &std::path::Path) -> bool {
    error.contains("library database does not exist")
        && archivefs_core::library_absence(database) == archivefs_core::LibraryAbsence::NeverCreated
}

fn count(n: usize) -> String {
    super::job_card::count(n as u64)
}

/// The real pass: the person's library, catalogues and trusted roots, the
/// journal-writer gate, on a worker thread at the lowest priority.
/// A key for the library's files as they are now: size and change time of the
/// database and its write-ahead log. Any write by anyone changes it; `None`
/// when it cannot be read, which is never taken as "unchanged".
/// Moves saved results to the installed lists with the same content (see
/// [`archivefs_core::dat::reaudit::relink_saved_results`]); logs what it did,
/// tells the pages when results moved and that it has reported. Reads no game
/// and hashes no list that is already known by its saved digest.
fn carry_results_over(
    database: &std::path::Path,
    inputs: archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    results_moved: &AtomicBool,
    reported: &AtomicBool,
) {
    let started = Instant::now();
    let systems = archivefs_core::dat::reaudit::systems_of_lists(inputs.local_registry);
    let configured = archivefs_core::dat::configured_catalogues::configured_catalogues(inputs);
    // Once per set of installed lists (r13): the start and the first count
    // both come here, and with the same lists the second finds nothing to
    // move (results EmuWiz saves are always under an installed list's id).
    // A list installed, removed or replaced while EmuWiz runs changes the
    // key, so its results are still carried over at the next count.
    let key = lists_key(database, &configured, &systems);
    if CARRIED_FOR.lock().is_ok_and(|done| *done == Some(key)) {
        log::info!("saved results: already carried over for these lists in this session");
        reported.store(true, Ordering::Relaxed);
        return;
    }
    // Two starters (this step and a count) may meet: the one that finds the
    // library held by the other's transaction asks again after it has ended,
    // and says nothing is carried over only once it really was or could not be.
    let mut tries = 0;
    loop {
        tries += 1;
        match archivefs_core::dat::reaudit::relink_saved_results(database, &configured, &systems) {
            Ok(report) => {
                if !report.incomplete
                    && let Ok(mut done) = CARRIED_FOR.lock()
                {
                    *done = Some(key);
                }
                if report.relinked > 0 || report.left() > 0 {
                    log::info!(
                        "saved results across a list update: {} ({:.1} s)",
                        report.line(),
                        started.elapsed().as_secs_f64()
                    );
                }
                // A page that already read them reads them again.
                if report.relinked > 0 {
                    results_moved.store(true, Ordering::Relaxed);
                }
                break;
            }
            Err(error) if tries < 3 => {
                log::info!("saved results were not carried over yet ({error}); asking again");
                std::thread::sleep(Duration::from_secs(3));
            }
            Err(error) => {
                log::warn!("saved results were not carried over: {error}");
                break;
            }
        }
    }
    reported.store(true, Ordering::Relaxed);
}

/// The installed lists (and the library) the saved results were last carried
/// over for in this session.
static CARRIED_FOR: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);

/// A key for the library and its installed lists: the library file itself
/// (a library restored from a backup is another file) and each list's id,
/// content digest and place. Any list installed, removed or replaced changes
/// it; the library's own writes do not.
fn lists_key(
    database: &std::path::Path,
    configured: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    systems: &std::collections::HashMap<String, String>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut lists: Vec<_> = configured
        .values()
        .map(|list| (&list.source_id, &list.sha256, &list.revision, &list.path))
        .collect();
    lists.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    database.hash(&mut hasher);
    std::fs::metadata(database)
        .ok()
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            (m.dev(), m.ino())
        })
        .hash(&mut hasher);
    lists.hash(&mut hasher);
    // What a list without a system kept marked can be settled once it has one.
    let mut systems: Vec<_> = systems.iter().collect();
    systems.sort();
    systems.hash(&mut hasher);
    hasher.finish()
}

fn library_state_now() -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let database = archivefs_core::default_database_path().ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in ["", "-wal"] {
        let mut path = database.clone().into_os_string();
        path.push(name);
        match std::fs::metadata(std::path::PathBuf::from(path)) {
            Ok(m) => (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
                .hash(&mut hasher),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !name.is_empty() => {
                0u8.hash(&mut hasher)
            }
            Err(_) => return None,
        }
    }
    Some(hasher.finish())
}

fn last_count_path() -> Option<std::path::PathBuf> {
    archivefs_core::app_dirs::data_path("last_game_count.json").ok()
}

/// Where the state of the library is kept that the saved count belongs to.
fn last_count_stamp_path() -> Option<std::path::PathBuf> {
    archivefs_core::app_dirs::data_path("last_game_count.state").ok()
}

/// Written when a count ends: the figure is true for exactly this state of the
/// library.
fn save_last_count(counts: &CollectionCounts) {
    if let (Some(path), Some(stamp)) = (last_count_path(), last_count_stamp_path()) {
        save_last_count_at(counts, &path, &stamp, library_state_now());
    }
}

fn save_last_count_at(
    counts: &CollectionCounts,
    path: &std::path::Path,
    stamp: &std::path::Path,
    state: Option<u64>,
) {
    // The old figure's stamp first goes: a count that cannot be stamped is not
    // kept for the next start.
    let _ = std::fs::remove_file(stamp);
    if LastCount::from_collection(counts).save(path).is_ok()
        && let Some(state) = state
    {
        let _ = std::fs::write(stamp, state.to_string());
    }
}

/// The saved figure, only when the library is exactly as it was when that
/// count ended. After anything wrote to the library since (a relink of the
/// results, a pass, a scan) it is not shown: the page says it is counting
/// rather than a figure that may be false.
fn load_last_count() -> Option<LastCount> {
    load_last_count_at(
        &last_count_path()?,
        &last_count_stamp_path()?,
        library_state_now(),
    )
}

fn load_last_count_at(
    path: &std::path::Path,
    stamp: &std::path::Path,
    state: Option<u64>,
) -> Option<LastCount> {
    let saved = std::fs::read_to_string(stamp).ok()?;
    (saved.trim() == state?.to_string()).then_some(())?;
    LastCount::load(path)
}

/// Which games a pass is for.
struct Reach {
    include_remote: bool,
    include_local_archives: bool,
    /// The system the person asked for; `None`: every system.
    system: Option<String>,
}

fn production_pass(
    cancel: &AtomicBool,
    others: &AtomicBool,
    progress: &dyn Fn(AutoPassProgress),
    plans: &Mutex<KeptPlans>,
    person_stop: &AtomicBool,
    reach: &Reach,
) -> Result<AutoPassReport, String> {
    let Reach {
        include_remote,
        include_local_archives,
        ref system,
    } = *reach;
    crate::gui_v2::backend::name_this_worker(c"identify-games");
    lower_this_thread_priority();
    archivefs_core::phase_log::begin("identification pass");
    let database = archivefs_core::default_database_path().map_err(|e| e.to_string())?;
    let catalogues = ReauditCatalogues::load_default()?;
    let configured = catalogues.configured();
    archivefs_core::phase_log::mark("pass: catalogue lists read and hashed");
    let trusted = archivefs_core::Config::load_default()
        .ok()
        .as_ref()
        .map(TrustedRoots::from_config)
        .unwrap_or_else(TrustedRoots::none);
    let gate = &archivefs_core::dat::rename_apply::writer_gate::check;
    let inputs = AutoPassInputs {
        configured: &configured,
        for_platform: &|platform| catalogues.for_platform(platform),
        resolve: &|id| catalogues.resolve_in(&configured, id),
        trusted: &trusted,
        gate,
        make_backup: &|path| {
            archivefs_core::create_verified_library_backup_unless_stopped(
                path,
                archivefs_core::dat::auto_identify::FIRST_RUN_BACKUP_PURPOSE,
                cancel,
            )
        },
        busy: &|| others.load(Ordering::Relaxed),
        include_remote,
        include_local_archives,
        planning_stop: Some(person_stop),
    };
    // One system the person asked for: its own plan, to its end; the plans of
    // the automatic passes are neither used nor filled.
    if let Some(system) = system.as_deref() {
        let stopped = || person_stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed);
        let mut plan = match AutoPassPlans::for_system(&database, &inputs, system, cancel) {
            Ok(plan) => Some(plan),
            Err(_) if stopped() => {
                return Ok(AutoPassReport {
                    held: Some(AutoPassHeld::Cancelled),
                    ..Default::default()
                });
            }
            Err(error) => return Err(error),
        };
        return run_background_pass_reusing(
            &database,
            &inputs,
            AutoPassLimits {
                games_per_pass: usize::MAX,
                ..Default::default()
            },
            cancel,
            progress,
            &mut plan,
        );
    }
    // Taken out for the pass, so no other pass can read the same plan; the
    // pass puts back what is left only when it finished its sets.
    let (counted, (mut kept, generation)) = plans
        .lock()
        .map(|mut plans| (plans.counted.take(), plans.take()))
        .unwrap_or((None, (None, 0)));
    if kept.is_none()
        && !include_remote
        && include_local_archives
        && let Some(counted) = counted
    {
        kept = AutoPassPlans::from_count(&database, &configured, counted, cancel);
        log::info!(
            "identification uses the plan of the first count: {}",
            if kept.is_some() { "yes" } else { "no" }
        );
    }
    let mut report = run_background_pass_reusing(
        &database,
        &inputs,
        AutoPassLimits::default(),
        cancel,
        progress,
        &mut kept,
    );
    if let Ok(report) = &mut report
        && !same_catalogues(&configured, &catalogues.configured())
    {
        report.catalogues_changed = true;
        kept = None;
    }
    if let Ok(mut plans) = plans.lock() {
        plans.put_back(kept, generation);
    }
    // The titles inside Amiga images that the scan's own minute did not
    // reach. Gives way like the pass does; the next pass carries on.
    if let Ok(done) = &report
        && done.held.is_none()
    {
        // That can take minutes: the games just checked are shown first.
        if done.saved() > 0 {
            progress(AutoPassProgress::GamesSaved(done.games_saved()));
        }
        let pause = || others.load(Ordering::Relaxed) || person_stop.load(Ordering::Relaxed);
        let found = archivefs_core::dat::rom_organisation::switch_contents::read_switch_contents(
            &database,
            cancel,
            &pause,
            std::time::Duration::from_secs(60),
        );
        if let Ok(report) = &mut report {
            report.switch_contents_read = found;
        }
        let run = archivefs_core::read_inside_titles(
            &database,
            cancel,
            &pause,
            std::time::Duration::from_secs(5 * 60),
            &mut |_, _| {},
        );
        log::info!("titles inside Amiga images: {run:?}");
        if let (Ok(report), Ok(run)) = (&mut report, &run) {
            report.titles_read = run.titles;
        }
    }
    report
}

impl super::App {
    /// Other work a background pass must not run beside.
    pub(super) fn other_library_work(&self) -> bool {
        self.activity.library_work_active() || self.library_work_beside_activity()
    }

    /// Lists were just saved, and what was verified is being carried over to
    /// them: a check now would read those games again for nothing.
    pub(super) fn results_follow_new_lists(&self) -> bool {
        self.lists_to_take_in_are_looked_for()
            || self
                .native_workflows
                .as_ref()
                .and_then(|workflows| workflows.app.sources_ui.dat_sources_page.as_ref())
                .is_some_and(|page| page.results_are_moving())
    }

    /// Library work that Activity does not list, or not at once.
    fn library_work_beside_activity(&self) -> bool {
        self.load_job.is_some()
            || self.person_is_working()
            || self.game_rename.romm.is_some()
            || self.mods.finder_running()
            || self.playing_library_job.is_some()
    }

    /// The one rule: a person has started something that reads or saves the
    /// library (a scan, a check of names, Check again, a rename or its Undo,
    /// Rename Games' own preview and check, an organise or Clean Up, a repair).
    /// The count, the plans and the pass all give way to it at their next safe
    /// point and carry on by themselves when it ends. A reload of the library
    /// is not a person's action and is not part of it.
    pub(super) fn person_is_working(&self) -> bool {
        self.person_is_working_with(self.rename_rule.busy_with_other_work())
            || super::library_cleanup_ui::working()
    }

    /// Work of a person that SAVES to the library, which a count under way
    /// must not hold up. A rename preview only reads: it does not make the
    /// count start over (owner r7 live report: a count given up and made again
    /// at every preview).
    fn person_is_saving(&self) -> bool {
        self.person_is_working_with(self.rename_rule.busy_saving())
            || super::library_cleanup_ui::changing()
    }

    fn person_is_working_with(&self, rename_rule_busy: bool) -> bool {
        self.scan_job.is_some()
            || self.saved_recheck.busy()
            || self.game_dat_check.busy()
            || self.folder_check.busy()
            || self.folder_check.organise.busy()
            || rename_rule_busy
            || self.repair_job.is_some()
            || self.undo_job.is_some()
            || self.canonical_organisation_job.is_some()
    }

    /// Called every frame from the application's poll, whatever page shows.
    /// One Activity line for the background pass that is running: it starts
    /// with the pass, shows how many games are done, and ends with what
    /// happened. It is display only, so it never holds the pass back.
    fn sync_activity(&mut self) {
        // "Pause" on the Activity card is the same Pause as everywhere else.
        if let Some(job) = self.auto_identify.activity_job
            && self
                .activity
                .jobs
                .get(&job)
                .is_some_and(|job| job.cancelling())
        {
            if self.auto_identify.system_now.is_some() {
                // Only the check the person asked for: the automatic one is
                // as it was.
                self.auto_identify.stop_system_check();
            } else if !self.auto_identify.stopped_for_session {
                self.auto_identify.stop_for_session();
            }
        }
        let running = self
            .auto_identify
            .running
            .as_ref()
            .map(|running| (running.done, running.planned));
        match (running, self.auto_identify.activity_job) {
            (Some(_), None) => {
                self.auto_identify.activity_system = self.auto_identify.system_now.clone();
                let title = match &self.auto_identify.activity_system {
                    Some(system) if self.auto_identify.going_on => format!(
                        "Going on with {}",
                        archivefs_core::platform::display_name_for(system)
                    ),
                    Some(system) => format!(
                        "Identifying {}",
                        archivefs_core::platform::display_name_for(system)
                    ),
                    None if self.auto_identify.whole.is_some() => {
                        "Identifying the whole library".to_string()
                    }
                    None => "Identifying games in the background".to_string(),
                };
                let id = self.activity.queue_with(
                    &title,
                    super::routes::Route::Section(super::routes::Section::OrganisationFamily),
                    super::activity::CancelPolicy::Pause,
                );
                self.activity.not_library_work(id);
                self.activity.start(id);
                self.auto_identify.activity_job = Some(id);
            }
            (Some(_), Some(id)) if self.auto_identify.pausing() => {
                if let Some(job) = self.activity.jobs.get_mut(&id) {
                    job.summary = "Pausing… it stops in a moment.".into();
                }
            }
            (Some((done, planned)), Some(id)) => {
                let whole = (self.auto_identify.system_now.is_none())
                    .then(|| self.auto_identify.whole_library_words())
                    .flatten();
                if let Some(job) = self.activity.jobs.get_mut(&id) {
                    job.summary = whole.unwrap_or_else(|| {
                        format!(
                            "{} of {} games. Runs at low priority.",
                            count(done),
                            count(planned)
                        )
                    });
                }
            }
            (None, Some(id)) => {
                self.auto_identify.activity_job = None;
                let asked = self.auto_identify.activity_system.take();
                let summary = if let Some(system) = asked {
                    match self.auto_identify.system_check(&system) {
                        Some(SystemCheck::Ended(words)) => words,
                        _ => "Paused. It goes on by itself.".to_string(),
                    }
                } else if self.auto_identify.stopped_for_session {
                    "Paused. Finished results are kept; resume it from Activity.".to_string()
                } else if self.auto_identify.nothing_scanned {
                    NOTHING_SCANNED_SUMMARY.to_string()
                } else if let Some(problem) = &self.auto_identify.problem {
                    format!("Stopped: {problem}")
                } else {
                    let t = &self.auto_identify.totals;
                    format!(
                        "Finished. This session: {} verified, {} in no installed catalogue, {} need a choice.",
                        count(t.verified),
                        count(t.no_match),
                        count(t.need_choice)
                    )
                };
                self.activity.finish(id, summary, None);
            }
            (None, None) => {}
        }
    }

    /// Tells the worker that gives memory back whether this is a quiet moment.
    /// A game being played is one, once its start is over.
    pub(super) fn note_quiet(&self, ctx: &egui::Context) {
        const STARTING: Duration = Duration::from_secs(30);
        if ctx.input(|input| !input.raw.events.is_empty() || input.pointer.any_down()) {
            super::free_later::note_input();
        }
        let launch = self.native_workflows.as_ref().and_then(|w| w.launch_job());
        let job_running = self.activity.jobs.iter().any(|(id, job)| {
            job.active() && job.library_work && !(Some(*id) == launch && job.elapsed() >= STARTING)
        });
        super::free_later::note_working(
            job_running
                || self.auto_identify.running.is_some()
                || self.library_work_beside_activity(),
        );
    }

    pub(super) fn poll_auto_identify(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.auto_identify.poll(now);
        if let Some(after) = self.auto_identify.wake_after(now) {
            ctx.request_repaint_after(after);
        }
        // Looked at calmly (a few small reads), never every frame.
        if cfg!(test) {
            self.auto_identify.gaming_checked = Some(now);
        } else {
            self.auto_identify
                .look_for_game(now, archivefs_core::dat::gaming_guard::gaming_activity);
        }
        // One signal for the whole pass: someone is at the window (input in
        // the last 20 s, a page or system loading, work they started).
        archivefs_core::dat::auto_identify::set_person_present(
            !cfg!(test)
                && (super::free_later::input_within(std::time::Duration::from_secs(20))
                    || self.load_job.is_some()
                    || self.person_is_working()),
        );
        let what = self.change_to_wait_for();
        self.auto_identify.note_other_work(what);
        let frame = Frame {
            ready: self.loaded && self.preferences_restored,
            loading: self.load_job.is_some(),
            // It would save by itself, and a repair could no longer be undone.
            others_busy: self.other_library_work()
                || self.library_repair.holds_automatic_changes()
                || self.results_follow_new_lists(),
            gaming: self.auto_identify.gaming.is_some(),
        };
        // A person's own check of games is not made to wait for a count of the
        // whole library: the count is given up (it starts again afterwards) so
        // it no longer holds the library while the check saves.
        let person_is_saving = self.person_is_saving();
        self.auto_identify.count_gives_way(person_is_saving);
        self.sync_activity();
        self.auto_identify.poll_counts();
        if self.auto_identify.last_count.is_none() && !cfg!(test) {
            self.auto_identify.read_last_count(load_last_count);
        }
        // Do not hammer the disk with catalogue hashing and full-library
        // report loading while the user is simply starting up, browsing, or
        // playing games — while preserving the user's explicit automatic
        // identification preference (`self.auto_identify.enabled`).
        let on_identification_page = matches!(
            self.router.current.section(),
            super::Section::Check
                | super::Section::Dat
                | super::Section::DatVerification
                | super::Section::Duplicates
                | super::Section::Sources
                | super::Section::Build
        );
        let needs_catalogue_work = on_identification_page || self.auto_identify.runs_by_itself();
        if !cfg!(test) && needs_catalogue_work && self.auto_identify.relink_due(frame.ready) {
            let results_moved = self.auto_identify.results_moved.clone();
            let relink_reported = self.auto_identify.relink_reported.clone();
            crate::gui_v2::backend::spawn_worker(move || {
                crate::gui_v2::backend::name_this_worker(c"carry-results-over");
                lower_this_thread_priority();
                archivefs_core::phase_log::begin("carry over");
                let carried = archivefs_core::default_database_path()
                    .map_err(|e| e.to_string())
                    .and_then(|database| {
                        let snapshot = crate::dat_catalogue_picker::load_inventory_snapshot()
                            .map_err(|e| e.to_string())?;
                        archivefs_core::phase_log::mark("carry over: catalogue inventory loaded");
                        carry_results_over(
                            &database,
                            snapshot.inputs(),
                            &results_moved,
                            &relink_reported,
                        );
                        Ok(())
                    });
                if let Err(error) = carried {
                    log::warn!("saved results were not carried over: {error}");
                }
                // However it ended, the pages no longer wait for it.
                relink_reported.store(true, Ordering::Relaxed);
                archivefs_core::phase_log::mark("carry over: done");
            });
        }
        if needs_catalogue_work
            && let Some(hand_over) = self.auto_identify.count_due(now, frame)
            && !cfg!(test)
        {
            let results_moved = self.auto_identify.results_moved.clone();
            let relink_reported = self.auto_identify.relink_reported.clone();
            self.auto_identify.start_counts(move |stop| {
                log::info!("counting every game");
                archivefs_core::phase_log::begin("count");
                let database =
                    archivefs_core::default_database_path().map_err(|e| e.to_string())?;
                let snapshot = crate::dat_catalogue_picker::load_inventory_snapshot()
                    .map_err(|e| e.to_string())?;
                archivefs_core::phase_log::mark("count: catalogue inventory loaded");
                // A newer pack names every list again: results of a list
                // whose content is the same move to its new id, unread. The
                // start did this already, on its own; this is for a list
                // update that arrives while EmuWiz runs (nothing left to move
                // costs one index read). Never skipped because the start
                // reported: that flag is also set by every finished count, so
                // a later update's results would stay under the old list ids.
                // Skipped only when the start already did it for the very
                // same installed lists (see `lists_key`).
                carry_results_over(
                    &database,
                    snapshot.inputs(),
                    &results_moved,
                    &relink_reported,
                );
                archivefs_core::phase_log::mark(
                    "count: saved results carried over to the installed lists",
                );
                let (note, counted) =
                    archivefs_core::dat::catalogue_change::paths().map_err(|e| e.to_string())?;
                let (counts, planned) =
                    archivefs_core::dat::collection_counts::collection_counts_since_change(
                        &database,
                        snapshot.inputs(),
                        stop,
                        &note,
                        &counted,
                    )?;
                if let Some((plans, generation)) = hand_over
                    && let Ok(mut plans) = plans.lock()
                {
                    plans.offer(planned, generation);
                }
                // Only for the next start; without it that one counts first.
                save_last_count(&counts);
                Ok(counts)
            });
        }
        if self.auto_identify.take_whole_changed() {
            self.preferences_dirty = Some(Instant::now());
        }
        // Tests never read the person's library: they start passes explicitly.
        if self.auto_identify.tick(now, frame) && !cfg!(test) {
            let plans = self.auto_identify.plans();
            let person_stop = self.auto_identify.person_stop_for_pass();
            let system = self.auto_identify.begin_system();
            let reach = Reach {
                // The check of one system reads what the setting says.
                include_remote: match system {
                    Some(_) => self.auto_identify.include_remote,
                    None => self.auto_identify.reads_remote(),
                },
                include_local_archives: self.auto_identify.include_local_archives,
                system,
            };
            self.auto_identify
                .start_with(move |cancel, others, progress| {
                    production_pass(cancel, others, progress, &plans, &person_stop, &reach)
                });
        }
    }

    /// [`super::library::Library::verified_now`], also before there is a
    /// library to ask.
    pub(super) fn verified_now(&self) -> VerifiedNow {
        if self.loaded {
            self.library.verified_now()
        } else if self.library_read_failed() {
            VerifiedNow::NotRead
        } else {
            VerifiedNow::Reading
        }
    }

    /// The card on Check Games.
    pub(super) fn show_auto_identify(&mut self, ui: &mut egui::Ui) {
        self.auto_identify.library_numbers = self.verified_now();
        if self.auto_identify.show(ui, Instant::now()).is_some() {
            self.preferences_dirty = Some(Instant::now());
        }
        // The person's own click is the choice; nothing here runs by itself.
        if let Some((source_id, platform)) = self.auto_identify.extras_request.take() {
            let context = ui.ctx().clone();
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(context))
            });
            let answer = workflows.assign_catalogue_platform(&source_id, &platform);
            self.auto_identify
                .note_extras_answer(&source_id, &platform, answer);
        }
    }
}

#[cfg(test)]
mod carry_over_once_tests {
    use super::lists_key;
    use archivefs_core::dat::configured_catalogues::ConfiguredCatalogue;

    fn list(id: &str, sha: &str) -> (String, ConfiguredCatalogue) {
        (
            id.to_string(),
            ConfiguredCatalogue {
                reference: archivefs_core::dat::catalogue_selection::CatalogueRef::local(id),
                source_id: id.to_string(),
                display_name: id.to_string(),
                path: std::path::PathBuf::from(format!("/lists/{id}.dat")),
                kind: archivefs_core::dat::sources::DatSourceKind::File,
                sha256: Some(sha.to_string()),
                revision: None,
                needs_system: false,
                older_part: false,
                naming: Default::default(),
            },
        )
    }

    /// r13: the same lists give the same key, so the second caller at a
    /// start does not carry over again; a list replaced, added or removed
    /// gives another key, so its results are still carried over.
    #[test]
    fn the_key_changes_only_when_the_installed_lists_do() {
        let db = std::path::Path::new("/nonexistent/library.sqlite3");
        let none = std::collections::HashMap::new();
        let one: std::collections::HashMap<_, _> = [list("gb", "aa"), list("gba", "bb")].into();
        let same: std::collections::HashMap<_, _> = [list("gba", "bb"), list("gb", "aa")].into();
        let replaced: std::collections::HashMap<_, _> =
            [list("gb", "cc"), list("gba", "bb")].into();
        let added: std::collections::HashMap<_, _> =
            [list("gb", "aa"), list("gba", "bb"), list("snes", "dd")].into();
        let removed: std::collections::HashMap<_, _> = [list("gb", "aa")].into();
        assert_eq!(lists_key(db, &one, &none), lists_key(db, &same, &none));
        for other in [&replaced, &added, &removed] {
            assert_ne!(lists_key(db, &one, &none), lists_key(db, other, &none));
        }
        let chosen = [("gb".to_string(), "Game Boy".to_string())].into();
        assert_ne!(lists_key(db, &one, &none), lists_key(db, &one, &chosen));
        assert_ne!(
            lists_key(db, &one, &none),
            lists_key(
                std::path::Path::new("/elsewhere/library.sqlite3"),
                &one,
                &none
            )
        );
    }
}

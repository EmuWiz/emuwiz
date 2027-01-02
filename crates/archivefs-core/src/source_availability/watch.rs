//! One shared, remembered answer per mount, and the facts of files on
//! storage that may stop answering, for callers that must never wait: the
//! interface thread, and everything that starts a reader by itself.
//!
//! Nothing here blocks. A question about a file on this computer's own
//! disks is answered at once, in place. Anything else is asked by the child
//! reader ([`SourceProber`]) on one of a few worker threads, against the one
//! process-wide reader budget, and the caller is handed what is held so far:
//! [`Held::Pending`] until the first answer is in.
//!
//! A remembered good answer is never a promise that the next read will
//! come back. So a read that has to happen inside this process (a parser
//! that wants a file, a checksum) runs on a worker thread holding a
//! [`Permit`]: counted against the same budget, and marked overdue (its
//! mount remembered as not answering) when it has not finished by its
//! deadline. What it found is remembered against the file's change evidence
//! (size, modification time, and inode on local disks), so an unchanged
//! file is not read again.

use super::{
    Availability, Bounded, ChangeEvidence, FileFacts, Ledger, MountState, ProbeResult, Slot,
    SourceProber,
};
use crate::bounded_paths::PathGate;
use crate::identity_source::mounted_reads::{
    Now, Turn, load_mounts, look_up, member_at, turn_for_a_short_read, turn_now,
};
use crate::save_library::storage::{FolderMemo, Mounts, OwnDisks, Place, Storage};
use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Held facts older than this are asked again (the held ones are still
/// handed over meanwhile).
const FACTS_REFRESH: Duration = Duration::from_secs(5);
/// A mount's good answer lets automatic readers start for this long.
const ANSWER_LASTS: Duration = Duration::from_secs(20);
/// Where a path is kept is looked up again after this long.
const PLACE_LASTS: Duration = Duration::from_secs(2);
/// The same for a file on a local disk that a list shows in every frame:
/// finding its drive costs far more than looking at the file.
const SHOWN_LOCAL_LASTS: Duration = Duration::from_secs(10);
/// A reader inside this process is overdue after this long, plus a second
/// for every this many bytes it said it would read.
const JOB_OVERDUE: Duration = Duration::from_secs(8);
const JOB_BYTES_PER_SECOND: u64 = 512 * 1024;
const JOB_OVERDUE_CEILING: Duration = Duration::from_secs(30 * 60);
const WORKERS: usize = 3;
/// A burst of redraws: the few milliseconds a caller may wait for a second
/// disk's answer are counted over one of these, not over every path asked.
const WAIT_BURST: Duration = Duration::from_millis(100);
/// The most one burst waits, all paths together.
const WAIT_BUDGET: Duration = Duration::from_millis(8);
/// Questions about one second disk that may wait for its one thread; more are
/// said to be not answering.
const OWN_WAITING: usize = 512;
const REMEMBERED: usize = 1024;
/// Places are small, and a list can show thousands of files.
const PLACES_REMEMBERED: usize = 16 * 1024;

/// An answer that is asked for off the calling thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held<T> {
    /// Asked; not in yet. The waker is called when it is.
    Pending,
    Known(T),
}

impl<T> Held<T> {
    pub fn known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Pending => None,
        }
    }
}

/// A reader inside this process, counted against its mount's budget until
/// this is dropped.
#[derive(Debug)]
pub struct Permit {
    counted: Option<(Slot, u64)>,
    /// Its turn to read from an archive that is read one file at a time.
    _turn: Option<Turn>,
}

impl Permit {
    pub(super) fn local() -> Self {
        Self {
            counted: None,
            _turn: None,
        }
    }

    pub(super) fn counted(slot: Slot, id: u64) -> Self {
        Self {
            counted: Some((slot, id)),
            _turn: None,
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Some((slot, id)) = &self.counted {
            let ledger: &Ledger = &slot.ledger;
            ledger
                .watched
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(id);
        }
    }
}

/// Why an automatic reader was not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The mount is being asked whether it answers; ask again shortly (the
    /// waker is called when it has).
    Checking,
    /// The mount did not answer when last asked.
    Stalled(String),
    /// Earlier readers on this storage have not ended.
    BudgetSpent,
}

impl Refused {
    pub fn sentence(&self) -> &'static str {
        match self {
            Self::Checking => "Checking that this game's storage answers.",
            Self::Stalled(_) => "This game's storage did not answer in time.",
            Self::BudgetSpent => {
                "Not checked: earlier checks of this storage have not ended, and no more are started until they do."
            }
        }
    }

    fn bounded<T>(&self) -> Held<Bounded<T>> {
        match self {
            Self::Checking => Held::Pending,
            Self::Stalled(_) => Held::Known(Bounded::Stalled),
            Self::BudgetSpent => Held::Known(Bounded::BudgetSpent),
        }
    }
}

pub type Classifier = Arc<dyn Fn(&Path) -> Place + Send + Sync>;
type Waker = Arc<dyn Fn() + Send + Sync>;
type Work = Box<dyn FnOnce() + Send>;
type OwnStat = Arc<dyn Fn(&Path, bool) -> Bounded<FileFacts> + Send + Sync>;
type Remembered = Arc<dyn Any + Send + Sync>;

/// What a job found: its answer, or why the file could not be used.
pub type JobAnswer = Arc<Result<Vec<u8>, String>>;

/// One remembered answer: the other evidence it was found with, the file's
/// change evidence, the answer, and when it was found.
type Found = (u64, ChangeEvidence, Remembered, Instant);

/// Read in place, as before: on this computer's own disks, or on no mount
/// that is not (a name missing from a local folder, a path that is not
/// absolute). Looking such a path up was already answered by local storage.
fn in_place(place: &Place) -> bool {
    // A disk of its own (a second or removable disk) is on a mount, so it is
    // not read in place however local it is.
    place.mount_id.is_none()
}

const LOCAL: Place = Place {
    storage: Storage::Local,
    mount_id: None,
    absent: false,
    through_link: false,
};

fn not_probed(storage: Storage) -> ProbeResult {
    ProbeResult {
        availability: Availability::Available,
        storage,
        elapsed: Duration::ZERO,
        bytes_read: 0,
        reader_ended: true,
        detail: "Not probed.".into(),
    }
}

#[derive(Default)]
struct State {
    places: HashMap<PathBuf, (Place, Instant)>,
    /// By path and whether links were followed.
    facts: HashMap<(PathBuf, bool), (Bounded<FileFacts>, Instant)>,
    asking: HashSet<(PathBuf, bool)>,
    /// Mounts being asked whether they answer.
    checking: HashSet<Option<u64>>,
    /// What a job found, by its kind and file, against the evidence it was
    /// found under.
    found: HashMap<(&'static str, PathBuf), Found>,
    working: HashSet<(&'static str, PathBuf)>,
    /// Each file's own last probe, and when it finished.
    probes: HashMap<PathBuf, (ProbeResult, Instant)>,
    probing: HashSet<PathBuf>,
    /// Files found inside a local archive collection by their last probe.
    local_archive: HashSet<PathBuf>,
    /// Files whose archive is being looked up ([`look_up`]).
    looking_up: HashSet<PathBuf>,
    /// When to ask again about a file whose last answer was temporary.
    backoff: HashMap<PathBuf, crate::storage_state::Backoff>,
    /// Second disks: the one thread each has, and what waits for it.
    own: HashMap<u64, OwnDisk>,
    waker: Option<Waker>,
}

/// What is asked of one second disk. Its questions are answered one at a
/// time by one thread of its own, so a disk that does not answer holds that
/// thread and nothing else.
#[derive(Default)]
struct OwnDisk {
    waiting: VecDeque<(PathBuf, bool)>,
    /// Whether this disk's thread is running.
    serving: bool,
}

struct Shared {
    prober: SourceProber,
    classify: Classifier,
    state: Mutex<State>,
    queue: Mutex<VecDeque<Work>>,
    more: Condvar,
    workers: Mutex<usize>,
    jobs_run: AtomicU64,
    facts_refresh: Duration,
    job_overdue: Duration,
    /// The start of the burst of redraws now being counted, and how much of
    /// its waiting budget is spent.
    waited: Mutex<(Instant, Duration)>,
    /// How a second disk's file is looked at, by that disk's own thread.
    own_stat: OwnStat,
    /// A fresh gate for each run of a disk's thread.
    own_gate: Arc<dyn Fn() -> PathGate + Send + Sync>,
    /// What one burst of redraws may wait in all ([`WAIT_BUDGET`]).
    wait_budget: Duration,
}

/// See the module text. Cheap to clone; every clone is the same watch.
#[derive(Clone)]
pub struct StorageWatch(Arc<Shared>);

/// The mount table read at most every [`PLACE_LASTS`], with the folders that
/// were resolved against it.
type LiveTable = (Arc<Mounts>, Instant, Arc<Mutex<FolderMemo>>, OwnDisks);

/// Where `path` is kept, by the table in `table` (read again when older than
/// [`PLACE_LASTS`], by `read`). The lock on `table` is held only to take the
/// table and its folder memo: never while a link is read or a name looked at,
/// so a drive that is slow to answer cannot hold every other caller up.
fn classify_with(
    table: &Mutex<Option<LiveTable>>,
    read: fn() -> Mounts,
    home: Option<&Path>,
    path: &Path,
) -> Place {
    let (mounts, folders, own) = {
        let mut table = table.lock().unwrap_or_else(PoisonError::into_inner);
        if !table
            .as_ref()
            .is_some_and(|(_, at, _, _)| at.elapsed() < PLACE_LASTS)
        {
            let mounts = Arc::new(read());
            let own = mounts.own_disks(home);
            *table = Some((
                mounts,
                Instant::now(),
                Arc::new(Mutex::new(FolderMemo::default())),
                own,
            ));
        }
        let (mounts, _, folders, own) = table.as_ref().expect("just read");
        (mounts.clone(), folders.clone(), *own)
    };
    place_with_own_folders(&mounts, &folders, &own, &own_folders(), path)
}

/// EmuWiz's own folders (data, cache, temporary files): never games. A look
/// at them is made here as at home, whatever disk they are on. Only these
/// folders: games on the same disk are still a second disk's.
fn own_folders() -> Vec<PathBuf> {
    static FOLDERS: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
        let mut folders = vec![std::env::temp_dir()];
        folders.extend(crate::app_dirs::data_dir().ok());
        folders.extend(std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from));
        folders
    });
    FOLDERS.clone()
}

/// [`Mounts::place_remembering_shared`], except that a path inside one of
/// EmuWiz's `own_folders` is placed as on the home disk (read in place).
fn place_with_own_folders(
    mounts: &Mounts,
    folders: &Mutex<FolderMemo>,
    own: &OwnDisks,
    own_folders: &[PathBuf],
    path: &Path,
) -> Place {
    if own_folders.iter().any(|folder| path.starts_with(folder)) {
        // Without the rule for second disks, with a memo of its own: the
        // walk as it always was.
        let apart = Mutex::new(FolderMemo::default());
        return mounts.place_remembering_shared(path, &apart, None);
    }
    mounts.place_remembering_shared(path, folders, Some(own))
}

static SHARED: LazyLock<StorageWatch> = LazyLock::new(|| {
    // The mount table is read at most every couple of seconds, however
    // many paths are asked about.
    // What each folder resolved to is kept only with the table it came from:
    // a library's games share a few thousand folders, and looking at every
    // folder above every game again made 1.7 million lookups on a first start.
    let table: Mutex<Option<LiveTable>> = Mutex::new(None);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    StorageWatch::new(
        SourceProber::live(),
        Arc::new(move |path: &Path| classify_with(&table, Mounts::live, home.as_deref(), path)),
    )
});

impl StorageWatch {
    /// The one watch of the running program: the live reader, the live
    /// mount table, the process-wide budget.
    pub fn shared() -> &'static Self {
        &SHARED
    }

    /// A watch of its own, for tests: `classify` says where a path is kept.
    pub fn new(prober: SourceProber, classify: Classifier) -> Self {
        Self(Arc::new(Shared {
            prober,
            classify,
            state: Mutex::default(),
            queue: Mutex::default(),
            more: Condvar::new(),
            workers: Mutex::new(0),
            jobs_run: AtomicU64::new(0),
            facts_refresh: FACTS_REFRESH,
            job_overdue: JOB_OVERDUE,
            waited: Mutex::new((Instant::now(), Duration::ZERO)),
            own_stat: Arc::new(SourceProber::stat_here),
            own_gate: Arc::new(PathGate::new),
            wait_budget: WAIT_BUDGET,
        }))
    }

    /// For tests: how old held facts may be, and when a reader inside this
    /// process is overdue.
    pub fn with_timing(
        prober: SourceProber,
        classify: Classifier,
        facts_refresh: Duration,
        job_overdue: Duration,
    ) -> Self {
        let mut shared = Arc::into_inner(Self::new(prober, classify).0).expect("just made");
        shared.facts_refresh = facts_refresh;
        shared.job_overdue = job_overdue;
        Self(Arc::new(shared))
    }

    /// For tests: what one burst of redraws may wait, in all.
    pub fn with_wait_budget(self, budget: Duration) -> Self {
        let mut shared = Arc::into_inner(self.0).expect("just made");
        shared.wait_budget = budget;
        Self(Arc::new(shared))
    }

    /// For tests: how a second disk's file is looked at by that disk's own
    /// thread (a stand-in that does not answer, or answers late).
    pub fn with_second_disk_stat(
        self,
        gate: impl Fn() -> PathGate + Send + Sync + 'static,
        stat: impl Fn(&Path, bool) -> Bounded<FileFacts> + Send + Sync + 'static,
    ) -> Self {
        let mut shared = Arc::into_inner(self.0).expect("just made");
        shared.own_gate = Arc::new(gate);
        shared.own_stat = Arc::new(stat);
        Self(Arc::new(shared))
    }

    /// Called (from a worker thread) whenever an answer that was pending
    /// is in: the interface asks for a repaint.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.state().waker = Some(Arc::new(waker));
        // Known before the first page asks for a permit.
        load_mounts();
    }

    /// The reader this watch asks with. Its bounded reads count against
    /// the same budget.
    pub fn prober(&self) -> &SourceProber {
        &self.0.prober
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        let waker = self.state().waker.clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    /// Where `path` is kept, from the mount table (looked up again every
    /// couple of seconds). Touches only names on local storage.
    pub fn place(&self, path: &Path) -> Place {
        self.place_held(path, PLACE_LASTS)
    }

    /// As [`place`](Self::place), but a local place is good for `local`.
    fn place_held(&self, path: &Path, local: Duration) -> Place {
        if let Some((place, at)) = self.state().places.get(path)
            && at.elapsed() < if in_place(place) { local } else { PLACE_LASTS }
        {
            return *place;
        }
        let place = (self.0.classify)(path);
        let mut state = self.state();
        if state.places.len() >= PLACES_REMEMBERED {
            state.places.clear();
        }
        state
            .places
            .insert(path.to_path_buf(), (place, Instant::now()));
        place
    }

    /// Whether `path` is on this computer's own disks, where everything is
    /// read in place as before.
    pub fn is_local(&self, path: &Path) -> bool {
        in_place(&self.place(path))
    }

    /// What is remembered of the mount `path` is on. Asks nothing.
    pub fn mount_state(&self, path: &Path) -> MountState {
        let place = self.place(path);
        if in_place(&place) {
            return MountState::Local;
        }
        self.0.prober.mount_state_at(&place)
    }

    /// The sentence for a card when the mount `path` is on is remembered
    /// as not answering; `None` otherwise. Asks nothing.
    pub fn unavailable(&self, path: &Path) -> Option<String> {
        match self.mount_state(path) {
            MountState::Stalled { detail, .. } => Some(detail),
            _ => None,
        }
    }

    /// Recheck: what is held about `path` and its mount is forgotten, so
    /// the next look asks the storage again.
    pub fn forget(&self, path: &Path) {
        let place = self.place(path);
        self.0.prober.forget_mount_at(&place);
        let mut state = self.state();
        state.facts.retain(|(held, _), _| held != path);
        state.found.retain(|(_, held), _| held != path);
        state.probes.remove(path);
        state.backoff.remove(path);
    }

    /// Forgets every held answer of one kind of look, for a change that
    /// affects them all (a prepared copy was made or removed): the next look
    /// computes afresh instead of handing over the stale answer.
    pub fn forget_kind(&self, kind: &'static str) {
        self.state().found.retain(|(held, _), _| *held != kind);
    }

    /// A probe of `path` taken elsewhere (the selected game's card) is
    /// this watch's answer for the file too.
    pub fn note_probe(&self, path: &Path, result: &ProbeResult) {
        self.note_probe_at(path, result, Instant::now());
    }

    fn note_probe_at(&self, path: &Path, result: &ProbeResult, at: Instant) {
        let mut state = self.state();
        if state.probes.len() >= REMEMBERED {
            state.probes.clear();
        }
        state
            .probes
            .insert(path.to_path_buf(), (result.clone(), at));
    }

    /// Whether the storage is delivering the file `path`: its own small
    /// probe, asked off this thread, once, and held. `since`: an answer
    /// that finished before then is asked again (a Play press takes one
    /// from the press). An answer that is not temporary is held until a
    /// Recheck; a temporary one (no answer in time, busy, collection away)
    /// is asked again by itself after a growing wait
    /// ([`crate::storage_state::Backoff`]), one reader at a time, so the
    /// game recovers when its storage answers. A mount remembered as not
    /// answering is said at once, with no reader started.
    pub fn probe(&self, path: &Path, since: Option<Instant>) -> Held<ProbeResult> {
        let place = self.place(path);
        if in_place(&place) {
            return Held::Known(not_probed(place.storage));
        }
        if let MountState::Stalled { detail, .. } = self.0.prober.mount_state_at(&place) {
            return Held::Known(ProbeResult {
                availability: Availability::TimedOut,
                detail,
                ..not_probed(place.storage)
            });
        }
        let mut state = self.state();
        let mut held = None;
        if let Some((result, at)) = state.probes.get(path)
            && since.is_none_or(|since| *at >= since)
        {
            // A temporary answer (no answer in time, a busy or away
            // collection) is asked again by itself after a backoff, so the
            // game recovers without a Recheck; meanwhile it is said as it is.
            let local = state.local_archive.contains(path);
            let temporary =
                crate::storage_state::StorageState::from_probe(result, local).temporary();
            let wait = state.backoff.get(path).copied().unwrap_or_default().wait();
            if !temporary || at.elapsed() < wait || state.probing.contains(path) {
                return Held::Known(result.clone());
            }
            held = Some(result.clone());
        }
        if state.probing.insert(path.to_path_buf()) {
            drop(state);
            let (watch, path) = (self.clone(), path.to_path_buf());
            self.enqueue(Box::new(move || {
                let result = watch
                    .0
                    .prober
                    .probe_on(&path, place.storage, place.mount_id);
                // Read from /proc only: which mounts are collections of
                // archives on this computer's own disks.
                let local = crate::storage_state::in_local_archive_collection(&path);
                watch.note_probe(&path, &result);
                {
                    let mut state = watch.state();
                    state.probing.remove(&path);
                    if local {
                        state.local_archive.insert(path.clone());
                    } else {
                        state.local_archive.remove(&path);
                    }
                    let now = crate::storage_state::StorageState::from_probe(&result, local);
                    let next = state
                        .backoff
                        .get(&path)
                        .copied()
                        .unwrap_or_default()
                        .after(now);
                    if now.temporary() {
                        state.backoff.insert(path.clone(), next);
                    } else {
                        state.backoff.remove(&path);
                    }
                }
                watch.wake();
            }));
        }
        match held {
            Some(result) => Held::Known(result),
            None => Held::Pending,
        }
    }

    /// Where `path`'s file stands now, in the owner's eight states, from
    /// this watch's own probe of it: [`StorageState::Checking`] while one
    /// is asked and none is held. Asks nothing; call [`Self::probe`] to ask.
    ///
    /// [`StorageState::Checking`]: crate::storage_state::StorageState::Checking
    pub fn storage_state(&self, path: &Path) -> Option<crate::storage_state::StorageState> {
        let state = self.state();
        match state.probes.get(path) {
            Some((result, _)) => Some(crate::storage_state::StorageState::from_probe(
                result,
                state.local_archive.contains(path),
            )),
            None if state.probing.contains(path) => {
                Some(crate::storage_state::StorageState::Checking)
            }
            None => None,
        }
    }

    /// How long until a file in a temporary state is asked again by
    /// itself: for a page to look again then (nothing else wakes it).
    pub fn next_try_in(&self, path: &Path) -> Option<Duration> {
        let state = self.state();
        let (result, at) = state.probes.get(path)?;
        let local = state.local_archive.contains(path);
        if !crate::storage_state::StorageState::from_probe(result, local).temporary() {
            return None;
        }
        let wait = state.backoff.get(path).copied().unwrap_or_default().wait();
        Some(wait.saturating_sub(at.elapsed()))
    }

    /// [`probe`](Self::probe) for a worker thread that may wait (a launch
    /// about to start): the held answer when it finished no longer than
    /// `max_age` ago, otherwise asked now, bounded by the reader's deadline.
    pub fn probe_waiting(&self, path: &Path, max_age: Duration) -> ProbeResult {
        let place = self.place(path);
        if in_place(&place) {
            return not_probed(place.storage);
        }
        if let MountState::Stalled { detail, .. } = self.0.prober.mount_state_at(&place) {
            return ProbeResult {
                availability: Availability::TimedOut,
                detail,
                ..not_probed(place.storage)
            };
        }
        if let Some((result, at)) = self.state().probes.get(path)
            && at.elapsed() <= max_age
        {
            return result.clone();
        }
        let result = self.0.prober.probe_on(path, place.storage, place.mount_id);
        self.note_probe(path, &result);
        result
    }

    /// A probe's answer taken elsewhere (the selected game's card) is the
    /// mount's answer too: already recorded by the prober. This asks for
    /// one when nothing is remembered. Returns at once.
    pub fn check(&self, path: &Path) {
        let place = self.place(path);
        if in_place(&place) {
            return;
        }
        if !self.state().checking.insert(place.mount_id) {
            return;
        }
        let (watch, path) = (self.clone(), path.to_path_buf());
        self.enqueue(Box::new(move || {
            // The answer is recorded against the mount by the prober.
            let result = watch
                .0
                .prober
                .probe_on(&path, place.storage, place.mount_id);
            watch.note_probe(&path, &result);
            watch.state().checking.remove(&place.mount_id);
            watch.wake();
        }));
    }

    /// Whether a reader of `path` may be started by something automatic,
    /// now. Never waits: an unknown mount is asked off this thread and the
    /// answer here is [`Refused::Checking`].
    fn admit(&self, path: &Path, place: &Place) -> Result<(), Refused> {
        if in_place(place) {
            return Ok(());
        }
        match self.0.prober.mount_state_at(place) {
            MountState::Local => Ok(()),
            MountState::Answering { age } if age < ANSWER_LASTS => Ok(()),
            MountState::Stalled { detail, .. } => Err(Refused::Stalled(detail)),
            MountState::Unknown | MountState::Answering { .. } => {
                // Asking would only be refused: say why instead.
                if self.0.prober.ledger.on(place.mount_id) >= super::MAX_PER_MOUNT {
                    return Err(Refused::BudgetSpent);
                }
                self.check(path);
                Err(Refused::Checking)
            }
        }
    }

    /// Before a worker thread reads `path` inside this process: the mount
    /// must have answered lately, and the reader is counted against its
    /// budget until the permit is dropped (move it into the thread). It is
    /// overdue, and its mount remembered as not answering, when not done
    /// in the time `expected_bytes` allows. Never waits.
    pub fn permit(&self, path: &Path, expected_bytes: u64) -> Result<Permit, Refused> {
        self.permit_with(path, expected_bytes, |place| self.turn(path, place))
    }

    /// [`permit`](Self::permit) for Play, on a thread that may wait: it waits
    /// a short while for its turn in an archive of which one file is read at
    /// a time, and then reads without it, as Play's own checks do. So another
    /// game being read is never taken for storage that does not answer.
    pub fn permit_to_play(&self, path: &Path, expected_bytes: u64) -> Result<Permit, Refused> {
        self.permit_with(path, expected_bytes, |place| {
            Ok(self.turn_to_play(path, place))
        })
    }

    fn turn_to_play(&self, path: &Path, place: &Place) -> Option<Turn> {
        (place.storage == Storage::Remote)
            .then(|| turn_for_a_short_read(path).ok().flatten())
            .flatten()
    }

    fn permit_with(
        &self,
        path: &Path,
        expected_bytes: u64,
        turn: impl FnOnce(&Place) -> Result<Option<Turn>, Refused>,
    ) -> Result<Permit, Refused> {
        let place = self.place(path);
        self.admit(path, &place)?;
        let overdue = (self.0.job_overdue
            + Duration::from_secs(expected_bytes / JOB_BYTES_PER_SECOND))
        .min(JOB_OVERDUE_CEILING.max(self.0.job_overdue));
        if in_place(&place) {
            return Ok(Permit::local());
        }
        let turn = turn(&place)?;
        let mut permit = self
            .0
            .prober
            .permit_at(&place, overdue)
            .map_err(|_| Refused::BudgetSpent)?;
        permit._turn = turn;
        Ok(permit)
    }

    /// The turn to read `path`, in an archive of which one file is read at a
    /// time. Busy or not looked up yet: [`Refused::Checking`], and the waker
    /// is called when it is worth asking again.
    fn turn(&self, path: &Path, place: &Place) -> Result<Option<Turn>, Refused> {
        if place.storage != Storage::Remote {
            return Ok(None);
        }
        match turn_now(path) {
            Now::Yes(turn) => return Ok(turn),
            Now::Busy => {
                static WAITING: AtomicBool = AtomicBool::new(false);
                if !WAITING.swap(true, Ordering::Relaxed) {
                    let watch = self.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(500));
                        WAITING.store(false, Ordering::Relaxed);
                        watch.wake();
                    });
                }
            }
            Now::NotKnown => {
                if self.state().looking_up.insert(path.to_path_buf()) {
                    let (watch, path) = (self.clone(), path.to_path_buf());
                    self.enqueue(Box::new(move || {
                        look_up(&path);
                        watch.state().looking_up.remove(&path);
                        watch.wake();
                    }));
                }
            }
        }
        Err(Refused::Checking)
    }

    /// The facts of `path` (`follow`: of what it leads to), for a caller
    /// that must not wait. Local: looked at here. Otherwise the held
    /// answer, asked again in the background when it is a few seconds old;
    /// [`Bounded::Stalled`] at once while the mount is remembered as not
    /// answering.
    pub fn stat(&self, path: &Path, follow: bool) -> Held<Bounded<FileFacts>> {
        self.stat_in(self.place(path), path, follow)
    }

    /// [`stat`](Self::stat) for a list that is drawn again and again. A
    /// changed file on a local disk is still seen at once; only where it is
    /// kept is looked up less often.
    pub fn stat_shown(&self, path: &Path, follow: bool) -> Held<Bounded<FileFacts>> {
        self.stat_in(self.place_held(path, SHOWN_LOCAL_LASTS), path, follow)
    }

    fn stat_in(&self, place: Place, path: &Path, follow: bool) -> Held<Bounded<FileFacts>> {
        if in_place(&place) {
            return Held::Known(self.0.prober.stat_at(path, follow, &LOCAL));
        }
        if self.0.prober.mount_state_at(&place).stalled() {
            return Held::Known(Bounded::Stalled);
        }
        let key = (path.to_path_buf(), follow);
        let mut state = self.state();
        let held = state.facts.get(&key).cloned();
        let fresh = held
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < self.0.facts_refresh);
        if let (false, Some(mount), Storage::Local) = (fresh, place.mount_id, place.storage) {
            // A second disk: asked by the one thread it has, not by the
            // window (which waits a few milliseconds at most) and not by a
            // reader process per question.
            drop(state);
            let in_line = self.ask_second_disk(mount, key.clone());
            return match held {
                Some((answer, _)) => Held::Known(answer),
                // Not in line yet (the disk's line is full): "checking", and
                // asked again at the next draw, once the thread has answered
                // some and woken the window.
                None if !in_line => Held::Pending,
                None => match self.wait_briefly(&key) {
                    Some(answer) => Held::Known(answer),
                    None => Held::Pending,
                },
            };
        }
        if !fresh && state.asking.insert(key.clone()) {
            drop(state);
            let watch = self.clone();
            self.enqueue(Box::new(move || {
                let (path, follow) = &key;
                let place = watch.place(path);
                let answer = if watch.0.prober.mount_state_at(&place).stalled() {
                    Bounded::Stalled
                } else {
                    watch.0.prober.stat_at(path, *follow, &place)
                };
                let mut state = watch.state();
                state.asking.remove(&key);
                if state.facts.len() >= REMEMBERED {
                    state.facts.clear();
                }
                // No room to ask says nothing new about the file: what was
                // held stays held.
                let unasked = matches!(answer, Bounded::BudgetSpent | Bounded::NotStarted);
                match state.facts.get_mut(&key) {
                    Some((Bounded::Answered(_), at)) if unasked => *at = Instant::now(),
                    _ => {
                        state.facts.insert(key, (answer, Instant::now()));
                    }
                }
                drop(state);
                watch.wake();
            }));
        }
        match held {
            Some((answer, _)) => Held::Known(answer),
            None => Held::Pending,
        }
    }

    /// Puts one question about a second disk in line for the disk's thread,
    /// starting that thread when none runs; false when the line is full (the
    /// question is then simply asked again at the next draw: a healthy disk
    /// is never said to be silent for being asked a lot).
    ///
    /// The thread asks through [`PathGate`], and a fresh gate is safe because
    /// of the process-wide STUCK memory of `bounded_paths`: a look that has
    /// not come back is remembered there for every gate, so a disk with a look
    /// hanging gets no second thread from here, and none from there while
    /// this one hangs. "Not answering" is only ever said when the gate really
    /// gave a look up.
    fn ask_second_disk(&self, mount: u64, key: (PathBuf, bool)) -> bool {
        let mut state = self.state();
        if state.own.entry(mount).or_default().waiting.len() >= OWN_WAITING {
            return false;
        }
        if !state.asking.insert(key.clone()) {
            return true;
        }
        let disk = state.own.entry(mount).or_default();
        disk.waiting.push_back(key);
        if disk.serving {
            return true;
        }
        disk.serving = true;
        drop(state);
        let watch = self.clone();
        let started = std::thread::Builder::new()
            .name("storage-watch-disk".into())
            .spawn(move || watch.serve_second_disk(mount));
        if started.is_err() {
            let mut state = self.state();
            if let Some(disk) = state.own.get_mut(&mount) {
                disk.serving = false;
                let dropped: Vec<_> = disk.waiting.drain(..).collect();
                for key in dropped {
                    state.asking.remove(&key);
                }
            }
        }
        started.is_ok()
    }

    /// The thread of one second disk: answers what waits for it, one question
    /// at a time, through a fresh gate (a gate never asks a mount again after
    /// giving it up), and ends when nothing waits. A question the gate gives
    /// up on is answered "not answering", as are the ones behind it while the
    /// look hangs; the hanging look itself is the one thread left behind.
    fn serve_second_disk(&self, mount: u64) {
        let gate = (self.0.own_gate)();
        loop {
            let next = {
                let mut state = self.state();
                let Some(disk) = state.own.get_mut(&mount) else {
                    return;
                };
                let next = disk.waiting.pop_front();
                disk.serving = next.is_some();
                next
            };
            let Some(key) = next else {
                return;
            };
            let look = self.0.own_stat.clone();
            let (path, follow) = key.clone();
            // A look that was given up on may still come back: a busy disk
            // that is slow is not a silent one. Its answer is taken when it
            // arrives (the disk is marked as answering again at once, and
            // the file's facts are the real ones), however late.
            let late = self.clone();
            let late_key = key.clone();
            let found = gate.ask(&key.0, move || {
                let answer = look(&path, follow);
                late.take_late_answer(mount, late_key, answer.clone());
                answer
            });
            let answer = match found {
                Some(answer) => {
                    self.0.prober.ledger.record(Some(mount), true, "");
                    answer
                }
                None => {
                    self.0.prober.ledger.record(
                        Some(mount),
                        false,
                        "A look at this disk has not finished.",
                    );
                    Bounded::Stalled
                }
            };
            let mut state = self.state();
            state.asking.remove(&key);
            if state.facts.len() >= REMEMBERED {
                state.facts.clear();
            }
            state.facts.insert(key, (answer, Instant::now()));
            drop(state);
            self.wake();
        }
    }

    /// An answer a second disk's thread got from the disk itself, whether
    /// or not the question had been given up on by then: the disk answers,
    /// so it is not remembered as silent, and the facts are the real ones.
    fn take_late_answer(&self, mount: u64, key: (PathBuf, bool), answer: Bounded<FileFacts>) {
        self.0.prober.ledger.record(Some(mount), true, "");
        let mut state = self.state();
        state.asking.remove(&key);
        if state.facts.len() >= REMEMBERED {
            state.facts.clear();
        }
        state.facts.insert(key, (answer, Instant::now()));
        drop(state);
        self.wake();
    }

    /// For a caller that may wait a moment: the answer for `key` if it comes
    /// within what is left of this burst's few milliseconds. One budget for
    /// all the paths asked in a burst of redraws, so a list of many games on a
    /// disk that does not answer waits once, not once per game.
    fn wait_briefly(&self, key: &(PathBuf, bool)) -> Option<Bounded<FileFacts>> {
        let left = {
            let mut waited = self.0.waited.lock().unwrap_or_else(PoisonError::into_inner);
            if waited.0.elapsed() > WAIT_BURST {
                *waited = (Instant::now(), Duration::ZERO);
            }
            self.0.wait_budget.saturating_sub(waited.1)
        };
        if left.is_zero() {
            return None;
        }
        let began = Instant::now();
        let answer = loop {
            if let Some((answer, _)) = self.state().facts.get(key) {
                break Some(answer.clone());
            }
            if began.elapsed() >= left {
                break None;
            }
            std::thread::sleep(Duration::from_micros(200));
        };
        let mut waited = self.0.waited.lock().unwrap_or_else(PoisonError::into_inner);
        waited.1 += began.elapsed();
        answer
    }

    /// What `compute` finds in the file `path`, remembered against the
    /// file's change evidence and `also` (anything else the answer depends
    /// on): while both are unchanged the file is not read again, however
    /// often this is asked. A changed file is read again.
    ///
    /// On local disks `compute` runs here, as it always did. Anywhere else
    /// it runs on a worker thread under a [`Permit`], and this hands over
    /// [`Held::Pending`] until it is done; a mount that is not answering,
    /// or a spent budget, is said instead and nothing is started.
    pub fn found<T: Send + Sync + 'static>(
        &self,
        kind: &'static str,
        path: &Path,
        also: u64,
        compute: impl FnOnce(&Path) -> T + Send + 'static,
    ) -> Held<Bounded<Arc<T>>> {
        self.found_within(kind, path, also, None, compute)
    }

    /// [`found`](Self::found), for an answer that can change while the file
    /// does not (it also depends on other, local state): one older than
    /// `max_age` is found again, and the held one is handed over meanwhile.
    /// For cheap looks only; a checksum or a header read belongs in `found`.
    pub fn found_within<T: Send + Sync + 'static>(
        &self,
        kind: &'static str,
        path: &Path,
        also: u64,
        max_age: Option<Duration>,
        compute: impl FnOnce(&Path) -> T + Send + 'static,
    ) -> Held<Bounded<Arc<T>>> {
        let place = self.place(path);
        let facts = match self.stat(path, true) {
            Held::Pending => return Held::Pending,
            Held::Known(Bounded::Answered(facts)) => facts,
            Held::Known(other) => return Held::Known(other.map(|_| unreachable!())),
        };
        let evidence = facts.change_evidence(if in_place(&place) {
            Storage::Local
        } else {
            place.storage
        });
        let key = (kind, path.to_path_buf());
        let state = self.state();
        let mut held = None;
        if let Some((held_also, held_evidence, found, at)) = state.found.get(&key)
            && *held_also == also
            && *held_evidence == evidence
            && let Ok(found) = Arc::clone(found).downcast::<T>()
        {
            if max_age.is_none_or(|max_age| at.elapsed() < max_age) {
                return Held::Known(Bounded::Answered(found));
            }
            held = Some(found);
        }
        // What is held is handed over while it is found again.
        let meanwhile = |otherwise: Held<Bounded<Arc<T>>>| match &held {
            Some(found) => Held::Known(Bounded::Answered(Arc::clone(found))),
            None => otherwise,
        };
        if in_place(&place) {
            drop(state);
            let found = Arc::new(compute(path));
            self.0.jobs_run.fetch_add(1, Ordering::Relaxed);
            self.remember(key, also, evidence, Arc::clone(&found) as Remembered);
            return Held::Known(Bounded::Answered(found));
        }
        if state.working.contains(&key) {
            return meanwhile(Held::Pending);
        }
        drop(state);
        let permit = match self.permit(path, facts.size) {
            Ok(permit) => permit,
            Err(Refused::Checking) => return meanwhile(Held::Pending),
            Err(refused) => return refused.bounded(),
        };
        if !self.state().working.insert(key.clone()) {
            return meanwhile(Held::Pending);
        }
        let watch = self.clone();
        let job = move || {
            let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compute(&key.1)));
            watch.0.jobs_run.fetch_add(1, Ordering::Relaxed);
            drop(permit);
            // Held before the key stops counting as being worked on: in
            // between, a caller would see neither and read the file again.
            let done = key.clone();
            if let Ok(found) = found {
                watch.remember(key, also, evidence, Arc::new(found));
            }
            watch.state().working.remove(&done);
            watch.wake();
        };
        // A thread of its own: a read that never comes back must not take
        // one of the few workers the bounded questions share.
        if std::thread::Builder::new()
            .name("storage-watch-read".into())
            .spawn(job)
            .is_err()
        {
            return Held::Known(Bounded::NotStarted);
        }
        meanwhile(Held::Pending)
    }

    /// The answer of one of the reader's named jobs
    /// ([`super::JOBS`]) over the file `path`, remembered against the
    /// file's change evidence like [`found`](Self::found): an unchanged
    /// file is not read again. On local disks the job runs here. Anywhere
    /// else it runs in the child reader (never a read inside this
    /// process), and this hands over [`Held::Pending`] until it is done.
    pub fn job(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
    ) -> Held<Bounded<JobAnswer>> {
        self.job_within(name, arguments, path, None)
    }

    /// [`job`](Self::job) whose held answer stands for `max_age` only: an
    /// older one is handed over while the job runs again. For storage that
    /// cannot show a replaced file, where unchanged size and times are not
    /// enough to keep an answer for as long as EmuWiz runs.
    pub fn job_within(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
        max_age: Option<Duration>,
    ) -> Held<Bounded<JobAnswer>> {
        let place = self.place(path);
        let facts = match self.stat(path, true) {
            Held::Pending => return Held::Pending,
            Held::Known(Bounded::Answered(facts)) => facts,
            Held::Known(other) => return Held::Known(other.map(|_| unreachable!())),
        };
        let (key, also, evidence) = self.job_key(name, arguments, path, &place, &facts);
        let held = self.job_held(&key, also, &evidence);
        if let Some(found) = &held
            && max_age.is_none_or(|max_age| self.found_age(&key) < max_age)
        {
            return Held::Known(Bounded::Answered(Arc::clone(found)));
        }
        if in_place(&place) {
            return Held::Known(
                self.job_now(name, arguments, path, &LOCAL, None, key, also, evidence),
            );
        }
        // What is held is handed over while it is found again.
        let meanwhile = |otherwise: Held<Bounded<JobAnswer>>| match &held {
            Some(found) => Held::Known(Bounded::Answered(Arc::clone(found))),
            None => otherwise,
        };
        if let Err(refused) = self.admit(path, &place) {
            return meanwhile(refused.bounded());
        }
        if !self.state().working.insert(key.clone()) {
            return meanwhile(Held::Pending);
        }
        let watch = self.clone();
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect();
        let path = path.to_path_buf();
        let working = key.clone();
        // A thread of its own: it only waits for the child reader, which is
        // stopped at its deadline, but a checksum of a large file may take
        // long and must not hold one of the few shared workers.
        let started = std::thread::Builder::new()
            .name("storage-watch-job".into())
            .spawn(move || {
                let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
                let _ = watch.job_now(
                    name,
                    &arguments,
                    &path,
                    &place,
                    None,
                    key.clone(),
                    also,
                    evidence,
                );
                watch.state().working.remove(&key);
                watch.wake();
            });
        if started.is_err() {
            self.state().working.remove(&working);
            return meanwhile(Held::Known(Bounded::NotStarted));
        }
        meanwhile(Held::Pending)
    }

    /// How long ago the answer held under `key` was found.
    fn found_age(&self, key: &(&'static str, PathBuf)) -> Duration {
        self.state()
            .found
            .get(key)
            .map_or(Duration::MAX, |(_, _, _, at)| at.elapsed())
    }

    /// [`job`](Self::job) for a worker thread that may wait: asked now, in
    /// the child reader unless the file is on local disks, stopped at its
    /// deadline or when `cancel` is set.
    pub fn job_waiting(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Bounded<JobAnswer> {
        self.job_waiting_if(name, arguments, path, cancel, |_, _, _| true)
    }

    /// [`job_waiting`](Self::job_waiting) for an answer that must not be
    /// handed over on unchanged size and times alone. A held answer is used
    /// only when `still` agrees: it is given the held answer, the file's
    /// facts as asked just now, and whether the file is on this computer's
    /// own disks. Otherwise the job runs again and its new answer is held.
    pub fn job_waiting_if(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        still: impl FnOnce(&Result<Vec<u8>, String>, &FileFacts, bool) -> bool,
    ) -> Bounded<JobAnswer> {
        let place = self.place(path);
        let facts = match self.stat_waiting(path, true) {
            Bounded::Answered(facts) => facts,
            other => return other.map(|_| unreachable!()),
        };
        let (key, also, evidence) = self.job_key(name, arguments, path, &place, &facts);
        if let Some(found) = self.job_held(&key, also, &evidence)
            && still(&found, &facts, in_place(&place))
        {
            return Bounded::Answered(found);
        }
        let place = if in_place(&place) { LOCAL } else { place };
        self.job_now(name, arguments, path, &place, cancel, key, also, evidence)
    }

    fn job_key(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
        place: &Place,
        facts: &FileFacts,
    ) -> ((&'static str, PathBuf), u64, ChangeEvidence) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        arguments.hash(&mut hasher);
        let evidence = facts.change_evidence(if in_place(place) {
            Storage::Local
        } else {
            place.storage
        });
        ((name, path.to_path_buf()), hasher.finish(), evidence)
    }

    fn job_held(
        &self,
        key: &(&'static str, PathBuf),
        also: u64,
        evidence: &ChangeEvidence,
    ) -> Option<JobAnswer> {
        let state = self.state();
        let (held_also, held_evidence, found, _) = state.found.get(key)?;
        (*held_also == also && held_evidence == evidence)
            .then(|| Arc::clone(found).downcast().ok())
            .flatten()
    }

    /// Runs the job and remembers its answer. Only an answer is held: no
    /// room to ask, or no answer in time, is asked again.
    #[allow(clippy::too_many_arguments)]
    fn job_now(
        &self,
        name: &'static str,
        arguments: &[&str],
        path: &Path,
        place: &Place,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        key: (&'static str, PathBuf),
        also: u64,
        evidence: ChangeEvidence,
    ) -> Bounded<JobAnswer> {
        // The child reads the file: its turn is kept here, and the child
        // cannot give way to a page in between. Only the checksums of a whole
        // file wait for as long as it takes (stopped while waiting, the job
        // is told so as well); the other jobs are short reads, which Play
        // asks for too. Read without its turn, the answer is not remembered.
        let remote = place.storage == Storage::Remote;
        let (_turn, in_turn) = if remote && name == "hashes" {
            let member = member_at(path, cancel);
            let turn = member.and_then(|member| member.wait_for_turn(cancel));
            (turn, true)
        } else if remote {
            match turn_for_a_short_read(path) {
                Ok(turn) => (turn, true),
                Err(_) => (None, false),
            }
        } else {
            (None, true)
        };
        let answer = self
            .0
            .prober
            .job_at(name, arguments, path, place, cancel)
            .map(Arc::new);
        self.0.jobs_run.fetch_add(1, Ordering::Relaxed);
        if in_turn && let Bounded::Answered(found) = &answer {
            self.remember(key, also, evidence, Arc::clone(found) as Remembered);
        }
        answer
    }

    /// [`stat`](Self::stat) for a worker thread that may wait: asked now,
    /// by the child reader, and bounded by its deadline.
    pub fn stat_waiting(&self, path: &Path, follow: bool) -> Bounded<FileFacts> {
        let place = self.place(path);
        if in_place(&place) {
            return self.0.prober.stat_at(path, follow, &LOCAL);
        }
        if self.0.prober.mount_state_at(&place).stalled() {
            return Bounded::Stalled;
        }
        self.0.prober.stat_at(path, follow, &place)
    }

    /// [`found`](Self::found) for a worker thread that already holds a
    /// [`Permit`] for `path` and may wait: `compute` runs here, unless what
    /// it would find is already held for the unchanged file.
    pub fn found_waiting<T: Send + Sync + 'static>(
        &self,
        kind: &'static str,
        path: &Path,
        also: u64,
        compute: impl FnOnce(&Path) -> T,
    ) -> Bounded<Arc<T>> {
        let place = self.place(path);
        let facts = match self.stat_waiting(path, true) {
            Bounded::Answered(facts) => facts,
            other => return other.map(|_| unreachable!()),
        };
        let evidence = facts.change_evidence(if in_place(&place) {
            Storage::Local
        } else {
            place.storage
        });
        let key = (kind, path.to_path_buf());
        if let Some((held_also, held_evidence, found, _)) = self.state().found.get(&key)
            && *held_also == also
            && *held_evidence == evidence
            && let Ok(found) = Arc::clone(found).downcast::<T>()
        {
            return Bounded::Answered(found);
        }
        let found = Arc::new(compute(path));
        self.0.jobs_run.fetch_add(1, Ordering::Relaxed);
        self.remember(key, also, evidence, Arc::clone(&found) as Remembered);
        Bounded::Answered(found)
    }

    /// [`found_waiting`](Self::found_waiting) for a read that can fail:
    /// only what was found is held, and only when `keep` says so; a failure
    /// is tried again next time.
    pub fn found_waiting_ok<T: Send + Sync + 'static, E>(
        &self,
        kind: &'static str,
        path: &Path,
        also: u64,
        compute: impl FnOnce(&Path) -> Result<T, E>,
        keep: impl FnOnce(&T) -> bool,
    ) -> Result<Arc<T>, Option<E>> {
        let place = self.place(path);
        let Bounded::Answered(facts) = self.stat_waiting(path, true) else {
            // No facts to hold it against: read without remembering.
            return compute(path).map(Arc::new).map_err(Some);
        };
        let evidence = facts.change_evidence(if in_place(&place) {
            Storage::Local
        } else {
            place.storage
        });
        let key = (kind, path.to_path_buf());
        if let Some((held_also, held_evidence, found, _)) = self.state().found.get(&key)
            && *held_also == also
            && *held_evidence == evidence
            && let Ok(found) = Arc::clone(found).downcast::<T>()
        {
            return Ok(found);
        }
        let found = Arc::new(compute(path).map_err(Some)?);
        self.0.jobs_run.fetch_add(1, Ordering::Relaxed);
        // Held only when the file is still what it was when it was read.
        if keep(&found) && self.stat_waiting(path, true) == Bounded::Answered(facts) {
            self.remember(key, also, evidence, Arc::clone(&found) as Remembered);
        }
        Ok(found)
    }

    fn remember(
        &self,
        key: (&'static str, PathBuf),
        also: u64,
        evidence: ChangeEvidence,
        found: Remembered,
    ) {
        let mut state = self.state();
        if state.found.len() >= REMEMBERED {
            state.found.clear();
        }
        state
            .found
            .insert(key, (also, evidence, found, Instant::now()));
    }

    /// How many times a [`found`](Self::found) job has read a file: for
    /// tests that an unchanged file is not read again.
    pub fn jobs_run(&self) -> u64 {
        self.0.jobs_run.load(Ordering::Relaxed)
    }

    /// Readers started and not yet ended, in the child and in this
    /// process, against the shared budget.
    pub fn readers(&self) -> usize {
        self.0.prober.stuck()
    }

    fn enqueue(&self, work: Work) {
        self.0
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(work);
        self.0.more.notify_one();
        let mut workers = self
            .0
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *workers < WORKERS {
            let shared = Arc::clone(&self.0);
            if std::thread::Builder::new()
                .name("storage-watch".into())
                .spawn(move || shared.work())
                .is_ok()
            {
                *workers += 1;
            }
        }
    }
}

impl Shared {
    /// Every question here is asked by the child reader with a deadline,
    /// so a worker is never held for longer than that.
    fn work(&self) {
        loop {
            let work = {
                let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some(work) = queue.pop_front() {
                        break work;
                    }
                    queue = self
                        .more
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        }
    }
}

#[cfg(test)]
mod tests;

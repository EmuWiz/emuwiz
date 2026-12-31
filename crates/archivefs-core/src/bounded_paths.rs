//! Looking at files without waiting for storage that does not answer.
//!
//! A look at a local disk is made directly. Any other look (a network share, a
//! FUSE mount, storage the mount table does not name) is made on a separate
//! thread and given up after a while; the mount it was on is then not asked
//! again by the same gate. Nothing is opened for reading, written or changed.
use crate::repair::duplicate_storage::{StorageClass, StorageMap};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One look that takes longer is given up.
const WAIT: Duration = Duration::from_secs(3);
/// All looks at one mount together, for [`PathGate::with_budget`] and
/// [`PathGate::with`] callers that name one; [`PathGate::new`] has no total:
/// a slow share that keeps answering is never called silent.
const NO_TOTAL: Duration = Duration::MAX;
/// A look this slow is logged.
const SLOW: Duration = Duration::from_millis(500);
/// Any look at a local disk: one that has gone to sleep takes 5 to 10 s to
/// spin up, and one that other work keeps busy can hold a single look back
/// for longer than [`WAIT`] at any time. Neither is called silent for that:
/// a whole library was then said to be on a drive that is not connected.
const LOCAL_WAIT: Duration = Duration::from_secs(15);
/// How long a list that is still being worked out waits for a local disk that
/// gave no answer, before it says so ([`PathGate::asked_again`]).
pub const LOCAL_PATIENCE: Duration = Duration::from_secs(60);

/// The first two folders of `path` (a mount or drive name, never a file).
fn top_folders(path: &Path) -> String {
    path.components()
        .take(3)
        .collect::<PathBuf>()
        .display()
        .to_string()
}

/// Mounts with a look that has not come back, across gates: no further thread
/// is left waiting on one.
static STUCK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn stuck(change: impl FnOnce(&mut HashSet<PathBuf>) -> bool) -> bool {
    let mut held = crate::lock_note::lock(&STUCK, "the drives that gave no answer");
    change(held.get_or_insert_with(HashSet::new))
}

/// Single folders and files a look has not come back from although their
/// disk was answering others: only they are left alone, never the disk.
static STUCK_PLACES: Mutex<Option<Vec<(PathBuf, PathBuf)>>> = Mutex::new(None);

/// So many places without an answer on one disk are the disk's own trouble
/// after all; it also bounds the threads left waiting.
const MOST_STUCK_PLACES: usize = 4;

/// `change` on the `(mount, place)` pairs still out.
fn stuck_places<R>(change: impl FnOnce(&mut Vec<(PathBuf, PathBuf)>) -> R) -> R {
    let mut held = crate::lock_note::lock(&STUCK_PLACES, "the folders that gave no answer");
    change(held.get_or_insert_with(Vec::new))
}

fn place_is_stuck(place: &Path) -> bool {
    stuck_places(|places| places.iter().any(|(_, known)| known == place))
}

type Look = Box<dyn FnOnce() + Send>;

/// The thread looks at one mount run on, and whether it was given up (its
/// look is still out): what waits behind that look is asked elsewhere.
#[derive(Clone)]
struct Worker {
    looks: Sender<Look>,
    given_up: Arc<AtomicBool>,
}

/// How many reads and writes a disk has completed, by its device number.
type Completed = fn(u64) -> Option<u64>;

fn completed_by_disk(device: u64) -> Option<u64> {
    let stat = std::fs::read_to_string(format!(
        "/sys/dev/block/{}:{}/stat",
        libc::major(device),
        libc::minor(device)
    ))
    .ok()?;
    let field = |at: usize| stat.split_whitespace().nth(at)?.parse::<u64>().ok();
    Some(field(0)?.wrapping_add(field(4)?))
}

/// The accounting file of the calling thread.
fn own_io_file() -> Option<PathBuf> {
    let thread = std::fs::read_link("/proc/thread-self").ok()?;
    Some(Path::new("/proc").join(thread).join("io"))
}

/// How much the thread of `io` has had read from disks so far.
fn read_by_thread(io: &Path) -> Option<u64> {
    std::fs::read_to_string(io)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("read_bytes:"))?
        .trim()
        .parse()
        .ok()
}

/// A count that says something is getting on while it changes.
#[derive(Default)]
struct Watched {
    last: Option<u64>,
    changed: Option<Instant>,
}

impl Watched {
    fn note(&mut self, now: Option<u64>) {
        if now.is_some() && self.last.is_some() && now != self.last {
            self.changed = Some(Instant::now());
        }
        self.last = now.or(self.last);
    }
    fn quiet_for(&self) -> Duration {
        self.changed.map_or(Duration::MAX, |at| at.elapsed())
    }
}

#[derive(Default)]
struct State {
    /// One look thread per mount: a mount that does not answer holds only its
    /// own thread, never the looks at another mount.
    workers: HashMap<PathBuf, Worker>,
    spent: HashMap<PathBuf, Duration>,
    /// By folder: where it really is (links followed on directly asked
    /// drives only).
    folders: HashMap<PathBuf, PathBuf>,
    /// When a mount was set aside: it is looked at again after
    /// [`LOOK_AGAIN_AFTER`], with its time spent forgotten.
    set_aside_at: HashMap<PathBuf, Instant>,
    /// Local disks a look got no answer from, one refused at once because an
    /// earlier look at that disk is still out included.
    silent_local: HashSet<PathBuf>,
}

/// How long a mount that did not answer is left alone before it is asked again.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(30);

thread_local! {
    /// Set on a gate's look threads: a look asked from inside a look runs
    /// directly, so it never waits on itself.
    static IN_LOOK: Cell<bool> = const { Cell::new(false) };
    /// The gate of the reading check running on this thread ([`with_gate`]).
    static SCOPED: RefCell<Option<Arc<PathGate>>> = const { RefCell::new(None) };
    /// Tests of the writers: places under these act as a drive that does
    /// not answer for [`refuse_unless_answering`] on this thread.
    static PRETEND_SILENT: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    /// The progress of the long look running on this look thread
    /// ([`still_going`]).
    static PROGRESS: RefCell<Option<Progress>> = const { RefCell::new(None) };
}

/// What storage said about one place. The four ways of not being there are
/// kept apart: only `Missing` means it is not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Present,
    /// The storage answered: nothing is there.
    Missing,
    /// The storage is gone (a share or FUSE mount whose connection ended).
    Disconnected,
    /// The storage answered: this account may not look.
    NoPermission,
    /// The storage did not answer in time.
    NotAnswering,
    /// The storage answered, but the place cannot be read as it is (a loop
    /// of links, a name too long): an answer, never "not answering".
    Unreadable,
}

impl Storage {
    /// What an error from a look says. Anything that is not a clear answer
    /// from the storage counts as not answering, never as missing.
    pub fn from_error(error: &std::io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR) => Self::Missing,
            Some(libc::EACCES | libc::EPERM) => Self::NoPermission,
            Some(libc::ELOOP | libc::ENAMETOOLONG | libc::EINVAL) => Self::Unreadable,
            Some(libc::ENOTCONN | libc::ESTALE | libc::ENODEV | libc::EHOSTDOWN | libc::ENXIO) => {
                Self::Disconnected
            }
            _ => match error.kind() {
                std::io::ErrorKind::NotFound => Self::Missing,
                std::io::ErrorKind::PermissionDenied => Self::NoPermission,
                _ => Self::NotAnswering,
            },
        }
    }

    /// Whether what was known about the place stays as it was (its saves kept,
    /// marked, their actions off): the storage is not there to say otherwise.
    pub fn keeps_last_known(self) -> bool {
        matches!(self, Self::Disconnected | Self::NotAnswering)
    }
}

/// The answer of a look made through the scoped gate ([`look`]). Not
/// answering is its own value at every place that asks, never "not there".
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Looked<T> {
    Answered(T),
    NotAnswering,
}

impl<T> Looked<T> {
    pub fn answered(self) -> Option<T> {
        match self {
            Self::Answered(answer) => Some(answer),
            Self::NotAnswering => None,
        }
    }
}

/// Runs `check` with `gate` as this thread's gate: every [`look`] in it goes
/// through `gate`. For reading checks only; writes (restore, backup, delete,
/// adopt) make their own fresh look just before writing. A thread started
/// inside must take the gate along ([`current_gate`], then `with_gate`).
pub fn with_gate<R>(gate: &Arc<PathGate>, check: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<PathGate>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            SCOPED.with(|scoped| *scoped.borrow_mut() = before);
        }
    }
    let before = SCOPED.with(|scoped| scoped.borrow_mut().replace(Arc::clone(gate)));
    let _restore = Restore(before);
    check()
}

/// This thread's gate, if a reading check is running on it.
pub fn current_gate() -> Option<Arc<PathGate>> {
    SCOPED.with(|scoped| scoped.borrow().clone())
}

/// `op` (a look at `path`) through this thread's gate; outside a check it
/// runs directly, as before.
pub fn look<T: Send + 'static>(path: &Path, op: impl FnOnce() -> T + Send + 'static) -> Looked<T> {
    match current_gate() {
        None => Looked::Answered(op()),
        Some(gate) => gate
            .ask(path, op)
            .map_or(Looked::NotAnswering, Looked::Answered),
    }
}

/// [`look`] for a long look (walking a folder, hashing a file): given up only
/// when it stops making progress; it says it is getting on with
/// [`still_going`].
pub fn look_while_progressing<T: Send + 'static>(
    path: &Path,
    op: impl FnOnce() -> T + Send + 'static,
) -> Looked<T> {
    match current_gate() {
        None => Looked::Answered(op()),
        Some(gate) => gate
            .ask_while_progressing(path, move |_| op())
            .map_or(Looked::NotAnswering, Looked::Answered),
    }
}

/// Inside a long look: it is still getting on (one entry listed, one block
/// read). Does nothing elsewhere.
pub fn still_going() {
    PROGRESS.with(|progress| {
        if let Some(progress) = progress.borrow().as_ref() {
            progress.tick();
        }
    });
}

/// Records, for the reading check running on this thread, that the save
/// place `path` was not read because its storage did not answer: the check
/// names it and keeps what was known about it ([`PathGate::not_answering`]).
fn disconnected_error() -> std::io::Error {
    std::io::Error::from_raw_os_error(libc::ENOTCONN)
}

/// Most folders remembered with their mount (a bound on EmuWiz's own file).
const MOST_REMEMBERED: usize = 4096;

/// `found` (what a look at the folder `path` said), judged with the mount
/// `path` was on when it last answered (this thread's gate; as it is
/// outside one): a folder that is not there, or is the empty folder a drive
/// was mounted on, while that drive (not the system's own) has gone from
/// the mount table, is [`Storage::Disconnected`]: a drive pulled out.
pub fn judged(path: &Path, found: Storage) -> Storage {
    current_gate().map_or(found, |gate| gate.judged(path, found))
}

/// Remembers, for this thread's gate, the mount the folder `path` is on
/// now, as it answered.
pub fn note_answered(path: &Path) {
    if let Some(gate) = current_gate() {
        gate.note_answered(path);
    }
}

/// How long one [`bounded_job`] may take from when it starts.
const JOB_WAIT: Duration = Duration::from_secs(20);

/// Runs `job` (named `name`, for example one emulator's settings discovery)
/// as one bounded job of this thread's gate (directly outside one): on a
/// thread of its own, given up after [`JOB_WAIT`] if a look inside it was
/// missed and waits on a drive that does not answer. Its own looks still go
/// through the gate. A job given up is not started again (by any gate)
/// while it still hangs; its late answer is thrown away. The name is noted
/// ([`PathGate::jobs_not_answering`]) so the check can say so.
pub fn bounded_job<T: Send + 'static>(
    name: &str,
    job: impl FnOnce() -> T + Send + 'static,
) -> Looked<T> {
    bounded_job_within(name, JOB_WAIT, job)
}

/// [`bounded_job`] with its own limit (tests use a short one).
pub fn bounded_job_within<T: Send + 'static>(
    name: &str,
    limit: Duration,
    job: impl FnOnce() -> T + Send + 'static,
) -> Looked<T> {
    let Some(gate) = current_gate() else {
        return Looked::Answered(job());
    };
    let inner = Arc::clone(&gate);
    let key = PathBuf::from(format!("/ emuwiz job / {name}"));
    // Limits never add up (review): once one job of this check has been
    // given up, the next ones get the gate's usual wait. Worst case for a
    // check: one full limit, then the usual wait for each further job.
    let limit = if gate
        .jobs_given_up
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .is_empty()
    {
        limit
    } else {
        limit.min(gate.wait)
    };
    match gate.run_on(key, None, false, Some(limit), None, true, move || {
        with_gate(&inner, job)
    }) {
        Some(found) => Looked::Answered(found),
        None => {
            let mut given_up = gate
                .jobs_given_up
                .lock()
                .unwrap_or_else(|held| held.into_inner());
            if !given_up.iter().any(|known| known == name) {
                given_up.push(name.to_string());
            }
            Looked::NotAnswering
        }
    }
}

pub fn note_not_answering(path: &Path) {
    note_unreachable(path, Storage::NotAnswering);
}

/// Like [`note_not_answering`] for any state that keeps what was known
/// ([`Storage::keeps_last_known`]): not answering, or disconnected.
pub fn note_unreachable(path: &Path, why: Storage) {
    if let Some(gate) = current_gate() {
        let mut noted = gate.noted.lock().unwrap_or_else(|held| held.into_inner());
        if !noted.iter().any(|(known, _)| known == path) {
            noted.push((path.to_path_buf(), why));
        }
    }
}

/// The entries of `folder` (with whether each is a folder, from the listing
/// itself), read through this thread's gate as one long look. A folder whose
/// storage does not answer, or is disconnected, is noted for the check
/// ([`note_unreachable`]).
pub fn list_folder(folder: &Path) -> Looked<std::io::Result<Vec<(PathBuf, bool)>>> {
    let asked = folder.to_path_buf();
    let listed = look_while_progressing(folder, move || {
        std::fs::read_dir(&asked).map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    still_going();
                    let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                    (entry.path(), is_folder)
                })
                .collect::<Vec<(PathBuf, bool)>>()
        })
    });
    match &listed {
        Looked::NotAnswering => note_not_answering(folder),
        // A drive whose connection ended answers with an error: kept apart
        // from a folder that is not there, and noted the same way.
        Looked::Answered(Err(error)) if Storage::from_error(error).keeps_last_known() => {
            note_unreachable(folder, Storage::from_error(error));
        }
        // Not there, or the empty folder a drive was mounted on, with that
        // drive gone from the mount table: disconnected, never "no saves".
        Looked::Answered(Err(_)) if judged(folder, Storage::Missing) == Storage::Disconnected => {
            note_unreachable(folder, Storage::Disconnected);
            return Looked::Answered(Err(disconnected_error()));
        }
        Looked::Answered(Ok(entries))
            if entries.is_empty() && judged(folder, Storage::Present) == Storage::Disconnected =>
        {
            note_unreachable(folder, Storage::Disconnected);
            return Looked::Answered(Err(disconnected_error()));
        }
        Looked::Answered(Ok(_)) => note_answered(folder),
        Looked::Answered(Err(_)) => {}
    }
    listed
}

/// Whether `folder` is there and empty. A folder with folders in it says so
/// itself (its link count), so it is not listed: a game folder that once held
/// very many entries can take minutes to list from a busy disk.
pub fn holds_nothing(folder: &Path) -> std::io::Result<bool> {
    // Opened first: a folder that may not be read is an error either way.
    let mut entries = std::fs::read_dir(folder)?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&std::fs::metadata(folder)?) > 2 {
        return Ok(false);
    }
    Ok(entries.next().is_none())
}

/// Before a save is written (restore, backup, delete, adopt): one fresh look
/// at `save`'s storage with a time limit, on a gate of its own. Refuses,
/// with what to say, when the storage does not answer or is disconnected;
/// the writer's own checks follow when it answers.
pub fn refuse_unless_answering(save: &Path) -> Result<(), String> {
    if PRETEND_SILENT.with(|silent| silent.borrow().iter().any(|place| save.starts_with(place))) {
        return Err(not_answering_refusal(save));
    }
    refuse_unless_answering_on(&Arc::new(PathGate::new()), save)
}

/// For tests of the writers (any crate): from now on, on this thread,
/// [`refuse_unless_answering`] treats `place` and all under it as a drive
/// that does not answer. A real drive that hangs cannot be made in a test
/// container.
#[doc(hidden)]
pub fn pretend_not_answering_for_tests(place: &Path) {
    PRETEND_SILENT.with(|silent| silent.borrow_mut().push(place.to_path_buf()));
}

fn not_answering_refusal(save: &Path) -> String {
    format!(
        "The drive with {} is not answering, so nothing was changed. Try again once it answers.",
        save.display()
    )
}

fn refuse_unless_answering_on(gate: &Arc<PathGate>, save: &Path) -> Result<(), String> {
    match with_gate(gate, || storage_of(save)) {
        Storage::NotAnswering => Err(not_answering_refusal(save)),
        Storage::Disconnected => Err(format!(
            "The drive with {} is disconnected, so nothing was changed. Connect it and try again.",
            save.display()
        )),
        Storage::Present | Storage::Missing | Storage::NoPermission | Storage::Unreadable => Ok(()),
    }
}

/// The storage state of `path` (one look, links followed), through this
/// thread's gate when a check is running.
pub fn storage_of(path: &Path) -> Storage {
    let asked = path.to_path_buf();
    // Links followed: the gate picks the drive the path really is on.
    match look(path, move || std::fs::metadata(&asked).map(|_| ())) {
        Looked::NotAnswering => Storage::NotAnswering,
        Looked::Answered(Ok(())) => judged(path, Storage::Present),
        Looked::Answered(Err(error)) => judged(path, Storage::from_error(&error)),
    }
}

/// Handed to a long look ([`PathGate::ask_while_progressing`]): each call
/// says it is still getting on, so a large file on a slow but healthy share
/// is read to the end, while one that stops is given up.
#[derive(Clone)]
pub struct Progress(Arc<AtomicU64>, Instant);

impl Progress {
    pub fn tick(&self) {
        let now = u64::try_from(self.1.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.0.store(now, Ordering::Relaxed);
    }
    fn quiet_for(&self) -> Duration {
        let last = Duration::from_millis(self.0.load(Ordering::Relaxed));
        self.1.elapsed().saturating_sub(last)
    }
}

pub struct PathGate {
    points: HashSet<PathBuf>,
    storage: StorageMap,
    wait: Duration,
    /// The same for a local disk, when that is longer.
    local_wait: Duration,
    budget: Duration,
    /// How long a mount that did not answer is left alone before it is asked again.
    look_again_after: Duration,
    /// Local disks are bounded too, except the one named here (EmuWiz's own
    /// data); without it local disks are asked directly.
    bound_local: Option<Option<PathBuf>>,
    state: Mutex<State>,
    /// Save places a check left unread because their storage did not answer.
    noted: Mutex<Vec<(PathBuf, Storage)>>,
    /// Which mount each save folder was on when it last answered.
    remembered: Mutex<std::collections::BTreeMap<PathBuf, PathBuf>>,
    /// Jobs ([`bounded_job`]) given up because they did not answer.
    jobs_given_up: Mutex<Vec<String>>,
    /// Reads what a local disk has completed: whether it answers at all.
    completed: Option<Completed>,
}

impl PathGate {
    /// For one check: the mount table as it is now. Every mount is bounded
    /// (local drives too: a dying one hangs like a share) except the one
    /// EmuWiz's own data is on, and there is no total per mount.
    pub fn new() -> Self {
        let mut gate = Self::with(StorageMap::load(), WAIT, NO_TOTAL);
        let own = crate::app_dirs::data_dir()
            .ok()
            .and_then(|data| gate.storage.mount_point_of(&data).map(Path::to_path_buf));
        gate.bound_local = Some(own);
        gate.completed = Some(completed_by_disk);
        gate
    }

    /// With this much time for all looks at one mount.
    pub fn with_budget(budget: Duration) -> Self {
        Self::with(StorageMap::load(), WAIT, budget)
    }

    pub fn with(storage: StorageMap, wait: Duration, budget: Duration) -> Self {
        Self {
            points: storage.mount_points().map(Path::to_path_buf).collect(),
            storage,
            wait,
            local_wait: LOCAL_WAIT,
            budget,
            look_again_after: LOOK_AGAIN_AFTER,
            bound_local: None,
            state: Mutex::default(),
            noted: Mutex::default(),
            remembered: Mutex::default(),
            jobs_given_up: Mutex::default(),
            completed: None,
        }
    }

    /// Asks a mount that did not answer again after this long instead of
    /// after [`LOOK_AGAIN_AFTER`]: for a test's own clock only.
    #[cfg(test)]
    pub(crate) fn with_look_again_after(mut self, after: Duration) -> Self {
        self.look_again_after = after;
        self
    }

    /// Reads what a disk has completed from `completed`: for tests.
    #[cfg(test)]
    fn with_completed(mut self, completed: Completed) -> Self {
        self.completed = Some(completed);
        self
    }

    /// Gives up a local disk after this long instead of [`LOCAL_WAIT`]: for a
    /// test's own clock only.
    #[cfg(test)]
    fn with_local_wait(mut self, wait: Duration) -> Self {
        self.local_wait = wait;
        self
    }

    /// The jobs ([`bounded_job`]) of this gate given up, by name, each once.
    pub fn jobs_not_answering(&self) -> Vec<String> {
        self.jobs_given_up
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone()
    }

    /// Starts from what an earlier check remembered: folder → mount.
    pub fn remember_mounts(&self, known: std::collections::BTreeMap<PathBuf, PathBuf>) {
        *self
            .remembered
            .lock()
            .unwrap_or_else(|held| held.into_inner()) = known;
    }

    /// What is remembered now, to keep for the next check.
    pub fn remembered_mounts(&self) -> std::collections::BTreeMap<PathBuf, PathBuf> {
        self.remembered
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone()
    }

    /// Remembers the mount the folder `path` is on now (it answered), under
    /// its spelling and where it really is. A name that is not valid UTF-8
    /// is not remembered (the file is JSON), and never stops the rest.
    pub fn note_answered(&self, path: &Path) {
        let Some(mount) = self.mount_of(path) else {
            return;
        };
        let real = self.real_spelling(path);
        let mut remembered = self
            .remembered
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        for folder in [path.to_path_buf(), real] {
            if folder.to_str().is_none() || mount.to_str().is_none() {
                continue;
            }
            if remembered.len() < MOST_REMEMBERED || remembered.contains_key(&folder) {
                remembered.insert(folder, mount.clone());
            }
        }
    }

    /// The remembered mount of the folder `path` (by its spelling, then by
    /// where it really is) when that mount is not the system's own and is
    /// no longer in the mount table.
    fn gone_mount(&self, path: &Path) -> Option<PathBuf> {
        let remembered_as = |folder: &Path| {
            self.remembered
                .lock()
                .unwrap_or_else(|held| held.into_inner())
                .get(folder)
                .cloned()
        };
        let mount = match remembered_as(path) {
            Some(mount) => mount,
            None => remembered_as(&self.real_spelling(path))?,
        };
        (mount != Path::new("/") && !self.points.contains(&mount)).then_some(mount)
    }

    /// The drive a disconnected folder `path` belongs to: the remembered
    /// mount that has gone, or else the mount it is on now (a share whose
    /// connection ended). Never the system's own root.
    pub fn drive_of(&self, path: &Path) -> Option<PathBuf> {
        self.gone_mount(path)
            .or_else(|| self.mount_of(path))
            .filter(|drive| drive != Path::new("/"))
    }

    /// See [`judged`].
    pub fn judged(&self, path: &Path, found: Storage) -> Storage {
        if !matches!(found, Storage::Missing | Storage::Present) || self.gone_mount(path).is_none()
        {
            return found;
        }
        if found == Storage::Missing {
            return Storage::Disconnected;
        }
        // There: the drive's own folder now shows the folder it was mounted
        // on. Empty, it is that: the drive is out.
        let asked = path.to_path_buf();
        let empty = self.ask(path, move || holds_nothing(&asked).unwrap_or(false));
        if empty == Some(true) {
            Storage::Disconnected
        } else {
            found
        }
    }

    /// Mounts inside `folder` (not `folder` itself): those in the mount
    /// table now, and those remembered there that have gone from it.
    pub fn mounts_inside(&self, folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let inside = |point: &Path| point != folder && point.starts_with(folder);
        let mut now: Vec<PathBuf> = self.points.iter().filter(|p| inside(p)).cloned().collect();
        now.sort();
        let mut gone: Vec<PathBuf> = self
            .remembered
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .values()
            .filter(|point| inside(point) && !self.points.contains(*point))
            .cloned()
            .collect();
        gone.sort();
        gone.dedup();
        (now, gone)
    }

    /// Local disks bounded too, except the mount `own` is on (tests and
    /// callers that build their own table).
    pub fn bounding_local_except(mut self, own: Option<&Path>) -> Self {
        let own = own.and_then(|own| self.storage.mount_point_of(own).map(Path::to_path_buf));
        self.bound_local = Some(own);
        self
    }

    /// The answer of `look`, or `None` when the storage under `path` did not
    /// answer in time. `None` says nothing about the file.
    pub fn ask<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        self.run(path, None, look)
    }

    /// Like [`Self::ask`] for a long look (walking, hashing): given up only
    /// when it has made no progress ([`Progress::tick`]) for the gate's wait,
    /// never because the whole look takes long.
    pub fn ask_while_progressing<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce(&Progress) -> T + Send + 'static,
    ) -> Option<T> {
        let progress = Progress(Arc::new(AtomicU64::new(0)), Instant::now());
        let handed = progress.clone();
        self.run(path, Some(progress), move || {
            PROGRESS.with(|current| *current.borrow_mut() = Some(handed.clone()));
            let answer = look(&handed);
            PROGRESS.with(|current| *current.borrow_mut() = None);
            answer
        })
    }

    /// Waits at most `within` for the local disks this gate got no answer
    /// from: until the look each still owes has come back. True when a fresh
    /// gate may ask them again; false when every disk answered (nothing to
    /// wait for) or one is still out.
    ///
    /// Without this wait a second look is no second chance: while the first
    /// is out, every gate refuses that disk at once.
    pub fn local_disks_are_back(&self, within: Duration) -> bool {
        let silent = {
            let state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            state.silent_local.clone()
        };
        let until = Instant::now() + within;
        while silent
            .iter()
            .any(|place| stuck(|mounts| mounts.contains(place)) || place_is_stuck(place))
        {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !silent.is_empty()
    }

    /// What `look` says once the local disks it needs have answered: while
    /// one gives no answer, it is waited for and everything is asked again
    /// through a gate from `fresh` (which takes this gate's place). No wait
    /// begins or lasts beyond `until`; a look under way then is let finish. A
    /// network drive is not waited for.
    pub fn asked_again<T>(
        &mut self,
        until: Instant,
        mut fresh: impl FnMut() -> Self,
        mut look: impl FnMut(&Self) -> T,
    ) -> T {
        loop {
            let said = look(self);
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.local_disks_are_back(left) {
                return said;
            }
            *self = fresh();
        }
    }

    /// The save places noted as not answering during this gate's check
    /// ([`note_not_answering`]), in the order found.
    pub fn not_answering(&self) -> Vec<(PathBuf, Storage)> {
        self.noted
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone()
    }

    fn run<T: Send + 'static>(
        &self,
        path: &Path,
        progress: Option<Progress>,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if IN_LOOK.get() {
            return Some(look());
        }
        // A test pretending filesystems does so on its own thread only.
        #[cfg(test)]
        if crate::recovery::prepared_media::filesystem_pretended() {
            return Some(look());
        }
        // The walk through the path's links takes no lock: four threads
        // judging a large library each walked under it in turn (r13
        // measurement: 38 s of 44 s thread time for 105,389 looks).
        let bounded = self.bounded_mount(path);
        {
            let Some((mount, local)) = bounded else {
                // Asked directly; a slow one is named (by its top folders
                // only, never a file name).
                let started = Instant::now();
                let answer = look();
                if started.elapsed() >= SLOW {
                    log::debug!(
                        "path gate: a direct look under {} took {} ms",
                        top_folders(path),
                        started.elapsed().as_millis()
                    );
                }
                return Some(answer);
            };
            let answer = self.run_on(
                mount.clone(),
                Some(path),
                local,
                None,
                progress,
                false,
                look,
            );
            if local && answer.is_none() {
                let silent = if place_is_stuck(path) {
                    path.to_path_buf()
                } else {
                    mount
                };
                let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
                state.silent_local.insert(silent);
            }
            answer
        }
    }

    /// One look (or, `job`, one bounded job) on the thread of `mount`,
    /// given up after the wait (`fixed_wait`, or the gate's own: longer for
    /// a local disk). See [`Self::ask`]. `place` is what a look is at: a
    /// disk that goes on answering others has only that set aside.
    #[allow(clippy::too_many_arguments)]
    fn run_on<T: Send + 'static>(
        &self,
        mount: PathBuf,
        place: Option<&Path>,
        local: bool,
        fixed_wait: Option<Duration>,
        progress: Option<Progress>,
        job: bool,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (mount, worker, wait) = {
            let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            if state
                .set_aside_at
                .get(&mount)
                .is_some_and(|at| at.elapsed() >= self.look_again_after)
                && !stuck(|mounts| mounts.contains(&mount))
            {
                state.set_aside_at.remove(&mount);
                state.spent.remove(&mount);
            }
            let spent = state.spent.get(&mount).copied().unwrap_or_default();
            if spent >= self.budget
                || stuck(|mounts| mounts.contains(&mount))
                || place.is_some_and(place_is_stuck)
            {
                return None;
            }
            let worker = match state.workers.get(&mount) {
                Some(worker) => worker.clone(),
                None => {
                    let (sender, looks) = channel::<Look>();
                    let worker = Worker {
                        looks: sender,
                        given_up: Arc::default(),
                    };
                    std::thread::Builder::new()
                        .name(if job { "path-job" } else { "path-look" }.into())
                        .spawn(move || {
                            // A job's own looks go through the gate as usual.
                            IN_LOOK.set(!job);
                            looks.into_iter().for_each(|look| look());
                        })
                        .ok()?;
                    state.workers.insert(mount.clone(), worker.clone());
                    worker
                }
            };
            let wait = fixed_wait.unwrap_or(if local {
                self.wait.max(self.local_wait)
            } else {
                self.wait
            });
            (mount, worker, wait.min(self.budget.saturating_sub(spent)))
        };
        // The clock starts when the look begins on the mount's thread, not
        // while it waits there behind another look.
        let began: Arc<std::sync::OnceLock<(Instant, Option<PathBuf>)>> = Arc::default();
        // Taken by the thread when it gets there, or taken back when that
        // thread is given up first.
        let waiting = Arc::new(Mutex::new(Some(look)));
        let taken = Arc::clone(&waiting);
        let (answer, answers) = channel();
        let begins = Arc::clone(&began);
        let handed = progress.clone();
        let queued = Instant::now();
        let sent = worker.looks.send(Box::new(move || {
            let Some(look) = taken.lock().unwrap_or_else(|held| held.into_inner()).take() else {
                return;
            };
            let _ = begins.set((Instant::now(), local.then(own_io_file).flatten()));
            if let Some(progress) = &handed {
                progress.tick();
            }
            // A look that panics answers nothing; the mount's thread goes on
            // and the mount is not set aside for it.
            if let Ok(found) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(look)) {
                let _ = answer.send(found);
            }
        }));
        if sent.is_err() {
            let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            state.workers.remove(&mount);
            return None;
        }
        // The state is not held while waiting: looks at other mounts go on.
        let mut gave_up = false;
        let device = local
            .then(|| self.storage.device_of_mount(&mount))
            .flatten();
        let (mut thread, mut disk) = (Watched::default(), Watched::default());
        let every = Duration::from_secs(1).min(wait / 4);
        let mut sampled: Option<Instant> = None;
        let found = loop {
            match answers.recv_timeout(Duration::from_millis(50).min(wait)) {
                Ok(found) => break Some(found),
                // It panicked: no answer, and nothing to set aside.
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => match began.get() {
                    // Still behind another look: given up only once that one
                    // has set the mount aside.
                    None if stuck(|mounts| mounts.contains(&mount)) => break None,
                    // That one alone was set aside: this look goes to the
                    // disk's next thread.
                    None if worker.given_up.load(Ordering::SeqCst) => {
                        let back = waiting
                            .lock()
                            .unwrap_or_else(|held| held.into_inner())
                            .take();
                        if let Some(look) = back {
                            return self
                                .run_on(mount, place, local, fixed_wait, progress, job, look);
                        }
                    }
                    None => {}
                    Some((start, io)) => {
                        if local && sampled.is_none_or(|at| at.elapsed() >= every) {
                            sampled = Some(Instant::now());
                            thread.note(io.as_deref().and_then(read_by_thread));
                            disk.note(self.completed.zip(device).and_then(|(of, id)| of(id)));
                        }
                        // One call can read a disk for a long time (a folder
                        // with a huge listing): it is getting on as long as
                        // what it has read grows.
                        let quiet = match &progress {
                            Some(progress) => progress.quiet_for(),
                            None => start.elapsed(),
                        }
                        .min(thread.quiet_for());
                        if quiet >= wait {
                            gave_up = true;
                            break None;
                        }
                    }
                },
            }
        };
        let took = began
            .get()
            .map_or(Duration::ZERO, |(start, _)| start.elapsed());
        // The disk completed something for others just now: it is there, and
        // only this place did not answer.
        let alone = place.filter(|place| {
            gave_up
                && disk.quiet_for() < wait / 2
                && stuck_places(|places| {
                    let of_disk = places.iter().filter(|(on, _)| *on == mount).count();
                    let few = of_disk < MOST_STUCK_PLACES;
                    if few {
                        places.push((mount.clone(), place.to_path_buf()));
                    }
                    few
                })
        });
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
        let spent = state.spent.entry(mount.clone()).or_default();
        *spent = spent.saturating_add(took);
        if gave_up || took >= SLOW {
            // A connected disk that takes this long explains what a page says.
            let level = if local && (gave_up || took >= WAIT) {
                log::Level::Info
            } else {
                log::Level::Debug
            };
            log::log!(
                level,
                "path gate: a look on {} took {} ms ({} ms queued){}",
                mount.display(),
                took.as_millis(),
                queued.elapsed().saturating_sub(took).as_millis(),
                if alone.is_some() {
                    " and did not answer; only that folder set aside"
                } else if gave_up {
                    " and did not answer; mount set aside"
                } else {
                    ""
                }
            );
        }
        if let Some(place) = alone {
            state.workers.remove(&mount);
            worker.given_up.store(true, Ordering::SeqCst);
            let out = (mount.clone(), place.to_path_buf());
            let clear = out.clone();
            let back = move |out: &(PathBuf, PathBuf)| {
                stuck_places(|places| {
                    if let Some(at) = places.iter().position(|known| known == out) {
                        places.remove(at);
                    }
                });
            };
            if worker.looks.send(Box::new(move || back(&clear))).is_err() {
                back(&out);
            }
        } else if gave_up {
            state.spent.insert(mount.clone(), self.budget);
            state.set_aside_at.insert(mount.clone(), Instant::now());
            // Its thread may never come back: the next look at this mount gets
            // another, once this one has returned and cleared its mark.
            state.workers.remove(&mount);
            stuck(|mounts| mounts.insert(mount.clone()));
            let clear = mount.clone();
            if worker
                .looks
                .send(Box::new(move || {
                    stuck(|mounts| mounts.remove(&clear));
                }))
                .is_err()
            {
                stuck(|mounts| mounts.remove(&mount));
            }
        }
        found
    }

    /// The mount `path` is on when looks there are bounded (any mount that
    /// is not a local disk, and local disks too when bounded, except
    /// EmuWiz's own), with whether it is a local disk. Chosen by where the
    /// path really is: links are followed step by step on the drives asked
    /// directly, never into a bounded one.
    fn bounded_mount(&self, path: &Path) -> Option<(PathBuf, bool)> {
        let real = self.through_links(path);
        let mount = self.storage.mount_point_of(&real).unwrap_or(Path::new("/"));
        let local = self.storage.class_of(&real) == StorageClass::Local;
        let bounded = match &self.bound_local {
            _ if !local => true,
            Some(own) => own.as_deref() != Some(mount),
            None => false,
        };
        bounded.then(|| (mount.to_path_buf(), local))
    }

    /// The mount point `path` is on, where it really is (links followed on
    /// directly asked drives only).
    pub fn mount_of(&self, path: &Path) -> Option<PathBuf> {
        let real = self.real_spelling(path);
        self.storage.mount_point_of(&real).map(Path::to_path_buf)
    }

    /// Whether `point` is a mount in this gate's mount table.
    pub fn has_mount(&self, point: &Path) -> bool {
        self.points.contains(point)
    }

    /// `path` as it really is spelt, its links followed on the drives asked
    /// directly only (nothing on a bounded drive is touched): how the saves
    /// under a folder reached through a link were recorded.
    pub fn real_spelling(&self, path: &Path) -> PathBuf {
        self.through_links(path)
    }

    /// Whether looks under `path` (spelt as it really is) are bounded.
    fn bounds(&self, path: &Path) -> bool {
        let mount = self.storage.mount_point_of(path).unwrap_or(Path::new("/"));
        match &self.bound_local {
            _ if self.storage.class_of(path) != StorageClass::Local => true,
            Some(own) => own.as_deref() != Some(mount),
            None => false,
        }
    }

    /// `path` with its links followed, one step at a time, as long as each
    /// step is on a drive asked directly (only a link itself is read, never
    /// what it points at); from the first bounded drive on, the rest is as
    /// spelt. Folders are remembered for the gate.
    /// The walk itself holds no lock: the state is locked only to read and
    /// to remember a folder, never while a link is looked at. As before, a
    /// folder is remembered by how it was spelt, as where it really is; on
    /// every look that real folder and the last name are walked from `/`
    /// (each component looked at), so a link that later appears in the real
    /// folder or as the last name is followed. A link changed in the spelling
    /// that was remembered is not seen until the gate is made again, exactly
    /// as before this change.
    fn through_links(&self, path: &Path) -> PathBuf {
        if !path.is_absolute() || self.points.contains(path) {
            return path.to_path_buf();
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_path_buf();
        };
        let known = {
            let state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            state.folders.get(folder).cloned()
        };
        let folder = match known {
            Some(known) => known,
            None => {
                let real = self.follow(folder, 0);
                let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
                state.folders.insert(folder.to_path_buf(), real.clone());
                real
            }
        };
        self.follow(&folder.join(name), 0)
    }

    fn follow(&self, path: &Path, hops: usize) -> PathBuf {
        // A bounded folder is passed through only when it is a parent of
        // the mount point of EmuWiz's own drive, which cannot be reached
        // without it anyway (window 2026-12-24: a link in a profile on a
        // drive mounted inside another was not followed, and its look onto
        // a silent drive ran directly). Nothing else on a bounded drive is
        // looked at (review: not judged by spelling, which ".." defeats).
        let own_mount = self.bound_local.as_ref().and_then(Option::as_deref);
        let mut at = PathBuf::from("/");
        let mut names = path.components().skip(1);
        while let Some(name) = names.next() {
            let next = match name {
                std::path::Component::ParentDir => {
                    at.pop();
                    continue;
                }
                std::path::Component::CurDir => continue,
                name => at.join(name),
            };
            if (self.bounds(&next) && !own_mount.is_some_and(|own| own.starts_with(&next)))
                || hops >= 40
            {
                let mut rest = next;
                rest.extend(names);
                return rest;
            }
            match std::fs::symlink_metadata(&next) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let Ok(target) = std::fs::read_link(&next) else {
                        let mut rest = next;
                        rest.extend(names);
                        return rest;
                    };
                    let mut joined = at.join(target);
                    joined.extend(names);
                    return self.follow(&joined, hops + 1);
                }
                _ => at = next,
            }
        }
        at
    }
}

impl Default for PathGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(mounted: &str, wait_ms: u64) -> PathGate {
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        );
        PathGate::with(
            StorageMap::from_mountinfo(&table),
            Duration::from_millis(wait_ms),
            Duration::from_secs(5),
        )
    }

    #[test]
    fn storage_that_does_not_answer_is_given_up_once_and_others_go_on() {
        let gate = gate("/net-hang-test", 100);
        let here = std::thread::current().id();
        let local = gate.ask(Path::new("/disk/a"), || std::thread::current().id());
        assert_eq!(local, Some(here), "a local disk is looked at directly");
        let (release, held) = channel::<()>();
        let file = Path::new("/net-hang-test/a");
        assert_eq!(gate.ask(file, || 1), Some(1));
        let started = Instant::now();
        assert_eq!(gate.ask(file, move || held.recv().is_ok()), None);
        // Nothing more is asked of it, by this gate or another.
        for _ in 0..50 {
            assert_eq!(gate.ask(file, || 1), None);
        }
        let other = super::tests::gate("/net-hang-test", 100);
        assert_eq!(other.ask(file, || 1), None);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(gate.ask(Path::new("/disk/b"), || 2), Some(2));
        // Once the look returns, a later load asks again.
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while stuck(|mounts| mounts.contains(Path::new("/net-hang-test"))) {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert_eq!(other.ask(file, || 3), Some(3));
    }

    #[test]
    fn slow_storage_uses_up_its_time() {
        let mut gate = gate("/net-slow-test", 1000);
        gate.budget = Duration::from_millis(60);
        let file = Path::new("/net-slow-test/a");
        let slow = || std::thread::sleep(Duration::from_millis(25));
        let answered = (0..20).filter(|_| gate.ask(file, slow).is_some()).count();
        assert!((1..=3).contains(&answered), "{answered}");
    }

    /// Two shares, `/net-<test>-quiet` and `/net-<test>-busy`: each test its
    /// own, so no test sees another's set-aside mark.
    fn two_shares(test: &str, wait_ms: u64) -> PathGate {
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /net-{test}-quiet rw - nfs4 a:/x rw\n3 1 0:51 / /net-{test}-busy rw - nfs4 b:/x rw\n"
        );
        PathGate::with(
            StorageMap::from_mountinfo(&table),
            Duration::from_millis(wait_ms),
            NO_TOTAL,
        )
    }

    /// Owner 2026-12-24: one drive that does not answer must not delay the
    /// others. Its look waits on its own thread; the state is not held while
    /// waiting, so a look at another share answers at once meanwhile.
    #[test]
    fn a_silent_share_does_not_delay_looks_at_another() {
        let gate = Arc::new(two_shares("t2", 400));
        let (release, held) = channel::<()>();
        let quiet = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || {
            quiet.ask(Path::new("/net-t2-quiet/saves"), move || {
                held.recv().is_ok()
            })
        });
        std::thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        assert_eq!(gate.ask(Path::new("/net-t2-busy/saves"), || 7), Some(7));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(waiting.join().unwrap(), None);
        // The share may already be set aside by another test: then the
        // look never ran and nothing waits for this.
        let _ = release.send(());
    }

    /// A slow but healthy share is not called silent: a long look that keeps
    /// making progress is waited for; one that stops is given up.
    #[test]
    fn a_long_look_is_given_up_only_when_it_stops_making_progress() {
        let gate = two_shares("t3", 150);
        let path = Path::new("/net-t3-busy/big.srm");
        let read = gate.ask_while_progressing(path, |progress| {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(60));
                progress.tick();
            }
            "all"
        });
        assert_eq!(
            read,
            Some("all"),
            "600 ms of steady progress is read to the end"
        );
        let other = two_shares("t3", 150);
        let stalled = other.ask_while_progressing(Path::new("/net-t3-quiet/big.srm"), |progress| {
            progress.tick();
            std::thread::sleep(Duration::from_secs(2));
        });
        assert_eq!(stalled, None);
    }

    /// A look asked from inside a look runs directly: it never waits on the
    /// thread it is running on.
    #[test]
    fn a_look_inside_a_look_does_not_wait_on_itself() {
        let gate = Arc::new(two_shares("t4", 300));
        let inner = Arc::clone(&gate);
        let answer = gate.ask(Path::new("/net-t4-busy/a"), move || {
            inner.ask(Path::new("/net-t4-busy/b"), || 5)
        });
        assert_eq!(answer, Some(Some(5)));
    }

    /// Local drives are bounded too (a dying one hangs like a share), except
    /// the one EmuWiz's own data is on.
    #[test]
    fn local_drives_are_bounded_except_emuwiz_own() {
        let table = "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:17 / /disk-two rw - ext4 /dev/b rw\n";
        let gate = PathGate::with(
            StorageMap::from_mountinfo(table),
            Duration::from_millis(100),
            NO_TOTAL,
        )
        .with_local_wait(Duration::from_millis(100))
        .bounding_local_except(Some(Path::new("/home/me/.local/share/emuwiz")));
        let here = std::thread::current().id();
        assert_eq!(
            gate.ask(Path::new("/home/me/x"), || std::thread::current().id()),
            Some(here),
            "EmuWiz's own drive is asked directly"
        );
        assert_ne!(
            gate.ask(Path::new("/disk-two/saves"), || std::thread::current().id()),
            Some(here),
            "another local drive is asked on its own thread"
        );
        assert_eq!(
            gate.ask(Path::new("/disk-two/hangs"), || std::thread::sleep(
                Duration::from_secs(1)
            )),
            None
        );
    }

    /// Owner: a busy games drive is not a drive that is away. While the disk
    /// answers others, only the folder whose look did not come back is set
    /// aside; a look waiting behind it is answered.
    #[test]
    fn on_a_disk_that_answers_only_the_silent_folder_is_set_aside() {
        static DONE: AtomicU64 = AtomicU64::new(0);
        let gate = Arc::new(
            PathGate::with(
                StorageMap::from_mountinfo(
                    "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:17 / /disk-busy rw - ext4 /dev/b rw\n",
                ),
                Duration::from_millis(100),
                NO_TOTAL,
            )
            .with_local_wait(Duration::from_millis(400))
            .bounding_local_except(Some(Path::new("/home/me")))
            .with_completed(|_| Some(DONE.fetch_add(1, Ordering::SeqCst))),
        );
        let (release, held) = channel::<()>();
        let silent = Path::new("/disk-busy/games");
        let first = Arc::clone(&gate);
        let out = std::thread::spawn(move || first.ask(silent, move || held.recv().is_ok()));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            gate.ask(Path::new("/disk-busy/saves"), || 1),
            Some(1),
            "the look that waited behind it is answered"
        );
        assert_eq!(out.join().unwrap(), None);
        assert_eq!(gate.ask(silent, || 2), None, "still out: not asked again");
        assert_eq!(gate.ask(Path::new("/disk-busy/games/nes"), || 3), Some(3));
        assert!(!stuck(|mounts| mounts.contains(Path::new("/disk-busy"))));
        release.send(()).unwrap();
        assert!(gate.local_disks_are_back(Duration::from_secs(5)));
        assert_eq!(
            gate.ask(silent, || 4),
            Some(4),
            "asked again once it is back"
        );
    }

    /// Several folders of one disk without an answer: it is the disk.
    #[test]
    fn a_disk_with_many_silent_folders_is_set_aside_itself() {
        static DONE: AtomicU64 = AtomicU64::new(0);
        let gate = PathGate::with(
            StorageMap::from_mountinfo(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:17 / /disk-ill rw - ext4 /dev/b rw\n",
            ),
            Duration::from_millis(50),
            NO_TOTAL,
        )
        .with_local_wait(Duration::from_millis(100))
        .bounding_local_except(Some(Path::new("/home/me")))
        .with_completed(|_| Some(DONE.fetch_add(1, Ordering::SeqCst)));
        let mut held = Vec::new();
        for n in 0..=MOST_STUCK_PLACES {
            let (release, wait) = channel::<()>();
            held.push(release);
            let place = PathBuf::from(format!("/disk-ill/{n}"));
            assert_eq!(gate.ask(&place, move || wait.recv().is_ok()), None);
        }
        assert!(stuck(|mounts| mounts.contains(Path::new("/disk-ill"))));
        assert_eq!(gate.ask(Path::new("/disk-ill/other"), || 1), None);
    }

    #[test]
    fn reading_that_grows_is_progress_and_a_count_that_stands_is_not() {
        let mut watched = Watched::default();
        watched.note(Some(5));
        watched.note(Some(5));
        watched.note(None);
        assert_eq!(watched.quiet_for(), Duration::MAX);
        watched.note(Some(6));
        assert!(watched.quiet_for() < Duration::from_secs(5));
        let io = own_io_file().unwrap();
        assert!(read_by_thread(&io).is_some());
    }

    #[test]
    fn a_folder_is_empty_only_with_nothing_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for folder in ["empty", "file", "folder/in it"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        std::fs::write(at("file/a"), "a").unwrap();
        assert!(holds_nothing(&at("empty")).unwrap());
        assert!(!holds_nothing(&at("file")).unwrap());
        assert!(!holds_nothing(&at("folder")).unwrap());
        assert!(holds_nothing(&at("gone")).is_err());
    }

    /// A disk busy for longer than one look may take is waited for and asked
    /// again; one that stays silent is given up when the time is over.
    #[test]
    fn a_local_disk_that_is_only_slow_is_waited_for_and_asked_again() {
        let table = |disk: &str| {
            format!("1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:17 / {disk} rw - ext4 /dev/b rw\n")
        };
        let gate = |disk: &str| {
            PathGate::with(
                StorageMap::from_mountinfo(&table(disk)),
                Duration::from_millis(100),
                NO_TOTAL,
            )
            .with_local_wait(Duration::from_millis(100))
            .bounding_local_except(Some(Path::new("/home/me")))
        };
        let looks = Arc::new(AtomicU64::new(0));
        let slow = |gate: &PathGate| {
            let looks = Arc::clone(&looks);
            gate.ask(Path::new("/disk-slow-once/games"), move || {
                if looks.fetch_add(1, Ordering::SeqCst) == 0 {
                    std::thread::sleep(Duration::from_millis(600));
                }
                "there"
            })
        };
        let first = gate("/disk-slow-once");
        assert_eq!(slow(&first), None);
        assert_eq!(
            slow(&gate("/disk-slow-once")),
            None,
            "asked again at once, it is refused: the first look is still out"
        );
        assert_eq!(looks.load(Ordering::SeqCst), 1);
        assert!(first.local_disks_are_back(Duration::from_secs(10)));

        looks.store(0, Ordering::SeqCst);
        let mut kept = gate("/disk-slow-once");
        let until = Instant::now() + Duration::from_secs(10);
        let said = kept.asked_again(until, || gate("/disk-slow-once"), slow);
        assert_eq!(said, Some("there"));
        assert_eq!(slow(&kept), Some("there"), "the gate kept is the fresh one");
        assert!(!kept.local_disks_are_back(Duration::ZERO), "all answered");

        let (release, held) = channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let mut stays = gate("/disk-stays-silent");
        let started = Instant::now();
        let said = stays.asked_again(
            started + Duration::from_millis(400),
            || gate("/disk-stays-silent"),
            |gate| {
                let held = Arc::clone(&held);
                gate.ask(Path::new("/disk-stays-silent/games"), move || {
                    let _ = held.lock().unwrap().recv();
                })
            },
        );
        assert_eq!(said, None);
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(release);
    }

    /// The scope: looks go through the check's gate inside it, directly
    /// outside, and the gate before is back afterwards.
    #[test]
    fn the_scoped_gate_holds_for_the_check_only() {
        assert!(current_gate().is_none());
        let here = std::thread::current().id();
        assert_eq!(
            look(Path::new("/net-t5-busy/a"), move || std::thread::current()
                .id()),
            Looked::Answered(here),
            "no check running: asked directly"
        );
        let gate = Arc::new(two_shares("t5", 100));
        with_gate(&gate, || {
            assert!(current_gate().is_some());
            assert_ne!(
                look(Path::new("/net-t5-busy/a"), || std::thread::current().id()),
                Looked::Answered(here)
            );
            assert_eq!(
                look(Path::new("/net-t5-quiet/a"), || std::thread::sleep(
                    Duration::from_secs(1)
                )),
                Looked::NotAnswering
            );
            assert_eq!(
                storage_of(Path::new("/net-t5-quiet/a")),
                Storage::NotAnswering
            );
        });
        assert!(current_gate().is_none());
    }

    /// Missing, disconnected, no permission and not answering stay apart.
    #[test]
    fn the_four_ways_of_not_being_there_stay_apart() {
        let of = |code| Storage::from_error(&std::io::Error::from_raw_os_error(code));
        assert_eq!(of(libc::ENOENT), Storage::Missing);
        assert_eq!(of(libc::EACCES), Storage::NoPermission);
        assert_eq!(of(libc::ENOTCONN), Storage::Disconnected);
        assert_eq!(of(libc::ESTALE), Storage::Disconnected);
        assert_eq!(of(libc::EIO), Storage::NotAnswering);
        assert_eq!(
            of(libc::ELOOP),
            Storage::Unreadable,
            "a loop of links is an answer"
        );
        assert!(!Storage::Unreadable.keeps_last_known());
        assert!(!Storage::Missing.keeps_last_known());
        assert!(Storage::Disconnected.keeps_last_known());
        assert!(Storage::NotAnswering.keeps_last_known());
    }

    /// Owner: repeated retries must not pile up threads. A share set aside
    /// is not asked again by later gates (later Refreshes) while its look is
    /// out, so no further thread is started for it.
    #[test]
    fn later_gates_start_no_new_thread_for_a_share_still_out() {
        let (release, held) = channel::<()>();
        let first = gate("/net-later-test", 100);
        assert_eq!(
            first.ask(Path::new("/net-later-test/x"), move || held.recv().is_ok()),
            None
        );
        for _ in 0..10 {
            let again = gate("/net-later-test", 100);
            let started = Instant::now();
            assert_eq!(again.ask(Path::new("/net-later-test/x"), || true), None);
            assert!(started.elapsed() < Duration::from_millis(50));
            assert!(
                again.state.lock().unwrap().workers.is_empty(),
                "no thread started"
            );
        }
        // The share may already be set aside by another test: then the
        // look never ran and nothing waits for this.
        let _ = release.send(());
    }

    /// A long look in a check: ticks keep it going; a folder that does not
    /// answer is noted for the check, which names it.
    #[test]
    fn a_long_look_in_a_check_ticks_and_a_silent_place_is_noted() {
        let gate = Arc::new(two_shares("t6", 150));
        with_gate(&gate, || {
            let walked = look_while_progressing(Path::new("/net-t6-busy/saves"), || {
                for _ in 0..8 {
                    std::thread::sleep(Duration::from_millis(60));
                    still_going();
                }
                8
            });
            assert_eq!(walked, Looked::Answered(8));
            let quiet = Path::new("/net-t6-quiet/saves");
            if look_while_progressing(quiet, || std::thread::sleep(Duration::from_secs(2)))
                == Looked::NotAnswering
            {
                note_not_answering(quiet);
                note_not_answering(quiet);
            }
        });
        assert_eq!(
            gate.not_answering(),
            [(PathBuf::from("/net-t6-quiet/saves"), Storage::NotAnswering)]
        );
    }

    /// A write looks afresh before writing and is refused, at once, while
    /// the save's drive does not answer; it goes on once the drive is back.
    #[test]
    fn a_write_to_a_save_on_a_silent_drive_is_refused_at_once() {
        let (release, held) = channel::<()>();
        let first = Arc::new(gate("/net-write-test", 100));
        let save = Path::new("/net-write-test/game.srm");
        assert_eq!(first.ask(save, move || held.recv().is_ok()), None);
        let started = Instant::now();
        let refused = refuse_unless_answering_on(&Arc::new(gate("/net-write-test", 100)), save);
        assert!(started.elapsed() < Duration::from_millis(50));
        let why = refused.expect_err("refused while the drive does not answer");
        assert!(
            why.contains("not answering, so nothing was changed"),
            "{why}"
        );
        let _ = release.send(());
        let until = Instant::now() + Duration::from_secs(5);
        while stuck(|mounts| mounts.contains(Path::new("/net-write-test"))) {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        // Back: the fresh look answers (the file is not there on this test
        // machine, which is an answer) and the writer's own checks follow.
        assert_eq!(
            refuse_unless_answering_on(&Arc::new(gate("/net-write-test", 100)), save),
            Ok(())
        );
    }

    /// Review R2: several threads asking at one mount queue on its thread;
    /// each look's time starts when it begins, so none is given up for the
    /// time it waited behind the others.
    #[test]
    fn looks_queued_on_one_mount_each_get_their_own_time() {
        let gate = Arc::new(gate("/net-queue-test", 300));
        let askers: Vec<_> = (0..4)
            .map(|n| {
                let gate = Arc::clone(&gate);
                std::thread::spawn(move || {
                    gate.ask(Path::new("/net-queue-test/a"), move || {
                        std::thread::sleep(Duration::from_millis(150));
                        n
                    })
                })
            })
            .collect();
        let answers: Vec<_> = askers.into_iter().map(|a| a.join().unwrap()).collect();
        assert!(answers.iter().all(Option::is_some), "{answers:?}");
    }

    /// A mount that did not answer is left alone for a while, then asked
    /// again: a drive that was only busy is not written off for good.
    #[test]
    fn a_mount_that_did_not_answer_is_looked_at_again_later() {
        let gate = gate("/net-again-test", 100).with_look_again_after(Duration::from_millis(400));
        let file = Path::new("/net-again-test/a");
        assert_eq!(
            gate.ask(file, || std::thread::sleep(Duration::from_millis(300))),
            None,
            "no answer in time"
        );
        assert_eq!(gate.ask(file, || 1), None, "set aside meanwhile");
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(gate.ask(file, || 2), Some(2), "asked again, and it answers");
    }

    /// Review F1: a look that panics answers nothing, and its mount is not
    /// set aside: the next look there answers.
    #[test]
    fn a_look_that_panics_does_not_set_its_mount_aside() {
        let gate = gate("/net-panic-test", 300);
        let file = Path::new("/net-panic-test/a");
        assert_eq!(
            gate.ask(file, || -> u8 { panic!("a look that fails") }),
            None
        );
        assert!(!stuck(
            |mounts| mounts.contains(Path::new("/net-panic-test"))
        ));
        assert_eq!(gate.ask(file, || 4), Some(4));
    }

    /// Review R3, and a library called disconnected because one later look at
    /// its busy disk took 3 s: a local disk gets the longer time for every
    /// look. One that does not answer in that time either is given up.
    #[test]
    fn a_sleeping_or_busy_local_disk_is_not_called_silent() {
        let table =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:33 / /disk-sleepy rw - ext4 /dev/c rw\n";
        let gate = PathGate::with(
            StorageMap::from_mountinfo(table),
            Duration::from_millis(100),
            NO_TOTAL,
        )
        .with_local_wait(Duration::from_millis(1500))
        .bounding_local_except(None);
        let file = Path::new("/disk-sleepy/saves");
        for look in ["asleep", "busy later"] {
            assert_eq!(
                gate.ask(file, || std::thread::sleep(Duration::from_millis(400))),
                Some(()),
                "{look}"
            );
        }
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(
            gate.ask(file, move || held.recv().is_ok()),
            None,
            "a disk that never answers is given up"
        );
        drop(release);
    }

    /// Review R4: the mount is chosen by where a path really is. A folder on
    /// a directly asked drive that links to a share is looked at on the
    /// share's thread, without following the link on this thread.
    #[test]
    fn a_link_to_a_share_is_looked_at_as_the_share() {
        let home = tempfile::tempdir().unwrap();
        let link = home.path().join("saves");
        std::os::unix::fs::symlink("/net-link-test/saves", &link).unwrap();
        let gate = gate("/net-link-test", 100);
        assert_eq!(
            gate.real_spelling(&link),
            PathBuf::from("/net-link-test/saves")
        );
        let here = std::thread::current().id();
        assert_ne!(
            gate.ask(&link.join("a.srm"), || std::thread::current().id()),
            Some(here),
            "asked on the share's thread"
        );
    }

    /// r13: the walk through links takes no lock, so many threads may ask
    /// at once. Each answer is what one thread alone gets, and a link made as
    /// the last name after its folder was remembered is still followed, onto
    /// the share's own thread (the remembered real folder and the last name
    /// are walked on every look).
    #[test]
    fn links_are_followed_alike_from_many_threads_and_a_new_link_is_seen() {
        let home = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(home.path()).unwrap();
        std::fs::create_dir_all(base.join("real/dir")).unwrap();
        std::fs::write(base.join("real/dir/f.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        std::os::unix::fs::symlink("f.txt", base.join("real/dir/f.link")).unwrap();
        let gate = std::sync::Arc::new(gate("/net-lockless-test", 100));
        let asked = [
            (base.join("link/dir/f.txt"), base.join("real/dir/f.txt")),
            (base.join("link/dir/f.link"), base.join("real/dir/f.txt")),
            (base.join("real/dir/f.link"), base.join("real/dir/f.txt")),
            (base.join("link/dir/none"), base.join("real/dir/none")),
        ];
        for (path, real) in &asked {
            assert_eq!(&gate.real_spelling(path), real, "{}", path.display());
        }
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (gate, asked) = (gate.clone(), asked.clone());
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        for (path, real) in &asked {
                            assert_eq!(&gate.real_spelling(path), real);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // Its folder is remembered; the link made now is still followed.
        let late = base.join("link/dir/late");
        assert_eq!(gate.real_spelling(&late), base.join("real/dir/late"));
        std::os::unix::fs::symlink("/net-lockless-test/x", base.join("real/dir/late")).unwrap();
        assert_eq!(
            gate.real_spelling(&late),
            PathBuf::from("/net-lockless-test/x")
        );
        let here = std::thread::current().id();
        assert_ne!(
            gate.ask(&late, || std::thread::current().id()),
            Some(here),
            "asked on the share's thread"
        );
    }

    /// Writers' tests can make a place act as not answering.
    #[test]
    fn a_pretended_silent_place_is_refused() {
        pretend_not_answering_for_tests(Path::new("/pretend-silent"));
        let why = refuse_unless_answering(Path::new("/pretend-silent/a.srm")).unwrap_err();
        assert!(why.contains("not answering, so nothing was changed"));
    }

    /// ORACLE U1: the save folder IS the drive's mount point. Pulled out, the
    /// empty folder it was mounted on is there: with the drive remembered
    /// and gone from the table, that is disconnected, and the record is
    /// kept (not replaced). A folder with things in it is read as before.
    #[test]
    fn the_empty_folder_a_pulled_out_drive_was_mounted_on_is_disconnected() {
        let home = tempfile::tempdir().unwrap();
        let point = home.path().join("usb");
        std::fs::create_dir(&point).unwrap();
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:49 / {} rw - vfat /dev/d rw\n",
            point.display()
        );
        let plugged = PathGate::with(StorageMap::from_mountinfo(&table), WAIT, NO_TOTAL);
        plugged.note_answered(&point);
        let known = plugged.remembered_mounts();
        assert_eq!(known.get(&point), Some(&point));
        let pulled = Arc::new(gate("/net-u1-unused", 200));
        pulled.remember_mounts(known.clone());
        assert_eq!(
            pulled.judged(&point, Storage::Present),
            Storage::Disconnected
        );
        assert_eq!(
            with_gate(&pulled, || storage_of(&point)),
            Storage::Disconnected
        );
        assert!(matches!(
            with_gate(&pulled, || list_folder(&point)),
            Looked::Answered(Err(_))
        ));
        assert_eq!(
            pulled.not_answering(),
            [(point.clone(), Storage::Disconnected)]
        );
        // The record stays as it was: the next check judges the same way.
        assert_eq!(pulled.remembered_mounts(), known);
        // Something in it (written there meanwhile): read as before.
        std::fs::write(point.join("a.srm"), b"x").unwrap();
        assert_eq!(pulled.judged(&point, Storage::Present), Storage::Present);
    }

    /// ORACLE U2: the save folder is a link onto the drive. Remembered by
    /// where it really is, so the dangling link is judged by that drive.
    #[test]
    fn a_link_onto_a_pulled_out_drive_is_disconnected() {
        let home = tempfile::tempdir().unwrap();
        let link = home.path().join("saves");
        std::os::unix::fs::symlink("/media-u2-test/retroarch/saves", &link).unwrap();
        let plugged = PathGate::with(
            StorageMap::from_mountinfo(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:49 / /media-u2-test rw - vfat /dev/d rw\n",
            ),
            WAIT,
            NO_TOTAL,
        );
        // As the check saw it while plugged in: under its real spelling.
        plugged.note_answered(Path::new("/media-u2-test/retroarch/saves"));
        let pulled = gate("/net-u2-unused", 200);
        pulled.remember_mounts(plugged.remembered_mounts());
        assert_eq!(
            pulled.judged(&link, Storage::Missing),
            Storage::Disconnected
        );
        // Never remembered: missing, as before.
        let fresh = gate("/net-u2-unused", 200);
        assert_eq!(fresh.judged(&link, Storage::Missing), Storage::Missing);
    }

    /// ORACLE backstop: one emulator's discovery that never answers (a look
    /// inside it was missed) does not hold up the next emulator; it is
    /// named, not started again while it still hangs, and its late answer
    /// is thrown away.
    #[test]
    fn a_discovery_that_never_answers_does_not_hold_up_the_next_emulator() {
        let gate = Arc::new(gate("/net-job-unused", 200));
        let (release, held) = channel::<()>();
        let started = Instant::now();
        let (first, second, again) = with_gate(&gate, || {
            let first = bounded_job_within("JobTestA", Duration::from_millis(300), move || {
                held.recv().is_ok()
            });
            let second = bounded_job_within("JobTestB", Duration::from_millis(300), || 7);
            let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ran_again = Arc::clone(&ran);
            let again = bounded_job_within("JobTestA", Duration::from_millis(300), move || {
                ran_again.store(true, Ordering::SeqCst);
            });
            assert!(!ran.load(Ordering::SeqCst), "started again while it hangs");
            (first, second, again)
        });
        assert!(started.elapsed() < Duration::from_secs(2), "held up");
        assert_eq!(first, Looked::NotAnswering);
        assert_eq!(second, Looked::Answered(7));
        assert_eq!(again, Looked::NotAnswering);
        assert_eq!(gate.jobs_not_answering(), ["JobTestA".to_string()]);
        // Its late answer goes nowhere. This check does not ask it again;
        // once it has returned, the next check (a new gate, as every Refresh
        // makes) runs it again.
        let _ = release.send(());
        std::thread::sleep(Duration::from_millis(100));
        let job = || bounded_job_within("JobTestA", Duration::from_millis(300), || 1);
        assert_eq!(with_gate(&gate, job), Looked::NotAnswering);
        let next_check = Arc::new(self::gate("/net-job-unused", 200));
        assert_eq!(with_gate(&next_check, job), Looked::Answered(1));
    }

    /// A job's own looks go through the gate: one at a silent drive inside
    /// it is given up and named by its place, and the job answers.
    #[test]
    fn looks_inside_a_job_still_go_through_the_gate() {
        let gate = Arc::new(gate("/net-job-inner-test", 200));
        let (release, held) = channel::<()>();
        let _ = gate.ask(Path::new("/net-job-inner-test/x"), move || {
            held.recv().is_ok()
        });
        let answer = with_gate(&gate, || {
            bounded_job_within("JobTestC", Duration::from_secs(5), || {
                storage_of(Path::new("/net-job-inner-test/cards"))
            })
        });
        assert_eq!(answer, Looked::Answered(Storage::NotAnswering));
        assert!(gate.jobs_not_answering().is_empty());
        let _ = release.send(());
    }

    /// Review: limits never add up. After one job of a check is given up,
    /// a second one that also never answers is given up within the gate's
    /// usual wait, not a second full limit.
    #[test]
    fn a_second_job_that_never_answers_gets_only_the_usual_wait() {
        let gate = Arc::new(gate("/net-job-sum-unused", 200));
        let (release_a, held_a) = channel::<()>();
        let (release_b, held_b) = channel::<()>();
        with_gate(&gate, || {
            let _ = bounded_job_within("JobSumA", Duration::from_millis(800), move || {
                held_a.recv().is_ok()
            });
            let started = Instant::now();
            let second = bounded_job_within("JobSumB", Duration::from_millis(800), move || {
                held_b.recv().is_ok()
            });
            assert_eq!(second, Looked::NotAnswering);
            assert!(
                started.elapsed() < Duration::from_millis(600),
                "{:?}",
                started.elapsed()
            );
        });
        let _ = (release_a.send(()), release_b.send(()));
    }

    /// Window 2026-12-24: a link in a folder on EmuWiz's own drive, which is
    /// mounted inside a bounded one, onto a silent drive: the link is
    /// followed, and the look is given up instead of run directly.
    #[test]
    fn a_link_on_a_drive_mounted_inside_another_is_followed() {
        let own = tempfile::tempdir().unwrap();
        let link = own.path().join("saves");
        std::os::unix::fs::symlink("/net-nested-link-test/retroarch/saves", &link).unwrap();
        let table = format!(
            "1 1 0:40 / / rw - nfs4 a:/root rw\n2 1 8:1 / {} rw - ext4 /dev/a rw\n3 1 0:58 / /net-nested-link-test rw - nfs4 a:/x rw\n",
            own.path().display()
        );
        let gate = Arc::new(
            PathGate::with(
                StorageMap::from_mountinfo(&table),
                Duration::from_millis(200),
                NO_TOTAL,
            )
            .bounding_local_except(Some(own.path())),
        );
        let (release, held) = channel::<()>();
        let _ = gate.ask(Path::new("/net-nested-link-test/x"), move || {
            held.recv().is_ok()
        });
        let started = Instant::now();
        let listed = with_gate(&gate, || list_folder(&link));
        assert!(started.elapsed() < Duration::from_secs(2), "held up");
        assert!(matches!(listed, Looked::NotAnswering), "{listed:?}");
        let _ = release.send(());
    }

    /// A profile folder with a relative link ("../drive/saves") into a
    /// drive that does not answer; that drive's folder holds a further link
    /// out of it. `nfs_root`: the root is a share and `own` is mounted
    /// inside it. The look must be given up at the drive: following on
    /// inside it (review: by spelling, ".." made it look like the own drive)
    /// would read the drive directly.
    fn relative_link_into_a_silent_drive(
        nfs_root: bool,
        test_mount: &str,
    ) -> Looked<std::io::Result<Vec<(PathBuf, bool)>>> {
        let own = tempfile::tempdir().unwrap();
        let drive = own.path().join("drive");
        std::fs::create_dir_all(own.path().join("profile")).unwrap();
        std::fs::create_dir(&drive).unwrap();
        std::os::unix::fs::symlink(format!("/{test_mount}/elsewhere"), drive.join("saves"))
            .unwrap();
        let link = own.path().join("profile/saves");
        std::os::unix::fs::symlink("../drive/saves", &link).unwrap();
        let root = if nfs_root {
            format!(
                "1 1 0:40 / / rw - nfs4 a:/root rw\n2 1 8:1 / {} rw - ext4 /dev/a rw\n",
                own.path().display()
            )
        } else {
            "1 1 8:1 / / rw - ext4 /dev/a rw\n".to_string()
        };
        // The drive is mounted inside the own drive (mount 2) when that has
        // its own mount, as the kernel records it.
        let parent = if nfs_root { 2 } else { 1 };
        let table = format!(
            "{root}3 {parent} 0:61 / {} rw - nfs4 a:/x rw\n",
            drive.display()
        );
        let own_point = if nfs_root {
            own.path().to_path_buf()
        } else {
            PathBuf::from("/")
        };
        let gate = Arc::new(
            PathGate::with(
                StorageMap::from_mountinfo(&table),
                Duration::from_millis(200),
                NO_TOTAL,
            )
            .bounding_local_except(Some(&own_point)),
        );
        let (release, held) = channel::<()>();
        let _ = gate.ask(&drive.join("x"), move || held.recv().is_ok());
        let started = Instant::now();
        let listed = with_gate(&gate, || list_folder(&link));
        assert!(started.elapsed() < Duration::from_secs(2), "held up");
        let _ = release.send(());
        listed
    }

    /// Review: home on the own drive "/", a relative link onto a silent
    /// drive: given up there, never read directly.
    #[test]
    fn a_relative_link_onto_a_silent_drive_is_given_up() {
        let listed = relative_link_into_a_silent_drive(false, "net-rel-escape-test");
        assert!(matches!(listed, Looked::NotAnswering), "{listed:?}");
    }

    /// The same relative link in a profile on the own drive mounted inside
    /// a bounded one.
    #[test]
    fn a_relative_link_on_a_nested_own_drive_is_given_up() {
        let listed = relative_link_into_a_silent_drive(true, "net-relnest-escape-test");
        assert!(matches!(listed, Looked::NotAnswering), "{listed:?}");
    }
}

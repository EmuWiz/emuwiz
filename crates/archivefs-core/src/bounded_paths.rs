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
use std::sync::atomic::{AtomicU64, Ordering};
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
    let mut held = STUCK.lock().unwrap_or_else(|held| held.into_inner());
    change(held.get_or_insert_with(HashSet::new))
}

type Look = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    /// One look thread per mount: a mount that does not answer holds only its
    /// own thread, never the looks at another mount.
    workers: HashMap<PathBuf, Sender<Look>>,
    spent: HashMap<PathBuf, Duration>,
    /// By folder: its mount, or none when it is asked directly. The mount
    /// table is long.
    folders: HashMap<PathBuf, Option<PathBuf>>,
}

thread_local! {
    /// Set on a gate's look threads: a look asked from inside a look runs
    /// directly, so it never waits on itself.
    static IN_LOOK: Cell<bool> = const { Cell::new(false) };
    /// The gate of the reading check running on this thread ([`with_gate`]).
    static SCOPED: RefCell<Option<Arc<PathGate>>> = const { RefCell::new(None) };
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
}

impl Storage {
    /// What an error from a look says. Anything that is not a clear answer
    /// from the storage counts as not answering, never as missing.
    pub fn from_error(error: &std::io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR) => Self::Missing,
            Some(libc::EACCES | libc::EPERM) => Self::NoPermission,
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
/// storage does not answer is noted for the check ([`note_not_answering`]).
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
                .collect()
        })
    });
    if listed == Looked::NotAnswering {
        note_not_answering(folder);
    }
    listed
}

/// Before a save is written (restore, backup, delete, adopt): one fresh look
/// at `save`'s storage with a time limit, on a gate of its own. Refuses,
/// with what to say, when the storage does not answer or is disconnected;
/// the writer's own checks follow when it answers.
pub fn refuse_unless_answering(save: &Path) -> Result<(), String> {
    refuse_unless_answering_on(&Arc::new(PathGate::new()), save)
}

fn refuse_unless_answering_on(gate: &Arc<PathGate>, save: &Path) -> Result<(), String> {
    match with_gate(gate, || storage_of(save)) {
        Storage::NotAnswering => Err(format!(
            "The drive with {} is not answering, so nothing was changed. Try again once it answers.",
            save.display()
        )),
        Storage::Disconnected => Err(format!(
            "The drive with {} is disconnected, so nothing was changed. Connect it and try again.",
            save.display()
        )),
        Storage::Present | Storage::Missing | Storage::NoPermission => Ok(()),
    }
}

/// The storage state of `path` (one look, links not followed), through this
/// thread's gate when a check is running.
pub fn storage_of(path: &Path) -> Storage {
    let asked = path.to_path_buf();
    match look(path, move || std::fs::symlink_metadata(&asked).map(|_| ())) {
        Looked::NotAnswering => Storage::NotAnswering,
        Looked::Answered(Ok(())) => Storage::Present,
        Looked::Answered(Err(error)) => Storage::from_error(&error),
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
    budget: Duration,
    /// Local disks are bounded too, except the one named here (EmuWiz's own
    /// data); without it local disks are asked directly.
    bound_local: Option<Option<PathBuf>>,
    state: Mutex<State>,
    /// Save places a check left unread because their storage did not answer.
    noted: Mutex<Vec<(PathBuf, Storage)>>,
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
            budget,
            bound_local: None,
            state: Mutex::default(),
            noted: Mutex::default(),
        }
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
        let (mount, worker, wait) = {
            let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            let Some(mount) = self.bounded_mount(&mut state, path) else {
                drop(state);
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
            let spent = state.spent.get(&mount).copied().unwrap_or_default();
            if spent >= self.budget || stuck(|mounts| mounts.contains(&mount)) {
                return None;
            }
            let worker = match state.workers.get(&mount) {
                Some(worker) => worker.clone(),
                None => {
                    let (worker, looks) = channel::<Look>();
                    std::thread::Builder::new()
                        .name("path-look".into())
                        .spawn(move || {
                            IN_LOOK.set(true);
                            looks.into_iter().for_each(|look| look());
                        })
                        .ok()?;
                    state.workers.insert(mount.clone(), worker.clone());
                    worker
                }
            };
            (
                mount,
                worker,
                self.wait.min(self.budget.saturating_sub(spent)),
            )
        };
        // The state is not held while waiting: looks at other mounts go on.
        let (answer, answers) = channel();
        let started = Instant::now();
        if worker
            .send(Box::new(move || drop(answer.send(look()))))
            .is_err()
        {
            let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            state.workers.remove(&mount);
            return None;
        }
        let found = match progress {
            None => answers.recv_timeout(wait).ok(),
            Some(progress) => loop {
                match answers.recv_timeout(Duration::from_millis(50).min(wait)) {
                    Ok(answer) => break Some(answer),
                    Err(RecvTimeoutError::Disconnected) => break None,
                    Err(RecvTimeoutError::Timeout) if progress.quiet_for() >= wait => break None,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            },
        };
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
        let spent = state.spent.entry(mount.clone()).or_default();
        *spent = spent.saturating_add(started.elapsed());
        if found.is_none() || started.elapsed() >= SLOW {
            log::debug!(
                "path gate: a look on {} took {} ms{}",
                mount.display(),
                started.elapsed().as_millis(),
                if found.is_none() {
                    " and did not answer; mount set aside"
                } else {
                    ""
                }
            );
        }
        if found.is_none() {
            state.spent.insert(mount.clone(), self.budget);
            // Its thread may never come back: the next look at this mount gets
            // another, once this one has returned and cleared its mark.
            state.workers.remove(&mount);
            stuck(|mounts| mounts.insert(mount.clone()));
            let _ = worker.send(Box::new(move || {
                stuck(|mounts| mounts.remove(&mount));
            }));
        }
        found
    }

    /// The mount `path` is on when looks there are bounded: any mount that is
    /// not a local disk, and local disks too when bounded (except EmuWiz's
    /// own). A path that is itself a mount is asked for by itself.
    fn bounded_mount(&self, state: &mut State, path: &Path) -> Option<PathBuf> {
        let find = || {
            let mount = self.storage.mount_point_of(path).unwrap_or(Path::new("/"));
            let bounded = match (&self.bound_local, self.storage.class_of(path)) {
                (_, class) if class != StorageClass::Local => true,
                (Some(own), _) => own.as_deref() != Some(mount),
                (None, _) => false,
            };
            bounded.then(|| mount.to_path_buf())
        };
        let Some(folder) = path.parent() else {
            return find();
        };
        if self.points.contains(path) {
            return find();
        }
        if let Some(known) = state.folders.get(folder) {
            return known.clone();
        }
        let found = find();
        state.folders.insert(folder.to_path_buf(), found.clone());
        found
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

    fn two_shares(wait_ms: u64) -> PathGate {
        let table = "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /net-quiet-a rw - nfs4 a:/x rw\n3 1 0:51 / /net-busy-b rw - nfs4 b:/x rw\n";
        PathGate::with(
            StorageMap::from_mountinfo(table),
            Duration::from_millis(wait_ms),
            NO_TOTAL,
        )
    }

    /// Owner 2026-12-24: one drive that does not answer must not delay the
    /// others. Its look waits on its own thread; the state is not held while
    /// waiting, so a look at another share answers at once meanwhile.
    #[test]
    fn a_silent_share_does_not_delay_looks_at_another() {
        let gate = Arc::new(two_shares(400));
        let (release, held) = channel::<()>();
        let quiet = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || {
            quiet.ask(Path::new("/net-quiet-a/saves"), move || held.recv().is_ok())
        });
        std::thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        assert_eq!(gate.ask(Path::new("/net-busy-b/saves"), || 7), Some(7));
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
        let gate = two_shares(150);
        let path = Path::new("/net-busy-b/big.srm");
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
        let other = two_shares(150);
        let stalled = other.ask_while_progressing(Path::new("/net-quiet-a/big.srm"), |progress| {
            progress.tick();
            std::thread::sleep(Duration::from_secs(2));
        });
        assert_eq!(stalled, None);
    }

    /// A look asked from inside a look runs directly: it never waits on the
    /// thread it is running on.
    #[test]
    fn a_look_inside_a_look_does_not_wait_on_itself() {
        let gate = Arc::new(two_shares(300));
        let inner = Arc::clone(&gate);
        let answer = gate.ask(Path::new("/net-busy-b/a"), move || {
            inner.ask(Path::new("/net-busy-b/b"), || 5)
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

    /// The scope: looks go through the check's gate inside it, directly
    /// outside, and the gate before is back afterwards.
    #[test]
    fn the_scoped_gate_holds_for_the_check_only() {
        assert!(current_gate().is_none());
        let here = std::thread::current().id();
        assert_eq!(
            look(Path::new("/net-busy-b/a"), move || std::thread::current()
                .id()),
            Looked::Answered(here),
            "no check running: asked directly"
        );
        let gate = Arc::new(two_shares(100));
        with_gate(&gate, || {
            assert!(current_gate().is_some());
            assert_ne!(
                look(Path::new("/net-busy-b/a"), || std::thread::current().id()),
                Looked::Answered(here)
            );
            assert_eq!(
                look(Path::new("/net-quiet-a/a"), || std::thread::sleep(
                    Duration::from_secs(1)
                )),
                Looked::NotAnswering
            );
            assert_eq!(
                storage_of(Path::new("/net-quiet-a/a")),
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
        let gate = Arc::new(two_shares(150));
        with_gate(&gate, || {
            let walked = look_while_progressing(Path::new("/net-busy-b/saves"), || {
                for _ in 0..8 {
                    std::thread::sleep(Duration::from_millis(60));
                    still_going();
                }
                8
            });
            assert_eq!(walked, Looked::Answered(8));
            let quiet = Path::new("/net-quiet-a/saves");
            if look_while_progressing(quiet, || std::thread::sleep(Duration::from_secs(2)))
                == Looked::NotAnswering
            {
                note_not_answering(quiet);
                note_not_answering(quiet);
            }
        });
        assert_eq!(
            gate.not_answering(),
            [(PathBuf::from("/net-quiet-a/saves"), Storage::NotAnswering)]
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
}

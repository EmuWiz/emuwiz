//! Trying the installed-games refresh again when the library database was
//! busy.
//!
//! The Library load looks at what RPCS3 has installed and writes the result
//! to EmuWiz's own library database. When that write fails (another writer
//! held the database), the result used to be dropped, so a game installed in
//! the meantime stayed missing until the next load. A failed write now hands
//! its result to one background retrier, which tries again a few times with
//! growing pauses:
//!
//! - never on the window thread (its own worker thread);
//! - one retrier at a time: a newer failed result replaces the waiting one;
//! - every look that gets an answer takes a newer "generation" before it
//!   writes ([`Retrier::begin_look`]), which makes any waiting result stale
//!   and drops it; an attempt checks, under the same gate that look's write
//!   holds, that its result is still the newest right before it writes, so an
//!   older result is never written after a newer look;
//! - a look that got no answer in time says nothing about what is installed:
//!   it neither replaces nor discards a waiting result;
//! - SQLite admits one writer at a time, so an attempt never overlaps a write
//!   that is running: it waits for the database's own busy limit and, if the
//!   database is still held, counts as a failed attempt;
//! - nothing starts or continues once [`Retrier::close`] was called (the app is
//!   closing); a sleeping retrier wakes at once and ends.
//!
//! The games already known stay listed throughout: nothing is removed by a
//! failed or retried write. Success that changed something asks the window
//! to load the Library again; a retrier that gives up says so once.

use archivefs_core::Database;
use archivefs_core::launch::installed_game::{InstalledFolderReport, InstallerKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

/// The pauses before each attempt: four tries in about 1.5 minutes.
pub(super) const PAUSES: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(6),
    Duration::from_secs(20),
    Duration::from_secs(60),
];

/// The one sentence shown when every try failed and there are games the
/// library does not know yet.
pub(super) const GAVE_UP: &str = "EmuWiz found newly installed games but could not add them to your library just now; it tries again the next time the library loads.";

/// How a retrier ended, for the window to pick up once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// The write went through and changed the library: load it again.
    Refreshed,
    /// Every try failed, and newly installed games are waiting.
    GaveUp,
}

type Job = (PathBuf, Vec<InstalledFolderReport>);

/// A waiting result and the generation of the look it came from.
type Waiting = (u64, Job);

pub(super) struct Retrier {
    pending: Mutex<Option<Waiting>>,
    /// The generation of the newest look that got an answer.
    latest: AtomicU64,
    /// Held around every write of a look's result, so "still the newest" and
    /// the write are one step.
    gate: Mutex<()>,
    running: AtomicBool,
    closing: Mutex<bool>,
    wake: Condvar,
    ended: Mutex<Option<End>>,
    repaint: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// How many tries a result has had: a result that is not the one the last
/// try was for starts again from none.
fn tries_counted(tried: usize, last: Option<u64>, current: u64) -> usize {
    if last.is_some_and(|last| last != current) {
        0
    } else {
        tried
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The shared retrier of the running app.
pub(super) static RETRIER: LazyLock<Arc<Retrier>> = LazyLock::new(|| Arc::new(Retrier::new()));

/// Whether a change to the library was cut off, so that it opens again only
/// after its repair. Trying again is no use until then, and there is nothing
/// to say about installed games: the load after the repair looks again.
/// Reads only the journal's header and the lock table.
pub(super) fn needs_repair(path: &Path) -> bool {
    matches!(
        archivefs_core::interrupted_write(path),
        Ok(archivefs_core::InterruptedWrite::NeedsRecovery)
    )
}

/// Whether `reports` holds a game the library does not know. False when the
/// library cannot be read now: nothing is said that is not known.
fn found_new_games(path: &Path, reports: &[InstalledFolderReport]) -> bool {
    if reports.iter().all(|report| report.records.is_empty()) {
        return false;
    }
    let Ok(known) =
        Database::open_read_only(path).and_then(|database| database.installed_game_rows())
    else {
        return false;
    };
    reports
        .iter()
        .flat_map(|report| &report.records)
        .any(|found| !known.iter().any(|row| row.identity == found.identity))
}

/// One write of a look's result. `Ok(true)` when it changed the library.
pub(super) fn write(path: &Path, reports: &[InstalledFolderReport]) -> Result<bool, String> {
    Database::open_existing(path)
        .and_then(|mut database| {
            database.sync_installed_game_folders(InstallerKind::Rpcs3, reports)
        })
        .map(|outcome| outcome.added + outcome.refreshed + outcome.no_longer_installed > 0)
        .map_err(|error| error.to_string())
}

impl Retrier {
    pub(super) fn new() -> Self {
        Self {
            pending: Mutex::new(None),
            latest: AtomicU64::new(0),
            gate: Mutex::new(()),
            running: AtomicBool::new(false),
            closing: Mutex::new(false),
            wake: Condvar::new(),
            ended: Mutex::new(None),
            repaint: Mutex::new(None),
        }
    }

    /// What to call when a retrier has something for the window to pick up.
    pub(super) fn on_end(&self, repaint: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.repaint) = Some(repaint);
    }

    /// Hands a failed write's result over to be tried again after each of
    /// `pauses`. A retrier that is already waiting takes the newer result
    /// instead of a second one starting.
    pub(super) fn start(
        self: &Arc<Self>,
        path: &Path,
        reports: Vec<InstalledFolderReport>,
        pauses: &'static [Duration],
    ) {
        if *lock(&self.closing) {
            return;
        }
        let mut pending = lock(&self.pending);
        *pending = Some((
            self.latest.load(Ordering::Acquire),
            (path.to_path_buf(), reports),
        ));
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("installed-games-retry".into())
            .spawn(move || me.run(pauses));
        if spawned.is_err() {
            *pending = None;
            self.running.store(false, Ordering::Release);
        }
    }

    /// A look that got an answer is about to write its result: it is now the
    /// newest, and any waiting older result is stale. Keep the guard until
    /// the write has finished (and, when it failed, [`Self::start`] has
    /// taken the result over).
    pub(super) fn begin_look(&self) -> MutexGuard<'_, ()> {
        let gate = lock(&self.gate);
        self.latest.fetch_add(1, Ordering::AcqRel);
        *lock(&self.pending) = None;
        gate
    }

    /// Writes `job` only if it is still the newest result, with the gate held
    /// so no newer look can slip in between the check and the write. `None`
    /// when a newer look has taken over.
    fn attempt(&self, job: &Waiting) -> Option<Result<bool, String>> {
        let _gate = lock(&self.gate);
        if self.latest.load(Ordering::Acquire) != job.0 {
            return None;
        }
        if super::library_repair::holds_automatic_changes_to(&(job.1).0) {
            return Some(Err("the repair can still be undone".into()));
        }
        Some(write(&(job.1).0, &(job.1).1))
    }

    /// The last try failed: true when that result is still the waiting one
    /// (it is dropped, and the person is told). False when a newer result is
    /// waiting, or a newer look has already written: nothing is said then.
    fn gave_up_for(&self, generation: u64) -> bool {
        let mut pending = lock(&self.pending);
        if pending.as_ref().map(|waiting| waiting.0) == Some(generation) {
            *pending = None;
            return true;
        }
        false
    }

    /// The app is closing: no further attempt starts, and a waiting retrier
    /// ends at once.
    pub(super) fn close(&self) {
        *lock(&self.closing) = true;
        *lock(&self.pending) = None;
        self.wake.notify_all();
    }

    /// How the last retrier ended, once.
    pub(super) fn take_end(&self) -> Option<End> {
        lock(&self.ended).take()
    }

    /// Waits `pause`; false when the app closed meanwhile.
    fn sleep(&self, pause: Duration) -> bool {
        let closing = lock(&self.closing);
        let (closing, _) = self
            .wake
            .wait_timeout_while(closing, pause, |closing| !*closing)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !*closing
    }

    fn finish(&self, end: End) {
        *lock(&self.ended) = Some(end);
        if let Some(repaint) = lock(&self.repaint).as_ref() {
            repaint();
        }
    }

    fn run(&self, pauses: &[Duration]) {
        loop {
            self.run_once(pauses);
            // A result that arrived while the last one was ending gets its
            // own round; otherwise this retrier is done.
            let pending = lock(&self.pending);
            if pending.is_none() || *lock(&self.closing) {
                self.running.store(false, Ordering::Release);
                return;
            }
        }
    }

    fn run_once(&self, pauses: &[Duration]) {
        let mut last: Option<Waiting> = None;
        let mut tried = 0;
        while let Some(pause) = pauses.get(tried) {
            if !self.sleep(*pause) {
                return;
            }
            // Dropped by a newer look, or by closing.
            let Some(job) = lock(&self.pending).clone() else {
                return;
            };
            // A newer result that arrived in the middle of a round gets all
            // its own tries, not only the ones that were left.
            let counted = tries_counted(tried, last.as_ref().map(|last| last.0), job.0);
            if counted != tried {
                tried = counted;
                last = Some(job);
                continue;
            }
            tried += 1;
            last = Some(job.clone());
            match self.attempt(&job) {
                // A newer look took over: its own result decides what is left.
                None => return,
                Some(Ok(changed)) => {
                    let mut pending = lock(&self.pending);
                    if pending.as_ref().map(|waiting| waiting.0) == Some(job.0) {
                        *pending = None;
                    }
                    drop(pending);
                    if changed && !*lock(&self.closing) {
                        self.finish(End::Refreshed);
                    }
                    return;
                }
                Some(Err(error)) => {
                    log::debug!("gui_v2 installed games: retry did not go through: {error}");
                    if needs_repair(&(job.1).0) {
                        // Dropped without a word; see `needs_repair`.
                        self.gave_up_for(job.0);
                        return;
                    }
                }
            }
        }
        // Every try failed (closing returned above).
        if let Some((generation, (path, reports))) = last
            && self.gave_up_for(generation)
            && !*lock(&self.closing)
        {
            log::warn!(
                "gui_v2 installed games: gave up refreshing after {} tries",
                pauses.len()
            );
            if found_new_games(&path, &reports) {
                self.finish(End::GaveUp);
            }
        }
    }
}

/// Puts a rollback journal with a live header beside `path`, as a writer that
/// was cut off leaves it.
#[cfg(test)]
pub(super) fn leave_cut_off_journal(path: &Path) {
    let mut journal = vec![0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    journal.resize(4096, 1);
    let mut name = path.as_os_str().to_owned();
    name.push("-journal");
    std::fs::write(name, journal).unwrap();
}

#[cfg(test)]
impl Retrier {
    pub(super) fn waits_for(&self, path: &Path) -> bool {
        lock(&self.pending)
            .as_ref()
            .is_some_and(|waiting| (waiting.1).0 == path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::installed_game::{InstalledGameIdentity, InstalledGameRecord};
    use std::time::Instant;

    const ROOT: &str = "/rpcs3/dev_hdd0/game";
    const FAST: [Duration; 3] = [
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(400),
    ];

    fn report(title_id: &str) -> Vec<InstalledFolderReport> {
        vec![InstalledFolderReport {
            install_root: PathBuf::from(ROOT),
            listed: true,
            complete: true,
            records: vec![InstalledGameRecord {
                identity: InstalledGameIdentity {
                    installer: InstallerKind::Rpcs3,
                    platform: "PS3".into(),
                    stable_id: title_id.into(),
                },
                title: Some("A Game".into()),
                version: Some("01.00".into()),
                install_folder: PathBuf::from(ROOT).join(title_id),
                startable: Ok(()),
            }],
            not_judged: Vec::new(),
        }]
    }

    fn library(dir: &Path) -> PathBuf {
        let path = dir.join("library.sqlite3");
        drop(Database::open_or_create(&path).unwrap());
        path
    }

    fn known(path: &Path) -> usize {
        let database = Database::open_read_only(path).unwrap();
        database.load_library_archives().unwrap().len()
    }

    fn wait_for(retrier: &Retrier) -> End {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(end) = retrier.take_end() {
                return end;
            }
            assert!(Instant::now() < until, "the retrier never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Holds the library's write lock, as another writer would.
    fn hold_write(path: &Path) -> rusqlite::Connection {
        let other = rusqlite::Connection::open(path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        other
    }

    #[test]
    fn a_game_added_while_the_database_was_busy_appears_without_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let reports = report("NPEB00747");

        let other = hold_write(&path);
        // The first refresh fails: the database is held.
        assert!(write(&path, &reports).is_err());
        assert_eq!(known(&path), 0);

        let retrier = Arc::new(Retrier::new());
        retrier.start(&path, reports, &FAST);
        // Released a moment later, as when the other writer finishes.
        std::thread::sleep(Duration::from_millis(150));
        drop(other);

        assert_eq!(wait_for(&retrier), End::Refreshed);
        assert_eq!(known(&path), 1);
    }

    #[test]
    fn a_database_that_stays_busy_ends_with_one_give_up_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let _other = hold_write(&path);
        let retrier = Arc::new(Retrier::new());
        retrier.start(&path, report("NPEB00747"), &FAST);
        assert_eq!(wait_for(&retrier), End::GaveUp);
        assert_eq!(retrier.take_end(), None);
        assert!(!retrier.running.load(Ordering::Acquire));
    }

    /// The library stays busy, but nothing new is waiting: the same games as
    /// before, or none at all. Saying otherwise would not be true.
    #[test]
    fn a_failed_refresh_without_new_games_says_nothing() {
        for reports in [report("NPEB00747"), {
            let mut none = report("NPEB00747");
            none[0].records.clear();
            none
        }] {
            let dir = tempfile::tempdir().unwrap();
            let path = library(dir.path());
            write(&path, &report("NPEB00747")).unwrap();
            let _other = hold_write(&path);
            let retrier = Arc::new(Retrier::new());
            retrier.start(&path, reports, &FAST);
            wait_until_done(&retrier);
            assert_eq!(retrier.take_end(), None);
            assert!(lock(&retrier.pending).is_none());
        }
    }

    fn wait_until_done(retrier: &Retrier) {
        let until = Instant::now() + Duration::from_secs(60);
        while retrier.running.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "the retrier kept running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A library beside the journal of a change that was cut off.
    #[test]
    fn a_library_that_needs_repair_is_not_retried_and_nothing_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        leave_cut_off_journal(&path);
        assert!(needs_repair(&path));
        let retrier = Arc::new(Retrier::new());
        retrier.start(&path, report("NPEB00747"), &FAST);
        wait_until_done(&retrier);
        assert_eq!(retrier.take_end(), None, "no message about installed games");
        assert!(lock(&retrier.pending).is_none());
        assert!(needs_repair(&path), "the journal is left for the repair");
    }

    #[test]
    fn nothing_is_written_after_closing() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let retrier = Arc::new(Retrier::new());
        static SLOW: [Duration; 1] = [Duration::from_secs(30)];
        retrier.start(&path, report("NPEB00747"), &SLOW);
        let started = Instant::now();
        retrier.close();
        let until = started + Duration::from_secs(10);
        while retrier.running.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "the retrier did not end on close");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(known(&path), 0);
        assert_eq!(retrier.take_end(), None);
        // And a later failure starts no new retrier.
        retrier.start(&path, report("NPEB00747"), &FAST);
        assert!(!retrier.running.load(Ordering::Acquire));
    }

    #[test]
    fn a_fresh_successful_write_makes_the_waiting_result_stale() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let retrier = Arc::new(Retrier::new());
        let _other = hold_write(&path);
        retrier.start(&path, report("NPEB00747"), &FAST);
        drop(retrier.begin_look());
        let until = Instant::now() + Duration::from_secs(30);
        while retrier.running.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "the retrier kept running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(retrier.take_end(), None);
    }

    #[test]
    fn a_newer_result_replaces_the_waiting_one_without_a_second_retrier() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let retrier = Arc::new(Retrier::new());
        static SLOW: [Duration; 1] = [Duration::from_secs(30)];
        retrier.start(&path, report("NPEB00747"), &SLOW);
        retrier.start(&path, report("NPEB00748"), &SLOW);
        let job = lock(&retrier.pending).clone().unwrap();
        assert_eq!((job.1).1[0].records[0].identity.stable_id, "NPEB00748");
        retrier.close();
    }

    #[test]
    fn a_newer_result_gets_all_its_own_tries() {
        assert_eq!(tries_counted(0, None, 3), 0);
        assert_eq!(tries_counted(2, Some(3), 3), 2, "same result: tries so far");
        assert_eq!(
            tries_counted(2, Some(3), 4),
            0,
            "newer result starts afresh"
        );
    }

    #[test]
    fn an_older_result_is_not_written_after_a_newer_look() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let retrier = Arc::new(Retrier::new());
        static SLOW: [Duration; 1] = [Duration::from_secs(30)];
        retrier.start(&path, report("NPEB00747"), &SLOW);
        let waiting = lock(&retrier.pending).clone().unwrap();
        // A newer look that got an answer takes over before the attempt.
        drop(retrier.begin_look());
        assert!(retrier.attempt(&waiting).is_none());
        assert_eq!(known(&path), 0);
        retrier.close();
    }

    #[test]
    fn giving_up_is_not_said_when_a_newer_result_is_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = library(dir.path());
        let retrier = Arc::new(Retrier::new());
        static SLOW: [Duration; 1] = [Duration::from_secs(30)];
        let old = retrier.latest.load(Ordering::Acquire);
        {
            let _look = retrier.begin_look();
            retrier.start(&path, report("NPEB00748"), &SLOW);
        }
        // The older result's last try failed, but a newer one is waiting.
        assert!(!retrier.gave_up_for(old));
        assert!(lock(&retrier.pending).is_some(), "the newer result stays");
        let newest = retrier.latest.load(Ordering::Acquire);
        assert!(retrier.gave_up_for(newest));
        assert!(lock(&retrier.pending).is_none());
        retrier.close();
    }
}

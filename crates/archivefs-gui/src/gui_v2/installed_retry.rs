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
//! - a later successful write of a fresh look makes the waiting result stale,
//!   and it is dropped;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

/// The pauses before each attempt: four tries in about 1.5 minutes.
pub(super) const PAUSES: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(6),
    Duration::from_secs(20),
    Duration::from_secs(60),
];

/// The one sentence shown when every try failed.
pub(super) const GAVE_UP: &str = "Some newly installed games could not be added to your library yet; they will appear the next time it loads.";

/// How a retrier ended, for the window to pick up once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// The write went through and changed the library: load it again.
    Refreshed,
    /// Every try failed.
    GaveUp,
}

type Job = (PathBuf, Vec<InstalledFolderReport>);

pub(super) struct Retrier {
    pending: Mutex<Option<Job>>,
    running: AtomicBool,
    closing: Mutex<bool>,
    wake: Condvar,
    ended: Mutex<Option<End>>,
    repaint: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The shared retrier of the running app.
pub(super) static RETRIER: LazyLock<Arc<Retrier>> = LazyLock::new(|| Arc::new(Retrier::new()));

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
        *pending = Some((path.to_path_buf(), reports));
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

    /// A fresh look was written: a waiting older result is stale.
    pub(super) fn forget(&self) {
        *lock(&self.pending) = None;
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
        for pause in pauses {
            if !self.sleep(*pause) {
                return;
            }
            // Dropped by a fresh successful write, or by closing.
            let Some(job) = lock(&self.pending).clone() else {
                return;
            };
            match write(&job.0, &job.1) {
                Ok(changed) => {
                    let mut pending = lock(&self.pending);
                    if pending.as_ref() == Some(&job) {
                        *pending = None;
                    }
                    drop(pending);
                    if changed && !*lock(&self.closing) {
                        self.finish(End::Refreshed);
                    }
                    return;
                }
                Err(error) => {
                    log::debug!("gui_v2 installed games: retry did not go through: {error}");
                }
            }
        }
        // Every try failed (not when closing, which returned above).
        *lock(&self.pending) = None;
        if !*lock(&self.closing) {
            log::warn!(
                "gui_v2 installed games: gave up refreshing after {} tries",
                pauses.len()
            );
            self.finish(End::GaveUp);
        }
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
        retrier.forget();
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
        assert_eq!(job.1[0].records[0].identity.stable_id, "NPEB00748");
        retrier.close();
    }
}

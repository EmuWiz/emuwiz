//! Closing EmuWiz while storage is not answering.
//!
//! The window goes away within seconds, whatever a background worker is
//! waiting for, and nothing a worker is writing is cut short:
//!
//! - Closing the window, or SIGTERM / SIGINT / SIGHUP, takes the same path:
//!   the signal only asks the window to close.
//! - The seal store's writer connection is closed first. Then the workers
//!   that write the library database (the catalogue load and scan, a source
//!   action) are waited for, briefly. One that has not finished is not
//!   waited for with the window open: it is kept, the window closes, and
//!   the process waits a few seconds more for it before it ends
//!   ([`finish_before_exit`]). A scan that is still getting somewhere is
//!   waited for to its end, as is a section that saves in several steps
//!   (a library upgrade, a source change). A worker that has taken no step
//!   for the bound, waiting for storage, is left: its transaction was never
//!   committed, so SQLite rolls it back whole at the next open. Nothing
//!   unfinished is recorded as finished.
//! - Only when the window itself does not close (the interface thread is
//!   held) does the process end by itself after a few more seconds. A
//!   transaction still open then is rolled back by SQLite when the database
//!   is next opened, as after a power cut.

use eframe::egui;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a database worker is waited for while the window is still open.
pub(crate) const WINDOW_WAIT: Duration = Duration::from_secs(2);
/// How long after a stop signal the window may take to close before the
/// process ends by itself.
const FORCE_AFTER: Duration = Duration::from_secs(5);
const SEAL_WAIT: Duration = Duration::from_secs(2);
/// How long, after the window has closed, the process waits for a database
/// worker before it ends without it. Storage that does not answer may never
/// answer: an EmuWiz nobody can see must not stay behind holding the
/// library's write lock.
const EXIT_WAIT: Duration = Duration::from_secs(8);
/// The exit timer's allowance over the waits it backs up.
const EXIT_MARGIN: Duration = Duration::from_secs(2);
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The signal that asked EmuWiz to close (0: none). Set only by the
/// handler, which does nothing else.
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);
static WINDOW_CLOSING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Database workers still at work when the window closed.
static UNFINISHED: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

extern "C" fn on_stop_signal(signal: libc::c_int) {
    let _ = STOP_SIGNAL.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
}

/// Stop signals no longer end EmuWiz on the spot (which left its databases
/// to be released by the kernel whenever the last thread went): they ask
/// the window to close. Call once, before the window is made.
pub(crate) fn install() {
    for signal in STOP_SIGNALS {
        // SAFETY: a zeroed sigaction with a handler that only stores to an
        // atomic is valid; sigaction has no other effect on this process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Watches for a stop signal and closes `context`'s window when one comes.
pub(crate) fn attach(context: &egui::Context) {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let context = context.clone();
    let _ = std::thread::Builder::new()
        .name("stop-signal".into())
        .spawn(move || {
            while STOP_SIGNAL.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            context.send_viewport_cmd(egui::ViewportCommand::Close);
            context.request_repaint();
            // Whatever happens next, the process ends: nothing the timer
            // does can wait for anything.
            end_process_after(FORCE_AFTER + SEAL_WAIT + EXIT_WAIT + EXIT_MARGIN);
            let until = Instant::now() + FORCE_AFTER;
            while Instant::now() < until {
                if WINDOW_CLOSING.load(Ordering::SeqCst) {
                    // The ordinary close is under way; it sets its own bound.
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // The interface thread did not get to closing the window. The
            // seal writer is closed (it waits a bounded time, and the timer
            // above does not wait for it), then the process ends.
            close_databases();
            end_process_after(Duration::ZERO);
        });
}

/// Milliseconds after [`started`] at which the process ends by itself
/// (`u64::MAX`: never).
static ENDS_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
static TIMER: AtomicBool = AtomicBool::new(false);

fn started() -> Instant {
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

/// The process ends no later than `after` from now, whatever any other
/// thread is waiting for: a dedicated thread that only sleeps, reads an
/// atomic and calls `_exit`. It takes no lock and touches no database, so
/// a worker stuck on storage while holding the library's write lock cannot
/// hold it. An earlier bound already set is kept. The one thing waited for
/// is a section that saves in several steps and holds the exit meanwhile
/// ([`archivefs_core::exit_hold`]): it reads an atomic, takes no lock.
///
/// What ending this way leaves: a transaction still open was never
/// committed, so SQLite rolls it back whole when the database is next
/// opened (as after a power cut), and with it the record of the operation
/// it belonged to. Nothing unfinished is recorded as finished.
pub(crate) fn end_process_after(after: Duration) {
    let at = (started().elapsed() + after).as_millis() as u64;
    ENDS_AT.fetch_min(at, Ordering::SeqCst);
    if TIMER.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("exit-timer".into())
        .spawn(|| {
            let mut scan = Stepping::new();
            loop {
                // Not while a scan is still getting somewhere: it is waited
                // for, as it always was, and ended only once it has taken
                // no step for the bound (storage that does not answer).
                // Nor while a section that saves in several steps is at
                // work (a library upgrade, a source change): it is waited
                // for, as it always was. Such a section never waits for
                // game storage, so this cannot hold the process for ever.
                let stepping = scan.still();
                let due = started().elapsed().as_millis() as u64 >= ENDS_AT.load(Ordering::SeqCst);
                // Nor once a scan's transaction has written into the
                // library file: ending there would leave a library that
                // cannot be opened until it is repaired by hand. That scan
                // is waited for until its storage answers, as it was before
                // there was a timer. One stat of the library file, no lock.
                if due && !stepping && waiting_for_unfinished_write() {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                if due && !stepping && archivefs_core::exit_hold::end_now_unless_held() {
                    let signal = STOP_SIGNAL.load(Ordering::SeqCst);
                    let code = if signal == 0 { 0 } else { 128 + signal };
                    // SAFETY: ends the process without running anything further.
                    unsafe { libc::_exit(code) };
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
}

/// Whether the process must stay because a transaction has already written
/// into the library file. Says so once, on standard error.
fn waiting_for_unfinished_write() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !archivefs_core::exit_hold::could_leave_library_inaccessible() {
        return false;
    }
    if !SAID.swap(true, Ordering::SeqCst) {
        eprintln!("{STAYING}");
    }
    true
}

/// Said once when a closed EmuWiz stays behind for a scan that had begun
/// saving.
const STAYING: &str = "emuwiz: the window is closed, but a library scan had already begun saving and is waiting for storage that is not answering. EmuWiz keeps running in the background until that storage answers, so that the library is left whole; it then ends by itself. Until then another EmuWiz cannot open the library.";

/// How long a scan may take no step before a closing EmuWiz stops waiting
/// for it, in milliseconds.
static QUIET_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(EXIT_WAIT.as_millis() as u64);

/// Whether a library scan has taken a step lately
/// ([`archivefs_core::exit_hold::progress`]). Reads one atomic.
struct Stepping {
    seen: u64,
    at: Instant,
}

impl Stepping {
    fn new() -> Self {
        Self {
            seen: archivefs_core::exit_hold::progress_count(),
            at: Instant::now(),
        }
    }

    /// True while the last step is no older than the quiet bound.
    fn still(&mut self) -> bool {
        let now = archivefs_core::exit_hold::progress_count();
        if now != self.seen {
            self.seen = now;
            self.at = Instant::now();
        }
        self.at.elapsed() < Duration::from_millis(QUIET_MS.load(Ordering::SeqCst))
    }
}

/// Whether the window is closing, so work that can be left out is.
pub(crate) fn is_closing() -> bool {
    WINDOW_CLOSING.load(Ordering::SeqCst)
}

/// The window is closing: databases are closed before anything is waited
/// for. Call from the application's exit hook.
pub(crate) fn window_closing() {
    WINDOW_CLOSING.store(true, Ordering::SeqCst);
    close_databases();
    // Armed only now, with the seal writer closed: from here the process
    // ends within the bound, whether or not a worker ever comes back.
    // Never inside the test program: a test that closes a window would end
    // every test still running, with exit code 0, and hide their failures.
    if !cfg!(test) {
        end_process_after(WINDOW_WAIT + EXIT_WAIT + EXIT_MARGIN);
    }
}

/// Closes the connections this process keeps open between operations. A
/// writer in the middle of its work is waited for briefly and never cut
/// short.
pub(crate) fn close_databases() -> bool {
    archivefs_core::dat::rename_apply::seal::close_writer(SEAL_WAIT)
}

/// Waits up to `within` for a worker that writes a database. When it has
/// not finished it is kept for [`finish_before_exit`] instead of being
/// waited for with the window open. Returns whether it finished.
pub(crate) fn join_within(worker: JoinHandle<()>, within: Duration) -> bool {
    let until = Instant::now() + within;
    while !worker.is_finished() {
        if Instant::now() >= until {
            UNFINISHED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(worker);
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = worker.join();
    true
}

/// After the window has closed, before the process ends: waits, for a few
/// seconds in all, for the database workers that were still at work, then
/// closes the databases again (a worker may have opened one). Returns how
/// many workers were waited for.
pub fn finish_before_exit() -> usize {
    finish_within(EXIT_WAIT)
}

fn finish_within(wait: Duration) -> usize {
    let unfinished = std::mem::take(
        &mut *UNFINISHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let waited = unfinished.len();
    let until = Instant::now() + wait;
    let mut scan = Stepping::new();
    for worker in unfinished {
        // A scan that is still getting somewhere is waited for to its end,
        // and so is a section that saves in several steps.
        while !worker.is_finished()
            && (Instant::now() < until
                || scan.still()
                || archivefs_core::exit_hold::held()
                || waiting_for_unfinished_write())
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            // It has taken no step for the whole wait: most likely its
            // storage is not answering. The process ends without it. A
            // scan's open transaction was never committed, so SQLite rolls
            // it back whole when the database is next opened, and the scan
            // is not recorded at all.
            eprintln!(
                "emuwiz: closed while a library task had stopped making progress, most likely \
                 waiting for storage that is not answering. An unfinished scan was not saved \
                 and can be run again."
            );
        }
    }
    // A check of games saves what it has read before the process ends: its
    // open set is finished, or given up by itself after a few seconds.
    while archivefs_core::dat::reaudit::set_open() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    close_databases();
    waited
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_worker_is_joined_and_a_busy_one_is_kept_not_abandoned() {
        let quick = std::thread::spawn(|| {});
        assert!(join_within(quick, Duration::from_secs(5)));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let wrote = std::sync::Arc::clone(&done);
        // A worker in the middle of its transaction when the window closes.
        let busy = std::thread::spawn(move || {
            let _ = gate.recv_timeout(Duration::from_secs(20));
            wrote.store(true, Ordering::SeqCst);
        });
        let asked = Instant::now();
        assert!(!join_within(busy, Duration::from_millis(100)));
        // The window is not held for it...
        assert!(asked.elapsed() < Duration::from_secs(2));
        assert!(!done.load(Ordering::SeqCst));
        // ...and the process does not end before it has finished.
        release.send(()).unwrap();
        assert!(finish_before_exit() >= 1);
        assert!(done.load(Ordering::SeqCst));
    }

    const HELD_CHILD: &str = "EMUWIZ_TEST_HELD_EXIT_DIR";

    /// The child of the test below: its window has closed and its exit
    /// timer is armed, while a section that saves in several steps (a
    /// library upgrade, a source change) is still at work.
    #[test]
    fn held_exit_child() {
        let Some(dir) = std::env::var_os(HELD_CHILD) else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        QUIET_MS.store(300, Ordering::SeqCst);
        let hold = archivefs_core::exit_hold::hold();
        WINDOW_CLOSING.store(true, Ordering::SeqCst);
        end_process_after(Duration::from_millis(300));
        std::fs::write(dir.join("armed"), b"").unwrap();
        // Five times the bound: the section is still at its steps.
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::write(dir.join("finished-its-steps"), b"").unwrap();
        drop(hold);
        // Nothing holds the exit now; a worker that never comes back.
        loop {
            std::thread::park();
        }
    }

    /// Regression: the exit timer ended the process a few seconds after
    /// the window closed whatever was at work, so a library upgrade or a
    /// source change could be cut between its steps. While such a section
    /// holds the exit the process stays; once it lets go, the process ends.
    #[test]
    fn the_exit_timer_waits_for_a_held_section_and_ends_the_process_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shutdown::tests::held_exit_child", "--nocapture"])
            .env(HELD_CHILD, dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let asked = Instant::now();
        let ended = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if asked.elapsed() > Duration::from_secs(20) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !ended {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process was still there 20 s after the held section ended");
        }
        assert!(dir.path().join("armed").is_file());
        assert!(
            dir.path().join("finished-its-steps").is_file(),
            "the process was ended while a section held the exit"
        );
    }

    /// Regression: tests that close a window armed the exit timer, which
    /// ended the whole test program with success about twelve seconds later,
    /// whatever was still running or had failed.
    #[test]
    fn closing_a_window_in_a_test_does_not_end_the_test_program() {
        window_closing();
        assert!(!TIMER.load(Ordering::SeqCst));
    }

    const BUSY_CHILD: &str = "EMUWIZ_TEST_BUSY_SCAN_DIR";

    /// The child of the test below: an EmuWiz closed while a scan of
    /// healthy storage is still at work, a step every few milliseconds.
    #[test]
    fn busy_scan_child() {
        let Some(dir) = std::env::var_os(BUSY_CHILD) else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        QUIET_MS.store(300, Ordering::SeqCst);
        let saved = dir.join("scan-saved");
        let scan = std::thread::spawn(move || {
            // Five times the bound, and never quiet for as long as it.
            let until = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < until {
                archivefs_core::exit_hold::progress();
                std::thread::sleep(Duration::from_millis(20));
            }
            std::fs::write(saved, b"").unwrap();
        });
        assert!(!join_within(scan, Duration::from_millis(100)));
        WINDOW_CLOSING.store(true, Ordering::SeqCst);
        end_process_after(Duration::from_millis(300));
        // What the launcher does after the window has closed.
        finish_within(Duration::from_millis(300));
        std::fs::write(dir.join("left-in-order"), b"").unwrap();
        std::process::exit(0);
    }

    /// Regression: a closing EmuWiz ended a healthy scan that was simply
    /// still busy once its bound had passed, and what the scan had found
    /// was thrown away without a word. A scan that keeps taking steps is
    /// now waited for to its end, and its work is saved.
    #[test]
    fn closing_during_a_scan_that_is_getting_somewhere_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shutdown::tests::busy_scan_child", "--nocapture"])
            .env(BUSY_CHILD, dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(
            dir.path().join("scan-saved").is_file(),
            "the process ended ({status}) before the scan had finished"
        );
        assert!(dir.path().join("left-in-order").is_file());
    }

    const STUCK_CHILD: &str = "EMUWIZ_TEST_STUCK_SCAN_DB";

    /// The child of the test below: an EmuWiz whose scan holds the
    /// library's write lock, in an open transaction, and never comes back.
    #[test]
    fn stuck_scan_child() {
        let Some(database) = std::env::var_os(STUCK_CHILD) else {
            return;
        };
        let (holding, held) = std::sync::mpsc::channel::<()>();
        let scan = std::thread::spawn(move || {
            let database = std::path::PathBuf::from(database);
            let mut connection = rusqlite::Connection::open(&database).unwrap();
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let _unfinished = archivefs_core::exit_hold::unfinished_write(&database);
            transaction
                .execute("INSERT INTO scan_runs (status) VALUES ('running')", [])
                .unwrap();
            transaction
                .execute("INSERT INTO games (name) VALUES ('half')", [])
                .unwrap();
            // Small enough to stay in memory: the library file is untouched.
            assert!(!archivefs_core::exit_hold::could_leave_library_inaccessible());
            // It got somewhere, and then its storage stopped answering.
            for _ in 0..10 {
                archivefs_core::exit_hold::progress();
                std::thread::sleep(Duration::from_millis(10));
            }
            holding.send(()).unwrap();
            // Storage that never answers.
            loop {
                std::thread::park();
            }
        });
        held.recv().unwrap();
        QUIET_MS.store(600, Ordering::SeqCst);
        // The window closes; the process is then to end by itself.
        assert!(!join_within(scan, Duration::from_millis(100)));
        WINDOW_CLOSING.store(true, Ordering::SeqCst);
        close_databases();
        end_process_after(Duration::from_millis(600));
        // What the launchers did before the bound existed: wait for the
        // worker for as long as it takes.
        loop {
            std::thread::park();
        }
    }

    const SPILLED_CHILD: &str = "EMUWIZ_TEST_SPILLED_SCAN_DB";

    /// The child of the test below: an EmuWiz whose scan has already
    /// written pages into the library file when its storage stops
    /// answering, and whose storage answers once `<library>.answer` exists.
    #[test]
    fn spilled_scan_child() {
        let Some(database) = std::env::var_os(SPILLED_CHILD) else {
            return;
        };
        let database = std::path::PathBuf::from(database);
        let answer = database.with_extension("answer");
        let (holding, held) = std::sync::mpsc::channel::<()>();
        let library = database.clone();
        let scan = std::thread::spawn(move || {
            let mut connection = rusqlite::Connection::open(&library).unwrap();
            // A scan that outgrows SQLite's memory: a handful of pages here.
            connection.pragma_update(None, "cache_size", 4).unwrap();
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let unfinished = archivefs_core::exit_hold::unfinished_write(&library);
            transaction
                .execute("INSERT INTO scan_runs (status) VALUES ('running')", [])
                .unwrap();
            let name = "x".repeat(900);
            for _ in 0..2000 {
                transaction
                    .execute("INSERT INTO games (name) VALUES (?1)", [&name])
                    .unwrap();
                archivefs_core::exit_hold::progress();
            }
            // Pages are in the library file, before any commit.
            assert!(archivefs_core::exit_hold::could_leave_library_inaccessible());
            holding.send(()).unwrap();
            // Storage that does not answer, until it does.
            while !answer.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            transaction
                .execute(
                    "UPDATE scan_runs SET status = 'complete' WHERE status = 'running'",
                    [],
                )
                .unwrap();
            transaction.commit().unwrap();
            drop(unfinished);
        });
        held.recv().unwrap();
        QUIET_MS.store(600, Ordering::SeqCst);
        assert!(!join_within(scan, Duration::from_millis(100)));
        WINDOW_CLOSING.store(true, Ordering::SeqCst);
        close_databases();
        end_process_after(Duration::from_millis(600));
        loop {
            std::thread::park();
        }
    }

    /// A scan that has already written into the library file when its
    /// storage stops answering is not ended with the window: ending it
    /// there left a journal that had to be played back by hand before the
    /// library opened again. The process stays until the storage answers,
    /// the scan finishes through SQLite itself, and the library then opens
    /// in a new, read-only connection with nothing to repair.
    #[test]
    fn closing_with_a_scan_that_has_begun_saving_waits_and_leaves_a_library_that_opens() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        {
            let connection = rusqlite::Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE scan_runs (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
                     CREATE TABLE games (name TEXT NOT NULL);
                     INSERT INTO scan_runs (status) VALUES ('complete');
                     INSERT INTO games (name) VALUES ('before');",
                )
                .unwrap();
        }
        let said = dir.path().join("stderr.txt");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shutdown::tests::spilled_scan_child",
                "--nocapture",
            ])
            .env(SPILLED_CHILD, &database)
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&said).unwrap())
            .spawn()
            .unwrap();
        // Well past its bound (0.6 s after a 0.6 s quiet), it is still there.
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(5) {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("the process ended ({status}) with pages already in the library file");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(std::fs::read_to_string(&said).unwrap().contains(STAYING));
        // The storage answers.
        std::fs::write(database.with_extension("answer"), b"").unwrap();
        let answered = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if answered.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the process was still there 20 s after its storage answered");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Nothing to repair: a read-only connection, which cannot play a
        // journal back, reads the library, and the scan is there whole.
        let connection = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let count = |sql: &str| -> i64 { connection.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM games"), 2001);
        assert_eq!(
            count("SELECT count(*) FROM scan_runs WHERE status = 'complete'"),
            2
        );
    }

    /// Regression: closing EmuWiz while a scan was waiting for storage
    /// left the process behind for as long as the storage stayed silent,
    /// holding the library's write lock. It now ends within its bound, and
    /// what the scan had written is rolled back whole: no half-written
    /// rows, and no scan recorded, least of all as complete.
    #[test]
    fn closing_with_a_scan_stuck_in_its_transaction_ends_the_process_and_rolls_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        {
            let connection = rusqlite::Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE scan_runs (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
                     CREATE TABLE games (name TEXT NOT NULL);
                     INSERT INTO scan_runs (status) VALUES ('complete');
                     INSERT INTO games (name) VALUES ('before');",
                )
                .unwrap();
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shutdown::tests::stuck_scan_child",
                "--nocapture",
            ])
            .env(STUCK_CHILD, &database)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let asked = Instant::now();
        let ended = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if asked.elapsed() > Duration::from_secs(20) {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if ended.is_none() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process was still there 20 s after its window closed");
        }
        // A new EmuWiz opens the library and writes to it at once.
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.busy_timeout(Duration::from_millis(250)).unwrap();
        let rows = |sql: &str| -> Vec<String> {
            let mut statement = connection.prepare(sql).unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(rows("SELECT name FROM games"), ["before"]);
        assert_eq!(rows("SELECT status FROM scan_runs"), ["complete"]);
        connection
            .execute("INSERT INTO games (name) VALUES ('after')", [])
            .unwrap();
    }
}

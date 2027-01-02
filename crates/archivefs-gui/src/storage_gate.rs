//! The interface's side of the one shared storage watch
//! ([`archivefs_core::source_availability::StorageWatch`]).
//!
//! Storage that is not one of this computer's own disks can stop answering
//! at any moment, also just after it answered. So nothing here waits:
//! the interface thread asks for a file's facts or for what a read found
//! and is handed what is held, and everything that starts a reader by
//! itself asks for a permit first and is counted against the one reader
//! budget. Files on local disks are looked at in place, as they always were.

use crate::emulator_setup::media_checks::{ABANDONED, Checked, SLOW, SLOW_REASON};
use archivefs_core::source_availability::{
    Bounded, FileFacts, Held, Permit, ProbeResult, Refused, StorageWatch,
};
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

pub(crate) fn watch() -> &'static StorageWatch {
    #[cfg(test)]
    if let Some(watch) = TEST_WATCH.get() {
        return watch;
    }
    StorageWatch::shared()
}

#[cfg(test)]
thread_local! {
    /// For tests: the watch this thread's looks go to instead of the shared one.
    static TEST_WATCH: std::cell::Cell<Option<&'static StorageWatch>> =
        const { std::cell::Cell::new(None) };
}

/// For tests: runs `work` on this thread as if every path were on a remote
/// mount whose storage has not answered yet (its reader cannot be started),
/// so a look that would wait or read is told "not known yet" instead. A
/// drawing-thread function that still returns an answer read the file itself.
#[cfg(test)]
pub(crate) fn on_unanswered_remote_storage<T>(work: impl FnOnce() -> T) -> T {
    use archivefs_core::save_library::storage::{Place, Storage};
    use archivefs_core::source_availability::SourceProber;
    let watch: &'static StorageWatch = Box::leak(Box::new(StorageWatch::new(
        SourceProber::new("/nonexistent/emuwiz-reader".into(), Vec::new()).with_own_ledger(),
        Arc::new(|_: &Path| Place {
            storage: Storage::Remote,
            mount_id: Some(7),
            absent: false,
            through_link: false,
        }),
    )));
    let before = TEST_WATCH.replace(Some(watch));
    let done = work();
    TEST_WATCH.set(before);
    done
}

/// For tests: the same remote mount, with a reader that never comes back, so
/// whatever is asked stays asked.
#[cfg(test)]
pub(crate) fn on_silent_remote_storage<T>(work: impl FnOnce() -> T) -> T {
    use archivefs_core::save_library::storage::{Place, Storage};
    use archivefs_core::source_availability::SourceProber;
    let mut prober = SourceProber::new(
        "/bin/sh".into(),
        vec!["-c".into(), "exec /bin/sleep 600".into()],
    );
    prober.deadline = std::time::Duration::from_secs(600);
    let watch: &'static StorageWatch = Box::leak(Box::new(StorageWatch::new(
        prober.with_own_ledger(),
        Arc::new(|_: &Path| Place {
            storage: Storage::Remote,
            mount_id: Some(7),
            absent: false,
            through_link: false,
        }),
    )));
    let before = TEST_WATCH.replace(Some(watch));
    let done = work();
    TEST_WATCH.set(before);
    done
}

/// For tests: the same remote mount, with a real reader (this program run
/// again), so what is asked is answered a little later.
#[cfg(test)]
pub(crate) fn on_answering_remote_storage<T>(work: impl FnOnce() -> T) -> T {
    use archivefs_core::save_library::storage::{Place, Storage};
    use archivefs_core::source_availability::SourceProber;
    let mut prober = SourceProber::new(
        std::env::current_exe().unwrap(),
        [
            "--exact",
            "gui_v2::launch_readiness_summary::source_availability::tests::helper_entry",
            "--nocapture",
            "--test-threads=1",
        ]
        .map(Into::into)
        .to_vec(),
    );
    prober
        .environment
        .push(("EMUWIZ_SOURCE_PROBE_CHILD".into(), "1".into()));
    prober.deadline = std::time::Duration::from_secs(20);
    let watch: &'static StorageWatch = Box::leak(Box::new(StorageWatch::new(
        prober.with_own_ledger(),
        Arc::new(|_: &Path| Place {
            storage: Storage::Remote,
            mount_id: Some(7),
            absent: false,
            through_link: false,
        }),
    )));
    let before = TEST_WATCH.replace(Some(watch));
    let done = work();
    TEST_WATCH.set(before);
    done
}

/// Once, when the window is made: answers that were pending ask it for a
/// new frame, and a stop signal closes it (see `crate::shutdown`).
pub(crate) fn attach(context: &egui::Context) {
    wake(context);
    crate::online_permission::attach(context);
    crate::shutdown::attach(context);
}

/// Answers that were pending ask this window for a new frame.
pub(crate) fn wake(context: &egui::Context) {
    crate::launch_readiness_page::row_link::remember_window(context);
    let waking = context.clone();
    watch().set_waker(move || {
        crate::emulator_setup::answers::arrived(&waking);
        waking.request_repaint();
    });
    // A reader that is overdue is noticed when its mount is next looked
    // at: while any reader is out, the window looks once a second, so a
    // card on storage that stopped after its check says so by itself.
    let looking = context.clone();
    let _ = std::thread::Builder::new()
        .name("storage-watch-clock".into())
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if watch().readers() > 0 {
                    looking.request_repaint();
                }
            }
        });
}

/// Before a worker thread reads `path` by itself: `None` when the file's
/// storage is not answering, is still being asked, or already holds as many
/// readers as it may. Move the permit into the thread.
pub(crate) fn permit(path: &Path) -> Option<Permit> {
    watch().permit(path, 0).ok()
}

/// For a worker thread, before it reads `path`: waits (a few seconds at
/// most, reading nothing) while the storage is being asked whether it
/// answers, then hands over the permit or says why not.
pub(crate) fn permit_waiting(path: &Path, bytes: u64) -> Result<Permit, Refused> {
    let until = Instant::now() + std::time::Duration::from_secs(8);
    loop {
        match watch().permit(path, bytes) {
            Err(Refused::Checking) if Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            answer => return answer,
        }
    }
}

/// The same for Play, which also waits a short while for its turn in an
/// archive of which one file is read at a time, and then reads without it.
/// With the `watch` of the thread that asks.
pub(crate) fn permit_to_play(watch: &StorageWatch, path: &Path) -> Result<Permit, Refused> {
    let until = Instant::now() + std::time::Duration::from_secs(8);
    loop {
        match watch.permit_to_play(path, 0) {
            Err(Refused::Checking) if Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            answer => return answer,
        }
    }
}

/// The same, for a read of about `bytes`, and saying why not.
pub(crate) fn permit_for(path: &Path, bytes: u64) -> Result<Permit, Refused> {
    watch().permit(path, bytes)
}

thread_local! {
    /// Set on a background worker that holds a permit for the file it
    /// checks: it may wait for a bounded answer instead of being told
    /// "not known yet".
    static MAY_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is a background worker that may wait and read
/// (inside [`waiting`]).
pub(crate) fn may_wait() -> bool {
    MAY_WAIT.get()
}

/// For a test that calls a launch path the way a background worker does:
/// until it is dropped, this thread reads what drawing would only be handed
/// (the row's link answer is read, not awaited).
#[cfg(test)]
pub(crate) fn as_worker() -> AsWorker {
    AsWorker(MAY_WAIT.replace(true))
}

#[cfg(test)]
pub(crate) struct AsWorker(bool);

#[cfg(test)]
impl Drop for AsWorker {
    fn drop(&mut self) {
        MAY_WAIT.set(self.0);
    }
}

/// Runs `work` as a background worker that may wait for bounded answers.
/// Never on the interface thread.
pub(crate) fn waiting<T>(work: impl FnOnce() -> T) -> T {
    let before = MAY_WAIT.replace(true);
    let done = work();
    MAY_WAIT.set(before);
    done
}

fn stat(path: &Path, follow: bool) -> Option<FileFacts> {
    if MAY_WAIT.get() {
        return watch().stat_waiting(path, follow).answered();
    }
    watch().stat(path, follow).known()?.answered()
}

/// The facts of `path`, links not followed, without waiting for storage
/// that may not answer: `None` while they are being asked for, and when
/// there is no such file or no answer.
pub(crate) fn facts(path: &Path) -> Option<FileFacts> {
    stat(path, false)
}

/// The same, of what `path` leads to.
pub(crate) fn facts_followed(path: &Path) -> Option<FileFacts> {
    stat(path, true)
}

/// The size of the file `path` leads to: `None` until it is known, and
/// `Some(None)` when its storage answered that there is no such file.
pub(crate) fn size_followed(path: &Path) -> Option<Option<u64>> {
    let answer = if MAY_WAIT.get() {
        watch().stat_waiting(path, true)
    } else {
        watch().stat(path, true).known()?
    };
    match answer {
        Bounded::Answered(facts) => {
            let file = facts.kind == archivefs_core::source_availability::FileKind::File;
            Some(file.then_some(facts.size))
        }
        Bounded::Absent => Some(None),
        _ => None,
    }
}

/// Size and modification time, links not followed: what the readiness
/// caches stamp a file with.
pub(crate) fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let facts = facts(path)?;
    Some((facts.size, facts.modified_time()?))
}

/// What `compute` finds in the file, read off this thread unless the file
/// is local, and not read again while the file is unchanged. `None` until
/// it is known, and when the storage is not answering.
pub(crate) fn found<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    if MAY_WAIT.get() {
        return watch().found_waiting(kind, path, also, compute).answered();
    }
    match watch().found(kind, path, also, compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// The answer of one of the child reader's named jobs over the file
/// (`archivefs_core::source_availability::JOBS`): run in the child reader,
/// never inside this process, unless the file is on this computer's own
/// disks, and not run again while the file is unchanged. `None` until it
/// is known, and when the storage is not answering.
pub(crate) fn job(
    name: &'static str,
    arguments: &[&str],
    path: &Path,
) -> Option<Arc<Result<Vec<u8>, String>>> {
    if MAY_WAIT.get() {
        return watch().job_waiting(name, arguments, path, None).answered();
    }
    match watch().job(name, arguments, path) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// [`found`] and [`job`] for an answer a DAT match or a checksum is shown
/// from. On this computer's own disks it is held for the unchanged file. On
/// storage that cannot show a replaced file (network, FUSE, archive mounts)
/// it stands for `max_age` only, and is then found again from the file,
/// with the held answer handed over meanwhile.
pub(crate) fn found_proving<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    max_age: std::time::Duration,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    if in_place(path) {
        return found(kind, path, also, compute);
    }
    if MAY_WAIT.get() {
        return Some(Arc::new(compute(path)));
    }
    match watch().found_within(kind, path, also, Some(max_age), compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// See [`found_proving`].
pub(crate) fn job_proving(
    name: &'static str,
    arguments: &[&str],
    path: &Path,
    max_age: std::time::Duration,
) -> Option<Arc<Result<Vec<u8>, String>>> {
    if in_place(path) {
        return job(name, arguments, path);
    }
    if MAY_WAIT.get() {
        return watch()
            .job_waiting_if(name, arguments, path, None, |_, _, _| false)
            .answered();
    }
    match watch().job_within(name, arguments, path, Some(max_age)) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

/// A job that answers yes or no.
pub(crate) fn job_says_yes(name: &'static str, arguments: &[&str], path: &Path) -> Option<bool> {
    Some(matches!(&*job(name, arguments, path)?, Ok(answer) if answer.as_slice() == [1]))
}

/// [`found`], for a cheap look whose answer also depends on local state
/// that can change while the file does not: looked at again every few
/// seconds, with the held answer handed over meanwhile.
pub(crate) fn looked<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    looked_for(kind, path, also, LOOK_AGAIN, compute)
}

/// [`looked`], looked at again after `max_age` instead of a few seconds.
pub(crate) fn looked_for<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    max_age: std::time::Duration,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<Arc<T>> {
    if MAY_WAIT.get() {
        return Some(Arc::new(compute(path)));
    }
    match watch().found_within(kind, path, also, Some(max_age), compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        _ => None,
    }
}

const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// [`looked`], for an answer whose absence means something: "not known yet"
/// is never handed over as "no". `Known(None)` when there is no such file,
/// and `Failed` when the look was refused or failed, or once this game has
/// been waited for as long as any check of a file may take ([`SLOW`]).
pub(crate) fn looked_checked<T: Send + Sync + 'static>(
    kind: &'static str,
    path: &Path,
    also: u64,
    compute: impl FnOnce(&Path) -> T + Send + 'static,
) -> Checked<Option<Arc<T>>> {
    if MAY_WAIT.get() {
        return Checked::Known(Some(Arc::new(compute(path))));
    }
    let answer = match watch().found_within(kind, path, also, Some(LOOK_AGAIN), compute) {
        Held::Known(Bounded::Answered(found)) => Some(found),
        Held::Known(Bounded::Absent) => None,
        Held::Pending => return not_yet(kind, path),
        Held::Known(_) => {
            settled(kind, path);
            return Checked::Failed("the disk could not be read");
        }
    };
    settled(kind, path);
    Checked::Known(answer)
}

/// The wait of [`not_yet`] that is for this game's saved catalogue match, not
/// for its file.
pub(crate) const MATCH: &str = "saved-match";
/// Why there is no answer about it.
pub(crate) const MATCH_NOT_CHECKED: &str = "the catalogue check has not finished yet";

/// What is awaited about one game, all looks together.
struct Wait {
    since: Instant,
    /// When an answer was last asked for.
    asked: Instant,
    /// The answers still out, and when each was last asked for.
    out: Vec<(&'static str, Instant)>,
    /// Nothing was out when the last readiness build began.
    quiet: bool,
    /// Play is off because of it (see [`holds_play`]).
    holds_play: bool,
    /// The drive it is awaited from, once that has been said.
    place: Option<String>,
}

thread_local! {
    static AWAITED: std::cell::RefCell<HashMap<PathBuf, Wait>> = std::cell::RefCell::default();
}

/// The `kind` answer about `path` is still awaited: `Checking`, and the
/// reason instead once this game has been waited for longer than [`SLOW`].
/// Looks that follow each other share that one limit. A wait nobody asked
/// about for a while starts again.
pub(crate) fn not_yet<T>(kind: &'static str, path: &Path) -> Checked<T> {
    let now = now();
    let recent = |at: Instant| now.saturating_duration_since(at) < ABANDONED;
    AWAITED.with_borrow_mut(|awaited| {
        awaited.retain(|_, wait| recent(wait.asked));
        let wait = awaited.entry(path.to_path_buf()).or_insert_with(|| Wait {
            since: now,
            asked: now,
            out: Vec::new(),
            quiet: false,
            holds_play: false,
            place: None,
        });
        wait.asked = now;
        wait.quiet = false;
        wait.out
            .retain(|(out, asked)| *out != kind && recent(*asked));
        wait.out.push((kind, now));
        if now.saturating_duration_since(wait.since) < SLOW {
            Checked::Checking
        } else if kind == MATCH {
            Checked::Failed(MATCH_NOT_CHECKED)
        } else {
            Checked::Failed(SLOW_REASON)
        }
    })
}

/// How long an answer is awaited before the page says what it waits for.
const SAY_WAITING: std::time::Duration = std::time::Duration::from_secs(3);

/// A readiness build of `path` begins: nothing holds Play yet.
pub(crate) fn readiness_begins(path: &Path) {
    AWAITED.with_borrow_mut(|awaited| {
        if let Some(wait) = awaited.get_mut(path) {
            wait.holds_play = false;
            // An answer that has just come may lead to another look in this
            // build, which belongs to the same wait.
            if wait.out.is_empty() && std::mem::replace(&mut wait.quiet, true) {
                awaited.remove(path);
            }
        }
    });
}

/// Play of `path` is off for no other reason than an answer still awaited.
/// Said by the readiness build, each time.
pub(crate) fn holds_play(path: &Path) {
    AWAITED.with_borrow_mut(|awaited| {
        if let Some(wait) = awaited.get_mut(path) {
            wait.holds_play = true;
        }
    });
}

/// The sentence for a Play that has been off for a while because an answer
/// about `path` is awaited. The drive is named from the mount table and the
/// path's spelling, once: nothing is asked of the drive that is not answering.
pub(crate) fn waiting_text(path: &Path) -> Option<String> {
    let now = now();
    AWAITED.with_borrow_mut(|awaited| {
        let wait = awaited.get_mut(path).filter(|wait| {
            wait.holds_play
                && now.saturating_duration_since(wait.asked) < ABANDONED
                && now.saturating_duration_since(wait.since) >= SAY_WAITING
        })?;
        if wait.out.iter().any(|(out, _)| *out == MATCH) {
            return Some(
                "Still checking this game against your catalogues. Play stays off until then."
                    .into(),
            );
        }
        if wait.out.is_empty() {
            return None;
        }
        let place = wait.place.get_or_insert_with(|| place_name(path));
        Some(format!(
            "Still waiting for {place} to answer about this game's file. Play stays off until then."
        ))
    })
}

/// The drive `path` is on, by name, or its folder on the system's own disk.
fn place_name(path: &Path) -> String {
    let name = |at: &Path| {
        at.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let drive = archivefs_core::save_library::storage::Mounts::live().mount_point_as_spelt(path);
    if let Some(drive) = drive.as_deref().and_then(name) {
        return format!("the drive \"{drive}\"");
    }
    match path.parent().and_then(name) {
        Some(folder) => format!("the folder \"{folder}\""),
        None => "its drive".into(),
    }
}

/// The `kind` answer about `path` has come.
pub(crate) fn settled(kind: &'static str, path: &Path) {
    AWAITED.with_borrow_mut(|awaited| {
        if let Some(wait) = awaited.get_mut(path) {
            wait.out.retain(|(out, _)| *out != kind);
        }
    });
}

#[cfg(not(test))]
fn now() -> Instant {
    Instant::now()
}

#[cfg(test)]
thread_local! {
    static WAITED_LONGER: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

#[cfg(test)]
fn now() -> Instant {
    Instant::now() + WAITED_LONGER.get()
}

/// For tests: every game waited for on this thread has been waited for the
/// whole of [`SLOW`].
#[cfg(test)]
pub(crate) fn waited_too_long() {
    AWAITED.with_borrow_mut(|awaited| {
        WAITED_LONGER.set(WAITED_LONGER.get() + SLOW);
        for wait in awaited.values_mut() {
            wait.asked += SLOW;
            for (_, asked) in &mut wait.out {
                *asked += SLOW;
            }
        }
    });
}

/// Whether `path` is read in place, as it always was: it is on this
/// computer's own disks.
pub(crate) fn in_place(path: &Path) -> bool {
    watch().is_local(path)
}

/// Anything else an answer depends on, for [`found`]'s `also`.
pub(crate) fn also(value: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Whether a game's storage is delivering its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Open,
    Checking,
    Refused(ProbeResult),
}

fn source_of(answer: Held<ProbeResult>) -> Source {
    match answer {
        Held::Pending => Source::Checking,
        Held::Known(result) if result.availability.playable() => Source::Open,
        Held::Known(result) => Source::Refused(result),
    }
}

/// For drawing: the held answer, asked for once when there is none.
pub(crate) fn source(path: &Path) -> Source {
    source_of(watch().probe(path, None))
}

/// Recheck: ask the storage again at the next look.
pub(crate) fn recheck(path: &Path) {
    AWAITED.with_borrow_mut(|awaited| awaited.remove(path));
    watch().forget(path);
}

/// Forget every held answer of one kind of [`looked`] look.
pub(crate) fn recheck_kind(kind: &'static str) {
    watch().forget_kind(kind);
}

/// The words for a refusal: the same on every page.
pub(crate) fn refusal_text(result: &ProbeResult) -> (&'static str, &'static str) {
    crate::gui_v2::launch_readiness_summary::source_availability::refusal(result.availability)
}

/// On a launch's own worker thread, before anything of the game is read:
/// the storage must have answered that it is delivering the file, no
/// longer ago than a Play press accepts. Asked now when it has not (a few
/// seconds at most). Every launch route goes through this, whichever page
/// its button is on.
pub(crate) fn before_launch(path: &Path) -> Result<(), String> {
    before_launch_on(watch(), path)
}

fn before_launch_on(watch: &StorageWatch, path: &Path) -> Result<(), String> {
    let result = watch.probe_waiting(path, FRESH_FOR_LAUNCH);
    if result.availability.playable() {
        return Ok(());
    }
    let (headline, explanation) = refusal_text(&result);
    Err(format!("{headline}. {explanation}"))
}

/// The same, as the error a launch that could not be started reports.
pub(crate) fn before_launch_io(path: &Path) -> std::io::Result<()> {
    before_launch(path).map_err(std::io::Error::other)
}

const FRESH_FOR_LAUNCH: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::save_library::storage::{Place, Storage};
    use archivefs_core::source_availability::{Availability, SourceProber};
    use std::time::Duration;

    /// A watch whose every path is on one remote mount, and whose reader
    /// cannot be started: a launch that asked the storage anything would
    /// be told so, not given the remembered answer.
    fn remote_watch() -> StorageWatch {
        StorageWatch::new(
            SourceProber::new("/nonexistent/emuwiz-reader".into(), Vec::new()).with_own_ledger(),
            Arc::new(|_: &Path| Place {
                storage: Storage::Remote,
                mount_id: Some(7),
                absent: false,
                through_link: false,
            }),
        )
    }

    fn answer(availability: Availability) -> ProbeResult {
        ProbeResult {
            availability,
            storage: Storage::Remote,
            elapsed: Duration::from_secs(3),
            bytes_read: 0,
            reader_ended: true,
            detail: "The storage did not answer.".into(),
        }
    }

    #[test]
    fn a_launch_on_storage_known_not_to_answer_is_refused_and_starts_no_reader() {
        let watch = remote_watch();
        let game = Path::new("/remote/games/stalled.d64");
        watch.note_probe(game, &answer(Availability::TimedOut));
        let refused = before_launch_on(&watch, game).unwrap_err();
        assert!(
            refused.starts_with("Check timed out, retrying."),
            "{refused}"
        );
        assert!(
            refused.contains("does not mean the file is missing"),
            "{refused}"
        );
        assert_eq!(watch.readers(), 0);
        // Still refused, and still nothing started, however often pressed.
        for _ in 0..5 {
            assert!(before_launch_on(&watch, game).is_err());
        }
        assert_eq!(watch.readers(), 0);
    }

    #[test]
    fn a_launch_on_storage_that_just_answered_goes_ahead_without_asking_again() {
        let watch = remote_watch();
        let game = Path::new("/remote/games/healthy.d64");
        watch.note_probe(game, &answer(Availability::Available));
        assert_eq!(before_launch_on(&watch, game), Ok(()));
        watch.note_probe(game, &answer(Availability::Slow));
        assert_eq!(before_launch_on(&watch, game), Ok(()));
        watch.note_probe(game, &answer(Availability::AgedOut));
        assert!(before_launch_on(&watch, game).is_err());
    }

    /// Every worker that starts an emulator asks the storage first. Read
    /// from the source: a behavioural test would have to start each
    /// emulator. A function in these files that starts a thread and puts a
    /// launch into a `Starting` stage must call `before_launch`.
    #[test]
    fn every_launch_worker_asks_the_storage_first() {
        let files = [
            (
                "launch_readiness_page.rs",
                include_str!("launch_readiness_page.rs"),
            ),
            (
                "launch_readiness_page/pcsx2_cheats.rs",
                include_str!("launch_readiness_page/pcsx2_cheats.rs"),
            ),
            (
                "launch_readiness_page/vice/trainers.rs",
                include_str!("launch_readiness_page/vice/trainers.rs"),
            ),
            (
                "launch_readiness_page/scummvm_profile.rs",
                include_str!("launch_readiness_page/scummvm_profile.rs"),
            ),
        ];
        let mut workers = 0;
        for (name, source) in files {
            for function in functions(source) {
                let starts_a_launch = function.contains("thread::spawn(")
                    && (function.contains("Starting(receiver)")
                        || function.contains("Starting { receiver }")
                        || function.contains("StartingCheats { receiver }")
                        || function.contains("fn start_with_profile("));
                if !starts_a_launch {
                    continue;
                }
                workers += 1;
                let head = function.lines().next().unwrap_or_default().trim();
                assert!(
                    function.contains("storage_gate::before_launch"),
                    "{name}: `{head}` starts a launch without asking the storage first"
                );
            }
        }
        // Fewer would mean this test no longer finds the workers.
        assert!(workers >= 12, "found only {workers} launch workers");
    }

    /// #773 review R4: the "changed since it was verified" explanation
    /// compares the game file's stamp, so like the verified-system look
    /// beside it, it goes through the gate (in place on local disks, off the
    /// interface thread elsewhere). Read from the source: the closure lives
    /// inside the interface's whole readiness build.
    #[test]
    fn the_changed_since_verified_look_goes_through_the_gate() {
        let source = include_str!("emulator_setup/controller.rs");
        let start = source
            .find("let verified_then_changed = ")
            .expect("the closure is still there");
        let closure = &source[start..];
        let closure = &closure[..closure.find("\n        };\n").expect("its end")];
        assert!(closure.contains("changed_since_verified("), "{closure}");
        assert!(
            closure.contains("crate::storage_gate::looked_checked("),
            "the file's stamp is compared on the interface thread:\n{closure}"
        );
    }

    /// The page stops waiting after a while, but an answer that comes later
    /// is used without anyone asking again.
    #[test]
    fn an_answer_that_comes_after_the_wait_was_given_up_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game.zip");
        std::fs::write(&game, b"game").unwrap();
        on_answering_remote_storage(|| {
            let (answer, held_back) = std::sync::mpsc::channel::<()>();
            let held_back = Arc::new(std::sync::Mutex::new(held_back));
            let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let look = || {
                let (held_back, started) = (Arc::clone(&held_back), Arc::clone(&started));
                looked_checked("late-look", &game, 0, move |_| {
                    started.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = held_back.lock().unwrap().recv();
                    7
                })
                .map(|found| Checked::Known(found.map(|found| *found)))
            };
            let until = Instant::now() + Duration::from_secs(60);
            // The first look asks for the file's facts, a later one for this.
            while !started.load(std::sync::atomic::Ordering::SeqCst) {
                assert_eq!(look(), Checked::Checking);
                assert!(Instant::now() < until, "never looked at");
                std::thread::sleep(Duration::from_millis(50));
            }
            waited_too_long();
            assert_eq!(look(), Checked::Failed(SLOW_REASON));
            answer.send(()).unwrap();
            while look() != Checked::Known(Some(7)) {
                assert!(Instant::now() < until, "the answer was not used");
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }

    /// Said only after a while, and only where Play is off because of it.
    #[test]
    fn the_wait_is_named_only_where_it_holds_play() {
        let game = Path::new("/no such drive/collection/game.zip");
        assert_eq!(not_yet::<()>("test-look", game), Checked::Checking);
        holds_play(game);
        assert_eq!(waiting_text(game), None, "too early to say");
        waited_too_long();
        let text = waiting_text(game).unwrap();
        assert!(text.contains("the folder \"collection\""), "{text}");
        readiness_begins(game);
        assert_eq!(waiting_text(game), None);
        holds_play(game);
        settled("test-look", game);
        assert_eq!(waiting_text(game), None);
        // A wait for the catalogue check names no drive.
        assert_eq!(
            not_yet::<()>(MATCH, game),
            Checked::Failed(MATCH_NOT_CHECKED)
        );
        holds_play(game);
        let text = waiting_text(game).unwrap();
        assert!(text.contains("against your catalogues"), "{text}");
    }

    /// Looks that follow each other share one limit; a later wait has its own.
    #[test]
    fn looks_one_after_another_share_one_limit() {
        let game = Path::new("/no such drive/collection/other.zip");
        readiness_begins(game);
        assert_eq!(not_yet::<()>("first", game), Checked::Checking);
        waited_too_long();
        settled("first", game);
        readiness_begins(game);
        assert_eq!(not_yet::<()>("second", game), Checked::Failed(SLOW_REASON));
        settled("second", game);
        readiness_begins(game);
        readiness_begins(game);
        assert_eq!(not_yet::<()>("second", game), Checked::Checking);
    }

    /// A look that is refused is said at once, not after the whole wait.
    #[test]
    fn a_refused_look_is_not_waited_for() {
        on_unanswered_remote_storage(|| {
            let started = Instant::now();
            let look = || looked_checked("refused", Path::new("/remote/a.zip"), 0, |_| ());
            while look() == Checked::Checking {
                assert!(started.elapsed() < Duration::from_secs(15), "still waiting");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(matches!(look(), Checked::Failed(_)));
        });
    }

    /// The text of each function, split at lines that begin one.
    fn functions(source: &str) -> Vec<String> {
        let mut functions = vec![String::new()];
        for line in source.lines() {
            let trimmed = line.trim_start();
            let begins = ["fn ", "pub fn ", "pub(crate) fn ", "pub(super) fn "]
                .iter()
                .any(|start| trimmed.starts_with(start));
            if begins {
                functions.push(String::new());
            }
            let function = functions.last_mut().expect("never empty");
            function.push_str(line);
            function.push('\n');
        }
        functions
    }
}

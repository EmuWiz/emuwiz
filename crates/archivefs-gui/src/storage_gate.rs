//! The interface's side of the one shared storage watch
//! ([`archivefs_core::source_availability::StorageWatch`]).
//!
//! Storage that is not one of this computer's own disks can stop answering
//! at any moment, also just after it answered. So nothing here waits:
//! the interface thread asks for a file's facts or for what a read found
//! and is handed what is held, and everything that starts a reader by
//! itself asks for a permit first and is counted against the one reader
//! budget. Files on local disks are looked at in place, as they always were.

use archivefs_core::source_availability::{
    Bounded, FileFacts, Held, Permit, ProbeResult, Refused, StorageWatch,
};
use eframe::egui;
use std::path::Path;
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
        watch.note_probe(game, &answer(Availability::Unavailable));
        let refused = before_launch_on(&watch, game).unwrap_err();
        assert!(refused.starts_with("Not available right now."), "{refused}");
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
            closure.contains("crate::storage_gate::looked("),
            "the file's stamp is compared on the interface thread:\n{closure}"
        );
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

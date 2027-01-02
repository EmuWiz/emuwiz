//! What a game file's own bytes say about its system, its launch-only content
//! key, and whether the game inside an archive is one Play could start.
//!
//! All of them read the file (the key hashes up to 16 MiB), which blocks for as long
//! as a busy or sleeping disk takes. While drawing they are read on background
//! workers and the answer is "not known yet" until then; nothing may be
//! offered or started on that. A check that fails or takes too long says so,
//! allows nothing either, and can be asked for again. A thread that never draws (the library's
//! background checks) reads directly. An answer belongs to one path, size,
//! modification time and system, so one that arrives late never answers for
//! another game. Play and the launch itself read the file again.

use crate::gui_v2::launch_readiness_summary::known_unplayable::{self, KnownUnplayable};
use archivefs_core::ArchiveKind;
use archivefs_core::amiga_whdload_archive::{
    ArchiveSlaveCandidate, discover_whdload_slaves_in_archive,
};
use archivefs_core::launch::planning::ResolvedIdentity;
use archivefs_core::launch::unverified_media::{
    MediaSystemEvidence, media_system_evidence, media_system_evidence_cached,
    platform_media_identity, platform_media_identity_fresh,
};
use archivefs_core::launch::{LaunchContentRef, launch_content_ref_for_unmounted};
use archivefs_core::{archive_mount_stage as stage, zip_cartridge_stage};
use eframe::egui;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

const REMEMBERED: usize = 512;
/// One game on a stuck disk must not keep another game waiting, but stuck
/// workers must not pile up either.
const MAX_WORKERS: usize = 4;
/// A game nobody has asked about for this long is not read further.
pub(crate) const ABANDONED: Duration = Duration::from_secs(5);
/// How long a check may take before the page says it has not finished. It
/// keeps running, and its answer is used if it still arrives.
pub(crate) const SLOW: Duration = Duration::from_secs(20);
/// How long an answer that can change by itself is used before it is read again.
const REFRESH: Duration = Duration::from_secs(5);
/// How often a question waiting for a free worker asks again.
const ASK_AGAIN: Duration = Duration::from_millis(200);
pub(crate) const SLOW_REASON: &str = "the disk has not answered yet";
const FAILED_REASON: &str = "the check stopped unexpectedly";

/// An answer, or why there is none yet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Checked<T> {
    Known(T),
    Checking,
    /// Not an answer: nothing is known about the file.
    Failed(&'static str),
}

impl<T: Default> Default for Checked<T> {
    fn default() -> Self {
        Checked::Known(T::default())
    }
}

impl<T> Checked<T> {
    pub(crate) fn map<U>(self, with: impl FnOnce(T) -> Checked<U>) -> Checked<U> {
        match self {
            Checked::Known(value) => with(value),
            Checked::Checking => Checked::Checking,
            Checked::Failed(reason) => Checked::Failed(reason),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Question {
    System,
    Identity,
    /// [`archivefs_core::archive_mount_stage::mounted_member_fits`].
    Mounted,
    /// [`archivefs_core::archive_mount_stage::mount_refusal`].
    MountRefusal,
    /// [`archivefs_core::zip_cartridge_stage::zip_cartridge_member_fits`].
    Cartridge,
    /// [`known_unplayable::inspect`]; the platform is not part of it.
    Unplayable,
    /// What a CUE sheet's disc offers to start; inspects its tracks and folder.
    Cue,
    /// The one start-up file (`.slave`) in a packed Amiga game; unpacks it.
    Whdload,
    /// The file's size, date and kind; asked by path alone.
    Facts,
    /// [`archivefs_core::confirmed_folders::still_applies`]: the folder
    /// confirmed for this system is still on the same storage.
    Confirmed,
}

impl Question {
    /// An answer that can change while the file does not (Ratarmount may be
    /// installed, a CUE sheet's track removed): the held one is shown while it
    /// is read again.
    fn refreshes(self) -> bool {
        matches!(
            self,
            Self::Mounted
                | Self::MountRefusal
                | Self::Cartridge
                | Self::Cue
                | Self::Facts
                | Self::Confirmed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    System(MediaSystemEvidence),
    // Boxed: these two are far larger than the other answers.
    Identity(Option<Box<ResolvedIdentity>>),
    Fits(Option<bool>),
    MountRefusal(Option<stage::MountRefusal>),
    Unplayable(Option<KnownUnplayable>),
    Content(Option<Box<LaunchContentRef>>),
    Whdload(Option<Box<ArchiveSlaveCandidate>>),
    /// The file could not be looked into this time.
    Unread,
    Facts(Option<Facts>),
}

/// What the file system says about a path. A game kept as a link is the file or
/// folder it leads to, where the launchers' own gate accepts the link; any other
/// link is neither. A read of it waits for the disk like any other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    len: u64,
    times: Option<Times>,
    pub(crate) is_file: bool,
    pub(crate) is_dir: bool,
}

#[cfg(unix)]
fn changed(metadata: &std::fs::Metadata) -> Option<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.ctime(), metadata.ctime_nsec()))
}

#[cfg(not(unix))]
fn changed(_: &std::fs::Metadata) -> Option<(i64, i64)> {
    None
}

impl Facts {
    fn read(path: &Path) -> Option<Self> {
        let mut metadata = std::fs::symlink_metadata(path).ok()?;
        if metadata.file_type().is_symlink()
            && let Ok(content) =
                archivefs_core::launch::linked_content::resolve_launch_content(path)
            && let Ok(target) = std::fs::symlink_metadata(&content.real)
        {
            metadata = target;
        }
        Some(Self {
            len: metadata.len(),
            times: metadata.modified().ok().map(|at| (at, changed(&metadata))),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
        })
    }
}

/// The path, size, and times of the last write and the last change. Nothing can
/// set a change time back, so a replaced file is seen even when its size and
/// date match.
type Stamp = (PathBuf, u64, Option<Times>);
type Times = (SystemTime, Option<(i64, i64)>);
type Key = (Stamp, String, Question);
type Read = fn(&Path, &str, Question) -> Answer;

/// Kept until its worker has ended, so a file is never read by two of them.
struct Job {
    result: Receiver<(Key, Answer, Instant)>,
    unanswered: Vec<Key>,
    /// Set once nobody asks about the file; its worker stops before the next
    /// question.
    abandoned: Arc<AtomicBool>,
}

struct Waiting {
    since: Instant,
    last_asked: Instant,
}

#[derive(Default)]
struct Answers {
    known: HashMap<Key, (Answer, Instant)>,
    /// Asked since the last frame, not yet handed to a worker.
    wanted: Vec<Key>,
    jobs: HashMap<Stamp, Job>,
    waiting: HashMap<Stamp, Waiting>,
    failed: HashSet<Key>,
    /// One clone per live worker, including abandoned ones still blocked.
    workers: Arc<()>,
    context: Option<egui::Context>,
}

thread_local! {static ANSWERS: RefCell<Answers> = RefCell::default();}

/// Registers the drawing thread's repaint target, collects answers and hands
/// out what was asked while drawing the last frame.
pub(crate) fn poll(context: &egui::Context) {
    ANSWERS.with_borrow_mut(|answers| {
        answers.context = Some(context.clone());
        answers.collect();
        answers.start(Instant::now(), read_again);
    });
}

/// What the file says about its system.
pub(crate) fn system(path: &Path, platform: &str) -> Checked<MediaSystemEvidence> {
    about(
        path,
        platform,
        Question::System,
        MediaSystemEvidence::Silent,
        |answer| match answer {
            Answer::System(evidence) => Some(evidence),
            _ => None,
        },
    )
}

/// The file's launch-only identity.
pub(crate) fn identity(path: &Path, platform: &str) -> Checked<Option<ResolvedIdentity>> {
    about(
        path,
        platform,
        Question::Identity,
        None,
        |answer| match answer {
            Answer::Identity(identity) => Some(identity.map(|identity| *identity)),
            _ => None,
        },
    )
}

/// Whether Play could mount this archive for `platform`; `None` when that
/// route does not apply to it (judged by name, nothing is read).
pub(crate) fn mounted(path: &Path, platform: &str) -> Checked<Option<bool>> {
    if !stage::is_archive_mount_request(path, platform) {
        return Checked::Known(None);
    }
    fits(path, platform, Question::Mounted)
}

/// Why Play could not mount this archive for `platform`.
pub(crate) fn mount_refusal(path: &Path, platform: &str) -> Checked<Option<stage::MountRefusal>> {
    if !stage::is_archive_mount_request(path, platform)
        && !stage::is_unserved_disc_zip(path, platform)
    {
        return Checked::Known(None);
    }
    about(
        path,
        platform,
        Question::MountRefusal,
        None,
        |answer| match answer {
            Answer::MountRefusal(refusal) => Some(refusal),
            _ => None,
        },
    )
}

/// Whether the folder confirmed for `platform` above `path` still counts: its
/// rule names that system and the folder is on the storage it was confirmed
/// on. Read again every few seconds, since another drive can be mounted at the
/// folder without the file changing.
pub(crate) fn confirmed(path: &Path, platform: &str) -> Checked<bool> {
    about(
        path,
        platform,
        Question::Confirmed,
        false,
        |answer| match answer {
            Answer::Fits(fits) => Some(fits == Some(true)),
            _ => None,
        },
    )
}

/// Where the confirmed folders are kept: beside the library the backend uses.
fn confirmed_store() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(store) = TEST_STORE.with_borrow(Clone::clone) {
        return Some(store);
    }
    archivefs_core::default_database_path()
        .ok()
        .map(|database| archivefs_core::confirmed_folders::store_path(&database))
}

#[cfg(test)]
thread_local! {static TEST_STORE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };}

/// Points [`confirmed`] at `store` on this thread, for a test.
#[cfg(test)]
pub(crate) fn use_confirmed_store(store: Option<PathBuf>) {
    TEST_STORE.with_borrow_mut(|held| *held = store);
}

/// Whether this archive holds one cartridge `platform`'s staging would
/// accept; `None` when that does not apply or could not be looked into.
pub(crate) fn cartridge(path: &Path, platform: &str) -> Checked<Option<bool>> {
    if !zip_cartridge_stage::is_zipped_cartridge_request(path, platform) {
        return Checked::Known(None);
    }
    fits(path, platform, Question::Cartridge)
}

/// [`zip_cartridge_stage::zip_cartridge_may_fit`], asked the same way.
pub(crate) fn cartridge_may_fit(path: &Path, platform: &str) -> Checked<bool> {
    let applies = zip_cartridge_stage::is_zipped_cartridge_request(path, platform);
    cartridge(path, platform).map(|fits| Checked::Known(applies && fits != Some(false)))
}

/// What the file's own cheap evidence says no check can make playable.
pub(crate) fn unplayable(path: &Path) -> Checked<Option<KnownUnplayable>> {
    about(
        path,
        "",
        Question::Unplayable,
        None,
        |answer| match answer {
            Answer::Unplayable(kind) => Some(kind),
            _ => None,
        },
    )
}

/// The runnable content of a catalogued, never-mounted file, by core's rule
/// for its kind. Only a CUE sheet's rule reads anything.
pub(crate) fn loose_content(kind: ArchiveKind, path: &Path) -> Checked<Option<LaunchContentRef>> {
    if kind != ArchiveKind::DirectGameImage
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
    {
        return Checked::Known(launch_content_ref_for_unmounted(kind, path));
    }
    about(path, "", Question::Cue, None, |answer| match answer {
        Answer::Content(content) => Some(content.map(|content| *content)),
        _ => None,
    })
}

/// The start-up file of a packed WHDLoad game; `None` unless `path` is such a
/// package holding exactly one. Judged by name first: nothing else is read.
pub(crate) fn whdload(path: &Path) -> Checked<Option<ArchiveSlaveCandidate>> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lha") || e.eq_ignore_ascii_case("lzh"))
    {
        return Checked::Known(None);
    }
    about(path, "", Question::Whdload, None, |answer| match answer {
        Answer::Whdload(found) => Some(found.map(|found| *found)),
        _ => None,
    })
}

fn fits(path: &Path, platform: &str, question: Question) -> Checked<Option<bool>> {
    about(
        path,
        platform,
        question,
        Some(false),
        |answer| match answer {
            Answer::Fits(fits) => Some(fits),
            _ => None,
        },
    )
}

/// The person asked for `path` to be checked again.
pub(crate) fn retry(path: &Path) {
    stage::look_for_ratarmount_again();
    ANSWERS.with_borrow_mut(|answers| answers.retry(path));
}

/// The file system's answer for `path`, `None` when it has no such file.
pub(crate) fn facts(path: &Path) -> Checked<Option<Facts>> {
    lookup((path.to_path_buf(), 0, None), "", Question::Facts).map(|answer| match answer {
        Answer::Facts(facts) => Checked::Known(facts),
        _ => Checked::Failed(FAILED_REASON),
    })
}

/// A game file as readiness knew it when Play was pressed. Nothing is read to
/// make one; the launch's own worker reads the file again and starts nothing
/// unless it is still that file.
pub(crate) struct Promise {
    path: PathBuf,
    facts: Facts,
    disc: bool,
}

/// What Play tells the person about a file that is not the one checked.
pub(crate) const CHANGED_SINCE_CHECKED: &str = "The game file changed after EmuWiz checked it, so nothing was started. Recheck this game, then press Play again.";

/// `None` for a path readiness holds nothing about, or a folder: the
/// emulator's own checks at launch are then the only ones, as before.
pub(crate) fn promise(path: &Path) -> Option<Promise> {
    let held = |answers: &Answers, stamp: Stamp, question| {
        answers
            .known
            .get(&(stamp, String::new(), question))
            .map(|(answer, _)| answer.clone())
    };
    ANSWERS.with_borrow(|answers| {
        let facts = if answers.context.is_some() {
            match held(answers, (path.to_path_buf(), 0, None), Question::Facts) {
                Some(Answer::Facts(facts)) => facts?,
                _ => return None,
            }
        } else {
            Facts::read(path)?
        };
        let stamp = (path.to_path_buf(), facts.len, facts.times);
        let disc = matches!(
            held(answers, stamp, Question::Cue),
            Some(Answer::Content(Some(content))) if content.has_runnable_path()
        );
        facts.is_file.then(|| Promise {
            path: path.to_path_buf(),
            facts,
            disc,
        })
    })
}

impl Promise {
    /// Reads the file: for the launch's own worker only.
    pub(crate) fn kept(&self) -> bool {
        Facts::read(&self.path).as_ref() == Some(&self.facts)
            && (!self.disc
                || launch_content_ref_for_unmounted(ArchiveKind::DirectGameImage, &self.path)
                    .is_some_and(|content| content.has_runnable_path()))
    }
}

/// Asks `question` about the file as it is now; `missing` answers for no file.
fn about<T>(
    path: &Path,
    platform: &str,
    question: Question,
    missing: T,
    wanted: impl FnOnce(Answer) -> Option<T>,
) -> Checked<T> {
    facts(path).map(|facts| {
        let Some(facts) = facts else {
            return Checked::Known(missing);
        };
        let stamp = (path.to_path_buf(), facts.len, facts.times);
        lookup(stamp, platform, question)
            .map(|answer| wanted(answer).map_or(Checked::Failed(FAILED_REASON), Checked::Known))
    })
}

fn lookup(stamp: Stamp, platform: &str, question: Question) -> Checked<Answer> {
    ANSWERS.with_borrow_mut(|answers| {
        answers.lookup(
            (stamp, platform.to_string(), question),
            Instant::now(),
            read,
        )
    })
}

/// [`read`], without a held answer that knows a file only by its size and date.
fn read_again(path: &Path, platform: &str, question: Question) -> Answer {
    match question {
        Question::System => Answer::System(media_system_evidence(path, platform)),
        Question::Identity => {
            Answer::Identity(platform_media_identity_fresh(path, platform).map(Box::new))
        }
        _ => read(path, platform, question),
    }
}

fn read(path: &Path, platform: &str, question: Question) -> Answer {
    match question {
        Question::System => Answer::System(media_system_evidence_cached(path, platform)),
        Question::Identity => {
            Answer::Identity(platform_media_identity(path, platform).map(Box::new))
        }
        Question::Mounted => Answer::Fits(stage::mounted_member_fits(path, platform)),
        Question::MountRefusal => Answer::MountRefusal(stage::mount_refusal(path, platform)),
        Question::Cartridge => Answer::Fits(zip_cartridge_stage::zip_cartridge_member_fits(
            path, platform,
        )),
        Question::Unplayable => Answer::Unplayable(known_unplayable::inspect(path)),
        Question::Cue => Answer::Content(
            launch_content_ref_for_unmounted(ArchiveKind::DirectGameImage, path).map(Box::new),
        ),
        Question::Whdload => {
            match discover_whdload_slaves_in_archive(path, &AtomicBool::new(false)) {
                Ok(mut found) => Answer::Whdload(
                    (found.candidates.len() == 1).then(|| Box::new(found.candidates.remove(0))),
                ),
                Err(_) => Answer::Unread,
            }
        }
        Question::Facts => Answer::Facts(Facts::read(path)),
        Question::Confirmed => Answer::Fits(Some(confirmed_store().is_some_and(|store| {
            archivefs_core::confirmed_folders::still_applies(&store, path, platform)
        }))),
    }
}

impl Answers {
    fn lookup(&mut self, key: Key, now: Instant, read: Read) -> Checked<Answer> {
        let Some(context) = self.context.clone() else {
            return Checked::Known(read(&key.0.0, &key.1, key.2));
        };
        self.collect();
        let held = self.known.get(&key).cloned();
        if let Some((answer, read_at)) = &held
            && !(key.2.refreshes() && now.saturating_duration_since(*read_at) >= REFRESH)
        {
            return Checked::Known(answer.clone());
        }
        let waiting = self.waiting.entry(key.0.clone()).or_insert(Waiting {
            since: now,
            last_asked: now,
        });
        waiting.last_asked = now;
        let slow = now.saturating_duration_since(waiting.since) >= SLOW;
        if held.is_none() && self.failed.contains(&key) {
            return Checked::Failed(FAILED_REASON);
        }
        // One worker per file; what it was not given is asked for again.
        if !self.jobs.contains_key(&key.0) && !self.wanted.contains(&key) {
            self.wanted.push(key);
            if self.no_worker_free() {
                context.request_repaint_after(ASK_AGAIN);
            } else {
                context.request_repaint();
            }
        }
        match held {
            Some((answer, _)) => Checked::Known(answer),
            None if slow => Checked::Failed(SLOW_REASON),
            None => Checked::Checking,
        }
    }

    fn retry(&mut self, path: &Path) {
        self.failed.retain(|key| key.0.0 != path);
        self.known
            .retain(|key, (answer, _)| key.0.0 != path || *answer != Answer::Unread);
        let now = Instant::now();
        // What can change by itself is read again now, not in a few seconds.
        if let Some(due) = now.checked_sub(REFRESH) {
            for (key, (_, read_at)) in &mut self.known {
                if key.0.0 == path && key.2.refreshes() {
                    *read_at = (*read_at).min(due);
                }
            }
        }
        for (stamp, waiting) in &mut self.waiting {
            if stamp.0 == path {
                (waiting.since, waiting.last_asked) = (now, now);
            }
        }
    }

    fn no_worker_free(&self) -> bool {
        Arc::strong_count(&self.workers) > MAX_WORKERS
    }

    fn collect(&mut self) {
        let mut finished = Vec::new();
        for (stamp, job) in &mut self.jobs {
            loop {
                match job.result.try_recv() {
                    Ok((key, answer, read_at)) => {
                        job.unanswered.retain(|asked| *asked != key);
                        if self.known.len() >= REMEMBERED {
                            self.known.clear();
                        }
                        self.known.insert(key, (answer, read_at));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished.push(stamp.clone());
                        break;
                    }
                }
            }
        }
        for stamp in finished {
            match self.jobs.remove(&stamp) {
                // The worker died before answering these; an answer it was
                // reading again is not trusted either.
                Some(job)
                    if !job.unanswered.is_empty() && !job.abandoned.load(Ordering::Relaxed) =>
                {
                    for key in &job.unanswered {
                        self.known.remove(key);
                    }
                    self.failed.extend(job.unanswered);
                }
                _ => {
                    self.waiting.remove(&stamp);
                }
            }
        }
    }

    fn start(&mut self, now: Instant, read: Read) {
        self.waiting
            .retain(|_, w| now.saturating_duration_since(w.last_asked) < ABANDONED);
        let waiting = &self.waiting;
        for (stamp, job) in &self.jobs {
            if !waiting.contains_key(stamp) {
                job.abandoned.store(true, Ordering::Relaxed);
            }
        }
        // A failed check is asked for again when the game is next chosen.
        self.failed.retain(|key| waiting.contains_key(&key.0));
        let Some(context) = self.context.clone() else {
            return;
        };
        let mut files: Vec<(Stamp, Vec<Key>)> = Vec::new();
        for key in std::mem::take(&mut self.wanted) {
            match files.iter_mut().find(|(stamp, _)| *stamp == key.0) {
                Some((_, keys)) => keys.push(key),
                None => files.push((key.0.clone(), vec![key])),
            }
        }
        for (stamp, keys) in files {
            // Without a free worker the question is dropped: whoever still
            // needs it asks again when the input is next built.
            if self.no_worker_free()
                || self.jobs.contains_key(&stamp)
                || !self.waiting.contains_key(&stamp)
            {
                continue;
            }
            // The reader is counted against the storage's budget too, and
            // is not started while the storage is not answering: like a
            // question with no free worker, it is asked again.
            let Ok(permit) = crate::storage_gate::permit_for(&stamp.0, stamp.1) else {
                continue;
            };
            let (sender, result) = mpsc::channel();
            let (worker, context, unanswered) =
                (self.workers.clone(), context.clone(), keys.clone());
            let abandoned = Arc::new(AtomicBool::new(false));
            let stop = abandoned.clone();
            let held: Vec<Option<Answer>> = keys
                .iter()
                .map(|key| self.known.get(key).map(|(answer, _)| answer.clone()))
                .collect();
            std::thread::spawn(move || {
                // Also when a read panics, so the failure is shown.
                let mut wake = Wake(Some(context));
                let _worker = worker;
                let _permit = permit;
                let sender = sender;
                let mut news = false;
                for (key, held) in keys.into_iter().zip(held) {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let read_at = Instant::now();
                    let answer = read(&key.0.0, &key.1, key.2);
                    news |= held.as_ref() != Some(&answer);
                    if sender.send((key, answer, read_at)).is_err() {
                        return;
                    }
                }
                // Unchanged answers need no new frame.
                if !news {
                    wake.0 = None;
                }
            });
            self.jobs.insert(
                stamp,
                Job {
                    result,
                    unanswered,
                    abandoned,
                },
            );
        }
    }
}

/// Wakes the interface once the worker's channel has closed.
struct Wake(Option<egui::Context>);

impl Drop for Wake {
    fn drop(&mut self) {
        if let Some(context) = &self.0 {
            crate::emulator_setup::answers::arrived(context);
            context.request_repaint();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    fn drawing() -> Answers {
        Answers {
            context: Some(egui::Context::default()),
            ..Default::default()
        }
    }

    fn key(path: &str, size: u64) -> Key {
        ((path.into(), size, None), "SNES".into(), Question::System)
    }

    fn settle(answers: &mut Answers, read: Read) {
        for _ in 0..500 {
            answers.start(Instant::now(), read);
            answers.collect();
            if answers.jobs.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer arrived");
    }

    fn named(path: &Path, _: &str, _: Question) -> Answer {
        assert_ne!(std::thread::current().name(), Some("drawing"));
        Answer::System(if path.starts_with("/nes") {
            MediaSystemEvidence::Contradicts("NES")
        } else {
            MediaSystemEvidence::Agrees
        })
    }

    #[test]
    fn a_drawing_thread_never_reads_and_a_background_thread_reads_directly() {
        std::thread::Builder::new()
            .name("drawing".into())
            .spawn(|| {
                let mut answers = drawing();
                let now = Instant::now();
                assert_eq!(answers.lookup(key("/a", 1), now, named), Checked::Checking);
                settle(&mut answers, named);
                assert_eq!(
                    answers.lookup(key("/a", 1), now, named),
                    Checked::Known(Answer::System(MediaSystemEvidence::Agrees))
                );
            })
            .unwrap()
            .join()
            .unwrap();
        let mut background = Answers::default();
        assert!(matches!(
            background.lookup(key("/a", 1), Instant::now(), named),
            Checked::Known(_)
        ));
        assert!(background.wanted.is_empty());
    }

    /// Runs `with` on a thread that draws, with no answers yet.
    pub(crate) fn while_drawing(with: impl FnOnce() + Send + 'static) {
        std::thread::spawn(|| {
            ANSWERS.with_borrow_mut(|answers| answers.context = Some(egui::Context::default()));
            with();
        })
        .join()
        .unwrap();
    }

    pub(crate) fn until_known<T: std::fmt::Debug>(ask: impl Fn() -> Checked<T>) -> T {
        for _ in 0..500 {
            if let Checked::Known(answer) = ask() {
                return answer;
            }
            ANSWERS.with_borrow_mut(|answers| {
                answers.collect();
                answers.start(Instant::now(), read);
            });
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer arrived");
    }

    /// Asks until the answer is `done`, letting workers read meanwhile (a held
    /// answer is read again after [`REFRESH`]).
    pub(crate) fn until<T: std::fmt::Debug>(
        ask: impl Fn() -> Checked<T>,
        done: impl Fn(&T) -> bool,
    ) -> T {
        let deadline = Instant::now() + REFRESH * 3;
        loop {
            let answer = ask();
            match answer {
                Checked::Known(answer) if done(&answer) => return answer,
                answer if Instant::now() >= deadline => panic!("never done: {answer:?}"),
                _ => {}
            }
            ANSWERS.with_borrow_mut(|answers| {
                answers.collect();
                answers.start(Instant::now(), read);
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A game kept as a link is the file it leads to: it used to read as "can't
    /// start this game file as it is stored". A link that leads nowhere, or to
    /// another file than the one checked, still starts nothing.
    #[cfg(unix)]
    #[test]
    fn a_game_kept_as_a_link_is_runnable_and_a_broken_link_is_not() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let real = root.join("elsewhere.rvz");
        std::fs::write(&real, b"RVZ\x01 a disc").unwrap();
        let link = root.join("game.rvz");
        symlink(&real, &link).unwrap();
        let broken = root.join("broken.rvz");
        symlink(root.join("gone.rvz"), &broken).unwrap();
        let other = root.join("other.rvz");
        std::fs::write(&other, b"RVZ\x01 another disc").unwrap();
        while_drawing(move || {
            let kind = ArchiveKind::DirectGameImage;
            let found = until_known(|| facts(&link)).unwrap();
            assert!(found.is_file && !found.is_dir);
            assert!(crate::emulator_setup::catalogued_content_shape_ok(
                kind, &link
            ));
            let content = until_known(|| loose_content(kind, &link)).unwrap();
            assert_eq!(content.resolved_path.as_deref(), Some(link.as_path()));
            let promise = promise(&link).unwrap();
            assert!(promise.kept());
            std::fs::remove_file(&link).unwrap();
            symlink(&other, &link).unwrap();
            assert!(!promise.kept(), "the link leads elsewhere now");

            let found = until_known(|| facts(&broken)).unwrap();
            assert!(!found.is_file && !found.is_dir);
            assert!(!crate::emulator_setup::catalogued_content_shape_ok(
                kind, &broken
            ));
        });
    }

    /// Status reads wait for the disk too: before the first worker answers,
    /// not even the file's size is known, and nothing else has been asked.
    #[test]
    fn a_drawing_thread_learns_the_files_size_and_kind_from_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.nes");
        std::fs::write(&path, b"NES\x1a").unwrap();
        while_drawing(move || {
            assert_eq!(system(&path, "NES"), Checked::Checking);
            assert_eq!(identity(&path, "NES"), Checked::Checking);
            assert!(!crate::emulator_setup::catalogued_content_shape_ok(
                archivefs_core::ArchiveKind::ArcadeSetDirectory,
                &path
            ));
            ANSWERS.with_borrow(|answers| {
                assert!(answers.known.is_empty());
                assert_eq!(answers.wanted.len(), 1);
                assert_eq!(answers.wanted[0].2, Question::Facts);
            });
            assert!(until_known(|| facts(&path)).is_some_and(|facts| facts.is_file));
            assert!(until_known(|| facts(path.parent().unwrap())).is_some_and(|f| f.is_dir));
            let gone = path.with_extension("gone");
            assert_eq!(until_known(|| facts(&gone)), None);
            assert_eq!(
                system(&gone, "NES"),
                Checked::Known(MediaSystemEvidence::Silent)
            );
        });
    }

    /// Replaces the file at `path` by another of the same size and date.
    pub(crate) fn replace(path: &Path) {
        let old = std::fs::metadata(path).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let new = path.with_extension("new");
        std::fs::write(&new, vec![b'#'; old.len() as usize]).unwrap();
        std::fs::File::open(&new)
            .unwrap()
            .set_modified(old.modified().unwrap())
            .unwrap();
        std::fs::rename(&new, path).unwrap();
        let now = std::fs::metadata(path).unwrap();
        assert_eq!(
            (now.len(), now.modified().unwrap()),
            (old.len(), old.modified().unwrap())
        );
    }

    /// What readiness held never authorises a launch: the file is read again,
    /// and one replaced since, even by another of the same size and date, is
    /// not the one that was checked.
    #[test]
    fn a_file_replaced_after_it_was_checked_breaks_the_promise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.nes");
        std::fs::write(&path, b"NES\x1a and the rest").unwrap();
        while_drawing(move || {
            assert!(promise(&path).is_none(), "nothing is known yet");
            until_known(|| facts(&path));
            let promised = promise(&path).unwrap();
            assert!(promised.kept());
            replace(&path);
            assert!(!promised.kept());
            // The held facts still describe the old file.
            assert!(!promise(&path).unwrap().kept());
            std::fs::remove_file(&path).unwrap();
            assert!(!promise(&path).unwrap().kept());
            let folder = path.parent().unwrap();
            until_known(|| facts(folder));
            assert!(promise(folder).is_none());
        });
    }

    /// A CUE disc promises its tracks too.
    #[test]
    fn a_disc_whose_track_is_gone_breaks_the_promise() {
        let dir = tempfile::tempdir().unwrap();
        let cue = dir.path().join("Game.cue");
        let track = dir.path().join("Game.bin");
        std::fs::write(
            &cue,
            b"FILE \"Game.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
        )
        .unwrap();
        std::fs::write(&track, vec![0u8; 2352 * 20]).unwrap();
        while_drawing(move || {
            until_known(|| loose_content(ArchiveKind::DirectGameImage, &cue));
            let promised = promise(&cue).unwrap();
            assert!(promised.kept());
            std::fs::remove_file(&track).unwrap();
            assert!(!promised.kept());
        });
    }

    /// A disc's sheet, tracks and folder are inspected by a worker, and a track
    /// removed later (the sheet unchanged) is noticed.
    #[test]
    fn a_cue_disc_is_inspected_by_a_worker_and_again_later() {
        let dir = tempfile::tempdir().unwrap();
        let cue = dir.path().join("Game.cue");
        let track = dir.path().join("Game.bin");
        std::fs::write(
            &cue,
            b"FILE \"Game.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
        )
        .unwrap();
        std::fs::write(&track, vec![0u8; 2352 * 20]).unwrap();
        let kind = ArchiveKind::DirectGameImage;
        let direct = launch_content_ref_for_unmounted(kind, &cue).unwrap();
        assert!(direct.has_runnable_path(), "{direct:?}");
        while_drawing(move || {
            assert_eq!(loose_content(kind, &cue), Checked::Checking);
            assert_eq!(until_known(|| loose_content(kind, &cue)), Some(direct));
            std::fs::remove_file(&track).unwrap();
            ANSWERS.with_borrow_mut(|answers| {
                for (_, read_at) in answers.known.values_mut() {
                    *read_at = Instant::now().checked_sub(REFRESH * 2).unwrap();
                }
            });
            // The held answer is shown while the disc is read again.
            assert!(until_known(|| loose_content(kind, &cue)).is_some());
            for _ in 0..500 {
                if !until_known(|| loose_content(kind, &cue))
                    .unwrap()
                    .has_runnable_path()
                {
                    return;
                }
                ANSWERS.with_borrow_mut(|answers| answers.start(Instant::now(), read));
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the missing track was never noticed");
        });
    }

    /// A replaced file is a new question: the old answer is never its answer.
    #[test]
    fn a_replaced_file_is_checked_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pkg");
        std::fs::write(&path, [0x7f, b'P', b'K', b'G', 0x80, 0, 0, 1]).unwrap();
        while_drawing(move || {
            assert_eq!(
                until_known(|| unplayable(&path)),
                Some(KnownUnplayable::Ps3Package)
            );
            std::fs::write(&path, b"not a package at all").unwrap();
            // As when the held facts are due to be read again.
            ANSWERS.with_borrow_mut(|answers| {
                for (key, (_, read_at)) in &mut answers.known {
                    if key.2 == Question::Facts {
                        *read_at = Instant::now().checked_sub(REFRESH * 2).unwrap();
                    }
                }
            });
            let mut answer = unplayable(&path);
            for _ in 0..500 {
                ANSWERS.with_borrow_mut(|answers| {
                    answers.collect();
                    answers.start(Instant::now(), read);
                });
                answer = unplayable(&path);
                if answer == Checked::Known(None) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(answer, Checked::Known(None));
        });
    }

    #[test]
    fn a_late_answer_only_answers_for_its_own_unchanged_file() {
        let mut answers = drawing();
        let now = Instant::now();
        assert_eq!(
            answers.lookup(key("/nes/a", 1), now, named),
            Checked::Checking
        );
        // The person has moved on; the first answer arrives afterwards.
        answers.start(now, named);
        assert_eq!(answers.lookup(key("/b", 1), now, named), Checked::Checking);
        settle(&mut answers, named);
        assert_eq!(
            answers.lookup(key("/b", 1), now, named),
            Checked::Known(Answer::System(MediaSystemEvidence::Agrees))
        );
        assert_eq!(
            answers.lookup(key("/nes/a", 1), now, named),
            Checked::Known(Answer::System(MediaSystemEvidence::Contradicts("NES")))
        );
        assert_eq!(
            answers.lookup(key("/nes/a", 2), now, named),
            Checked::Checking,
            "the same path with another size is another question"
        );
    }

    #[test]
    fn a_failed_worker_leaves_the_question_unanswered() {
        fn fails(_: &Path, _: &str, _: Question) -> Answer {
            panic!("the disk went away")
        }
        let mut answers = drawing();
        let now = Instant::now();
        assert_eq!(answers.lookup(key("/a", 1), now, fails), Checked::Checking);
        settle(&mut answers, fails);
        for _ in 0..3 {
            assert_eq!(
                answers.lookup(key("/a", 1), now, named),
                Checked::Failed(FAILED_REASON)
            );
            answers.start(now, named);
            assert!(answers.jobs.is_empty(), "not tried again by itself");
        }
        answers.retry(Path::new("/a"));
        assert_eq!(answers.lookup(key("/a", 1), now, named), Checked::Checking);
        settle(&mut answers, named);
        assert!(matches!(
            answers.lookup(key("/a", 1), now, named),
            Checked::Known(_)
        ));
    }

    static STUCK: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    fn stuck(path: &Path, platform: &str, question: Question) -> Answer {
        if path.starts_with("/stuck") {
            let gate = STUCK.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
        }
        named(path, platform, question)
    }

    #[test]
    fn a_stuck_disk_blocks_nobody_and_an_abandoned_game_is_read_no_further() {
        let (release, gate) = mpsc::channel::<()>();
        *STUCK.lock().unwrap() = Some(gate);
        let mut answers = drawing();
        let now = Instant::now();
        answers.lookup(key("/stuck/a", 1), now, stuck);
        answers.lookup(
            (key("/stuck/a", 1).0, "SNES".into(), Question::Identity),
            now,
            stuck,
        );
        answers.start(now, stuck);
        answers.lookup(key("/other", 1), now, stuck);
        answers.start(now, stuck);
        for _ in 0..500 {
            answers.collect();
            if answers.known.contains_key(&key("/other", 1)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(answers.known.contains_key(&key("/other", 1)));
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), now, stuck),
            Checked::Checking
        );
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), now + SLOW, stuck),
            Checked::Failed(SLOW_REASON)
        );
        // Asked again, with or without a frame that does not ask in between,
        // and after being abandoned: the read still running is not started a
        // second time, and another game still gets a worker.
        answers.retry(Path::new("/stuck/a"));
        answers.start(now + SLOW, stuck);
        assert_eq!(
            answers.lookup(key("/stuck/a", 1), Instant::now(), stuck),
            Checked::Checking
        );
        for _ in 0..500 {
            if Arc::strong_count(&answers.workers) == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for visit in 1..=6 {
            let gone = Instant::now() + ABANDONED * visit * 2;
            answers.start(gone, stuck);
            assert!(answers.waiting.is_empty(), "abandoned");
            answers.lookup(key("/stuck/a", 1), gone, stuck);
            answers.start(gone, stuck);
            assert_eq!(answers.jobs.len(), 1);
            assert_eq!(Arc::strong_count(&answers.workers), 2, "one worker");
        }
        answers.lookup(key("/other", 2), Instant::now(), stuck);
        answers.start(Instant::now(), stuck);
        for _ in 0..500 {
            answers.collect();
            if answers.known.contains_key(&key("/other", 2)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(answers.known.contains_key(&key("/other", 2)));
        drop(release);
        for _ in 0..500 {
            if Arc::strong_count(&answers.workers) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&answers.workers), 1, "the worker stopped");
        answers.collect();
        // The question it was stuck on is answered, the next was never read,
        // and neither counts as failed.
        assert!(answers.jobs.is_empty() && answers.failed.is_empty());
        assert_eq!(
            answers.lookup(
                (key("/stuck/a", 1).0, "SNES".into(), Question::Identity),
                Instant::now(),
                stuck
            ),
            Checked::Checking
        );
    }

    #[test]
    fn an_answer_that_can_change_is_shown_while_it_is_read_again() {
        fn no(_: &Path, _: &str, _: Question) -> Answer {
            Answer::Fits(Some(false))
        }
        fn yes(_: &Path, _: &str, _: Question) -> Answer {
            Answer::Fits(Some(true))
        }
        let mut answers = drawing();
        let asked = (key("/a.zip", 1).0, "SNES".to_string(), Question::Cartridge);
        answers.lookup(asked.clone(), Instant::now(), no);
        settle(&mut answers, no);
        let later = Instant::now() + REFRESH;
        assert_eq!(
            answers.lookup(asked.clone(), later, yes),
            Checked::Known(Answer::Fits(Some(false)))
        );
        answers.start(later, yes);
        settle(&mut answers, yes);
        assert_eq!(
            answers.lookup(asked, Instant::now(), yes),
            Checked::Known(Answer::Fits(Some(true)))
        );
    }

    #[test]
    fn stuck_workers_do_not_pile_up() {
        fn blocks(_: &Path, _: &str, _: Question) -> Answer {
            std::thread::sleep(Duration::from_millis(300));
            Answer::System(MediaSystemEvidence::Silent)
        }
        let mut answers = drawing();
        let now = Instant::now();
        for game in 0..MAX_WORKERS + 3 {
            answers.lookup(key(&format!("/g{game}"), 1), now, blocks);
            answers.start(now, blocks);
        }
        assert_eq!(answers.jobs.len(), MAX_WORKERS);
    }
}

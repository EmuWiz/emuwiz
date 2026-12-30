//! Whether the selected game's storage is delivering its file right now.
//!
//! A remote-backed file can still be listed after its data has gone, and a
//! read of it then hangs for half a minute. The answer comes from
//! [`archivefs_core::source_availability`], whose reader is a child process
//! stopped at a deadline, and is asked for on a worker thread: this thread
//! only reads the mount table (once per selected game) and never the file.
//!
//! A file on this computer's own disks is never probed. For anything else
//! the card says Checking until the answer is in, Play is only started on an
//! answer taken at the press (see [`SourceCheck::fresh_for_play`]), and an
//! answer is never refreshed in the background: one small read per look,
//! one per Play, one per Recheck.
//!
//! At most one probe is out at a time. Moving through games while it runs
//! starts nothing more: the latest game asked for is probed when it ends.

use super::{GameReadinessSummary, ReadinessAction, ReadinessPresentationState, SourceSummary};
use archivefs_core::save_library::storage::Storage;
use archivefs_core::source_availability::{Availability, ProbeResult};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// A Play press accepts an answer this much older than itself.
const FRESH_FOR_PLAY: Duration = Duration::from_secs(10);

pub(crate) type Prober = Arc<dyn Fn(&Path) -> ProbeResult + Send + Sync>;
type Classifier = fn(&Path) -> Storage;
/// The sentence when the mount a path is on is remembered as not
/// answering (by any reader, on any page); asks nothing.
type MountAnswer = fn(&Path) -> Option<String>;

/// Unit tests ask nothing of the shared watch (see `SourceCheck::default`).
#[cfg(not(test))]
fn shared_mount_answer(path: &Path) -> Option<String> {
    crate::storage_gate::watch().unavailable(path)
}

/// A worker's answer: its generation, the answer, and when the probe
/// finished (not when this thread got round to reading it).
/// A probe's answer, when it finished, and whether the file is in a
/// collection of archives on this computer's own disks: found out by the
/// worker, never on the window's thread (it reads every process's command
/// line, which can wait on storage that hangs).
type Finished = (u64, ProbeResult, Instant, bool);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    Pending,
    Known(ProbeResult),
}

/// The selected game's availability answer, asked for by at most one worker
/// at a time.
pub(crate) struct SourceCheck {
    path: Option<PathBuf>,
    storage: Storage,
    generation: u64,
    /// The answer and when its probe finished.
    result: Option<(ProbeResult, Instant)>,
    /// With `result`: the file is in a local archive collection, so no
    /// answer in time means a busy drive, not remote storage.
    local_archive: bool,
    /// When to ask again by itself while the answer is temporary.
    backoff: archivefs_core::storage_state::Backoff,
    /// The generation a worker is out for.
    in_flight: Option<u64>,
    /// The mount that worker is asking.
    in_flight_mount: Option<u64>,
    /// The mount a path is on: a check of one mount never waits behind a
    /// check of another that has hung.
    mount_of: fn(&Path) -> Option<u64>,
    /// The shown game wants an answer while a worker is out for another:
    /// asked for (with this to wake) as soon as that one is back.
    queued: Option<egui::Context>,
    classify: Classifier,
    prober: Option<Prober>,
    mount_answer: MountAnswer,
    /// Recheck also forgets what the shared watch holds about the file.
    shared: bool,
    tx: Sender<Finished>,
    rx: Receiver<Finished>,
}

impl Default for SourceCheck {
    /// The real probe. In unit tests nothing is probed unless a test asks
    /// (see [`SourceCheck::with_prober`]): every file reads as local.
    fn default() -> Self {
        #[cfg(not(test))]
        let check = {
            // The shared watch's own reader: one budget, one remembered
            // answer per mount, and this file's answer held for every page.
            let watch = crate::storage_gate::watch();
            let mut check = Self::new(
                live_storage,
                Some(Arc::new(move |path: &Path| {
                    let result = watch.prober().probe(path);
                    watch.note_probe(path, &result);
                    result
                }) as Prober),
            );
            check.mount_answer = shared_mount_answer;
            check.mount_of = |path| crate::storage_gate::watch().place(path).mount_id;
            check.shared = true;
            check
        };
        #[cfg(test)]
        let check = Self::new(|_| Storage::Local, None);
        check
    }
}

/// Where the mount table says `path` is kept: what decides whether a file is
/// probed at all.
fn live_storage(path: &Path) -> Storage {
    archivefs_core::save_library::storage::Mounts::live()
        .place(path)
        .storage
}

impl SourceCheck {
    fn new(classify: Classifier, prober: Option<Prober>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            path: None,
            storage: Storage::Local,
            generation: 0,
            result: None,
            local_archive: false,
            backoff: Default::default(),
            in_flight: None,
            in_flight_mount: None,
            mount_of: |_| None,
            queued: None,
            classify,
            prober,
            mount_answer: |_| None,
            shared: false,
            tx,
            rx,
        }
    }

    /// Which mount a path is on comes from `mount_of`.
    #[cfg(test)]
    pub(crate) fn with_mounts(mut self, mount_of: fn(&Path) -> Option<u64>) -> Self {
        self.mount_of = mount_of;
        self
    }

    /// The mount's remembered answer comes from `mount_answer`.
    #[cfg(test)]
    pub(crate) fn with_mount_answer(mut self, mount_answer: MountAnswer) -> Self {
        self.mount_answer = mount_answer;
        self
    }

    /// The mount stopped answering after this file's own check (or before
    /// one was made): the card says so now, and no reader is started.
    fn note_mount(&mut self) -> bool {
        if self.storage == Storage::Local || self.prober.is_none() {
            return false;
        }
        let Some(path) = self.path.as_deref() else {
            return false;
        };
        let Some(detail) = (self.mount_answer)(path) else {
            return false;
        };
        match &mut self.result {
            // The file's own refusal keeps its words; it is as current as
            // the mount's.
            Some((result, at)) if !result.availability.playable() => *at = Instant::now(),
            result => {
                *result = Some((
                    ProbeResult {
                        // No answer in time: never proof the file is gone.
                        availability: Availability::TimedOut,
                        storage: self.storage,
                        elapsed: Duration::ZERO,
                        bytes_read: 0,
                        reader_ended: true,
                        detail,
                    },
                    Instant::now(),
                ));
            }
        }
        true
    }

    /// Every file is treated as remote-backed and answered by `prober`.
    #[cfg(test)]
    pub(crate) fn with_prober(prober: Prober) -> Self {
        Self::new(|_| Storage::Remote, Some(prober))
    }

    /// As if a worker for `path` had finished at `finished` and its answer
    /// were only now waiting to be read.
    #[cfg(test)]
    pub(crate) fn inject_finished(&mut self, path: &Path, result: ProbeResult, finished: Instant) {
        self.track(path);
        self.in_flight = Some(self.generation);
        self.tx
            .send((self.generation, result, finished, false))
            .unwrap();
    }

    /// Files are classified as production does, from the live mount table.
    #[cfg(test)]
    pub(crate) fn with_live_classifier(prober: Prober) -> Self {
        Self::new(live_storage, Some(prober))
    }

    /// Takes in what came back. When the worker out is back and the shown
    /// game still wants an answer, asks for it now.
    fn drain(&mut self) {
        while let Ok((generation, result, finished, local)) = self.rx.try_recv() {
            if self.in_flight == Some(generation) {
                self.in_flight = None;
            }
            if generation == self.generation {
                self.local_archive = local;
                let now = self.state_of(&result);
                self.backoff = self.backoff.after(now);
                self.result = Some((result, finished));
            }
        }
        if self.in_flight.is_none()
            && let Some(repaint) = self.queued.take()
            && self.result.is_none()
        {
            self.start(&repaint);
        }
    }

    /// Move to `path`, forgetting another file's answer. Reads the mount
    /// table once; nothing of the file.
    fn track(&mut self, path: &Path) {
        if self.path.as_deref() != Some(path) {
            self.generation += 1;
            self.result = None;
            self.local_archive = false;
            self.backoff = Default::default();
            // Asked again by the next look at this game, if it wants one.
            self.queued = None;
            self.storage = (self.classify)(path);
            self.path = Some(path.to_path_buf());
        }
    }

    /// Where the file stands in the owner's eight states. Asks nothing:
    /// whether it is in a local archive collection came with the answer.
    fn state_of(&self, result: &ProbeResult) -> archivefs_core::storage_state::StorageState {
        archivefs_core::storage_state::StorageState::from_probe(result, self.local_archive)
    }

    /// Local storage, or no probe to ask: answered without one.
    fn unprobed(&self) -> Option<ProbeResult> {
        (self.storage == Storage::Local || self.prober.is_none()).then(|| ProbeResult {
            availability: Availability::Available,
            storage: self.storage,
            elapsed: Duration::ZERO,
            bytes_read: 0,
            reader_ended: true,
            detail: "Not probed.".into(),
        })
    }

    fn start(&mut self, repaint: &egui::Context) {
        let (Some(path), Some(prober)) = (self.path.clone(), self.prober.clone()) else {
            return;
        };
        if self.in_flight == Some(self.generation) {
            return;
        }
        let mount = (self.mount_of)(&path);
        if self.in_flight.is_some() && self.in_flight_mount == mount {
            // One probe out at a time on a mount: this game's waits for it.
            self.queued = Some(repaint.clone());
            return;
        }
        // A probe out on another mount (a hung one, perhaps) is not waited
        // for: its answer is for another game and is dropped when it comes.
        let (generation, tx, repaint) = (self.generation, self.tx.clone(), repaint.clone());
        let spawned = std::thread::Builder::new()
            .name("source-availability".into())
            .spawn(move || {
                // Always answers, so a failed probe never leaves the slot
                // taken for good.
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prober(&path)))
                        .unwrap_or_else(|_| ProbeResult {
                            availability: Availability::Unavailable,
                            storage: Storage::Unknown,
                            elapsed: Duration::ZERO,
                            bytes_read: 0,
                            reader_ended: true,
                            detail: "The check itself failed.".into(),
                        });
                let local = archivefs_core::storage_state::in_local_archive_collection(&path);
                let _ = tx.send((generation, result, Instant::now(), local));
                repaint.request_repaint();
            });
        if spawned.is_ok() {
            self.in_flight = Some(self.generation);
            self.in_flight_mount = mount;
        }
    }

    /// Per-frame entry: the answer for `path`, asked for once when `repaint`
    /// is given. Never blocks and never touches the file on this thread.
    pub(crate) fn poll(&mut self, path: &Path, repaint: Option<&egui::Context>) -> Answer {
        self.track(path);
        self.drain();
        if let Some(local) = self.unprobed() {
            return Answer::Known(local);
        }
        self.note_mount();
        match (&self.result, repaint) {
            // A temporary answer is asked again by itself after the
            // backoff, and shown as it is meanwhile; the page is woken
            // for it, as nothing else would.
            (Some((result, at)), Some(repaint)) if self.state_of(result).temporary() => {
                let result = result.clone();
                let left = self.backoff.wait().saturating_sub(at.elapsed());
                if left.is_zero() {
                    self.start(repaint);
                } else {
                    repaint.request_repaint_after(left);
                }
                Answer::Known(result)
            }
            (Some((result, _)), _) => Answer::Known(result.clone()),
            (None, Some(repaint)) => {
                self.start(repaint);
                Answer::Pending
            }
            (None, None) => Answer::Pending,
        }
    }

    /// The answer a Play pressed at `asked` may start on: one taken no
    /// earlier than shortly before the press. An older one is asked again.
    /// The older answer stays on the card meanwhile, so the button that was
    /// pressed stays as it is (and keeps the focus), the one press is
    /// enough, and pressing again while it waits asks nothing more.
    pub(crate) fn fresh_for_play(
        &mut self,
        path: &Path,
        asked: Instant,
        repaint: &egui::Context,
    ) -> Answer {
        self.track(path);
        self.drain();
        if let Some(local) = self.unprobed() {
            return Answer::Known(local);
        }
        // A mount remembered as not answering refuses at once: only a
        // Recheck asks it again.
        let refusing = self.note_mount();
        if let Some((result, at)) = &self.result
            && (refusing || *at + FRESH_FOR_PLAY >= asked)
        {
            return Answer::Known(result.clone());
        }
        if self
            .result
            .as_ref()
            .is_some_and(|(result, _)| !result.availability.playable())
        {
            // A refusal from before is not kept on the card while asking.
            self.result = None;
        }
        self.start(repaint);
        Answer::Pending
    }

    /// Recheck: the next look asks the storage again.
    pub(crate) fn forget(&mut self) {
        self.generation += 1;
        self.result = None;
        self.backoff = Default::default();
        if self.shared
            && let Some(path) = &self.path
        {
            crate::storage_gate::recheck(path);
        }
    }

    /// Whether the game's storage has answered that it is delivering the
    /// file: only then is anything of the game read or checked.
    pub(crate) fn open(&mut self, path: &Path, repaint: Option<&egui::Context>) -> bool {
        matches!(self.poll(path, repaint), Answer::Known(result) if result.availability.playable())
    }
}

/// The answer on the card. A source that is not delivering is never offered
/// for Play and never left reading as Checking; a more specific refusal
/// (no emulator, missing BIOS) keeps its own wording.
pub(crate) fn apply(summary: &mut GameReadinessSummary, result: &ProbeResult) {
    if result.availability == Availability::Slow
        && summary.primary_action == Some(ReadinessAction::Play)
    {
        summary
            .warnings
            .push("This game's storage is answering slowly. Starting it may take a while.".into());
    }
    if result.availability.playable()
        || !(summary.primary_action == Some(ReadinessAction::Play)
            || summary.status == ReadinessPresentationState::Checking)
    {
        return;
    }
    let (headline, explanation) = refusal(result.availability);
    summary.status = ReadinessPresentationState::SourceUnavailable;
    summary.headline = headline.into();
    summary.explanation = explanation.into();
    summary.source = SourceSummary::Unavailable;
    summary.primary_action = Some(ReadinessAction::RecheckReadiness);
    summary.warnings.clear();
    summary.details.push(result.detail.clone());
}

/// Headline and explanation for an answer that refuses Play. Shared by the
/// card and the Launch page.
pub(crate) fn refusal(availability: Availability) -> (&'static str, &'static str) {
    match availability {
        Availability::AgedOut => (
            "Not available right now",
            "This game's storage still lists the file but is not delivering it. Remote files can expire and then have to be fetched again by the service that provides them. EmuWiz stopped waiting after a few seconds and changed nothing. Recheck readiness to try again.",
        ),
        Availability::NotChecked => (
            "Storage not checked yet",
            "EmuWiz did not check this game's storage this time: earlier checks are still waiting for storage that stopped answering, and no more are started until they end. Games on other storage are checked as usual. Nothing was started or changed. Recheck readiness in a little while.",
        ),
        Availability::TimedOut | Availability::Unavailable => (
            "Check timed out, retrying",
            "This game's storage did not answer in time; the drive may be busy with other work. That does not mean the file is missing or damaged. EmuWiz tries again by itself, or Check again now. Nothing was changed.",
        ),
        Availability::Offline => (
            "Collection offline",
            "This game's folder cannot be reached. Usually its drive or collection is not connected or not mounted: connect it and the game comes back by itself. If it is connected, the folder may have been moved or deleted. Nothing was changed.",
        ),
        Availability::Denied => (
            "Permission denied",
            "The storage refused EmuWiz access to this game's file. Check its permissions, then Check again. Nothing was changed.",
        ),
        Availability::Missing => (
            "The game file is not there",
            "The game's folder answered, and this file is not in it. It may have been moved or deleted, or another drive may be connected in its place. Nothing was changed.",
        ),
        Availability::Available | Availability::Slow => {
            ("Available", "The game's storage answered.")
        }
    }
}

/// No answer yet: Play is not offered until the storage has answered.
pub(crate) fn apply_pending(summary: &mut GameReadinessSummary) {
    if !matches!(
        summary.status,
        ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings
    ) || summary.primary_action != Some(ReadinessAction::Play)
    {
        return;
    }
    apply_checking(summary);
}

/// Nothing of the game has been read or checked yet: its storage is asked
/// first, and the card says so.
pub(crate) fn apply_checking(summary: &mut GameReadinessSummary) {
    summary.status = ReadinessPresentationState::Checking;
    summary.headline = "Checking the game's storage".into();
    summary.explanation =
        "EmuWiz is checking that this game's storage is delivering the file. This takes a few seconds at most and reads only its first few kilobytes."
            .into();
    summary.primary_action = None;
    summary.warnings.clear();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Not a test normally; the probe's reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_SOURCE_PROBE_CHILD").is_some() {
            // The reader's own arguments follow the test runner's.
            let arguments: Vec<_> = std::env::args_os().collect();
            let at = arguments
                .iter()
                .position(|argument| argument == "--test-threads=1")
                .unwrap();
            archivefs_core::source_availability::run_helper(&arguments[at + 1..]).unwrap();
        }
    }

    /// The real probe and its real reader (this test program run again),
    /// with a short deadline.
    pub(crate) fn real_prober(deadline: Duration) -> Prober {
        let mut prober = archivefs_core::source_availability::SourceProber::new(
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
        prober.deadline = deadline;
        let prober = prober.with_own_ledger();
        Arc::new(move |path: &Path| prober.probe_as(path, Storage::Remote))
    }

    fn result(availability: Availability) -> ProbeResult {
        ProbeResult {
            availability,
            storage: Storage::Remote,
            elapsed: Duration::from_millis(5),
            bytes_read: 0,
            reader_ended: true,
            detail: "seen".into(),
        }
    }

    fn counted(availability: Availability) -> (Prober, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        (
            Arc::new(move |_: &Path| {
                seen.fetch_add(1, Ordering::SeqCst);
                result(availability)
            }),
            count,
        )
    }

    fn settle(check: &mut SourceCheck, path: &Path) -> Answer {
        let context = egui::Context::default();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match check.poll(path, Some(&context)) {
                Answer::Pending if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                answer => return answer,
            }
        }
    }

    fn ready() -> GameReadinessSummary {
        let mut summary = super::super::not_started_summary();
        summary.status = ReadinessPresentationState::Ready;
        summary.primary_action = Some(ReadinessAction::Play);
        summary
    }

    #[test]
    fn a_local_file_is_answered_without_a_probe() {
        let (prober, count) = counted(Availability::AgedOut);
        let mut check = SourceCheck::new(|_| Storage::Local, Some(prober));
        let context = egui::Context::default();
        let answer = check.poll(Path::new("/games/a.bin"), Some(&context));
        assert!(matches!(answer, Answer::Known(r) if r.availability.playable()));
        let answer = check.fresh_for_play(Path::new("/games/a.bin"), Instant::now(), &context);
        assert!(matches!(answer, Answer::Known(r) if r.availability.playable()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn one_probe_per_look_and_no_refresh_behind_the_persons_back() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        // Without a context to wake, nothing is asked.
        assert_eq!(check.poll(path, None), Answer::Pending);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert_eq!(
            settle(&mut check, path),
            Answer::Known(result(Availability::Available))
        );
        for _ in 0..50 {
            assert!(matches!(settle(&mut check, path), Answer::Known(_)));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Another game: its own answer, never the first one's.
        let other = Path::new("/remote/b.zip");
        let context = egui::Context::default();
        assert_eq!(check.poll(other, Some(&context)), Answer::Pending);
        settle(&mut check, other);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // Recheck asks again.
        check.forget();
        assert_eq!(check.poll(other, Some(&context)), Answer::Pending);
        settle(&mut check, other);
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    /// One press is enough: while Play's own check is out, the card keeps
    /// its answer (so its button stays on and focused), pressing again
    /// asks nothing more, and the new answer is the one Play starts on.
    #[test]
    fn a_play_press_on_an_aged_answer_keeps_the_card_and_asks_once() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        let prober: Prober = Arc::new(move |_: &Path| {
            if seen.fetch_add(1, Ordering::SeqCst) > 0 {
                let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
            result(Availability::Available)
        });
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        assert!(matches!(settle(&mut check, path), Answer::Known(_)));
        let context = egui::Context::default();
        // Pressed well after that answer.
        let pressed = Instant::now() + FRESH_FOR_PLAY + Duration::from_secs(1);
        assert_eq!(
            check.fresh_for_play(path, pressed, &context),
            Answer::Pending
        );
        // Pressed again and again while it waits; the card is drawn too.
        for _ in 0..20 {
            assert_eq!(
                check.fresh_for_play(path, pressed, &context),
                Answer::Pending
            );
            assert!(
                matches!(check.poll(path, Some(&context)), Answer::Known(r) if r.availability.playable()),
                "the card lost its answer while Play was checking"
            );
        }
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < until, "the press did not ask");
            std::thread::sleep(Duration::from_millis(5));
        }
        release.send(()).unwrap();
        // The new answer is taken (its time is past the press's allowance
        // only in this test's shifted clock, so it is read through poll).
        let until = Instant::now() + Duration::from_secs(10);
        while check.in_flight.is_some() {
            assert!(Instant::now() < until, "no answer");
            check.drain();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            count.load(Ordering::SeqCst),
            2,
            "pressing again asked again"
        );
    }

    #[test]
    fn play_takes_an_answer_from_the_press_not_an_old_one() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        let context = egui::Context::default();
        settle(&mut check, path);
        // Pressed just now: the answer from the look is fresh enough.
        assert!(matches!(
            check.fresh_for_play(path, Instant::now(), &context),
            Answer::Known(_)
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Pressed long after the look: asked again; Play waits for it.
        let later = Instant::now() + FRESH_FOR_PLAY + Duration::from_secs(1);
        assert_eq!(check.fresh_for_play(path, later, &context), Answer::Pending);
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn rapid_selection_keeps_one_probe_out_and_asks_for_the_latest_game_next() {
        let started = Arc::new(AtomicUsize::new(0));
        let (release, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let seen = Arc::clone(&started);
        let prober: Prober = Arc::new(move |path: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            // The first probe hangs, as on a mount that stopped answering,
            // until the test lets it go.
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
            ProbeResult {
                detail: path.display().to_string(),
                ..result(Availability::Available)
            }
        });
        let mut check = SourceCheck::with_prober(prober);
        let context = egui::Context::default();
        let paths: Vec<PathBuf> = (0..100)
            .map(|n| PathBuf::from(format!("/remote/{n}.zip")))
            .collect();
        // Arrowing through 100 games, a frame each, while the first hangs.
        for path in &paths {
            assert_eq!(check.poll(path, Some(&context)), Answer::Pending);
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(started.load(Ordering::SeqCst), 1);
        for _ in 0..100 {
            release.send(()).unwrap();
        }
        // The game the person stopped on is the one asked next; no other.
        let last = paths.last().unwrap();
        let Answer::Known(answer) = settle(&mut check, last) else {
            panic!("no answer for the last game");
        };
        assert_eq!(answer.detail, last.display().to_string());
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }

    /// A game on healthy storage is not kept waiting behind a check of
    /// another mount that has hung (it used to queue for the hung check's
    /// whole deadline).
    #[test]
    fn a_game_on_another_mount_is_asked_while_a_hung_check_is_still_out() {
        let (release, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let prober: Prober = Arc::new(move |path: &Path| {
            if path.starts_with("/hung") {
                let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(20));
            }
            ProbeResult {
                detail: path.display().to_string(),
                ..result(Availability::Available)
            }
        });
        let mut check = SourceCheck::with_prober(prober)
            .with_mounts(|path| Some(u64::from(path.starts_with("/hung"))));
        let context = egui::Context::default();
        assert_eq!(
            check.poll(Path::new("/hung/a.zip"), Some(&context)),
            Answer::Pending
        );
        // The hung check is still out; the healthy mount answers at once.
        let healthy = Path::new("/healthy/b.zip");
        let asked = Instant::now();
        let Answer::Known(answer) = settle(&mut check, healthy) else {
            panic!("the healthy game waited for the hung check");
        };
        assert!(asked.elapsed() < Duration::from_secs(5));
        assert_eq!(answer.detail, healthy.display().to_string());
        release.send(()).unwrap();
    }

    #[test]
    fn a_probe_that_fails_answers_and_frees_the_slot() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let prober: Prober = Arc::new(move |_: &Path| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("synthetic probe failure");
            }
            result(Availability::Available)
        });
        let mut check = SourceCheck::with_prober(prober);
        let Answer::Known(failed) = settle(&mut check, Path::new("/remote/a.zip")) else {
            panic!("no answer");
        };
        assert!(!failed.availability.playable());
        check.forget();
        let Answer::Known(again) = settle(&mut check, Path::new("/remote/a.zip")) else {
            panic!("no answer");
        };
        assert!(again.availability.playable());
    }

    #[test]
    fn the_probe_reader_is_dispatched_before_any_writer_startup() {
        let source = include_str!("../mod.rs");
        let run = &source[source.find("pub fn run()").unwrap()..];
        let at = |needle: &str| {
            run.find(needle)
                .unwrap_or_else(|| panic!("{needle} not in run()"))
        };
        let dispatch = at("source_availability::dispatch_if_probe_child()");
        assert!(at("libretro_probe::dispatch_if_probe_child()") < dispatch);
        for later in [
            "register_reader_at_startup()",
            "writer_gate::register_at_startup()",
            "init_logging()",
            "default_database_path()",
        ] {
            assert!(
                dispatch < at(later),
                "{later} comes before the probe reader"
            );
        }
        // The other helpers that read storage hold no writer registration
        // either.
        for helper in ["pdf_render::HELPER_ARGUMENT", "disc_check::HELPER_ARGUMENT"] {
            assert!(
                at(helper) < at("writer_gate::register_at_startup()"),
                "{helper} is dispatched after the writer registration"
            );
        }
        // And only there: no second, later dispatch.
        assert_eq!(run.matches("source_availability::").count(), 1);
    }

    #[test]
    fn not_checked_has_its_own_card_text() {
        let mut summary = ready();
        let mut not_checked = result(Availability::NotChecked);
        not_checked.detail = "Not checked: 3 earlier checks of this storage have not ended.".into();
        apply(&mut summary, &not_checked);
        assert_eq!(
            summary.status,
            ReadinessPresentationState::SourceUnavailable
        );
        assert_eq!(summary.headline, "Storage not checked yet");
        assert!(summary.explanation.contains("did not check"));
        assert!(!summary.explanation.contains("did not answer, or the file"));
        assert!(summary.details.contains(&not_checked.detail));
        assert!(!super::super::compact(&summary, false).play_enabled);
    }

    #[test]
    fn an_answer_carries_the_time_its_probe_finished_not_the_time_it_was_read() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        let context = egui::Context::default();
        assert_eq!(check.poll(path, Some(&context)), Answer::Pending);
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        // The GUI thread gets round to it late.
        std::thread::sleep(Duration::from_millis(300));
        let read = Instant::now();
        assert!(matches!(check.poll(path, None), Answer::Known(_)));
        let (_, finished) = check.result.as_ref().unwrap();
        assert!(
            *finished + Duration::from_millis(250) <= read,
            "stamped when read, not when the probe finished"
        );
    }

    #[test]
    fn a_queued_old_answer_never_looks_fresh_when_it_is_read() {
        let (prober, count) = counted(Availability::Available);
        let mut check = SourceCheck::with_prober(prober);
        let path = Path::new("/remote/a.zip");
        let context = egui::Context::default();
        // A worker that finished well before the window, read only now.
        let finished = Instant::now()
            .checked_sub(FRESH_FOR_PLAY + Duration::from_secs(5))
            .expect("a clock this far along");
        check.inject_finished(path, result(Availability::Available), finished);
        // Shown on the card as the last answer, but never taken for Play.
        assert!(matches!(check.poll(path, None), Answer::Known(_)));
        assert_eq!(
            check.fresh_for_play(path, Instant::now(), &context),
            Answer::Pending
        );
        let until = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1, "asked again");
        // The new answer, finished just now, is taken.
        assert!(matches!(settle(&mut check, path), Answer::Known(_)));
        assert!(matches!(
            check.fresh_for_play(path, Instant::now(), &context),
            Answer::Known(_)
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// The demo: storage that stops answering, readers the kernel will not
    /// let go, and Recheck pressed again and again.
    #[test]
    fn repeated_recheck_on_stalled_storage_stays_within_the_reader_budget_and_recovers() {
        use archivefs_core::source_availability::{MAX_PER_MOUNT, SourceProber};
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("stalled");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let pids = dir.path().join("pids");
        // The stand-in reader: says the folder is there, then hangs opening
        // the pipe until the storage "answers" (a writer opens it).
        let mut prober = SourceProber::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "echo $$ >> \"$1\"; printf 'EMUWIZ-SOURCE-PROBE folder\\n'; exec 3< \"$2\"".into(),
                "sh".into(),
                pids.clone().into(),
                pipe.clone().into(),
            ],
        )
        .with_own_ledger()
        .with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(200);
        let budget = prober.clone();
        // The kernel's parent-death signal follows the thread that started a
        // reader, and each check's worker thread ends with its check. The
        // readers are started from one thread that lives as long as the
        // test, so only the stand-in decides when they end.
        let (jobs, inbox) = mpsc::channel::<(PathBuf, Sender<ProbeResult>)>();
        let server = std::thread::spawn(move || {
            for (path, reply) in inbox {
                let _ = reply.send(prober.probe_as(&path, Storage::Remote));
            }
        });
        let jobs = std::sync::Mutex::new(jobs);
        let mut check = SourceCheck::with_prober(Arc::new(move |path: &Path| {
            let (reply, answer) = mpsc::channel();
            jobs.lock()
                .unwrap()
                .send((path.to_path_buf(), reply))
                .unwrap();
            answer.recv().unwrap()
        }));
        let alive = || {
            std::fs::read_to_string(&pids)
                .unwrap_or_default()
                .lines()
                .filter(|pid| Path::new(&format!("/proc/{pid}")).exists())
                .count()
        };
        let game = Path::new("/remote/stalled.zip");
        let presses = 4 * MAX_PER_MOUNT;
        let mut answers = Vec::new();
        for _ in 0..presses {
            check.forget();
            let Answer::Known(answer) = settle(&mut check, game) else {
                panic!("no answer");
            };
            assert!(budget.stuck() <= MAX_PER_MOUNT, "{}", budget.stuck());
            assert!(alive() <= MAX_PER_MOUNT, "{} readers alive", alive());
            println!(
                "Recheck {}: {:?} | readers counted {} | reader processes alive {} | {}",
                answers.len() + 1,
                answer.availability,
                budget.stuck(),
                alive(),
                answer.detail
            );
            answers.push(answer);
        }
        let started = std::fs::read_to_string(&pids).unwrap().lines().count();
        assert_eq!(started, MAX_PER_MOUNT, "readers started");
        assert_eq!(budget.stuck(), MAX_PER_MOUNT);
        assert!(
            answers[..MAX_PER_MOUNT]
                .iter()
                .all(|a| a.availability == Availability::TimedOut && !a.reader_ended)
        );
        let limited = &answers[MAX_PER_MOUNT..];
        assert!(
            limited
                .iter()
                .all(|a| a.availability == Availability::NotChecked)
        );
        // The limit's message on the card: its own, and it says what to do.
        let mut card = ready();
        apply(&mut card, &limited[0]);
        assert_eq!(card.headline, "Storage not checked yet");
        assert!(
            card.explanation
                .contains("Recheck readiness in a little while")
        );
        assert_eq!(card.primary_action, Some(ReadinessAction::RecheckReadiness));
        assert!(card.details.iter().any(|d| d.contains("have not ended")));
        println!(
            "Card at the limit: {} | {}",
            card.headline, card.explanation
        );

        // The storage answers again: the held readers end and are reaped,
        // and only then is their room given back.
        let writer = std::fs::OpenOptions::new().write(true).open(&pipe).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while budget.stuck() > 0 {
            assert!(Instant::now() < until, "readers still counted");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(alive(), 0);
        println!(
            "Storage answers: readers counted {}, alive {}",
            budget.stuck(),
            alive()
        );
        check.forget();
        let Answer::Known(answer) = settle(&mut check, game) else {
            panic!("no answer");
        };
        assert_eq!(answer.availability, Availability::Available, "{answer:?}");
        assert!(answer.reader_ended);
        assert_eq!(budget.stuck(), 0);
        println!(
            "Recheck after recovery: {:?} | readers counted {} | {}",
            answer.availability,
            budget.stuck(),
            answer.detail
        );
        drop(check);
        server.join().unwrap();
        drop(writer);
    }

    #[test]
    fn the_card_says_not_available_with_a_retry_and_never_offers_play() {
        for (availability, word, headline) in [
            (
                Availability::AgedOut,
                "still lists the file",
                "Not available right now",
            ),
            (
                Availability::Unavailable,
                "did not answer",
                "Check timed out, retrying",
            ),
            (
                Availability::TimedOut,
                "does not mean the file is missing",
                "Check timed out, retrying",
            ),
        ] {
            let mut summary = ready();
            summary.warnings.push("old".into());
            apply(&mut summary, &result(availability));
            assert_eq!(
                summary.status,
                ReadinessPresentationState::SourceUnavailable
            );
            assert_eq!(summary.headline, headline);
            assert!(
                summary.explanation.contains(word),
                "{}",
                summary.explanation
            );
            assert_eq!(
                summary.primary_action,
                Some(ReadinessAction::RecheckReadiness)
            );
            assert_eq!(summary.source, SourceSummary::Unavailable);
            assert!(summary.warnings.is_empty());
            assert!(!super::super::compact(&summary, false).play_enabled);
        }
        // Still reading as Checking is replaced too.
        let mut checking = super::super::not_started_summary();
        apply(&mut checking, &result(Availability::AgedOut));
        assert_eq!(checking.headline, "Not available right now");
        // A more specific refusal keeps its own wording.
        let mut emulator = ready();
        emulator.status = ReadinessPresentationState::NeedsEmulator;
        emulator.primary_action = Some(ReadinessAction::SetUpEmulator);
        let before = emulator.clone();
        apply(&mut emulator, &result(Availability::AgedOut));
        assert_eq!(emulator, before);
    }

    #[test]
    fn available_keeps_play_slow_says_so_and_pending_holds_play_back() {
        let mut summary = ready();
        apply(&mut summary, &result(Availability::Available));
        assert_eq!(summary, ready());
        apply(&mut summary, &result(Availability::Slow));
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        assert!(summary.warnings[0].contains("slowly"));

        let mut pending = ready();
        apply_pending(&mut pending);
        assert_eq!(pending.status, ReadinessPresentationState::Checking);
        assert_eq!(pending.primary_action, None);
        assert!(!super::super::compact(&pending, false).play_enabled);
        let mut refused = ready();
        refused.status = ReadinessPresentationState::NeedsFirmware;
        refused.primary_action = Some(ReadinessAction::CheckFirmware);
        let before = refused.clone();
        apply_pending(&mut refused);
        assert_eq!(refused, before);
    }
}

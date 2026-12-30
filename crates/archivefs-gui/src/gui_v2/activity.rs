//! Shared, honest activity vocabulary. Progress is evidence, not animation.
use super::routes::Route;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub(super) use archivefs_core::job_progress::JobProgress;

/// What a worker reports when it noticed the cancel flag and stopped. It is the
/// only way a job becomes "Stopped": a worker that finished its work reports
/// success even if the person pressed Cancel a moment too late.
pub(super) const CANCELLED: &str = "The operation was cancelled.";

/// How soon a running job can honour Cancel. Cooperative only: a worker is
/// never killed part-way through a database or filesystem change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CancelPolicy {
    /// Stops between units of work; nothing is half done.
    SafeNow,
    /// The current atomic step finishes first, then it stops at a safe point.
    AfterCurrentStep,
    /// Stops soon and can be carried on later; what is done is kept.
    Pause,
    /// Must run to the end to stay consistent.
    NotCancellable,
}

impl CancelPolicy {
    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::SafeNow => "Stops right away; nothing is left half done.",
            Self::AfterCurrentStep => "Stops after the current step finishes, at a safe point.",
            Self::Pause => "Pausing is safe: finished results are kept, and Resume carries on.",
            Self::NotCancellable => "This has to finish to keep your files consistent.",
        }
    }

    /// What the button that stops it says.
    pub(super) fn button(self) -> &'static str {
        if self == Self::Pause {
            "Pause"
        } else {
            "Cancel"
        }
    }
}

/// How a worker's run ended, as the worker itself reports it.
pub(super) enum Settled {
    Done,
    Failed(String),
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Queued,
    Running,
    Complete,
    Failed,
    Cancelled,
    Superseded,
}

impl Phase {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Queued => "Waiting to start",
            Self::Running => "In progress",
            Self::Complete => "Finished",
            Self::Failed => "Needs attention",
            Self::Cancelled => "Stopped",
            Self::Superseded => "Superseded",
        }
    }
}

pub(super) struct Job {
    pub title: String,
    pub phase: Phase,
    pub progress: Option<JobProgress>,
    pub item: Option<String>,
    pub cancel_policy: CancelPolicy,
    pub summary: String,
    pub technical: String,
    pub result: Route,
    pub cancel: Option<Arc<AtomicBool>>,
    pub started: Option<Instant>,
    pub finished: Option<Instant>,
    /// Whether the job reads or changes the library, so automatic
    /// identification waits for it. Only display work (pictures, setup and
    /// readiness checks) is marked otherwise.
    pub library_work: bool,
    /// Library work only for so long after it started (see
    /// [`Activity::library_work_at_most`]).
    pub library_work_for: Option<Duration>,
}

impl Job {
    pub fn active(&self) -> bool {
        matches!(self.phase, Phase::Queued | Phase::Running)
    }
    pub fn elapsed(&self) -> Duration {
        self.started.map_or(Duration::ZERO, |start| {
            self.finished
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(start)
        })
    }
    pub fn fraction(&self) -> Option<f32> {
        self.progress.as_ref().and_then(JobProgress::fraction)
    }
    /// A defensible estimate of the time left; see `job_progress::eta`.
    pub fn eta(&self) -> Option<Duration> {
        if self.phase != Phase::Running {
            return None;
        }
        self.progress
            .as_ref()
            .and_then(|progress| archivefs_core::job_progress::eta(self.elapsed(), progress))
    }
    /// Cancel was asked for and the worker has not yet acknowledged it by
    /// finishing. Never "Stopped" until the worker has actually stopped.
    pub fn cancelling(&self) -> bool {
        self.active()
            && self
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
    pub fn can_cancel(&self) -> bool {
        self.active()
            && !self.cancelling()
            && self.cancel.is_some()
            && self.cancel_policy != CancelPolicy::NotCancellable
    }
    /// The status in words: "Cancelling…" while a stop is pending.
    pub fn status_label(&self) -> &'static str {
        if self.cancelling() && self.cancel_policy == CancelPolicy::Pause {
            "Pausing…"
        } else if self.cancelling() {
            "Cancelling…"
        } else {
            self.phase.label()
        }
    }
    pub fn request_cancel(&self) {
        if self.active()
            && self.cancel_policy != CancelPolicy::NotCancellable
            && let Some(cancel) = &self.cancel
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The jobs Activity lists, newest first. With `attention_only`, just the ones
/// that need attention; nothing is removed from the history either way.
pub(super) fn visible_jobs(activity: &Activity, attention_only: bool) -> Vec<(&u64, &Job)> {
    activity
        .jobs
        .iter()
        .rev()
        .filter(|(_, job)| !attention_only || job.phase == Phase::Failed)
        .collect()
}

/// Session picture totals behind the one grouped artwork Activity entry.
#[derive(Default)]
pub(super) struct ArtworkTotals {
    pub entry: Option<u64>,
    pub completed: u64,
    pub cancelled: u64,
    pub failures: u64,
}

impl ArtworkTotals {
    pub fn add(&mut self, completed: u64, cancelled: u64, failures: u64) {
        self.completed += completed;
        self.cancelled += cancelled;
        self.failures += failures;
    }
    pub fn summary(&self) -> String {
        // `completed` counts every finished request, including failed and
        // cancelled ones, so it is never called "loaded".
        let mut text = format!("{} picture requests finished this session.", self.completed);
        if self.failures > 0 {
            text.push_str(&format!(
                " {} could not load; games remain available. Open a game to retry its picture.",
                self.failures
            ));
        }
        if self.cancelled > 0 {
            text.push_str(&format!(
                " {} off-screen requests were cancelled.",
                self.cancelled
            ));
        }
        text
    }
    pub fn technical(&self) -> String {
        if self.failures > 0 {
            "Per-picture errors and timings are in the game's Advanced details.".into()
        } else {
            String::new()
        }
    }
}

#[derive(Default)]
pub(super) struct Activity {
    pub jobs: BTreeMap<u64, Job>,
    next: u64,
}

impl Activity {
    pub fn queue(&mut self, title: &str, result: Route, cancellable: bool) -> u64 {
        // The weakest honest claim for a job that never said how it stops.
        self.queue_with(
            title,
            result,
            if cancellable {
                CancelPolicy::AfterCurrentStep
            } else {
                CancelPolicy::NotCancellable
            },
        )
    }
    pub fn queue_with(&mut self, title: &str, result: Route, policy: CancelPolicy) -> u64 {
        let cancellable = policy != CancelPolicy::NotCancellable;
        self.next += 1;
        // A session history is bounded; never evict running operations.
        if self.jobs.len() >= 100
            && let Some(id) = self
                .jobs
                .iter()
                .find(|(_, job)| !job.active())
                .map(|(id, _)| *id)
        {
            self.jobs.remove(&id);
        }
        self.jobs.insert(
            self.next,
            Job {
                title: title.into(),
                phase: Phase::Queued,
                progress: None,
                item: None,
                cancel_policy: policy,
                summary: "Waiting to start.".into(),
                technical: String::new(),
                result,
                cancel: cancellable.then(|| Arc::new(AtomicBool::new(false))),
                started: None,
                finished: None,
                library_work: true,
                library_work_for: None,
            },
        );
        self.next
    }
    pub fn start(&mut self, id: u64) {
        if let Some(job) = self.jobs.get_mut(&id) {
            if job.phase != Phase::Queued {
                return;
            }
            job.phase = Phase::Running;
            job.started = Some(Instant::now());
            job.summary = "Working. You can keep browsing.".into();
        }
    }
    pub fn finish(&mut self, id: u64, summary: String, error: Option<String>) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.active()
        {
            let stopped = error.as_deref() == Some(CANCELLED);
            job.phase = if stopped {
                Phase::Cancelled
            } else if error.is_some() {
                Phase::Failed
            } else if job
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                Phase::Cancelled
            } else {
                Phase::Complete
            };
            job.summary = summary;
            job.technical = if stopped {
                String::new()
            } else {
                error.unwrap_or_default()
            };
            job.finished = Some(Instant::now());
            if job.phase == Phase::Complete {
                self.clear_retried(id);
            }
        }
    }

    /// A job that finished well settles the earlier failed tries of the same
    /// task (same title, same result page): they were retried and worked, so
    /// they no longer "need attention". Their record stays in Activity as
    /// "Superseded"; nothing is deleted.
    fn clear_retried(&mut self, done: u64) {
        let Some(job) = self.jobs.get(&done) else {
            return;
        };
        let (title, result) = (job.title.clone(), job.result.clone());
        for (id, earlier) in self.jobs.iter_mut() {
            if *id < done
                && earlier.phase == Phase::Failed
                && earlier.title == title
                && earlier.result == result
            {
                earlier.phase = Phase::Superseded;
                earlier.summary = "Tried again later and it finished.".into();
            }
        }
    }

    /// Applies a progress report. Ignored unless the job is running, so a late
    /// message can never revive a finished job, and ignored when it would move
    /// work backwards inside the same phase.
    pub fn update_progress(&mut self, id: u64, next: JobProgress) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.phase == Phase::Running
        {
            let updated = match &job.progress {
                Some(current) => current.advanced_by(&next),
                None => Some(next),
            };
            if updated.is_some() {
                job.progress = updated;
            }
        }
    }

    /// Ends a job by what its worker reported. A worker that finished is
    /// "Finished" even if Cancel was pressed too late to matter; only a worker
    /// that stopped early is "Stopped". Already finished jobs never change.
    pub fn settle(&mut self, id: u64, summary: String, how: Settled) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.active()
        {
            job.phase = match &how {
                Settled::Done => Phase::Complete,
                Settled::Failed(_) => Phase::Failed,
                Settled::Stopped => Phase::Cancelled,
            };
            job.summary = summary;
            job.technical = match how {
                Settled::Failed(technical) => technical,
                _ => String::new(),
            };
            job.finished = Some(Instant::now());
            if job.phase == Phase::Complete {
                self.clear_retried(id);
            }
        }
    }

    /// Re-opens a finished grouped entry (only the session's artwork entry)
    /// for a new batch. Refuses a job that is missing or still active.
    pub fn reopen(&mut self, id: u64, title: &str) -> bool {
        let Some(job) = self.jobs.get_mut(&id) else {
            return false;
        };
        if job.active() {
            return false;
        }
        job.title = title.into();
        job.phase = Phase::Running;
        job.started = Some(Instant::now());
        job.finished = None;
        if let Some(cancel) = &job.cancel {
            cancel.store(false, Ordering::Relaxed);
        }
        true
    }

    /// Finishes a job whose failures are minor (missing pictures): it reads
    /// "Finished", never "Needs attention", but the technical note is kept.
    /// Drops a finished job that had nothing to say (the quiet look at folder
    /// names when nothing needed a system).
    pub fn forget_quiet(&mut self, id: u64) {
        if self.jobs.get(&id).is_some_and(|job| !job.active()) {
            self.jobs.remove(&id);
        }
    }

    pub fn finish_minor(&mut self, id: u64, title: &str, summary: String, technical: String) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.active()
        {
            job.title = title.into();
            job.phase = Phase::Complete;
            job.summary = summary;
            job.technical = technical;
            job.progress = None;
            job.finished = Some(Instant::now());
            self.clear_retried(id);
        }
    }

    pub fn failed(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| job.phase == Phase::Failed)
            .count()
    }

    /// A failed job whose work was later finished another way (an Undo that
    /// paused, then completed from Rename Games). It stops counting as needing
    /// attention and says what happened; the record stays in Activity.
    pub fn resolve_failed(&mut self, id: u64, summary: String) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.phase == Phase::Failed
        {
            job.phase = Phase::Superseded;
            job.summary = summary;
            job.technical.clear();
            job.finished = Some(Instant::now());
        }
    }

    pub fn supersede(&mut self, id: u64, summary: String) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.active()
        {
            job.phase = Phase::Superseded;
            job.summary = summary;
            job.finished = Some(Instant::now());
        }
    }

    pub fn queued(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| job.phase == Phase::Queued)
            .count()
    }

    pub fn running(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| job.phase == Phase::Running)
            .count()
    }

    #[cfg(test)]
    pub fn active(&self) -> usize {
        self.queued() + self.running()
    }

    /// When the window should look at the jobs again: soon while one has just
    /// started or is being stopped, calmly once it is long background work.
    /// A worker that starts or finishes a job wakes the window itself.
    pub fn look_again_after(&self) -> Option<Duration> {
        const SOON: Duration = Duration::from_millis(100);
        const SHORT_JOB: Duration = Duration::from_secs(3);
        let mut wait = None;
        for job in self.jobs.values().filter(|job| job.active()) {
            if job.cancelling() || (job.phase == Phase::Running && job.elapsed() < SHORT_JOB) {
                return Some(SOON);
            }
            wait = Some(super::busy_symbol::STEP);
        }
        wait
    }

    /// Marks `id` as display work that automatic identification need not
    /// wait for: it neither reads nor changes the library.
    pub fn not_library_work(&mut self, id: u64) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.library_work = false;
        }
    }

    /// Whether any queued or running job reads or changes the library.
    pub fn library_work_active(&self) -> bool {
        self.jobs.values().any(|job| {
            job.active()
                && job.library_work
                && job
                    .library_work_for
                    .is_none_or(|limit| job.elapsed() < limit)
        })
    }

    /// Other library work waits for `id` no longer than `limit` after it
    /// started: for work that is better done first, but that must not hold
    /// everything else up when a drive never answers it.
    pub fn library_work_at_most(&mut self, id: u64, limit: Duration) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.library_work_for = Some(limit);
        }
    }
}

#[cfg(test)]
mod grouped_artwork_tests {
    use super::*;

    #[test]
    fn minor_picture_failures_finish_one_grouped_entry_without_needing_attention() {
        let mut activity = Activity::default();
        let mut totals = ArtworkTotals::default();
        let id = activity.queue("Loading artwork", Route::BrowsePlay, true);
        activity.start(id);
        totals.add(10, 1, 2);
        activity.finish_minor(id, "Artwork", totals.summary(), totals.technical());
        // A second batch re-opens the same entry instead of adding a row.
        assert!(activity.reopen(id, "Loading artwork"));
        assert!(
            !activity.reopen(id, "Loading artwork"),
            "active entry is not reopened"
        );
        assert_eq!(activity.running(), 1);
        totals.add(5, 0, 1);
        activity.finish_minor(id, "Artwork", totals.summary(), totals.technical());
        let job = &activity.jobs[&id];
        assert_eq!(activity.jobs.len(), 1);
        assert_eq!(job.phase, Phase::Complete);
        assert_eq!(
            activity.failed(),
            0,
            "missing pictures never raise global attention"
        );
        assert_eq!(activity.active(), 0, "finished artwork is not pending work");
        assert!(
            job.summary.contains("15 picture requests finished"),
            "{}",
            job.summary
        );
        assert!(job.summary.contains("3 could not load"), "{}", job.summary);
        assert!(job.summary.contains("retry"), "{}", job.summary);
        assert!(!job.technical.is_empty(), "failure detail is kept");
    }
}

#[cfg(test)]
mod look_again_tests {
    use super::*;

    #[test]
    fn work_that_never_ends_holds_other_library_work_up_only_for_its_limit() {
        let mut activity = Activity::default();
        let id = activity.queue("Preparing artwork", Route::BrowsePlay, false);
        activity.library_work_at_most(id, Duration::from_secs(300));
        activity.start(id);
        assert!(activity.library_work_active());
        activity.jobs.get_mut(&id).unwrap().started =
            Instant::now().checked_sub(Duration::from_secs(301));
        assert!(!activity.library_work_active());
        assert!(activity.jobs[&id].active(), "it goes on, and still shows");
    }

    #[test]
    fn a_job_is_followed_closely_at_first_and_calmly_once_it_is_long() {
        let mut activity = Activity::default();
        assert_eq!(activity.look_again_after(), None);
        let id = activity.queue("Identifying games", Route::BrowsePlay, true);
        activity.start(id);
        let soon = activity.look_again_after().unwrap();
        assert!(soon <= Duration::from_millis(100));
        activity.jobs.get_mut(&id).unwrap().started =
            Instant::now().checked_sub(Duration::from_secs(10));
        let calm = activity.look_again_after().unwrap();
        assert!(calm >= Duration::from_millis(250));
        activity.jobs[&id].request_cancel();
        assert_eq!(activity.look_again_after(), Some(soon), "while stopping");
        activity.finish(id, "Done.".into(), None);
        assert_eq!(activity.look_again_after(), None);
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    fn run(activity: &mut Activity, title: &str, route: Route, error: Option<&str>) -> u64 {
        let id = activity.queue_with(title, route, CancelPolicy::NotCancellable);
        activity.start(id);
        match error {
            Some(error) => activity.settle(id, "No.".into(), Settled::Failed(error.into())),
            None => activity.settle(id, "Done.".into(), Settled::Done),
        }
        id
    }

    #[test]
    fn a_retry_that_works_clears_the_failed_try_from_needs_attention() {
        let mut activity = Activity::default();
        let failed = run(
            &mut activity,
            "Reading folder systems",
            Route::FolderSystems,
            Some("boom"),
        );
        assert_eq!(activity.failed(), 1);
        run(
            &mut activity,
            "Reading folder systems",
            Route::FolderSystems,
            None,
        );
        assert_eq!(
            activity.failed(),
            0,
            "the retried failure no longer needs attention"
        );
        assert_eq!(activity.jobs[&failed].phase, Phase::Superseded);
        assert_eq!(
            activity.jobs[&failed].technical, "boom",
            "its record is kept"
        );
    }

    #[test]
    fn a_different_task_or_a_failed_retry_leaves_attention_alone() {
        let mut activity = Activity::default();
        run(
            &mut activity,
            "Reading folder systems",
            Route::FolderSystems,
            Some("a"),
        );
        run(&mut activity, "Loading artwork", Route::BrowsePlay, None);
        assert_eq!(activity.failed(), 1);
        run(
            &mut activity,
            "Reading folder systems",
            Route::FolderSystems,
            Some("b"),
        );
        assert_eq!(activity.failed(), 2);
    }
}

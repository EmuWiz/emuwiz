//! App-level scheduled emulator maintenance. Runs while EmuWiz is open,
//! whichever page is showing: a bounded low-priority worker honours the
//! saved schedule, the automatic-install preference, per-emulator opt-outs
//! and pins (all inside `archivefs_core::emulator_maintenance`). Results go
//! to the one shared report that pages display.

use archivefs_core::emulator_maintenance as maint;
use eframe::egui;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often the schedule itself is looked at (a cheap file read).
const LOOK_EVERY: Duration = Duration::from_secs(300);
/// Nothing runs for this long after launch, so start-up stays quick.
const STARTUP_GRACE: Duration = Duration::from_secs(90);

type Job = fn(u64) -> Option<std::sync::Arc<maint::ScheduledReport>>;

fn saved_schedule_is_due(now: u64) -> bool {
    maint::MaintenancePrefs::default_path()
        .map(|p| maint::MaintenancePrefs::load(&p).check_due(now))
        .unwrap_or(false)
}

pub(crate) struct EmulatorScheduler {
    /// What a due pass runs (replaceable in tests).
    job: Job,
    /// Whether the saved schedule says a pass is due (replaceable in tests).
    due: fn(u64) -> bool,
    /// Settles unfinished package updates once per session, whether or not
    /// automatic checks are on, so Undo never depends on them.
    settle: fn(),
    settled: bool,
    started: Instant,
    last_look: Option<Instant>,
    worker: Option<mpsc::Receiver<Option<std::sync::Arc<maint::ScheduledReport>>>>,
}

impl Default for EmulatorScheduler {
    fn default() -> Self {
        Self {
            job: maint::run_scheduled_maintenance,
            due: saved_schedule_is_due,
            settle: maint::settle_unfinished_updates,
            settled: false,
            started: Instant::now(),
            last_look: None,
            worker: None,
        }
    }
}

impl EmulatorScheduler {
    /// A scheduler past its start-up grace whose schedule is always due and
    /// whose pass is `job`.
    #[cfg(test)]
    pub(crate) fn for_test(job: Job) -> Self {
        Self {
            job,
            due: |_| true,
            settle: || {},
            settled: false,
            started: Instant::now() - STARTUP_GRACE - Duration::from_secs(1),
            last_look: None,
            worker: None,
        }
    }

    /// True while a pass is running on its worker.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    /// Not during start-up, not while a game or library work is running, and
    /// not more often than every few minutes.
    fn may_look(&self, hold_off: bool) -> bool {
        !hold_off
            && self.started.elapsed() >= STARTUP_GRACE
            && !self.last_look.is_some_and(|t| t.elapsed() < LOOK_EVERY)
    }

    /// Called every frame. `hold_off` is true while a game is launching or
    /// playing, or other library work is running: the check waits.
    /// Returns a one-line summary when a pass that did something finishes.
    pub(crate) fn tick(&mut self, ctx: &egui::Context, hold_off: bool) -> Option<String> {
        // An idle window still wakes up to look at the schedule again.
        ctx.request_repaint_after(LOOK_EVERY);
        // A running pass looks at this again before each of its items.
        maint::set_game_running(hold_off);
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Ok(done) => {
                    self.worker = None;
                    return done.map(|r| {
                        format!(
                            "Emulator maintenance: {} update(s) available, {} installed automatically{}.",
                            r.plan.len(),
                            r.installed.len(),
                            if r.failed.is_empty() { String::new() } else { format!(", {} failed", r.failed.len()) }
                        )
                    });
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.worker = None,
            }
            return None;
        }
        if !self.may_look(hold_off) {
            return None;
        }
        self.last_look = Some(Instant::now());
        if !self.settled {
            self.settled = true;
            let settle = self.settle;
            let _ = std::thread::Builder::new()
                .name("emulator-settle".into())
                .spawn(settle);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if (self.due)(now) {
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            let job = self.job;
            let _ = std::thread::Builder::new()
                .name("emulator-maintenance".into())
                .spawn(move || {
                    let _ = tx.send(job(now));
                    repaint.request_repaint();
                });
            self.worker = Some(rx);
        }
        ctx.request_repaint_after(LOOK_EVERY);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_start_up_games_and_library_work() {
        let mut s = EmulatorScheduler::default();
        assert!(!s.may_look(false), "not during the start-up grace");
        s.started = Instant::now() - STARTUP_GRACE - Duration::from_secs(1);
        assert!(!s.may_look(true), "not while a game or library work runs");
        assert!(s.may_look(false));
        s.last_look = Some(Instant::now());
        assert!(!s.may_look(false), "not again straight away");
    }

    static SETTLED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Undo must not depend on automatic checks: with the schedule saying
    /// "nothing due", unfinished package updates are still settled, once.
    #[test]
    fn unfinished_updates_are_settled_once_even_when_no_check_is_due() {
        use std::sync::atomic::Ordering;
        let context = egui::Context::default();
        let mut s = EmulatorScheduler::for_test(|_| None);
        s.due = |_| false;
        s.settle = || {
            SETTLED.fetch_add(1, Ordering::SeqCst);
        };
        s.tick(&context, false);
        s.last_look = None;
        s.tick(&context, false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while SETTLED.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(SETTLED.load(Ordering::SeqCst), 1, "settled exactly once");
        assert!(!s.is_running(), "no maintenance pass was started");
    }
}

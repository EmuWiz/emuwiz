//! Carries an unfinished ScummVM search on by itself.
//!
//! A scan's ScummVM search can be cut short: the person pauses or stops the
//! scan, a game starts, or EmuWiz is closed or fails part-way. The scan
//! records which game folders were still being searched (a small file beside
//! the library). This watches for that record and, when no game is running
//! and nothing else holds the library, scans those folders again without
//! being asked. Folders already searched are not searched twice: their
//! answers were saved as each one finished.
//!
//! It also yields: when a game starts while a scan is running, the scan is
//! paused at its next checkpoint, and carried on when the game has ended.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// How often the record is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// After a try, how long before the next one (a refused start says why once,
/// not every half minute).
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(600);
/// A scan asked to pause reports where it stopped a moment after it ends:
/// how long that report is waited for before the pause is given up.
const PAUSE_REPORT_WAIT: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(super) struct ScummVmContinue {
    looked: Option<Instant>,
    look: Option<Receiver<Vec<PathBuf>>>,
    tried: Option<Instant>,
    /// This paused the running scan because a game started.
    yielded_to_game: bool,
    /// When the scan this paused was first seen ended with no game running.
    yield_ended: Option<Instant>,
}

/// What to do now, decided from plain facts so it can be tested.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Nothing,
    /// A game started while a scan runs: pause the scan.
    PauseForGame,
    /// The game that paused the scan has ended: carry the paused scan on.
    ResumeAfterGame,
    /// Look for the record of unfinished searches.
    Look,
}

pub(super) struct Facts {
    pub gaming: bool,
    pub scan_running: bool,
    pub scan_paused: bool,
    pub library_busy: bool,
}

impl ScummVmContinue {
    pub(super) fn step(&mut self, now: Instant, facts: &Facts) -> Step {
        if facts.gaming {
            if facts.scan_running && !self.yielded_to_game {
                self.yielded_to_game = true;
                return Step::PauseForGame;
            }
            return Step::Nothing;
        }
        if facts.scan_running || facts.library_busy {
            return Step::Nothing;
        }
        if self.yielded_to_game {
            if facts.scan_paused {
                self.yielded_to_game = false;
                self.yield_ended = None;
                return Step::ResumeAfterGame;
            }
            // The scan has ended but has not yet said where it stopped.
            let since = *self.yield_ended.get_or_insert(now);
            if now.duration_since(since) < PAUSE_REPORT_WAIT {
                return Step::Nothing;
            }
            // It ended some other way (finished, or was cancelled): nothing
            // to carry on here. An unfinished search is still found below.
            self.yielded_to_game = false;
            self.yield_ended = None;
        }
        let recently = |at: Option<Instant>, wait: Duration| {
            at.is_some_and(|at| now.duration_since(at) < wait)
        };
        if self.look.is_some()
            || recently(self.looked, LOOK_EVERY)
            || recently(self.tried, TRY_AGAIN_AFTER)
        {
            return Step::Nothing;
        }
        self.looked = Some(now);
        Step::Look
    }
}

impl super::App {
    pub(super) fn poll_scummvm_continue(&mut self) {
        if cfg!(test) {
            return;
        }
        let now = Instant::now();
        // The answer of an earlier look: start the scan of those folders.
        if let Some(receiver) = &self.scummvm_continue.look {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.scummvm_continue.look = None,
                Ok(sources) => {
                    self.scummvm_continue.look = None;
                    if !sources.is_empty()
                        && self.auto_identify.gaming.is_none()
                        && self.load_job.is_none()
                        && self.scan_job.is_none()
                        && !self.catalogue_being_changed()
                    {
                        self.scummvm_continue.tried = Some(now);
                        self.load_from(true, Some(archivefs_core::ScanStoppedAt::Sources(sources)));
                    }
                    return;
                }
            }
        }
        let facts = Facts {
            gaming: self.auto_identify.gaming.is_some(),
            scan_running: self.scan_job.is_some(),
            scan_paused: self.scan_pause.paused().is_some(),
            library_busy: self.load_job.is_some() || self.catalogue_being_changed(),
        };
        match self.scummvm_continue.step(now, &facts) {
            Step::Nothing => {}
            Step::PauseForGame => self.pause_scan(),
            Step::ResumeAfterGame => self.resume_scan(),
            Step::Look => {
                let (sender, receiver) = mpsc::channel();
                self.scummvm_continue.look = Some(receiver);
                super::backend::spawn_worker(move || {
                    let sources = archivefs_core::default_database_path()
                        .map(|path| archivefs_core::unfinished_scummvm_searches(&path))
                        .unwrap_or_default();
                    let _ = sender.send(sources);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(gaming: bool, scan_running: bool, scan_paused: bool) -> Facts {
        Facts {
            gaming,
            scan_running,
            scan_paused,
            library_busy: false,
        }
    }

    #[test]
    fn a_scan_yields_to_a_game_once_and_carries_on_when_the_game_ends() {
        let mut state = ScummVmContinue::default();
        let now = Instant::now();
        assert_eq!(
            state.step(now, &facts(true, true, false)),
            Step::PauseForGame
        );
        // Asked once; while the game runs nothing more is done or read.
        assert_eq!(state.step(now, &facts(true, true, false)), Step::Nothing);
        assert_eq!(state.step(now, &facts(true, false, true)), Step::Nothing);
        // The game ended: the paused scan is carried on without being asked.
        assert_eq!(
            state.step(now, &facts(false, false, true)),
            Step::ResumeAfterGame
        );
        assert_eq!(state.step(now, &facts(false, true, false)), Step::Nothing);
    }

    #[test]
    fn a_scan_that_ends_a_moment_before_it_says_where_it_stopped_is_still_carried_on() {
        let mut state = ScummVmContinue::default();
        let now = Instant::now();
        assert_eq!(
            state.step(now, &facts(true, true, false)),
            Step::PauseForGame
        );
        // The game ended and the scan ended, but its pause is not reported yet.
        assert_eq!(state.step(now, &facts(false, false, false)), Step::Nothing);
        let soon = now + Duration::from_secs(2);
        assert_eq!(
            state.step(soon, &facts(false, false, true)),
            Step::ResumeAfterGame
        );
        // A scan that never reports a pause is given up, and the record of
        // unfinished searches is looked for as usual.
        let mut state = ScummVmContinue::default();
        assert_eq!(
            state.step(now, &facts(true, true, false)),
            Step::PauseForGame
        );
        assert_eq!(state.step(now, &facts(false, false, false)), Step::Nothing);
        assert_eq!(
            state.step(now + PAUSE_REPORT_WAIT, &facts(false, false, false)),
            Step::Look
        );
    }

    #[test]
    fn an_unfinished_search_is_looked_for_when_idle_and_not_every_moment() {
        let mut state = ScummVmContinue::default();
        let now = Instant::now();
        // At the start, with nothing running: look for the record.
        assert_eq!(state.step(now, &facts(false, false, false)), Step::Look);
        assert_eq!(state.step(now, &facts(false, false, false)), Step::Nothing);
        assert_eq!(
            state.step(now + LOOK_EVERY, &facts(false, false, false)),
            Step::Look
        );
        // Never while a game runs, a scan runs or the library is being changed.
        let later = now + LOOK_EVERY * 4;
        assert_eq!(state.step(later, &facts(true, false, false)), Step::Nothing);
        let busy = Facts {
            library_busy: true,
            ..facts(false, false, false)
        };
        assert_eq!(state.step(later, &busy), Step::Nothing);
        // After a try, the next one waits.
        state.tried = Some(later);
        assert_eq!(
            state.step(later + LOOK_EVERY, &facts(false, false, false)),
            Step::Nothing
        );
        assert_eq!(
            state.step(later + TRY_AGAIN_AFTER, &facts(false, false, false)),
            Step::Look
        );
    }
}

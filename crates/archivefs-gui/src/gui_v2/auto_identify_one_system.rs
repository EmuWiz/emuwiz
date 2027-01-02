//! "Identify these games": the person asks for one system to be checked now.
//!
//! It is the ordinary identification pass with its plan limited to that
//! system, in the same worker and by the same rules: it waits for a running
//! game and for other library work, a library backup comes before the first
//! save, and finished sets stay saved. It runs whether or not automatic
//! identification is on, and never changes that setting.
use super::*;

/// What the person's check of one system is doing, for its own page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) enum SystemCheck {
    /// Asked for, and why it does not read yet.
    Waiting(String),
    Running {
        done: usize,
        planned: usize,
    },
    /// What came of it, in words.
    Ended(String),
}

/// The system whose check was cut off when EmuWiz last ended. Never the
/// person's own library in a test.
pub(super) fn cut_off_now() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let database = archivefs_core::default_database_path().ok()?;
    archivefs_core::dat::unfinished_check::cut_off(&database).map(str::to_owned)
}

pub(super) fn note_cut_off(system: Option<&str>) {
    if cfg!(test) {
        return;
    }
    use archivefs_core::dat::unfinished_check::{forget, note};
    if let Ok(database) = archivefs_core::default_database_path() {
        match system {
            Some(system) => note(&database, system),
            // Closing cuts a check off; it does not end it.
            None if archivefs_core::dat::reaudit::closing() => {}
            None => forget(&database),
        }
    }
}

impl State {
    /// Asks for the games of `platform` to be checked. Work of the automatic
    /// pass gives way; another system asked for before is replaced.
    pub(in crate::gui_v2) fn check_system(&mut self, platform: &str) {
        // Asked for now, whatever it was before.
        let went_on = std::mem::take(&mut self.going_on);
        if self.wanted.as_deref() == Some(platform) {
            if went_on {
                self.wanted_from = None;
            }
            return;
        }
        self.wanted = Some(platform.to_string());
        self.wanted_from = None;
        self.count_once = self.stopped_for_session;
        self.system_read = Totals::default();
        self.system_result = None;
    }

    /// The library has loaded for the first time: a check that was cut off when
    /// EmuWiz last ended goes on before anything else is identified, and
    /// without waiting for the count of the whole library. In every other way
    /// it is a check of one system; it needs the automatic setting to be on.
    pub(super) fn go_on_with_what_was_cut_off(&mut self, now: Instant) {
        if !self.enabled || self.stopped_for_session || self.wanted.is_some() {
            return;
        }
        if let Some(system) = (self.cut_off)() {
            log::info!("identification goes on with {system}: it was cut off");
            self.wanted = Some(system);
            self.wanted_from = Some(now + FIRST_DELAY);
            self.system_read = Totals::default();
            self.going_on = true;
        }
    }

    /// Tried once: whatever came of it, it is not first again. Closing now
    /// cuts it off again.
    fn no_longer_going_on(&mut self) {
        self.going_on = false;
        (self.note_cut_off)(None);
    }

    /// The person's Stop: sets already saved are kept.
    pub(in crate::gui_v2) fn stop_system_check(&mut self) {
        let Some(platform) = self.wanted.take() else {
            return;
        };
        self.no_longer_going_on();
        if self.system_now.is_some() {
            self.person_stop.store(true, Ordering::Relaxed);
            self.request_stop();
        } else {
            self.count_once &= self.system_read.read > 0;
            self.system_result = Some((platform, self.system_words(true, 0)));
        }
    }

    /// EmuWiz closes: a check of one system that is still getting ready has
    /// saved nothing yet, so nothing else notes that it was cut off.
    pub(in crate::gui_v2) fn closing_cuts_off(&self) {
        if let Some(system) = &self.wanted {
            (self.note_cut_off)(Some(system));
        }
    }

    /// The system the pass about to start is for; `None` for an automatic one.
    pub(in crate::gui_v2) fn begin_system(&mut self) -> Option<String> {
        self.system_now = self.wanted.clone();
        if self.system_now.is_some() {
            // Before anything is read. The check notes it again once it has
            // saved something: should it bring EmuWiz down before that, the
            // next start takes the usual order.
            (self.note_cut_off)(None);
        }
        self.system_now.clone()
    }

    /// Whether the pass under way may go on.
    pub(super) fn pass_is_wanted(&self) -> bool {
        match &self.system_now {
            Some(system) => self.wanted.as_ref() == Some(system),
            None => self.wanted.is_none() && self.runs_by_itself() && !self.stopped_for_session,
        }
    }

    /// The person waits for this one: an automatic pass that is still getting
    /// ready stops there too, instead of finishing its plan first.
    pub(super) fn give_way_to_the_system(&self) {
        if self.wanted.is_some() && self.system_now != self.wanted {
            self.person_stop.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn system_is_due(&self, now: Instant) -> bool {
        self.wanted.is_some() && self.wanted_from.is_none_or(|from| now >= from)
    }

    /// What to show on the page of `platform`; `None` when nothing was asked.
    pub(in crate::gui_v2) fn system_check(&self, platform: &str) -> Option<SystemCheck> {
        if self.wanted.as_deref() == Some(platform) {
            if self.system_now.as_deref() == Some(platform)
                && let Some(running) = &self.running
            {
                return Some(SystemCheck::Running {
                    done: self.system_read.read + running.done,
                    planned: self.system_read.read + running.planned,
                });
            }
            let why = match (self.held_by_game(), self.other_work) {
                (Some(game), _) => format!(
                    "Waiting {}. It starts by itself after that.",
                    archivefs_core::dat::gaming_guard::paused_because(game)
                ),
                (None, Some(what)) if self.waiting_for_other_work => {
                    format!("Waiting for {what} to finish. It starts by itself after that.")
                }
                _ => "Getting ready\u{2026}".into(),
            };
            return Some(SystemCheck::Waiting(why));
        }
        self.system_result
            .as_ref()
            .filter(|(system, _)| system == platform)
            .map(|(_, words)| SystemCheck::Ended(words.clone()))
    }

    /// A pass for one system ended. What the automatic pass keeps for itself
    /// (up to date, its problem, its plan) is not touched, except that its
    /// plan is made again when games were saved here.
    pub(super) fn finish_system(
        &mut self,
        now: Instant,
        system: String,
        named: bool,
        result: Result<AutoPassReport, String>,
    ) {
        if self.runs_by_itself() {
            self.ask(now + AFTER_OTHER_WORK);
        }
        // What a worker that ended unexpectedly saved is not known.
        let some_saved = named || self.saved == Saved::Anything;
        let stopped = self.wanted.is_none();
        let replaced = self.wanted.as_ref().is_some_and(|wanted| *wanted != system);
        let words = match result {
            Ok(report) => {
                if let Some(backup) = &report.backup_taken {
                    self.backup_taken = Some(backup.backup_path.clone());
                }
                if report.saved() > 0 {
                    if !named {
                        self.saved.add(report.games_saved());
                    }
                    self.make_stale();
                    self.forget_plans();
                }
                if report.catalogues_changed {
                    self.make_stale();
                    self.lists_changed += 1;
                }
                let mut unused = Totals::default();
                let here = if replaced {
                    &mut unused
                } else {
                    &mut self.system_read
                };
                for totals in [&mut self.totals, here] {
                    totals.read += report.read();
                    totals.verified += report.verified();
                    totals.no_match += report.no_match();
                    totals.need_choice += report.need_choice();
                }
                let slow = report.storage_slow();
                match report.held {
                    None => self.system_words(false, slow),
                    Some(AutoPassHeld::Busy | AutoPassHeld::Cancelled) if stopped => {
                        self.system_words(true, 0)
                    }
                    Some(AutoPassHeld::Busy | AutoPassHeld::Cancelled) => {
                        // Other work or a game came first: it goes on by itself.
                        self.wanted_from = Some(now + AFTER_OTHER_WORK);
                        if !replaced {
                            (self.note_cut_off)(Some(&system));
                        }
                        return;
                    }
                    Some(AutoPassHeld::Backup(why)) => self.cut_short_words(
                        some_saved,
                        "Nothing was checked",
                        &format!("a library backup is needed before results are saved, and it could not be made ({why})"),
                    ),
                    Some(AutoPassHeld::Failed(why)) => {
                        self.cut_short_words(some_saved, "The check could not go on", &why)
                    }
                    Some(AutoPassHeld::Gate(why)) => self.cut_short_words(
                        some_saved,
                        "Nothing was checked",
                        &gate_plain_text(&why).unwrap_or(why),
                    ),
                }
            }
            Err(error) if is_never_scanned(&error) => NOTHING_SCANNED_SUMMARY.into(),
            Err(error) => {
                if some_saved {
                    self.make_stale();
                    self.forget_plans();
                }
                self.cut_short_words(some_saved, "The check could not be made", &error)
            }
        };
        if !replaced {
            self.no_longer_going_on();
            self.wanted = None;
            self.system_result = Some((system, words));
            self.count_once &= self.counts_stale;
        }
    }

    /// Why a check ended early. Games it had checked by then are never denied.
    fn cut_short_words(&self, some_saved: bool, nothing: &str, why: &str) -> String {
        let why = why.trim_end_matches('.');
        if self.system_read.read == 0 && !some_saved {
            return format!("{nothing}: {why}.");
        }
        // The gate's own sentence speaks of itself, not of the games before it.
        let why = why
            .trim_end_matches(" Nothing was changed")
            .trim_end_matches('.');
        if self.system_read.read > 0 {
            format!("{} Then it stopped: {why}.", self.system_words(false, 0))
        } else {
            format!("It stopped early: {why}. Games checked before that keep their result.")
        }
    }

    fn system_words(&self, stopped: bool, slow: usize) -> String {
        let read = &self.system_read;
        let mut words = match (stopped, read.read) {
            (true, 0) => "Stopped. Nothing was checked.".to_string(),
            (false, 0) => {
                "No game here could be checked now. The list below says why for each.".to_string()
            }
            (stopped, games) => format!(
                "{} {} game{}: {} verified, {} in no installed catalogue, {} need a choice.",
                if stopped {
                    "Stopped. Checked"
                } else {
                    "Checked"
                },
                count(games),
                if games == 1 { "" } else { "s" },
                count(read.verified),
                count(read.no_match),
                count(read.need_choice)
            ),
        };
        if slow > 0 {
            words.push_str(&format!(
                " {} on a drive that did not answer in time {} left as before; try again later.",
                count(slow),
                if slow == 1 { "was" } else { "were" }
            ));
        }
        words
    }
}

#[cfg(test)]
#[path = "auto_identify_one_system_tests.rs"]
mod tests;

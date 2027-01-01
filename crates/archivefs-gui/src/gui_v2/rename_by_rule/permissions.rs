//! Before a rename starts, and when it left follow-ups pending: can this user
//! change every folder and file the rename will touch? The check is read only
//! and runs on a worker. A problem is explained in plain words with the one
//! exact command that fixes it (EmuWiz cannot change another account's
//! ownership itself), and what a rename would still do is said before
//! anything starts. Follow-ups left pending are finished with one button.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rom_organisation::follow_overview::{self, Overview};
use archivefs_core::dat::rom_organisation::follow_waiting;
use archivefs_core::dat::rom_organisation::permission_preflight::{self, PreflightReport};
use archivefs_core::dat::rom_organisation::picture_repair::{self, RepairSummary};
use archivefs_core::dat::rom_organisation::playlist_follow as follow;
use eframe::egui;

use super::{RuleState, waiting_status};

#[derive(Default)]
pub(super) struct PermissionCheck {
    running: Option<Receiver<PreflightReport>>,
    pub report: Option<PreflightReport>,
    finishing: Option<Receiver<(Option<String>, Overview)>>,
    /// A look at the waiting updates, made on a worker: reading the History
    /// folder is never done on the window's thread.
    looking: Option<Receiver<Overview>>,
    /// The artwork and game list updates still waiting, by system.
    pub waiting: Overview,
    looking_repairs: Option<Receiver<Vec<RepairSummary>>>,
    /// The repairs that did not finish.
    pub unfinished: Vec<RepairSummary>,
    /// The systems a running "Finish pending" works on.
    finishing_places: std::sync::Arc<std::sync::Mutex<Overview>>,
    looked: Option<std::time::Instant>,
    /// The day EmuWiz last read RomM's list, when it ever did.
    pub romm_read_on: Option<String>,
    /// The person asked for the optional RomM refresh while this question was open.
    pub romm_refresh_asked: bool,
    /// The waiting count was read once for this page.
    pub checked: bool,
}

/// Every game file move the shown, included previews would make.
fn moves_of(state: &RuleState) -> BTreeMap<PathBuf, PathBuf> {
    let mut moves = BTreeMap::new();
    for row in &state.rows {
        let Ok(preview) = &row.preview else { continue };
        if !state.in_this_rename(row) {
            continue;
        }
        moves.insert(preview.source.clone(), preview.destination.clone());
        if let Some(folder) = &preview.folder {
            moves.insert(folder.old_dir.clone(), folder.new_dir.clone());
        }
        if let Some(set) = &preview.disc_set {
            moves.extend(set.members.iter().cloned());
        }
    }
    moves
}

/// The files the rename on the page is about, by their old and new names.
pub(super) fn files_of(state: &RuleState) -> BTreeSet<PathBuf> {
    moves_of(state)
        .into_iter()
        .flat_map(|(old, new)| [old, new])
        .collect()
}

impl PermissionCheck {
    pub fn checking(&self) -> bool {
        self.running.is_some()
    }

    pub fn busy(&self) -> bool {
        self.finishing.is_some()
    }

    /// Whether the system shown has anything waiting or unfinished.
    pub fn any_to_show(&self, system: &str) -> bool {
        !waiting_status::of_system(&self.waiting, system)
            .waiting
            .is_empty()
            || self.unfinished_of(system).next().is_some()
    }

    fn unfinished_of<'a>(&'a self, system: &str) -> impl Iterator<Item = &'a RepairSummary> {
        let name = (!system.is_empty())
            .then(|| archivefs_core::platform::display_name_for(system).to_owned());
        self.unfinished
            .iter()
            .filter(move |one| name.is_none() || one.system == name)
    }

    /// A "Finish pending" that never ends, working on `places`. The returned sender keeps it running.
    #[cfg(test)]
    pub(super) fn pretend_finishing(
        &mut self,
        places: Overview,
    ) -> std::sync::mpsc::Sender<(Option<String>, Overview)> {
        let (sender, receiver) = channel();
        self.finishing = Some(receiver);
        *self
            .finishing_places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = places;
        sender
    }

    /// Whether a running "Finish pending" works in a system any of `files`
    /// is in: only then may their rename not start. What merely waits holds
    /// nothing, and one system never holds the renaming of another.
    pub fn holds(&self, files: &BTreeSet<PathBuf>) -> bool {
        if self.finishing.is_none() {
            return false;
        }
        let places = self
            .finishing_places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        places.meets(files.iter().map(PathBuf::as_path))
    }

    /// Asks workers what still waits and which repairs did not finish.
    pub fn refresh_pending(&mut self, journal: &std::path::Path, just_made: &[String]) {
        self.refresh_waiting(journal, just_made);
        if self.looking_repairs.is_some() {
            return;
        }
        let journal = journal.to_path_buf();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let mut all = picture_repair::summaries(&journal);
            all.retain(|one| !one.finished);
            let _ = sender.send(all);
        });
        self.looking_repairs = Some(receiver);
    }

    /// Asks a worker what still waits; the answer is taken by
    /// [`RuleState::poll_permissions`] when it is ready.
    fn refresh_waiting(&mut self, journal: &std::path::Path, just_made: &[String]) {
        self.looked = Some(std::time::Instant::now());
        if self.looking.is_some() {
            return;
        }
        let (journal, just_made) = (journal.to_path_buf(), just_made.to_vec());
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(follow_overview::read(&journal, &just_made));
        });
        self.looking = Some(receiver);
    }
}

impl RuleState {
    /// Starts the read-only check of everything the shown rename will write.
    pub(super) fn start_permission_check(&mut self) {
        let moves = moves_of(self);
        self.permissions.report = None;
        self.permissions.romm_refresh_asked = false;
        self.permissions.romm_read_on = (!cfg!(test))
            .then(follow::romm_list_read_at)
            .flatten()
            .map(archivefs_core::identity_source::romm::continuity::read_on);
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        if cfg!(test) {
            // Tests need no worker: the check only reads.
            self.permissions.report = Some(permission_preflight::check(&moves, home.as_deref()));
            return;
        }
        let (sender, receiver) = channel();
        let asked = moves.len();
        std::thread::spawn(move || {
            let began = std::time::Instant::now();
            let report = permission_preflight::check(&moves, home.as_deref());
            // The check's own time, apart from how soon a slow frame notices it.
            log::info!(
                "rename permission check: {asked} moves looked at in {:.1} s",
                began.elapsed().as_secs_f32()
            );
            let _ = sender.send(report);
        });
        self.permissions.running = Some(receiver);
    }

    /// Collects a finished check or a finished "finish pending updates".
    /// Returns the sentence to show when the latter ended.
    pub(super) fn poll_permissions(&mut self) -> Option<String> {
        if let Some(receiver) = &self.permissions.running {
            match receiver.try_recv() {
                Ok(report) => {
                    self.permissions.report = Some(report);
                    self.permissions.running = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.permissions.running = None,
            }
        }
        if let Some(receiver) = &self.permissions.looking {
            match receiver.try_recv() {
                Ok(waiting) => {
                    self.permissions.waiting = waiting;
                    self.permissions.looking = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.permissions.looking = None,
            }
        }
        if let Some(receiver) = &self.permissions.looking_repairs {
            match receiver.try_recv() {
                Ok(unfinished) => {
                    self.permissions.unfinished = unfinished;
                    self.permissions.looking_repairs = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.permissions.looking_repairs = None,
            }
        }
        // EmuWiz finishes them by itself too: say so when it has.
        if !self.permissions.waiting.waiting.is_empty()
            && self
                .permissions
                .looked
                .is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(5))
            && let Ok((_, journal, _)) = self.locations()
        {
            self.permissions
                .refresh_waiting(&journal, &self.last_transaction);
        }
        let receiver = self.permissions.finishing.as_ref()?;
        let (result, waiting) = match receiver.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => (None, self.permissions.waiting.clone()),
        };
        self.permissions.finishing = None;
        self.permissions.waiting = waiting;
        self.permissions.looked = Some(std::time::Instant::now());
        Some(finish_words(result, &self.permissions.waiting))
    }

    /// "Finish pending": the same catch-up
    /// EmuWiz runs at start-up, from the page.
    pub(super) fn start_finish_pending(&mut self) {
        let Ok((_, journal, _)) = self.locations() else {
            return;
        };
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        let (sender, receiver) = channel();
        // The person asked: whatever failed before is tried again now.
        follow_waiting::forget_failures(&journal);
        let places = self.permissions.finishing_places.clone();
        let just_made = self.last_transaction.clone();
        // What the page shows waiting, until the worker has looked itself.
        *places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.permissions.waiting.clone();
        std::thread::spawn(move || {
            *places
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                follow_overview::read(&journal, &just_made);
            let line = follow::finish_follows(home.as_deref(), &journal, None);
            // Still waiting after this try: not repeated by itself until
            // what it depended on changes (the button tries again).
            for id in follow::pending_follow_ids(&journal) {
                follow_waiting::remember_failure(&journal, &id);
            }
            let _ = sender.send((line, follow_overview::read(&journal, &just_made)));
        });
        self.permissions.finishing = Some(receiver);
    }
}

/// What to say when "Finish pending" ended. It says "Finished" only when
/// nothing is left waiting; what is left is on the line below this message,
/// and what happened is among the message's details.
pub(super) fn finish_words(line: Option<String>, left: &Overview) -> String {
    let said = if left.waiting.is_empty() {
        "Finished the waiting artwork and game list updates."
    } else {
        "EmuWiz tried again, but some artwork or game lists could not be finished yet."
    };
    match line {
        Some(line) => format!("{said} {line}"),
        None => said.into(),
    }
}

/// The part of the "Rename N files?" question about permissions. Returns the
/// label of the proceed button and whether it may be pressed.
pub(super) fn show_check(ui: &mut egui::Ui, state: &mut RuleState, files: &str) -> (String, bool) {
    let yes = format!("Yes, rename {files}");
    if state.permissions.checking() {
        ui.label("Checking that every folder can be changed…");
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        return (yes, false);
    }
    let Some(report) = state.permissions.report.clone() else {
        return (yes, true);
    };
    if report.is_clear() {
        return (yes, true);
    }
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new("Some folders cannot be changed")
            .strong()
            .color(crate::ui::theme::blue::WARN),
    );
    ui.add(egui::Label::new(report.explanation()).wrap());
    let owners: Vec<_> = report.problems.iter().take(8).collect();
    egui::CollapsingHeader::new("Which folders and files")
        .id_salt("permission-problems")
        .show(ui, |ui| {
            for problem in owners {
                ui.label(format!(
                    "{} (belongs to '{}')",
                    problem.path.display(),
                    problem.owner
                ));
            }
            if report.problems.len() > 8 {
                ui.label(format!("... and {} more", report.problems.len() - 8));
            }
        });
    if let Some(command) = report.fix_command() {
        ui.label(
            "EmuWiz cannot change another user's ownership by itself. To fix it, run this one command in a terminal, then choose Check again:",
        );
        let mut shown = command.clone();
        ui.add(
            egui::TextEdit::multiline(&mut shown)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .interactive(true),
        );
        if ui.button("Copy the command").clicked() {
            ui.ctx().copy_text(command);
        }
    }
    let label = if report.blocks_games() {
        "Rename anyway (games in those folders will be listed as not renamed)".to_string()
    } else {
        format!("Rename {files} now, finish artwork and game lists later")
    };
    (label, true)
}

/// When EmuWiz last read the RomM list that a rename's RomM forecast is made
/// from, with the optional choice to read it again in the background. `true`
/// when that was chosen just now. Renaming never waits for it.
pub(super) fn show_romm_age(ui: &mut egui::Ui, read_on: Option<&str>, asked: bool) -> bool {
    let Some(day) = read_on else {
        return false;
    };
    ui.add_space(6.0);
    ui.label(romm_age_words(day));
    if asked {
        ui.add_enabled(
            false,
            egui::Button::new("Reading RomM's list in the background"),
        );
        ui.weak("Activity shows when it is done. You can rename now.");
        return false;
    }
    ui.button("Read RomM's list again (optional)").clicked()
}

/// The sentence under the rename question. It says when the list was read and
/// that renaming works from it; it does not say the list is out of date, because
/// nothing here tested that.
pub(super) fn romm_age_words(day: &str) -> String {
    format!(
        "What RomM will do with these games is forecast from its list as EmuWiz last read it, on {day}. Renaming works without reading it again. If games were renamed or RomM scanned since, you can read it again in the background."
    )
}

/// What earlier renames still wait for, in the result box. Whether "Finish
/// them now" was pressed.
pub(super) fn show_pending(ui: &mut egui::Ui, state: &mut RuleState, busy: bool) -> bool {
    if state.permissions.busy() {
        ui.label("Finishing the waiting updates…");
        return false;
    }
    if !state.permissions.any_to_show(&state.system) {
        return false;
    }
    if !state.permissions.waiting.waiting.is_empty() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(6));
    }
    let unfinished: Vec<_> = state.permissions.unfinished_of(&state.system).collect();
    waiting_status::show(
        ui,
        &waiting_status::of_system(&state.permissions.waiting, &state.system),
        &unfinished,
        busy,
    )
}

#[cfg(test)]
mod finish_words_tests {
    use super::*;

    #[test]
    fn finished_is_said_only_when_nothing_is_left_waiting() {
        let done = finish_words(Some("3 lists were updated.".into()), &Overview::default());
        assert!(done.starts_with("Finished") && done.ends_with("3 lists were updated."));
        let left =
            waiting_status::tests::overview(vec![waiting_status::tests::waiting("ZX Spectrum", 4)]);
        let said = finish_words(Some("The drive did not answer.".into()), &left);
        assert!(!said.contains("Finished"), "{said}");
        assert!(said.ends_with("The drive did not answer."));
        assert!(!finish_words(None, &left).contains("Finished"));
    }
}

#[cfg(test)]
mod romm_age_tests {
    use super::romm_age_words;

    #[test]
    fn the_line_says_when_the_list_was_read_and_never_that_it_is_out_of_date() {
        let line = romm_age_words("2026-12-03");
        assert!(line.contains("2026-12-03"));
        assert!(line.contains("Renaming works without"));
        let lower = line.to_lowercase();
        for word in ["stale", "out of date", "outdated", "first"] {
            assert!(!lower.contains(word), "{word}: nothing here tested that");
        }
    }
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    fn files(names: &[&str]) -> BTreeSet<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn spectrum() -> Overview {
        let mut waiting = waiting_status::tests::waiting("ZX Spectrum", 4);
        waiting.folder = Some("/games/zxs".into());
        waiting_status::tests::overview(vec![waiting])
    }

    #[test]
    fn a_finish_on_one_system_holds_only_that_system() {
        let zxs = files(&["/games/zxs/a/A.tap"]);
        let gb = files(&["/games/gb/zxs.gb"]);
        let mut check = PermissionCheck {
            waiting: spectrum(),
            ..Default::default()
        };
        assert!(!check.holds(&zxs), "what only waits holds nothing");
        let _running = check.pretend_finishing(spectrum());
        assert!(check.holds(&zxs));
        assert!(!check.holds(&gb), "an unrelated system is free");
        assert!(check.holds(&zxs.union(&gb).cloned().collect()));
        let _second = check.pretend_finishing(Overview::default());
        assert!(!check.holds(&zxs), "nothing waits, nothing to hold");
    }

    #[test]
    fn a_rename_of_no_known_system_holds_nothing_else() {
        let mut unknown = waiting_status::tests::waiting("", 0);
        (unknown.folder, unknown.system) = (None, None);
        let mut check = PermissionCheck::default();
        let _running = check.pretend_finishing(waiting_status::tests::overview(vec![unknown]));
        assert!(!check.holds(&files(&["/games/gb/A.gb"])));
    }
}

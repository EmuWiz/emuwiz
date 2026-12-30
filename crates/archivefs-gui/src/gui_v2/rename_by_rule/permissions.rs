//! Before a rename starts, and when it left follow-ups pending: can this user
//! change every folder and file the rename will touch? The check is read only
//! and runs on a worker. A problem is explained in plain words with the one
//! exact command that fixes it (EmuWiz cannot change another account's
//! ownership itself), and what a rename would still do is said before
//! anything starts. Follow-ups left pending are finished with one button.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rom_organisation::follow_waiting;
use archivefs_core::dat::rom_organisation::permission_preflight::{self, PreflightReport};
use archivefs_core::dat::rom_organisation::playlist_follow as follow;
use eframe::egui;

use super::RuleState;
use crate::ui::page_kit;

#[derive(Default)]
pub(super) struct PermissionCheck {
    running: Option<Receiver<PreflightReport>>,
    pub report: Option<PreflightReport>,
    finishing: Option<Receiver<(Option<String>, usize, String)>>,
    /// A look at the waiting updates, made on a worker: reading the History
    /// folder is never done on the window's thread.
    looking: Option<Receiver<(usize, String)>>,
    /// Renames whose artwork or game list updates are still waiting.
    pub pending: usize,
    /// What they wait for, in words.
    pub waits_for: String,
    /// Where the games of the renames a running "Finish pending" works on are
    /// (folder names). `None` until its worker has looked: then it is
    /// treated as holding everything, briefly.
    finishing_places: std::sync::Arc<std::sync::Mutex<Option<follow_waiting::PendingPlaces>>>,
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
        if state.excluded.contains(&row.source) {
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

/// The folders (by name) the shown previews would rename games into.
pub(super) fn destination_folders(state: &RuleState) -> BTreeSet<String> {
    moves_of(state)
        .values()
        .filter_map(|new| Some(new.parent()?.file_name()?.to_string_lossy().into_owned()))
        .collect()
}

/// The waiting count and what they wait for, read now (on a worker).
fn waiting_now(journal: &std::path::Path) -> (usize, String) {
    let found = (
        follow::pending_follow_count(journal),
        follow_waiting::waiting_words(journal),
    );
    follow_waiting::set_cached_waiting(found.0, &found.1);
    found
}

impl PermissionCheck {
    pub fn checking(&self) -> bool {
        self.running.is_some()
    }

    pub fn busy(&self) -> bool {
        self.finishing.is_some()
    }

    /// A "Finish pending" that never ends, working on `places` (`None`: its
    /// worker has not looked yet). The returned sender keeps it running.
    #[cfg(test)]
    pub(super) fn pretend_finishing(
        &mut self,
        places: Option<follow_waiting::PendingPlaces>,
    ) -> std::sync::mpsc::Sender<(Option<String>, usize, String)> {
        let (sender, receiver) = channel();
        self.finishing = Some(receiver);
        *self
            .finishing_places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = places;
        sender
    }

    /// Whether a running "Finish pending" works on games in any of `folders`:
    /// only then may a rename into them not start. A repair of one system
    /// never holds the renaming of another.
    pub fn holds(&self, folders: &BTreeSet<String>) -> bool {
        if self.finishing.is_none() {
            return false;
        }
        let places = self
            .finishing_places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        places.as_ref().is_none_or(|places| places.meets(folders))
    }

    /// Asks a worker for the waiting count and words; the answer is taken by
    /// [`RuleState::poll_permissions`] when it is ready.
    pub fn refresh_pending(&mut self, journal: &std::path::Path) {
        self.looked = Some(std::time::Instant::now());
        if self.looking.is_some() {
            return;
        }
        let journal = journal.to_path_buf();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(waiting_now(&journal));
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
                Ok((pending, words)) => {
                    self.permissions.pending = pending;
                    self.permissions.waits_for = words;
                    self.permissions.looking = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.permissions.looking = None,
            }
        }
        // EmuWiz finishes them by itself too: say so when it has.
        if self.permissions.pending > 0
            && self
                .permissions
                .looked
                .is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(5))
            && let Ok((_, journal, _)) = self.locations()
        {
            self.permissions.refresh_pending(&journal);
        }
        let receiver = self.permissions.finishing.as_ref()?;
        let (result, pending, words) = match receiver.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => (None, self.permissions.pending, String::new()),
        };
        self.permissions.finishing = None;
        self.permissions.pending = pending;
        self.permissions.waits_for = words;
        self.permissions.looked = Some(std::time::Instant::now());
        Some(finish_words(
            result,
            self.permissions.pending,
            &self.permissions.waits_for,
        ))
    }

    /// "Finish pending artwork and game list updates": the same catch-up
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
        *places
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        std::thread::spawn(move || {
            *places
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(follow_waiting::pending_places(&journal));
            let line = follow::finish_follows(home.as_deref(), &journal, None);
            // Still waiting after this try: not repeated by itself until
            // what it depended on changes (the button tries again).
            for id in follow::pending_follow_ids(&journal) {
                follow_waiting::remember_failure(&journal, &id);
            }
            let (pending, words) = waiting_now(&journal);
            let _ = sender.send((line, pending, words));
        });
        self.permissions.finishing = Some(receiver);
    }
}

/// What to say when "Finish pending artwork and game list updates" ended.
/// The first sentence follows the result, read again from the journal: it says
/// "Finished" only when nothing is left waiting (a drive that does not answer
/// leaves the lists waiting), and what happened comes after it.
pub(super) fn finish_words(line: Option<String>, still_waiting: usize, waits_for: &str) -> String {
    match (line, still_waiting) {
        (Some(line), 0) => format!("Finished the waiting artwork and game list updates. {line}"),
        (None, 0) => "Finished the waiting artwork and game list updates.".into(),
        (line, n) => format!(
            "Not finished: {n} update{} still waiting. {waits_for} {}",
            if n == 1 { " is" } else { "s are" },
            line.unwrap_or_default()
        )
        .trim_end()
        .to_string(),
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

/// "Finish pending updates" line for the result box.
pub(super) fn show_pending(ui: &mut egui::Ui, state: &mut RuleState, busy: bool) -> bool {
    if state.permissions.pending == 0 && !state.permissions.busy() {
        return false;
    }
    let mut pressed = false;
    if state.permissions.busy() {
        ui.label("Finishing the waiting updates…");
        return false;
    }
    ui.add(egui::Label::new(state.permissions.waits_for.as_str()).wrap());
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(6));
    ui.add_enabled_ui(!busy, |ui| {
        if page_kit::secondary_button(ui, "Finish pending artwork and game list updates").clicked()
        {
            pressed = true;
        }
    });
    pressed
}

#[cfg(test)]
mod finish_words_tests {
    use super::finish_words;

    #[test]
    fn finished_is_said_only_when_nothing_is_left_waiting() {
        assert_eq!(
            finish_words(None, 0, ""),
            "Finished the waiting artwork and game list updates."
        );
        assert_eq!(
            finish_words(Some("3 lists were updated.".into()), 0, ""),
            "Finished the waiting artwork and game list updates. 3 lists were updated."
        );
    }

    #[test]
    fn lists_still_waiting_for_a_drive_are_not_called_finished() {
        let said = finish_words(
            Some("The drive did not answer.".into()),
            2,
            "ES-DE is open.",
        );
        assert!(!said.contains("Finished"), "{said}");
        assert!(said.starts_with("Not finished: 2 updates are still waiting."));
        assert!(said.ends_with("The drive did not answer."));
        assert!(
            finish_words(Some("x".into()), 1, "").starts_with("Not finished: 1 update is still")
        );
        assert!(finish_words(None, 1, "ES-DE is open.").ends_with("ES-DE is open."));
        assert!(!finish_words(None, 4, "").contains("Finished"));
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
    use follow_waiting::PendingPlaces;

    fn folders(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn a_finish_on_one_system_holds_only_renames_into_its_folders() {
        let mut check = PermissionCheck::default();
        assert!(
            !check.holds(&folders(&["zxs"])),
            "nothing running holds nothing"
        );
        let _running = check.pretend_finishing(Some(PendingPlaces::Some(folders(&["zxs"]))));
        assert!(check.holds(&folders(&["zxs"])));
        assert!(
            check.holds(&folders(&["atari2600", "zxs"])),
            "one shared folder is enough"
        );
        assert!(
            !check.holds(&folders(&["atari2600"])),
            "an unrelated system is free"
        );
    }

    #[test]
    fn a_finish_that_has_not_looked_yet_or_cannot_say_where_holds_everything() {
        let mut check = PermissionCheck::default();
        let _first = check.pretend_finishing(None);
        assert!(check.holds(&folders(&["atari2600"])));
        let _second = check.pretend_finishing(Some(PendingPlaces::Anywhere));
        assert!(check.holds(&folders(&["atari2600"])));
        let _third = check.pretend_finishing(Some(PendingPlaces::None));
        assert!(
            !check.holds(&folders(&["atari2600"])),
            "nothing waits, nothing to hold"
        );
    }
}

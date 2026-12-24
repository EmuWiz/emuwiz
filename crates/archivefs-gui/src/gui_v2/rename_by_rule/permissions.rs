//! Before a rename starts, and when it left follow-ups pending: can this user
//! change every folder and file the rename will touch? The check is read only
//! and runs on a worker. A problem is explained in plain words with the one
//! exact command that fixes it (EmuWiz cannot change another account's
//! ownership itself), and what a rename would still do is said before
//! anything starts. Follow-ups left pending are finished with one button.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rom_organisation::permission_preflight::{self, PreflightReport};
use archivefs_core::dat::rom_organisation::playlist_follow as follow;
use eframe::egui;

use super::RuleState;
use crate::ui::page_kit;

#[derive(Default)]
pub(super) struct PermissionCheck {
    running: Option<Receiver<PreflightReport>>,
    pub report: Option<PreflightReport>,
    finishing: Option<Receiver<Option<String>>>,
    /// "Forget the waiting updates for games that are not there" running.
    forgetting: Option<Receiver<usize>>,
    /// The last catch-up left updates waiting because the games' drive was
    /// away: the way out (forgetting EmuWiz's own marks) is offered.
    pub games_away: bool,
    /// Renames whose artwork or game list updates are still waiting.
    pub pending: usize,
    /// How many catch-ups had ended ([`follow::catch_ups`]) when the waiting
    /// count was last read; read again once another one ended.
    pub counted_after: Option<u64>,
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

impl PermissionCheck {
    pub fn checking(&self) -> bool {
        self.running.is_some()
    }

    pub fn busy(&self) -> bool {
        self.finishing.is_some() || self.forgetting.is_some()
    }

    pub fn refresh_pending(&mut self, journal: &std::path::Path) {
        self.pending = follow::pending_follow_count(journal);
    }

    /// Whether the waiting count is to be read (again): when the page is
    /// first shown, and after any catch-up ended, since the one at start-up
    /// may end after the page first counted. Also whether a catch-up is
    /// still running, so the page looks again soon.
    pub fn count_is_stale(&mut self) -> (bool, bool) {
        let (running, ended) = follow::catch_ups();
        let stale = self.counted_after != Some(ended);
        self.counted_after = Some(ended);
        (stale, running)
    }
}

impl RuleState {
    /// Brings the waiting count up to date when it is stale (see
    /// [`PermissionCheck::count_is_stale`]). Returns whether a catch-up is
    /// still running.
    pub(super) fn recount_pending(&mut self) -> bool {
        let (stale, catching_up) = self.permissions.count_is_stale();
        if stale && let Ok((_, journal, _)) = self.locations() {
            self.permissions.refresh_pending(&journal);
        }
        catching_up
    }

    /// Starts the read-only check of everything the shown rename will write.
    pub(super) fn start_permission_check(&mut self) {
        let moves = moves_of(self);
        self.permissions.report = None;
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        if cfg!(test) {
            // Tests need no worker: the check only reads.
            self.permissions.report = Some(permission_preflight::check(&moves, home.as_deref()));
            return;
        }
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(permission_preflight::check(&moves, home.as_deref()));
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
        if let Some(receiver) = &self.permissions.forgetting {
            let forgotten = match receiver.try_recv() {
                Ok(forgotten) => Some(forgotten),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(0),
            };
            if let Some(forgotten) = forgotten {
                self.permissions.forgetting = None;
                self.permissions.games_away = false;
                if let Ok((_, journal, _)) = self.locations() {
                    self.permissions.refresh_pending(&journal);
                }
                return Some(forgotten_line(forgotten));
            }
        }
        let receiver = self.permissions.finishing.as_ref()?;
        let result = match receiver.try_recv() {
            Ok(line) => line,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.permissions.finishing = None;
        self.permissions.games_away = result
            .as_deref()
            .is_some_and(|line| line.contains(follow::GAMES_AWAY));
        if let Ok((_, journal, _)) = self.locations() {
            self.permissions.refresh_pending(&journal);
        }
        Some(match result {
            Some(line) => format!("Finished the waiting artwork and game list updates. {line}"),
            None if self.permissions.pending == 0 => {
                "Finished the waiting artwork and game list updates.".into()
            }
            None => "Some updates are still waiting. Close ES-DE and RetroArch, check the folder permissions, and try again.".into(),
        })
    }

    /// "Finish pending artwork and game list updates": the same catch-up
    /// EmuWiz runs at start-up, from the page.
    pub(super) fn start_finish_pending(&mut self) {
        let Ok((_, journal, _)) = self.locations() else {
            return;
        };
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(follow::finish_follows(home.as_deref(), &journal, None));
        });
        self.permissions.finishing = Some(receiver);
    }

    /// "Forget the waiting updates for games that are not there": removes
    /// only EmuWiz's own marks for renames whose games' drive is away.
    pub(super) fn start_forget_games_away(&mut self) {
        let Ok((_, journal, _)) = self.locations() else {
            return;
        };
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(follow::forget_games_away(&journal));
        });
        self.permissions.forgetting = Some(receiver);
    }
}

/// What forgetting did, in plain words.
fn forgotten_line(forgotten: usize) -> String {
    match forgotten {
        0 => "Nothing was forgotten: the games' drive answered, so their updates stay waiting until they are finished.".into(),
        1 => "EmuWiz no longer waits to update the lists for 1 rename whose games are not there. No list or game was changed.".into(),
        n => format!("EmuWiz no longer waits to update the lists for {n} renames whose games are not there. No list or game was changed."),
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
    ui.label(format!(
        "Artwork or game list updates for {} rename{} are still waiting (a folder could not be changed, or ES-DE or RetroArch was open).",
        state.permissions.pending,
        if state.permissions.pending == 1 { "" } else { "s" }
    ));
    ui.add_enabled_ui(!busy, |ui| {
        if page_kit::secondary_button(ui, "Finish pending artwork and game list updates").clicked()
        {
            pressed = true;
        }
    });
    // The games' drive was away: if those games are gone for good, the
    // person can stop EmuWiz waiting for them (only EmuWiz's own note).
    if state.permissions.games_away {
        let forget = ui
            .add_enabled_ui(!busy, |ui| {
                page_kit::secondary_button(
                    ui,
                    "Forget the waiting updates for games that are not there",
                )
                .on_hover_text(
                    "Only EmuWiz's own note is removed. No list, game or backup is changed.",
                )
                .clicked()
            })
            .inner;
        if forget {
            state.start_forget_games_away();
        }
    }
    pressed
}

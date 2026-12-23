//! RetroArch settings changed during a Play with cheats that are still to be
//! saved (owner 2026-12-23: they survive an EmuWiz restart, and the player
//! is shown that they wait).
//!
//! Core decides everything (`settings_writeback::pending`: the launch's
//! journal, the proof that its RetroArch closed, nothing written while a
//! RetroArch is open on the player's own settings). This module runs it on a
//! worker at start and every half minute, says once per launch on the
//! page-wide notice and in Activity that its settings wait, and that they
//! were saved when they are; and offers the choice for values from a game
//! that met a newer one (names only, never a value).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::launch::cheat_runtime::CheatRuntimeRoots;
use archivefs_core::launch::cheat_runtime_retroarch::settings_writeback::{
    kept_aside::{self, KeptChoice, KeptSummary},
    pending::{WaitingItem, WaitingState, resume_waiting_settings},
};
use eframe::egui;

use super::activity::Activity;
use super::routes::{Route, Section};
use super::{Notice, add_to_notice};

/// How often a waiting launch is looked at again.
const EVERY: Duration = Duration::from_secs(30);

struct Answer {
    items: Vec<WaitingItem>,
    kept: Vec<KeptSummary>,
}

#[derive(Default)]
pub(super) struct WaitingSettings {
    job: Option<Receiver<Answer>>,
    next: Option<Instant>,
    /// Activity entries, one per launch, while it waits.
    shown: HashMap<PathBuf, u64>,
    kept: Vec<KeptSummary>,
    /// A choice's answer, said under the list.
    said: Option<String>,
    /// Test seam: look in these roots and this data folder.
    roots: Option<(Vec<PathBuf>, PathBuf)>,
}

fn roots() -> Option<(Vec<PathBuf>, PathBuf)> {
    let data = archivefs_core::app_dirs::data_dir().ok()?;
    Some((
        CheatRuntimeRoots::all_known()
            .into_iter()
            .map(|roots| roots.approved_root)
            .collect(),
        data,
    ))
}

fn backups(data: &Path) -> PathBuf {
    data.join("retroarch-settings-backups")
}

/// `Ok` only while no RetroArch is open on the player's own settings (one
/// on a launch's or a style's own copy does not count).
fn own_settings_free(launch_roots: Vec<PathBuf>) -> impl Fn(&Path) -> Result<(), String> {
    move |real| {
        archivefs_core::cheat_finder::running_guard::retroarch_on_own_settings(real, &launch_roots)
    }
}

/// The launch folders and the picture-style folder.
fn with_styles(launch_roots: &[PathBuf], data: &Path) -> Vec<PathBuf> {
    let mut roots = launch_roots.to_vec();
    roots.push(data.join("apollo"));
    roots
}

impl WaitingSettings {
    fn where_to_look(&self) -> Option<(Vec<PathBuf>, PathBuf)> {
        self.roots.clone().or_else(roots)
    }

    /// A look on a worker, if none is running and one is due.
    pub(super) fn poll_start(&mut self, context: &egui::Context) {
        if self.job.is_some() || self.next.is_some_and(|next| Instant::now() < next) {
            return;
        }
        let Some((launch_roots, data)) = self.where_to_look() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let items = resume_waiting_settings(&launch_roots, &[data.join("apollo")]);
            let kept = kept_aside::list(&data.join(kept_aside::KEPT_DIR));
            let _ = sender.send(Answer { items, kept });
            context.request_repaint_after(EVERY);
        });
    }

    /// Non-blocking. Says what changed, once per launch.
    pub(super) fn poll(&mut self, notice: &mut Option<Notice>, activity: &mut Activity) {
        let Some(receiver) = self.job.as_ref() else {
            return;
        };
        let answer = match receiver.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Answer {
                items: Vec::new(),
                kept: self.kept.clone(),
            },
        };
        self.job = None;
        self.next = Some(Instant::now() + EVERY);
        self.kept = answer.kept;
        let mut proven = false;
        for item in answer.items {
            proven |= item.closed_proven_now;
            let words = item.words();
            if item.state == WaitingState::Waiting {
                if !self.shown.contains_key(&item.launch_root) {
                    let id = activity.queue(
                        &format!("Saving settings from {}", item.game),
                        Route::Section(Section::Home),
                        false,
                    );
                    activity.start(id);
                    self.shown.insert(item.launch_root.clone(), id);
                    add_to_notice(
                        notice,
                        Notice {
                            message: words,
                            done: false,
                            technical: String::new(),
                        },
                    );
                }
                continue;
            }
            let id = match self.shown.remove(&item.launch_root) {
                Some(id) => id,
                None => {
                    let id = activity.queue(
                        &format!("Saving settings from {}", item.game),
                        Route::Section(Section::Home),
                        false,
                    );
                    activity.start(id);
                    id
                }
            };
            let title = format!("Settings from {}", item.game);
            activity.finish_minor(id, &title, words.clone(), String::new());
            add_to_notice(
                notice,
                Notice {
                    message: words,
                    done: true,
                    technical: String::new(),
                },
            );
        }
        if proven {
            // CHRONOS: kept_copies::finish_unproven_sessions(root) is called
            // here once it exists (a game's run proven closed in this look).
        }
    }

    /// Values from a game that met a newer one: the player's choice, on Home.
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        let open: Vec<KeptSummary> = self.kept.clone();
        if open.is_empty() && self.said.is_none() {
            return;
        }
        let Some((launch_roots, data)) = self.where_to_look() else {
            return;
        };
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(crate::ui::theme::card_title(
                "RetroArch settings from your games",
            ));
            for kept in &open {
                ui.separator();
                let names = kept.settings.join(", ");
                match &kept.choice {
                    None => {
                        ui.label(format!(
                            "While {} was played, your RetroArch settings got a newer value for: \
                             {names}. Your newer value is in use.",
                            kept.game
                        ));
                        ui.horizontal(|ui| {
                            if ui
                                .button(format!("Use the values from {}", kept.game))
                                .clicked()
                            {
                                self.said = Some(
                                    match kept_aside::use_the_games(
                                        &kept.file,
                                        &backups(&data),
                                        &own_settings_free(with_styles(&launch_roots, &data)),
                                    ) {
                                        Ok(()) => format!(
                                            "The values from {} are in your RetroArch settings. \
                                             Undo puts them back as they were.",
                                            kept.game
                                        ),
                                        Err(why) => format!("Nothing was changed: {why}."),
                                    },
                                );
                                self.refresh(&data);
                            }
                            if ui.button("Keep the current ones").clicked() {
                                self.said = Some(match kept_aside::keep_the_current(&kept.file) {
                                    Ok(()) => "Your current RetroArch settings are kept.".into(),
                                    Err(why) => format!("Nothing was changed: {why}."),
                                });
                                self.refresh(&data);
                            }
                        });
                    }
                    Some(choice) => {
                        ui.label(match choice {
                            KeptChoice::UsedTheGames { .. } => format!(
                                "{}: the values from the game are in use ({names}).",
                                kept.game
                            ),
                            KeptChoice::KeptTheCurrent => {
                                format!("{}: your current values are kept ({names}).", kept.game)
                            }
                        });
                        if ui.button("Undo").clicked() {
                            self.said = Some(
                                match kept_aside::undo(
                                    &kept.file,
                                    &backups(&data),
                                    &own_settings_free(with_styles(&launch_roots, &data)),
                                ) {
                                    Ok(()) => "Undone; you can choose again.".into(),
                                    Err(why) => format!("Not undone: {why}."),
                                },
                            );
                            self.refresh(&data);
                        }
                    }
                }
            }
            if let Some(said) = &self.said {
                ui.label(said);
            }
        });
    }

    fn refresh(&mut self, data: &Path) {
        self.kept = kept_aside::list(&data.join(kept_aside::KEPT_DIR));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_waiting_says_nothing_and_shows_nothing() {
        let d = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut waiting = WaitingSettings {
            roots: Some((vec![d.path().join("launches")], d.path().join("data"))),
            ..Default::default()
        };
        waiting.poll_start(&context);
        let mut notice = None;
        let mut activity = Activity::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiting.job.is_some() {
            waiting.poll(&mut notice, &mut activity);
            assert!(Instant::now() < deadline, "no answer");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(notice.is_none());
        assert_eq!(activity.active(), 0);
        assert!(waiting.kept.is_empty());
    }
}

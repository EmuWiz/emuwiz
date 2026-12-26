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
    clean_old_backups,
    kept_aside::{self, KeptChoice, KeptSummary},
    pending::{WaitingItem, WaitingState, clear_settled_launch, resume_waiting_settings},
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
    /// Old backups made clean this look (`None`: not looked at this time).
    cleaned:
        Option<archivefs_core::launch::cheat_runtime_retroarch::settings_writeback::BackupClean>,
}

#[derive(Default)]
pub(super) struct WaitingSettings {
    job: Option<Receiver<Answer>>,
    next: Option<Instant>,
    /// Activity entries, one per launch, while it waits.
    shown: HashMap<PathBuf, u64>,
    /// The line each waiting launch has on the page notice, so a later state
    /// replaces it (one line per game, the latest).
    lines: HashMap<PathBuf, String>,
    /// Old observer folders are looked for at the first look only.
    swept: bool,
    /// The old backups were looked at (once per start, when nothing waited).
    backups_done: bool,
    /// Launches already told as settled: one that cannot be marked finished
    /// on disk (the journal could not be updated) is found again at every
    /// look, and is said once.
    settled: std::collections::HashSet<PathBuf>,
    kept: Vec<KeptSummary>,
    /// A choice's answer, said under the list.
    said: Option<String>,
    /// A choice being made on a worker (process scan, file work and sync
    /// never run on the window thread).
    choice_job: Option<Receiver<String>>,
    /// Test seam: look in these roots and this data folder.
    roots: Option<(Vec<PathBuf>, PathBuf)>,
}

/// Settled choices stay on Home this long, then leave (they stay in the
/// kept folder and in Activity).
const SETTLED_STAYS: u64 = 24 * 60 * 60;

/// The few RetroArch settings a person is likely to change while playing, in
/// plain words. RetroArch's own word stays beside it so the line can still be
/// matched with the settings file; any other setting is shown as it is.
fn plain_setting_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "video_fullscreen" => "Full screen",
        "video_vsync" => "Vertical sync",
        "video_smooth" => "Smooth picture",
        "video_scale_integer" => "Whole-number scaling",
        "video_shader_enable" => "Shaders",
        "video_aspect_ratio_index" => "Aspect ratio",
        "audio_volume" => "Volume",
        "audio_mute_enable" => "Mute",
        "input_overlay_enable" => "On-screen overlay",
        _ => return None,
    })
}

/// "Full screen (video_fullscreen), some_other_setting".
fn plain_setting_names(keys: &[String]) -> String {
    // A short settings file gets many of RetroArch's own settings added:
    // the first few are named, the rest counted.
    const SHOWN: usize = 6;
    let shown = keys
        .iter()
        .take(SHOWN)
        .map(|key| match plain_setting_name(key) {
            Some(plain) => format!("{plain} ({key})"),
            None => key.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    match keys.len().checked_sub(SHOWN) {
        Some(more) if more > 0 => format!("{shown}, and {more} more"),
        _ => shown,
    }
}

/// Takes a line out of the page notice; the notice goes when nothing is left.
pub(super) fn drop_line(notice: &mut Option<Notice>, line: &str) {
    let Some(shown) = notice.as_mut() else {
        return;
    };
    let kept: Vec<&str> = shown
        .message
        .split("\n\n")
        .filter(|part| *part != line)
        .collect();
    if kept.is_empty() {
        *notice = None;
    } else {
        shown.message = kept.join("\n\n");
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What a choice does, on a worker.
enum Choice {
    UseTheirs,
    KeepCurrent,
    Undo,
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
        let sweep = !std::mem::replace(&mut self.swept, true);
        let clean_backups = !self.backups_done;
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let items = resume_waiting_settings(&launch_roots, &[data.join("apollo")]);
            // A recovered save ends like an ordinary run: its launch folder
            // goes (never one that waits or has a choice open), and so do
            // observer folders a closed EmuWiz left in the temp folder (first look only).
            for item in &items {
                clear_settled_launch(&launch_roots, item);
            }
            if sweep {
                // Once per start, with an age no play session reaches.
                archivefs_core::sram_provenance::sweep_stale_observer_folders(
                    &std::env::temp_dir(),
                    Duration::from_secs(7 * 24 * 60 * 60),
                );
            }
            // Old backups of dev.10.6 hold a sign-in: made clean once, only
            // while no settings change waits and no RetroArch runs.
            let cleaned = (clean_backups
                && items.iter().all(|item| item.state != WaitingState::Waiting)
                && launch_roots.first().is_some_and(|root| {
                    archivefs_core::cheat_finder::running_guard::retroarch_idle(root).is_ok()
                }))
            .then(|| clean_old_backups(&backups(&data)));
            let kept = kept_aside::list(&data.join(kept_aside::KEPT_DIR));
            let _ = sender.send(Answer {
                items,
                kept,
                cleaned,
            });
            context.request_repaint_after(EVERY);
        });
    }

    /// Non-blocking. Says what changed, once per launch.
    pub(super) fn poll(&mut self, notice: &mut Option<Notice>, activity: &mut Activity) {
        if let Some(receiver) = &self.choice_job {
            match receiver.try_recv() {
                Ok(said) => {
                    self.said = Some(said);
                    self.choice_job = None;
                    // Look again at once: the kept list changed.
                    self.next = None;
                    if let Some((_, data)) = self.where_to_look() {
                        self.refresh(&data);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.said = Some("Nothing was changed: the choice could not be made.".into());
                    self.choice_job = None;
                }
            }
        }
        let Some(receiver) = self.job.as_ref() else {
            return;
        };
        let answer = match receiver.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Answer {
                items: Vec::new(),
                kept: self.kept.clone(),
                cleaned: None,
            },
        };
        self.job = None;
        self.next = Some(Instant::now() + EVERY);
        self.kept = answer.kept;
        if let Some(report) = answer.cleaned {
            self.backups_done = true;
            // Said truthfully: what was cleaned, and what could not be (it may
            // still hold a sign-in). Names only in the log, never a value.
            if report.cleaned > 0 || !report.left.is_empty() {
                let mut said = String::new();
                if report.cleaned > 0 {
                    said.push_str(&format!(
                        "{} older RetroArch settings backups no longer hold a sign-in. ",
                        report.cleaned
                    ));
                }
                if !report.left.is_empty() {
                    said.push_str(&format!(
                        "{} could not be cleaned and may still hold a sign-in.",
                        report.left.len()
                    ));
                }
                let id = activity.queue("Settings backups", Route::Section(Section::Home), false);
                activity.start(id);
                activity.finish_minor(
                    id,
                    "Settings backups",
                    said.trim().to_string(),
                    report.left.join("\n"),
                );
            }
        }
        let mut proven = false;
        let still_waiting: Vec<PathBuf> = answer
            .items
            .iter()
            .filter(|item| item.state == WaitingState::Waiting)
            .map(|item| item.launch_root.clone())
            .collect();
        for item in answer.items {
            proven |= item.closed_proven_now;
            let words = item.words();
            if item.state == WaitingState::Waiting {
                // Waiting again (e.g. a new launch at the same place): said anew.
                self.settled.remove(&item.launch_root);
                if !self.shown.contains_key(&item.launch_root) {
                    let id = activity.queue(
                        &format!("Saving settings from {}", item.game),
                        Route::Section(Section::Home),
                        false,
                    );
                    activity.start(id);
                    self.shown.insert(item.launch_root.clone(), id);
                }
                // Said once per reason: a new reason replaces the old line.
                if self.lines.get(&item.launch_root) != Some(&words) {
                    if let Some(old) = self.lines.insert(item.launch_root.clone(), words.clone()) {
                        drop_line(notice, &old);
                    }
                    add_to_notice(
                        notice,
                        Notice {
                            message: words,
                            done: false,
                            technical: item.technical(),
                        },
                    );
                }
                continue;
            }
            // Saved (or otherwise settled): the "waiting" line goes.
            if let Some(old) = self.lines.remove(&item.launch_root) {
                drop_line(notice, &old);
            }
            if !self.settled.insert(item.launch_root.clone()) {
                if let Some(id) = self.shown.remove(&item.launch_root) {
                    activity.finish_minor(
                        id,
                        &format!("Settings from {}", item.game),
                        words,
                        String::new(),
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
        // A launch that no longer waits on disk (another window finished
        // it, or its folder is gone) must not stay "running" here.
        let gone: Vec<PathBuf> = self
            .shown
            .keys()
            .filter(|root| !still_waiting.contains(root))
            .cloned()
            .collect();
        for root in gone {
            if let Some(old) = self.lines.remove(&root) {
                drop_line(notice, &old);
            }
            if let Some(id) = self.shown.remove(&root) {
                activity.finish_minor(
                    id,
                    "Settings from your game",
                    "These settings were finished by another EmuWiz window or are no longer \
                     waiting."
                        .into(),
                    String::new(),
                );
            }
        }
        if proven {
            // CHRONOS: kept_copies::finish_unproven_sessions(root) is called
            // here once it exists (a game's run proven closed in this look).
        }
    }

    /// A choice, on a worker: the process scan, the file work and the sync
    /// never run on the window thread.
    fn choose(&mut self, what: Choice, file: PathBuf, game: String, context: &egui::Context) {
        if self.choice_job.is_some() {
            return;
        }
        let Some((launch_roots, data)) = self.where_to_look() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.choice_job = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let free = own_settings_free(with_styles(&launch_roots, &data));
            let said = match what {
                Choice::UseTheirs => match kept_aside::use_the_games(&file, &backups(&data), &free)
                {
                    Ok(()) => format!(
                        "The values from {game} are in your RetroArch settings. Undo puts them \
                         back as they were."
                    ),
                    Err(why) => format!("Nothing was changed: {why}."),
                },
                Choice::KeepCurrent => match kept_aside::keep_the_current(&file) {
                    Ok(()) => "Your current RetroArch settings are kept.".into(),
                    Err(why) => format!("Nothing was changed: {why}."),
                },
                Choice::Undo => match kept_aside::undo(&file, &backups(&data), &free) {
                    Ok(()) => "Undone; you can choose again.".into(),
                    Err(why) => format!("Not undone: {why}."),
                },
            };
            let _ = sender.send(said);
            context.request_repaint();
        });
    }

    /// Values from a game that met a newer one: the player's choice, on Home.
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        let now = now_unix();
        // Settled choices leave after a while (an open one never does).
        let open: Vec<KeptSummary> = self
            .kept
            .iter()
            .filter(|kept| {
                kept.choice.is_none()
                    || now.saturating_sub(kept.chosen_unix.unwrap_or(kept.created_unix))
                        < SETTLED_STAYS
            })
            .cloned()
            .collect();
        if open.is_empty() && self.said.is_none() {
            return;
        }
        let busy = self.choice_job.is_some();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(crate::ui::theme::card_title(
                "RetroArch settings from your games",
            ));
            for kept in &open {
                ui.separator();
                let names = plain_setting_names(&kept.settings);
                match &kept.choice {
                    None => {
                        ui.label(format!(
                            "While {} was played, a setting in your RetroArch settings got a \
                             newer value than the game's: {names}. The newer value is in use \
                             and the game's value is kept for you to choose.",
                            kept.game
                        ));
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(format!("Use the values from {}", kept.game)),
                                )
                                .clicked()
                            {
                                self.choose(
                                    Choice::UseTheirs,
                                    kept.file.clone(),
                                    kept.game.clone(),
                                    ui.ctx(),
                                );
                            }
                            if ui
                                .add_enabled(!busy, egui::Button::new("Keep the current ones"))
                                .clicked()
                            {
                                self.choose(
                                    Choice::KeepCurrent,
                                    kept.file.clone(),
                                    kept.game.clone(),
                                    ui.ctx(),
                                );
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
                        if ui.add_enabled(!busy, egui::Button::new("Undo")).clicked() {
                            self.choose(
                                Choice::Undo,
                                kept.file.clone(),
                                kept.game.clone(),
                                ui.ctx(),
                            );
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
    fn common_settings_get_a_plain_word_beside_retroarchs_own() {
        let keys = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            plain_setting_names(&keys(&["video_fullscreen"])),
            "Full screen (video_fullscreen)"
        );
        assert_eq!(
            plain_setting_names(&keys(&["audio_volume", "netplay_nickname"])),
            "Volume (audio_volume), netplay_nickname"
        );
        assert_eq!(plain_setting_names(&[]), "");
        let many: Vec<String> = (0..40).map(|n| format!("setting_{n}")).collect();
        let said = plain_setting_names(&many);
        assert!(
            said.ends_with("and 34 more") && !said.contains("setting_20"),
            "{said}"
        );
    }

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

    fn item(state: WaitingState, reason: Option<&str>) -> WaitingItem {
        WaitingItem {
            launch_root: PathBuf::from("/launches/cheats-a"),
            game: "Game".into(),
            created_unix: 1,
            state,
            reason: reason.map(str::to_string),
            kept_file: None,
            closed_proven_now: false,
        }
    }

    fn look(waiting: &mut WaitingSettings, items: Vec<WaitingItem>, notice: &mut Option<Notice>) {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Answer {
                items,
                kept: Vec::new(),
                cleaned: None,
            })
            .unwrap();
        waiting.job = Some(receiver);
        waiting.poll(notice, &mut Activity::default());
    }

    #[test]
    fn a_saved_game_has_one_line_and_it_is_an_ordinary_note() {
        let mut waiting = WaitingSettings::default();
        let mut notice = None;
        look(
            &mut waiting,
            vec![item(WaitingState::Waiting, None)],
            &mut notice,
        );
        let shown = notice.as_ref().unwrap();
        assert!(!shown.done);
        assert!(shown.message.contains("are waiting to be saved"));
        // Saved: the waiting line is gone and what is left is not "Needs attention".
        look(
            &mut waiting,
            vec![item(WaitingState::Saved, None)],
            &mut notice,
        );
        let shown = notice.as_ref().unwrap();
        assert_eq!(shown.message, "Settings from Game were saved.");
        assert!(shown.done);
    }

    #[test]
    fn a_new_reason_replaces_the_old_line_and_other_games_lines_stay() {
        let mut waiting = WaitingSettings::default();
        let mut notice = None;
        let mut other = item(WaitingState::Waiting, None);
        other.launch_root = PathBuf::from("/launches/cheats-b");
        other.game = "Other".into();
        look(
            &mut waiting,
            vec![item(WaitingState::Waiting, None), other.clone()],
            &mut notice,
        );
        look(
            &mut waiting,
            vec![
                item(
                    WaitingState::Waiting,
                    Some(
                        "your settings file could not be written (Permission denied (os error 13))",
                    ),
                ),
                other,
            ],
            &mut notice,
        );
        let shown = notice.as_ref().unwrap();
        assert_eq!(
            shown
                .message
                .matches("Settings from Game are waiting")
                .count(),
            1
        );
        assert!(shown.message.contains("write-protected"));
        assert!(!shown.message.contains("os error"));
        assert!(shown.technical.contains("os error 13"));
        assert!(shown.message.contains("Settings from Other are waiting"));
    }
}

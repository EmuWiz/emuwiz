//! Play of a multi-disc game from its playlist stops to ask when the game
//! has battery saves under other names: a disc's own name (left by EmuWiz's
//! restart defect, #774) or a name its playlist had before. The person picks
//! the progress to keep; nothing is preselected, merged or overwritten
//! without them. A carry-over goes through the single-file restore engine
//! (`archivefs_core::launch::multidisc_saves`): the chosen save is only read,
//! anything at the playlist's save name is backed up first, the copy is
//! verified, and Undo is on the Saves page.
//!
//! Same shape as the Snes9x question (`save_choice`): one check per press off
//! the drawing thread, an `egui::Modal` drawn on any page, Play waits until
//! answered, Cancel drops the Play.

use super::*;
use archivefs_core::launch::multidisc_saves::{
    CarryRoots, DiscSaveCheck, FoundSave, carry_over, check_playlist_saves_with_confirmations,
    default_answers_path, record_answer,
};

/// Said wherever this question is shown (ORACLE 2026-12-06).
pub(crate) const SHARED_SAVE_NOTE: &str = "Two copies of the same game in your library share one playlist save, as RetroArch does by content.";

/// A Play waiting for the person's answer.
pub(super) struct DiscChoice {
    game_id: i64,
    asked: std::time::Instant,
    game_key: String,
    check: DiscSaveCheck,
    answers: PathBuf,
    /// The RetroArch executable the person chose (an AppImage under any
    /// name), so a running one is seen when the save does not exist yet.
    executables: Vec<PathBuf>,
    carrying: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    failure: Option<String>,
}

/// The press whose disc-save check is running or answered.
pub(super) enum DiscCheck {
    Running(
        i64,
        std::time::Instant,
        std::sync::mpsc::Receiver<Option<(DiscSaveCheck, PathBuf)>>,
    ),
    Clear(i64, std::time::Instant),
}

/// The playlist launch of `request`, if it is one RetroArch keeps a battery
/// save for: (save folder inputs, playlist, game key, chosen executable).
fn playlist_launch(
    request: &launch_readiness_page::TypedLaunchRequest,
) -> Option<(
    archivefs_core::emulator_environment::retroarch::ProfileRef,
    String,
    archivefs_core::launch::MultiDiscPlaylist,
    String,
    Vec<PathBuf>,
)> {
    match request {
        launch_readiness_page::TypedLaunchRequest::RetroArch(r, Some((_, playlist))) => Some((
            r.profile,
            r.core_stem.clone(),
            playlist.clone(),
            r.expected_game_key.clone(),
            launch_executables(r),
        )),
        _ => None,
    }
}

/// The RetroArch programs this launch uses, as configured and shown to the
/// person: the exact program (a native build resolved from PATH, under any
/// file name) and the chosen AppImage. The missing-save scan counts a
/// process running any of them as RetroArch (owner approval 2026-12-06:
/// custom executable identities).
fn launch_executables(request: &archivefs_core::launch::RetroArchLaunchRequest) -> Vec<PathBuf> {
    let mut executables: Vec<PathBuf> = Vec::new();
    for path in request
        .expected_executable_binding
        .iter()
        .map(|binding| binding.path.clone())
        .chain(request.expected_appimage_executable.iter().cloned())
    {
        if !executables.contains(&path) {
            executables.push(path);
        }
    }
    executables
}

/// What the person sees for one save: its time and size.
pub(crate) fn describe(save: &FoundSave) -> String {
    let when = save
        .modified_unix_seconds
        .map(crate::gui_v2::save_snapshots::format_unix_seconds)
        .unwrap_or_else(|| "time unknown".into());
    let size = if save.size_bytes >= 1024 {
        format!("{} KB", save.size_bytes / 1024)
    } else {
        format!("{} bytes", save.size_bytes)
    };
    let name = save
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{name} · saved {when} · {size}")
}

impl NativeWorkflows {
    /// Whether Play may start `request` now for the press at `asked`. False
    /// while the check runs or the question is open.
    pub(super) fn disc_saves_clear(
        &mut self,
        context: &egui::Context,
        game_id: i64,
        asked: std::time::Instant,
        request: &launch_readiness_page::TypedLaunchRequest,
    ) -> bool {
        let Some((profile, core_stem, playlist, game_key, executables)) = playlist_launch(request)
        else {
            return true;
        };
        if self.disc_choice.is_some() {
            return false;
        }
        match &self.disc_check {
            Some(DiscCheck::Clear(game, at)) if *game == game_id && *at == asked => return true,
            Some(DiscCheck::Running(game, at, receiver)) if *game == game_id && *at == asked => {
                match receiver.try_recv() {
                    Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                    Ok(Some((check, answers))) if check.asks() => {
                        self.disc_check = None;
                        self.disc_choice = Some(DiscChoice {
                            game_id,
                            asked,
                            game_key,
                            check,
                            answers,
                            executables,
                            carrying: None,
                            failure: None,
                        });
                        return false;
                    }
                    // Nothing to ask, or the folder is unknown: Play is
                    // unchanged and nothing is copied.
                    Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.disc_check = Some(DiscCheck::Clear(game_id, asked));
                        return true;
                    }
                }
            }
            _ => {}
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let found =
                archivefs_core::sram_provenance::discover_core_save_folder(profile, &core_stem)
                    .ok()
                    .zip(default_answers_path().ok())
                    .map(|(folder, answers)| {
                        // The player's confirmations of these discs: a set
                        // later covered by a catalogue set keeps its save.
                        let confirmations = archivefs_core::default_database_path()
                            .map(|database| {
                                archivefs_core::media_set::player_confirmed::PlayerConfirmedStore::beside_database(&database)
                            });
                        let check = match &confirmations {
                            Ok(store) => check_playlist_saves_with_confirmations(
                                &folder, &playlist, &answers, store,
                            ),
                            Err(_) => archivefs_core::launch::multidisc_saves::check_playlist_saves(
                                &folder, &playlist, &answers,
                            ),
                        };
                        (check, answers)
                    });
            let _ = sender.send(found);
            context.request_repaint();
        });
        self.disc_check = Some(DiscCheck::Running(game_id, asked, receiver));
        false
    }

    /// Whether Play waits for the disc-save check or question.
    pub(super) fn play_waits_for_disc_saves(&self) -> bool {
        self.pending_play.is_some()
            && (self.disc_choice.is_some()
                || matches!(self.disc_check, Some(DiscCheck::Running(..))))
    }

    /// Draws the question while one is open, on any page.
    pub(super) fn show_disc_choice(&mut self, context: &egui::Context) {
        let Some(choice) = &mut self.disc_choice else {
            return;
        };
        if let Some(receiver) = &choice.carrying {
            match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Ok(Ok(())) => {
                    let (game, asked) = (choice.game_id, choice.asked);
                    self.disc_choice = None;
                    self.disc_check = Some(DiscCheck::Clear(game, asked));
                    context.request_repaint();
                    return;
                }
                Ok(Err(failure)) => {
                    choice.carrying = None;
                    choice.failure = Some(format!("{failure} Nothing was started."));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    choice.carrying = None;
                    choice.failure = Some("The carry-over stopped. Nothing was started.".into());
                }
            }
        }
        let busy = choice.carrying.is_some();
        let mut pick: Option<FoundSave> = None;
        let mut keep = false;
        let mut later = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("blue_disc_save_choice")).show(context, |ui| {
            ui.set_max_width(640.0);
            ui.heading("Saves of this game under other names");
            let target = choice
                .check
                .target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            ui.label(format!(
                "Play now gives RetroArch every disc of this game as one playlist, so its save is \"{target}\". EmuWiz found saves of this game kept under other names. Choose the progress to keep; EmuWiz will not choose for you. The saves found are never changed. A save EmuWiz replaces is kept first, and you can undo from the Saves page."
            ));
            ui.small(SHARED_SAVE_NOTE);
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(360.0).min_scrolled_height(360.0).show(ui, |ui| {
                if let Some(current) = &choice.check.current {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Keep this one"))
                            .clicked()
                        {
                            keep = true;
                        }
                        ui.label(format!("Playlist save (in use now): {}", describe(current)));
                    });
                }
                for save in &choice.check.offered {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Use this one"))
                            .clicked()
                        {
                            pick = Some(save.clone());
                        }
                        ui.label(format!("{}: {}", save.label, describe(save)));
                    });
                }
            });
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Copying and checking the save…");
                });
            }
            if let Some(failure) = &choice.failure {
                ui.colored_label(ui.visuals().warn_fg_color, failure);
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                later = ui
                    .add_enabled(!busy, egui::Button::new("Not now (start without changing anything)"))
                    .clicked();
                cancel = ui
                    .add_enabled(!busy, egui::Button::new("Cancel (don't start the game)"))
                    .clicked();
            });
        });
        if cancel {
            self.disc_choice = None;
            self.disc_check = None;
            self.pending_play = None;
            self.pending_on_card = false;
            self.play_asked = None;
            self.play_shown_firmware = None;
            return;
        }
        if later || keep {
            if keep && let Err(error) = record_answer(&choice.answers, &choice.check) {
                choice.failure = Some(format!(
                    "Your answer could not be kept ({error}). Nothing was started."
                ));
                return;
            }
            let (game, asked) = (choice.game_id, choice.asked);
            self.disc_choice = None;
            self.disc_check = Some(DiscCheck::Clear(game, asked));
            context.request_repaint();
            return;
        }
        let Some(chosen) = pick else { return };
        let (sender, receiver) = std::sync::mpsc::channel();
        let check = choice.check.clone();
        let answers = choice.answers.clone();
        let game_key = choice.game_key.clone();
        let executables = choice.executables.clone();
        let repaint = context.clone();
        std::thread::spawn(move || {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            let result = CarryRoots::default_roots()
                .map_err(|error| error.to_string())
                .and_then(|roots| {
                    carry_over(
                        &check,
                        &chosen,
                        &roots,
                        &game_key,
                        &archivefs_core::save_snapshots::history::default_closure_observer()
                            .with_executables(executables),
                        now,
                    )
                })
                .and_then(|_| record_answer(&answers, &check));
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        choice.carrying = Some(receiver);
        choice.failure = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of #774 (R3): the carry-over's closure scan is given the
    /// exact RetroArch program of the launch (a native build under any
    /// name) and the chosen AppImage, not only the AppImage.
    #[test]
    fn the_carry_over_knows_the_launchs_own_retroarch_programs() {
        use archivefs_core::emulator_environment::retroarch::{
            ProfileKind, ProfileRef, ProfileScope,
        };
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("ra-nightly-build");
        std::fs::write(&program, b"#!").unwrap();
        let mut request = archivefs_core::launch::RetroArchLaunchRequest {
            launch_choice: None,
            selected_content_path: "/library/Quest (Disc 1).cue".into(),
            expected_platform_id: "PSX".into(),
            expected_game_key: "a".repeat(64),
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "pcsx_rearmed".into(),
            saturn_core_selection: None,
            expected_snapshot_evidence: None,
            expected_appimage_executable: None,
            expected_executable_binding: Some(
                archivefs_core::launch::execution::RetroArchExecutableBinding::capture(
                    program.clone(),
                )
                .unwrap(),
            ),
            expected_configuration_file: None,
        };
        assert_eq!(launch_executables(&request), [program.clone()]);
        let appimage = PathBuf::from("/opt/RA/Custom.AppImage");
        request.expected_appimage_executable = Some(appimage.clone());
        assert_eq!(launch_executables(&request), [program.clone(), appimage]);
        request.expected_appimage_executable = Some(program.clone());
        assert_eq!(launch_executables(&request), [program]);
    }

    fn save(name: &str, size: u64, at: u64) -> FoundSave {
        FoundSave {
            path: PathBuf::from(format!("/saves/{name}")),
            size_bytes: size,
            modified_unix_seconds: Some(at),
            sha256: format!("{name:0>64}"),
            label: if name.contains("Disc") {
                "Disc 1 save".into()
            } else {
                "earlier playlist save".into()
            },
        }
    }

    /// Acceptance A3: with several different saves every one is shown with
    /// its time and size, and nothing is chosen until the person clicks.
    #[test]
    fn several_saves_are_all_shown_and_nothing_is_chosen_for_the_player() {
        let context = egui::Context::default();
        let mut workflows = NativeWorkflows::new(context.clone());
        let check = DiscSaveCheck {
            target: PathBuf::from("/saves/abc.srm"),
            current: Some(save("abc.srm", 131072, 1_790_000_000)),
            offered: vec![
                save("Quest (Disc 1).srm", 131072, 1_780_000_000),
                save("old.srm", 2048, 1_770_000_000),
            ],
        };
        let asked = std::time::Instant::now();
        workflows.disc_choice = Some(DiscChoice {
            game_id: 7,
            asked,
            game_key: "quest".into(),
            check: check.clone(),
            answers: PathBuf::from("/nonexistent/answers.json"),
            executables: Vec::new(),
            carrying: None,
            failure: None,
        });
        // A modal is laid out unseen in its first frame; read the second.
        let _ = context.run(egui::RawInput::default(), |context| {
            workflows.show_disc_choice(context);
        });
        let output = context.run(egui::RawInput::default(), |context| {
            workflows.show_disc_choice(context);
        });
        let mut text = String::new();
        for clipped in &output.shapes {
            if let egui::Shape::Text(shape) = &clipped.shape {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
        }
        for found in check.offered.iter().chain(check.current.iter()) {
            assert!(text.contains(&describe(found)), "{text}");
        }
        assert_eq!(text.matches("Use this one").count(), 2, "{text}");
        assert!(text.contains("Keep this one"));
        assert!(text.contains(SHARED_SAVE_NOTE));
        assert!(text.contains("Not now"));
        // Drawing alone answers nothing and copies nothing.
        let open = workflows.disc_choice.as_ref().expect("still asking");
        assert!(open.carrying.is_none());
        assert!(workflows.disc_check.is_none());
    }
}

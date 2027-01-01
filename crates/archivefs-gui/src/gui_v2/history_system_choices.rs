//! Manual system choices on History (owner 2026-12-04): each system a person
//! chose for a game, newest first, with what it replaced and Preview undo ->
//! Confirm -> Result on this page.
//!
//! Presentation only. The record is the library's existing platform
//! assignment history (`Database::manual_platform_choice_history`); nothing
//! new is stored. Undo is the Review identity page's own action: "remove my
//! choice" when the choice replaced EmuWiz's own result (which then applies
//! again), or choosing the earlier system again when it replaced another
//! choice of the person's. No game file is touched either way.

use archivefs_core::{MANUAL_PLATFORM_SOURCE, ManualPlatformChoice, PackagesPutBack};
use eframe::egui::{self, RichText};
use std::sync::mpsc::{Receiver, TryRecvError};

pub(super) const HEADING: &str = "System choices you made";
const LOOKING: &str = "Looking up your system choices…";
pub(super) const NONE_YET: &str = "You have not chosen a system for any game yourself. When you do, the choice is listed here with its Undo.";
pub(super) const UNDO_NOW: &str = "Undo now";
pub(super) const SUPERSEDED: &str = "Undo is not offered: a later choice or change replaced this one. Undo the newest choice for this game instead.";
pub(super) const REMOVED: &str =
    "This choice was removed (undone or cleared), so there is nothing left to reverse.";
const NOT_LOADED: &str = "Undo is not offered right now: this game is not in the loaded game list. Scan your game folders, then try again.";
const PREVIOUS_NOT_RECORDED: &str = "Undo is not offered: EmuWiz did not write down what this choice replaced, so it cannot put it back safely. Open the game and choose its system there.";
const UNKNOWN_PREVIOUS: &str = "Undo is not offered: the earlier system is not one EmuWiz knows by that name any more. Open the game and choose its system there.";
const SHOWN: usize = 50;

/// What Undo would do for one choice, decided from the record alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reversal {
    /// Remove the choice; EmuWiz's own result applies again.
    Clear,
    /// Choose the earlier system (also the person's own) again.
    ChooseAgain(&'static str),
}

pub(super) fn reversal_of(choice: &ManualPlatformChoice) -> Result<Reversal, &'static str> {
    if !choice.is_current {
        return Err(SUPERSEDED);
    }
    if !choice.previous_recorded {
        return Err(PREVIOUS_NOT_RECORDED);
    }
    match &choice.previous {
        Some((platform, source)) if source == MANUAL_PLATFORM_SOURCE => {
            archivefs_core::platform::canonical_ids()
                .iter()
                .copied()
                .find(|id| {
                    *id == platform.as_str()
                        || archivefs_core::platform::display_name_for(id) == platform.as_str()
                })
                .map(Reversal::ChooseAgain)
                .ok_or(UNKNOWN_PREVIOUS)
        }
        _ => Ok(Reversal::Clear),
    }
}

fn name_of(platform: &str) -> &str {
    archivefs_core::platform::display_name_for(platform)
}

fn was(choice: &ManualPlatformChoice) -> String {
    if !choice.previous_recorded {
        return "Before: not recorded".into();
    }
    match &choice.previous {
        Some((platform, source)) if source == MANUAL_PLATFORM_SOURCE => {
            format!("Before: {} (also your choice)", name_of(platform))
        }
        Some((platform, _)) => format!("Before: {} (EmuWiz's own result)", name_of(platform)),
        None => "Before: no system".into(),
    }
}

fn file_name(choice: &ManualPlatformChoice) -> String {
    choice
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| choice.path.display().to_string())
}

/// Said once, when packages were put back.
pub(super) fn put_back_note(packages: usize) -> String {
    format!(
        "{} put back under the system of {}: an earlier EmuWiz had filed {} by what is inside. No file was moved. History lists {}, with Undo.",
        if packages == 1 {
            "1 PlayStation package was".to_string()
        } else {
            format!("{packages} PlayStation packages were")
        },
        if packages == 1 {
            "its folder"
        } else {
            "their folders"
        },
        if packages == 1 { "it" } else { "them" },
        if packages == 1 { "it" } else { "them" },
    )
}

/// What the library says of both lists.
type Read = (Vec<ManualPlatformChoice>, Option<PackagesPutBack>);

#[derive(Default)]
pub(super) struct State {
    rows: Vec<ManualPlatformChoice>,
    put_back: Option<PackagesPutBack>,
    /// The Undo of the packages is being asked about, or runs.
    put_back_asked: bool,
    taking_back: Option<Receiver<Result<usize, String>>>,
    taken_back: Option<String>,
    loaded: bool,
    loading: Option<Receiver<Result<Read, String>>>,
    error: Option<String>,
    was_busy: bool,
    /// (game, time of the choice) whose Undo preview is open.
    preview: Option<(i64, String)>,
    /// Why the last Undo did not start.
    notice: Option<&'static str>,
}

impl State {
    #[cfg(test)]
    pub(super) fn rows_for_tests(&mut self, rows: Vec<ManualPlatformChoice>) {
        self.rows = rows;
        self.loaded = true;
    }

    /// The library changed: read it again when History is shown.
    pub(super) fn read_again(&mut self) {
        self.loaded = false;
    }

    fn start_load(&mut self, context: &egui::Context) {
        // Tests never open the person's own library.
        if cfg!(test) || self.loading.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let result = archivefs_core::default_database_path()
                .and_then(archivefs_core::Database::open_or_create)
                .and_then(|database| {
                    Ok((
                        database.manual_platform_choice_history(SHOWN)?,
                        database.packages_put_back()?,
                    ))
                })
                .map_err(|error| error.to_string());
            let _ = tx.send(result);
            context.request_repaint();
        });
        self.loading = Some(rx);
    }

    fn poll(&mut self) {
        let Some(rx) = &self.loading else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((rows, put_back))) => {
                self.rows = rows;
                self.put_back = put_back;
                self.error = None;
                self.loading = None;
            }
            Ok(Err(error)) => {
                self.error = Some(error);
                self.loading = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.loading = None,
        }
    }

    /// Whether the packages have just been taken back.
    fn poll_taking_back(&mut self) -> bool {
        let Some(rx) = &self.taking_back else {
            return false;
        };
        let done = match rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(done) => done,
            Err(TryRecvError::Disconnected) => Err("it was interrupted".into()),
        };
        self.taking_back = None;
        self.put_back_asked = false;
        self.taken_back = Some(match done {
            Ok(packages) => format!(
                "Undone: {packages} package{} under the earlier system again.",
                if packages == 1 { " is" } else { "s are" }
            ),
            Err(why) => format!("Undo did not work, nothing was changed: {why}"),
        });
        true
    }

    fn take_back(&mut self, context: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let result = archivefs_core::default_database_path()
                .and_then(archivefs_core::Database::open_or_create)
                .and_then(|mut database| database.undo_packages_put_back())
                .map_err(|error| error.to_string());
            let _ = tx.send(result);
            context.request_repaint();
        });
        self.taking_back = Some(rx);
    }

    /// The one entry of the packages put back.
    fn show_put_back(&mut self, ui: &mut egui::Ui, busy: bool) {
        if let Some(said) = &self.taken_back {
            ui.label(said);
        }
        let Some(found) = self.put_back.clone() else {
            return;
        };
        let mut take_back = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!(
                "PlayStation packages put back under the system of their folders ({})",
                found.back.len()
            ));
            if !found.at.is_empty() {
                ui.label(format!("Completed · {}", found.at));
            }
            ui.label("An earlier EmuWiz had filed them by what is inside. Only the system in the library changed: no file was moved, and the games keep their records.");
            package_list(ui, "Packages put back", &found.back, |one| {
                format!("{} (was {})", name_of(&one.folder_system), name_of(&one.header_system))
            });
            if !found.left.is_empty() {
                ui.label(format!(
                    "{} left as {}: the system may have been chosen by you.",
                    found.left.len(),
                    if found.left.len() == 1 { "it is" } else { "they are" }
                ));
                package_list(ui, "Packages left as they are", &found.left, |one| {
                    name_of(&one.header_system).to_string()
                });
            }
            if found.back.is_empty() {
                return;
            }
            if self.taking_back.is_some() {
                ui.label("Taking it back…");
            } else if !self.put_back_asked {
                if ui.button(RichText::new("Preview undo").strong()).clicked() {
                    self.put_back_asked = true;
                }
            } else {
                ui.strong("Undo preview - nothing has been changed");
                ui.label("Undo would: file these packages under the system their contents name again. EmuWiz then leaves them there. No file is changed or moved.");
                ui.horizontal(|ui| {
                    take_back = ui
                        .add_enabled(!busy, egui::Button::new(UNDO_NOW))
                        .on_disabled_hover_text("The library is being read or changed just now.")
                        .clicked();
                    if ui.button("Keep it").clicked() {
                        self.put_back_asked = false;
                    }
                });
            }
        });
        if take_back {
            self.take_back(ui.ctx());
        }
    }
}

fn package_list(
    ui: &mut egui::Ui,
    title: &str,
    packages: &[archivefs_core::PutBackPackage],
    words: impl Fn(&archivefs_core::PutBackPackage) -> String,
) {
    egui::CollapsingHeader::new(title)
        .id_salt(title)
        .show(ui, |ui| {
            for one in packages {
                let name = one.path.file_name().unwrap_or(one.path.as_os_str());
                ui.label(format!("{}: {}", name.to_string_lossy(), words(one)))
                    .on_hover_text(one.path.display().to_string());
            }
        });
}

/// The packages put back, above the list of operations: that one can be many
/// screens long, and the notice points here.
pub(super) fn show_put_back(ui: &mut egui::Ui, app: &mut super::App) {
    let busy =
        app.review.assign_job.is_some() || app.load_job.is_some() || app.catalogue_being_changed();
    let mut state = std::mem::take(&mut app.review.history_choices);
    let taken_back = state.poll_taking_back();
    state.poll();
    if !state.loaded || taken_back {
        state.loaded = true;
        state.start_load(ui.ctx());
    }
    state.show_put_back(ui, busy);
    app.review.history_choices = state;
    if taken_back {
        app.packages_notice = None;
        app.library_reload_wanted = true;
    }
}

pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App) {
    let busy = app.review.assign_job.is_some();
    let mut state = std::mem::take(&mut app.review.history_choices);
    state.poll();
    let finished = state.was_busy && !busy;
    state.was_busy = busy;
    let mut reload = !state.loaded || finished;
    if finished {
        state.preview = None;
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(HEADING);
        if ui.button("Refresh system choices").clicked() {
            reload = true;
        }
    });
    if reload {
        state.loaded = true;
        state.start_load(ui.ctx());
    }
    if let Some(error) = &state.error {
        ui.label(format!("The list could not be read: {error}"));
    }
    if let Some(notice) = state.notice {
        ui.colored_label(ui.visuals().warn_fg_color, notice);
    }
    if state.rows.is_empty() && state.error.is_none() {
        // A line either way, so the buttons below keep their identity.
        ui.label(if state.loading.is_some() {
            LOOKING
        } else {
            NONE_YET
        });
    }

    let mut open_preview = None;
    let mut close_preview = false;
    let mut undo = None;
    for (index, choice) in state.rows.iter().enumerate() {
        let key = (choice.archive_id, choice.assigned_at.clone());
        // Newest first: a newer choice for the same game replaced this one;
        // with none, the choice was simply removed.
        let replaced = state.rows[..index]
            .iter()
            .any(|newer| newer.archive_id == choice.archive_id);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!(
                "Chose {} for {}",
                name_of(&choice.platform),
                file_name(choice)
            ));
            ui.label(format!("Completed · {}", choice.assigned_at));
            ui.label(was(choice));
            ui.label(format!("Where: {}", choice.path.display()));
            let reversal = match reversal_of(choice) {
                Ok(reversal) => reversal,
                Err(reason) => {
                    ui.label(if reason == SUPERSEDED && !replaced {
                        REMOVED
                    } else {
                        reason
                    });
                    return;
                }
            };
            if state.preview.as_ref() != Some(&key) {
                ui.label("Undo available");
                if ui.button(RichText::new("Preview undo").strong()).clicked() {
                    open_preview = Some(key.clone());
                }
                return;
            }
            ui.strong("Undo preview - nothing has been changed");
            ui.label(match reversal {
                Reversal::Clear => match &choice.previous {
                    Some((platform, _)) => format!(
                        "Undo would: remove your choice, so EmuWiz's own result ({}) applies again.",
                        name_of(platform)
                    ),
                    None => "Undo would: remove your choice. The game has no system again until EmuWiz identifies it.".into(),
                },
                Reversal::ChooseAgain(platform) => format!(
                    "Undo would: put your earlier choice ({}) back.",
                    name_of(platform)
                ),
            });
            ui.label("Your game file is not changed or moved.");
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new(UNDO_NOW))
                    .on_disabled_hover_text("Another system choice is still being saved.")
                    .clicked()
                {
                    undo = Some((choice.archive_id, reversal));
                }
                if ui.button("Keep it").clicked() {
                    close_preview = true;
                }
            });
        });
    }
    if close_preview {
        state.preview = None;
    }
    if let Some(key) = open_preview {
        state.preview = Some(key);
        state.notice = None;
    }
    if let Some((id, reversal)) = undo {
        if app.library.game(id).is_none() {
            state.notice = Some(NOT_LOADED);
        } else {
            state.notice = None;
            match reversal {
                Reversal::Clear => app.start_system_clear(id),
                Reversal::ChooseAgain(platform) => app.start_system_assignment(id, platform),
            }
        }
    }
    app.review.history_choices = state;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::routes::{Route, Section};
    use crate::gui_v2::tests;

    fn choice(current: bool, previous: Option<(&str, &str)>) -> ManualPlatformChoice {
        ManualPlatformChoice {
            archive_id: 7,
            path: "/games/nes/Example Game.gbc".into(),
            platform: "gbc".into(),
            assigned_at: "2026-12-04T09:00:00Z".into(),
            is_current: current,
            previous: previous.map(|(platform, source)| (platform.into(), source.into())),
            previous_recorded: true,
        }
    }

    #[test]
    fn undo_follows_what_the_choice_replaced() {
        // It replaced EmuWiz's own result, or nothing: remove the choice.
        assert_eq!(
            reversal_of(&choice(true, Some(("nes", "folder_alias")))),
            Ok(Reversal::Clear)
        );
        assert_eq!(reversal_of(&choice(true, None)), Ok(Reversal::Clear));
        // It replaced another choice of the person's: choose that again.
        // Recorded by its id or by its display name.
        let known = archivefs_core::platform::canonical_ids()[0];
        assert_eq!(
            reversal_of(&choice(true, Some((known, MANUAL_PLATFORM_SOURCE)))),
            Ok(Reversal::ChooseAgain(known))
        );
        assert_eq!(
            reversal_of(&choice(
                true,
                Some((
                    archivefs_core::platform::display_name_for(known),
                    MANUAL_PLATFORM_SOURCE
                ))
            )),
            Ok(Reversal::ChooseAgain(known))
        );
        // An earlier choice no system matches, or a superseded row: no Undo.
        assert_eq!(
            reversal_of(&choice(
                true,
                Some(("not-a-system", MANUAL_PLATFORM_SOURCE))
            )),
            Err(UNKNOWN_PREVIOUS)
        );
        assert_eq!(
            reversal_of(&choice(false, Some(("nes", "folder_alias")))),
            Err(SUPERSEDED)
        );
    }

    // Codex P2 on #779: a choice whose earlier assignment was not written down
    // gets no Undo (a wrong "choose that again" or "remove" is worse).
    #[test]
    fn a_choice_that_did_not_record_what_it_replaced_offers_no_undo() {
        let unrecorded = ManualPlatformChoice {
            previous_recorded: false,
            ..choice(true, Some(("nes", "folder_alias")))
        };
        assert_eq!(reversal_of(&unrecorded), Err(PREVIOUS_NOT_RECORDED));
        assert_eq!(was(&unrecorded), "Before: not recorded");
    }

    #[test]
    fn history_lists_the_packages_put_back_and_asks_before_undo() {
        let context = egui::Context::default();
        let mut app = tests::fixture(&context);
        let package = |name: &str| archivefs_core::PutBackPackage {
            archive_id: 1,
            path: format!("/games/ps3/{name}.pkg").into(),
            folder_system: "PS3".into(),
            header_system: "PSP".into(),
        };
        app.review.history_choices.rows_for_tests(Vec::new());
        app.review.history_choices.put_back = Some(PackagesPutBack {
            at: "2027-01-01T21:00:00Z".into(),
            back: vec![package("One"), package("Two")],
            left: vec![package("Three")],
        });
        app.go(Route::Section(Section::History));
        let output = tests::frame(&context, &mut app, [1290.0, 3000.0]);
        for wanted in [
            "put back under the system of their folders (2)",
            "1 left as it is",
            "Preview undo",
        ] {
            assert!(
                tests::page_reachability::visible_text(&output, wanted),
                "{wanted}"
            );
        }
        assert!(!tests::page_reachability::visible_text(&output, UNDO_NOW));
        app.review.history_choices.put_back_asked = true;
        let output = tests::frame(&context, &mut app, [1290.0, 3000.0]);
        assert!(tests::page_reachability::visible_text(&output, UNDO_NOW));
        assert!(put_back_note(1).starts_with("1 PlayStation package was put back"));
    }

    #[test]
    fn the_notice_of_the_packages_opens_history_and_can_be_hidden() {
        let context = egui::Context::default();
        let mut app = tests::fixture(&context);
        app.packages_notice = Some(65);
        app.go(Route::Section(Section::Home));
        let output = tests::frame(&context, &mut app, [1290.0, 3000.0]);
        for wanted in [
            "65 PlayStation packages were put back",
            "Show in History",
            "Hide",
        ] {
            assert!(
                tests::page_reachability::visible_text(&output, wanted),
                "{wanted}"
            );
        }
    }

    #[test]
    fn history_lists_system_choices_and_explains_one_it_cannot_undo() {
        let context = egui::Context::default();
        let mut app = tests::fixture(&context);
        app.review.history_choices.rows_for_tests(vec![
            choice(true, Some(("nes", "folder_alias"))),
            ManualPlatformChoice {
                assigned_at: "2026-12-03T09:00:00Z".into(),
                ..choice(false, None)
            },
        ]);
        app.go(Route::Section(Section::History));
        let output = tests::frame(&context, &mut app, [1290.0, 3000.0]);
        for wanted in [HEADING, "Example Game.gbc", "Preview undo", SUPERSEDED] {
            // The older row has a newer choice above it for the same game.
            assert!(
                tests::page_reachability::visible_text(&output, wanted),
                "{wanted}"
            );
        }
        // Nothing starts without the preview and the confirm.
        assert!(app.review.assign_job.is_none());
        assert!(!tests::page_reachability::visible_text(&output, UNDO_NOW));
        app.review.history_choices.preview = Some((7, "2026-12-04T09:00:00Z".into()));
        let output = tests::frame(&context, &mut app, [1290.0, 3000.0]);
        assert!(tests::page_reachability::visible_text(&output, UNDO_NOW));
        assert!(app.review.assign_job.is_none());
    }
}

//! Save restores on History (owner 2026-12-04): the restores EmuWiz made of a
//! single save file, newest first, each with Preview undo -> Confirm ->
//! Result on this page.
//!
//! Presentation only. The list is Core's own receipt reader
//! (`list_single_file_restore_receipts`), "can this still be undone" is the
//! Saves page's own check (`single_file_restore::undoable_receipt`), and Undo
//! is the Saves page's own job (`single_file_restore::Job::Undo`), which
//! re-proves the emulator is closed at the moment it writes. Nothing here
//! writes a save.

use super::save_snapshots::{SnapshotTarget, format_unix_seconds};
use super::single_file_restore::{Job, undoable_receipt};
use archivefs_core::persistent_state_inventory::StateEmulator;
use archivefs_core::save_snapshots::{
    SaveLocation, SaveProvenance, SaveRestoreReceipt, list_single_file_restore_receipts,
};
use eframe::egui::{self, RichText};

pub(super) const HEADING: &str = "Save restores";
pub(super) const NONE_YET: &str = "No save has been restored yet. When you restore a save from a backup, it is listed here with its Undo.";
pub(super) const UNDO_NOW: &str = "Undo now";
const CHANGED: &str = "Undo is not offered: the save has changed since this restore (it was played, edited or restored again), so putting the earlier save back could lose newer progress. Nothing was changed.";
const NOT_ELIGIBLE: &str =
    "Undo is not offered: this restore recorded no earlier save that can safely be put back.";
const UNKNOWN_EMULATOR: &str = "Undo is not offered here: EmuWiz cannot tell which emulator must be closed for this save. Open the game's Saves page to undo it.";

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    receipts: Vec<SaveRestoreReceipt>,
    loaded: bool,
    /// The restore job seen running last frame, to reload when it ends.
    was_busy: bool,
    /// Receipt whose Undo preview is open, and what the check found.
    preview: Option<(String, Result<Box<SaveRestoreReceipt>, &'static str>)>,
    /// Damaged restore records the person set aside, and the last result of
    /// putting one back.
    set_aside: Vec<std::path::PathBuf>,
    put_back: Option<(bool, String)>,
}

impl State {
    #[cfg(test)]
    pub(super) fn receipts_for_tests(&mut self, receipts: Vec<SaveRestoreReceipt>) {
        self.receipts = receipts;
        self.loaded = true;
    }
}

/// The emulator whose closure Undo must prove, from the receipt's own record.
pub(super) fn emulator_of(receipt: &SaveRestoreReceipt) -> Option<StateEmulator> {
    let name = receipt.target_binding.emulator.as_deref()?;
    [
        StateEmulator::RetroArch,
        StateEmulator::Snes9x,
        StateEmulator::FsUae,
    ]
    .into_iter()
    .find(|emulator| name.eq_ignore_ascii_case(emulator.as_str()))
}

/// The Undo target the Saves page's job needs. Undo reads only the emulator
/// and the receipt; the location is carried for the result message.
fn target_of(receipt: &SaveRestoreReceipt, emulator: StateEmulator) -> SnapshotTarget {
    let binding = &receipt.target_binding;
    SnapshotTarget {
        location: SaveLocation {
            path: binding.target_path.clone(),
            emulator: binding.emulator.clone(),
            profile: binding.profile.clone(),
            artifact_type: binding.artifact_type,
            provenance: SaveProvenance::ConfiguredPath,
        },
        emulator,
        game_identity: binding.game_identity.clone().unwrap_or_default(),
        platform: String::new(),
        owner_unproven: false,
    }
}

fn file_name(receipt: &SaveRestoreReceipt) -> String {
    let path = &receipt.target_binding.target_path;
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App) {
    let Some(dirs) = app.saves_states.single_file.dirs() else {
        return;
    };
    let busy = app.saves_states.single_file.job.is_some();
    let mut state = std::mem::take(&mut app.saves_states.history_restores);
    let finished = state.was_busy && !busy;
    state.was_busy = busy;
    let mut reload = !state.loaded || finished;

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(HEADING);
        if ui.button("Refresh save restores").clicked() {
            reload = true;
        }
    });
    if reload {
        // A small local folder of EmuWiz's own receipts; no save is read.
        state.receipts = list_single_file_restore_receipts(&dirs.receipt_root, &dirs.backup_root);
        state
            .receipts
            .sort_by_key(|receipt| std::cmp::Reverse(receipt.applied_unix_seconds));
        state.set_aside =
            archivefs_core::save_snapshots::set_aside_restore_records(&dirs.receipt_root);
        state.loaded = true;
        if finished {
            state.preview = None;
        }
    }
    if state.receipts.is_empty() {
        ui.label(NONE_YET);
    }

    let mut preview_request = None;
    let mut undo_request = None;
    let mut close_preview = false;
    for receipt in &state.receipts {
        let id = &receipt.transaction_id;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!("Restored a save · {}", file_name(receipt)));
            ui.label(format!(
                "Completed · {}",
                format_unix_seconds(receipt.applied_unix_seconds)
            ));
            if let Some(game) = receipt
                .target_binding
                .game_identity
                .as_deref()
                .filter(|game| !game.is_empty())
            {
                ui.label(format!("Game: {game}"));
            }
            ui.label(format!(
                "Where: {}",
                receipt.target_binding.target_path.display()
            ));
            // The result of the last Undo of this save, as the Saves page words it.
            if let Some((path, ok, message)) = &app.saves_states.single_file.feedback
                && path == &receipt.target_binding.target_path
                // A failed attempt is stale once the Undo was finished later:
                // the receipt then no longer offers an Undo.
                && (*ok || receipt.rollback_eligible)
            {
                ui.strong(if *ok {
                    "Latest Undo attempt · Finished"
                } else {
                    "Latest Undo attempt · Needs attention"
                });
                ui.label(message);
            }
            if !receipt.rollback_eligible {
                ui.label(NOT_ELIGIBLE);
                return;
            }
            match state.preview.as_ref().filter(|(open, _)| open == id) {
                None => {
                    if ui.button(RichText::new("Preview undo").strong()).clicked() {
                        preview_request = Some(receipt.clone());
                    }
                }
                Some((_, Err(reason))) => {
                    ui.label(*reason);
                }
                Some((_, Ok(checked))) => {
                    ui.strong("Undo preview - nothing has been changed");
                    ui.label(format!(
                        "Undo would: put back the save you had before this restore ({}).",
                        file_name(receipt)
                    ));
                    ui.label("Safety check: the save still holds exactly what this restore wrote. The emulator must be closed; EmuWiz checks that again at the moment it writes, and refuses if it cannot.");
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new(UNDO_NOW))
                            .on_disabled_hover_text("Another save restore or Undo is still running.")
                            .clicked()
                        {
                            undo_request = Some(checked.clone());
                        }
                        if ui.button("Keep it").clicked() {
                            close_preview = true;
                        }
                    });
                }
            }
        });
    }

    if close_preview {
        state.preview = None;
    }
    if let Some(receipt) = preview_request {
        let found = if emulator_of(&receipt).is_none() {
            Err(UNKNOWN_EMULATOR)
        } else {
            // One local save file is read to prove it is unchanged.
            undoable_receipt(
                &dirs.receipt_root,
                &dirs.backup_root,
                &receipt.target_binding.target_path,
            )
            .filter(|newest| newest.transaction_id == receipt.transaction_id)
            .ok_or(CHANGED)
        };
        state.preview = Some((receipt.transaction_id.clone(), found));
    }
    set_aside_section(ui, &mut state);
    app.saves_states.history_restores = state;
    if let Some(receipt) = undo_request
        && let Some(emulator) = emulator_of(&receipt)
    {
        let target = target_of(&receipt, emulator);
        app.start_single_file_restore(
            "Undoing a save restore",
            Job::Undo {
                receipt,
                target: Box::new(target),
            },
        );
    }
}

pub(super) const SET_ASIDE_HEADING: &str = "Damaged restore records set aside";
pub(super) const PUT_BACK: &str = "Put it back";

/// The damaged restore records the person set aside from a Saves page (owner
/// 2026-12-24): each is kept, named, and can be put back where it was (never
/// over a file). Nothing here deletes anything.
fn set_aside_section(ui: &mut egui::Ui, state: &mut State) {
    if state.set_aside.is_empty() && state.put_back.is_none() {
        return;
    }
    ui.add_space(6.0);
    ui.strong(SET_ASIDE_HEADING);
    if let Some((ok, message)) = &state.put_back {
        let color = if *ok {
            crate::ui::theme::success(ui)
        } else {
            crate::ui::theme::warning(ui)
        };
        ui.colored_label(color, message);
    }
    let mut put_back = None;
    for kept in &state.set_aside {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(format!("Kept: {}", kept.display()));
            ui.label(
                "Undo of a restore it could belong to is judged without it while it is set aside.",
            );
            if ui.button(PUT_BACK).clicked() {
                put_back = Some(kept.clone());
            }
        });
    }
    if let Some(kept) = put_back {
        state.put_back = Some(
            match archivefs_core::save_snapshots::put_back_restore_record(&kept) {
                Ok(to) => (
                    true,
                    format!("Put back as {}. Nothing was deleted.", to.display()),
                ),
                Err(why) => (false, why),
            },
        );
        state.loaded = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::routes::{Route, Section};
    use crate::gui_v2::single_file_restore::Dirs;
    use crate::gui_v2::tests;
    use archivefs_core::save_snapshots::{
        SaveArtifactType, SaveQuiescenceRequirement, SaveTargetBinding,
    };

    fn receipt(dir: &std::path::Path, emulator: &str, eligible: bool) -> SaveRestoreReceipt {
        SaveRestoreReceipt {
            transaction_id: format!("restore-{emulator}-{eligible}"),
            snapshot_id: "snapshot".into(),
            snapshot_sha256: "00".repeat(32),
            target_binding: SaveTargetBinding {
                target_path: dir.join("Example Game.srm"),
                artifact_type: SaveArtifactType::Sram,
                emulator: Some(emulator.into()),
                profile: None,
                game_identity: Some("Example Game".into()),
                snapshot_id: "snapshot".into(),
            },
            pre_restore_target_sha256: None,
            backup_snapshot_id: None,
            backup_snapshot_path: None,
            post_restore_expected_sha256: "11".repeat(32),
            post_restore_actual_sha256: "11".repeat(32),
            quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
            applied_unix_seconds: 1_796_376_000,
            target_was_missing: false,
            post_restore_identity: None,
            rollback_eligible: eligible,
            receipt_path: dir.join("receipt.json"),
        }
    }

    #[test]
    fn the_emulator_comes_only_from_the_receipt() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            emulator_of(&receipt(dir.path(), "retroarch", true)),
            Some(StateEmulator::RetroArch)
        );
        assert_eq!(
            emulator_of(&receipt(dir.path(), "Snes9x", true)),
            Some(StateEmulator::Snes9x)
        );
        assert_eq!(emulator_of(&receipt(dir.path(), "Mystery", true)), None);
    }

    /// History lists a save restore with its game, time and place, offers
    /// Preview undo only where Undo can work, and says why where it cannot.
    #[test]
    fn history_lists_save_restores_and_explains_an_undo_it_cannot_offer() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = tests::fixture(&context);
        app.saves_states.single_file.dirs_for_tests(Some(Dirs {
            backup_root: dir.path().join("backups"),
            receipt_root: dir.path().join("receipts"),
            record_root: dir.path().join("records"),
        }));
        app.saves_states
            .history_restores
            .receipts_for_tests(vec![receipt(dir.path(), "RetroArch", false)]);
        app.go(Route::Section(Section::History));
        let output = tests::frame(&context, &mut app, [1290.0, 2400.0]);
        for wanted in [
            HEADING,
            "Example Game.srm",
            "Game: Example Game",
            NOT_ELIGIBLE,
        ] {
            assert!(
                tests::page_reachability::visible_text(&output, wanted),
                "{wanted}"
            );
        }
        assert!(!tests::page_reachability::visible_text(
            &output,
            "Preview undo"
        ));

        // An eligible restore whose save has changed since is refused at the
        // preview, before any Undo can be confirmed.
        let eligible = receipt(dir.path(), "RetroArch", true);
        app.saves_states
            .history_restores
            .receipts_for_tests(vec![eligible.clone()]);
        let output = tests::frame(&context, &mut app, [1290.0, 2400.0]);
        assert!(tests::page_reachability::visible_text(
            &output,
            "Preview undo"
        ));
        app.saves_states.history_restores.preview =
            Some((eligible.transaction_id.clone(), Err(CHANGED)));
        let output = tests::frame(&context, &mut app, [1290.0, 2400.0]);
        assert!(tests::page_reachability::visible_text(&output, CHANGED));
        assert!(!tests::page_reachability::visible_text(&output, UNDO_NOW));
        assert!(app.saves_states.single_file.job.is_none());
    }
}

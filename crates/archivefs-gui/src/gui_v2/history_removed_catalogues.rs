//! Catalogues that were taken off the list, on History: Preview
//! undo -> Undo now -> what it did.
//!
//! Presentation only. The record is in the catalogue list's own file, written
//! with the removal (`dat::sources::removed`). Undo puts the entries back
//! as they were and leaves every catalogue added since as it is. No catalogue
//! file is touched either way.

use archivefs_core::dat::sources::removed::{REMOVALS_KEPT, Removal};
use eframe::egui::{self, RichText};

pub(super) const HEADING: &str = "Catalogues you took off the list";
const NAMED: usize = 10;

#[derive(Default)]
pub(super) struct State {
    /// The removal whose Undo preview is open.
    preview: Option<String>,
}

fn entries(count: usize) -> String {
    if count == 1 {
        "1 catalogue".into()
    } else {
        format!("{count} catalogues")
    }
}

/// Draws the removals; returns the one to undo.
pub(super) fn rows(
    ui: &mut egui::Ui,
    state: &mut State,
    removals: &[Removal],
    busy: bool,
) -> Option<String> {
    let mut undo = None;
    for one in removals {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let count = entries(one.names.len() + one.in_list_again.len());
            ui.strong(if one.is_replacement() {
                format!("Replaced {count} by newer ones")
            } else {
                format!("Took {count} off the catalogue list")
            });
            ui.label(format!(
                "Completed \u{b7} {}",
                crate::dat_sources_page::format_unix_timestamp(one.unix_seconds)
            ));
            let folder = one.folder.display();
            ui.label(if one.is_replacement() {
                format!("The newer ones came from: {folder}")
            } else {
                format!("They were in: {folder}")
            });
            if one.names.is_empty() {
                ui.label("There is nothing left to undo: the same catalogues are in your list again.");
                return;
            }
            if state.preview.as_ref() != Some(&one.batch) {
                ui.label("Undo available");
                if ui.button(RichText::new("Preview undo").strong()).clicked() {
                    state.preview = Some(one.batch.clone());
                }
                return;
            }
            ui.strong("Undo preview - nothing has been changed");
            let state_then = match one.switched_on {
                0 => "switched off as before".to_string(),
                on if on == one.names.len() => "switched on as before".into(),
                on => format!("{on} of them switched on, as before"),
            };
            let count = entries(one.names.len());
            ui.label(if one.is_replacement() {
                format!("Undo would: use the earlier version of {count} again, {state_then}. Catalogues you added since stay as they are.")
            } else {
                format!("Undo would: put {count} back in the list, {state_then}. Catalogues you added since stay as they are.")
            });
            for name in one.names.iter().take(NAMED) {
                ui.label(name);
            }
            if one.names.len() > NAMED {
                ui.label(format!("And {} more.", one.names.len() - NAMED));
            }
            if !one.in_list_again.is_empty() {
                ui.label(format!(
                    "{} not put back, because the same catalogue is in your list again.",
                    entries(one.in_list_again.len())
                ));
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Undo now"))
                    .on_disabled_hover_text("Other catalogue work is still running.")
                    .clicked()
                {
                    undo = Some(one.batch.clone());
                    state.preview = None;
                }
                if ui.button("Keep it as it is").clicked() {
                    state.preview = None;
                }
            });
        });
    }
    undo
}

pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App) {
    let context = ui.ctx().clone();
    let workflows = app
        .native_workflows
        .get_or_insert_with(|| Box::new(super::native_workflows::NativeWorkflows::new(context)));
    let Some(page) = workflows.dat_page() else {
        return;
    };
    let removals = page.removals();
    if removals.is_empty() && page.status_said().is_none() {
        return;
    }
    ui.separator();
    ui.strong(HEADING);
    if let Some(said) = page.status_said() {
        ui.label(said);
    }
    if let Some(oldest) = page.removal_that_must_go() {
        ui.label(format!(
            "The last {REMOVALS_KEPT} are kept. The next one you make replaces the oldest, from {}.",
            oldest.folder.display()
        ));
    }
    if let Some(batch) = rows(
        ui,
        &mut app.review.removed_catalogues,
        &removals,
        page.is_busy(),
    ) {
        page.undo_removal(&batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_is_listed_with_its_preview_before_anything_is_undone() {
        let removal = Removal {
            batch: "one".into(),
            unix_seconds: 1_700_000_000,
            folder: "/mnt/Pack".into(),
            names: vec!["Acorn Atom".into()],
            switched_on: 0,
            in_list_again: vec!["Acorn BBC".into()],
        };
        let mut state = State::default();
        let draw = |state: &mut State| {
            let mut undo = None;
            let output = egui::Context::default().run(egui::RawInput::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    undo = rows(ui, state, std::slice::from_ref(&removal), false);
                });
            });
            assert_eq!(undo, None);
            output
        };
        let seen = crate::gui_v2::tests::text(&draw(&mut state)).join("\n");
        assert!(seen.contains("Took 2 catalogues off"), "{seen}");
        assert!(seen.contains("Preview undo"), "{seen}");
        assert!(!seen.contains("Undo now"), "{seen}");
        state.preview = Some("one".into());
        let seen = crate::gui_v2::tests::text(&draw(&mut state)).join("\n");
        assert!(seen.contains("switched off as before"), "{seen}");
        assert!(seen.contains("Acorn Atom"), "{seen}");
        assert!(seen.contains("Undo now"), "{seen}");
    }
}

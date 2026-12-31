//! The way into "Clean Up Library" for the whole program, and its part of
//! History. The window itself is [`super::cleanup_folders_ui`]. Clean-ups made
//! before that window combined records on their own: their Undo is here, with
//! what it did. Only library records ever change: game files and saves are
//! never written, moved or deleted.
use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::library_cleanup::{self as backend, CleanupReceipt};
use eframe::egui;

use super::browse_play::thousands;

enum Stage {
    Closed,
    Undoing,
    Undone(usize),
    Failed(String),
}

struct State {
    stage: Stage,
    job: Option<Receiver<Result<usize, String>>>,
    reload: bool,
}

thread_local! {
    /// The Undo of an earlier clean-up. Only the interface thread uses it.
    static STATE: RefCell<State> = const {
        RefCell::new(State {
            stage: Stage::Closed,
            job: None,
            reload: false,
        })
    };
}

/// Whether the window is showing (its sidebar entry is lit meanwhile).
pub(super) fn is_open() -> bool {
    STATE.with_borrow(|state| !matches!(state.stage, Stage::Closed))
        || super::cleanup_folders_ui::is_open()
}

/// Whether Clean Up is reading or changing the library now: a person's own
/// work.
pub(super) fn working() -> bool {
    undoing() || super::cleanup_folders_ui::working()
}

/// Whether Clean Up, or an Undo of it, is changing the library now.
pub(super) fn changing() -> bool {
    undoing() || super::cleanup_folders_ui::changing()
}

fn undoing() -> bool {
    STATE.with_borrow(|state| state.job.is_some())
}

/// What the status bar and Activity say meanwhile.
pub(super) fn work_line() -> Option<&'static str> {
    if undoing() {
        return Some("Undoing a library clean-up");
    }
    super::cleanup_folders_ui::work_line()
}

/// Closes the window when the person goes to another page from it, never while
/// it is changing the library.
pub(super) fn close() {
    STATE.with_borrow_mut(|state| {
        if state.job.is_none() {
            state.stage = Stage::Closed;
        }
    });
    super::cleanup_folders_ui::close();
}

/// Closed again for the next test on the same thread.
#[cfg(test)]
pub(super) fn reset() {
    STATE.with_borrow_mut(|state| state.stage = Stage::Closed);
    super::cleanup_folders_ui::reset();
}

/// Whether the Clean Up Library button may be shown at all.
pub(super) fn available() -> bool {
    backend::cleanup_available()
}

/// Opens Clean Up Library. The sidebar and the Library's button come here.
pub(super) fn open(ctx: &egui::Context) {
    if available() && !is_open() {
        super::cleanup_folders_ui::open(ctx);
    }
}

fn database_path() -> Result<std::path::PathBuf, String> {
    archivefs_core::default_database_path().map_err(|e| e.to_string())
}

fn undo(state: &mut State, ctx: &egui::Context, receipt: CleanupReceipt) {
    let (send, receive) = channel();
    state.stage = Stage::Undoing;
    state.job = Some(receive);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let result = (|| {
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::undo_cleanup(&mut db, &receipt, &AtomicBool::new(false))
                .map_err(|e| e.to_string())
        })();
        let _ = send.send(result);
        ctx.request_repaint();
    });
}

fn poll(state: &mut State) {
    use std::sync::mpsc::TryRecvError;
    let Some(job) = &state.job else { return };
    let result = match job.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("The Undo stopped unexpectedly.".into()),
    };
    state.job = None;
    state.reload = true;
    state.stage = match result {
        Ok(count) => Stage::Undone(count),
        Err(why) => Stage::Failed(why),
    };
}

/// Draws the Undo of an earlier clean-up. True when the library should be
/// read again.
pub(super) fn show(ctx: &egui::Context) -> bool {
    STATE.with_borrow_mut(|state| {
        poll(state);
        if matches!(state.stage, Stage::Closed) {
            return std::mem::take(&mut state.reload);
        }
        let mut close = false;
        close |= super::cleanup_window::show(
            ctx,
            "clean-up-undo",
            super::cleanup_folders_ui::TITLE,
            640.0,
            |ui, parts| {
                parts.body(ui, |ui| match &state.stage {
                    Stage::Closed => {}
                    Stage::Undoing => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Putting everything back\u{2026}");
                        });
                    }
                    Stage::Undone(count) => {
                        ui.strong("Everything was put back");
                        ui.label(format!(
                            "{} entries are as they were. Your game files were not touched.",
                            thousands(*count)
                        ));
                    }
                    Stage::Failed(why) => {
                        ui.strong("The Undo could not be finished");
                        ui.label(why);
                        ui.label("Your game files and saves were not deleted or moved.");
                    }
                });
                parts.actions(ui, |ui| {
                    if state.job.is_none() {
                        close |= ui.button("Close").clicked();
                    }
                });
            },
        );
        if close && state.job.is_none() {
            state.stage = Stage::Closed;
        }
        std::mem::take(&mut state.reload)
    })
}

/// Earlier clean-ups, on the History page, each with its Undo.
pub(super) fn history_section(ui: &mut egui::Ui) {
    let Ok(database) = database_path() else {
        return;
    };
    let folder_runs = backend::folders::folder_cleanups(&database);
    // A combine that is part of a folder clean-up is undone with it.
    let in_folder_runs = backend::folders::folder_cleanup_backups(&database);
    let runs: Vec<_> = backend::combine_runs(&database)
        .into_iter()
        .filter(|run| {
            run.part_of.is_none()
                && run
                    .backup
                    .as_ref()
                    .is_none_or(|backup| !in_folder_runs.contains(backup))
        })
        .collect();
    if runs.is_empty() && folder_runs.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!(
        "Library clean-ups ({})",
        runs.len() + folder_runs.len()
    ))
    .default_open(true)
    .show(ui, |ui| {
        super::cleanup_folders_ui::history_rows(ui, &folder_runs);
        for run in runs {
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{}: {} moved games combined{}",
                    run.created_at,
                    run.records,
                    if run.undone { " (undone)" } else { "" }
                ));
                if !run.undone && ui.button("Undo").clicked() {
                    let ctx = ui.ctx().clone();
                    STATE.with_borrow_mut(|state| {
                        if state.job.is_none() {
                            let receipt = CleanupReceipt {
                                path: run.receipt.clone(),
                                backup: run.backup.clone().unwrap_or_default(),
                                removed: 0,
                                merged: run.records,
                                stopped: None,
                            };
                            undo(state, &ctx, receipt);
                        }
                    });
                }
            });
        }
    });
}

//! "Clean Up Library": one summary of what is out of date in the library and
//! one reviewed, backed-up, undoable way to resolve it. All work runs on a
//! worker thread through `archivefs_core::library_cleanup`; this file only
//! draws the summary, the 20-pair sample, the one bulk confirmation, progress
//! and Undo. The button and dialog stay hidden while the backend reports it is
//! not available. Only library records ever change: game files and saves are
//! never written, moved or deleted.
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use archivefs_core::library_cleanup::{
    self as backend, CleanupGroup, CleanupPlan, CleanupProgress, CleanupReceipt, CleanupSummary,
};
use eframe::egui;

type Next = Box<dyn FnOnce(&mut State, &egui::Context)>;

enum Stage {
    Closed,
    Summarising,
    Summary(CleanupSummary),
    Previewing,
    Confirm(CleanupPlan),
    Applying,
    Done(CleanupReceipt),
    Undoing,
    Undone(usize),
    Failed(String),
}

enum Msg {
    Summary(Result<CleanupSummary, String>),
    Plan(Result<CleanupPlan, String>),
    Progress(CleanupProgress),
    Applied(Result<CleanupReceipt, String>),
    Undone(Result<usize, String>),
}

struct State {
    stage: Stage,
    job: Option<Receiver<Msg>>,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<CleanupProgress>,
    reload: bool,
}

thread_local! {
    /// The one window's state. Only the interface thread draws or opens it.
    static STATE: RefCell<State> = const {
        RefCell::new(State {
            stage: Stage::Closed,
            job: None,
            cancel: None,
            progress: None,
            reload: false,
        })
    };
}

/// Whether the window is showing (its sidebar entry is lit meanwhile).
pub(super) fn is_open() -> bool {
    STATE.with_borrow(|state| !matches!(state.stage, Stage::Closed))
}

/// Whether Clean Up is reading or changing the library now (its summary, the
/// plan, the clean-up or its Undo): a person's own work.
pub(super) fn working() -> bool {
    STATE.with_borrow(|state| state.job.is_some())
}

/// Closes the window when the person goes to another page from it. A running
/// clean-up keeps it open: Stop is the way out of that.
pub(super) fn close() {
    STATE.with_borrow_mut(|state| {
        if matches!(state.stage, Stage::Applying | Stage::Undoing) {
            return;
        }
        if let Some(cancel) = &state.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        state.stage = Stage::Closed;
        state.job = None;
        state.progress = None;
    });
}

/// Closed again for the next test on the same thread.
#[cfg(test)]
pub(super) fn reset() {
    STATE.with_borrow_mut(|state| state.stage = Stage::Closed);
}

/// The last clean-up of this session, so Undo stays reachable after Close.
static LAST: Mutex<Option<CleanupReceipt>> = Mutex::new(None);

fn last_receipt() -> Option<CleanupReceipt> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_last_receipt(receipt: Option<CleanupReceipt>) {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = receipt;
}

/// Whether the Clean Up Library button may be shown at all.
pub(super) fn available() -> bool {
    backend::cleanup_available()
}

fn database_path() -> Result<std::path::PathBuf, String> {
    archivefs_core::default_database_path().map_err(|e| e.to_string())
}

fn gate() -> archivefs_core::bounded_paths::PathGate {
    archivefs_core::bounded_paths::PathGate::new()
}

fn start(
    state: &mut State,
    ctx: &egui::Context,
    work: impl FnOnce(Arc<AtomicBool>, &dyn Fn(Msg)) + Send + 'static,
) {
    let (send, receive) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel = Some(cancel.clone());
    state.job = Some(receive);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let say = |msg: Msg| {
            let _ = send.send(msg);
            ctx.request_repaint();
        };
        work(cancel, &say);
    });
}

/// Opens the dialog and starts the summary. The sidebar's Library Cleanup and
/// the Library's Clean Up Library button both come here.
pub(super) fn open(ctx: &egui::Context) {
    STATE.with_borrow_mut(|state| open_in(state, ctx));
}

fn open_in(state: &mut State, ctx: &egui::Context) {
    if !backend::cleanup_available()
        || !matches!(state.stage, Stage::Closed)
        || super::cleanup_folders_ui::is_open()
    {
        return;
    }
    summarise(state, ctx);
}

/// Counts what there is to clean up.
fn summarise(state: &mut State, ctx: &egui::Context) {
    state.stage = Stage::Summarising;
    // Interface tests look at the window; they never read a library.
    if cfg!(test) {
        return;
    }
    start(state, ctx, |cancel, say| {
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::summarize_library_cleanup(&db, &gate(), &cancel).map_err(|e| e.to_string())
        })();
        say(Msg::Summary(result));
    });
}

fn preview(state: &mut State, ctx: &egui::Context, group: CleanupGroup) {
    state.stage = Stage::Previewing;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::preview_cleanup(&db, &gate(), group, &cancel).map_err(|e| e.to_string())
        })();
        say(Msg::Plan(result));
    });
}

fn apply(state: &mut State, ctx: &egui::Context, plan: CleanupPlan) {
    state.stage = Stage::Applying;
    state.progress = None;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::apply_cleanup(&mut db, &plan, &mut |p| say(Msg::Progress(p)), &cancel)
                .map_err(|e| e.to_string())
        })();
        say(Msg::Applied(result));
    });
}

fn undo(state: &mut State, ctx: &egui::Context, receipt: CleanupReceipt) {
    state.stage = Stage::Undoing;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::undo_cleanup(&mut db, &receipt, &cancel).map_err(|e| e.to_string())
        })();
        say(Msg::Undone(result));
    });
}

fn poll(state: &mut State) {
    let mut messages = Vec::new();
    if let Some(job) = &state.job {
        while let Ok(msg) = job.try_recv() {
            messages.push(msg);
        }
    }
    for msg in messages {
        match msg {
            Msg::Summary(Ok(summary)) => {
                state.stage = Stage::Summary(summary);
                state.job = None;
            }
            Msg::Plan(Ok(plan)) => {
                state.stage = Stage::Confirm(plan);
                state.job = None;
            }
            Msg::Progress(progress) => state.progress = Some(progress),
            Msg::Applied(Ok(receipt)) => {
                set_last_receipt(Some(receipt.clone()));
                state.stage = Stage::Done(receipt);
                state.job = None;
                state.reload = true;
            }
            Msg::Undone(Ok(count)) => {
                set_last_receipt(None);
                state.stage = Stage::Undone(count);
                state.job = None;
                state.reload = true;
            }
            Msg::Summary(Err(e))
            | Msg::Plan(Err(e))
            | Msg::Applied(Err(e))
            | Msg::Undone(Err(e)) => {
                state.stage = Stage::Failed(e);
                state.job = None;
            }
        }
    }
}

const NEVER: &str = "Your game files and saves are never deleted or moved. Only EmuWiz's own library records change, after one backup, and you can undo it.";

/// The old records in words. The first line is all of them, each counted
/// once; the lines below are its parts, and a record in two parts is said.
fn record_lines(summary: &CleanupSummary, so_far: bool) -> Vec<String> {
    let r = &summary.relocated;
    let all = summary.old_records();
    if all == 0 {
        return Vec::new();
    }
    let mut out = vec![format!(
        "Old library records{}: {all} in all. These are entries in EmuWiz's list whose file is no \
         longer where it was, or whose game folder you removed from EmuWiz. They are not the \
         duplicate files above.",
        if so_far { " found so far" } else { "" }
    )];
    let mut part = |count: usize, words: String| {
        if count > 0 {
            out.push(format!("\u{2022} {count} {words}"));
        }
    };
    part(
        r.clear,
        "moved games, proven by the same checksum or EmuWiz's own rename".into(),
    );
    part(
        r.probable,
        "games that probably moved: one match by name, size and system. The old file is no \
         longer there to compare, so this cannot be proven"
            .into(),
    );
    part(
        r.ambiguous + r.name_size_only,
        "games that may have moved: the match is not certain, so nothing is done with them".into(),
    );
    part(
        summary.missing_files,
        match summary.missing_directories {
            0 => "game files that were not found, with no match elsewhere".into(),
            folders => format!(
                "game files that were not found, with no match elsewhere ({} of them were in {folders} \
                 folder{} that no longer exist{})",
                summary.missing_in_gone_folders,
                if folders == 1 { "" } else { "s" },
                if folders == 1 { "s" } else { "" },
            ),
        },
    );
    part(
        summary.obsolete_records,
        match summary.obsolete_also_moved {
            0 => "records of game folders you removed from EmuWiz".into(),
            both => format!(
                "records of game folders you removed from EmuWiz ({both} of them are also among the \
                 moved games above)"
            ),
        },
    );
    out.extend(summary.removed_folders.iter().map(removed_folder_words));
    out
}

/// A removed folder's records by what is known of them. Only the same
/// checksum, or EmuWiz's own rename, is called a move.
fn removed_folder_words(folder: &backend::RemovedFolder) -> String {
    let mut parts = Vec::new();
    for (count, words) in [
        (
            folder.proven,
            "moved, proven by the same checksum or EmuWiz's own rename",
        ),
        (
            folder.same_name_and_size,
            "have the same name and size as a game listed now, which is likely the same game but not proven",
        ),
        (
            folder.same_name,
            "have the same name as a game listed now, but another size",
        ),
        (folder.no_match, "match nothing listed now"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {words}"));
        }
    }
    format!(
        "\u{2022} {} is no longer one of your game folders. Of its {} records: {}. EmuWiz keeps \
         every one that is not proven, with its system and history.",
        folder.folder.display(),
        folder.records,
        parts.join("; "),
    )
}

/// What the three groups on this window are, which are easily confused.
const GROUPS: [&str; 3] = [
    "Proven moves: one game file, listed at its old place and its new one. The same checksum, or \
     EmuWiz's own rename, proves it. Combining keeps one entry.",
    "Probable matches: this may be the same, but only the name, size and system agree.",
    "Duplicate files: two or more real files on your drives. They are reviewed on their own, above.",
];

fn line(ui: &mut egui::Ui, count: usize, what: &str) {
    if count > 0 {
        ui.label(format!("{count} {what}"));
    }
}

/// Draws the dialog. True when the library should be read again.
pub(super) fn show(ctx: &egui::Context) -> bool {
    STATE.with_borrow_mut(|state| show_in(state, ctx))
}

fn show_in(state: &mut State, ctx: &egui::Context) -> bool {
    if matches!(state.stage, Stage::Closed) {
        return false;
    }
    poll(state);
    let mut close = false;
    let mut next: Option<Next> = None;
    let mut cancel_job = false;
    let mut open_folders = None;
    let escape = super::cleanup_window::show(
        ctx,
        "clean-up-library",
        "Clean Up Library",
        640.0,
        |ui, parts| {
            parts.body(ui, |ui| {
                if matches!(state.stage, Stage::Summarising | Stage::Summary(_)) {
                    folders_card(ui);
                    ui.add_space(8.0);
                    super::cleanup_duplicates_ui::card(ui);
                    ui.add_space(8.0);
                }
                match &state.stage {
                    Stage::Closed => {}
                    Stage::Summarising | Stage::Previewing | Stage::Undoing => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking your library\u{2026}");
                        });
                    }
                    Stage::Summary(summary) => {
                        if summary_body(ui, summary) {
                            next = Some(Box::new(summarise));
                        }
                    }
                    Stage::Confirm(plan) => confirm_body(ui, plan),
                    Stage::Applying => {
                        ui.label("Cleaning up. One backup was taken first.");
                        if let Some(p) = &state.progress {
                            let fraction = if p.total == 0 {
                                0.0
                            } else {
                                p.done as f32 / p.total as f32
                            };
                            ui.add(
                                egui::ProgressBar::new(fraction)
                                    .text(format!("{} of {}: {}", p.done, p.total, p.step)),
                            );
                        } else {
                            ui.spinner();
                        }
                    }
                    Stage::Done(receipt) => {
                        ui.strong("Done");
                        ui.label(format!(
                            "{} records removed and {} combined. Your files and saves were not touched.",
                            receipt.removed, receipt.merged
                        ));
                        if let Some(stopped) = &receipt.stopped {
                            ui.colored_label(ui.visuals().warn_fg_color, stopped);
                        }
                        ui.weak(format!("Backup: {}", receipt.backup.display()));
                    }
                    Stage::Undone(count) => {
                        ui.label(format!("{count} records were put back."));
                    }
                    Stage::Failed(message) => {
                        ui.label(
                            "Clean Up could not finish. Nothing was deleted from your games or saves.",
                        );
                        ui.weak(message);
                    }
                }
            });
            parts.actions(ui, |ui| match &state.stage {
                Stage::Closed => {}
                Stage::Summarising | Stage::Summary(_) => {
                    open_folders = folders_actions(ui);
                    if let Stage::Summary(summary) = &state.stage {
                        summary_actions(ui, summary, &mut next);
                    }
                    close |= ui.button("Close").clicked();
                }
                Stage::Previewing | Stage::Undoing => {
                    if ui.button("Cancel").clicked() {
                        cancel_job = true;
                        close = true;
                    }
                }
                Stage::Confirm(plan) => {
                    // The default, first button leaves everything as it is.
                    close |= ui.button("Keep them listed").clicked();
                    let n = plan.counts.remove + plan.counts.combine;
                    if n > 0 && ui.button(format!("Clean up {n} records")).clicked() {
                        let plan = plan.clone();
                        next = Some(Box::new(move |s, c| apply(s, c, plan)));
                    }
                }
                Stage::Applying => {
                    cancel_job |= ui.button("Stop after this batch").clicked();
                }
                Stage::Done(receipt) => {
                    if ui.button("Undo").clicked() {
                        let receipt = receipt.clone();
                        next = Some(Box::new(move |s, c| undo(s, c, receipt)));
                    }
                    close |= ui.button("Close").clicked();
                }
                Stage::Undone(_) | Stage::Failed(_) => close |= ui.button("Close").clicked(),
            });
        },
    );
    // Not while records are being changed: Stop is the way out of that.
    if escape && !matches!(state.stage, Stage::Applying | Stage::Undoing) {
        close = true;
    }
    if cancel_job && let Some(cancel) = &state.cancel {
        cancel.store(true, Ordering::Relaxed);
    }
    if let Some(run) = next {
        run(state, ctx);
    }
    if let Some(ask) = open_folders {
        close = true;
        match ask {
            FoldersAsk::Show => super::cleanup_folders_ui::open(ctx),
            FoldersAsk::Everything => super::cleanup_folders_ui::open_everything(ctx),
        }
    }
    if close {
        if let Some(cancel) = &state.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        state.stage = Stage::Closed;
        state.job = None;
        state.progress = None;
    }
    std::mem::take(&mut state.reload)
}

/// What the card at the top of the window was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FoldersAsk {
    Show,
    Everything,
}

/// What the two actions under the window do.
fn folders_card(ui: &mut egui::Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            "\u{2022} Clean Up Everything does all that is certain in one go. You see the counts \
             first and nothing changes until you confirm; Stop and Undo work as usual.",
        );
        ui.label(
            "\u{2022} Clean Up Empty / Moved Folders shows removed, moved and empty folders, how \
             many library records each still has, and cleans up the ones you tick, with one Undo.",
        );
        ui.label("No game files are deleted.");
    });
}

fn folders_actions(ui: &mut egui::Ui) -> Option<FoldersAsk> {
    let mut asked = None;
    if crate::ui::page_kit::primary_button(ui, EVERYTHING).clicked() {
        asked = Some(FoldersAsk::Everything);
    }
    if ui.button(FOLDERS).clicked() {
        asked = Some(FoldersAsk::Show);
    }
    asked
}

const EVERYTHING: &str = "Clean Up Everything\u{2026}";
const FOLDERS: &str = "Clean Up Empty / Moved Folders\u{2026}";

/// Storage the count could not look at: its games are left out of the
/// figures, so they are not the whole answer yet.
fn left_out_words(summary: &CleanupSummary) -> Option<String> {
    let silent: Vec<_> = summary
        .temporarily_unavailable
        .iter()
        .filter(|group| group.state == archivefs_core::catalogue_health::FolderState::NotResponding)
        .collect();
    let games: usize = silent.iter().map(|group| group.games).sum();
    let first = silent.first()?;
    let others = match silent.len() {
        1 => String::new(),
        n => format!(" and {} more", n - 1),
    };
    Some(format!(
        "This count is not complete. {}{others} did not answer in time (a busy drive can do \
         that), so its {games} games are left out of the figures below. Nothing was changed.",
        first.folder.display()
    ))
}

/// What was found. True when it should be counted again.
fn summary_body(ui: &mut egui::Ui, summary: &CleanupSummary) -> bool {
    let mut again = false;
    ui.label(NEVER);
    ui.add_space(6.0);
    let left_out = left_out_words(summary);
    if let Some(words) = &left_out {
        ui.colored_label(ui.visuals().warn_fg_color, words);
        again = ui.button("Check again").clicked();
        ui.add_space(6.0);
    }
    let relocated = summary.relocated.clear;
    if summary.old_records() == 0
        && summary.empty_or_removed_sources == 0
        && summary.temporarily_unavailable.is_empty()
    {
        ui.strong("Your library is tidy. Nothing needs cleaning up.");
    } else {
        if relocated > 0 {
            ui.strong(format!(
                "{relocated} moved games can be combined with their new location"
            ));
        } else {
            ui.strong(
                "No moved games to combine here: clean up old folders and their records with the \
                 buttons below",
            );
        }
        for words in record_lines(summary, left_out.is_some()) {
            ui.label(words);
        }
        egui::CollapsingHeader::new("What is the difference?")
            .id_salt("cleanup-groups-explained")
            .show(ui, |ui| {
                for words in GROUPS {
                    ui.label(words);
                }
            });
        line(
            ui,
            summary.empty_or_removed_sources,
            "empty or removed game folders",
        );
    }
    if !summary.temporarily_unavailable.is_empty() {
        ui.add_space(6.0);
        egui::CollapsingHeader::new(
            "Storage not reached: these games are not counted as missing",
        )
        .default_open(false)
        .show(ui, |ui| {
            ui.label("These drives or shares are not connected or did not answer. Nothing of theirs is touched.");
            for group in &summary.temporarily_unavailable {
                ui.label(format!("{}: {} games", group.folder.display(), group.games));
            }
        });
    }
    if let Some(last) = last_receipt() {
        ui.add_space(6.0);
        ui.weak(format!(
            "Your last clean-up combined {} records. Backup: {}",
            last.merged,
            last.backup.display()
        ));
    }
    again
}

fn summary_actions(ui: &mut egui::Ui, summary: &CleanupSummary, next: &mut Option<Next>) {
    // Shown only once every group can really be applied.
    if backend::group_available(CleanupGroup::All)
        && summary.resolvable_total > 0
        && ui
            .button(format!(
                "Clean all resolvable items ({})",
                summary.resolvable_total
            ))
            .clicked()
    {
        *next = Some(Box::new(move |s, c| preview(s, c, CleanupGroup::All)));
    }
    if summary.relocated.clear > 0
        && ui
            .button(format!("Combine {} proven moves", summary.relocated.clear))
            .clicked()
    {
        *next = Some(Box::new(move |s, c| {
            preview(s, c, CleanupGroup::RelocatedClear)
        }));
    }
    if summary.relocated.probable > 0
        && ui
            .button(format!(
                "Review {} probable matches (not content-checked)",
                summary.relocated.probable
            ))
            .clicked()
    {
        *next = Some(Box::new(move |s, c| {
            preview(s, c, CleanupGroup::RelocatedProbable)
        }));
    }
    if let Some(last) = last_receipt()
        && ui.button("Undo the last clean-up").clicked()
    {
        *next = Some(Box::new(move |s, c| undo(s, c, last)));
    }
}

fn confirm_body(ui: &mut egui::Ui, plan: &CleanupPlan) {
    ui.label(NEVER);
    ui.add_space(6.0);
    ui.strong("Review before anything changes");
    if plan.group == CleanupGroup::RelocatedProbable {
        ui.label("Probable matches: same file name, size and system; the contents were not compared, and the old files are no longer there to compare. One backup is taken first, and History can undo this.");
    }
    ui.label(format!(
        "{} records will be removed and {} combined with their new location. {} stay as they are.",
        plan.counts.remove, plan.counts.combine, plan.counts.keep
    ));
    if !plan.sample.is_empty() {
        ui.add_space(4.0);
        ui.label(format!("Sample of {} combined pairs:", plan.sample.len()));
        for pair in &plan.sample {
            ui.label(format!(
                "{}  ->  {}",
                pair.old_path.display(),
                pair.new_path.display()
            ));
            ui.weak(&pair.reason);
        }
    }
}

/// Shows a finished count, for tests of the window.
#[cfg(test)]
pub(super) fn show_summary_for_test(summary: CleanupSummary) {
    STATE.with_borrow_mut(|state| state.stage = Stage::Summary(summary));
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

#[cfg(test)]
mod record_line_tests {
    use super::*;

    #[test]
    fn the_parts_say_what_they_share_and_the_total_counts_each_record_once() {
        let mut summary = CleanupSummary {
            missing_directories: 2,
            missing_files: 8,
            missing_in_gone_folders: 5,
            obsolete_records: 134,
            obsolete_also_moved: 35,
            removed_folders: vec![backend::RemovedFolder {
                folder: "/games/before".into(),
                records: 134,
                same_name_and_size: 120,
                same_name: 4,
                no_match: 10,
                ..Default::default()
            }],
            ..Default::default()
        };
        summary.relocated.probable = 170;
        summary.relocated.ambiguous = 40;
        summary.relocated.name_size_only = 7;
        let lines = record_lines(&summary, false);
        assert!(lines[0].starts_with("Old library records: 324 in all."));
        assert!(lines[0].contains("not the duplicate files"));
        let has = |words: &str| lines.iter().any(|line| line.contains(words));
        assert!(has("170 games that probably moved"), "{lines:?}");
        assert!(has("47 games that may have moved"), "{lines:?}");
        assert!(has("(5 of them were in 2 folders that no longer exist)"));
        assert!(has("(35 of them are also among the moved games above)"));
        let folder = lines.last().unwrap();
        assert!(folder.contains("/games/before is no longer one of your game folders"));
        assert!(
            folder.contains("120 have the same name and size"),
            "{folder}"
        );
        assert!(folder.contains("not proven") && folder.contains("10 match nothing"));
        assert!(!folder.contains("moved, proven"), "{folder}");
        assert!(record_lines(&CleanupSummary::default(), false).is_empty());
    }
}

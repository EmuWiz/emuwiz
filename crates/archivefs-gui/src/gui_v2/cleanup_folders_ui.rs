//! "Clean up empty and moved folders": one list of the folders whose library
//! records are out of date and of the empty folders on disk, ticked and
//! cleaned up together with one confirmation, one History entry and one
//! Undo. Opened from Library Cleanup and from the
//! game folders page. All work runs on a worker thread through
//! `archivefs_core::library_cleanup::folders`; this file only draws.
//! Records only: no game file is ever deleted.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::library_cleanup::CleanupProgress;
use archivefs_core::library_cleanup::folders::{
    self as backend, FolderCleanup, FolderCleanupRun, FolderKind, FolderList, FolderUndo, Places,
};
use archivefs_core::library_cleanup::kept_reasons::KeptReasons;
use archivefs_core::library_cleanup::romm_import::{self, ChecksumPreview};
use eframe::egui;

enum Stage {
    Closed,
    Looking,
    List,
    Confirm,
    /// "Clean Up Everything": what is certain only, all of it at once.
    ConfirmEverything,
    Working,
    /// What a chosen file of RomM checksums would add.
    Checksums(ChecksumPreview),
    Done(FolderCleanup),
    Undone(FolderUndo),
    Failed(String),
}

enum Msg {
    Listed(Result<FolderList, String>),
    Progress(CleanupProgress),
    Cleaned(Result<FolderCleanup, String>),
    Undone(Result<FolderUndo, String>),
    /// The file dialog was closed without a file.
    NoFile,
    Checksums(Result<ChecksumPreview, String>),
    /// Checksums were kept or taken out: look again with what is there now.
    ChecksumsChanged(Result<(), String>),
}

struct State {
    stage: Stage,
    list: Option<FolderList>,
    chosen: BTreeSet<String>,
    /// Opened for one folder (from the game folders page): ticked first.
    focus: Option<PathBuf>,
    job: Option<Receiver<Msg>>,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<CleanupProgress>,
    reload: bool,
    /// The look goes through every game folder, not only those games left.
    everywhere: bool,
    /// Clean Up Everything also removes the empty folders games left (off by
    /// default: the rest are database repairs only).
    everything_empty: bool,
    /// Opened with "Clean Up Everything": its counts are shown to confirm as
    /// soon as the look is done.
    everything_first: bool,
    /// Folders whose empty old records are ticked for removal.
    empty_records: BTreeSet<PathBuf>,
    /// Files of RomM checksums the person added.
    added_checksums: usize,
    look_again: bool,
    /// The person chose to use RomM checksums just now: the next look starts
    /// with them on. Every other look starts with them off.
    romm_chosen: bool,
}

thread_local! {
    /// Only the interface thread draws or opens the window.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<T>(work: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(|state| work(state.get_or_insert_with(State::closed)))
}

impl State {
    fn closed() -> Self {
        Self {
            stage: Stage::Closed,
            list: None,
            chosen: BTreeSet::new(),
            focus: None,
            job: None,
            cancel: None,
            progress: None,
            reload: false,
            everywhere: false,
            everything_empty: false,
            everything_first: false,
            empty_records: BTreeSet::new(),
            added_checksums: 0,
            look_again: false,
            romm_chosen: false,
        }
    }
}

/// Closed again for the next test on the same thread.
#[cfg(test)]
pub(super) fn reset() {
    STATE.with_borrow_mut(|state| *state = None);
}

/// Shows a finished look, for tests of the window.
#[cfg(test)]
pub(super) fn show_list_for_test(list: FolderList) {
    with_state(|state| {
        state.stage = Stage::List;
        state.list = Some(list);
    });
}

fn database_path() -> Result<PathBuf, String> {
    archivefs_core::default_database_path().map_err(|e| e.to_string())
}

/// What went wrong, in the clean-up's own words where it has some.
fn plain(error: archivefs_core::ArchiveFsError) -> String {
    match error {
        archivefs_core::ArchiveFsError::Config(why) => why,
        other => other.to_string(),
    }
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
    state.progress = None;
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let say = |msg: Msg| {
            let _ = send.send(msg);
            ctx.request_repaint();
        };
        work(cancel, &say);
    });
}

/// Looks at the records and, for empty folders, in the folders games left.
fn look(state: &mut State, ctx: &egui::Context) {
    look_with(state, ctx, false);
}

/// Keeps the checksums of the preview; the person just chose to use them.
fn use_chosen_checksums(state: &mut State, ctx: &egui::Context) {
    state.romm_chosen = true;
    use_checksums(state, ctx);
}

/// Looks at the records and through every library folder for empty ones.
fn look_everywhere(state: &mut State, ctx: &egui::Context) {
    look_with(state, ctx, true);
}

fn look_with(state: &mut State, ctx: &egui::Context, everywhere: bool) {
    state.everywhere = everywhere;
    state.stage = Stage::Looking;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let places = Places::live()?;
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            let count = |progress| say(Msg::Progress(progress));
            if everywhere {
                backend::folder_list_everywhere(&db, &gate(), &places, &cancel, &count)
            } else {
                backend::folder_list(&db, &gate(), &places, &cancel, &count)
            }
            .map_err(plain)
        })();
        say(Msg::Listed(result));
    });
}

/// Opens the window and looks at the library and the game folders.
pub(super) fn open(ctx: &egui::Context) {
    open_for(ctx, None);
}

/// Closes the window when the person goes to another page from it, never while
/// it is changing the library.
pub(super) fn close() {
    with_state(|state| {
        if matches!(state.stage, Stage::Working) {
            return;
        }
        if let Some(cancel) = &state.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        state.job = None;
        state.stage = Stage::Closed;
        state.list = None;
        state.chosen.clear();
    });
}

/// Whether the window is showing.
pub(super) fn is_open() -> bool {
    with_state(|state| !matches!(state.stage, Stage::Closed))
}

/// Opens the window for "Clean Up Everything": looks, then shows what it
/// would do to confirm. Nothing changes before that.
pub(super) fn open_everything(ctx: &egui::Context) {
    open_for(ctx, None);
    with_state(|state| state.everything_first = matches!(state.stage, Stage::Looking));
}

/// Where the window goes after a look: the list, or the confirmation of
/// Clean Up Everything when that was asked for and there is something to do.
fn after_look(everything_first: bool, totals: &backend::EverythingTotals) -> Stage {
    if everything_first && !totals.nothing_to_do() {
        Stage::ConfirmEverything
    } else {
        Stage::List
    }
}

/// Opens the window with `folder`'s row ticked (from the game folders page).
pub(super) fn open_for(ctx: &egui::Context, folder: Option<PathBuf>) {
    with_state(|state| {
        if state.job.is_some() {
            return;
        }
        state.focus = folder;
        state.everything_first = false;
        look(state, ctx);
    });
}

fn clean_up(state: &mut State, ctx: &egui::Context) {
    let Some(list) = state.list.clone() else {
        return;
    };
    let chosen = state.chosen.clone();
    state.stage = Stage::Working;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let places = Places::live()?;
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::clean_up_folders(
                &mut db,
                &gate(),
                &places,
                &list,
                &chosen,
                &mut |p| say(Msg::Progress(p)),
                &cancel,
            )
            .map_err(plain)
        })();
        say(Msg::Cleaned(result));
    });
}

/// Asks for a file of RomM checksums and counts what it would resolve.
fn choose_checksums(state: &mut State, ctx: &egui::Context) {
    state.stage = Stage::Looking;
    state.everywhere = false;
    start(state, ctx, move |cancel, say| {
        let Some(file) = rfd::FileDialog::new()
            .set_title("Choose a file with RomM checksums")
            .add_filter("RomM checksums", &["json"])
            .pick_file()
        else {
            say(Msg::NoFile);
            return;
        };
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            romm_import::preview(&db, &gate(), &file, &cancel, &|p| say(Msg::Progress(p)))
                .map_err(plain)
        })();
        say(Msg::Checksums(result));
    });
}

fn use_checksums(state: &mut State, ctx: &egui::Context) {
    let Stage::Checksums(preview) = std::mem::replace(&mut state.stage, Stage::Working) else {
        return;
    };
    start(state, ctx, move |_, say| {
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            romm_import::add(&db, &preview).map_err(plain)
        })();
        say(Msg::ChecksumsChanged(result));
    });
}

fn take_out_checksums(state: &mut State, ctx: &egui::Context) {
    state.stage = Stage::Working;
    start(state, ctx, move |_, say| {
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            romm_import::take_out(&db).map(|_| ()).map_err(plain)
        })();
        say(Msg::ChecksumsChanged(result));
    });
}

/// What the preview of a file of checksums says.
fn checksum_lines(preview: &ChecksumPreview) -> [String; 2] {
    [
        format!("The file holds {} checksums.", preview.checksums),
        match preview.resolves {
            0 => "They would not resolve any more old records.".to_string(),
            1 => "They would show where 1 more old record's game moved to.".to_string(),
            n => format!("They would show where the games of {n} more old records moved to."),
        },
    ]
}

/// The optional RomM checksums, closed until asked for.
fn checksums_card(ui: &mut egui::Ui, added: usize) -> Option<fn(&mut State, &egui::Context)> {
    let mut asked: Option<fn(&mut State, &egui::Context)> = None;
    egui::CollapsingHeader::new("Use checksums from an earlier RomM import (optional)")
        .default_open(added > 0)
        .show(ui, |ui| {
            ui.label(
                "If you have an EmuWiz file from an earlier RomM import, its checksums can show \
                 where more of your old records' games went. You see how many first. Only the \
                 checksums are kept; nothing is downloaded, and your game details stay as they are.",
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button("Choose a file\u{2026}").clicked() {
                    asked = Some(choose_checksums);
                }
                if added > 0 && ui.button("Take out the checksums I added").clicked() {
                    asked = Some(take_out_checksums);
                }
            });
        });
    asked
}

/// Clean Up Everything: one run for all that is certain in the list.
fn clean_everything(state: &mut State, ctx: &egui::Context) {
    let Some(list) = state.list.clone() else {
        return;
    };
    let empty_folders = state.everything_empty;
    let old = state.empty_records.clone();
    state.stage = Stage::Working;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let places = Places::live()?;
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::clean_up_everything(
                &mut db,
                &gate(),
                &places,
                &list,
                &old,
                empty_folders,
                &mut |p| say(Msg::Progress(p)),
                &cancel,
            )
            .map_err(plain)
        })();
        say(Msg::Cleaned(result));
    });
}

/// The entries of Clean Up Library with their counts, before anything is
/// pressed.
fn everything_card(ui: &mut egui::Ui, totals: &backend::EverythingTotals, empty: &mut bool) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Clean Up Everything");
        for line in everything_lines(totals) {
            ui.label(line);
        }
        let kept = kept_lines(&totals.kept);
        if !kept.is_empty() {
            egui::CollapsingHeader::new(format!(
                "What is known of the {} records without proof",
                totals.kept.total()
            ))
            .default_open(false)
            .show(ui, |ui| {
                for line in kept {
                    ui.label(line);
                }
            });
        }
        if totals.empty_folders > 0 || *empty {
            ui.checkbox(
                empty,
                "Also remove the empty folders games left (folders with nothing at all in them)",
            );
        }
    });
}

/// The moves only an earlier RomM import shows: with their own count, and
/// left alone unless ticked.
fn romm_choice(ui: &mut egui::Ui, found: usize, chosen: &mut bool) {
    if found == 0 {
        return;
    }
    ui.checkbox(
        chosen,
        format!(
            "Also combine {} found by checksums from an earlier RomM import (optional)",
            plural(found, "moved game", "moved games")
        ),
    );
    ui.weak(
        "For each, the old file is gone and only one file here has the same contents. \
         Your game details are not overwritten.",
    );
}

/// "Clean Up Everything (n)…". True when it is asked for.
fn everything_button(ui: &mut egui::Ui, totals: &backend::EverythingTotals) -> bool {
    let n = totals.records() + totals.empty_folders;
    ui.add_enabled_ui(!totals.nothing_to_do(), |ui| {
        crate::ui::page_kit::primary_button(ui, &format!("Clean Up Everything ({n})\u{2026}"))
    })
    .inner
    .on_hover_text(
        "Combines the records of proven moves and removes old records with nothing on them. One backup, one History entry and one Undo. No game file is deleted or moved.",
    )
    .clicked()
}

/// Why old records are kept, one line per reason that has any.
pub(super) fn kept_lines(kept: &KeptReasons) -> Vec<String> {
    [
        (
            kept.same_name_size_date,
            "one game here has the same name, size and date (the contents were not compared)",
        ),
        (
            kept.common_date,
            "one game here has the same name and size; the date is one that archive tools give every file, so it says nothing",
        ),
        (
            kept.several,
            "several games here have the same name and size: any of them could be it",
        ),
        (
            kept.other_name,
            "only games with another name have the same size and date",
        ),
        (
            kept.other_date,
            "one game here has the same name and size, but another date",
        ),
        (
            kept.was_a_copy,
            "the game here was in the library beside the old one, so it is a copy and not a move",
        ),
        (
            kept.part_of_a_game,
            "the file is part of an arcade game that is now listed as one game",
        ),
        (kept.nothing_like_it, "nothing in your library is like it"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, why)| format!("{count}: {why}"))
    .collect()
}

/// The plain-words lines of the entries (counts always shown, also zero).
pub(super) fn everything_lines(totals: &backend::EverythingTotals) -> Vec<String> {
    let proofs = &totals.proofs;
    let mut lines = vec![
        format!(
            "Combine moved games: {}. Their identity, details, collections and history go with them.",
            totals.combine
        ),
        format!(
            "Remove old records with nothing on them: {}. Their files were already gone.",
            totals.retire
        ),
        format!(
            "Keep: {}. Something is on them, or they are the only trace of a game.",
            totals.preserved
        ),
        format!("Not certain, so left as they are: {}", totals.uncertain),
    ];
    if totals.waiting > 0 {
        lines.push(format!(
            "Records that could be removed too, if you tick their folder below: {}",
            totals.waiting
        ));
    }
    if totals.romm_waiting > 0 {
        lines.push(format!(
            "Could be combined if you tick the RomM checksums below: {}",
            totals.romm_waiting
        ));
    }
    let proven: Vec<String> = [
        (proofs.renamed, "EmuWiz's own rename history"),
        (
            proofs.same_checksum,
            "the same checksum, with only one such file here",
        ),
        (
            proofs.romm,
            "a checksum RomM read earlier, with only one such file here",
        ),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, by)| format!("{count} by {by}"))
    .collect();
    if !proven.is_empty() {
        lines[0].push_str(&format!(" Shown by: {}.", proven.join("; ")));
    }
    for (count, why) in [
        (
            totals.copies,
            "you have the same game in more than one place, so these are copies and not a move. The files are on the Duplicates page",
        ),
        (
            totals.not_connected,
            "their drive may not be connected, so nobody can say that the files are gone",
        ),
        (
            totals.drive_busy,
            "their drive did not answer yet. Press Look again in a moment",
        ),
    ] {
        if count > 0 {
            lines.push(format!("  Of all that stay, {count}: {why}"));
        }
    }
    lines
}

fn undo(state: &mut State, ctx: &egui::Context, receipt: PathBuf) {
    state.stage = Stage::Working;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let places = Places::live()?;
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::undo_folder_cleanup(&mut db, &places, &receipt, &cancel).map_err(plain)
        })();
        say(Msg::Undone(result));
    });
}

/// Every eligible row, except empty folders directly in a game folder (a
/// system's folder waiting for its first game, perhaps).
/// "Select all eligible": the folders whose clean-up is plain. Folders with
/// records that may have moved (a game of the same name and size is
/// elsewhere) and empty folders directly in a game folder (perhaps waiting
/// for a system's first game) are ticked by hand or with their own button.
fn select_all(list: &FolderList) -> BTreeSet<String> {
    list.rows
        .iter()
        .filter(|row| row.eligible() && !by_hand(row))
        .map(|row| row.key.clone())
        .collect()
}

fn by_hand(row: &archivefs_core::library_cleanup::folders::FolderRow) -> bool {
    (row.is_empty_folder() && row.top_level) || row.retired_possible_moves > 0
}

/// The eligible folders whose records may have moved.
fn possible_moves(list: &FolderList) -> BTreeSet<String> {
    list.rows
        .iter()
        .filter(|row| row.eligible() && row.retired_possible_moves > 0)
        .map(|row| row.key.clone())
        .collect()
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
            Msg::NoFile => {
                state.stage = Stage::List;
                state.job = None;
            }
            Msg::Checksums(Ok(preview)) => {
                state.stage = Stage::Checksums(preview);
                state.job = None;
            }
            Msg::ChecksumsChanged(Ok(())) => {
                state.job = None;
                state.look_again = true;
            }
            Msg::Progress(progress) => state.progress = Some(progress),
            Msg::Listed(Ok(mut list)) => {
                list.use_romm = std::mem::take(&mut state.romm_chosen);
                state.chosen = match &state.focus {
                    Some(folder) => list
                        .rows
                        .iter()
                        .filter(|row| row.eligible() && row.folder.starts_with(folder))
                        .map(|row| row.key.clone())
                        .collect(),
                    None => BTreeSet::new(),
                };
                state.empty_records =
                    super::cleanup_empty_records_ui::ticked_first(&list.empty_records);
                state.stage = after_look(
                    std::mem::take(&mut state.everything_first),
                    &list.everything(state.everything_empty, &state.empty_records),
                );
                state.list = Some(list);
                state.added_checksums = database_path().map_or(0, |path| romm_import::added(&path));
                state.job = None;
            }
            Msg::Cleaned(Ok(done)) => {
                state.stage = Stage::Done(done);
                state.job = None;
                state.reload = true;
            }
            Msg::Undone(Ok(undone)) => {
                state.stage = Stage::Undone(undone);
                state.job = None;
                state.reload = true;
            }
            // Stopped by the person: there is nothing to explain.
            Msg::Checksums(Err(_))
                if state
                    .cancel
                    .as_ref()
                    .is_some_and(|cancel| cancel.load(Ordering::Relaxed)) =>
            {
                state.stage = Stage::List;
                state.job = None;
            }
            Msg::Listed(Err(_))
                if state
                    .cancel
                    .as_ref()
                    .is_some_and(|cancel| cancel.load(Ordering::Relaxed)) =>
            {
                state.stage = Stage::Closed;
                state.job = None;
            }
            Msg::Listed(Err(e))
            | Msg::Cleaned(Err(e))
            | Msg::Undone(Err(e))
            | Msg::Checksums(Err(e))
            | Msg::ChecksumsChanged(Err(e)) => {
                state.stage = Stage::Failed(e);
                state.job = None;
            }
        }
    }
}

/// What a look is doing and how far it is.
fn looking_line(progress: Option<&CleanupProgress>, everywhere: bool) -> String {
    match progress {
        Some(p) if p.total > 0 => format!("{} ({} of {})", p.step, p.done, p.total),
        Some(p) if p.done > 0 && everywhere => format!(
            "{} ({} folders looked at; on large drives this takes a while)",
            p.step, p.done
        ),
        Some(p) if p.done > 0 => format!("{} ({} folders looked at)", p.step, p.done),
        Some(p) => format!("{}…", p.step),
        None => "Opening your library…".to_string(),
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// Said first on the list and on both pages that ask, before any count.
const NO_FILES: &str =
    "No game file is deleted or moved. Only EmuWiz's own records of your games change.";
const BACK_AGAIN: &str =
    "EmuWiz makes one backup first, and one Undo in History puts everything back.";

fn no_files(ui: &mut egui::Ui) {
    ui.strong(NO_FILES);
    ui.weak(BACK_AGAIN);
    ui.add_space(4.0);
}

/// Draws the window. True when the library should be read again.
pub(super) fn show(ctx: &egui::Context) -> bool {
    with_state(|state| {
        if matches!(state.stage, Stage::Closed) {
            return std::mem::take(&mut state.reload);
        }
        poll(state);
        if std::mem::take(&mut state.look_again) {
            look(state, ctx);
        }
        let mut close = false;
        let mut action: Option<fn(&mut State, &egui::Context)> = None;
        let mut next: Option<Stage> = None;
        let mut undo_receipt: Option<PathBuf> = None;
        let mut use_romm = state.list.as_ref().is_some_and(|list| list.use_romm);
        let escape = super::cleanup_window::show(
            ctx,
            "clean-up-folders",
            "Clean Up Empty / Moved Folders",
            760.0,
            |ui, parts| {
                parts.body(ui, |ui| match &state.stage {
                Stage::Closed => {}
                Stage::Looking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(looking_line(state.progress.as_ref(), state.everywhere));
                    });
                }
                Stage::List => {
                    let Some(list) = state.list.as_ref() else {
                        return;
                    };
                    no_files(ui);
                    everything_card(
                        ui,
                        &list.everything(state.everything_empty, &state.empty_records),
                        &mut state.everything_empty,
                    );
                    romm_choice(ui, list.romm_moves(), &mut use_romm);
                    ui.add_space(6.0);
                    super::cleanup_empty_records_ui::card(
                        ui,
                        &list.empty_records,
                        &mut state.empty_records,
                    );
                    ui.add_space(6.0);
                    if let Some(asked) = checksums_card(ui, state.added_checksums) {
                        action = Some(asked);
                    }
                    ui.add_space(6.0);
                    super::cleanup_duplicates_ui::card(ui);
                    ui.add_space(6.0);
                    let totals = list.totals(&state.chosen);
                    ui.horizontal_wrapped(|ui| {
                        let plain = select_all(list).len();
                        if ui
                            .button(format!("Select all eligible ({plain})"))
                            .on_hover_text(
                                "Ticks the folders whose clean-up is plain. Folders whose games \
                                 may have moved, and empty folders directly in a game folder, \
                                 are ticked by hand.",
                            )
                            .clicked()
                        {
                            state.chosen = select_all(list);
                        }
                        let maybe = possible_moves(list);
                        if !maybe.is_empty()
                            && ui
                                .button(format!(
                                    "Also tick the {} whose games may have moved",
                                    plural(maybe.len(), "folder", "folders")
                                ))
                                .on_hover_text(
                                    "Their records are removed although a game of the same name \
                                     and size is elsewhere; nothing of them is copied to it. \
                                     Undo puts them back.",
                                )
                                .clicked()
                        {
                            state.chosen.extend(maybe);
                        }
                        if ui.button("Select none").clicked() {
                            state.chosen.clear();
                        }
                        ui.label(format!("{} chosen", plural(totals.folders, "folder", "folders")));
                    });
                    draw_list(ui, list, &mut state.chosen);
                }
                Stage::Confirm => {
                    let Some(list) = state.list.as_ref() else {
                        return;
                    };
                    let t = list.totals(&state.chosen);
                    ui.strong(format!(
                        "Clean up {}?",
                        plural(t.folders, "folder", "folders")
                    ));
                    no_files(ui);
                    if t.combine > 0 {
                        ui.label(format!(
                            "• {} combined with the record of their new place (shown by EmuWiz's rename history or the same checksum). Their identity, details, collections and system choice go with them.",
                            plural(t.combine, "moved game is", "moved games are")
                        ));
                    }
                    if t.retire > 0 {
                        ui.label(format!(
                            "• {} removed from the library: their files were already gone from where they were.",
                            plural(t.retire, "old record is", "old records are")
                        ));
                    }
                    if t.retired_possible_moves > 0 {
                        ui.label(format!(
                            "  {} of them may have moved: a game of the same name, size and system is elsewhere, but that is not checked by content. Nothing of the old record is copied to it.",
                            t.retired_possible_moves
                        ));
                    }
                    if t.retire > 0 {
                        ui.label(format!(
                            "  Of these: {} from folders whose games all left at once from a connected drive (cleaning up confirms they are gone); {} with several equally good matches elsewhere.",
                            t.retired_whole_folder_loss, t.retired_unclear
                        ));
                    }
                    if t.kept > 0 {
                        ui.label(format!(
                            "• {} kept: they hold an identity, details or a collection, or are listed for review. Missing games shows them.",
                            plural(t.kept, "record is", "records are")
                        ));
                    }
                    if t.empty_folders > 0 {
                        ui.label(format!(
                            "• {} removed from disk: they hold no file of any kind.",
                            plural(t.empty_folders, "empty folder is", "empty folders are")
                        ));
                        egui::CollapsingHeader::new("Which empty folders")
                            .id_salt("cleanup-folders-empty-names")
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .min_scrolled_height(60.0)
                                    .max_height(160.0)
                                    .show(ui, |ui| {
                                    for row in list.rows.iter().filter(|row| {
                                        row.is_empty_folder() && state.chosen.contains(&row.key)
                                    }) {
                                        ui.monospace(row.folder.display().to_string());
                                    }
                                });
                            });
                    }
                }
                Stage::ConfirmEverything => {
                    let Some(list) = state.list.as_ref() else {
                        return;
                    };
                    let t = list.everything(state.everything_empty, &state.empty_records);
                    ui.strong("Clean Up Everything?");
                    no_files(ui);
                    for line in everything_lines(&t) {
                        ui.label(line);
                    }
                    if state.everything_empty {
                        ui.label(format!(
                            "Also remove {} from disk. They hold no file of any kind.",
                            plural(t.empty_folders, "empty folder", "empty folders")
                        ));
                    }
                    ui.add_space(6.0);
                    romm_choice(ui, list.romm_moves(), &mut use_romm);
                    super::cleanup_empty_records_ui::card(
                        ui,
                        &list.empty_records,
                        &mut state.empty_records,
                    );
                }
                Stage::Working => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        match &state.progress {
                            Some(p) if p.total > 0 => {
                                ui.label(format!("{} ({} of {})", p.step, p.done, p.total))
                            }
                            Some(p) => ui.label(p.step),
                            None => ui.label("Working…"),
                        };
                    });
                }
                Stage::Checksums(preview) => {
                    ui.strong("Use these RomM checksums?");
                    ui.add_space(4.0);
                    for line in checksum_lines(preview) {
                        ui.label(line);
                    }
                    ui.label("Using them changes none of your records. EmuWiz looks again and shows the new counts before you clean up.");
                }
                Stage::Done(done) => {
                    ui.strong(if done.stopped.is_some() {
                        "The clean-up stopped part-way"
                    } else {
                        "Cleaned up"
                    });
                    if done.combined > 0 {
                        ui.label(format!("{} combined with their new place", plural(done.combined, "moved game", "moved games")));
                    }
                    if done.retired > 0 {
                        ui.label(format!("{} removed", plural(done.retired, "old record", "old records")));
                    }
                    if done.not_checked > 0 {
                        ui.label(format!(
                            "{} left as they were: the drive gave no clear answer, so nobody can say the files are gone",
                            plural(done.not_checked, "old record", "old records")
                        ));
                    }
                    if done.changed > 0 {
                        ui.label(format!(
                            "{} left as they were: something about them changed since the counts were shown",
                            plural(done.changed, "old record", "old records")
                        ));
                    }
                    if done.folders_removed > 0 {
                        ui.label(format!("{} removed", plural(done.folders_removed, "empty folder", "empty folders")));
                    }
                    for (folder, why) in done.folders_left.iter().take(10) {
                        ui.weak(format!("Left: {} ({why})", folder.display()));
                    }
                    if let Some(why) = &done.stopped {
                        ui.label(format!("{why} What was done can be undone in History."));
                    }
                    ui.label("Undo is in History, under Library clean-ups.");
                }
                Stage::Undone(undone) => {
                    ui.strong("Undone");
                    ui.label(format!(
                        "{} put back, {} separated again, {} made again.",
                        plural(undone.records_restored, "record", "records"),
                        plural(undone.records_separated, "combined record", "combined records"),
                        plural(undone.folders_made, "empty folder", "empty folders")
                    ));
                }
                Stage::Failed(why) => {
                    ui.label(format!("This did not work: {why}"));
                }
            });
                parts.actions(ui, |ui| match &state.stage {
                    Stage::Closed => {}
                    Stage::Looking => {
                        if ui.button("Stop").clicked()
                            && let Some(cancel) = &state.cancel
                        {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    Stage::List => {
                        let Some(list) = state.list.as_ref() else {
                            close |= ui.button("Close").clicked();
                            return;
                        };
                        if everything_button(
                            ui,
                            &list.everything(state.everything_empty, &state.empty_records),
                        ) {
                            next = Some(Stage::ConfirmEverything);
                        }
                        let folders = list.totals(&state.chosen).folders;
                        if ui
                            .add_enabled(
                                folders > 0,
                                egui::Button::new(format!(
                                    "Clean up ticked folders ({folders})\u{2026}"
                                )),
                            )
                            .clicked()
                        {
                            next = Some(Stage::Confirm);
                        }
                        if ui.button("Look again").clicked() {
                            action = Some(look);
                        }
                        if !list.looked_everywhere
                            && ui
                                .button("Look through every folder too")
                                .on_hover_text(
                                    "Also finds empty folders that games did not leave. Every \
                                 folder on your game drives is read, which takes a while on \
                                 large drives.",
                                )
                                .clicked()
                        {
                            action = Some(look_everywhere);
                        }
                        close |= ui.button("Close").clicked();
                    }
                    Stage::Confirm => {
                        if ui.button("Clean up").clicked() {
                            action = Some(clean_up);
                        }
                        if ui.button("Back").clicked() {
                            next = Some(Stage::List);
                        }
                    }
                    Stage::ConfirmEverything => {
                        let ready = state.list.as_ref().is_some_and(|list| {
                            !list
                                .everything(state.everything_empty, &state.empty_records)
                                .nothing_to_do()
                        });
                        if ui
                            .add_enabled(ready, egui::Button::new("Clean Up Everything"))
                            .clicked()
                        {
                            action = Some(clean_everything);
                        }
                        if ui.button("Back").clicked() {
                            next = Some(Stage::List);
                        }
                    }
                    Stage::Working => {
                        if ui.button("Stop after this step").clicked()
                            && let Some(cancel) = &state.cancel
                        {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    Stage::Checksums(preview) => {
                        if ui
                            .add_enabled(preview.resolves > 0, egui::Button::new("Use them"))
                            .clicked()
                        {
                            action = Some(use_chosen_checksums);
                        }
                        if ui.button("Back").clicked() {
                            next = Some(Stage::List);
                        }
                    }
                    Stage::Done(done) => {
                        if ui.button("Undo now").clicked() {
                            undo_receipt = Some(done.receipt.clone());
                        }
                        if ui.button("Look again").clicked() {
                            action = Some(look);
                        }
                        close |= ui.button("Close").clicked();
                    }
                    Stage::Undone(_) => close |= ui.button("Close").clicked(),
                    Stage::Failed(_) => {
                        if ui.button("Look again").clicked() {
                            action = Some(look);
                        }
                        close |= ui.button("Close").clicked();
                    }
                });
            },
        );
        // Not while records are being changed: Stop is the way out of that.
        if escape && !matches!(state.stage, Stage::Working) {
            if let Some(cancel) = &state.cancel {
                cancel.store(true, Ordering::Relaxed);
            }
            state.job = None;
            close = true;
        }
        if let Some(list) = state.list.as_mut() {
            list.use_romm = use_romm;
        }
        if let Some(stage) = next {
            state.stage = stage;
        }
        if let Some(action) = action {
            action(state, ctx);
        }
        if let Some(receipt) = undo_receipt {
            undo(state, ctx, receipt);
        }
        if close {
            state.stage = Stage::Closed;
            state.list = None;
            state.chosen.clear();
        }
        std::mem::take(&mut state.reload)
    })
}

fn kind_text(kind: &FolderKind) -> String {
    let words = kind.words();
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn draw_list(ui: &mut egui::Ui, list: &FolderList, chosen: &mut BTreeSet<String>) {
    let eligible = list.rows.iter().filter(|row| row.eligible()).count();
    let hand = list
        .rows
        .iter()
        .filter(|row| row.eligible() && by_hand(row))
        .count();
    if list.rows.is_empty() {
        ui.strong("Nothing to clean up: no folder has out-of-date records, and no empty folders were found.");
        return;
    }
    ui.label(format!(
        "{} found, {} can be cleaned up. Tick the ones to clean up.",
        plural(list.rows.len(), "folder", "folders"),
        eligible
    ));
    if hand > 0 {
        ui.weak(format!(
            "{} of them are ticked by hand: their games may have moved, or they are empty \
             folders directly in a game folder.",
            hand
        ));
    }
    if list.looked_everywhere {
        ui.weak("Empty folders: every game folder was looked through.");
    } else {
        ui.weak(format!(
            "Empty folders: looked for in the {} games left. \"Look through every folder too\" \
             finds the rest.",
            plural(list.folders_to_look_in, "folder", "folders")
        ));
    }
    if list.stopped {
        ui.weak("The look for empty folders was stopped before the end: some may not be listed.");
    }
    for folder in &list.not_there {
        ui.weak(format!(
            "{} is not there now; its drive may be disconnected. Nothing in it is listed or changed.",
            folder.display()
        ));
    }
    for folder in &list.drive_places {
        ui.weak(format!(
            "{} is where a drive belongs and it is not connected now: it is kept.",
            folder.display()
        ));
    }
    let row_height = ui.text_style_height(&egui::TextStyle::Body) * 3.2;
    egui::ScrollArea::vertical()
        .min_scrolled_height(120.0)
        .max_height(380.0)
        .auto_shrink([false, true])
        .show_rows(ui, row_height, list.rows.len(), |ui, range| {
            for row in &list.rows[range] {
                ui.horizontal(|ui| {
                    let mut ticked = chosen.contains(&row.key);
                    if ui
                        .add_enabled(row.eligible(), egui::Checkbox::without_text(&mut ticked))
                        .changed()
                    {
                        if ticked {
                            chosen.insert(row.key.clone());
                        } else {
                            chosen.remove(&row.key);
                        }
                    }
                    ui.vertical(|ui| {
                        ui.strong(row.folder.display().to_string());
                        let mut line = kind_text(&row.kind);
                        if let Some(to) = &row.moved_to {
                            line.push_str(&format!(" · may have moved to {}", to.display()));
                        }
                        if !row.is_empty_folder() {
                            line.push_str(&format!(
                                " · {}",
                                plural(row.records, "record", "records")
                            ));
                        }
                        ui.label(line);
                        let mut what = Vec::new();
                        if row.combine_count() > 0 {
                            what.push(format!(
                                "{} to combine",
                                plural(row.combine_count(), "record", "records")
                            ));
                        }
                        if row.retire_count() > 0 {
                            what.push(format!(
                                "{} to remove",
                                plural(row.retire_count(), "record", "records")
                            ));
                        }
                        if row.retired_possible_moves > 0 {
                            what.push(format!(
                                "{} may have moved (name and size only)",
                                row.retired_possible_moves
                            ));
                        }
                        if !row.kept.is_empty() {
                            what.push(format!("{} kept", row.kept.len()));
                        }
                        let attached = &row.retired_with_them;
                        if attached.platform_assignments
                            + attached.dat_identities
                            + attached.verified_identity_facts
                            + attached.screenscraper_enrichments
                            > 0
                        {
                            what.push(format!(
                                "attached: {} system choices, {} identities, {} details",
                                attached.platform_assignments,
                                attached.dat_identities + attached.verified_identity_facts,
                                attached.screenscraper_enrichments
                            ));
                        }
                        match &row.why_not {
                            Some(why) => {
                                ui.weak(format!("Not now: {why}"));
                            }
                            None if !what.is_empty() => {
                                ui.weak(what.join(" · "));
                            }
                            None => {}
                        }
                    });
                });
            }
        });
}

/// History: every folder clean-up, newest first, with its one Undo.
pub(super) fn history_rows(ui: &mut egui::Ui, runs: &[FolderCleanupRun]) {
    for run in runs {
        // Undo first and the words wrapped after it: however long they are,
        // Undo is never pushed out of the window.
        ui.horizontal_top(|ui| {
            let mut text = if run.automatic {
                format!(
                    "{}: after a scan, EmuWiz combined {} (proven by its rename history or the same checksum)",
                    run.created_at,
                    plural(run.combined, "moved game with its new place", "moved games with their new place")
                )
            } else if run.everything {
                format!(
                    "{}: Clean Up Everything: {} removed, {} combined, {} removed",
                    run.created_at,
                    plural(run.retired, "record", "records"),
                    plural(run.combined, "moved game", "moved games"),
                    plural(run.empty_folders, "empty folder", "empty folders")
                )
            } else {
                format!(
                    "{}: folder clean-up of {}: {} combined, {} removed, {} removed",
                    run.created_at,
                    plural(run.folders, "folder", "folders"),
                    plural(run.combined, "moved game", "moved games"),
                    plural(run.retired, "record", "records"),
                    plural(run.empty_folders, "empty folder", "empty folders")
                )
            };
            if run.stopped.is_some() {
                text.push_str(" (stopped part-way)");
            }
            if run.undone {
                text.push_str(" (undone)");
            }
            if !run.undone && ui.button("Undo").clicked() {
                let ctx = ui.ctx().clone();
                let receipt = run.receipt.clone();
                with_state(|state| {
                    if state.job.is_none() {
                        undo(state, &ctx, receipt);
                    }
                });
            }
            ui.add(egui::Label::new(text).wrap());
        });
    }
}

#[cfg(test)]
mod everything_tests {
    use super::*;

    #[test]
    fn clean_up_everything_shows_its_counts_to_confirm_first() {
        let something = backend::EverythingTotals {
            retire: 2,
            ..Default::default()
        };
        let nothing = backend::EverythingTotals::default();
        assert!(matches!(
            after_look(true, &something),
            Stage::ConfirmEverything
        ));
        assert!(matches!(after_look(true, &nothing), Stage::List));
        assert!(matches!(after_look(false, &something), Stage::List));
    }

    /// The longest lines at the narrowest usual windows: Undo and the words
    /// stay inside the page, beside the sidebar.
    #[test]
    fn undo_of_a_clean_up_is_inside_the_page_however_long_its_line_is() {
        let run = |everything, automatic| FolderCleanupRun {
            receipt: "/made/up/receipt.json".into(),
            created_at: "2026-01-01T00:00:00.000000Z".into(),
            folders: 123_456,
            combined: 123_456,
            retired: 123_456,
            empty_folders: 123_456,
            stopped: Some("stopped".into()),
            automatic,
            everything,
            undone: false,
        };
        let runs = [run(true, false), run(false, true), run(false, false)];
        const SIDEBAR: f32 = 280.0;
        for width in [1280.0_f32, 1024.0] {
            let ctx = egui::Context::default();
            let mut page = egui::Rect::NOTHING;
            let mut output = egui::FullOutput::default();
            for _ in 0..3 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 720.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::SidePanel::left("sidebar")
                            .exact_width(SIDEBAR)
                            .show(ctx, |_| {});
                        egui::CentralPanel::default().show(ctx, |ui| {
                            page = ui.max_rect();
                            history_rows(ui, &runs);
                        });
                    },
                );
            }
            assert!(page.max.x <= width && page.width() > 600.0, "{page:?}");
            let (mut undos, mut lines) = (0, 0);
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(
                        page.expand(0.5).contains_rect(rect),
                        "{:?} is outside the page at {width}: {rect:?}",
                        text.galley.text()
                    );
                    if text.galley.text() == "Undo" {
                        undos += 1;
                    } else {
                        lines += 1;
                    }
                }
            }
            assert_eq!((undos, lines), (runs.len(), runs.len()), "at {width}");
        }
    }

    #[test]
    fn a_look_says_what_it_does_and_how_far_it_is() {
        let at = |done, total| CleanupProgress {
            done,
            total,
            step: "Looking",
        };
        assert_eq!(looking_line(Some(&at(0, 0)), false), "Looking…");
        assert_eq!(looking_line(Some(&at(5, 9)), false), "Looking (5 of 9)");
        assert_eq!(
            looking_line(Some(&at(5, 0)), false),
            "Looking (5 folders looked at)"
        );
    }

    /// The texts `show` draws in a window of this height, with their place.
    fn drawn(stage: Stage, list: FolderList, height: f32) -> Vec<(String, egui::Rect)> {
        reset();
        with_state(|state| {
            state.stage = stage;
            state.list = Some(list);
            state.everything_empty = true;
        });
        let ctx = egui::Context::default();
        let mut output = egui::FullOutput::default();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, height),
                )),
                ..Default::default()
            };
            output = ctx.run(input, |ctx| {
                show(ctx);
            });
        }
        reset();
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    text.galley
                        .rect
                        .translate(text.pos.to_vec2())
                        .intersect(shape.clip_rect),
                )),
                _ => None,
            })
            .collect()
    }

    /// Owner, r11: removing EmuWiz's records is never taken for deleting
    /// game files.
    #[test]
    fn every_page_says_first_that_no_game_file_is_deleted_or_moved() {
        let list = || {
            let mut list = FolderList::default();
            list.empty_records.only_trace = 3;
            list
        };
        for (name, stage) in [
            ("list", (|| Stage::List) as fn() -> Stage),
            ("folders", || Stage::Confirm),
            ("everything", || Stage::ConfirmEverything),
        ] {
            let small = drawn(stage(), list(), 720.0);
            let (_, place) = small
                .iter()
                .find(|(text, _)| text == NO_FILES)
                .unwrap_or_else(|| panic!("{name}: {small:?}"));
            assert!(place.height() > 5.0, "{name}: seen without scrolling");
            for (text, at) in &small {
                let first = !text.to_lowercase().contains("remove") || at.top() > place.top();
                assert!(first, "{name}: {text}");
            }
            let all = drawn(stage(), list(), 4000.0);
            for (text, _) in &all {
                removes_records(text);
            }
            if name != "folders" {
                assert!(
                    all.iter()
                        .any(|(text, _)| text.contains("Remove old records"))
                );
            }
        }
    }

    /// Whatever is removed is a record, or a folder with nothing in it.
    fn removes_records(text: &str) {
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("remove") || lower.contains("record") || lower.contains("empty folder"),
            "{text}"
        );
        assert!(!lower.contains("delete") || text == NO_FILES, "{text}");
    }

    #[test]
    fn every_line_with_counts_names_records_as_what_is_removed() {
        let lines = everything_lines(&backend::EverythingTotals {
            retire: 5,
            waiting: 4,
            stays: 4,
            ..Default::default()
        });
        assert!(lines.iter().any(|line| line.contains("already gone")));
        for line in lines {
            removes_records(&line);
        }
    }

    #[test]
    fn a_refusal_is_said_in_its_own_words() {
        let error = archivefs_core::ArchiveFsError::Config("Nothing was changed.".into());
        assert_eq!(plain(error), "Nothing was changed.");
    }

    #[test]
    fn every_entry_has_its_count_and_what_stays_says_why() {
        let totals = backend::EverythingTotals {
            combine: 3,
            proofs: backend::Proofs {
                renamed: 2,
                romm: 1,
                ..Default::default()
            },
            retire: 680,
            stays: 40,
            preserved: 25,
            uncertain: 12,
            waiting: 3,
            copies: 12,
            not_connected: 9,
            kept: KeptReasons {
                same_name_size_date: 714,
                nothing_like_it: 6,
                ..KeptReasons::default()
            },
            ..Default::default()
        };
        let kept = kept_lines(&totals.kept);
        assert_eq!(kept.len(), 2, "only reasons that have any: {kept:?}");
        assert!(kept[0].starts_with("714: ") && kept[0].contains("not compared"));
        let lines = everything_lines(&totals);
        assert!(lines[0].starts_with("Combine moved games: 3."), "{lines:?}");
        assert!(lines[0].contains("2 by EmuWiz's own rename history; 1 by a checksum RomM"));
        assert!(lines[1].starts_with("Remove old records with nothing on them: 680."));
        assert!(lines[2].starts_with("Keep: 25.") && lines[3].ends_with("left as they are: 12"));
        assert!(
            lines[4].starts_with("Records that") && lines[4].ends_with("below: 3"),
            "{lines:?}"
        );
        assert!(lines[5].contains("stay, 12: ") && lines[5].contains("copies"));
        assert!(lines[6].contains("stay, 9: ") && lines[6].contains("not be connected"));
        assert_eq!(lines.len(), 7, "a busy drive only when there is one");
        assert_eq!(totals.records(), 683);
        let zero = everything_lines(&backend::EverythingTotals::default());
        assert_eq!(zero.len(), 4, "nothing waits for a tick");
        assert!(
            zero[0].starts_with("Combine moved games: 0."),
            "zero is said"
        );
    }
}

//! "Clean Up Library", the one window for it: what is proven is cleaned up
//! with one press; what is not certain is kept, and can be reviewed when the
//! person wants to. Folders, reasons and checksums are under Advanced. One
//! backup, one History entry and one Undo. All work runs on a worker thread
//! through `archivefs_core::library_cleanup::folders`; this file only draws.
//! Records only: no game file is ever deleted.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::library_cleanup::CleanupProgress;
use archivefs_core::library_cleanup::folders::{
    self as backend, FolderCleanup, FolderCleanupRun, FolderKind, FolderList, FolderUndo, Places,
};
use archivefs_core::library_cleanup::kept_reasons::KeptReasons;
use archivefs_core::library_cleanup::romm_import::{self, ChecksumPreview};
use eframe::egui;

use super::browse_play::thousands;

enum Stage {
    Closed,
    Looking,
    /// What was found, with the one recommended action.
    Ready,
    /// The folders ticked under Advanced.
    Confirm,
    /// The person chose more than the proven moves: asked once more.
    ConfirmMore,
    Working,
    Undoing,
    /// What a chosen file of RomM checksums would add.
    Checksums(ChecksumPreview),
    Done {
        done: FolderCleanup,
        /// Old records left as they were.
        kept: usize,
    },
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
    /// When the running work began, for the time it says.
    since: Option<std::time::Instant>,
    reload: bool,
    /// The clean-up also removes the empty folders games left (off by
    /// default: the rest are database repairs only).
    everything_empty: bool,
    /// "Return to my games" was pressed.
    to_games: bool,
    /// Folders whose empty old records are ticked for removal.
    empty_records: BTreeSet<PathBuf>,
    /// Files of RomM checksums the person added.
    added_checksums: usize,
    look_again: bool,
    /// Old records the running clean-up leaves as they are.
    kept: usize,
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
            since: None,
            reload: false,
            everything_empty: false,
            to_games: false,
            empty_records: BTreeSet::new(),
            added_checksums: 0,
            look_again: false,
            kept: 0,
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
        state.stage = Stage::Ready;
        state.list = Some(list);
    });
}

/// A clean-up that never ends, for tests of what is said meanwhile.
#[cfg(test)]
pub(super) fn pretend_cleaning_for_test() {
    with_state(|state| {
        let (send, receive) = channel();
        std::mem::forget(send);
        state.stage = Stage::Working;
        state.job = Some(receive);
    });
}

/// The end page of a clean-up that combined `combined` games.
#[cfg(test)]
pub(super) fn show_done_for_test(combined: usize) {
    with_state(|state| {
        state.stage = Stage::Done {
            done: FolderCleanup {
                receipt: "/made/up/receipt.json".into(),
                combined,
                retired: 0,
                not_checked: 0,
                changed: 0,
                folders_removed: 0,
                folders_left: Vec::new(),
                stopped: None,
            },
            kept: 40,
        };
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
    state.since = Some(std::time::Instant::now());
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
    state.stage = Stage::Looking;
    // Interface tests look at the window; they never read a library.
    if cfg!(test) {
        return;
    }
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
        if changes_library(&state.stage) {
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

/// Whether a look, a clean-up or its Undo is running: a person's own work.
pub(super) fn working() -> bool {
    with_state(|state| state.job.is_some())
}

/// Whether the library is being changed now.
pub(super) fn changing() -> bool {
    with_state(|state| state.job.is_some() && changes_library(&state.stage))
}

fn changes_library(stage: &Stage) -> bool {
    matches!(stage, Stage::Working | Stage::Undoing)
}

/// What the status bar and Activity say while this window works.
pub(super) fn work_line() -> Option<&'static str> {
    with_state(|state| {
        state.job.as_ref()?;
        Some(match state.stage {
            Stage::Working => "Cleaning up your library",
            Stage::Undoing => "Undoing a library clean-up",
            _ => "Checking what can be cleaned up in your library",
        })
    })
}

/// Whether "Return to my games" was pressed since this was last asked.
pub(super) fn take_to_games() -> bool {
    with_state(|state| std::mem::take(&mut state.to_games))
}

/// Opens the window for `folder` (from the game folders page): Advanced is
/// open, and its proven moves are ticked there.
pub(super) fn open_for(ctx: &egui::Context, folder: Option<PathBuf>) {
    with_state(|state| {
        if state.job.is_some() || !matches!(state.stage, Stage::Closed) {
            return;
        }
        state.focus = folder;
        look(state, ctx);
    });
}

fn clean_up(state: &mut State, ctx: &egui::Context) {
    let Some(list) = state.list.clone() else {
        return;
    };
    let chosen = state.chosen.clone();
    state.kept = 0;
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

/// The main button: one run for the proven moves, and for what the person
/// chose besides them.
fn clean_everything(state: &mut State, ctx: &egui::Context) {
    let Some(list) = state.list.clone() else {
        return;
    };
    let empty_folders = state.everything_empty;
    let old = state.empty_records.clone();
    state.kept = list.everything(empty_folders, &old).stays;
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

/// Every figure, and what is known of the records that stay.
fn details_card(ui: &mut egui::Ui, totals: &backend::EverythingTotals, empty: &mut bool) {
    ui.strong("What was found, in detail");
    for line in everything_lines(totals) {
        ui.label(line);
    }
    let kept = kept_lines(&totals.kept);
    if !kept.is_empty() {
        egui::CollapsingHeader::new(format!(
            "What is known of the {} old entries without proof",
            thousands(totals.kept.total())
        ))
        .id_salt("cleanup-kept-reasons")
        .show(ui, |ui| {
            for line in kept {
                ui.label(line);
            }
        });
    }
    ui.checkbox(
        empty,
        "Also remove the empty folders games left (folders with nothing at all in them)",
    );
}

/// The first thing on the page: what was found, and what cleaning it up means.
fn offer_words(totals: &backend::EverythingTotals, incomplete: bool) -> (String, Vec<String>) {
    let n = totals.combine;
    if n == 0 {
        // Entries nothing is proven for are not "in order" (owner, 2027-01-02).
        let unsettled = totals.stays + totals.retire;
        return if unsettled > 0 {
            (
                format!(
                    "No certain move found. {} not settled yet",
                    plural(unsettled, "old entry is", "old entries are")
                ),
                vec![
                    "EmuWiz cannot show what became of these games, so it leaves their entries \
                     as they are. They are listed by kind below."
                        .into(),
                ],
            )
        } else if incomplete {
            (
                "Nothing to clean up so far".into(),
                vec!["Some storage gave no clear answer, so this may not be everything.".into()],
            )
        } else {
            (
                "Nothing needs cleaning up".into(),
                vec!["Every game EmuWiz knows has moved is already in order.".into()],
            )
        };
    }
    (
        format!(
            "{} can be cleaned up",
            plural(n, "moved game", "moved games")
        ),
        Vec::new(),
    )
}

/// The storage that gave no answer, or is away: said beside the count.
fn incomplete_words(totals: &backend::EverythingTotals, list: &FolderList) -> Option<String> {
    if totals.drive_busy > 0 {
        return Some(format!(
            "This count may not be complete: a drive did not answer in time, so {} left out. \
             Nothing on it is changed. You can check again in a moment.",
            plural(totals.drive_busy, "entry is", "entries are")
        ));
    }
    if totals.not_connected > 0 || !list.not_there.is_empty() {
        let which = match list.not_there.as_slice() {
            [] => String::new(),
            [one] => format!(": {}", one.display()),
            [one, more @ ..] => format!(
                ": {} and {}",
                one.display(),
                plural(more.len(), "other folder", "other folders")
            ),
        };
        return Some(format!(
            "Some of your storage is not connected{which}. Its games are not counted as missing, \
             and nothing of them is changed."
        ));
    }
    None
}

/// The words of the main button. "\u{2026}" when it asks once more first.
fn main_action(totals: &backend::EverythingTotals) -> Option<String> {
    if totals.nothing_to_do() {
        return None;
    }
    if !chose_more(totals) {
        return Some(format!(
            "Clean up {}",
            plural(totals.combine, "moved game", "moved games")
        ));
    }
    let mut parts = Vec::new();
    if totals.records() > 0 {
        parts.push(plural(totals.records(), "old entry", "old entries"));
    }
    if totals.empty_folders > 0 {
        parts.push(plural(
            totals.empty_folders,
            "empty folder",
            "empty folders",
        ));
    }
    Some(format!("Clean up {}\u{2026}", parts.join(" and ")))
}

/// More than the moves EmuWiz can prove by itself was chosen.
fn chose_more(totals: &backend::EverythingTotals) -> bool {
    totals.retire + totals.empty_folders + totals.proofs.romm > 0
}

/// What the confirmation of a wider choice says will happen.
fn more_lines(totals: &backend::EverythingTotals) -> Vec<String> {
    let mut lines = Vec::new();
    let sure = totals.combine.saturating_sub(totals.proofs.romm);
    if sure > 0 {
        lines.push(format!(
            "\u{2022} {}: the old entry is joined with the current one.",
            plural(sure, "moved game", "moved games")
        ));
    }
    if totals.proofs.romm > 0 {
        lines.push(format!(
            "\u{2022} {} found by the checksums of an earlier RomM import: joined the same way.",
            plural(totals.proofs.romm, "moved game", "moved games")
        ));
    }
    if totals.retire > 0 {
        lines.push(format!(
            "\u{2022} {} you chose: removed from EmuWiz's list of games. Their files were already \
             gone, and nothing proves where the games went.",
            plural(totals.retire, "old entry", "old entries")
        ));
    }
    if totals.empty_folders > 0 {
        lines.push(format!(
            "\u{2022} {}: removed from your drive. Nothing at all is in them.",
            plural(totals.empty_folders, "empty folder", "empty folders")
        ));
    }
    lines
}

/// What was really done, for the last page.
fn done_lines(done: &FolderCleanup, kept: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if done.combined > 0 {
        lines.push(format!(
            "\u{2022} {} one entry each, at the new place.",
            plural(done.combined, "moved game now has", "moved games now have")
        ));
    }
    if done.retired > 0 {
        lines.push(format!(
            "\u{2022} {} removed from EmuWiz's list.",
            plural(done.retired, "old entry was", "old entries were")
        ));
    }
    if done.folders_removed > 0 {
        lines.push(format!(
            "\u{2022} {} removed from your drive.",
            plural(
                done.folders_removed,
                "empty folder was",
                "empty folders were"
            )
        ));
    }
    if lines.is_empty() {
        lines.push("\u{2022} Nothing was changed.".into());
    }
    if done.not_checked > 0 {
        lines.push(format!(
            "\u{2022} {} left alone: the drive gave no clear answer.",
            plural(done.not_checked, "old entry was", "old entries were")
        ));
    }
    if done.changed > 0 {
        lines.push(format!(
            "\u{2022} {} left alone: something about them changed since the count.",
            plural(done.changed, "old entry was", "old entries were")
        ));
    }
    if kept > 0 {
        lines.push(format!(
            "\u{2022} {} kept, as before.",
            plural(kept, "old entry is", "old entries are")
        ));
    }
    lines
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
            "Old entries you could choose to remove, under the optional review: {}",
            totals.waiting
        ));
    }
    if totals.romm_waiting > 0 {
        lines.push(format!(
            "Could be joined too if you choose the RomM checksums, under the optional review: {}",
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
            "their drive did not answer yet. Press Check again in a moment",
        ),
    ] {
        if count > 0 {
            lines.push(format!("  Of all that stay, {count}: {why}"));
        }
    }
    lines
}

fn undo(state: &mut State, ctx: &egui::Context, receipt: PathBuf) {
    state.stage = Stage::Undoing;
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

/// "Select all eligible": the folders whose clean-up is plain
/// ([`FolderRow::is_plain`]). Folders with records to remove, and empty
/// folders directly in a game folder (perhaps waiting for a system's first
/// game), are ticked by hand or with their own button.
///
/// [`FolderRow::is_plain`]: archivefs_core::library_cleanup::folders::FolderRow::is_plain
fn select_all(list: &FolderList) -> BTreeSet<String> {
    list.rows
        .iter()
        .filter(|row| row.is_plain())
        .map(|row| row.key.clone())
        .collect()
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
    let mut stopped = false;
    if let Some(job) = &state.job {
        loop {
            match job.try_recv() {
                Ok(msg) => messages.push(msg),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stopped = true;
                    break;
                }
            }
        }
    }
    for msg in messages {
        match msg {
            Msg::NoFile => {
                state.stage = Stage::Ready;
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
                        .filter(|row| {
                            // Never a removal: only what is proven.
                            row.is_plain() && row.folder.starts_with(folder)
                        })
                        .map(|row| row.key.clone())
                        .collect(),
                    None => BTreeSet::new(),
                };
                // Nothing that is not proven is ever chosen beforehand.
                state.empty_records.clear();
                state.everything_empty = false;
                state.stage = Stage::Ready;
                state.list = Some(list);
                state.added_checksums = database_path().map_or(0, |path| romm_import::added(&path));
                state.job = None;
            }
            Msg::Cleaned(Ok(done)) => {
                state.stage = Stage::Done {
                    done,
                    kept: state.kept,
                };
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
                state.stage = Stage::Ready;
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
    if stopped && state.job.take().is_some() {
        state.reload = true;
        state.stage = Stage::Failed(unexpected_end(changes_library(&state.stage)));
    }
}

/// A worker that ended without saying how: never waited for any longer.
fn unexpected_end(changing: bool) -> String {
    if changing {
        "The clean-up stopped unexpectedly. See History & Undo for what it did, and check again \
         before you clean up once more."
            .into()
    } else {
        "The check stopped unexpectedly. Nothing was changed. You can check again.".into()
    }
}

/// The steps of a look in their order, as the engine names them, and what a
/// person reads. A clean-up goes through the same ones again first.
const STEPS: [(&str, &str); 11] = [
    (
        "Reading your library's records",
        "Reading EmuWiz's list of your games",
    ),
    (
        "Following EmuWiz's rename history",
        "Following the renames EmuWiz made",
    ),
    (
        "Comparing the checksums RomM read",
        "Comparing what is known about each game",
    ),
    (
        "Looking whether the drives are there",
        "Checking that your drives are connected",
    ),
    (
        "Looking whether each game is still there",
        "Checking that each game is still there",
    ),
    (
        "Comparing old records with the games you have",
        "Comparing old entries with the games you have",
    ),
    (
        "Looking at the folders taken out of your settings",
        "Looking at folders you no longer use",
    ),
    ("Sorting the old records", "Sorting the old entries"),
    (
        "Putting the folders together",
        "Putting the results together",
    ),
    (
        "Looking for old records with nothing on them",
        "Looking at the entries EmuWiz is not certain about",
    ),
    ("Looking for empty folders", "Looking for empty folders"),
];

/// What the running work is doing, in a person's words, and how far it is
/// where that is known.
fn progress_words(progress: Option<&CleanupProgress>, changing: bool) -> (String, Option<f32>) {
    let Some(p) = progress else {
        return ("Opening your library\u{2026}".into(), None);
    };
    let share = (p.total > 0 && p.done > 0).then(|| p.done as f32 / p.total as f32);
    let count = match (p.done, p.total) {
        (0, _) => String::new(),
        (done, 0) => format!(" ({})", thousands(done)),
        (done, total) => format!(" ({} of {})", thousands(done), thousands(total)),
    };
    let words = match STEPS.iter().position(|(step, _)| *step == p.step) {
        Some(at) if changing => format!("Checking everything once more: {}", STEPS[at].1),
        Some(at) => format!("Step {} of {}: {}", at + 1, STEPS.len(), STEPS[at].1),
        None => p.step.to_string(),
    };
    (format!("{words}{count}"), share)
}

fn time_words(seconds: u64) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} seconds so far"),
        (m, s) => format!("{m} min {s} s so far"),
    }
}

/// The running work: what it does, how far it is and how long it has taken.
fn progress_card(
    ui: &mut egui::Ui,
    progress: Option<&CleanupProgress>,
    since: Option<std::time::Instant>,
    changing: bool,
) {
    let (words, share) = progress_words(progress, changing);
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(words);
    });
    if let Some(share) = share {
        ui.add(egui::ProgressBar::new(share).show_percentage());
    }
    if let Some(since) = since {
        ui.weak(time_words(since.elapsed().as_secs()));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
    }
}

/// The four kinds a person may confuse, each with its count and what becomes
/// of it. Real duplicate files are not part of the clean-up at all.
fn kinds(totals: &backend::EverythingTotals) -> [(String, String); 3] {
    let left = totals.waiting + totals.romm_waiting;
    let old = totals.stays.saturating_sub(left);
    // A possible match the person chose stays one: it is never "confirmed".
    let maybe = left + totals.retire + totals.proofs.romm;
    let moved = totals.combine.saturating_sub(totals.proofs.romm);
    [
        (
            format!("Moved games, confirmed: {}", thousands(moved)),
            "EmuWiz knows for certain where each of these games is now. Cleaning up joins its old \
             entry with the current one and keeps its details, collections and history."
                .into(),
        ),
        (
            format!("Possible matches, not certain: {}", thousands(maybe)),
            "These old entries look like games you have, but nothing proves it. They are kept \
             unless you choose otherwise."
                .into(),
        ),
        (
            format!("Old entries without a match: {}", thousands(old)),
            "EmuWiz could not tell where these went, or they hold something worth keeping. They \
             are kept. You don't need to do anything."
                .into(),
        ),
    ]
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        thousands(count),
        if count == 1 { one } else { many }
    )
}

/// Said first on the list and on both pages that ask, before any count.
const NO_FILES: &str = "Your game files and saves are not deleted or moved. Only EmuWiz's own list of your games changes.";
const BACK_AGAIN: &str =
    "EmuWiz makes a backup of its list first, and you can undo the clean-up in History.";

fn no_files(ui: &mut egui::Ui) {
    ui.strong(NO_FILES);
    ui.label(BACK_AGAIN);
    ui.add_space(4.0);
}

/// The one title, whatever the window was opened from and whatever it shows.
pub(super) const TITLE: &str = "Clean Up Library";
pub(super) const WINDOW: &str = "clean-up-library";
const TO_GAMES: &str = "Return to my games";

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
        let mut to_games = false;
        let mut action: Option<fn(&mut State, &egui::Context)> = None;
        let mut next: Option<Stage> = None;
        let mut undo_receipt: Option<PathBuf> = None;
        let mut use_romm = state.list.as_ref().is_some_and(|list| list.use_romm);
        let escape = super::cleanup_window::show(ctx, WINDOW, TITLE, 720.0, |ui, parts| {
            parts.body(ui, |ui| match &state.stage {
                Stage::Closed => {}
                Stage::Looking => {
                    progress_card(ui, state.progress.as_ref(), state.since, false);
                    ui.label(
                        "EmuWiz is finding out where your moved games are now. With a large library \
                         this takes a few minutes. Nothing is changed while it looks.",
                    );
                }
                Stage::Ready => {
                    let Some(list) = state.list.as_ref() else {
                        return;
                    };
                    let totals = list.everything(state.everything_empty, &state.empty_records);
                    let incomplete = incomplete_words(&totals, list);
                    let (heading, words) = offer_words(&totals, incomplete.is_some());
                    ui.label(egui::RichText::new(heading).size(crate::ui::page_kit::H3).strong());
                    for line in words {
                        ui.label(line);
                    }
                    no_files(ui);
                    if let Some(words) = incomplete {
                        ui.colored_label(ui.visuals().warn_fg_color, words);
                        if ui.button("Check again").clicked() {
                            action = Some(look);
                        }
                    }
                    let [moved, maybe, old] = kinds(&totals);
                    if totals.combine > totals.proofs.romm {
                        kind_row(ui, &moved);
                    }
                    if totals.stays + totals.retire + totals.proofs.romm > 0 {
                        kind_row(ui, &maybe);
                        if totals.waiting + totals.romm_waiting + totals.retire > 0
                            || list.use_romm
                            || !list.empty_records.not_judged.is_empty()
                        {
                            egui::CollapsingHeader::new("Optional: review the possible matches")
                                .id_salt("cleanup-optional")
                                .show(ui, |ui| {
                                    ui.label("Nothing here is chosen unless you tick it.");
                                    romm_choice(ui, list.romm_moves(), &mut use_romm);
                                    super::cleanup_empty_records_ui::card(
                                        ui,
                                        &list.empty_records,
                                        &mut state.empty_records,
                                    );
                                });
                        }
                        kind_row(ui, &old);
                    }
                    super::playlist_repair_card::card(ui);
                    kind_row(
                        ui,
                        &(
                            "Duplicate files on your drives: not part of this".into(),
                            "Real files that take up space, not entries in a list. This clean-up \
                             never touches them."
                                .into(),
                        ),
                    );
                    if ui.button("Go to Duplicates").clicked() {
                        super::cleanup_duplicates_ui::want_identical(ui.ctx());
                    }
                    ui.add_space(8.0);
                    egui::CollapsingHeader::new("Advanced: details, folders and duplicate files")
                        .id_salt(("cleanup-advanced", state.focus.is_some()))
                        .default_open(state.focus.is_some())
                        .show(ui, |ui| {
                            details_card(ui, &totals, &mut state.everything_empty);
                            ui.add_space(6.0);
                            if let Some(asked) = checksums_card(ui, state.added_checksums) {
                                action = Some(asked);
                            }
                            ui.add_space(6.0);
                            super::cleanup_duplicates_ui::card(ui);
                            ui.add_space(6.0);
                            match folders_part(ui, list, &mut state.chosen) {
                                Some(FoldersAsk::CleanUp) => next = Some(Stage::Confirm),
                                Some(FoldersAsk::CheckAgain) => action = Some(look),
                                Some(FoldersAsk::Everywhere) => action = Some(look_everywhere),
                                None => {}
                            }
                        });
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
                Stage::ConfirmMore => {
                    let Some(list) = state.list.as_ref() else {
                        return;
                    };
                    let t = list.everything(state.everything_empty, &state.empty_records);
                    ui.strong("Clean up everything you chose?");
                    no_files(ui);
                    for line in more_lines(&t) {
                        ui.label(line);
                    }
                }
                Stage::Working | Stage::Undoing => {
                    if matches!(state.stage, Stage::Undoing) {
                        ui.strong("Putting everything back");
                    } else {
                        ui.strong("Cleaning up your library");
                    }
                    progress_card(ui, state.progress.as_ref(), state.since, true);
                }
                Stage::Checksums(preview) => {
                    ui.strong("Use these RomM checksums?");
                    ui.add_space(4.0);
                    for line in checksum_lines(preview) {
                        ui.label(line);
                    }
                    ui.label("Using them changes none of your records. EmuWiz looks again and shows the new counts before you clean up.");
                }
                Stage::Done { done, kept } => {
                    let heading = if done.stopped.is_some() {
                        "The clean-up stopped part-way"
                    } else {
                        "Your library is cleaned up"
                    };
                    ui.label(egui::RichText::new(heading).size(crate::ui::page_kit::H3).strong());
                    for line in done_lines(done, *kept) {
                        ui.label(line);
                    }
                    if let Some(why) = &done.stopped {
                        ui.label(why);
                    }
                    ui.add_space(6.0);
                    ui.label("Your game files and saves were not deleted or moved.");
                    ui.label("Changed your mind? Undo is in History & Undo, under Library clean-ups.");
                    if !done.folders_left.is_empty() {
                        egui::CollapsingHeader::new(format!(
                            "{} left in place",
                            plural(done.folders_left.len(), "empty folder", "empty folders")
                        ))
                        .id_salt("cleanup-folders-left")
                        .show(ui, |ui| {
                            for (folder, why) in done.folders_left.iter().take(10) {
                                ui.label(format!("{} ({why})", folder.display()));
                            }
                        });
                    }
                }
                Stage::Undone(undone) => {
                    ui.strong("Everything was put back");
                    ui.label(format!(
                        "{}. Your game files were not touched.",
                        parts_words([
                            (
                                undone.records_separated,
                                "moved game has its old entry again",
                                "moved games have their old entries again",
                            ),
                            (
                                undone.records_restored,
                                "removed entry is back",
                                "removed entries are back",
                            ),
                            (
                                undone.folders_made,
                                "empty folder was made again",
                                "empty folders were made again",
                            ),
                        ])
                    ));
                }
                Stage::Failed(why) => {
                    ui.strong("The clean-up could not be finished");
                    ui.label(why);
                    ui.label("Your game files and saves were not deleted or moved.");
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
                Stage::Ready => {
                    let Some(list) = state.list.as_ref() else {
                        close |= ui.button("Close").clicked();
                        return;
                    };
                    let totals = list.everything(state.everything_empty, &state.empty_records);
                    match main_action(&totals) {
                        Some(words) => {
                            if crate::ui::page_kit::primary_button(ui, &words).clicked() {
                                if chose_more(&totals) {
                                    next = Some(Stage::ConfirmMore);
                                } else {
                                    action = Some(clean_everything);
                                }
                            }
                            close |= ui.button("Not now").clicked();
                        }
                        None => {
                            to_games |= crate::ui::page_kit::primary_button(ui, TO_GAMES).clicked();
                            close |= ui.button("Close").clicked();
                        }
                    }
                }
                Stage::Confirm => {
                    if ui.button("Clean up").clicked() {
                        action = Some(clean_up);
                    }
                    if ui.button("Back").clicked() {
                        next = Some(Stage::Ready);
                    }
                }
                Stage::ConfirmMore => {
                    let ready = state.list.as_ref().is_some_and(|list| {
                        !list
                            .everything(state.everything_empty, &state.empty_records)
                            .nothing_to_do()
                    });
                    if ui
                        .add_enabled(ready, egui::Button::new("Clean up now"))
                        .clicked()
                    {
                        action = Some(clean_everything);
                    }
                    if ui.button("Back").clicked() {
                        next = Some(Stage::Ready);
                    }
                }
                Stage::Undoing => {}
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
                        next = Some(Stage::Ready);
                    }
                }
                Stage::Done { done, .. } => {
                    to_games |= crate::ui::page_kit::primary_button(ui, TO_GAMES).clicked();
                    if ui.button("Undo this clean-up").clicked() {
                        undo_receipt = Some(done.receipt.clone());
                    }
                    close |= ui.button("Close").clicked();
                }
                Stage::Undone(_) => {
                    to_games |= crate::ui::page_kit::primary_button(ui, TO_GAMES).clicked();
                    close |= ui.button("Close").clicked();
                }
                Stage::Failed(_) => {
                    if ui.button("Check again").clicked() {
                        action = Some(look);
                    }
                    close |= ui.button("Close").clicked();
                }
            });
        });
        // Not while records are being changed: Stop is the way out of that.
        if escape && !changes_library(&state.stage) {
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
        state.to_games |= to_games;
        if close || to_games {
            state.stage = Stage::Closed;
            state.list = None;
            state.chosen.clear();
            state.focus = None;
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

fn kind_row(ui: &mut egui::Ui, (title, meaning): &(String, String)) {
    ui.add_space(8.0);
    ui.strong(title);
    ui.label(meaning);
}

/// What was asked for in the list of folders.
enum FoldersAsk {
    CleanUp,
    CheckAgain,
    Everywhere,
}

/// The folders by hand: tick, then clean up the ticked ones.
fn folders_part(
    ui: &mut egui::Ui,
    list: &FolderList,
    chosen: &mut BTreeSet<String>,
) -> Option<FoldersAsk> {
    let mut asked = None;
    ui.strong("Folder by folder");
    ui.label("Only for cleaning up particular folders. The main button does not need these ticks.");
    ui.horizontal_wrapped(|ui| {
        let plain = select_all(list).len();
        if ui
            .button(format!("Select all eligible ({plain})"))
            .on_hover_text(
                "Ticks the folders where nothing is removed from your list: games that moved for \
                 certain, and empty folders games left. Any other folder is ticked by hand.",
            )
            .clicked()
        {
            *chosen = select_all(list);
        }
        let maybe = possible_moves(list);
        if !maybe.is_empty()
            && ui
                .button(format!(
                    "Also tick the {} whose games may have moved",
                    plural(maybe.len(), "folder", "folders")
                ))
                .on_hover_text(
                    "Their records are removed although a game of the same name and size is \
                     elsewhere; nothing of them is copied to it. Undo puts them back.",
                )
                .clicked()
        {
            chosen.extend(maybe);
        }
        if ui.button("Select none").clicked() {
            chosen.clear();
        }
    });
    draw_list(ui, list, chosen);
    ui.horizontal_wrapped(|ui| {
        let folders = list.totals(chosen).folders;
        if ui
            .add_enabled(
                folders > 0,
                egui::Button::new(format!("Clean up ticked folders ({folders})\u{2026}")),
            )
            .clicked()
        {
            asked = Some(FoldersAsk::CleanUp);
        }
        if ui.button("Check again").clicked() {
            asked = Some(FoldersAsk::CheckAgain);
        }
        if !list.looked_everywhere
            && ui
                .button("Look through every folder too")
                .on_hover_text(
                    "Also finds empty folders that games did not leave. Every folder on your game \
                     drives is read, which takes a while on large drives.",
                )
                .clicked()
        {
            asked = Some(FoldersAsk::Everywhere);
        }
    });
    asked
}

fn draw_list(ui: &mut egui::Ui, list: &FolderList, chosen: &mut BTreeSet<String>) {
    let eligible = list.rows.iter().filter(|row| row.eligible()).count();
    let hand = list
        .rows
        .iter()
        .filter(|row| row.eligible() && !row.is_plain())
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
            "{} to tick by hand: old entries would be removed there, or it is an empty folder \
             directly in a game folder.",
            plural(hand, "folder is", "folders are")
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

/// The parts that are not zero, as one line.
fn parts_words<const N: usize>(parts: [(usize, &str, &str); N]) -> String {
    let said: Vec<_> = parts
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| plural(count, one, many))
        .collect();
    if said.is_empty() {
        "nothing was changed".into()
    } else {
        said.join(", ")
    }
}

/// What one clean-up did, for History.
fn run_words(run: &FolderCleanupRun) -> String {
    let done = parts_words([
        (
            if run.scummvm_parts { 0 } else { run.combined },
            "moved game joined with its new place",
            "moved games joined with their new place",
        ),
        (
            if run.scummvm_parts { run.combined } else { 0 },
            "file joined with the ScummVM game it is part of",
            "files joined with the ScummVM games they are part of",
        ),
        (
            run.retired,
            "old entry removed from the list",
            "old entries removed from the list",
        ),
        (
            run.empty_folders,
            "empty folder removed",
            "empty folders removed",
        ),
    ]);
    if run.scummvm_parts {
        format!("{done} (by EmuWiz after a scan)")
    } else if run.automatic {
        format!("{done} (by EmuWiz after a scan; proven moves only)")
    } else if run.everything {
        done
    } else {
        format!(
            "{done} (in {})",
            plural(run.folders, "folder you chose", "folders you chose")
        )
    }
}

/// History: every folder clean-up, newest first, with its one Undo.
pub(super) fn history_rows(ui: &mut egui::Ui, runs: &[FolderCleanupRun]) {
    for run in runs {
        // Undo first and the words wrapped after it: however long they are,
        // Undo is never pushed out of the window.
        ui.horizontal_top(|ui| {
            let mut text = format!(
                "{}: {}",
                super::confirmed_folders_page::friendly_chosen_time(&run.created_at),
                run_words(run)
            );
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

    /// Owner, r12: a removal nothing proves is never selected for anyone. The
    /// old entries here are the only trace of their games.
    #[test]
    fn select_all_never_ticks_a_folder_whose_old_entries_are_the_only_trace_of_a_game() {
        use archivefs_core::library_cleanup::folders;
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        let system = games.join("nes");
        fs::create_dir_all(&system).unwrap();
        for number in 0..10 {
            let name = format!("game {number}.zip");
            fs::write(system.join(&name), &name).unwrap();
        }
        let config = archivefs_core::Config {
            configured_source_roots: None,
            source_folders: vec![games.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        let mut db =
            archivefs_core::Database::open_or_create(root.join("library.sqlite3")).unwrap();
        archivefs_core::scan_and_persist(&mut db, &config, "test").unwrap();
        for number in [3, 4] {
            fs::remove_file(system.join(format!("game {number}.zip"))).unwrap();
        }
        let left = system.join("left empty");
        fs::create_dir(&left).unwrap();
        archivefs_core::scan_and_persist(&mut db, &config, "test").unwrap();
        let places = folders::Places {
            library_roots: vec![games],
            protected: Vec::new(),
            journal_dir: root.join("journals"),
        };
        let list = folders::folder_list_everywhere(
            &db,
            &archivefs_core::bounded_paths::PathGate::new(),
            &places,
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap();
        let of = |folder: &std::path::Path| {
            list.rows
                .iter()
                .find(|row| row.folder == folder)
                .unwrap_or_else(|| panic!("no row for {}: {list:?}", folder.display()))
        };
        // It can still be ticked by hand.
        let gone = of(&system);
        assert!(gone.eligible());
        assert_eq!((gone.retire_count(), gone.retired_possible_moves), (2, 0));
        assert_eq!(select_all(&list), BTreeSet::from([of(&left).key.clone()]));
    }

    /// Owner, r12: one obvious safe action, and nothing uncertain in it.
    #[test]
    fn the_main_button_cleans_up_proven_moves_and_asks_again_for_anything_more() {
        let proven = backend::EverythingTotals {
            combine: 2258,
            stays: 30_218,
            waiting: 12_479,
            romm_waiting: 700,
            ..Default::default()
        };
        assert_eq!(main_action(&proven).unwrap(), "Clean up 2,258 moved games");
        assert!(!chose_more(&proven), "one press is enough");
        for more in [
            backend::EverythingTotals {
                retire: 12,
                ..proven
            },
            backend::EverythingTotals {
                empty_folders: 3,
                ..proven
            },
            backend::EverythingTotals {
                proofs: backend::Proofs {
                    romm: 7,
                    ..Default::default()
                },
                ..proven
            },
        ] {
            assert!(chose_more(&more), "{more:?}");
            assert!(main_action(&more).unwrap().ends_with('\u{2026}'));
        }
        assert_eq!(main_action(&backend::EverythingTotals::default()), None);
        let kinds = kinds(&proven);
        assert!(kinds[0].0.ends_with("confirmed: 2,258"));
        assert!(kinds[1].0.ends_with("not certain: 13,179"));
        assert!(kinds[2].0.ends_with("without a match: 17,039"));
        let chosen = backend::EverythingTotals {
            combine: 2958,
            proofs: backend::Proofs {
                romm: 700,
                ..Default::default()
            },
            romm_waiting: 0,
            stays: 29_518,
            ..proven
        };
        assert_eq!(
            super::kinds(&chosen).map(|kind| kind.0),
            kinds.map(|kind| kind.0)
        );
    }

    #[test]
    fn a_count_without_a_silent_drive_is_never_shown_as_complete() {
        let totals = backend::EverythingTotals {
            drive_busy: 677,
            ..Default::default()
        };
        let words = incomplete_words(&totals, &FolderList::default()).unwrap();
        assert!(words.contains("may not be complete") && words.contains("677 entries"));
        assert_eq!(offer_words(&totals, true).0, "Nothing to clean up so far");
        let mut away = FolderList::default();
        away.not_there
            .extend(["/games/one".into(), "/games/two".into()]);
        let words = incomplete_words(&Default::default(), &away).unwrap();
        assert!(words.contains("not connected: /games/one and 1 other folder."));
        let none = backend::EverythingTotals::default();
        assert_eq!(incomplete_words(&none, &FolderList::default()), None);
        assert_eq!(offer_words(&none, false).0, "Nothing needs cleaning up");
    }

    /// Owner, 2027-01-02: thousands of unsettled entries stood under "Nothing
    /// needs cleaning up".
    #[test]
    fn unsettled_entries_are_never_called_nothing_to_clean_up() {
        let left = |stays, retire| backend::EverythingTotals {
            stays,
            retire,
            ..Default::default()
        };
        for incomplete in [false, true] {
            let (heading, words) = offer_words(&left(1234, 0), incomplete);
            assert_eq!(
                heading,
                "No certain move found. 1,234 old entries are not settled yet"
            );
            assert!(!words.concat().contains("in order"), "{words:?}");
            let one = offer_words(&left(0, 1), incomplete).0;
            assert!(one.ends_with("1 old entry is not settled yet"), "{one}");
        }
        // With proven moves the heading stays theirs.
        let moved = backend::EverythingTotals {
            combine: 2,
            ..left(5, 0)
        };
        assert_eq!(
            offer_words(&moved, false).0,
            "2 moved games can be cleaned up"
        );
    }

    #[test]
    fn the_end_page_says_what_was_really_done() {
        let mut done = FolderCleanup {
            receipt: "/made/up/receipt.json".into(),
            combined: 2258,
            retired: 0,
            not_checked: 1,
            changed: 0,
            folders_removed: 0,
            folders_left: Vec::new(),
            stopped: None,
        };
        let lines = done_lines(&done, 40);
        assert!(lines[0].contains("2,258 moved games now have one entry each"));
        assert!(lines[1].contains("1 old entry was left alone: the drive gave no clear answer"));
        assert!(lines[2].contains("40 old entries are kept"));
        assert_eq!(lines.len(), 3, "nothing is said of what was not done");
        done.combined = 0;
        assert!(done_lines(&done, 0)[0].contains("Nothing was changed"));
    }

    #[test]
    fn a_clean_up_that_ends_without_a_word_is_not_waited_for() {
        with_state(|state| {
            let (_, receive) = channel();
            state.stage = Stage::Working;
            state.job = Some(receive);
        });
        assert!(changing() && working());
        with_state(poll);
        assert!(!changing() && !working(), "background work may go on");
        with_state(|state| {
            assert!(state.reload);
            assert!(matches!(&state.stage, Stage::Failed(why) if why.contains("unexpectedly")));
        });
        close();
        assert!(!is_open());
        reset();
    }

    #[test]
    fn long_work_says_which_step_it_is_at_and_how_far() {
        let at = |step, done, total| CleanupProgress { step, done, total };
        let (words, share) = progress_words(
            Some(&at(
                "Looking whether each game is still there",
                50_000,
                200_000,
            )),
            false,
        );
        assert_eq!(
            words,
            "Step 5 of 11: Checking that each game is still there (50,000 of 200,000)"
        );
        assert_eq!(share, Some(0.25));
        let sorting = at("Sorting the old records", 0, 0);
        let (words, share) = progress_words(Some(&sorting), true);
        assert!(words.starts_with("Checking everything once more:"));
        assert_eq!(share, None);
        assert_eq!(time_words(80), "1 min 20 s so far");
    }

    #[test]
    fn history_says_only_what_a_clean_up_did() {
        let mut run = FolderCleanupRun {
            receipt: "/made/up/receipt.json".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            folders: 10,
            combined: 2258,
            retired: 0,
            empty_folders: 0,
            stopped: None,
            automatic: false,
            everything: true,
            scummvm_parts: false,
            undone: false,
        };
        assert_eq!(
            run_words(&run),
            "2,258 moved games joined with their new place"
        );
        run.retired = 1;
        assert!(run_words(&run).ends_with(", 1 old entry removed from the list"));
        (run.combined, run.retired) = (0, 0);
        assert_eq!(run_words(&run), "nothing was changed");
        (run.combined, run.scummvm_parts) = (30, true);
        (run.everything, run.automatic) = (false, true);
        assert_eq!(
            run_words(&run),
            "30 files joined with the ScummVM games they are part of (by EmuWiz after a scan)"
        );
    }

    #[test]
    fn a_wider_choice_says_that_nothing_proves_where_those_games_went() {
        let lines = more_lines(&backend::EverythingTotals {
            combine: 10,
            proofs: backend::Proofs {
                romm: 4,
                ..Default::default()
            },
            retire: 5,
            ..Default::default()
        });
        assert!(lines[0].contains("6 moved games") && lines[1].contains("4 moved games"));
        assert!(
            lines[2].contains("5 old entries you chose") && lines[2].contains("nothing proves")
        );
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
            scummvm_parts: false,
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

    /// The texts `show` draws in a window of this height, with their place.
    fn drawn(stage: Stage, list: FolderList, height: f32) -> Vec<(String, egui::Rect)> {
        reset();
        with_state(|state| {
            state.stage = stage;
            state.list = Some(list);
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

    /// Owner, r11 and r12: removing EmuWiz's entries is never taken for
    /// deleting game files.
    #[test]
    fn every_page_that_asks_says_first_that_no_game_file_is_deleted_or_moved() {
        for (name, stage) in [
            ("folders", (|| Stage::Confirm) as fn() -> Stage),
            ("more", || Stage::ConfirmMore),
        ] {
            let small = drawn(stage(), FolderList::default(), 720.0);
            let (_, place) = small
                .iter()
                .find(|(text, _)| text == NO_FILES)
                .unwrap_or_else(|| panic!("{name}: {small:?}"));
            assert!(place.height() > 5.0, "{name}: seen without scrolling");
            for (text, at) in &small {
                removes_records(text);
                let first = !text.to_lowercase().contains("remove") || at.top() > place.top();
                assert!(first, "{name}: {text}");
            }
        }
    }

    #[test]
    fn the_first_page_is_short_and_everything_else_is_closed_until_asked_for() {
        let mut list = FolderList::default();
        list.empty_records.only_trace = 3;
        list.empty_records.not_judged =
            vec![archivefs_core::library_cleanup::empty_records::NotJudged {
                folder: "/games/old".into(),
                state: archivefs_core::storage_state::StorageState::Offline,
                count: 4,
            }];
        let texts: Vec<_> = drawn(Stage::Ready, list, 720.0)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        let has = |words: &str| texts.iter().any(|text| text.starts_with(words));
        assert!(has(TITLE) && has("Nothing needs cleaning up"), "{texts:?}");
        assert!(
            has("Duplicate files on your drives") && has("Advanced"),
            "{texts:?}"
        );
        assert!(has(TO_GAMES), "never a dead end: {texts:?}");
        for hidden in [
            "Folder by folder",
            "What was found",
            "Review duplicate files",
        ] {
            assert!(!has(hidden), "{hidden}: {texts:?}");
        }
    }

    /// Whatever is removed is a record, or a folder with nothing in it.
    fn removes_records(text: &str) {
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("remove")
                || lower.contains("record")
                || lower.contains("old entries")
                || lower.contains("empty folder"),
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
            lines[4].starts_with("Old entries you could") && lines[4].ends_with("review: 3"),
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

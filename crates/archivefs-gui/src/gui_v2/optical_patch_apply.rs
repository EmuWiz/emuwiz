//! Blue Apply, History and Undo for the two optical tree patch backends:
//! a Saturn IPS/BPS/UPS/PPF3 patch on a complete CUE set, and a same-length
//! file replacement inside a Dreamcast GDI.
//!
//! Core owns review, staging, verification, the journal, publication and Undo
//! (`patch_output_recovery::tree`). This module only collects the person's
//! explicit choices, runs Core on a worker and shows what Core recorded. The
//! original set is never written: every result is a new folder in
//! EmuWiz's own patched games folder (or one the person chose),
//! and Undo moves that folder back out of the library without deleting it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use archivefs_core::patch_output_recovery::tree::{self, PreparedTreePatch, TreePatchState};
use eframe::egui;

mod gdi;
mod place;
mod saturn;

use place::{LibraryUpdate, Place};

pub(super) use gdi::{applies as gdi_applies, show as show_gdi};
pub(super) use saturn::{applies as saturn_applies, show as show_saturn};

/// The person asked to go to a patched copy that is in place. The page that
/// shows this workflow answers with `take_open_request`: only the app can
/// look in the library or search the game folders.
#[derive(Clone, Default)]
struct OpenRequest(PathBuf);

fn open_request_id() -> egui::Id {
    egui::Id::new("optical_patch_apply_open_request")
}

/// The patched copy's folder the person asked to open, once.
pub(super) fn take_open_request(ctx: &egui::Context) -> Option<PathBuf> {
    ctx.data_mut(|data| data.remove_temp::<OpenRequest>(open_request_id()))
        .map(|request| request.0)
}

fn reload_request_id() -> egui::Id {
    egui::Id::new("optical_patch_apply_reload_request")
}

/// Whether a patched copy just appeared in or left the library, once.
pub(super) fn take_reload_request(ctx: &egui::Context) -> bool {
    ctx.data_mut(|data| data.remove_temp::<bool>(reload_request_id()))
        .is_some()
}

/// Asks again later: the library is still being read.
pub(super) fn keep_open_request(ctx: &egui::Context, folder: PathBuf) {
    ctx.data_mut(|data| data.insert_temp(open_request_id(), OpenRequest(folder)));
}

fn open_copy_button(ui: &mut egui::Ui, folder: &Path) {
    if ui
        .button("Open the patched copy")
        .on_hover_text(
            "Opens its game page so you can play it. If it is not in your library yet, EmuWiz \
             searches your game folders first.",
        )
        .clicked()
    {
        let request = OpenRequest(folder.to_owned());
        ui.ctx()
            .data_mut(|data| data.insert_temp(open_request_id(), request));
    }
}

const JOURNAL_PREFIX: &str = ".emuwiz-patch-tree-";
const MAX_JOURNALS: usize = 256;
const MAX_UNFINISHED_SHOWN: usize = 32;

type Prepare = Arc<dyn Fn() -> std::io::Result<PreparedTreePatch> + Send + Sync>;

/// A Core-reviewed plan and what to tell the person about it.
#[derive(Clone)]
struct Reviewed {
    lines: Vec<String>,
    /// Full paths, sizes and checksums: shown closed, under Details.
    details: Vec<String>,
    destination: PathBuf,
    /// A private working folder this review holds (a disc unpacked from a
    /// ZIP), so it is not listed as an abandoned copy.
    work: Option<PathBuf>,
    prepare: Prepare,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Applied {
    journal: PathBuf,
    destination: PathBuf,
    /// Set when publishing reported a problem after the copy had already
    /// reached the library (for example the folder sync that follows it).
    note: Option<String>,
}

/// Builds and verifies the new set at hidden staging, writes Core's journal,
/// then publishes it. A failure after staging keeps the verified copy; it is
/// then listed under "Patched copies" and can be published from there.
fn apply(reviewed: &Reviewed) -> Result<Applied, String> {
    let prepared = (reviewed.prepare)()
        .map_err(|error| format!("Nothing was published and the original is unchanged. {error}"))?;
    let note = match tree::publish(&prepared.journal_path) {
        Ok(()) => None,
        // Core can report an error after the rename that published the copy
        // (the folder sync or the check after it): ask what is true now
        // before saying anything about it.
        // `prepare` left the copy staged, so only a publication can have
        // moved it.
        Err(error) => match after_error(
            Action::Publish,
            &error.to_string(),
            Some(TreePatchState::Staged),
            tree::inspect(&prepared.journal_path),
        ) {
            Ok(done) => Some(done),
            Err(message) => {
                return Err(if message.starts_with(NOTHING_CHANGED) {
                    format!(
                        "The patched copy was built and verified but could not be put in the \
                         library: {error}. EmuWiz keeps it, listed under Patched copies. The \
                         original is unchanged."
                    )
                } else {
                    message
                });
            }
        },
    };
    Ok(Applied {
        journal: prepared.journal_path,
        destination: reviewed.destination.clone(),
        note,
    })
}

/// The last part of `path`, for a sentence.
fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// What only some people need, closed until it is asked for.
fn details(ui: &mut egui::Ui, id: impl std::hash::Hash, show: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new("Details")
        .id_salt(("optical_patch_details", id))
        .show(ui, show);
}

/// The first free "<name> - patched" folder in `home`.
fn free_destination(home: &Path, name: &std::ffi::OsStr) -> Result<PathBuf, String> {
    let name = name.to_string_lossy();
    for n in 1..=9 {
        let candidate = home.join(if n == 1 {
            format!("{name} - patched")
        } else {
            format!("{name} - patched {n}")
        });
        if std::fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "Nine patched copies of \"{name}\" already exist in {}. Move or rename one first; \
         EmuWiz never replaces an existing folder.",
        home.display()
    ))
}

#[derive(Clone, Debug)]
struct Record {
    journal: PathBuf,
    destination: PathBuf,
    staging: PathBuf,
    state: Result<TreePatchState, String>,
}

/// What "Check patched copies" found beside one disc.
#[derive(Clone, Debug, Default)]
struct History {
    found: Vec<Record>,
    /// Journals that could not be read; left alone.
    unreadable: usize,
    /// Journals beyond `MAX_JOURNALS` that were not read at all.
    unchecked: usize,
    /// Hidden staging folders with no journal: copies that never finished.
    /// They belong to no recorded disc, so they are listed for every disc.
    unfinished: Vec<PathBuf>,
}

/// Core's tree journals in `parent` that bind `bound` (the Saturn set folder
/// or the GDI descriptor) as an input. Read-only; hashing a large tree takes
/// time, so call on a worker.
fn records(parent: &Path, bound: &Path) -> History {
    records_with(parent, bound, |journal| {
        tree::inspect(journal).map_err(|error| error.to_string())
    })
}

/// Reads every journal's bound paths first (cheap), and asks `state_of` to
/// verify a tree only for the journals that bind `bound`: checking one disc
/// never hashes another game's patched copy.
fn records_with(
    parent: &Path,
    bound: &Path,
    state_of: impl Fn(&Path) -> Result<TreePatchState, String>,
) -> History {
    let mut history = History::default();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return history;
    };
    let mut journals = Vec::new();
    let mut staging = Vec::new();
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        let ours = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(JOURNAL_PREFIX));
        if !ours {
            continue;
        }
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            journals.push(path);
        } else if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            staging.push(path);
        }
    }
    journals.sort();
    staging.sort();
    history.unfinished = staging
        .into_iter()
        .filter(|folder| !journals.contains(&folder.with_extension("json")))
        .take(MAX_UNFINISHED_SHOWN)
        .collect();
    history.unchecked = journals.len().saturating_sub(MAX_JOURNALS);
    journals.truncate(MAX_JOURNALS);
    for journal in journals {
        match tree::recorded(&journal) {
            Ok(record) if record.inputs.iter().any(|input| input == bound) => {
                history.found.push(Record {
                    state: state_of(&journal),
                    journal,
                    destination: record.destination,
                    staging: record.staging,
                });
            }
            Ok(_) => {} // Another game's operation: not hashed.
            Err(_) => history.unreadable += 1,
        }
    }
    history
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// Move a published copy back out of the library (kept, not deleted).
    Undo,
    /// Publish a verified copy that is still unpublished.
    Publish,
}

const UNDONE: &str = "Undone: the patched copy is out of your games. EmuWiz keeps it, so you can \
                      put it back. The original is unchanged.";
const PUBLISHED: &str = "Done: the patched copy is back in your games.";
const NOTHING_CHANGED: &str = "Nothing was changed.";

fn run(action: Action, journal: &Path) -> Result<String, String> {
    let before = tree::inspect(journal).ok();
    let done = match action {
        Action::Undo => tree::undo(journal),
        Action::Publish => tree::publish(journal),
    };
    match done {
        Ok(()) => Ok(match action {
            Action::Undo => UNDONE,
            Action::Publish => PUBLISHED,
        }
        .to_string()),
        Err(error) => after_error(action, &error.to_string(), before, tree::inspect(journal)),
    }
}

/// What to tell the person after Core reported `error` for `action`, from
/// the state the journal showed `before` the attempt and shows `now`. Core
/// can fail after its rename has taken effect (the folder sync or the check
/// that follows it), so an error alone does not mean nothing changed; and a
/// copy that was already in the target state was not moved by this attempt.
fn after_error(
    action: Action,
    error: &str,
    before: Option<TreePatchState>,
    now: std::io::Result<TreePatchState>,
) -> Result<String, String> {
    let took_effect = match action {
        Action::Undo => TreePatchState::Staged,
        Action::Publish => TreePatchState::Published,
    };
    match now {
        Ok(state) if state == took_effect && before != Some(took_effect) => Ok(format!(
            "{} A final step afterwards reported a problem: {error}.",
            match action {
                Action::Undo => UNDONE,
                Action::Publish => PUBLISHED,
            }
        )),
        Ok(_) => Err(format!("{NOTHING_CHANGED} {error}")),
        Err(check) => Err(format!(
            "EmuWiz could not confirm what happened: the step reported a problem ({error}) and \
             the copy's state cannot be read now ({check}). Check Patched copies before trying \
             again. Nothing was deleted and the original is unchanged."
        )),
    }
}

/// One game's Preview → Apply → History state, shared with its workers.
#[derive(Default)]
struct Workflow {
    busy: bool,
    reviewed: Option<Reviewed>,
    confirmed: bool,
    error: Option<String>,
    applied: Option<Applied>,
    history: Option<History>,
    pending: Option<(PathBuf, Action)>,
    pending_confirmed: bool,
    note: Option<String>,
    /// The note has just been written and is brought into view once: what
    /// Undo takes off the page would otherwise leave it out of sight.
    note_is_new: bool,
    /// Moves on every input change. A review that started under an older
    /// value describes inputs the person has since changed.
    generation: u64,
    /// Set while a check runs: Cancel gives it up without waiting for it.
    checking: Option<Arc<AtomicBool>>,
}
type Shared = Arc<Mutex<Workflow>>;

impl History {
    fn add(&mut self, other: History) {
        self.found.extend(other.found);
        self.unreadable += other.unreadable;
        self.unchecked += other.unchecked;
        self.unfinished.extend(other.unfinished);
        self.unfinished.truncate(MAX_UNFINISHED_SHOWN);
    }
}

/// This disc's copies in every folder that may hold one. Call on a worker.
fn all_records(place: &Place) -> History {
    let mut history = History::default();
    for folder in place.searched() {
        history.add(records(&folder, &place.bound));
    }
    history
}

/// After a copy appeared or went: the library, then this disc's records.
/// `None` when nothing appeared or went.
fn settle(
    ctx: &egui::Context,
    place: &Place,
    destination: Option<&Path>,
) -> (History, Option<LibraryUpdate>) {
    let update = destination.map(|destination| place.update_library(destination));
    if update == Some(LibraryUpdate::Read) {
        ctx.data_mut(|data| data.insert_temp(reload_request_id(), true));
    }
    (all_records(place), update)
}

fn not_added(folder: &Path) -> String {
    format!(
        "The copy will not show up in your library: {} holds one of your game folders, and \
         adding it would list those games twice. Choose another folder to see it there.",
        folder.display()
    )
}

fn switched_off(folder: &Path) -> String {
    format!(
        "The copy shows up in your library once the game folder {} is switched on.",
        folder.display()
    )
}

/// What the library list shows after Undo or putting a copy back, when it
/// could not be brought up to date at once.
fn library_note(action: Action, update: Option<&LibraryUpdate>) -> Option<String> {
    match (update?, action) {
        (LibraryUpdate::Read, _) => None,
        (LibraryUpdate::Later, Action::Undo) => {
            Some("The library still lists it until your next Search for Games.".into())
        }
        (LibraryUpdate::NoneFound, Action::Undo) => Some(
            "If it is still in your Game Library, the next Search for Games takes it off.".into(),
        ),
        (LibraryUpdate::Later | LibraryUpdate::NoneFound, Action::Publish) => {
            Some("The library lists it after your next Search for Games.".into())
        }
        // Never listed, so nothing is left behind.
        (LibraryUpdate::NotAdded(_), Action::Undo)
        | (LibraryUpdate::SwitchedOff { listed: false, .. }, Action::Undo) => None,
        (LibraryUpdate::SwitchedOff { folder, .. }, Action::Undo) => Some(format!(
            "The library still lists it until the game folder {} is switched on and searched \
             again.",
            folder.display()
        )),
        (LibraryUpdate::NotAdded(folder), Action::Publish) => Some(not_added(folder)),
        (LibraryUpdate::SwitchedOff { listed: true, .. }, Action::Publish) => None,
        (LibraryUpdate::SwitchedOff { folder, .. }, Action::Publish) => Some(switched_off(folder)),
    }
}

impl Workflow {
    /// The inputs changed: an earlier Preview authorises nothing, and neither
    /// does one that is still being worked out.
    fn clear_review(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(reviewed) = self.reviewed.take()
            && reviewed.work.is_some()
        {
            // Removing an unpacked disc is file work: never on the window.
            crate::gui_v2::backend::spawn_worker(move || drop(reviewed));
        }
        self.confirmed = false;
        self.applied = None;
        self.error = None;
    }

    /// Starts a review of the inputs as they are now, unless work is running.
    fn begin_review(&mut self) -> Option<u64> {
        if self.busy {
            return None;
        }
        self.clear_review();
        self.busy = true;
        Some(self.generation)
    }

    /// Gives up a running check. Its worker may still wait for a drive that
    /// does not answer; whatever it brings back is dropped.
    fn cancel_check(&mut self) {
        if let Some(cancel) = self.checking.take() {
            cancel.store(true, Ordering::Relaxed);
            self.clear_review();
            self.busy = false;
        }
    }

    /// A review worker finished. Its result is kept only if no input changed
    /// since `begin_review` handed out `generation`; otherwise it is dropped,
    /// so a Preview on screen always describes the inputs on screen.
    fn finish_review(&mut self, generation: u64, result: Result<Reviewed, String>) {
        self.busy = false;
        if self.generation != generation {
            return;
        }
        match result {
            Ok(reviewed) => self.reviewed = Some(reviewed),
            Err(error) => self.error = Some(error),
        }
    }

    /// An Apply worker finished. Either way the Preview is spent: its
    /// destination now exists, or its staging is recorded or left unfinished.
    /// Dropping it means a second click cannot build a second copy and
    /// journal for the same destination; the person previews again.
    fn finish_apply(&mut self, result: Result<Applied, String>, history: History) {
        match result {
            Ok(applied) => self.applied = Some(applied),
            Err(error) => {
                self.error = Some(error);
                self.reviewed = None;
            }
        }
        self.confirmed = false;
        self.history = Some(history);
        self.busy = false;
    }
}

fn shared_for(ui: &egui::Ui, kind: &str, source: &Path) -> Shared {
    let id = egui::Id::new(("optical_patch_apply", kind, source));
    ui.ctx().data_mut(|data| {
        data.get_temp::<Shared>(id).unwrap_or_else(|| {
            let state = Shared::default();
            data.insert_temp(id, state.clone());
            state
        })
    })
}

/// Asks the shared bounded reader whether every file's drive answers, so a
/// check does not start reading from one that hangs. Call on a worker.
fn require_answering(files: &[PathBuf]) -> Result<(), String> {
    let prober = archivefs_core::source_availability::SourceProber::live();
    for file in files {
        if !prober.probe(file).availability.playable() {
            return Err(format!(
                "{} could not be read. Check that its drive is connected, then try again. \
                 Nothing was changed.",
                file.display()
            ));
        }
    }
    Ok(())
}

fn start_review(
    shared: &Shared,
    ctx: &egui::Context,
    files: Vec<PathBuf>,
    work: impl FnOnce(&AtomicBool) -> Result<Reviewed, String> + Send + 'static,
) {
    let cancel = Arc::new(AtomicBool::new(false));
    let generation = {
        let mut state = shared.lock().unwrap();
        let Some(generation) = state.begin_review() else {
            return;
        };
        state.checking = Some(cancel.clone());
        generation
    };
    let (shared, ctx) = (shared.clone(), ctx.clone());
    crate::gui_v2::backend::spawn_worker(move || {
        let result = require_answering(&files).and_then(|()| work(&cancel));
        {
            let mut state = shared.lock().unwrap();
            // Cancelled: another check may be running by now.
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            state.checking = None;
            state.finish_review(generation, result);
        }
        ctx.request_repaint();
    });
}

fn start_history(shared: &Shared, ctx: &egui::Context, place: Place) {
    {
        let mut state = shared.lock().unwrap();
        if state.busy {
            return;
        }
        state.busy = true;
        state.pending = None;
        state.pending_confirmed = false;
    }
    let (shared, ctx) = (shared.clone(), ctx.clone());
    crate::gui_v2::backend::spawn_worker(move || {
        let found = all_records(&place);
        let mut state = shared.lock().unwrap();
        state.history = Some(found);
        state.busy = false;
        ctx.request_repaint();
    });
}

/// Preview, confirmation, Apply and the list of patched copies. `confirm` is
/// the sentence the person ticks; `place` locates this game's copies.
fn show_workflow(ui: &mut egui::Ui, shared: &Shared, confirm: &str, place: &Place) {
    let mut apply_now = None;
    let mut refresh = false;
    let mut act = None;
    {
        let mut guard = shared.lock().unwrap();
        let state = &mut *guard;
        if state.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working… large discs take a while to copy and verify.");
                if state.checking.is_some() && ui.button("Cancel").clicked() {
                    state.cancel_check();
                }
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if let Some(error) = &state.error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        let mut cancelled = false;
        if let Some(reviewed) = &state.reviewed {
            ui.strong("Preview");
            for line in &reviewed.lines {
                ui.label(line);
            }
            ui.label(format!("New folder: {}", file_name(&reviewed.destination)));
            ui.label("Original modified: NO. The whole set is copied; only the copy is patched.");
            details(ui, "preview", |ui| {
                for line in &reviewed.details {
                    ui.label(line);
                }
                ui.label(format!("New folder: {}", reviewed.destination.display()));
            });
            if state.applied.is_none() {
                ui.add_enabled(
                    !state.busy,
                    egui::Checkbox::new(&mut state.confirmed, confirm),
                );
                if ui
                    .add_enabled(
                        state.confirmed && !state.busy,
                        egui::Button::new("Create patched copy"),
                    )
                    .clicked()
                {
                    apply_now = Some(reviewed.clone());
                }
                // Also gives back the space a disc unpacked for this check uses.
                cancelled = ui
                    .add_enabled(!state.busy, egui::Button::new("Cancel"))
                    .clicked();
            }
        }
        if cancelled {
            state.clear_review();
        }
        if let Some(applied) = &state.applied {
            ui.colored_label(
                crate::ui::theme::success(ui),
                format!("Patched copy created: {}", applied.destination.display()),
            );
            ui.label("The original disc was not changed. Undo is under Patched copies below.");
            open_copy_button(ui, &applied.destination);
            if let Some(note) = &applied.note {
                ui.label(note);
            }
            details(ui, "applied", |ui| {
                ui.label(format!("Undo record: {}", applied.journal.display()));
            });
        }
        ui.separator();
        ui.strong("Patched copies of this disc");
        if ui
            .add_enabled(!state.busy, egui::Button::new("Check patched copies"))
            .on_hover_text(
                "Finds the copies EmuWiz made of this disc and checks that they are unchanged.",
            )
            .clicked()
        {
            refresh = true;
        }
        if let Some(note) = &state.note {
            let said = ui.label(note);
            if std::mem::take(&mut state.note_is_new) {
                said.scroll_to_me(Some(egui::Align::Center));
            }
        }
        if let Some(history) = &state.history {
            let (found, unreadable) = (&history.found, &history.unreadable);
            if found.is_empty() {
                ui.label("No patched copies are recorded for this disc.");
            }
            for record in found {
                ui.group(|ui| {
                    ui.label(record.destination.display().to_string());
                    let offer = match &record.state {
                        Ok(TreePatchState::Published) => {
                            ui.label("In your game folder, and unchanged since it was made.");
                            open_copy_button(ui, &record.destination);
                            Some((Action::Undo, "Undo (move out of the library, keep it)"))
                        }
                        Ok(TreePatchState::Staged) => {
                            ui.label("Not in your library. EmuWiz keeps this copy.");
                            details(ui, &record.journal, |ui| {
                                ui.label(format!("Kept at: {}", record.staging.display()));
                            });
                            Some((Action::Publish, "Put this copy in the library"))
                        }
                        Err(why) => {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!(
                                    "Changed since it was made, so EmuWiz will not move it: {why}"
                                ),
                            );
                            None
                        }
                    };
                    let Some((action, label)) = offer else { return };
                    let chosen = state.pending.as_ref() == Some(&(record.journal.clone(), action));
                    if !chosen {
                        if ui
                            .add_enabled(!state.busy, egui::Button::new(label))
                            .clicked()
                        {
                            state.pending = Some((record.journal.clone(), action));
                            state.pending_confirmed = false;
                        }
                        return;
                    }
                    ui.checkbox(
                        &mut state.pending_confirmed,
                        match action {
                            Action::Undo => "Yes, take this patched copy out of the library",
                            Action::Publish => "Yes, put this patched copy in the library",
                        },
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                state.pending_confirmed && !state.busy,
                                egui::Button::new(label),
                            )
                            .clicked()
                        {
                            act =
                                Some((record.journal.clone(), record.destination.clone(), action));
                        }
                        if ui.button("Cancel").clicked() {
                            state.pending = None;
                        }
                    });
                });
            }
            if *unreadable > 0 {
                ui.weak(format!(
                    "{unreadable} patch journal(s) in this folder could not be read and were left alone."
                ));
            }
            if history.unchecked > 0 {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "This folder holds more than {MAX_JOURNALS} patch journals. {} were not \
                         checked, so a patched copy of this disc may be missing from this list.",
                        history.unchecked
                    ),
                );
            }
            let held = state
                .reviewed
                .as_ref()
                .and_then(|reviewed| reviewed.work.as_ref());
            let unfinished: Vec<_> = history
                .unfinished
                .iter()
                .filter(|folder| Some(*folder) != held)
                .collect();
            if !unfinished.is_empty() {
                ui.label(
                    "Unfinished copies in this folder (a patch that failed or was interrupted, \
                     for this or another disc). EmuWiz does not use them and never deletes \
                     them; each is safe to remove yourself once no patch is running:",
                );
                for folder in unfinished {
                    ui.weak(folder.display().to_string());
                }
            }
        }
        if apply_now.is_some() || act.is_some() {
            state.busy = true;
            state.note = None;
            state.error = None;
        }
    }
    let ctx = ui.ctx().clone();
    if let Some(reviewed) = apply_now {
        let (shared, place) = (shared.clone(), place.clone());
        crate::gui_v2::backend::spawn_worker(move || {
            let mut result = apply(&reviewed);
            let made = result.as_ref().ok().map(|done| done.destination.as_path());
            let (found, update) = settle(&ctx, &place, made);
            if let (Ok(done), Some(said)) =
                (&mut result, library_note(Action::Publish, update.as_ref()))
            {
                done.note = Some(match done.note.take() {
                    Some(note) => format!("{note} {said}"),
                    None => said,
                });
            }
            shared.lock().unwrap().finish_apply(result, found);
            ctx.request_repaint();
        });
    } else if let Some((journal, destination, action)) = act {
        let (shared, place) = (shared.clone(), place.clone());
        crate::gui_v2::backend::spawn_worker(move || {
            let result = run(action, &journal);
            let (found, update) = settle(
                &ctx,
                &place,
                result.is_ok().then_some(destination.as_path()),
            );
            let mut state = shared.lock().unwrap();
            let said = result.unwrap_or_else(|error| error);
            state.note = Some(match library_note(action, update.as_ref()) {
                Some(note) => format!("{said} {note}"),
                None => said,
            });
            state.note_is_new = true;
            state.pending = None;
            state.pending_confirmed = false;
            state.applied = None;
            state.reviewed = None;
            state.history = Some(found);
            state.busy = false;
            ctx.request_repaint();
        });
    } else if refresh {
        start_history(shared, &ctx, place.clone());
    }
}

#[cfg(test)]
mod tests;

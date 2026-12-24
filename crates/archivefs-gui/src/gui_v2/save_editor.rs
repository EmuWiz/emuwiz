//! Blue page: edit saved games.
//!
//! Opens a save, shows its named values, and lets the person change them on a
//! copy in memory. Nothing is written until the original and proposed values
//! have been shown and confirmed. All file work happens on a worker thread
//! through `archivefs_core::save_editor`; this module owns only the page.

use crate::ui::components::{
    ActionStyle, StatusTone, action_button, banner, card, status_badge, tab_row,
};
use crate::ui::theme;
use archivefs_core::save_continuity::discover::DiscoveryRoots;
use archivefs_core::save_editor::{
    self, Change, EditError, Field, FieldKind, Gap, SaveDocument, Value,
    commit::{self, Applied, Dirs, Found, Opened, Prepared},
    compare_fields, diff, release,
    template::store::{Listing, Remembered, SaveContext, Stored, TemplateStore},
};
use archivefs_core::save_snapshots::{SaveRestoreReceipt, history::default_closure_observer};
use archivefs_core::save_storage_guard::{UnwatchableSave, WorkingCopy};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const SAVE_STATE_WARNING: &str = "Older save states may overwrite your edited save. After editing, \
start the game normally and load your progress using the game's own Continue or Load menu. \
Automatic save-state loading can also cause this.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Values,
    Hex,
    Compare,
}

/// What a finished action did, so a message never claims more than is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    Done,
    /// The file may have been written; it has to be looked at.
    Check,
    NotDone,
}

/// A failed write: `true` when the live save may have changed.
type Failure = (bool, String);

fn failure(error: save_editor::commit::CommitError) -> Failure {
    (error.may_have_changed_the_save(), error.to_string())
}

/// [`failure`] for a write to `save`: a "cannot tell" refusal caused by the
/// drive the save is on gets the shared sentence.
fn failure_at(error: save_editor::commit::CommitError, save: &Path) -> Failure {
    use archivefs_core::save_snapshots::{SaveRestoreError, SaveRestoreRefusal};
    let unknown = matches!(
        &error,
        save_editor::commit::CommitError::Refused(SaveRestoreError::Refused(
            SaveRestoreRefusal::EmulatorStateUnknown
        ))
    );
    let (changed, text) = failure(error);
    if unknown {
        (
            changed,
            archivefs_core::save_storage_guard::closure_unknown_words_naming_no_button(save, text),
        )
    } else {
        (changed, text)
    }
}

enum Outcome {
    Found(Box<Found>, Box<Listing>),
    Opened(
        PathBuf,
        Result<(Box<Opened>, Option<String>), Unopened>,
        Option<Box<SaveRestoreReceipt>>,
        Box<Where>,
    ),
    Compared(PathBuf, Result<Box<Compared>, String>),
    Prepared(Result<Box<Prepared>, String>),
    Applied(Result<Box<Applied>, Failure>),
    Undone(Result<bool, Failure>),
    Exported(&'static str, Result<PathBuf, String>),
    Rom(Result<release::Identified, String>),
    /// A template imported, exported or unlinked, and the templates after.
    Templates(Result<String, String>, Box<Listing>),
}

/// Where an opened save is, as the worker found when opening it.
#[derive(Default)]
struct Where {
    /// On a drive EmuWiz cannot watch, where replacing it would be refused.
    unwatchable: Option<UnwatchableSave>,
    /// EmuWiz's working copy of a save the game uses.
    working_copy: Option<WorkingCopy>,
}

/// A file that is not a save EmuWiz can edit, and its bytes if it was read.
struct Unopened {
    why: String,
    bytes: Vec<u8>,
}

struct Compared {
    bytes: Vec<u8>,
    /// Only when the other file is a save of the same game.
    document: Option<SaveDocument>,
}

#[derive(Default)]
pub(super) struct State {
    /// `None` until first use: then the current profile. Tests set both.
    roots: Option<DiscoveryRoots>,
    dirs: Option<Dirs>,
    /// The library, for finding out which release wrote a save.
    database: Option<PathBuf>,
    started: bool,
    job: Option<Receiver<Outcome>>,
    busy: Option<&'static str>,
    /// The running job may write the live save.
    writing: bool,
    found: Found,
    opened: Option<Box<Opened>>,
    /// The file that could not be opened, to look at or copy unchanged.
    unopened: Option<(PathBuf, Vec<u8>)>,
    /// Why the release could not be found, beside the choice itself.
    release_note: Option<String>,
    /// The person's choice of release, while EmuWiz reads its own change back.
    kept: Option<release::Identified>,
    undo: Option<Box<SaveRestoreReceipt>>,
    prepared: Option<Box<Prepared>>,
    /// Ticked at the confirmation; belongs to that preview alone.
    accepts_untried: bool,
    compared: Option<(PathBuf, Box<Compared>)>,
    tab: Tab,
    /// Text being typed, by field id.
    typing: BTreeMap<String, String>,
    /// Shows only values whose name has these words.
    find: String,
    hex_offset: String,
    hex_value: String,
    message: Option<(Notice, String)>,
    /// The person's own templates. `None` until first use: then the profile's.
    templates: Option<TemplateStore>,
    listing: Listing,
    /// The template the open (or unopened) save was opened with.
    template: Option<Stored>,
    /// A template picked for the unopened save, waiting for the person to
    /// confirm it is for this save: fitting its size does not show that.
    choosing: Option<Stored>,
    creator: super::save_editor_creator::Creator,
    /// Where EmuWiz remembers working copies. `None` until first use (then
    /// beside the profile's snapshot folder); tests set it.
    copies_root: Option<PathBuf>,
    /// The working copy the page was asked to open, until it is open.
    pending_copy: Option<WorkingCopy>,
    /// The open save is EmuWiz's working copy of this save the game uses.
    working_copy: Option<WorkingCopy>,
    /// The open save is on a drive EmuWiz cannot watch.
    unwatchable: Option<UnwatchableSave>,
}

impl State {
    /// Opens EmuWiz's working copy of a save, named as such on the page.
    pub(super) fn open_working_copy(&mut self, ctx: &egui::Context, copy: WorkingCopy) {
        let path = copy.copy.clone();
        self.pending_copy = Some(copy);
        self.open_path(ctx, path);
    }

    #[cfg(test)]
    pub(super) fn where_for_tests(
        &mut self,
        unwatchable: Option<UnwatchableSave>,
        working_copy: Option<WorkingCopy>,
    ) {
        self.unwatchable = unwatchable;
        self.working_copy = working_copy;
    }

    fn copies_root(&mut self) -> Option<PathBuf> {
        #[cfg(not(test))]
        if self.copies_root.is_none() {
            self.copies_root = archivefs_core::save_snapshots::default_snapshot_root()
                .ok()
                .map(|root| archivefs_core::save_storage_guard::working_copy_root_beside(&root));
        }
        self.copies_root.clone()
    }

    #[cfg(test)]
    pub(super) fn for_home(home: &Path, dirs: Dirs) -> Self {
        Self {
            roots: Some(DiscoveryRoots::under_home(home)),
            templates: Some(TemplateStore::at(home.join("save-templates"))),
            dirs: Some(dirs),
            ..Self::default()
        }
    }

    fn dirs(&mut self) -> Result<Dirs, String> {
        if self.dirs.is_none() {
            self.dirs = Some(Dirs::live().map_err(|error| error.to_string())?);
            self.database = archivefs_core::default_database_path().ok();
        }
        Ok(self.dirs.clone().expect("set above"))
    }

    fn store(&mut self) -> Option<TemplateStore> {
        if self.templates.is_none() {
            self.templates = TemplateStore::live().ok();
        }
        self.templates.clone()
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        busy: &'static str,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        self.busy = Some(busy);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        let roots = self.roots.clone().or_else(DiscoveryRoots::current);
        let store = self.store();
        self.start(ctx, "Looking for saves…", move || {
            let listing = store.map(|store| store.list()).unwrap_or_default();
            let found = match roots {
                Some(roots) => commit::find_listed(&roots, &listing),
                None => Found {
                    incomplete: vec!["Your home folder could not be determined.".into()],
                    ..Found::default()
                },
            };
            Outcome::Found(Box::new(found), Box::new(listing))
        });
    }

    /// Opens `path` in the editor. Unsaved edits to another save are dropped
    /// (nothing on disk changes), so callers ask first when there are any.
    pub(super) fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let template = self.template_for(&path);
        self.open_with(ctx, path, template);
    }

    /// The template a save is opened with: the one discovery found for it, or
    /// the one it was last opened with.
    fn template_for(&self, path: &Path) -> Option<Stored> {
        let found = self
            .found
            .saves
            .iter()
            .find(|save| save.path == path)
            .and_then(|save| save.template.as_ref())
            .and_then(|key| self.listing.templates.iter().find(|t| &t.key == key));
        let shown = self.opened.as_ref().map(|opened| &opened.path);
        let shown = shown.or(self.unopened.as_ref().map(|(path, _)| path));
        // A remembered template comes through discovery, which checks it
        // still matches what is known about the file.
        found.cloned().or_else(|| {
            self.template
                .clone()
                .filter(|_| shown == Some(&path.to_path_buf()))
        })
    }

    fn open_with(&mut self, ctx: &egui::Context, path: PathBuf, template: Option<Stored>) {
        self.kept = None;
        self.choosing = None;
        self.template = template.clone();
        let dirs = self.dirs().ok();
        let store = self.store();
        let copies = self.copies_root();
        let (found, database) = (self.found.clone(), self.database.clone());
        self.start(ctx, "Reading the save…", move || {
            let working_copy = copies
                .as_deref()
                .and_then(|root| archivefs_core::save_storage_guard::working_copy_at(root, &path));
            // Only a save EmuWiz could replace is checked (a RetroArch .srm
            // discovery found), with the same check the replacement makes.
            let replaceable =
                working_copy.is_none() && found.saves.iter().any(|save| save.path == path);
            #[cfg(not(test))]
            let unwatchable = replaceable
                .then(|| {
                    archivefs_core::save_storage_guard::unwatchable_save(
                        archivefs_core::persistent_state_inventory::StateEmulator::RetroArch,
                        &path,
                        &default_closure_observer(),
                    )
                })
                .flatten();
            #[cfg(test)]
            let unwatchable = {
                let _ = replaceable;
                None
            };
            let place = Box::new(Where {
                unwatchable,
                working_copy,
            });
            let result = match &template {
                Some(stored) => {
                    let accepted = store.is_some_and(|store| store.accepted(&stored.template));
                    commit::read_with_template(&path, &stored.template, accepted)
                        .map(|opened| (opened, None))
                }
                None => commit::read_and_identify(&path, &found, database.as_deref()),
            };
            let result = result
                .map(|(opened, note)| (Box::new(opened), note))
                .map_err(|error| Unopened {
                    why: error.to_string(),
                    bytes: commit::read_bytes(&path).unwrap_or_default(),
                });
            let undo = dirs
                .and_then(|dirs| commit::undoable(&path, &dirs))
                .map(Box::new);
            Outcome::Opened(path, result, undo, place)
        });
    }

    fn compare_with(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.start(ctx, "Reading the other save…", move || {
            let result = commit::read_bytes(&path)
                .map(|bytes| {
                    Box::new(Compared {
                        document: SaveDocument::open(bytes.clone()).ok(),
                        bytes,
                    })
                })
                .map_err(|error| error.to_string());
            Outcome::Compared(path, result)
        });
    }

    fn preview(&mut self, ctx: &egui::Context) {
        self.accepts_untried = false;
        let Some(opened) = self.opened.clone() else {
            return;
        };
        let found = self.found.clone();
        let copy = self.working_copy.clone();
        match self.dirs() {
            Err(error) => self.message = Some((Notice::NotDone, error)),
            Ok(dirs) => self.start(ctx, "Checking the save is safe to replace…", move || {
                Outcome::Prepared(
                    commit::prepare_for(
                        &opened,
                        &found,
                        copy.as_ref(),
                        &dirs,
                        &default_closure_observer(),
                    )
                    .map(Box::new)
                    .map_err(|error| error.to_string()),
                )
            }),
        }
    }

    fn apply(&mut self, ctx: &egui::Context) {
        let Ok(dirs) = self.dirs() else { return };
        let Some(mut prepared) = self.prepared.take() else {
            return;
        };
        if std::mem::take(&mut self.accepts_untried) {
            prepared.accept();
        }
        if !self
            .opened
            .as_ref()
            .is_some_and(|open| prepared.matches(open))
        {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.writing = self.job.is_none();
        let target = self.opened.as_ref().map(|open| open.path.clone());
        self.start(ctx, "Backing up and replacing the save…", move || {
            let _writing = crate::save_writes::writing();
            // One fresh look at the save's drive first (owner 2026-12-24).
            if let Some(Err(why)) = target
                .as_deref()
                .map(archivefs_core::bounded_paths::refuse_unless_answering)
            {
                return Outcome::Applied(Err((false, why)));
            }
            Outcome::Applied(
                commit::apply(&prepared, &dirs, now, &default_closure_observer())
                    .map(Box::new)
                    .map_err(|error| match &target {
                        Some(target) => failure_at(error, target),
                        None => failure(error),
                    }),
            )
        });
    }

    fn undo(&mut self, ctx: &egui::Context) {
        let Some(receipt) = self.undo.clone() else {
            return;
        };
        self.writing = self.job.is_none();
        self.start(ctx, "Putting the previous save back…", move || {
            let _writing = crate::save_writes::writing();
            if let Err(why) = archivefs_core::bounded_paths::refuse_unless_answering(
                &receipt.target_binding.target_path,
            ) {
                return Outcome::Undone(Err((false, why)));
            }
            Outcome::Undone(
                commit::undo(&receipt, &default_closure_observer())
                    .map_err(|error| failure_at(error, &receipt.target_binding.target_path)),
            )
        });
    }

    fn export(&mut self, ctx: &egui::Context, destination: PathBuf) {
        let Some(opened) = self.opened.clone() else {
            return;
        };
        self.start(ctx, "Writing the copy…", move || {
            Outcome::Exported(
                "Edited copy",
                commit::export(&opened, &destination)
                    .map(|()| destination)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    fn export_unchanged(&mut self, ctx: &egui::Context, path: PathBuf, destination: PathBuf) {
        self.start(ctx, "Writing the copy…", move || {
            Outcome::Exported(
                "Unchanged copy",
                commit::export_unchanged(&path, &destination)
                    .map(|()| destination)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    fn identify_from(&mut self, ctx: &egui::Context, rom: PathBuf) {
        let Some(opened) = self.opened.clone() else {
            return;
        };
        self.start(ctx, "Reading the ROM's header…", move || {
            Outcome::Rom(release::from_rom(&opened.document, &rom))
        });
    }

    /// Takes a release; whether the save may then be edited is the core's
    /// decision.
    fn identify(&mut self, identified: Option<release::Identified>) {
        if let Some(opened) = &mut self.opened {
            let result = opened.document.identify(identified);
            self.release_note = None;
            self.edited(result);
        }
    }

    /// An edit happened: any earlier preview no longer describes it.
    fn edited(&mut self, result: Result<(), EditError>) {
        self.prepared = None;
        self.message = match result {
            Ok(()) => None,
            Err(error) => Some((Notice::NotDone, format!("Not changed: {error}."))),
        };
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let outcome = match job.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.busy = None;
                if std::mem::take(&mut self.writing) {
                    let stopped = "the save worker stopped".to_string();
                    self.message = Some(failed_write("", (true, stopped)));
                    self.reopen(ctx);
                } else {
                    let text = "The save worker stopped. Try again.".to_string();
                    self.message = Some((Notice::NotDone, text));
                }
                return;
            }
        };
        self.job = None;
        self.busy = None;
        self.writing = false;
        match outcome {
            Outcome::Found(found, listing) => {
                self.found = *found;
                self.listing = *listing;
            }
            Outcome::Opened(path, result, undo, place) => {
                let pending = self.pending_copy.take().filter(|copy| copy.copy == path);
                self.working_copy = place.working_copy.or(pending);
                self.unwatchable = place.unwatchable;
                let kept = self.kept.take();
                self.prepared = None;
                self.compared = None;
                self.typing.clear();
                self.find.clear();
                self.undo = undo;
                self.unopened = None;
                self.release_note = None;
                match result {
                    Ok((mut opened, note)) => {
                        if let Some(chosen) = kept
                            && opened.document.identified().is_none()
                        {
                            let _ = opened.document.identify(Some(chosen));
                        }
                        self.opened = Some(opened);
                        self.release_note =
                            note.map(|note| format!("Not found automatically: {note}."));
                    }
                    Err(Unopened { why, bytes }) => {
                        self.opened = None;
                        let text = format!("{}: {why}", path.display());
                        self.unopened = Some((path, bytes));
                        self.message = Some(match self.message.take() {
                            Some((notice, earlier)) => (notice, format!("{earlier} {text}")),
                            None => (Notice::NotDone, text),
                        });
                    }
                }
            }
            Outcome::Templates(result, listing) => {
                self.message = Some(match result {
                    Ok(done) => (Notice::Done, done),
                    Err(error) => (Notice::NotDone, error),
                });
                self.listing = *listing;
            }
            Outcome::Compared(path, result) => match result {
                Ok(compared) => self.compared = Some((path, compared)),
                Err(error) => self.message = Some((Notice::NotDone, error)),
            },
            Outcome::Prepared(result) => match result {
                // An edit made meanwhile makes the preview worthless.
                Ok(prepared) => {
                    self.prepared = Some(prepared).filter(|ready| {
                        self.opened.as_ref().is_some_and(|open| ready.matches(open))
                    });
                }
                Err(error) => {
                    self.message = Some((Notice::NotDone, format!("Nothing was written: {error}.")))
                }
            },
            Outcome::Applied(result) => {
                let failed = result.as_ref().is_err_and(|(changed, _)| !changed);
                self.message = Some(match result {
                    Ok(applied) if applied.opened_meanwhile => (
                        Notice::Check,
                        "The save was replaced, but a program may have opened it at the same \
                         moment. Close it and check the save. Undo is offered below while the file \
                         still holds exactly what EmuWiz wrote; the previous save is backed up."
                            .into(),
                    ),
                    Ok(_) => (
                        Notice::Done,
                        "The save was replaced. The previous save is backed up and Undo is \
                         available."
                            .into(),
                    ),
                    Err(error) => failed_write("The save was not replaced", error),
                });
                if !failed {
                    self.reopen(ctx);
                }
            }
            Outcome::Undone(result) => {
                let failed = result.as_ref().is_err_and(|(changed, _)| !changed);
                self.message = Some(match result {
                    Ok(true) => (
                        Notice::Check,
                        "The previous save is back, but a program may have opened it at the same \
                         moment. Close it and check the save."
                            .into(),
                    ),
                    Ok(false) => (
                        Notice::Done,
                        "The previous save is back, exactly as it was.".into(),
                    ),
                    Err(error) => failed_write("Undo changed nothing", error),
                });
                if !failed {
                    self.reopen(ctx);
                }
            }
            Outcome::Rom(result) => match result {
                Ok(identified) => self.identify(Some(identified)),
                Err(error) => {
                    self.release_note = Some(format!("That ROM does not settle it: {error}."));
                }
            },
            Outcome::Exported(what, result) => {
                self.message = Some(match result {
                    Ok(path) => (
                        Notice::Done,
                        format!(
                            "{what} written and checked: {}. The original was not changed.",
                            path.display()
                        ),
                    ),
                    Err(error) => (Notice::NotDone, format!("No copy was made: {error}.")),
                });
            }
        }
    }

    fn reopen(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.opened.as_ref().map(|opened| opened.path.clone()) {
            let chosen = self.opened.as_ref().and_then(|opened| {
                opened.document.identified().filter(|known| {
                    matches!(known.route, release::Route::Manual | release::Route::Rom(_))
                })
            });
            let chosen = chosen.cloned();
            self.open_path(ctx, path);
            self.kept = chosen;
        }
    }

    /// The person accepts the open save's user template as it is now.
    fn accept_template(&mut self, ctx: &egui::Context) {
        let Some(template) = self
            .opened
            .as_ref()
            .and_then(|opened| opened.document.user_template())
            .cloned()
        else {
            return;
        };
        let Some(store) = self.store() else {
            self.message = Some((Notice::NotDone, "EmuWiz's data folder is not known.".into()));
            return;
        };
        match store.accept(&template) {
            Ok(()) => {
                self.message = Some((
                    Notice::Done,
                    format!(
                        "You accepted the template “{}”. Changing what it reads or writes asks \
                         again.",
                        template.name
                    ),
                ));
                self.reopen(ctx);
            }
            Err(error) => self.message = Some((Notice::NotDone, error.to_string())),
        }
    }

    fn unsaved(&self) -> bool {
        self.opened
            .as_ref()
            .is_some_and(|opened| opened.document.is_changed())
    }
}

fn failed_write(nothing: &str, (changed, error): Failure) -> (Notice, String) {
    if changed {
        (
            Notice::Check,
            format!(
                "EmuWiz could not confirm the result: {error}. Check the save before starting the \
                 emulator; the previous save is kept in EmuWiz's restore-backups folder."
            ),
        )
    } else {
        (Notice::NotDone, format!("{nothing}: {error}."))
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    let ctx = ui.ctx().clone();
    state.poll(&ctx);
    if !state.started {
        state.started = true;
        state.refresh(&ctx);
    }
    let idle = state.job.is_none();
    let can_open = idle && !state.unsaved();
    let mut open = None;
    use crate::ui::page_kit;
    page_kit::page_header(
        ui,
        "Save Editor",
        "Look inside a game save, change named values safely, and compare or undo.",
        None,
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 10.0);
        let clicked = page_kit::primary_button(ui, "Open a save file…").clicked() && can_open;
        // Changes made while the chooser was open are never thrown away.
        open = crate::ui::picker::Dialog::new()
            .set_title("Choose a saved game")
            .pick_file_if(&ctx, clicked)
            .filter(|_| can_open);
        if page_kit::secondary_button(ui, "Look again").clicked() && idle {
            state.refresh(&ctx);
        }
        if state.unsaved() {
            ui.label("Save or discard your changes before opening another save.");
        }
        if let Some(busy) = state.busy {
            ui.spinner();
            ui.label(busy);
        }
    });
    // With a save open the result is shown beside the buttons that caused it.
    if state.opened.is_none() {
        message(ui, state);
    }
    page_kit::section_title(
        ui,
        &format!(
            "RetroArch saves EmuWiz can edit ({})",
            state.found.saves.len()
        ),
    );
    if state.found.saves.is_empty() && idle {
        ui.label("None were found. Use “Open a save file…” for a save kept elsewhere.");
    }
    for save in &state.found.saves {
        let name = save
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let selected = state
            .opened
            .as_ref()
            .is_some_and(|opened| opened.path == save.path);
        ui.push_id(&save.path, |ui| {
            let subtitle = format!("{}  ·  {name}", save.platform);
            let action = if selected { "Showing" } else { "Open" };
            if page_kit::list_row(
                ui,
                &page_kit::ListRow {
                    name: &save.game,
                    subtitle: &subtitle,
                    date: "",
                    actions: &[action],
                    icon: None,
                },
            ) == Some(0)
                && can_open
            {
                open = Some(save.path.clone());
            }
            page_kit::advanced_section(ui, "save-editor-where", |ui| {
                ui.label(save.path.display().to_string());
            });
        });
    }
    for line in &state.found.incomplete {
        ui.colored_label(theme::warning(ui), format!("Not checked: {line}"));
    }
    ui.collapsing("Supported games", |ui| {
        let mut games = save_editor::supported();
        games.sort_by_key(|format| (format.platform, format.game));
        let mut platform = "";
        for format in games {
            if platform != format.platform {
                platform = format.platform;
                ui.add_space(theme::SPACE_XS);
                ui.strong(platform);
            }
            ui.label(format!("{}. {}", format.game, format.notes));
        }
    });
    if let Some(path) = open {
        state.message = None;
        state.open_path(&ctx, path);
    }
    if state.opened.is_some() {
        card(ui, |ui| opened_save(ui, state, idle));
    } else if let Some((path, bytes)) = state.unopened.take() {
        card(ui, |ui| {
            ui.heading("Not a save EmuWiz can edit");
            ui.label(egui::RichText::new(path.display().to_string()).small());
            copy_unchanged(ui, state, &path, idle);
            let fitting: Vec<Stored> = state
                .listing
                .templates
                .iter()
                .filter(|stored| stored.template.fits(&bytes).is_ok())
                .cloned()
                .collect();
            let listed = state.found.saves.iter().find(|save| save.path == path);
            let game_key = listed.and_then(|save| save.game_key.clone());
            let note = listed.and_then(|save| save.note.clone());
            // What is known about the file, kept with a remembered template.
            let context = listed.map_or_else(
                || SaveContext {
                    size: bytes.len() as u64,
                    ..SaveContext::default()
                },
                |save| save.context.clone(),
            );
            if let Some(note) = &note {
                ui.colored_label(theme::warning(ui), note);
            }
            if fitting.is_empty() {
                ui.label(
                    "None of your own templates fits this file. You can make one under “Create \
                     an editor for another game” below.",
                );
            } else if let Some(stored) = state.choosing.clone() {
                match confirm_template(ui, &stored, game_key.as_deref(), idle) {
                    Some(Confirmed::Once) => {
                        state.choosing = None;
                        state.open_with(&ctx, path.clone(), Some(stored));
                    }
                    Some(Confirmed::Remember) => {
                        state.choosing = None;
                        let remembered = Remembered {
                            template: stored.key.clone(),
                            context: context.clone(),
                        };
                        match state
                            .store()
                            .map(|store| store.remember(&path, &remembered))
                        {
                            Some(Ok(())) => {
                                state.listing.remembered.insert(path.clone(), remembered);
                                state.open_with(&ctx, path.clone(), Some(stored));
                            }
                            Some(Err(error)) => {
                                state.message = Some((Notice::NotDone, error.to_string()));
                            }
                            None => {
                                state.message = Some((
                                    Notice::NotDone,
                                    "Your templates folder could not be found.".into(),
                                ));
                            }
                        }
                    }
                    Some(Confirmed::Link(key)) => {
                        state.choosing = None;
                        let mut template = stored.template.clone();
                        template.recognise.games.push(key);
                        match state
                            .store()
                            .map(|store| store.save(&template, Some(&stored.key)))
                        {
                            Some(Ok(linked)) => {
                                for kept in &mut state.listing.templates {
                                    if kept.key == linked.key {
                                        *kept = linked.clone();
                                    }
                                }
                                state.open_with(&ctx, path.clone(), Some(linked));
                            }
                            Some(Err(error)) => {
                                state.message = Some((Notice::NotDone, error.to_string()));
                            }
                            None => {
                                state.message = Some((
                                    Notice::NotDone,
                                    "Your templates folder could not be found.".into(),
                                ));
                            }
                        }
                    }
                    Some(Confirmed::Cancel) => state.choosing = None,
                    None => {}
                }
            } else {
                ui.label(
                    "Your own templates that fit this file's size (user-defined, not verified). \
                     Fitting the size does not show the save is that game's:",
                );
                ui.horizontal_wrapped(|ui| {
                    for stored in fitting {
                        let label = format!("Open with “{}”…", stored.template.name);
                        if action_button(ui, &label, ActionStyle::Secondary, idle).clicked() {
                            state.choosing = Some(stored);
                        }
                    }
                });
            }
            super::hex_view::rows(ui, &bytes, "save_editor_unopened", &[], None);
        });
        if state.unopened.is_none() && state.opened.is_none() {
            state.unopened = Some((path, bytes));
        }
    }
    card(ui, |ui| {
        egui::CollapsingHeader::new(format!(
            "Your templates ({})",
            state.listing.templates.len()
        ))
        .id_salt("save_editor_templates")
        .show(ui, |ui| your_templates(ui, state, idle));
    });
    card(ui, |ui| {
        egui::CollapsingHeader::new("Create an editor for another game")
            .id_salt("save_editor_creator")
            .show(ui, |ui| {
                let store = state.store();
                let can_open = idle && !state.unsaved();
                match super::save_editor_creator::show(ui, &mut state.creator, store.as_ref()) {
                    Some(super::save_editor_creator::Action::Saved) if idle => state.refresh(&ctx),
                    Some(super::save_editor_creator::Action::Open(path, stored)) if can_open => {
                        state.message = None;
                        state.open_with(&ctx, path, Some(*stored));
                    }
                    _ => {}
                }
            });
    });
}

/// What the person can do with templates they made or were given.
enum TemplateAction {
    Import(PathBuf),
    Export(Stored, PathBuf),
    Unlink(Stored, String),
}

/// The person's templates: what each is linked to and whether it was
/// accepted, with import, export and unlinking.
fn your_templates(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    ui.label(
        "Templates you made or were given. They are user-defined, not verified by EmuWiz, and \
         contain no code. A template you import still has to be accepted before its first \
         edit, unless you accepted exactly the same layout before.",
    );
    let store = state.store();
    let mut action = None;
    let pick_clicked = action_button(
        ui,
        "Import a template…",
        ActionStyle::Secondary,
        idle && store.is_some(),
    )
    .clicked();
    if let Some(path) = crate::ui::picker::Dialog::new()
        .set_title("Choose a save template to import")
        .add_filter("Save template", &["json"])
        .pick_file_if(ui.ctx(), pick_clicked)
    {
        action = Some(TemplateAction::Import(path));
    }
    for problem in &state.listing.problems {
        ui.colored_label(theme::warning(ui), problem);
    }
    for stored in &state.listing.templates {
        let template = &stored.template;
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(&template.name);
            if !template.game.trim().is_empty() {
                ui.label(format!("for {}", template.game));
            }
            if !template.platform.trim().is_empty() {
                status_badge(ui, &template.platform, StatusTone::Info);
            }
            let accepted = store.as_ref().is_some_and(|store| store.accepted(template));
            if accepted {
                status_badge(ui, "Accepted by you", StatusTone::Success);
            } else {
                status_badge(ui, "Not accepted yet", StatusTone::Warning);
            }
        });
        let remembered = state
            .listing
            .remembered
            .values()
            .filter(|kept| kept.template == stored.key)
            .count();
        ui.label(
            egui::RichText::new(format!(
                "{} values, {} checksums; fits saves of {} bytes; remembered for {remembered} \
                 save files",
                template.fields.len(),
                template.checksums.len(),
                template.recognise.size
            ))
            .small(),
        );
        ui.horizontal_wrapped(|ui| {
            if template.recognise.games.is_empty() {
                ui.label(egui::RichText::new("Not linked to any game.").small());
            }
            for game in &template.recognise.games {
                ui.label(format!("Linked to {game}"));
                if ui
                    .add_enabled(idle, egui::Button::new("Unlink").small())
                    .on_hover_text("Saves of this game are no longer offered this template.")
                    .clicked()
                {
                    action = Some(TemplateAction::Unlink(stored.clone(), game.clone()));
                }
            }
            let pick_clicked = action_button(ui, "Export…", ActionStyle::Secondary, idle)
                .on_hover_text("Writes the template to a new file you can share.")
                .clicked();
            if let Some(path) = crate::ui::picker::Dialog::new()
                .of(&stored.key)
                .set_title("Export the template to a new file")
                .set_file_name(format!("{}.json", stored.key))
                .save_file_if(ui.ctx(), pick_clicked)
            {
                action = Some(TemplateAction::Export(stored.clone(), path));
            }
        });
    }
    let (Some(action), Some(store)) = (action, store) else {
        return;
    };
    // The chosen file may be on a slow or remote disk: never read or
    // written on the window's thread.
    let busy = match &action {
        TemplateAction::Import(_) => "Importing the template…",
        TemplateAction::Export(..) => "Exporting the template…",
        TemplateAction::Unlink(..) => "Unlinking the template…",
    };
    state.start(ui.ctx(), busy, move || {
        let result = match action {
            TemplateAction::Import(path) => store.import(&path).map(|stored| {
                format!(
                    "Imported “{}”. Check it on a copy, and accept it before the first edit.",
                    stored.template.name
                )
            }),
            TemplateAction::Export(stored, path) => store
                .export(&stored, &path)
                .map(|()| format!("Exported to {}.", path.display())),
            TemplateAction::Unlink(stored, game) => store
                .unlink(&stored, &game)
                .map(|_| format!("“{}” is no longer linked to {game}.", stored.template.name)),
        };
        Outcome::Templates(
            result.map_err(|error| error.to_string()),
            Box::new(store.list()),
        )
    });
}

enum Confirmed {
    /// Use the template for this save now, remembering nothing.
    Once,
    /// Remember the template for this one save file, then use it.
    Remember,
    /// Link the template to this save's game, then use it.
    Link(String),
    Cancel,
}

/// Asks the person to confirm a template picked for a save it is not linked
/// to. `game` is the save's game as the save identity names it, when known.
fn confirm_template(
    ui: &mut egui::Ui,
    stored: &Stored,
    game: Option<&str>,
    idle: bool,
) -> Option<Confirmed> {
    let template = &stored.template;
    let made_for = if template.recognise.games.is_empty() {
        format!("“{}” is not linked to any game yet", template.name)
    } else {
        format!(
            "“{}” is linked to {}",
            template.name,
            template.recognise.games.join(", ")
        )
    };
    let this = game.map_or_else(
        || "EmuWiz cannot tell which game this save belongs to".to_string(),
        |game| format!("this save belongs to {game}"),
    );
    banner(
        ui,
        "Use this template for this save?",
        &format!(
            "{made_for}, and {this}. The file being the right size does not show it is the same \
             game: check the values it shows before changing anything. Edits still need the \
             template accepted, a preview and a confirmation."
        ),
        StatusTone::Warning,
    );
    let mut chosen = None;
    ui.horizontal_wrapped(|ui| {
        if action_button(ui, "Use it once", ActionStyle::Primary, idle).clicked() {
            chosen = Some(Confirmed::Once);
        }
        // A save EmuWiz cannot tie to a game can keep its choice by file.
        if game.is_none()
            && action_button(
                ui,
                "Remember it for this save",
                ActionStyle::Secondary,
                idle,
            )
            .on_hover_text(
                "This file opens with this template from now on, whatever its contents \
                     become, shown as remembered and not verified. No other file is affected. \
                     You are asked again if what EmuWiz knows about the file (emulator, \
                     system, game, size) changes, or the template no longer fits it.",
            )
            .clicked()
        {
            chosen = Some(Confirmed::Remember);
        }
        if let Some(game) = game
            && action_button(
                ui,
                format!("Use it and link it to {game}"),
                ActionStyle::Secondary,
                idle,
            )
            .on_hover_text(
                "Saves of this game will be offered this template from now on. A template can \
                 be linked to several compatible games or regions.",
            )
            .clicked()
        {
            chosen = Some(Confirmed::Link(game.to_string()));
        }
        if ui.button("Cancel").clicked() {
            chosen = Some(Confirmed::Cancel);
        }
    });
    chosen
}

/// Always offered, whatever the file holds.
fn copy_unchanged(ui: &mut egui::Ui, state: &mut State, path: &Path, idle: bool) {
    let pick_clicked = action_button(ui, "Back up unchanged…", ActionStyle::Secondary, idle)
        .on_hover_text("Copies the file exactly as it is to a new file.")
        .clicked();
    if let Some(destination) = crate::ui::picker::Dialog::new()
        .of(path)
        .set_title("Choose a new file for the unchanged copy")
        .set_file_name(copy_name(path, "backup"))
        .save_file_if(ui.ctx(), pick_clicked)
    {
        state.export_unchanged(&ui.ctx().clone(), path.to_path_buf(), destination);
    }
}

/// Which release of the game wrote the save, and how to say so.
fn release_choice(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &state.opened else { return };
    let releases = opened.document.releases();
    let by_save = opened.document.named_by_save();
    let standing = opened.document.standing();
    let identified = opened.document.identified();
    let current = identified.map(|known| known.release.id);
    let idle = idle && !opened.document.is_changed() && !by_save;
    let mut choice = None;
    let mut rom = None;
    ui.horizontal_wrapped(|ui| {
        let (label, tone) = if standing.can_edit && opened.document.release_untried() {
            ("Can be edited, not fully tested", StatusTone::Warning)
        } else if standing.can_edit {
            ("Can be edited", StatusTone::Success)
        } else if standing.values_known {
            ("View only", StatusTone::Warning)
        } else {
            ("Cannot be edited", StatusTone::Blocked)
        };
        status_badge(ui, label, tone);
        ui.label("Release");
        ui.add_enabled_ui(idle, |ui| {
            egui::ComboBox::from_id_salt("save_editor_release")
                .width(260.0)
                .selected_text(identified.map_or("Choose…", |known| known.release.name))
                .show_ui(ui, |ui| {
                    for release in releases {
                        let name = format!("{} ({})", release.name, release.support.label());
                        let selected = current == Some(release.id);
                        if ui.selectable_label(selected, name).clicked() && !selected {
                            choice = release::chosen(&opened.document, release.id);
                        }
                    }
                });
        });
        let clicked = action_button(ui, "Pick the ROM…", ActionStyle::Secondary, idle)
            .on_hover_text(
                "Reads the header of any ROM, in your library or not, to find its region and \
                 revision. The ROM is not changed.",
            )
            .clicked();
        rom = crate::ui::picker::Dialog::new()
            .of(&opened.path)
            .set_title("Choose the game this save belongs to")
            .add_filter("ROMs", &[&release::ROM_ENDINGS[..], &["zip"]].concat())
            .pick_file_if(ui.ctx(), clicked)
            .filter(|_| idle);
    });
    if let Some(known) = identified {
        ui.label(egui::RichText::new(format!("{}, {}", known.release.name, known.how())).small());
    }
    if let Some(note) = &state.release_note {
        ui.colored_label(theme::warning(ui), note);
    }
    if standing.can_edit {
        ui.label(egui::RichText::new(&standing.text).small());
    } else {
        ui.colored_label(theme::warning(ui), &standing.text);
    }
    if choice.is_some() {
        state.identify(choice);
    } else if let Some(rom) = rom {
        state.identify_from(&ui.ctx().clone(), rom);
    }
}

fn message(ui: &mut egui::Ui, state: &State) {
    if let Some((notice, text)) = &state.message {
        let (title, tone) = match notice {
            Notice::Done => ("Done", StatusTone::Success),
            Notice::Check => ("Check the save", StatusTone::Warning),
            Notice::NotDone => ("Not done", StatusTone::Blocked),
        };
        banner(ui, title, text, tone);
    }
}

fn opened_save(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &state.opened else { return };
    if opened.document.user_template().is_some() {
        template_header(ui, state, idle);
        return opened_values(ui, state, idle);
    }
    let info = opened.document.info();
    let export_only = opened.document.export_only();
    ui.heading(info.game);
    ui.label(egui::RichText::new(opened.path.display().to_string()).small());
    where_it_is(ui, state);
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, info.platform, StatusTone::Info);
        let checksums = opened.document.checksums();
        if checksums.iter().all(save_editor::Checksum::ok) {
            status_badge(ui, "Checksums correct", StatusTone::Success);
        } else {
            status_badge(ui, "Wrong checksum", StatusTone::Warning);
        }
        if export_only {
            status_badge(ui, "Edited copy only", StatusTone::Info);
        }
    });
    let path = opened.path.clone();
    copy_unchanged(ui, state, &path, idle);
    release_choice(ui, state, idle);
    opened_values(ui, state, idle);
}

/// A save opened with the person's own template: never shown as verified.
fn template_header(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &state.opened else { return };
    let Some(template) = opened.document.user_template() else {
        return;
    };
    let title = if template.game.trim().is_empty() {
        template.name.clone()
    } else {
        template.game.clone()
    };
    ui.heading(title);
    ui.label(egui::RichText::new(opened.path.display().to_string()).small());
    let standing = opened.document.standing();
    let platform = template.platform.clone();
    let name = template.name.clone();
    let sums = opened.document.checksums();
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, "User-defined template", StatusTone::Warning);
        status_badge(ui, "Not verified by EmuWiz", StatusTone::Warning);
        if !platform.is_empty() {
            status_badge(ui, &platform, StatusTone::Info);
        }
        if sums.is_empty() {
            let why = "This template protects no checksum. If the game checks its save, an edit \
                       made with it may not load: try edits on a copy first.";
            ui.scope(|ui| status_badge(ui, "No checksum described", StatusTone::Warning))
                .response
                .on_hover_text(why);
        } else if sums.iter().all(save_editor::Checksum::ok) {
            status_badge(ui, "Its checksums match", StatusTone::Success);
        } else {
            status_badge(ui, "Its checksum does not match", StatusTone::Warning);
        }
        if standing.can_edit {
            status_badge(ui, "Accepted by you", StatusTone::Success);
        } else {
            status_badge(ui, "View only", StatusTone::Warning);
        }
    });
    let path = opened.path.clone();
    copy_unchanged(ui, state, &path, idle);
    template_choice(ui, state, &path, idle);
    if !sums.iter().all(save_editor::Checksum::ok) {
        // Accepting would not help: the description does not fit this save.
        ui.colored_label(theme::warning(ui), &standing.text);
        return;
    }
    if standing.can_edit {
        ui.label(egui::RichText::new(&standing.text).small());
        return;
    }
    banner(
        ui,
        "Accept this template before editing",
        &format!(
            "“{name}” was made by a person, not checked by EmuWiz. Its values are shown as it \
             describes them. Once accepted, an edit may change only the bytes of those values, \
             and every edit is still previewed, confirmed and backed up with Undo. You are asked \
             again only if what it reads or writes changes. Try edits on a copy first."
        ),
        StatusTone::Warning,
    );
    if action_button(ui, "Accept this template", ActionStyle::Primary, idle).clicked() {
        state.accept_template(&ui.ctx().clone());
    }
}

/// Lets the person correct which template a save is opened with.
fn template_choice(ui: &mut egui::Ui, state: &mut State, path: &Path, idle: bool) {
    let remembered = state.listing.remembered.contains_key(path);
    let can_reopen = idle && !state.unsaved();
    let (mut change, mut forget) = (false, false);
    ui.horizontal_wrapped(|ui| {
        if remembered {
            status_badge(
                ui,
                "Remembered for this save, not verified",
                StatusTone::Warning,
            );
        }
        change = action_button(ui, "Change template…", ActionStyle::Secondary, can_reopen)
            .on_hover_text("Opens the save again so you can choose another template.")
            .clicked();
        if remembered {
            forget = action_button(
                ui,
                "Forget remembered template",
                ActionStyle::Secondary,
                idle,
            )
            .clicked();
        }
    });
    if forget {
        match state.store().map(|store| store.forget(path)) {
            Some(Ok(())) => {
                state.listing.remembered.remove(path);
                state.message = Some((
                    Notice::Done,
                    "Forgotten: this save will ask for a template next time.".into(),
                ));
            }
            Some(Err(error)) => state.message = Some((Notice::NotDone, error.to_string())),
            None => {}
        }
    }
    if change {
        state.message = None;
        state.open_with(&ui.ctx().clone(), path.to_path_buf(), None);
    }
}

/// The values of an opened save, and what can be done with them.
fn opened_values(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &state.opened else { return };
    let can_edit = opened.document.standing().can_edit;
    let export_only = opened.document.export_only();
    if let Some(reason) = opened.document.needs_repair().map(str::to_string) {
        ui.colored_label(theme::warning(ui), reason);
        ui.label(
            "EmuWiz can recompute the documented checksum. That makes the save load again; it \
             cannot tell whether the data itself was damaged.",
        );
        if action_button(
            ui,
            "Repair the checksum",
            ActionStyle::Secondary,
            idle && can_edit,
        )
        .clicked()
            && let Some(opened) = &mut state.opened
        {
            let result = opened.document.repair_checksums();
            state.edited(result);
        }
        message(ui, state);
        ui.separator();
        hex(ui, state, false);
        return;
    }
    let tabs = [
        (Tab::Values, "Values"),
        (Tab::Hex, "Hex"),
        (Tab::Compare, "Compare"),
    ];
    if let Some(tab) = tab_row(ui, &tabs, state.tab) {
        state.tab = tab;
    }
    ui.add_space(theme::SPACE_XS);
    match state.tab {
        Tab::Values => values(ui, state, idle && can_edit),
        // A user template's values keep their limits only through the
        // Values tab: its bytes are shown, never set one by one.
        Tab::Hex => {
            let raw_allowed = state
                .opened
                .as_ref()
                .is_some_and(|opened| opened.document.user_template().is_none());
            hex(ui, state, idle && can_edit && raw_allowed)
        }
        Tab::Compare => compare(ui, state, idle),
    }
    ui.separator();
    message(ui, state);
    review(ui, state, idle, export_only);
}

fn values(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &mut state.opened else {
        return;
    };
    if !opened.document.standing().values_known {
        ui.label("The named values are not shown, because they would be read from wrong places.");
        return;
    }
    let fields = opened.document.fields();
    let mut edit: Option<(String, Value)> = None;
    ui.horizontal(|ui| {
        ui.label("Find a value");
        ui.add(egui::TextEdit::singleline(&mut state.find).desired_width(200.0));
    });
    let mut groups: Vec<(&str, Vec<&Field>)> = Vec::new();
    for field in fields.iter().filter(|field| found(field, &state.find)) {
        match groups.last_mut() {
            Some((name, list)) if *name == field.group => list.push(field),
            _ => groups.push((&field.group, vec![field])),
        }
    }
    if groups.is_empty() {
        ui.label("No value has that name.");
    }
    for (group, fields) in groups {
        ui.add_space(theme::SPACE_XS);
        ui.strong(group);
        egui::Grid::new(("save_editor", group))
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                for field in fields {
                    ui.label(&field.label);
                    let typing = &mut state.typing;
                    ui.add_enabled_ui(idle, |ui| {
                        ui.horizontal(|ui| {
                            if let Some(value) = field_editor(ui, field, typing) {
                                edit = Some((field.id.clone(), value));
                            }
                            let editable = !matches!(field.kind, FieldKind::ReadOnly);
                            if let Some(gap) = opened.document.gap(&field.id)
                                && editable
                            {
                                gap_label(ui, gap);
                            }
                        });
                    });
                    ui.end_row();
                }
            });
    }
    if let Some((id, value)) = edit.filter(|_| idle) {
        let result = opened.document.set(&id, &value);
        state.edited(result);
    }
}

/// Every word of `find` is in the value's name or its group's.
fn found(field: &Field, find: &str) -> bool {
    let name = format!("{} {}", field.group, field.label).to_lowercase();
    let find = find.to_lowercase();
    find.split_whitespace().all(|word| name.contains(word))
}

/// The control for one value. Returns the new value once it is entered.
fn field_editor(
    ui: &mut egui::Ui,
    field: &Field,
    typing: &mut BTreeMap<String, String>,
) -> Option<Value> {
    match (&field.kind, &field.value) {
        (FieldKind::Number { min, max }, Value::Number(current)) => {
            let mut number = *current;
            let response = ui
                .add(
                    egui::DragValue::new(&mut number)
                        .range(*min..=*max)
                        .clamp_existing_to_range(false)
                        .update_while_editing(false),
                )
                .on_hover_text(format!("{min} to {max}"));
            (response.changed() && number != *current).then_some(Value::Number(number))
        }
        (FieldKind::Choice(options), Value::Number(current)) => {
            let mut chosen = *current;
            egui::ComboBox::from_id_salt(&field.id)
                .selected_text(field.display())
                .show_ui(ui, |ui| {
                    for (value, name) in *options {
                        ui.selectable_value(&mut chosen, *value, *name);
                    }
                });
            (chosen != *current).then_some(Value::Number(chosen))
        }
        (FieldKind::Toggle, Value::Toggle(current)) => {
            let mut on = *current;
            ui.checkbox(&mut on, "")
                .changed()
                .then_some(Value::Toggle(on))
        }
        (FieldKind::Text { max_chars }, Value::Text(current)) => {
            let text = typing
                .entry(field.id.clone())
                .or_insert_with(|| current.clone());
            let response = ui.add(
                egui::TextEdit::singleline(text)
                    .char_limit(*max_chars)
                    .desired_width(140.0),
            );
            if !response.lost_focus() {
                return None;
            }
            let entered = typing.remove(&field.id)?;
            (entered != *current).then_some(Value::Text(entered))
        }
        _ => {
            ui.label(field.display());
            None
        }
    }
}

fn hex(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(opened) = &mut state.opened else {
        return;
    };
    if opened.document.user_template().is_some() {
        ui.label(
            "Rows that differ from the original are highlighted. With your own template, change \
             values on the Values tab: setting single bytes could step past a value's limits or \
             change bits it does not own, so it is turned off here.",
        );
    } else {
        ui.label(
            "Rows that differ from the original are highlighted. A byte change is kept only if \
             the whole save still passes the game's checks; checksums are recomputed for you.",
        );
    }
    let mut set = None;
    ui.horizontal(|ui| {
        ui.label("Offset");
        ui.add(egui::TextEdit::singleline(&mut state.hex_offset).desired_width(80.0));
        ui.label("Byte");
        ui.add(egui::TextEdit::singleline(&mut state.hex_value).desired_width(40.0));
        let parsed = diff::parse_hex(&state.hex_offset)
            .zip(diff::parse_hex(&state.hex_value).and_then(|value| u8::try_from(value).ok()));
        if action_button(
            ui,
            "Set byte",
            ActionStyle::Secondary,
            idle && parsed.is_some(),
        )
        .clicked()
        {
            set = parsed;
        }
    });
    let changed = diff::rows(&diff::ranges(
        opened.document.original(),
        opened.document.working(),
    ));
    super::hex_view::rows(
        ui,
        opened.document.working(),
        "save_editor_hex",
        &changed,
        None,
    );
    if let Some((offset, value)) = set {
        let result = opened.document.set_byte(offset, value);
        state.typing.clear();
        state.edited(result);
    }
}

fn compare(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let clicked = action_button(
        ui,
        "Compare with another save…",
        ActionStyle::Secondary,
        idle,
    )
    .clicked();
    let choose = crate::ui::picker::Dialog::new()
        .of(state.opened.as_ref().map(|opened| &opened.path))
        .set_title("Choose a save to compare with")
        .pick_file_if(ui.ctx(), clicked)
        .filter(|_| idle);
    if let (Some(opened), Some((path, other))) = (&state.opened, &state.compared) {
        ui.label(format!("This save, compared with {}", path.display()));
        let ranges = diff::ranges(opened.document.working(), &other.bytes);
        let bytes: usize = ranges.iter().map(ExactSizeIterator::len).sum();
        ui.label(format!(
            "{bytes} byte(s) differ, in {} place(s).",
            ranges.len()
        ));
        let named = opened.document.standing().values_known;
        match other
            .document
            .as_ref()
            .filter(|_| named)
            .and_then(|other| compare_fields(&opened.document, other))
        {
            Some(changes) if changes.is_empty() => {
                ui.label("No named value differs.");
            }
            Some(changes) => change_table(ui, &changes, "This save", "The other save"),
            None => {
                ui.label(
                    "These are not two saves of one game whose values EmuWiz can read, so only \
                     bytes are compared.",
                );
            }
        }
        let rows = diff::rows(&ranges);
        ui.columns(2, |columns| {
            columns[0].strong("This save");
            super::hex_view::rows(
                &mut columns[0],
                opened.document.working(),
                "save_editor_left",
                &rows,
                None,
            );
            columns[1].strong("The other save");
            super::hex_view::rows(
                &mut columns[1],
                &other.bytes,
                "save_editor_right",
                &rows,
                None,
            );
        });
    }
    if let Some(path) = choose {
        state.compare_with(&ui.ctx().clone(), path);
    }
}

fn change_table(ui: &mut egui::Ui, changes: &[Change], before: &str, after: &str) {
    egui::Grid::new(("save_editor_changes", before))
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            for heading in ["", "Value", before, after] {
                ui.label(egui::RichText::new(heading).small().strong());
            }
            ui.end_row();
            for change in changes {
                ui.label(&change.group);
                ui.label(&change.label);
                ui.label(&change.before);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&change.after).strong());
                    if let Some(gap) = change.gap {
                        gap_label(ui, gap);
                    }
                });
                ui.end_row();
            }
        });
}

/// A working copy is named as one, with the original it came from; a save on
/// a drive EmuWiz cannot watch says so before any change is prepared.
fn where_it_is(ui: &mut egui::Ui, state: &State) {
    if let Some(copy) = &state.working_copy {
        banner(
            ui,
            "Working copy, not the save the game uses",
            &copy.explanation(),
            StatusTone::Info,
        );
    } else if let Some(reason) = &state.unwatchable {
        banner(
            ui,
            "This save can't be changed here",
            reason.sentence(),
            StatusTone::Blocked,
        );
        ui.collapsing("Advanced details", |ui| ui.label(reason.advanced()));
    }
}

/// Replacing (and its Undo) would be refused because of where the save is.
fn replace_blocked(state: &State) -> bool {
    state.working_copy.is_none() && state.unwatchable.is_some()
}

/// The disabled hover for a write: the storage reason only when that is why.
fn blocked_reason(state: &State) -> &'static str {
    if replace_blocked(state)
        && let Some(reason) = &state.unwatchable
    {
        reason.sentence()
    } else {
        "Waiting for the current step to finish."
    }
}

/// Original and proposed values, then the ways to keep them.
fn review(ui: &mut egui::Ui, state: &mut State, idle: bool, export_only: bool) {
    let ctx = ui.ctx().clone();
    let Some(opened) = &state.opened else { return };
    let changes = opened.document.changes();
    if changes.is_empty() {
        ui.label("No changes yet.");
        if state.undo.is_some()
            && action_button(
                ui,
                "Undo last replacement",
                ActionStyle::Undo,
                idle && !replace_blocked(state),
            )
            .on_hover_text("Puts back the save from before EmuWiz last replaced this file.")
            .on_disabled_hover_text(blocked_reason(state))
            .clicked()
        {
            state.undo(&ctx);
        }
        return;
    }
    ui.strong("Proposed changes");
    change_table(ui, &changes, "Original", "Proposed");
    banner(ui, "Save states", SAVE_STATE_WARNING, StatusTone::Warning);
    let path = opened.path.clone();
    let untried = opened.document.untried();
    // A user template is tried on a copy first, like an untried release.
    let user_template = opened.document.user_template().is_some();
    let release = opened.document.identified();
    let release = release
        .filter(|_| opened.document.release_untried())
        .map(|known| known.release.name);
    let refusals = state.prepared.as_ref().map(|prepared| prepared.refusals());
    match refusals {
        Some(refusals) if refusals.is_empty() => {
            banner(
                ui,
                "Replace this save?",
                &format!(
                    "{} will be replaced with the proposed values above. The save as it is now is \
                     backed up first, and Undo puts it back.",
                    path.display()
                ),
                StatusTone::Warning,
            );
            let (mut confirm, mut cancel) = (false, false);
            if untried {
                ui.checkbox(
                    &mut state.accepts_untried,
                    untried_consent(release, &changes),
                );
            }
            let accepted = !untried || state.accepts_untried;
            ui.horizontal(|ui| {
                confirm = action_button(
                    ui,
                    "Replace the save",
                    ActionStyle::Primary,
                    idle && accepted,
                )
                .clicked();
                cancel = action_button(ui, "Cancel", ActionStyle::Quiet, idle).clicked();
            });
            if confirm {
                state.apply(&ctx);
            } else if cancel {
                state.prepared = None;
            }
            return;
        }
        Some(refusals) => {
            banner(
                ui,
                "This save cannot be replaced now",
                &refusals.join("; "),
                StatusTone::Blocked,
            );
        }
        None => {}
    }
    // A copy is the first choice when replacing is not possible or not tried.
    let (copy, replace) = if untried || export_only || user_template {
        (ActionStyle::Primary, ActionStyle::Secondary)
    } else {
        (ActionStyle::Secondary, ActionStyle::Primary)
    };
    let blocked = replace_blocked(state);
    ui.horizontal_wrapped(|ui| {
        if !export_only
            && action_button(ui, "Replace the save…", replace, idle && !blocked)
                .on_disabled_hover_text(blocked_reason(state))
                .clicked()
        {
            state.message = None;
            state.preview(&ctx);
        }
        let pick_clicked = action_button(ui, "Save an edited copy…", copy, idle).clicked();
        if let Some(destination) = crate::ui::picker::Dialog::new()
            .of(&path)
            .set_title("Choose a new file for the edited copy")
            .set_file_name(copy_name(&path, "edited"))
            .save_file_if(ui.ctx(), pick_clicked)
        {
            state.export(&ctx, destination);
        }
        if action_button(ui, "Discard changes", ActionStyle::Quiet, idle).clicked()
            && let Some(opened) = &mut state.opened
        {
            opened.document.discard_changes();
            state.typing.clear();
            state.prepared = None;
            state.message = None;
        }
    });
}

fn gap_label(ui: &mut egui::Ui, gap: Gap) {
    ui.label(egui::RichText::new(gap.label).small().weak())
        .on_hover_text(gap.why);
}

fn untried_consent(release: Option<&str>, changes: &[Change]) -> String {
    let mut untested: Vec<&str> = release.into_iter().collect();
    for change in changes.iter().filter(|change| change.gap.is_some()) {
        if !untested.contains(&change.label.as_str()) {
            untested.push(&change.label);
        }
    }
    let verb = if untested.len() == 1 { "was" } else { "were" };
    format!(
        "{} {verb} not fully tested. Replace my save anyway",
        untested.join(", ")
    )
}

fn copy_name(path: &Path, what: &str) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    match path.extension() {
        Some(extension) => format!("{stem} ({what}).{}", extension.to_string_lossy()),
        None => format!("{stem} ({what})"),
    }
}

#[cfg(test)]
#[path = "save_editor_tests.rs"]
mod tests;

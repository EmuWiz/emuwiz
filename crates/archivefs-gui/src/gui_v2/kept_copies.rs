//! Backup and restore of the private copy a game saves into, on the game's
//! Saves page. Core does all the work (`save_snapshots::kept_copies`): the
//! same snapshots, guarded restore and Undo other saves use.

use super::{App, Route, Section, library::Game};
use super::{library_reconciliation::human_bytes, save_snapshots::format_unix_seconds};
use crate::ui::theme;
use archivefs_core::launch::{
    computer_play::CHANGING_DISKS, game_working_copy::names_in_history, save_disk,
};
use archivefs_core::save_snapshots::{
    SaveSnapshot,
    destination::{self, Settings},
    history::default_closure_observer,
    kept_copies::{self, AddedDisks, Folders, FoundDisk, KeptCopy, OFFER_DISKS_FOUND_BY_NAME},
    tree_restore::{
        TreeRestoreJournal,
        safety::{DirectoryRestorePreview, EmulatorQuiescence, QuiescenceProvider},
    },
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

#[derive(Default)]
pub(super) struct State {
    loaded_for: Option<(i64, u64)>,
    /// The step being done, on a thread of its own: a backup folder that
    /// stopped answering holds up nothing else.
    doing: Option<(u64, Receiver<Outcome>)>,
    copies: Vec<KeptCopy>,
    confirm: Option<Box<Reviewed>>,
    feedback: Option<(bool, String)>,
    /// What a blank disk is to be called.
    disk_name: String,
    settings: Option<Result<Settings, String>>,
    settings_error: Option<String>,
    /// The folder just chosen, while it is looked at.
    choosing: Option<Receiver<Result<destination::Destination, String>>>,
    /// Disks found beside the game that are not in its copy.
    found: Vec<FoundDisk>,
    /// The newest add of such disks, which Undo takes back.
    added: Option<AddedDisks>,
    /// The person is looking at what adding the found disks does.
    reviewing_add: bool,
    /// Disks found by their names alone that the person ticked to add.
    chosen_by_name: std::collections::BTreeSet<PathBuf>,
    /// The game to play once the disk it is started from has been added.
    play_after: Option<(i64, egui::Context)>,
    /// The disk of the offer on the game's page the person ticked as
    /// accepted, though found by its name alone.
    offer_accepted: Option<PathBuf>,
    /// The disk whose offer the person turned down: not shown again until
    /// the game is checked again. Nothing was changed.
    offer_declined: Option<PathBuf>,
}

/// What the person did with the offer on the game's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfferChoice {
    AddAndPlay,
    NotNow,
}

/// A restore the person is shown before it is done.
#[derive(Clone)]
struct Reviewed {
    backup: SaveSnapshot,
    preview: DirectoryRestorePreview,
    /// Disks added to the game since, which are left as they are.
    left: Vec<String>,
}

struct Job {
    game: PathBuf,
    platform: String,
    /// The library's games in the game's folder: what is known of them.
    beside: Vec<archivefs_core::PersistedArchive>,
    step: Step,
}

enum Step {
    Look,
    AddSaveDisk { system: String, name: String },
    BackUp(PathBuf),
    Preview(Box<SaveSnapshot>),
    Restore(Box<Reviewed>),
    Undo(Box<TreeRestoreJournal>),
    AddFound(Vec<PathBuf>),
    UndoAdded(Box<AddedDisks>),
}

struct Outcome {
    copies: Vec<KeptCopy>,
    found: Vec<FoundDisk>,
    added: Option<AddedDisks>,
    confirm: Option<Box<Reviewed>>,
    /// `None` for a look.
    result: Option<Result<String, String>>,
}

fn run(job: Job) -> Outcome {
    let dat = library_dat(&job.beside);
    match Folders::in_use() {
        Ok(folders) => run_with(&folders, job, &default_closure_observer(), &dat),
        Err(error) => Outcome {
            copies: Vec::new(),
            found: Vec::new(),
            added: None,
            confirm: None,
            result: Some(Err(error)),
        },
    }
}

/// The current DAT matches of the library's games in the game's folder, by
/// the shared identity view and its freshness rule. Read-only; anything that
/// cannot be read is no match.
fn library_dat(
    beside: &[archivefs_core::PersistedArchive],
) -> impl Fn(&Path) -> Vec<archivefs_core::game_identity_view::ViewDatMatch> + use<> {
    use archivefs_core::game_identity_view::GameIdentityView;
    let database = archivefs_core::default_database_path()
        .ok()
        .and_then(|path| archivefs_core::Database::open_read_only(&path).ok());
    let catalogues = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path))
        .unwrap_or_default();
    let known: Vec<_> = beside
        .iter()
        .map(|archive| {
            let matches = database
                .as_ref()
                .and_then(|db| GameIdentityView::load_with_lookup(db, archive, &catalogues).ok())
                .map(|view| view.dat_matches)
                .unwrap_or_default();
            (archive.absolute_path.clone(), matches)
        })
        .collect();
    move |path: &Path| {
        known
            .iter()
            .find(|(known, _)| known == path)
            .map(|(_, matches)| matches.clone())
            .unwrap_or_default()
    }
}

fn run_with(
    folders: &Folders,
    job: Job,
    observer: &dyn QuiescenceProvider,
    dat: kept_copies::DatMatches,
) -> Outcome {
    let mut confirm = None;
    let result = match job.step {
        Step::Look => None,
        Step::BackUp(folder) => Some(match kept_copies::back_up(folders, &folder, observer) {
            Ok(made) if made.unchanged => Ok("Nothing has changed since the newest backup, which is whole, so no other was made. It is kept like one you made.".into()),
            Ok(made) => Ok(format!(
                "Backed up {}. The private copy was only read.{}",
                human_bytes(made.snapshot.manifest.source_size_bytes),
                made.instead.map_or_else(String::new, |why| format!(
                    " The backup destination could not be used, so it is in EmuWiz's own folder: {why}."
                ))
            )),
            Err(error) => Err(format!(
                "No backup was made. Nothing was changed. ({error})"
            )),
        }),
        Step::AddSaveDisk { system, name } => Some(
            match kept_copies::add_save_disk(folders, &job.game, &system, &name, observer) {
                Ok(disk) => Ok(format!(
                    "Added {}. The next time you play, it comes after the game's own disks.",
                    disk.file_name().unwrap_or_default().to_string_lossy()
                )),
                Err(error) => Err(format!("No disk was added: {error}")),
            },
        ),
        Step::Preview(backup) => {
            let left = kept_copies::left_as_they_are(&backup);
            let reviewed =
                kept_copies::to_restore(folders, &backup, observer).and_then(|backup| {
                    kept_copies::preview(folders, &backup, observer)
                        .map(|preview| Reviewed {
                            backup,
                            preview,
                            left,
                        })
                        .map_err(|e| e.to_string())
                });
            Some(match reviewed {
                Ok(reviewed) => {
                    confirm = Some(Box::new(reviewed));
                    Ok("Restore preview ready. The game's copy has not been changed.".into())
                }
                Err(error) => Err(format!("This backup cannot be restored: {error}")),
            })
        }
        Step::Restore(confirmed) => {
            let Reviewed {
                backup, preview, ..
            } = *confirmed;
            Some(
                match kept_copies::restore(folders, &backup, &preview, observer) {
                    Ok(_) => Ok("Restored and verified. The progress it replaced is kept; Undo puts it back.".into()),
                    Err(error) => Err(format!("The backup was not restored: {error}")),
                },
            )
        }
        Step::Undo(journal) => Some(match kept_copies::undo(&journal, observer) {
            Ok(_) => Ok("Done: the private copy is as it was before the restore.".into()),
            Err(error) => Err(format!("The restore was not undone: {error}")),
        }),
        Step::AddFound(disks) => Some(
            match kept_copies::add_found_disks(
                folders,
                &job.game,
                &job.platform,
                &disks,
                dat,
                OFFER_DISKS_FOUND_BY_NAME,
                observer,
            ) {
                Ok(added) => Ok(format!(
                    "Added to the private copy: {}. The copy was backed up first, nothing in it changed, and your originals were only read. Undo takes the added disks back while the game has not saved onto them.",
                    added.names().join(", ")
                )),
                Err(error) => Err(format!("No disk was added: {error}")),
            },
        ),
        Step::UndoAdded(added) => Some(
            match kept_copies::undo_added_disks(folders, &added, observer) {
                Ok(names) => Ok(format!(
                    "Taken back out of the private copy: {}. Nothing else changed.",
                    names.join(", ")
                )),
                Err(error) => Err(format!("The added disks were not taken back: {error}")),
            },
        ),
    };
    let earlier = names_in_history(&job.game).unwrap_or_default();
    let found = kept_copies::disks_found(
        folders,
        &job.game,
        &job.platform,
        dat,
        OFFER_DISKS_FOUND_BY_NAME,
    );
    Outcome {
        copies: kept_copies::for_game(folders, &job.game, &earlier, observer),
        found: found.unwrap_or_default(),
        added: kept_copies::added_disks_to_undo(folders, &job.game),
        confirm,
        result,
    }
}

/// A game has ended. Whatever this does, the game and the next one are not
/// held up by it, and a failure only shows on the game's Saves page.
pub(super) fn session_ended(game: Option<PathBuf>) {
    let Some(game) = game.filter(|_| !cfg!(test)) else {
        return;
    };
    let started = std::thread::Builder::new()
        .name("save-backup-after-play".into())
        .spawn(move || {
            if let Ok(folders) = Folders::in_use() {
                let earlier = names_in_history(&game).unwrap_or_default();
                let observer = default_closure_observer();
                let wait = Duration::from_secs(60);
                drop(kept_copies::session_ended(
                    &folders, &game, &earlier, &observer, wait,
                ));
            }
        });
    drop(started);
}

/// Takes what a finished step brought, whatever page is shown.
pub(super) fn poll(app: &mut App) {
    let Some((id, receiver)) = &app.saves_states.kept.doing else {
        return;
    };
    let id = *id;
    let outcome = match receiver.try_recv() {
        Ok(outcome) => outcome,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Outcome {
            copies: Vec::new(),
            found: Vec::new(),
            added: None,
            confirm: None,
            result: Some(Err("The step did not finish.".into())),
        },
    };
    let state = &mut app.saves_states.kept;
    state.doing = None;
    state.copies = outcome.copies;
    state.found = outcome.found;
    state.added = outcome.added;
    state.reviewing_add = false;
    state.chosen_by_name.clear();
    state.confirm = outcome.confirm;
    // Added from the game's page to be played: played now, the same way as
    // its Play. Not if it was not added.
    let play = state
        .play_after
        .take()
        .filter(|_| matches!(outcome.result, Some(Ok(_))));
    if let Some((game, context)) = play
        && let Some(route) = app.native_workflows.as_mut().and_then(|workflows| {
            workflows.readiness_action_route(
                &context,
                super::launch_readiness_summary::ReadinessAction::Play,
                game,
            )
        })
        // Big Picture stays on its Launch step, which shows the same page.
        && app.big_picture.is_none()
    {
        app.go(route);
    }
    let state = &mut app.saves_states.kept;
    let (message, ok) = match outcome.result {
        None => (
            "Private copies checked. No files were changed.".to_string(),
            true,
        ),
        Some(result) => {
            let ok = result.is_ok();
            let message = result.unwrap_or_else(|error| error);
            state.feedback = Some((ok, message.clone()));
            (message, ok)
        }
    };
    app.settle_save_step(id, message, ok);
}

fn start(app: &mut App, context: &egui::Context, label: &'static str, game: &Game, step: Step) {
    if app.saves_states.kept.doing.is_some() || cfg!(test) {
        return;
    }
    let folder = game.archive.absolute_path.parent();
    let beside = app
        .library
        .games
        .iter()
        .filter(|other| other.archive.absolute_path.parent() == folder)
        .map(|other| other.archive.clone())
        .collect();
    let id = app
        .activity
        .queue(label, Route::Section(Section::Saves), false);
    app.activity.start(id);
    let (sender, receiver) = channel();
    let job = Job {
        game: game.archive.absolute_path.clone(),
        platform: game.platform.clone(),
        beside,
        step,
    };
    let context = context.clone();
    let started = std::thread::Builder::new()
        .name("kept-copies".into())
        .spawn(move || {
            drop(sender.send(run(job)));
            context.request_repaint();
        });
    // A thread that could not start leaves the receiver disconnected.
    drop(started);
    app.saves_states.kept.confirm = None;
    app.saves_states.kept.doing = Some((id, receiver));
}

/// Asks for what is known of the game's private copies, once for each game
/// shown. Whether it is known.
fn load(app: &mut App, context: &egui::Context, game: &Game) -> bool {
    let key = (game.archive.id, app.saves_states.generation);
    if app.saves_states.kept.loaded_for != Some(key) && app.saves_states.kept.doing.is_none() {
        let state = &mut app.saves_states.kept;
        state.loaded_for = Some(key);
        state.copies.clear();
        state.confirm = None;
        state.feedback = None;
        state.disk_name = "Saves".into();
        state.found.clear();
        state.added = None;
        state.reviewing_add = false;
        state.chosen_by_name.clear();
        state.play_after = None;
        state.offer_accepted = None;
        state.offer_declined = None;
        start(app, context, "Checking private copies", game, Step::Look);
    }
    // Otherwise still finishing a step of the game shown before.
    app.saves_states.kept.loaded_for == Some(key)
}

/// On a game's page: the disk the game is started from is not in its
/// private copy (put beside it since the copy was made, or a better copy of
/// one). It is added by the same step as on the Saves page, with its
/// preview, a backup first and Undo, and then the game is played.
pub(super) fn launch_offer(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    let context = ui.ctx().clone();
    if !load(app, &context, game) {
        return;
    }
    let state = &app.saves_states.kept;
    let path = &game.archive.absolute_path;
    let Some(found) = state
        .found
        .iter()
        .find(|found| found.disk == *path)
        .cloned()
    else {
        return;
    };
    if state.offer_declined.as_ref() == Some(path) {
        return;
    }
    let busy = state.doing.is_some();
    let mut accepted = state.offer_accepted.as_ref() == Some(path);
    let choice = launch_offer_shown(ui, &found, &game.title, busy, &mut accepted);
    let state = &mut app.saves_states.kept;
    state.offer_accepted = accepted.then(|| path.clone());
    if choice == Some(OfferChoice::NotNow) {
        state.offer_declined = Some(path.clone());
        state.offer_accepted = None;
    }
    if choice == Some(OfferChoice::AddAndPlay) {
        app.saves_states.kept.feedback = None;
        app.saves_states.kept.play_after = Some((game.archive.id, context.clone()));
        start(
            app,
            &context,
            "Adding a disk to a private copy, then playing",
            game,
            Step::AddFound(vec![found.disk]),
        );
    }
}

/// Said and asked on the game's page, by mouse or controller alike (each
/// control takes focus, Select presses it; Big Picture's Launch step shows
/// this page). A disk found by its name alone is added only once the person
/// has ticked that they accept it (`accepted`). "Not now" changes nothing.
fn launch_offer_shown(
    ui: &mut egui::Ui,
    found: &FoundDisk,
    title: &str,
    busy: bool,
    accepted: &mut bool,
) -> Option<OfferChoice> {
    let mut choice = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong(NOT_IN_COPY_HEADING);
        ui.label(found_text(found, title));
        let by_name = found.found_by == kept_copies::FoundBy::Name;
        if by_name {
            ui.colored_label(
                theme::warning(ui),
                "Found by its name alone: an unverified suggestion. No DAT says this disk is this game's.",
            );
        }
        ui.label(format!(
            "Adding copies it into the private copy of {title}. A backup of the copy is made first, nothing already in it changes, no disk there is overwritten, and your original is only read. Undo is on the game's Saves page."
        ));
        if by_name {
            ui.add_enabled(!busy, egui::Checkbox::new(accepted, ACCEPT_UNVERIFIED));
        }
        ui.horizontal(|ui| {
            let ready = found.offered && !busy && (!by_name || *accepted);
            if ui
                .add_enabled(ready, egui::Button::new(ADD_AND_PLAY))
                .clicked()
            {
                choice = Some(OfferChoice::AddAndPlay);
            }
            if ui.add_enabled(!busy, egui::Button::new(NOT_NOW)).clicked() {
                choice = Some(OfferChoice::NotNow);
            }
        });
    });
    ui.add_space(theme::SPACE_SM);
    choice
}

/// Opens the page with the game's Reset and its earlier saved disks.
pub(super) const START_AGAIN: &str = "Start again from the original, or use an earlier disc…";
pub(super) const ADD_AND_PLAY: &str = "Add to private copy and play";
pub(super) const NOT_NOW: &str = "Not now";
pub(super) const ACCEPT_UNVERIFIED: &str = "Add this unverified disk to the game";

/// Heading of the offer on a game's page.
pub(super) const NOT_IN_COPY_HEADING: &str = "This disk is not in the game's private copy yet";

pub(super) fn show(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    let path = game.archive.absolute_path.clone();
    let context = ui.ctx().clone();
    if !load(app, &context, game) {
        return;
    }
    let state = &app.saves_states.kept;
    let takes_disk = save_disk::format_for(&game.platform, &path).is_some();
    if state.copies.is_empty() && state.feedback.is_none() && !takes_disk {
        return;
    }
    let busy = state.doing.is_some();
    let mut disk_name = state.disk_name.clone();
    let mut chosen_by_name = state.chosen_by_name.clone();
    let mut step = None;
    let mut cancel = false;
    let mut start_again = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Private copy with this game's saves");
        ui.label("This game saves into a private copy EmuWiz keeps, not into your original. A backup holds the whole copy.");
        if let Some((ok, message)) = &state.feedback {
            let color = if *ok { theme::success(ui) } else { theme::warning(ui) };
            ui.colored_label(color, message);
        }
        for copy in &state.copies {
            ui.push_id(&copy.folder, |ui| {
                ui.separator();
                if let Some(next) = one_copy(ui, copy, busy) {
                    step = Some(next);
                }
            });
        }
        // A ready BBC Micro game starts from its card, so nothing else leads
        // to the page where its saved disc is reset or an earlier one used.
        if game.platform == archivefs_core::launch::beebjit::PLATFORM_ID && !state.copies.is_empty()
        {
            start_again = ui.button(START_AGAIN).clicked();
        }
        if takes_disk {
            ui.separator();
            let blocked = busy
                || state
                    .copies
                    .iter()
                    .any(|c| c.unfinished() || (c.bytes.is_some() && c.in_use != EmulatorQuiescence::Closed));
            ui.label("If this game wants a disk of its own to save onto, add a blank one. It is kept, swapped and backed up with the game's private disks; your originals are not touched.");
            ui.horizontal_wrapped(|ui| {
                ui.label("Disk name");
                ui.add(egui::TextEdit::singleline(&mut disk_name).char_limit(16).desired_width(140.0));
                if ui
                    .add_enabled(!blocked, egui::Button::new("Add blank save disk"))
                    .clicked()
                {
                    step = Some((
                        "Adding a blank save disk",
                        Step::AddSaveDisk {
                            system: game.platform.clone(),
                            name: disk_name.clone(),
                        },
                    ));
                }
            });
        }
        if let Some(next) = found_disks(ui, state, &mut chosen_by_name, &game.title, busy) {
            step = Some(next);
        }
        if let Some(confirmed) = &state.confirm {
            match review(ui, confirmed, busy) {
                Answer::Restore => step = Some(("Restoring a private copy", Step::Restore(confirmed.clone()))),
                Answer::Cancel => cancel = true,
                Answer::None => {}
            }
        }
    });
    ui.add_space(theme::SPACE_SM);
    app.saves_states.kept.disk_name = disk_name;
    app.saves_states.kept.chosen_by_name = chosen_by_name;
    if start_again {
        app.go(Route::Task {
            section: Section::Launch,
            game: game.archive.id,
        });
    }
    if cancel {
        app.saves_states.kept.confirm = None;
    } else if let Some((label, step)) = step {
        app.saves_states.kept.feedback = None;
        match step {
            // Asking for the preview, or cancelling it, changes nothing.
            Step::Look => app.saves_states.kept.reviewing_add = true,
            Step::AddFound(disks) if disks.is_empty() => {
                app.saves_states.kept.reviewing_add = false;
            }
            step => start(app, &context, label, game, step),
        }
    }
}

/// A found disk, and what it would be: its file, its size, the game it
/// would join, and why, verified or only a suggestion.
fn found_text(found: &FoundDisk, title: &str) -> String {
    let why = match found.found_by {
        kept_copies::FoundBy::Name => format!("{}: unverified suggestion", found.found_by.said()),
        _ => found.found_by.said(),
    };
    format!(
        "{} · {}, joins {title} as one of its disks · {why}",
        found.name,
        human_bytes(found.bytes)
    )
}

/// What is said of disks found beside the game that its copy does not have.
pub(super) const FOUND_HEADING: &str = "Disks found beside this game, not in its private copy";

/// The disks found beside the game, what adding them does, and Undo. A step
/// `Look` asks for the preview, which is shown here and changes nothing. A
/// disk found by its name alone is an unverified suggestion: added only when
/// ticked here, one by one.
fn found_disks(
    ui: &mut egui::Ui,
    state: &State,
    chosen_by_name: &mut std::collections::BTreeSet<PathBuf>,
    title: &str,
    busy: bool,
) -> Option<(&'static str, Step)> {
    let mut step = None;
    let blocked = busy
        || state.copies.iter().any(|c| {
            c.unfinished() || (c.bytes.is_some() && c.in_use != EmulatorQuiescence::Closed)
        });
    chosen_by_name.retain(|disk| state.found.iter().any(|f| f.disk == *disk && f.offered));
    if !state.found.is_empty() {
        ui.separator();
        ui.strong(FOUND_HEADING);
        ui.label(
            "Playing the game does not add them: its private copy is never rebuilt by itself.",
        );
        for found in &state.found {
            let about = found_text(found, title);
            if found.offered && found.found_by == kept_copies::FoundBy::Name {
                let mut ticked = chosen_by_name.contains(&found.disk);
                if ui
                    .add_enabled(
                        !state.reviewing_add,
                        egui::Checkbox::new(&mut ticked, about),
                    )
                    .changed()
                {
                    if ticked {
                        chosen_by_name.insert(found.disk.clone());
                    } else {
                        chosen_by_name.remove(&found.disk);
                    }
                }
            } else {
                ui.label(about);
            }
        }
        if state
            .found
            .iter()
            .any(|f| f.found_by == kept_copies::FoundBy::Name)
        {
            ui.colored_label(
                theme::warning(ui),
                "A disk found by its name alone is only a suggestion: no DAT says it is this game's. It is added only if you tick it.",
            );
        }
        let to_add: Vec<&FoundDisk> = state
            .found
            .iter()
            .filter(|f| {
                f.offered
                    && (f.found_by != kept_copies::FoundBy::Name
                        || chosen_by_name.contains(&f.disk))
            })
            .collect();
        if !to_add.is_empty() && !state.reviewing_add {
            if ui
                .add_enabled(!blocked, egui::Button::new("Add to private copy…"))
                .clicked()
            {
                step = Some(("Previewing found disks", Step::Look));
            }
        } else if !to_add.is_empty() {
            ui.label(format!("Copied into the private copy of {title}:"));
            for found in &to_add {
                ui.label(format!("• {}", found_text(found, title)));
            }
            ui.label("A backup of the copy is made first. Nothing already in the copy changes, no disk there is overwritten, and your originals are only read. Undo takes the added disks back while the game has not saved onto them.");
            let disks: Vec<PathBuf> = to_add.iter().map(|f| f.disk.clone()).collect();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!blocked, egui::Button::new("Confirm add"))
                    .clicked()
                {
                    step = Some(("Adding found disks", Step::AddFound(disks.clone())));
                }
                if ui.button("Cancel").clicked() {
                    step = Some(("", Step::AddFound(Vec::new())));
                }
            });
        }
    }
    if let Some(added) = &state.added {
        ui.separator();
        let unfinished = added.status == kept_copies::AddedStatus::Started;
        ui.label(if unfinished {
            format!(
                "Adding {} to the private copy did not finish. Undo settles it.",
                added.names().join(", ")
            )
        } else {
            format!("Added to the private copy: {}.", added.names().join(", "))
        });
        if ui
            .add_enabled(!blocked, egui::Button::new("Undo adding disks"))
            .on_hover_text("Refused if the game has saved onto an added disk since.")
            .clicked()
        {
            step = Some((
                "Taking added disks back",
                Step::UndoAdded(Box::new(added.clone())),
            ));
        }
    }
    step
}

fn one_copy(ui: &mut egui::Ui, copy: &KeptCopy, busy: bool) -> Option<(&'static str, Step)> {
    let mut step = None;
    if copy.disks.len() > 1 {
        ui.label(format!(
            "{} disks, backed up and put back together: {}.",
            copy.disks.len(),
            copy.disks.join(", ")
        ));
        ui.colored_label(theme::warning(ui), CHANGING_DISKS);
    }
    match copy.bytes {
        Some(bytes) => ui.label(format!(
            "Private copy: {}. A backup takes that much space.",
            human_bytes(bytes)
        )),
        None => ui.colored_label(
            theme::warning(ui),
            "The private copy is missing. A backup below can put it back.",
        ),
    };
    ui.label(match copy.backups.len() {
        0 => "No backups yet.".to_string(),
        count => format!(
            "Backups: {count}, {} in all.",
            human_bytes(copy.backup_bytes())
        ),
    });
    if let Some(last) = &copy.last.last_success {
        ui.label(format!(
            "Last backup: {}, {}, {}, in {}.",
            format_unix_seconds(last.unix_seconds),
            human_bytes(last.bytes),
            if last.automatic {
                "automatic"
            } else {
                "by you"
            },
            last.place.display()
        ));
    }
    if copy.bytes.is_some() {
        ui.label(if copy.unsaved {
            "Progress has changed since the last backup."
        } else {
            "Everything is backed up."
        });
    }
    if let Some(problem) = &copy.last.problem {
        ui.colored_label(theme::warning(ui), problem);
    }
    // Which emulator is in the way and why, as the check itself found it.
    let blocked =
        match copy.in_use {
            EmulatorQuiescence::Closed => None,
            _ => Some(copy.in_use_why.as_deref().unwrap_or(
                "EmuWiz cannot tell whether the emulator is closed, so nothing is copied.",
            )),
        };
    if let Some(reason) = blocked {
        ui.colored_label(theme::warning(ui), reason);
    }
    let unfinished = copy.unfinished();
    if unfinished {
        ui.colored_label(
            theme::warning(ui),
            "A restore of this copy did not finish. Settle it before playing.",
        );
    }
    let allowed = !busy && blocked.is_none();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                allowed && !unfinished && copy.bytes.is_some(),
                egui::Button::new("Back up now"),
            )
            .clicked()
        {
            step = Some((
                "Backing up a private copy",
                Step::BackUp(copy.folder.clone()),
            ));
        }
        if let Some(journal) = &copy.journal {
            let label = if unfinished {
                "Settle the unfinished restore"
            } else {
                "Undo last restore"
            };
            if ui
                .add_enabled(allowed, egui::Button::new(label))
                .on_hover_text("Refused if the copy has been played since.")
                .clicked()
            {
                step = Some((
                    "Undoing a private copy restore",
                    Step::Undo(Box::new(journal.clone())),
                ));
            }
        }
    });
    for backup in &copy.backups {
        ui.horizontal_wrapped(|ui| {
            let manifest = &backup.snapshot.manifest;
            ui.label(format!(
                "{} · {} · {} · {}",
                format_unix_seconds(manifest.snapshot_unix_seconds),
                human_bytes(manifest.source_size_bytes),
                if destination::is_automatic(&backup.snapshot) {
                    "automatic"
                } else {
                    "by you"
                },
                if backup.compatible() {
                    super::save_snapshots::freshness_label(backup.freshness)
                } else {
                    "Damaged: will not be used."
                }
            ));
            if ui
                .add_enabled(
                    allowed && !unfinished && backup.compatible(),
                    egui::Button::new("Preview restore…"),
                )
                .clicked()
            {
                step = Some((
                    "Previewing a private copy restore",
                    Step::Preview(Box::new(backup.snapshot.clone())),
                ));
            }
        });
    }
    step
}

/// Game folders are only ever read, and a backup inside EmuWiz's own private
/// copies would be lost with them.
fn folders_not_to_use() -> Result<Vec<PathBuf>, String> {
    let config = archivefs_core::Config::load_default().map_err(|e| e.to_string())?;
    let mut never = config.source_folders;
    never.push(archivefs_core::launch::game_working_copy::root()?);
    Ok(never)
}

const BACKUPS_STAY_HERE: &str = "Backups are made and verified in EmuWiz's own data folder, on the same disk as the saves. Copying them to another folder is turned off for now: a network folder that stopped answering could hold up other backups.";

/// Where backups go, whether they happen by themselves and how many are kept.
pub(super) fn settings(app: &mut App, ui: &mut egui::Ui) {
    let state = &mut app.saves_states.kept;
    ui.collapsing("Backup settings", |ui| {
        let loaded = state.settings.get_or_insert_with(|| {
            if cfg!(test) {
                return Ok(Settings::default());
            }
            destination::load(&destination::settings_path()?)
        });
        let settings = match loaded {
            Ok(settings) => settings,
            Err(error) => {
                ui.colored_label(theme::warning(ui), error.as_str());
                return;
            }
        };
        let before = settings.clone();
        let mut error = None;
        if destination::IN_USE {
        ui.label(match &settings.destination {
            Some(chosen) => format!("Backups go to: {}", chosen.folder.display()),
            None => "Backups go to EmuWiz's own data folder, on the same disk as the saves. Choose a folder on another disk or a mounted network folder to be safe if that disk fails.".to_string(),
        });
        ui.horizontal_wrapped(|ui| {
            if let Some(receiver) = &state.choosing {
                match receiver.try_recv() {
                    Err(TryRecvError::Empty) => {
                        ui.spinner();
                        ui.label("Looking at the folder…");
                        ui.ctx().request_repaint_after(Duration::from_millis(250));
                        if ui.button("Stop waiting").clicked() {
                            state.choosing = None;
                        }
                    }
                    answer => {
                        state.choosing = None;
                        match answer.unwrap_or_else(|_| Err("The step did not finish.".into())) {
                            Ok(chosen) => settings.destination = Some(chosen),
                            Err(why) => error = Some(why),
                        }
                    }
                }
            } else if let clicked = ui.button("Choose folder…").clicked()
                && let Some(folder) = crate::ui::picker::Dialog::new()
                    .set_title("Folder for save backups")
                    .pick_folder_if(ui.ctx(), clicked)
            {
                // A network folder may not answer.
                let (sender, receiver) = channel();
                let context = ui.ctx().clone();
                let started = std::thread::Builder::new()
                    .name("save-backup-folder".into())
                    .spawn(move || {
                        let chosen = folders_not_to_use()
                            .and_then(|never| destination::choose(&folder, &never));
                        drop(sender.send(chosen));
                        context.request_repaint();
                    });
                drop(started);
                state.choosing = Some(receiver);
            }
            if settings.destination.is_some() && ui.button("Use EmuWiz's own folder").clicked() {
                settings.destination = None;
            }
        });
        ui.weak("Earlier backups stay where they are. When the folder is not connected, backups are kept in EmuWiz's own folder and the game's page says so.");
        } else {
            ui.label(BACKUPS_STAY_HERE);
            if let Some(chosen) = &settings.destination {
                ui.weak(format!(
                    "The folder you chose, {}, is remembered and not used for now. Nothing in it is changed.",
                    chosen.folder.display()
                ));
            }
        }
        ui.checkbox(
            &mut settings.automatic,
            "Back up by itself when a game ends with changed progress",
        );
        ui.horizontal(|ui| {
            ui.label("Automatic backups kept of each copy:");
            ui.add(egui::DragValue::new(&mut settings.keep).range(1..=100));
        });
        ui.horizontal(|ui| {
            ui.label("Snes9x backups kept of each game before a save choice:");
            if let Some(keep) = settings.save_choice_keep.as_mut() {
                ui.add(egui::DragValue::new(keep).range(1..=100));
            }
            let mut all = settings.save_choice_keep.is_none();
            if ui.checkbox(&mut all, "Keep all").changed() {
                settings.save_choice_keep =
                    (!all).then_some(destination::DEFAULT_SAVE_CHOICE_KEEP);
            }
        });
        ui.weak("Older automatic ones are removed. Backups you make yourself, and those a restore you can still undo needs, are never removed. Each backup is the whole copy; none is made when nothing has changed.");
        if *settings != before {
            let stored = if cfg!(test) {
                Ok(())
            } else {
                destination::settings_path().and_then(|path| destination::store(&path, settings))
            };
            match stored {
                // The page shows what the new choice finds.
                Ok(()) => state.loaded_for = None,
                Err(why) => {
                    *settings = before;
                    error = Some(why);
                }
            }
            state.settings_error = None;
        }
        if error.is_some() {
            state.settings_error = error;
        }
        if let Some(error) = &state.settings_error {
            ui.colored_label(theme::warning(ui), error);
        }
    });
}

enum Answer {
    None,
    Restore,
    Cancel,
}

fn review(ui: &mut egui::Ui, reviewed: &Reviewed, busy: bool) -> Answer {
    let preview = &reviewed.preview;
    let mut answer = Answer::None;
    ui.separator();
    ui.strong("Review this restore");
    ui.label(format!(
        "Backup of {}: {}.",
        format_unix_seconds(preview.snapshot_unix_seconds),
        human_bytes(preview.restored_bytes)
    ));
    ui.colored_label(
        theme::warning(ui),
        "Progress made since this backup is replaced. It is backed up first, and Undo puts it back while the game has not been played again.",
    );
    if !reviewed.left.is_empty() {
        ui.label(format!(
            "Added to the game since, left as they are now: {}. If the game saves across disks, its progress may not match them.",
            reviewed.left.join(", ")
        ));
    }
    ui.label(format!(
        "Kept for Undo: {}. Free space needed: {}.",
        human_bytes(preview.preserved_bytes),
        human_bytes(preview.required_space_bytes)
    ));
    for (what, files) in [
        ("Replaced", &preview.files_to_replace),
        ("Added", &preview.files_to_create),
        ("Removed", &preview.files_to_remove),
    ] {
        // EmuWiz's own notes are not progress.
        let own = |f: &&std::path::PathBuf| !f.to_string_lossy().starts_with("emuwiz-");
        for file in files.iter().filter(own) {
            ui.weak(format!("{what}: {}", file.display()));
        }
    }
    for refusal in &preview.refusals {
        ui.colored_label(theme::warning(ui), format!("Blocked: {refusal:?}."));
    }
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                !busy && preview.ready(),
                egui::Button::new("Confirm restore"),
            )
            .clicked()
        {
            answer = Answer::Restore;
        }
        if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
            answer = Answer::Cancel;
        }
    });
    answer
}

#[cfg(test)]
#[path = "kept_copies_tests.rs"]
mod tests;

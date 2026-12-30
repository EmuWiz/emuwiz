//! Blue: rename one game from its Game Details page.
//!
//! Owns only this card's state and rendering. The rename itself is the core
//! one-game rename (`dat::rom_organisation::game_rename`), which reuses the
//! organiser's identity checks, collision refusal, journal, library rebinding
//! and History Undo. Nothing is changed until the person confirms a preview.

use archivefs_core::dat::reaudit::{GameRecheck, ReauditCatalogues, recheck_game};
use archivefs_core::dat::rom_organisation::game_rename::{
    ApprovalSurface, GameRenamePreview, RetroArchSaveLocations, UncertainSaveChoice,
    apply_game_rename, approve_preview, preview_game_rename_asking, refuse_if_unfinished_rename,
};
use eframe::egui::{self, RichText};

use super::{App, library::Game};
use crate::ui::theme;

#[derive(Default)]
pub(super) struct State {
    /// The game whose rename card is open.
    open_for: Option<i64>,
    /// Set when the card opens: the next frame scrolls it into view.
    scroll_pending: bool,
    typed: String,
    /// Also rename the game's own folder (only when it holds just this game).
    with_folder: bool,
    preview: Option<Result<GameRenamePreview, String>>,
    /// The person ticked that a save EmuWiz cannot match is this game's.
    uncertain_ticked: bool,
    outcome: Option<Result<String, String>>,
    generation: u64,
    /// Test seam: library database and History folder (default: the user's).
    paths: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// Test seam: where RetroArch saves are looked for (default: discovered
    /// from the installed RetroArch configuration).
    saves: Option<RetroArchSaveLocations>,
    /// The one-game catalogue re-check started after a rename or its Undo.
    recheck: Option<Recheck>,
    /// Its result, shown under the rename outcome.
    recheck_line: Option<String>,
    /// Re-checks asked for while one was running; started in turn.
    queued: std::collections::VecDeque<RecheckTarget>,
    /// A finished re-check saved a result: reload once no load is running.
    pub(super) reload_pending: bool,
    /// The optional RomM title update (or its restore after Undo) running.
    pub(super) romm: Option<super::romm_title::RommTitleJob>,
    /// Its result, shown under the rename outcome.
    pub(super) romm_line: Option<String>,
    /// RomM requests asked for while one was running.
    pub(super) romm_queued: std::collections::VecDeque<super::romm_title::RommTitleAction>,
    /// The rename just applied, for the RomM title update.
    renamed: Option<super::romm_title::RommTitleAction>,
    /// The file's current name when the card opened: the verified name
    /// replaces it only while the person has not typed anything else.
    opened_with: String,
    /// The verified catalogue name being looked up for the open game.
    suggestion: Option<std::sync::mpsc::Receiver<Option<Suggested>>>,
    /// The catalogue the pre-filled name came from, shown under the field.
    pub(super) suggested_from: Option<String>,
    /// Why no verified name was filled in, when that is worth saying (a title
    /// the person chose has no catalogue file name to rename by yet).
    pub(super) not_suggested_because: Option<String>,
    /// Test seam: the configured catalogues (default: the person's). With
    /// the database test seam set and this unset, nothing is looked up.
    catalogues: Option<
        std::collections::HashMap<
            String,
            archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
        >,
    >,
}

/// The verified name proposed for a game and the catalogue it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Suggestion {
    pub stem: String,
    pub catalogue: String,
}

/// What the lookup found: a name, or the reason there is none worth saying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Suggested {
    Name(Suggestion),
    Because(String),
}

/// The name (without extension; the file's own extension always stays) that
/// the verified catalogue gives this file, or `None` when there is no
/// trustworthy verified name.
///
/// This is bulk Rename's own rule ([`crate::rom_organisation_page::choose_name`])
/// with RomM titles left out, so single-game and bulk Rename always agree:
/// today a loose file whose catalogue file name has the same extension. An
/// archive matched through a file inside it keeps its name here exactly as
/// it does in bulk Rename; the owner's archive policy (2026-11-26) changes
/// that shared rule for both at once (Stage B).
pub(super) fn suggested_stem(
    dat: archivefs_core::VerifiedDatName,
    source: &std::path::Path,
) -> Option<Suggestion> {
    use crate::rom_organisation_page::{NameSource, choose_name};
    // One 7z or RAR is offered the name a ZIP of the same match would get;
    // the rename itself then asks whether this file may have it.
    let whole = archivefs_core::dat::single_archive_rename::may_ask(source);
    let asked = whole.then(|| source.with_extension("zip"));
    let choice = choose_name(dat, None, asked.as_deref().unwrap_or(source));
    let NameSource::VerifiedDat { catalogue } = choice.source else {
        return None;
    };
    let name = choice.name?;
    // A catalogue name naming a folder is never a file name here.
    if name.contains(['/', '\\']) {
        return None;
    }
    let stem = std::path::Path::new(&name).file_stem()?.to_string_lossy();
    let stem = stem.trim();
    let safe = !stem.is_empty() && !stem.starts_with('.') && !stem.chars().any(char::is_control);
    safe.then(|| Suggestion {
        stem: stem.to_owned(),
        catalogue,
    })
}

/// Looks up the verified catalogue name on the worker: read-only, no
/// matching or hashing of the game.
fn suggest_now(
    database: &std::path::Path,
    archive_id: i64,
    source: &std::path::Path,
    catalogues: Option<
        std::collections::HashMap<
            String,
            archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
        >,
    >,
) -> Option<Suggested> {
    let catalogues = match catalogues {
        Some(catalogues) => catalogues,
        None => ReauditCatalogues::load_default().ok()?.configured(),
    };
    let dat = archivefs_core::Database::open_read_only(database)
        .ok()?
        .verified_dat_name_for_archive(archive_id, &catalogues)
        .ok()?;
    // For a file that is never renamed "choose again" would be a promise
    // nothing can keep: the ordinary rule speaks for it.
    let never_renamed = archivefs_core::dat::rename_policy::name_policy_by_name(source)
        == archivefs_core::dat::rename_policy::NamePolicy::KeepsItsName
        && !archivefs_core::dat::single_archive_rename::may_ask(source);
    if let archivefs_core::VerifiedDatName::NotUsable(why) = &dat
        && why.starts_with("you chose this title yourself")
        && !never_renamed
    {
        return Some(Suggested::Because(why.clone()));
    }
    suggested_stem(dat, source).map(Suggested::Name)
}

/// A running re-check: its Activity job and the worker's answer.
struct Recheck {
    job: u64,
    /// The game when known up front (a rename); an Undo finds it by path.
    archive_id: Option<i64>,
    receiver: std::sync::mpsc::Receiver<Result<GameRecheck, String>>,
}

/// Which game to re-check.
pub(super) enum RecheckTarget {
    Id(i64),
    /// The library game at this path (after an Undo put the old name back).
    Path(std::path::PathBuf),
}

/// Re-checks `archive_id`'s saved catalogue results against the configured
/// catalogues, on the worker. Read again from the person's settings.
fn recheck_now(database: &std::path::Path, game: RecheckTarget) -> Result<GameRecheck, String> {
    let archive_id = match game {
        RecheckTarget::Id(id) => id,
        RecheckTarget::Path(path) => archivefs_core::Database::open_read_only(database)
            .and_then(|db| db.find_archive_id_by_absolute_path(&path))
            .map_err(|error| error.to_string())?
            .ok_or("the game is not in the library at its restored name")?,
    };
    let catalogues = ReauditCatalogues::load_default()?;
    let trusted = archivefs_core::Config::load_default()
        .ok()
        .as_ref()
        .map(archivefs_core::safe_read::TrustedRoots::from_config)
        .unwrap_or_else(archivefs_core::safe_read::TrustedRoots::none);
    let configured = catalogues.configured();
    recheck_game(
        database,
        archive_id,
        &configured,
        &|source| catalogues.resolve_in(&configured, source),
        &trusted,
        &std::sync::atomic::AtomicBool::new(false),
    )
}

impl State {
    pub(super) fn is_open_for(&self, id: i64) -> bool {
        self.open_for == Some(id)
    }

    pub(super) fn open(&mut self, game: &Game) {
        self.open_for = Some(game.archive.id);
        self.scroll_pending = true;
        self.typed = game
            .archive
            .absolute_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.opened_with = self.typed.clone();
        self.suggested_from = None;
        self.not_suggested_because = None;
        self.preview = None;
        self.outcome = None;
        self.recheck_line = None;
        self.romm_line = None;
        self.suggestion = None;
        // Tests that set the library seam but no catalogues never read the
        // person's catalogue settings.
        if self.paths.is_some() && self.catalogues.is_none() {
            return;
        }
        let Ok(database) = self.database_path() else {
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let (id, source, catalogues) = (
            game.archive.id,
            game.archive.absolute_path.clone(),
            self.catalogues.clone(),
        );
        std::thread::spawn(move || {
            let _ = sender.send(suggest_now(&database, id, &source, catalogues));
        });
        self.suggestion = Some(receiver);
    }

    /// Takes the verified name once it has been looked up. It fills the
    /// field only when the person has not changed the name yet.
    pub(super) fn poll_suggestion(&mut self) {
        let Some(receiver) = &self.suggestion else {
            return;
        };
        let found = match receiver.try_recv() {
            Ok(found) => found,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        self.suggestion = None;
        match found {
            Some(Suggested::Name(found))
                if self.typed == self.opened_with && self.preview.is_none() =>
            {
                self.typed = found.stem;
                self.suggested_from = Some(found.catalogue);
            }
            Some(Suggested::Because(why)) => self.not_suggested_because = Some(why),
            _ => {}
        }
    }

    fn close(&mut self) {
        *self = Self {
            generation: self.generation,
            paths: self.paths.take(),
            saves: self.saves.take(),
            catalogues: self.catalogues.take(),
            recheck: self.recheck.take(),
            queued: std::mem::take(&mut self.queued),
            romm: self.romm.take(),
            romm_queued: std::mem::take(&mut self.romm_queued),
            ..Self::default()
        };
    }

    fn database_path(&self) -> Result<std::path::PathBuf, String> {
        match &self.paths {
            Some((database, _)) => Ok(database.clone()),
            None => archivefs_core::default_database_path()
                .map_err(|error| format!("Could not find the library: {error}")),
        }
    }

    fn journal_dir(&self) -> Result<std::path::PathBuf, String> {
        match &self.paths {
            Some((_, journal)) => Ok(journal.clone()),
            None => archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                .map_err(|error| {
                    format!("History is unavailable, so nothing was changed: {error}")
                }),
        }
    }

    /// Builds the read-only preview against the live library.
    pub(super) fn preview_now(&mut self, source: &std::path::Path) {
        self.generation += 1;
        self.outcome = None;
        self.recheck_line = None;
        self.uncertain_ticked = false;
        let result = self
            .database_path()
            .and_then(|path| {
                archivefs_core::Database::open_read_only(path)
                    .map_err(|error| format!("Could not open the library: {error}"))
            })
            .map_err(|error| format!("Could not open the library: {error}"))
            .and_then(|database| {
                let saves = self
                    .saves
                    .clone()
                    .unwrap_or_else(RetroArchSaveLocations::discover);
                // A save whose owner cannot be told is shown with a choice
                // (keep it, skip the game, or rename it after a tick)
                // instead of refusing the rename outright.
                preview_game_rename_asking(
                    &database,
                    source,
                    &self.typed,
                    self.generation,
                    &saves,
                    self.with_folder,
                )
            })
            .and_then(|preview| {
                // An unfinished earlier rename of this game shows now, with
                // the History entry to Undo, not only at confirm.
                refuse_if_unfinished_rename(&preview, &self.journal_dir()?)?;
                Ok(preview)
            })
            .map(|mut preview| {
                // Which ES-DE artwork follows (read only; never the
                // person's own ES-DE in tests).
                let home = (!cfg!(test))
                    .then(archivefs_core::dat::rom_organisation::playlist_follow::home_folder)
                    .flatten();
                if let Some(home) = home {
                    preview.notes.extend(artwork_note(
                        &home,
                        &preview.source,
                        &preview.destination,
                    ));
                    // What RomM is predicted to do (its imported records;
                    // nothing is sent to RomM).
                    if let Some(cache) =
                        archivefs_core::dat::rom_organisation::playlist_follow::romm_cache()
                    {
                        preview.notes.extend(romm_note(
                            &cache,
                            &preview.source,
                            &preview.destination,
                        ));
                    }
                }
                preview
            });
        self.preview = Some(result);
    }

    /// Applies the reviewed preview. Returns true when the file was renamed,
    /// so the caller reloads the game list.
    pub(super) fn confirm(&mut self) -> bool {
        let Some(Ok(preview)) = self.preview.take() else {
            return false;
        };
        let result = self.journal_dir().and_then(|journal| {
            let database = self.database_path().and_then(|path| {
                archivefs_core::Database::open_existing(path)
                    .map_err(|error| format!("Could not open the library: {error}"))
            })?;
            // Read RetroArch's save folders again: it may have run since.
            let saves = self
                .saves
                .clone()
                .unwrap_or_else(RetroArchSaveLocations::discover);
            // The person pressed Apply on what the card showed: the approval is
            // for exactly this preview.
            let approval = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
            apply_game_rename(
                &preview,
                &approval,
                &database,
                &journal,
                &std::sync::atomic::AtomicBool::new(false),
                &saves,
            )
        });
        // RetroArch playlists follow the renamed game. Never part of the
        // rename: a playlist that cannot be updated is only reported.
        let playlists = result.as_ref().ok().and_then(|outcome| {
            use archivefs_core::dat::rom_organisation::playlist_follow as follow;
            let home = (!cfg!(test)).then(follow::home_folder).flatten();
            let journal = self.journal_dir().ok()?;
            follow::follow_in_home(
                home.as_deref(),
                &journal,
                &[outcome.transaction.transaction_id.as_str()],
                follow::FollowKind::Follow,
                &follow::applied_moves(&outcome.transaction),
            )
        });
        let renamed = result.is_ok();
        self.romm_line = None;
        self.renamed =
            result
                .as_ref()
                .ok()
                .map(|outcome| super::romm_title::RommTitleAction::AfterRename {
                    transaction_id: outcome.transaction.transaction_id.clone(),
                    old: preview.source.clone(),
                    new: preview.destination.clone(),
                });
        let saves = match preview.saves.len() {
            0 => String::new(),
            1 => " with its RetroArch save".into(),
            n => format!(" with its {n} RetroArch saves"),
        };
        let romm = if super::romm_title::title_updates_enabled() {
            "RomM picks up the new file at its next scan of this system; its title is updated below."
        } else {
            "RomM picks up the new file at its next scan of this system; it keeps its current title (RomM is only read)."
        };
        self.outcome = Some(result.map(|_| {
            let playlists = playlists
                .as_deref()
                .map(|line| format!(" {line}"))
                .unwrap_or_default();
            format!(
                "Renamed to {}{saves}. Undo is in History. {romm}{playlists}",
                preview.new_file_name
            )
        }));
        renamed
    }
}

impl App {
    /// Starts the one-game re-check for `archive_id` (after a rename or its
    /// Undo). A catalogue result is tied to the file's name, so it is read
    /// again now rather than carried over. One runs at a time; a request
    /// made meanwhile waits its turn and is never dropped.
    pub(super) fn start_rename_recheck(&mut self, game: RecheckTarget) {
        if self.game_rename.recheck.is_some() {
            self.game_rename.queued.push_back(game);
            return;
        }
        // Tests never reach the person's own library or catalogues.
        if cfg!(test) && self.game_rename.paths.is_none() {
            return;
        }
        let archive_id = match &game {
            RecheckTarget::Id(id) => Some(*id),
            RecheckTarget::Path(_) => None,
        };
        let Ok(database) = self.game_rename.database_path() else {
            return;
        };
        let job = self.activity.queue(
            "Re-checking the renamed game",
            match archive_id {
                Some(id) => super::Route::Game(id),
                None => super::Route::Section(super::Section::Games),
            },
            false,
        );
        self.activity.start(job);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(recheck_now(&database, game));
        });
        self.game_rename.recheck = Some(Recheck {
            job,
            archive_id,
            receiver,
        });
    }

    /// Collects a finished re-check; a saved result sets `reload_pending` so
    /// Game Details shows it.
    pub(super) fn poll_rename_recheck(&mut self) {
        let Some(running) = &self.game_rename.recheck else {
            return;
        };
        let result = match running.receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the re-check stopped unexpectedly".into())
            }
        };
        let Recheck {
            job, archive_id, ..
        } = self.game_rename.recheck.take().expect("checked above");
        let (line, error) = match &result {
            Ok(recheck) => match recheck.summary() {
                Some(line) => (line, None),
                None => ("This game had no catalogue result to re-check.".into(), None),
            },
            Err(error) => (
                "The game could not be re-checked. It shows as not verified until you re-check it (Re-check this game).".into(),
                Some(error.clone()),
            ),
        };
        self.activity.finish(job, line.clone(), error);
        if archive_id.is_some() && self.game_rename.open_for == archive_id {
            self.game_rename.recheck_line = Some(line);
        }
        if let Some(next) = self.game_rename.queued.pop_front() {
            self.start_rename_recheck(next);
        }
        self.game_rename.reload_pending |=
            result.is_ok_and(|recheck| recheck.report.is_some_and(|report| report.saved > 0));
    }

    /// The inline rename card under "More for this game".
    pub(super) fn game_rename_card(&mut self, ui: &mut egui::Ui, game: &Game) {
        if !self.game_rename.is_open_for(game.archive.id) {
            return;
        }
        self.game_rename.poll_suggestion();
        if self.game_rename.suggestion.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.add_space(theme::SPACE_MD);
        let framed = egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(theme::section_title("Rename this game's file"));
            ui.label(
                RichText::new(format!(
                    "File name: {}",
                    game.archive.absolute_path.display()
                ))
                .color(theme::muted(ui)),
            );
            ui.label(
                RichText::new(format!(
                    "Library title: {}. This renames the file. The title follows the new file name only if it was made from the old one; a title you set yourself is kept.",
                    game.title
                ))
                .color(theme::muted(ui)),
            );
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.game_rename.typed)
                    .hint_text("New name (the extension stays)")
                    .desired_width(f32::INFINITY),
            );
            if edit.changed() {
                self.game_rename.preview = None;
                self.game_rename.suggested_from = None;
            }
            if let Some(why) = &self.game_rename.not_suggested_because {
                ui.label(RichText::new(format!("No catalogue name was filled in: {why}.")).color(theme::muted(ui)));
            }
            if let Some(catalogue) = &self.game_rename.suggested_from {
                ui.label(
                    RichText::new(format!(
                        "Filled in with the verified name from the catalogue \"{catalogue}\". Preview before renaming."
                    ))
                    .color(theme::muted(ui)),
                );
            }
            if ui
                .checkbox(
                    &mut self.game_rename.with_folder,
                    "Also rename its folder (only when the folder holds just this game)",
                )
                .changed()
            {
                self.game_rename.preview = None;
            }
            let mut renamed = false;
            ui.horizontal(|ui| {
                if ui.button("Preview").clicked() {
                    self.game_rename.preview_now(&game.archive.absolute_path);
                }
                let ready = matches!(&self.game_rename.preview, Some(Ok(preview)) if !awaits_save_choice(preview));
                // The library is being read: the list after a rename would
                // not be read again, so the old name could stay on screen.
                let loading = self.load_job.is_some();
                // The one check every other starter makes: a bulk rename, an
                // Undo or an organisation that is writing to the library now.
                let organising = self.catalogue_being_changed();
                if ui
                    .add_enabled(ready && !loading && !organising, egui::Button::new("Rename"))
                    .on_disabled_hover_text(if loading {
                        super::library::APPLY_AFTER_LOADING
                    } else if organising {
                        self.change_running_notice()
                    } else if matches!(&self.game_rename.preview, Some(Ok(preview)) if awaits_save_choice(preview)) {
                        CHOOSE_FOR_THE_SAVE_FIRST
                    } else {
                        "Preview first."
                    })
                    .clicked()
                {
                    renamed = self.game_rename.confirm();
                }
                if ui.button("Close").clicked() {
                    self.game_rename.close();
                }
            });
            if self.load_job.is_some() {
                ui.label(super::library::APPLY_AFTER_LOADING);
            } else if self.catalogue_being_changed() {
                ui.label(self.change_running_notice());
            }
            let mut chosen = None;
            let mut skipped = false;
            match &self.game_rename.preview {
                Some(Ok(preview)) => {
                    // A short summary; everything else follows in Details.
                    ui.label(RichText::new(preview_summary(preview)).strong());
                    if awaits_save_choice(preview) {
                        uncertain_save_choice(
                            ui,
                            preview,
                            &mut self.game_rename.uncertain_ticked,
                            &mut chosen,
                            &mut skipped,
                        );
                    }
                    egui::CollapsingHeader::new("Details: what else follows this rename")
                        .id_salt(("rename-preview-details", game.archive.id))
                        .default_open(false)
                        .show(ui, |ui| {
                            for note in &preview.notes {
                                ui.label(format!("• {note}"));
                            }
                        });
                }
                Some(Err(reason)) => {
                    ui.colored_label(theme::warning(ui), reason);
                }
                None => {}
            }
            if let Some(choice) = chosen
                && let Some(Ok(preview)) = &mut self.game_rename.preview
                && let Err(reason) = preview.choose_for_uncertain_saves(choice)
            {
                self.game_rename.preview = Some(Err(reason));
            }
            if skipped {
                self.game_rename.preview = None;
                self.game_rename.outcome = Some(Ok(SKIPPED.into()));
            }
            match &self.game_rename.outcome {
                Some(Ok(message)) => {
                    ui.label(RichText::new(message).strong());
                    match &self.game_rename.recheck_line {
                        Some(line) => {
                            ui.label(line);
                        }
                        None if self.game_rename.recheck.is_some() => {
                            ui.label(
                                RichText::new("Re-checking its catalogue result…")
                                    .color(theme::muted(ui)),
                            );
                        }
                        None => {}
                    }
                    match &self.game_rename.romm_line {
                        Some(line) => {
                            ui.label(line);
                        }
                        None if self.game_rename.romm.is_some() => {
                            ui.label(
                                RichText::new("Updating its title in RomM…")
                                    .color(theme::muted(ui)),
                            );
                        }
                        None => {}
                    }
                }
                Some(Err(reason)) => {
                    ui.colored_label(theme::warning(ui), reason);
                }
                None => {}
            }
            if renamed {
                // The library row keeps its id; only real settings run it.
                if self.game_rename.paths.is_none() {
                    self.start_rename_recheck(RecheckTarget::Id(game.archive.id));
                    if let Some(action) = self.game_rename.renamed.take() {
                        self.start_romm_title(action);
                    }
                }
                self.load(false);
                // History lists the new rename (and its Undo) without a restart.
                self.send(0, super::Command::LoadRepairHistory);
            }
        });
        if std::mem::take(&mut self.game_rename.scroll_pending) {
            framed.response.scroll_to_me(Some(egui::Align::Center));
        }
    }
}

/// Said when the person skips a game whose save EmuWiz cannot match.
pub(super) const SKIPPED: &str =
    "Skipped: this game and its saves keep their names. Nothing was changed.";
/// The Rename button's reason while a save still waits for a choice.
pub(super) const CHOOSE_FOR_THE_SAVE_FIRST: &str =
    "Choose what happens to the save EmuWiz cannot match to this game first.";

/// Whether the preview lists a save whose owner cannot be told and the
/// person has not chosen yet.
pub(super) fn awaits_save_choice(preview: &GameRenamePreview) -> bool {
    !preview.uncertain_saves.is_empty() && preview.uncertain_choice.is_none()
}

/// The three ways on for a save EmuWiz cannot match to this game: keep it
/// where it is and rename the game, skip the game, or (after a tick)
/// rename it with the game. All go through the same History and Undo.
fn uncertain_save_choice(
    ui: &mut egui::Ui,
    preview: &GameRenamePreview,
    ticked: &mut bool,
    chosen: &mut Option<UncertainSaveChoice>,
    skipped: &mut bool,
) {
    ui.add_space(theme::SPACE_SM);
    ui.colored_label(
        theme::warning(ui),
        if preview.uncertain_saves.len() == 1 {
            "EmuWiz cannot tell whether this save belongs to this game:"
        } else {
            "EmuWiz cannot tell whether these saves belong to this game:"
        },
    );
    for save in &preview.uncertain_saves {
        let name = save
            .source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        ui.label(format!("• {name}: {}", save.why));
    }
    if ui
        .button("Keep the save as it is and rename the game")
        .on_hover_text("The save keeps its name and place. The game is renamed; Undo puts it back.")
        .clicked()
    {
        *chosen = Some(UncertainSaveChoice::LeaveInPlace);
    }
    if ui
        .button("Skip this game")
        .on_hover_text("Nothing is renamed.")
        .clicked()
    {
        *skipped = true;
    }
    let blocked = preview
        .uncertain_saves
        .iter()
        .find_map(|save| save.rename.as_ref().err());
    ui.checkbox(ticked, "I'm sure this save belongs to this game");
    if ui
        .add_enabled(
            *ticked && blocked.is_none(),
            egui::Button::new("Rename the save with the game"),
        )
        .on_disabled_hover_text(
            blocked
                .map(String::as_str)
                .unwrap_or("Tick the box first if you are sure it is this game's save."),
        )
        .clicked()
    {
        *chosen = Some(UncertainSaveChoice::RenameWithGame);
    }
    if let Some(why) = blocked {
        ui.label(RichText::new(why).color(theme::muted(ui)));
    }
}

/// The one-line summary of a reviewed rename, shown before its details.
pub(super) fn preview_summary(preview: &GameRenamePreview) -> String {
    let saves = match preview.saves.len() {
        0 => String::new(),
        1 => " Its RetroArch save is renamed with it.".into(),
        n => format!(" Its {n} RetroArch saves are renamed with it."),
    };
    format!(
        "{} becomes {}.{saves} Undo is in History.",
        preview
            .source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        preview.new_file_name
    )
}

#[cfg(test)]
#[path = "game_rename_tests.rs"]
mod tests;

/// The preview line for the ES-DE artwork that follows a rename of `source`
/// to `destination` under `home`: how many files are renamed and how many
/// keep the old name. `None` when the game has no ES-DE artwork.
pub(super) fn artwork_note(
    home: &std::path::Path,
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Option<String> {
    use archivefs_core::es_de_gamelist_relink as es_de;
    use archivefs_core::es_de_media_follow as media;
    // Read on the window thread: ES-DE's folders are asked through the
    // storage gate first, and a silent one gives no note rather than a freeze.
    if archivefs_core::dat::rom_organisation::playlist_follow::home_lists_not_answering(home) {
        return None;
    }
    let moves =
        std::collections::BTreeMap::from([(source.to_path_buf(), destination.to_path_buf())]);
    let plan = media::plan(
        &media::media_root(home),
        &es_de::es_de_root(home).join("gamelists"),
        &es_de::rom_roots(home),
        &moves,
    );
    artwork_preview_line(&plan)
}

/// The preview line saying what RomM is predicted to do with the game's
/// entry, from EmuWiz's last import of RomM's records. `None` when RomM does
/// not list the game. Always labelled as a prediction.
pub(super) fn romm_note(
    cache: &archivefs_core::identity_source::cache::IdentityCache,
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Option<String> {
    use archivefs_core::identity_source::romm::continuity;
    let moves =
        std::collections::BTreeMap::from([(source.to_path_buf(), destination.to_path_buf())]);
    let prediction = continuity::predict(cache, &moves).into_iter().next()?;
    Some(format!(
        "{}. History confirms it after the next import of RomM's records; Undo is predicted the same way.",
        continuity::prediction_line(&prediction)
    ))
}

/// [`artwork_note`]'s wording for one plan.
pub(super) fn artwork_preview_line(
    plan: &archivefs_core::es_de_media_follow::MediaPlan,
) -> Option<String> {
    let follow = plan.renames.len();
    let left = plan.refused.len();
    if follow + left == 0 {
        return None;
    }
    let mut line = format!(
        "ES-DE artwork: {follow} file{} renamed with the game (not while ES-DE may be open), and back on Undo.",
        if follow == 1 { "" } else { "s" }
    );
    if left > 0 {
        line.push_str(&format!(
            " {left} file{} keep{} the old name: {}.",
            if left == 1 { "" } else { "s" },
            if left == 1 { "s" } else { "" },
            plan.refused
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    Some(line)
}

/// Said on the card while another change to the library's files is running.
pub(super) const CHANGE_RUNNING_NOTICE: &str = "A rename or an Undo is changing your library. Wait for it to finish, then try again. Nothing was started.";

impl App {
    /// The words for the card's disabled Rename: Organise Library has its own
    /// sentence; any other writer (a bulk rename, an Undo in History) the
    /// general one.
    pub(super) fn change_running_notice(&self) -> &'static str {
        if self.folder_check.organise.changing() {
            super::rename_scope::ORGANISE_RUNNING_NOTICE
        } else {
            CHANGE_RUNNING_NOTICE
        }
    }
}

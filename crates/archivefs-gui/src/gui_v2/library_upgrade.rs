//! A library that can be shown as it is, but lacks an index the current
//! version adds, is upgraded only when the person agrees. Declined or failed,
//! the games stay listed; only saving changes waits for the upgrade.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui;

use super::error_summary::plain_bytes;
use super::{App, Notice, pages::primary};
use crate::ui::theme;

pub(super) const QUESTION: &str = "Upgrade your library database?";
/// The short line beside the buttons; it keeps the safety promise.
pub(super) const SHORT_REASON: &str =
    "A verified backup is made first; your games are not changed.";
/// The full reason, under Details.
pub(super) const REASON: &str = "Your library was saved by an older EmuWiz. Until it is upgraded you can browse your games, but EmuWiz cannot save changes.";
pub(super) const WHAT_HAPPENS: &str = "EmuWiz keeps a verified backup first (if you already have many, the oldest are moved to an archive folder, never deleted). No folders are scanned and your game files are not changed. Older EmuWiz versions can still show the upgraded library, but not change it.";
pub(super) const UNTIL_THEN: &str = "Until the library is upgraded EmuWiz can show your games, but cannot save changes to the library.";
pub(super) const FAILED: &str = "The library upgrade did not finish. Your games are still listed and your game files were not changed.";

#[derive(Default)]
pub(super) struct LibraryUpgrade {
    /// What the safety copy needs and what is free, measured off the window
    /// thread once per question (`Err` when it could not be measured: the
    /// question is then asked as before and the core still checks).
    space: Option<Result<archivefs_core::UpgradeBackupSpace, String>>,
    measuring: Option<Receiver<Result<archivefs_core::UpgradeBackupSpace, String>>>,
    /// The folder the last started upgrade's copy goes in, for the notice.
    backup_folder: Option<PathBuf>,
    declined: bool,
    running: Option<Receiver<Result<(), String>>>,
    failed: Option<String>,
}

impl LibraryUpgrade {
    pub(super) fn running(&self) -> bool {
        self.running.is_some()
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Upgrade,
    NotNow,
    Remeasure,
}

impl App {
    /// The person agreed: upgrade off the GUI thread. The core takes the
    /// verified backup and holds back a closing EmuWiz until it has finished.
    pub(super) fn start_library_upgrade(&mut self, path: PathBuf) {
        let (answer, running) = std::sync::mpsc::channel();
        self.library_upgrade.failed = None;
        self.library_upgrade.backup_folder = path.parent().map(Path::to_path_buf);
        let spawned = std::thread::Builder::new()
            .name("library-upgrade".into())
            .spawn(move || {
                // Many older backups never leave the upgrade stuck: the oldest
                // verified ones are moved aside (never deleted) first.
                let result = archivefs_core::make_room_for_upgrade_backup(&path)
                    .and_then(|_| archivefs_core::upgrade_library_database(&path))
                    .map(|_| ())
                    .map_err(|error| error.to_string());
                let _ = answer.send(result);
            });
        match spawned {
            Ok(_) => self.library_upgrade.running = Some(running),
            Err(error) => self.library_upgrade.failed = Some(error.to_string()),
        }
    }

    /// Whether the upgrade may start now (nothing else holds the library).
    pub(super) fn library_upgrade_ready(&self) -> bool {
        self.load_job.is_none()
            && !self.tools.database.upgrading()
            && !self.library_repair.working()
            && !self.database_recovery.working()
            && !self.library_upgrade.running()
    }

    /// The person pressed an "Upgrade library" button: start it when the
    /// library really waits for it.
    pub(super) fn begin_library_upgrade(&mut self) {
        if let Some((path, _)) = self.library.upgrade.clone()
            && self.library_upgrade_ready()
        {
            self.start_library_upgrade(path);
        }
    }

    /// A short entry from settings and maintenance: bring the full question
    /// back (even after "Not now" or a failure) on the Home page.
    pub(super) fn show_library_upgrade_prompt(&mut self) {
        self.library_upgrade.declined = false;
        self.library_upgrade.failed = None;
        self.go(super::Route::Section(super::Section::Home));
    }

    pub(super) fn poll_library_upgrade(&mut self, context: &egui::Context) {
        let Some(running) = &self.library_upgrade.running else {
            return;
        };
        let result = match running.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("The upgrade stopped unexpectedly.".into()),
        };
        self.library_upgrade.running = None;
        match result {
            Ok(()) => {
                self.notice = Some(Notice {
                    message: match &self.library_upgrade.backup_folder {
                        Some(folder) => format!(
                            "Your library database was upgraded. A verified backup was kept next to it, in {}.",
                            folder.display()
                        ),
                        None => {
                            "Your library database was upgraded. A verified backup was kept.".into()
                        }
                    },
                    done: true,
                    technical: String::new(),
                });
                self.library_reload_wanted = true;
                // Pages that stopped on "needs the upgrade" read again.
                self.folder_systems.error = None;
                self.folder_systems.loaded = false;
            }
            Err(error) => {
                self.library_upgrade.failed = Some(error);
                // Measured again for the next question: the room may have changed.
                self.library_upgrade.space = None;
            }
        }
        context.request_repaint();
    }

    /// Measures the room for the safety copy once, off the window thread.
    fn measure_upgrade_space(&mut self, context: &egui::Context, path: &Path) {
        if let Some(measuring) = &self.library_upgrade.measuring {
            match measuring.try_recv() {
                Ok(answer) => {
                    self.library_upgrade.space = Some(answer);
                    self.library_upgrade.measuring = None;
                }
                Err(TryRecvError::Empty) => {
                    context.request_repaint_after(Duration::from_millis(200));
                }
                Err(TryRecvError::Disconnected) => {
                    self.library_upgrade.space = Some(Err("not measured".into()));
                    self.library_upgrade.measuring = None;
                }
            }
            return;
        }
        if self.library_upgrade.space.is_some() || self.library_upgrade.running() {
            return;
        }
        let (answer, measuring) = std::sync::mpsc::channel();
        let path = path.to_path_buf();
        let context = context.clone();
        let started = std::thread::Builder::new()
            .name("library-upgrade-space".into())
            .spawn(move || {
                let _ = answer.send(
                    archivefs_core::upgrade_backup_space(&path).map_err(|error| error.to_string()),
                );
                context.request_repaint();
            });
        match started {
            Ok(_) => self.library_upgrade.measuring = Some(measuring),
            Err(error) => self.library_upgrade.space = Some(Err(error.to_string())),
        }
    }

    /// Asks, above whatever page is open, while the loaded library waits.
    pub(super) fn show_library_upgrade(&mut self, ui: &mut egui::Ui) {
        let Some((path, from)) = self.library.upgrade.clone() else {
            return;
        };
        self.measure_upgrade_space(ui.ctx(), &path);
        let space = match &self.library_upgrade.space {
            Some(Ok(space)) => Some(space.clone()),
            _ => None,
        };
        let short = space.as_ref().is_some_and(|space| space.is_short());
        let ready = self.load_job.is_none()
            && !self.tools.database.upgrading()
            && !self.library_repair.working()
            && !self.database_recovery.working();
        let mut choice = None;
        let blue = theme::blue_profile(ui);
        let accent = theme::accent(ui);
        let prominent = !self.library_upgrade.running()
            && self.library_upgrade.failed.is_none()
            && !self.library_upgrade.declined;
        egui::Frame::new()
            .fill(if prominent {
                accent.gamma_multiply(0.22_f32)
            } else {
                theme::card_fill(ui)
            })
            .stroke(egui::Stroke::new(
                if prominent { 2.0_f32 } else { 1.0_f32 },
                accent,
            ))
            .corner_radius(if blue { 10 } else { 6 })
            .inner_margin(egui::Margin::same(if prominent { 16 } else { 10 }))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.library_upgrade.running() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Upgrading your library database…");
                    });
                } else if let Some(error) = &self.library_upgrade.failed {
                    ui.strong(FAILED);
                    ui.add(
                        egui::Label::new(super::error_summary::plain_error(error).summary).wrap(),
                    );
                    super::error_summary::details(ui, "library_upgrade_failed", error);
                    if ui
                        .add_enabled(ready, egui::Button::new("Try the upgrade again"))
                        .clicked()
                    {
                        choice = Some(Choice::Upgrade);
                    }
                } else if self.library_upgrade.declined {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(UNTIL_THEN);
                        if ui
                            .add_enabled(ready, egui::Button::new("Upgrade now"))
                            .clicked()
                        {
                            choice = Some(Choice::Upgrade);
                        }
                    });
                } else {
                    // One compact row: the question, the short reason and the two
                    // choices; the long explanation sits under Details so the
                    // Library below is never pushed down.
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(QUESTION)
                                .size(theme::BODY_SIZE)
                                .strong(),
                        );
                        ui.label(SHORT_REASON);
                        ui.add_enabled_ui(ready && !short, |ui| {
                            if primary(ui, "Upgrade library") {
                                choice = Some(Choice::Upgrade);
                            }
                        });
                        if ui.button("Not now").clicked() {
                            choice = Some(Choice::NotNow);
                        }
                    });
                    if let Some(space) = &space {
                        let colour = ui.visuals().text_color();
                        // The folder's long path wraps inside the banner (it
                        // once ran past the window's edge and cut the buttons).
                        if space.is_short() {
                            crate::ui::page_kit::wrapping_text(
                                ui,
                                &format!(
                                    "Not enough free space for the safety copy: it needs about {}, and {} is free on the drive holding {}. Free some space there, then check again.",
                                    plain_bytes(space.needed),
                                    plain_bytes(space.free),
                                    space.folder.display()
                                ),
                                theme::BODY_SIZE,
                                colour,
                                true,
                            );
                            if ui.button("Check again").clicked() {
                                choice = Some(Choice::Remeasure);
                            }
                        } else {
                            crate::ui::page_kit::wrapping_text(
                                ui,
                                &format!(
                                    "The safety copy needs about {} free next to your library, in {} ({} is free there).",
                                    plain_bytes(space.needed),
                                    space.folder.display(),
                                    plain_bytes(space.free)
                                ),
                                theme::BODY_SIZE,
                                colour,
                                false,
                            );
                        }
                    }
                    ui.collapsing("Details", |ui| {
                        ui.label(egui::RichText::new(REASON).size(theme::BODY_SIZE));
                        ui.label(WHAT_HAPPENS);
                        ui.label(format!(
                            "Library format: {from} · this version uses: {}",
                            archivefs_core::latest_schema_version()
                        ));
                    });
                }
            });
        match choice {
            Some(Choice::Upgrade) => self.start_library_upgrade(path),
            Some(Choice::NotNow) => self.library_upgrade.declined = true,
            Some(Choice::Remeasure) => self.library_upgrade.space = None,
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, frame, text, text_bounds};
    use super::super::{App, Route};
    use super::*;
    use std::sync::Arc;

    const SIZE: [f32; 2] = [1280.0, 720.0];

    fn older_library(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("library.sqlite3");
        drop(archivefs_core::Database::open_or_create(&path).unwrap());
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP INDEX archives_absolute_path; \
                 DROP TABLE dat_name_candidates; DELETE FROM schema_migrations WHERE version=34; DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; DELETE FROM schema_migrations WHERE version=32; PRAGMA user_version=31;",
            )
            .unwrap();
        path
    }

    fn waiting_app(context: &egui::Context, path: &std::path::Path) -> App {
        let mut app = fixture(context);
        let mut library = (*app.library).clone();
        library.upgrade = Some((path.to_path_buf(), 31));
        app.library = Arc::new(library);
        app.router.current = Route::BrowsePlay;
        app
    }

    fn shown(context: &egui::Context, app: &mut App) -> String {
        text(&frame(context, app, SIZE)).join("\n")
    }

    fn click(context: &egui::Context, app: &mut App, label: &str) {
        let point = text_bounds(&frame(context, app, SIZE), label)
            .first()
            .unwrap_or_else(|| panic!("{label} not on screen"))
            .center();
        for pressed in [true, false] {
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into())),
                    events: vec![
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |context| app.show(context),
            );
        }
    }

    fn finish(context: &egui::Context, app: &mut App) {
        let started = std::time::Instant::now();
        while app.library_upgrade.running() {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
            app.poll_library_upgrade(context);
        }
    }

    /// A load asked for while the upgrade rewrites the library waits, and
    /// the library is read exactly once when it has finished.
    #[test]
    fn a_load_waits_for_the_upgrade_and_happens_once_after_it() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        // Connected, so the load is really held back rather than unable to start.
        let (requests, _seen) = std::sync::mpsc::channel();
        let (_answers, events) = std::sync::mpsc::channel();
        app.backend = super::super::backend::Backend::with_channels(requests, events);
        app.load_job = None;
        let (done, running) = std::sync::mpsc::channel();
        app.library_upgrade.running = Some(running);
        app.load(false);
        assert!(app.load_job.is_none(), "nothing is read during the upgrade");
        assert!(app.library_reload_wanted, "the request is kept");
        assert!(!app.library_reload_due(false));
        done.send(Ok(())).unwrap();
        app.poll_library_upgrade(&context);
        assert!(app.library_reload_due(false));
        assert!(!app.library_reload_due(false), "and only once");
    }

    fn version(path: &std::path::Path) -> Option<i64> {
        archivefs_core::check_database_health(path).schema_version
    }

    #[test]
    fn the_upgrade_is_asked_and_declining_keeps_the_games_and_the_library_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let path = older_library(temp.path());
        let context = egui::Context::default();
        let mut app = waiting_app(&context, &path);
        let games = app.library.games.len();
        assert!(shown(&context, &mut app).contains(QUESTION));
        assert_eq!(
            version(&path),
            Some(31),
            "showing the question changes nothing"
        );

        click(&context, &mut app, "Not now");
        let after = shown(&context, &mut app);
        assert!(!after.contains(QUESTION));
        assert!(after.contains("Upgrade now"));
        assert_eq!(app.library.games.len(), games);
        assert_eq!(version(&path), Some(31));

        click(&context, &mut app, "Upgrade now");
        finish(&context, &mut app);
        assert_eq!(version(&path), Some(34));
        assert!(app.library_reload_wanted);
    }

    #[test]
    fn a_failed_upgrade_is_shown_in_the_app_and_only_retried_when_asked() {
        let temp = tempfile::tempdir().unwrap();
        let path = older_library(temp.path());
        let link = temp.path().join("linked.sqlite3");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let context = egui::Context::default();
        let mut app = waiting_app(&context, &link);
        click(&context, &mut app, "Upgrade library");
        finish(&context, &mut app);
        let after = shown(&context, &mut app);
        assert!(after.contains(FAILED), "{after}");
        assert!(after.contains("Try the upgrade again"));
        assert!(!app.library_upgrade.running());
        assert_eq!(version(&path), Some(31));
    }

    /// Reading each folder's system is read-only: a library waiting for its
    /// upgrade must be read as it is, not fail the "Reading folder systems"
    /// activity with a technical schema error.
    #[test]
    fn reading_folder_systems_works_while_the_library_waits_for_its_upgrade() {
        let temp = tempfile::tempdir().unwrap();
        let path = older_library(temp.path());
        let read = super::super::confirmed_folders_page::run(
            &path,
            &super::super::confirmed_folders_page::FolderAction::Load,
        );
        assert!(read.is_ok(), "{:?}", read.err());
        assert_eq!(version(&path), Some(31), "reading changes nothing");
    }

    #[test]
    fn the_upgrade_success_notice_is_done_not_needs_attention() {
        let temp = tempfile::tempdir().unwrap();
        let path = older_library(temp.path());
        let context = egui::Context::default();
        let mut app = waiting_app(&context, &path);
        click(&context, &mut app, "Upgrade library");
        finish(&context, &mut app);
        let notice = app.notice.as_ref().expect("a success notice");
        assert!(notice.done, "success is not a problem");
        assert!(notice.technical.is_empty());
    }

    /// A library from the version before (schema 31) must open in Blue with
    /// its games, not as an empty library.
    #[test]
    fn a_library_from_the_version_before_shows_its_games() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let game = root.join("nes").join("zelda.nes");
        std::fs::write(&game, b"NES\x1a synthetic").unwrap();
        let path = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&path).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = archivefs_core::Archive::from_path_in_root(&game, &root).unwrap();
        db.upsert_archive(folder, &root, &archive).unwrap();
        drop(db);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP INDEX archives_absolute_path; \
                 DROP TABLE dat_name_candidates; DELETE FROM schema_migrations WHERE version=34; DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; DELETE FROM schema_migrations WHERE version=32; PRAGMA user_version=31;",
            )
            .unwrap();

        let library =
            super::super::backend::load_library_with_catalogues(&path, &Default::default())
                .unwrap();
        assert_eq!(library.games.len(), 1);
        assert_eq!(library.upgrade, Some((path.clone(), 31)));
        assert_eq!(
            archivefs_core::check_database_health(&path).schema_version,
            Some(31),
            "loading never upgrades"
        );
    }
}

//! A library that can be shown as it is, but lacks an index the current
//! version adds, is upgraded only when the person agrees. Declined or failed,
//! the games stay listed; only saving changes waits for the upgrade.
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui;

use super::{App, Notice, pages::primary};

pub(super) const QUESTION: &str = "Upgrade your library database?";
pub(super) const WHAT_HAPPENS: &str = "EmuWiz keeps a verified backup first (if you already have many, the oldest are moved to an archive folder, never deleted). No folders are scanned and your game files are not changed. Older EmuWiz versions can still show the upgraded library, but not change it.";
pub(super) const UNTIL_THEN: &str = "Until the library is upgraded EmuWiz can show your games, but cannot save changes to the library.";
pub(super) const FAILED: &str = "The library upgrade did not finish. Your games are still listed and your game files were not changed.";

#[derive(Default)]
pub(super) struct LibraryUpgrade {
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
}

impl App {
    /// The person agreed: upgrade off the GUI thread. The core takes the
    /// verified backup and holds back a closing EmuWiz until it has finished.
    fn start_library_upgrade(&mut self, path: PathBuf) {
        let (answer, running) = std::sync::mpsc::channel();
        self.library_upgrade.failed = None;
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
                    message: "Your library database was upgraded. A verified backup was kept."
                        .into(),
                    technical: String::new(),
                });
                self.library_reload_wanted = true;
            }
            Err(error) => self.library_upgrade.failed = Some(error),
        }
        context.request_repaint();
    }

    /// Asks, above whatever page is open, while the loaded library waits.
    pub(super) fn show_library_upgrade(&mut self, ui: &mut egui::Ui) {
        let Some((path, from)) = self.library.upgrade.clone() else {
            return;
        };
        let ready = self.load_job.is_none()
            && !self.tools.database.upgrading()
            && !self.library_repair.working()
            && !self.database_recovery.working();
        let mut choice = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if self.library_upgrade.running() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Upgrading your library database…");
                });
            } else if let Some(error) = &self.library_upgrade.failed {
                ui.strong(FAILED);
                ui.add(egui::Label::new(error).wrap());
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
                ui.strong(QUESTION);
                ui.label(WHAT_HAPPENS);
                ui.label(format!(
                    "Library format: {from} · this version uses: {}",
                    archivefs_core::latest_schema_version()
                ));
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(ready, |ui| {
                        if primary(ui, "Upgrade library") {
                            choice = Some(Choice::Upgrade);
                        }
                    });
                    if ui.button("Not now").clicked() {
                        choice = Some(Choice::NotNow);
                    }
                });
            }
        });
        match choice {
            Some(Choice::Upgrade) => self.start_library_upgrade(path),
            Some(Choice::NotNow) => self.library_upgrade.declined = true,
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
                 DELETE FROM schema_migrations WHERE version=32; PRAGMA user_version=31;",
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
        assert_eq!(version(&path), Some(32));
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
                 DELETE FROM schema_migrations WHERE version=32; PRAGMA user_version=31;",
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

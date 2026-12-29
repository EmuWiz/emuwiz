//! "List new games by themselves": while EmuWiz is open, a game that finishes
//! downloading or copying into a game folder joins the library without a
//! search. Off until the person switches it on.
//!
//! It only lists. Moving, renaming and installing have their own controls and
//! are never started from here. The watching and the listing are the core's
//! ([`archivefs_core::folder_watch`], [`archivefs_core::list_arrivals_at`]);
//! the listing runs on the worker that also scans folders, and never beside
//! other work on the library: what arrived meanwhile waits.
use std::path::PathBuf;

use archivefs_core::Arrived;
use archivefs_core::folder_watch::{FolderWatch, WatchMemory, WatchReport};
use eframe::egui;

use super::App;
use super::library_folders_page::FolderAction;

pub(super) const TOGGLE: &str = "List new games by themselves";
/// What no look at the file can tell.
const HALF_IMAGES: &str = "Some disc images do not say how long they should be. If the copying \
     of one stopped part way, it can be listed although it is not whole.";

#[derive(Default)]
pub(super) struct State {
    pub enabled: bool,
    watch: Option<FolderWatch>,
    /// It could not be started; not tried again until switched on anew.
    not_started: Option<String>,
    /// What the last listing found, for the page.
    pub last: Option<Arrived>,
    /// What the listing under way was given, should it fail.
    asked: Vec<PathBuf>,
    /// New games were listed: the library is to be read again.
    listed: bool,
}

impl State {
    pub(super) fn switch(&mut self, on: bool) {
        *self = Self {
            enabled: on,
            ..Self::default()
        };
    }

    /// The game folders changed, or storage came back: look at them anew.
    pub(super) fn folders_changed(&mut self) {
        self.watch = None;
    }

    fn begin(&mut self, context: &egui::Context) {
        if self.watch.is_some() || self.not_started.is_some() {
            return;
        }
        let waking = context.clone();
        let memory = archivefs_core::default_database_path()
            .ok()
            .map(|database| WatchMemory::beside(&database));
        let started = FolderWatch::start_remembering(enabled_folders, memory, move || {
            waking.request_repaint();
        });
        match started {
            Ok(watch) => self.watch = Some(watch),
            Err(error) => self.not_started = Some(error.to_string()),
        }
    }

    /// The listing under way, if any, failed (the library was busy): the same
    /// paths are looked at again.
    pub(super) fn not_listed(&mut self) {
        let asked = std::mem::take(&mut self.asked);
        if let Some(watch) = &self.watch {
            watch.not_listed(&asked);
        }
    }

    /// What the listing found: what was not finished is looked at again.
    pub(super) fn finished(&mut self, arrived: Arrived) {
        self.asked.clear();
        if let Some(watch) = &self.watch {
            watch.listed(&arrived);
            watch.look_again(&arrived.fresh);
        }
        self.listed |= !arrived.added.is_empty() || !arrived.updated.is_empty() || arrived.gone > 0;
        if arrived != Arrived::default() {
            self.last = Some(arrived);
        }
    }
}

/// The game folders that are switched on. Read on the watch's own thread.
fn enabled_folders() -> Vec<PathBuf> {
    archivefs_core::load_source_folder_configs_default()
        .unwrap_or_default()
        .into_iter()
        .filter(|folder| folder.enabled)
        .map(|folder| folder.path)
        .collect()
}

fn games(count: usize) -> String {
    match count {
        1 => "1 game".into(),
        count => format!("{count} games"),
    }
}

/// What the last listing did, in one or more plain sentences.
pub(super) fn said(arrived: &Arrived) -> Vec<String> {
    let mut lines = Vec::new();
    if !arrived.added.is_empty() {
        lines.push(format!("Added {}.", games(arrived.added.len())));
    }
    if !arrived.updated.is_empty() {
        lines.push(format!("Updated {}.", games(arrived.updated.len())));
    }
    if arrived.gone > 0 {
        lines.push(format!(
            "{} no longer where it was: marked missing.",
            games(arrived.gone)
        ));
    }
    let waiting = arrived.fresh.len() + arrived.unfinished.len();
    if waiting > 0 {
        lines.push(format!(
            "{} not finished yet: listed when complete.",
            games(waiting)
        ));
    }
    for (folder, reason) in &arrived.refused {
        lines.push(format!("{}: {reason}", folder.display()));
    }
    if lines.is_empty() {
        lines.push("Nothing new.".into());
    }
    lines
}

/// What is being watched, in plain sentences.
fn watching(report: &WatchReport) -> Vec<String> {
    if !report.started {
        return vec!["Getting ready to watch your game folders…".into()];
    }
    let mut lines = vec![match report.game_folders {
        1 => "Watching 1 game folder.".to_string(),
        count => format!("Watching {count} game folders."),
    }];
    for folder in &report.not_local {
        lines.push(format!(
            "{} is on network storage or an archive mount, which does not report new files. Use Search for Games for it.",
            folder.display()
        ));
    }
    for (folder, reason) in &report.failed {
        lines.push(format!("{} is not watched: {reason}", folder.display()));
    }
    if report.limit_reached {
        lines.push(
            "Your system allows no more folders to be watched, so some are left out. Search for Games finds everything."
                .into(),
        );
    }
    if report.missed {
        lines.push(
            "Too much changed at once to follow. Use Search for Games to be sure nothing was missed."
                .into(),
        );
    }
    lines
}

impl App {
    /// Starts watching when switched on, and lists what arrived when nothing
    /// else works on the library. True when the library should be read again.
    pub(super) fn poll_new_arrivals(&mut self, context: &egui::Context, reviewing: bool) -> bool {
        if !self.new_arrivals.enabled || !self.loaded {
            return false;
        }
        self.new_arrivals.begin(context);
        let free = self.library_folders.job.is_none() && !self.other_library_work();
        if free && !self.new_arrivals.listed {
            let ready = self
                .new_arrivals
                .watch
                .as_ref()
                .and_then(FolderWatch::take_ready);
            if let Some((paths, busy)) = ready {
                self.new_arrivals.asked = paths.clone();
                let watch = self.new_arrivals.watch.as_ref();
                let unchanged = watch.and_then(FolderWatch::unchanged_at_start);
                self.start_library_folders(FolderAction::Arrivals {
                    paths,
                    busy,
                    unchanged,
                });
            }
        }
        // Read again only when no open review would lose its results.
        self.load_job.is_none() && !reviewing && std::mem::take(&mut self.new_arrivals.listed)
    }

    pub(super) fn new_arrivals_card(&mut self, ui: &mut egui::Ui) {
        use crate::ui::page_kit;
        page_kit::card_frame(ui, |ui| {
            let mut on = self.new_arrivals.enabled;
            if ui.checkbox(&mut on, TOGGLE).changed() {
                self.new_arrivals.switch(on);
            }
            ui.label(
                "A game that finishes downloading or copying into your game folders is added to \
                 the library, including completed downloads found when EmuWiz starts. Files are \
                 not moved, renamed or installed.",
            );
            ui.label(HALF_IMAGES);
            let state = &self.new_arrivals;
            if let Some(error) = &state.not_started {
                ui.label(format!("Your game folders cannot be watched: {error}"));
            }
            if let Some(watch) = &state.watch {
                let mut lines = watching(&watch.report()).into_iter();
                if let Some(first) = lines.next() {
                    ui.label(first);
                }
                let notes: Vec<_> = lines.collect();
                if !notes.is_empty() {
                    page_kit::advanced_section(ui, "new-arrivals-not-watched", |ui| {
                        for note in &notes {
                            ui.label(note);
                        }
                    });
                }
            }
            if let Some(last) = &state.last {
                for line in said(last) {
                    ui.label(line);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_games_are_listed_only_when_switched_on() {
        let preferences = crate::gui_v2::backend::Preferences::default();
        assert!(!preferences.list_new_games);
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.loaded = true;
        assert!(!app.poll_new_arrivals(&context, false));
        assert!(app.new_arrivals.watch.is_none(), "off: nothing is watched");
    }

    #[test]
    fn the_library_is_read_again_once_and_never_under_an_open_review() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        (app.loaded, app.load_job) = (true, None);
        app.new_arrivals.enabled = true;
        // No real folder is watched in a test.
        app.new_arrivals.not_started = Some("test".into());
        app.new_arrivals.finished(Arrived::default());
        assert!(!app.poll_new_arrivals(&context, false), "nothing new");
        app.new_arrivals.finished(Arrived {
            added: vec!["/games/ps3/Made Up.pkg".into()],
            ..Arrived::default()
        });
        assert!(!app.poll_new_arrivals(&context, true), "a review is open");
        assert!(app.poll_new_arrivals(&context, false));
        assert!(!app.poll_new_arrivals(&context, false), "once");
    }

    #[test]
    fn what_was_found_is_said_plainly() {
        let arrived = Arrived {
            added: vec!["/g/a.iso".into(), "/g/b.iso".into()],
            unfinished: vec!["/g/c.pkg".into()],
            ..Arrived::default()
        };
        assert_eq!(
            said(&arrived),
            [
                "Added 2 games.",
                "1 game not finished yet: listed when complete."
            ]
        );
        let mut report = WatchReport::default();
        assert!(watching(&report)[0].starts_with("Getting ready"));
        (report.started, report.game_folders) = (true, 1);
        assert_eq!(watching(&report), ["Watching 1 game folder."]);
    }

    #[test]
    fn startup_catch_up_dispatches_on_background_worker_without_blocking_gui() {
        let temp = tempfile::tempdir().unwrap();
        let games = temp.path().canonicalize().unwrap().join("games");
        std::fs::create_dir_all(games.join("ps3")).unwrap();

        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        (app.loaded, app.load_job) = (true, None);
        app.new_arrivals.enabled = true;
        let waking = context.clone();
        let watch = FolderWatch::start(
            {
                let games = games.clone();
                move || vec![games]
            },
            move || waking.request_repaint(),
        )
        .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !watch.report().started && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        app.new_arrivals.watch = Some(watch);

        // Poll returns quickly on the UI thread and queues a background job.
        let started = std::time::Instant::now();
        assert!(!app.poll_new_arrivals(&context, false));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(app.library_folders.job.is_some());
        assert_eq!(app.new_arrivals.asked, vec![games.join("ps3")]);
    }
}

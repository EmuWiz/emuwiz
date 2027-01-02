//! "Your game folders": the page behind Search for Games, Add New Folder and
//! Manage Existing Folders. Each folder shows how many games it holds, whether
//! it can be reached now (a drive that is not plugged in is said so plainly),
//! and when it was last scanned, with a rescan for that folder alone.
//!
//! Everything reuses what exists: the configured source list, the scan engine
//! (`load(true)` for all folders, `scan_source_folder_default` for one) and
//! the bounded availability probe. The work runs on the existing background
//! jobs, so the window stays responsive and a stuck drive cannot freeze it. No
//! game file is moved, copied or changed.

use std::path::{Path, PathBuf};

use archivefs_core::SourceRole;
use archivefs_core::library_actions::{self, FolderOverview, FolderReach, RescanReport};
use eframe::egui;

use super::activity::CancelPolicy;
use super::backend::Command;
use super::quick_actions::QuickTarget;
use super::routes::Section;
use super::{App, Route};

#[derive(Default)]
pub(super) struct State {
    pub job: Option<u64>,
    /// Open the folder chooser when this page is next drawn.
    choose_folder: bool,
    /// Chosen while other folder work was running; added when that ends.
    add_next: Option<PathBuf>,
    /// Search for Games was pressed while the library was being read or
    /// changed; the search starts when that ends.
    search_next: bool,
    pub loaded: bool,
    /// The library changed while the folders were being read: that answer is
    /// outdated and they are read again.
    pub library_changed_during_read: bool,
    pub folders: Vec<FolderOverview>,
    /// What the last single-folder rescan or add found.
    pub report: Option<(String, RescanReport)>,
    pub error: Option<String>,
    /// A search of all folders ran: read the list again when it ends.
    stale: bool,
    /// The folder whose drive check is open here, and whether to search it
    /// once accepted: not when most of its games are not there.
    checking: Option<(PathBuf, bool)>,
    /// The error is about something the person asked for: the page reading
    /// itself again does not wipe it.
    error_from_action: bool,
    last_was_load: bool,
    /// Games without a system, counted once per shown library (never on every
    /// redraw): `(App::library_number, games without a system)`.
    without_system: Option<(u64, usize)>,
    /// A folder's new purpose, chosen but not saved yet.
    role_choice: Option<(PathBuf, SourceRole)>,
}

/// What the background job does.
#[derive(Debug, Clone)]
pub(super) enum FolderAction {
    /// Read each folder's count, reach and last scan time.
    Load,
    /// Rescan these folders one after another, then read the list again.
    Rescan(Vec<PathBuf>),
    /// Read these games, archives or folders again although nothing about them
    /// changed, then read the list again.
    ForceRescan(Vec<PathBuf>),
    /// Add `folder` as a game folder, scan it, then read the list again.
    Add(PathBuf),
    /// List what arrived in the game folders (see [`super::new_arrivals`]);
    /// `busy` is still being written.
    Arrivals {
        paths: Vec<PathBuf>,
        busy: Vec<PathBuf>,
        /// For what arrived while EmuWiz was closed: folders that did not
        /// change since.
        unchanged: Option<Vec<PathBuf>>,
    },
    /// Save what the folder is for. No file and no game record is touched.
    SetRole(PathBuf, SourceRole),
}

/// Where the check of one folder's drive stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FolderCheck {
    /// On screen, or its answer is still being saved. Once the folder has been
    /// looked at: whether its games are there, so a search may follow a yes.
    Open(Option<bool>),
    /// Closed without a yes.
    Closed,
    /// The folder was accepted and saved.
    Accepted,
}

/// What the job found.
#[derive(Debug, Clone, Default)]
pub(super) struct LibraryFolders {
    pub folders: Vec<FolderOverview>,
    pub report: Option<(String, RescanReport)>,
    /// What arrived by itself, when that was looked at.
    pub arrived: Option<archivefs_core::Arrived>,
}

/// Runs `action`. Reads the configured sources and the library read-only,
/// except that Add and Rescan write what a scan always writes.
pub(super) fn run(action: &FolderAction) -> Result<LibraryFolders, String> {
    let mut report = None;
    let mut arrived = None;
    match action {
        FolderAction::Arrivals {
            paths,
            busy,
            unchanged,
        } => {
            let config =
                archivefs_core::default_config_path().map_err(|error| error.to_string())?;
            let database =
                archivefs_core::default_database_path().map_err(|error| error.to_string())?;
            arrived = Some(
                match unchanged {
                    Some(unchanged) => archivefs_core::list_arrivals_at_start(
                        &config, &database, paths, busy, unchanged,
                    ),
                    None => archivefs_core::list_arrivals_at(&config, &database, paths, busy),
                }
                .map_err(|error| error.to_string())?,
            );
        }
        FolderAction::Load => {}
        FolderAction::SetRole(folder, role) => {
            archivefs_core::set_source_role_default(folder, *role)
                .map_err(|error| error.to_string())?;
        }
        FolderAction::Rescan(folders) => {
            report = Some((
                named(folders),
                rescan_each(folders, &mut |folder| {
                    archivefs_core::scan_source_folder_default(folder)
                        .map(|summary| RescanReport::from_summary(&summary, None))
                        .map_err(|error| error.to_string())
                })?,
            ));
        }
        FolderAction::ForceRescan(paths) => {
            let never = std::sync::atomic::AtomicBool::new(false);
            let mut untold = |_| {};
            let summary = archivefs_core::read_again_controlled(
                paths,
                &mut archivefs_core::ScanControl::new(&never, &mut untold),
            )
            .map_err(|error| error.to_string())?;
            report = Some((named(paths), RescanReport::from_summary(&summary, None)));
        }
        FolderAction::Add(folder) => {
            let added = archivefs_core::add_source_folder_default(folder)
                .map_err(|error| error.to_string())?;
            let summary = archivefs_core::scan_source_folder_default(&added.path)
                .map_err(|error| error.to_string())?;
            report = Some((
                added.path.display().to_string(),
                RescanReport::from_summary(&summary, None),
            ));
        }
    }
    let sources =
        archivefs_core::load_source_folder_configs_default().map_err(|error| error.to_string())?;
    let database = archivefs_core::default_database_path().map_err(|error| error.to_string())?;
    let folders = library_actions::manage_folders(
        &sources,
        &database,
        &archivefs_core::source_availability::SourceProber::live(),
    )
    .map_err(|error| error.to_string())?;
    Ok(LibraryFolders {
        folders,
        report,
        arrived,
    })
}

/// What follows an accepted folder: only that folder is searched, and only
/// when its games are there.
fn accepted_action(folder: PathBuf, search: bool) -> FolderAction {
    if search {
        FolderAction::Rescan(vec![folder])
    } else {
        FolderAction::Load
    }
}

/// The message of the search that stopped at `folder`, and says nothing else:
/// once the folder is accepted, it is about a problem that is gone.
fn only_about(message: &str, folder: &Path) -> bool {
    message.starts_with("1 game folder was not fully scanned.")
        && message.contains(&format!("{}: ", folder.display()))
        && !message.contains("mounted folder")
        && !message.contains("\n\n")
}

fn named(folders: &[PathBuf]) -> String {
    let names: Vec<_> = folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect();
    names.join(", ")
}

/// Scans `folders` in turn into one report. A folder that fails is named in
/// it and does not stop the others; when none could be scanned, the first
/// reason is the answer.
fn rescan_each(
    folders: &[PathBuf],
    scan: &mut dyn FnMut(&Path) -> Result<RescanReport, String>,
) -> Result<RescanReport, String> {
    let mut report = RescanReport::default();
    let mut failed = Vec::new();
    for folder in folders {
        match scan(folder) {
            Ok(found) => report.add(found),
            Err(error) => failed.push((folder.clone(), error)),
        }
    }
    if failed.len() == folders.len() {
        return Err(failed
            .into_iter()
            .next()
            .map_or_else(|| "There is no folder to scan.".into(), |(_, error)| error));
    }
    report.folders_not_read.extend(failed);
    Ok(report)
}

/// After a scan, "Detect Systems" is the main step only while some game still
/// has no system (or the list is not read yet); with every game placed the
/// Game Library is, so a newcomer with well-named folders takes no detour.
fn detect_systems_is_main_step(library_loaded: bool, games_without_system: usize) -> bool {
    !library_loaded || games_without_system > 0
}

/// The cached count for this library, counting only when a different library
/// (a reload, however many games it holds) has taken the place of the last.
fn counted_once(
    cache: &mut Option<(u64, usize)>,
    library_number: u64,
    count: impl FnOnce() -> usize,
) -> usize {
    match *cache {
        Some((number, counted)) if number == library_number => counted,
        _ => {
            let counted = count();
            *cache = Some((library_number, counted));
            counted
        }
    }
}

/// What a forced rescan is for, and what it leaves alone.
const FORCE_RESCAN_NOTE: &str = "An ordinary scan skips what has not changed. Use this when a game is listed wrongly: it is read again although its file is the same. Game files, saves, artwork and names you chose stay as they are.";

/// The forced rescan of one folder of games, or of one game or archive in it;
/// returns what to read again.
fn force_rescan_choice(ui: &mut egui::Ui, folder: &Path, can: bool) -> Option<PathBuf> {
    ui.label(FORCE_RESCAN_NOTE);
    let mut chosen = None;
    ui.horizontal_wrapped(|ui| {
        let mut button = |text: &str| ui.add_enabled(can, egui::Button::new(text)).clicked();
        let whole = button("This whole folder");
        let game = button("One game\u{2026}");
        let archive = button("One archive or folder\u{2026}");
        let dialog = |title: &str, what: &str| {
            crate::ui::picker::Dialog::new()
                .set_title(title)
                .set_directory(folder)
                .of((what, folder))
        };
        chosen = whole
            .then(|| folder.to_path_buf())
            .or_else(|| {
                dialog("Choose the game to read again", "force-rescan-game")
                    .pick_file_if(ui.ctx(), game)
            })
            .or_else(|| {
                // An archive of a mounted collection is a folder there.
                dialog(
                    "Choose the archive or folder to read again",
                    "force-rescan-folder",
                )
                .pick_folder_if(ui.ctx(), archive)
            });
    });
    chosen
}

const SEARCH_WAITS: &str =
    "EmuWiz searches for games as soon as your library has finished loading or changing.";

impl App {
    /// Reads one game of the library again, although its file is the same.
    pub(super) fn force_rescan_game(&mut self, game: i64) {
        let Some(path) = self
            .library
            .game(game)
            .map(|game| game.archive.absolute_path.clone())
        else {
            return;
        };
        if self.library_scan_running() {
            return;
        }
        self.go(Route::LibraryFolders);
        self.start_library_folders(FolderAction::ForceRescan(vec![path]));
    }

    /// Scans these game folders with the ordinary folder scan and shows the
    /// page that reports it. Does nothing while a scan is running.
    pub(super) fn rescan_folders(&mut self, folders: Vec<PathBuf>) {
        if folders.is_empty() || self.library_scan_running() {
            return;
        }
        self.go(Route::LibraryFolders);
        self.start_library_folders(FolderAction::Rescan(folders));
    }

    pub(super) fn library_scan_running(&self) -> bool {
        self.library_folders.job.is_some() || self.load_job.is_some()
    }

    /// What the Home and Library quick buttons do beyond opening a page.
    pub(super) fn quick_target(&mut self, target: QuickTarget) {
        match target {
            QuickTarget::Route(route) => self.go(route),
            // One click: the same scan as before, with its progress and Cancel
            // in Activity; the page shows what it found.
            QuickTarget::Rescan => {
                self.go(Route::LibraryFolders);
                self.library_folders.stale = true;
                // A running search is what was asked for.
                self.library_folders.search_next = self.scan_job.is_none();
                self.start_waiting_search();
            }
            QuickTarget::AddFolder => {
                self.go(Route::LibraryFolders);
                // Opened by that page, so the choice belongs to it.
                self.library_folders.choose_folder = true;
            }
            QuickTarget::CleanUp
            | QuickTarget::VerifyGames
            | QuickTarget::SurpriseMe
            | QuickTarget::Pending(_) => {}
        }
    }

    /// Starts the search that was asked for, once nothing else reads or
    /// changes the library; says whether it did.
    pub(super) fn start_waiting_search(&mut self) -> bool {
        if !self.library_folders.search_next
            || self.library_scan_running()
            || self.catalogue_being_changed()
            || self.library_upgrade.running()
        {
            return false;
        }
        self.library_folders.search_next = false;
        self.load(true);
        true
    }

    /// The person picks a folder (the system's own dialog, which only waits
    /// for their choice); EmuWiz adds it as a game folder and scans it.
    fn pick_and_add_folder(&mut self, context: &egui::Context) {
        let clicked = std::mem::take(&mut self.library_folders.choose_folder);
        let Some(folder) = crate::ui::picker::Dialog::new()
            .set_title("Choose a folder that holds your games")
            .pick_folder_if(context, clicked)
        else {
            return;
        };
        self.add_folder(folder);
    }

    fn add_folder(&mut self, folder: PathBuf) {
        if self.library_folders.job.is_some() {
            self.library_folders.add_next = Some(folder);
        } else {
            self.start_library_folders(FolderAction::Add(folder));
        }
    }

    pub(super) fn start_library_folders(&mut self, action: FolderAction) {
        if self.library_folders.job.is_some() {
            return;
        }
        let label = match &action {
            FolderAction::Load => "Reading your game folders".to_string(),
            FolderAction::Rescan(folders) => format!("Scanning {}", named(folders)),
            FolderAction::ForceRescan(paths) => format!("Reading again {}", named(paths)),
            FolderAction::Arrivals { .. } => "Listing new games".to_string(),
            FolderAction::Add(folder) => format!("Adding and scanning {}", folder.display()),
            FolderAction::SetRole(folder, _) => {
                format!("Saving what {} is for", folder.display())
            }
        };
        let job =
            self.activity
                .queue_with(&label, Route::LibraryFolders, CancelPolicy::NotCancellable);
        self.library_folders.job = Some(job);
        // Not asked for by a press, so it wipes nothing the page is saying.
        self.library_folders.last_was_load =
            matches!(action, FolderAction::Load | FolderAction::Arrivals { .. });
        if !(self.library_folders.last_was_load && self.library_folders.error_from_action) {
            self.library_folders.error = None;
            self.library_folders.error_from_action = false;
        }
        self.send(job, Command::LibraryFolders { action });
    }

    pub(super) fn finish_library_folders(&mut self, result: Result<LibraryFolders, String>) {
        let state = &mut self.library_folders;
        state.job = None;
        state.loaded = !std::mem::take(&mut state.library_changed_during_read);
        match result {
            Ok(found) => {
                let scanned = found.report.is_some();
                if let Some(arrived) = found.arrived {
                    self.new_arrivals.finished(arrived);
                } else if !state.last_was_load {
                    self.new_arrivals.folders_changed();
                }
                state.folders = found.folders;
                if found.report.is_some() {
                    state.report = found.report;
                }
                if scanned {
                    // New games may have appeared: read the library again.
                    self.load(false);
                }
            }
            Err(error) => {
                self.new_arrivals.not_listed();
                state.error = Some(error);
                state.error_from_action = !state.last_was_load;
            }
        }
        if let Some(folder) = self.library_folders.add_next.take() {
            self.start_library_folders(FolderAction::Add(folder));
        }
    }

    /// Opens the check of a folder that is on another drive than before.
    fn check_folder_drive(&mut self, context: &egui::Context, folder: PathBuf) {
        let native = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ))
        });
        native.start_folder_check(context, folder.clone());
        self.library_folders.checking = Some((folder, false));
    }

    /// Shows that check. A yes searches the folder, which is what the check
    /// had stopped, unless most of its games are not there: then nothing is
    /// marked missing until the player searches it. Anything else leaves
    /// everything as it was.
    fn show_folder_check(&mut self, context: &egui::Context) {
        if self.library_folders.checking.is_none() {
            return;
        }
        let Some(native) = self.native_workflows.as_mut() else {
            self.library_folders.checking = None;
            return;
        };
        match native.show_folder_check(context) {
            FolderCheck::Open(None) => {}
            FolderCheck::Open(Some(search)) => {
                if let Some(checking) = self.library_folders.checking.as_mut() {
                    checking.1 = search;
                }
            }
            FolderCheck::Closed => self.library_folders.checking = None,
            FolderCheck::Accepted => {
                if !self.library_scan_running()
                    && let Some((folder, search)) = self.library_folders.checking.take()
                {
                    if self
                        .notice
                        .as_ref()
                        .is_some_and(|notice| only_about(&notice.message, &folder))
                    {
                        self.notice = None;
                    }
                    self.start_library_folders(accepted_action(folder, search));
                }
            }
        }
    }

    pub(super) fn library_folders_page(&mut self, ui: &mut egui::Ui) {
        use crate::ui::page_kit::{self, Chip};
        self.pick_and_add_folder(ui.ctx());
        self.show_folder_check(ui.ctx());
        self.library_folders.stale |= self.load_job.is_some();
        if self.library_folders.job.is_none()
            && (!self.library_folders.loaded
                || (self.library_folders.stale && self.load_job.is_none()))
        {
            self.library_folders.stale = false;
            self.start_library_folders(FolderAction::Load);
        }
        let busy = self.library_scan_running();
        if page_kit::page_header(
            ui,
            "Manage Existing Folders",
            "The folders EmuWiz looks in for your games.",
            Some("Search for Games"),
        ) {
            self.quick_target(QuickTarget::Rescan);
        }
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working: progress and Cancel are in Activity.");
            });
        }
        if self.library_folders.search_next {
            ui.label(SEARCH_WAITS);
        }
        if let Some(folder) = &self.library_folders.add_next {
            ui.label(format!(
                "{} will be added and scanned next.",
                folder.display()
            ));
        }
        if let Some(error) = &self.library_folders.error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        page_kit::card_frame(ui, |ui| {
            ui.strong("Clean Up Library");
            ui.label(
                "Moved or reorganised your games? EmuWiz can tidy the old entries they left in its \
                 list, with one Undo. No game file is deleted or moved.",
            );
            if ui.button("Clean Up Library…").clicked() {
                super::cleanup_folders_ui::open(ui.ctx());
            }
        });
        self.new_arrivals_card(ui);
        // Links to folders elsewhere that the last scan did not follow: each
        // can be added as a game folder of its own, in one click.
        let mut add_linked = None;
        if !self.library.folder_links_not_followed.is_empty() {
            page_kit::card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("Folders that lead somewhere else were not scanned")
                        .size(page_kit::H3)
                        .strong(),
                );
                ui.label(
                    "These folders inside your game folders are links to folders in another \
                     place. EmuWiz follows a link that is a system folder (named for a system, \
                     such as ps3) directly in a game folder; these are not, so their games \
                     are not in your library yet. \
                     Add the folder a link leads to as a game folder to include its games; \
                     nothing is moved or copied.",
                );
                for (link, target) in &self.library.folder_links_not_followed {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} leads to {}", link.display(), target.display()));
                        if ui
                            .button(format!("Add {} as a game folder", target.display()))
                            .clicked()
                        {
                            add_linked = Some(target.clone());
                        }
                    });
                }
            });
        }
        if let Some(folder) = add_linked {
            self.add_folder(folder);
        }
        // What comes next after a scan that found games; the buttons are here
        // so the person is never left on a result with nowhere to go.
        let mut next_step = None;
        let without_system = if self.library_folders.report.is_some() {
            let library = &self.library;
            counted_once(
                &mut self.library_folders.without_system,
                self.library_number,
                || {
                    library
                        .games
                        .iter()
                        .filter(|game| game.platform == super::library::UNKNOWN_PLATFORM)
                        .count()
                },
            )
        } else {
            0
        };
        let detect_first = detect_systems_is_main_step(self.loaded, without_system);
        if let Some((folder, report)) = &self.library_folders.report {
            page_kit::card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new(report.headline())
                        .size(page_kit::H3)
                        .strong(),
                );
                ui.horizontal_wrapped(|ui| {
                    for line in report.lines() {
                        page_kit::status_chip(ui, &line, Chip::Neutral);
                    }
                });
                show_left_out(ui, report);
                if report.found > 0 {
                    ui.add_space(page_kit::GAP);
                    ui.label(
                        "Next: see which system each folder is for, then check what was found.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        // One main step; the others are smaller. Detect Systems
                        // leads only when games are still without a system.
                        let (detect, library) = (Route::FolderSystems, Route::BrowsePlay);
                        if detect_first {
                            if page_kit::primary_button(ui, "Detect Systems").clicked() {
                                next_step = Some(detect);
                            }
                            if ui.small_button("Open Game Library").clicked() {
                                next_step = Some(library);
                            }
                        } else {
                            if page_kit::primary_button(ui, "Open Game Library").clicked() {
                                next_step = Some(library);
                            }
                            if ui.small_button("Detect Systems").clicked() {
                                next_step = Some(detect);
                            }
                        }
                        if ui.small_button("Identify Games").clicked() {
                            next_step = Some(Route::Section(Section::Check));
                        }
                    });
                }
                page_kit::advanced_section(ui, "folders-report-path", |ui| {
                    ui.label(folder);
                });
            });
            ui.add_space(page_kit::GAP);
        }
        if let Some(route) = next_step {
            self.go(route);
            return;
        }
        let mut choice = None;
        let mut check = None;
        let mut force = None;
        let mut set_role = None;
        let mut role_choice = self.library_folders.role_choice.take();
        if page_kit::action_bar(ui, "Add New Folder", &[]) == Some(0) && !busy {
            choice = Some(None);
        }
        ui.add_space(page_kit::GAP);
        page_kit::section_title(ui, "Your folders");
        if self.library_folders.folders.is_empty() && self.library_folders.loaded {
            ui.label("No game folders yet. Choose Add New Folder to say where your games are.");
        }
        let folders = self.library_folders.folders.clone();
        page_kit::card_grid(ui, "game-folders", 380.0, folders.len(), |ui, index| {
            let folder = &folders[index];
            let name = folder.path.file_name().map_or_else(
                || folder.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            ui.label(egui::RichText::new(name).size(page_kit::H3).strong());
            ui.label(match folder.games {
                Some(1) => "1 game".to_string(),
                Some(games) => format!("{games} games"),
                None => "Not scanned yet".to_string(),
            });
            ui.horizontal_wrapped(|ui| {
                let (text, tone) = match folder.reach {
                    FolderReach::Available if folder.check_needed.is_some() => {
                        ("Check needed", Chip::Attention)
                    }
                    FolderReach::Available => ("Connected", Chip::Good),
                    FolderReach::NotThere => ("Not connected", Chip::Attention),
                    FolderReach::NotAnswering => ("Not answering", Chip::Problem),
                    FolderReach::NotChecked => ("Not checked", Chip::Neutral),
                };
                page_kit::status_chip(ui, text, tone);
                if folder.last_scan_problem.is_some() && folder.check_needed.is_none() {
                    page_kit::status_chip(ui, "Last scan had a problem", Chip::Problem);
                }
            });
            ui.label(match &folder.last_scan_at {
                Some(when) => format!("Last scanned {}", friendly_time(when)),
                None => "Never scanned".to_string(),
            });
            if let Some(reason) = folder.check_needed {
                ui.label(reason.scan_stopped_text());
                if crate::ui::components::action_button(
                    ui,
                    crate::catalogue_health_ui::CHECK_FOLDER,
                    crate::ui::components::ActionStyle::Primary,
                    !busy,
                )
                .clicked()
                {
                    check = Some(folder.path.clone());
                }
            }
            if let Some(role) = role_chooser(ui, folder, &mut role_choice, busy) {
                set_role = Some((folder.path.clone(), role));
            }
            let can = !busy
                && matches!(folder.reach, FolderReach::Available)
                && folder.role.may_enter_game_scan();
            if folder.check_needed.is_none()
                && ui
                    .add_enabled(can, egui::Button::new("Rescan this folder"))
                    .on_disabled_hover_text(if busy {
                        "Another scan is running"
                    } else if !folder.role.may_enter_game_scan() {
                        "You said this folder holds no games"
                    } else {
                        "This folder cannot be reached right now"
                    })
                    .clicked()
            {
                choice = Some(Some(folder.path.clone()));
            }
            if ui
                .small_button("Clean up old entries…")
                .on_hover_text(
                    "EmuWiz's entries for games no longer in this folder, and its empty folders",
                )
                .clicked()
            {
                super::cleanup_folders_ui::open_for(ui.ctx(), Some(folder.path.clone()));
            }
            if folder.check_needed.is_none() {
                egui::CollapsingHeader::new("Force rescan")
                    .id_salt(("force-rescan", index))
                    .show(ui, |ui| {
                        if let Some(path) = force_rescan_choice(ui, &folder.path, can) {
                            force = Some(path);
                        }
                    });
            }
            page_kit::advanced_section(ui, ("folder-details", index), |ui| {
                ui.label(folder.path.display().to_string());
                if let Some(problem) = &folder.last_scan_problem {
                    ui.label(format!("The last scan reported: {problem}"));
                }
                if let FolderReach::NotThere = folder.reach {
                    ui.label("Plug in the drive or check that the folder is still there.");
                }
            });
        });
        self.library_folders.role_choice = role_choice;
        if let Some((folder, role)) = set_role {
            self.start_library_folders(FolderAction::SetRole(folder, role));
        }
        if let Some(folder) = check {
            self.check_folder_drive(ui.ctx(), folder);
        }
        match choice {
            Some(None) => self.quick_target(QuickTarget::AddFolder),
            Some(Some(path)) => self.start_library_folders(FolderAction::Rescan(vec![path])),
            None => {}
        }
        if let Some(path) = force {
            self.start_library_folders(FolderAction::ForceRescan(vec![path]));
        }
    }
}

/// "This folder holds: Games". Another choice says what it means and is saved
/// only by its own button; returns the choice to save.
fn role_chooser(
    ui: &mut egui::Ui,
    folder: &FolderOverview,
    choice: &mut Option<(PathBuf, SourceRole)>,
    busy: bool,
) -> Option<SourceRole> {
    let mut picked = match choice {
        Some((path, role)) if *path == folder.path => *role,
        _ => folder.role,
    };
    let before = picked;
    ui.horizontal_wrapped(|ui| {
        ui.label("This folder holds");
        egui::ComboBox::from_id_salt(("folder-holds", &folder.path))
            .selected_text(picked.label())
            .show_ui(ui, |ui| {
                for role in crate::sources_page::source_role_choices() {
                    // "Unknown" is a state, not an answer to give.
                    if role != SourceRole::Unknown || folder.role == role {
                        ui.selectable_value(&mut picked, role, role.label());
                    }
                }
            });
    });
    if picked != before {
        *choice = (picked != folder.role).then(|| (folder.path.clone(), picked));
    }
    if picked == folder.role {
        return None;
    }
    ui.label(crate::sources_page::source_role_explanation(picked));
    if folder.role.may_enter_game_scan() && !picked.may_enter_game_scan() {
        ui.label(
            "Scans will no longer look for games here. Games already in your library from this folder stay there, and no file is touched.",
        );
    }
    let mut save = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!busy, egui::Button::new("Save this choice"))
            .clicked()
        {
            save = Some(picked);
            *choice = None;
        }
        if ui.button("Keep as it was").clicked() {
            *choice = None;
        }
    });
    save
}

/// A saved time (`2026-12-22T04:57:07Z`) as a person reads it, without the
/// machine's `T` and `Z`. Anything in another shape is shown as it is.
fn friendly_time(saved: &str) -> String {
    match saved.split_once('T') {
        Some((date, time)) if date.len() == 10 && time.len() >= 5 => {
            format!("{date} {} (UTC)", &time[..5])
        }
        _ => saved.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_chosen_while_the_list_is_being_read_is_added_afterwards() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.library_folders.job = Some(u64::MAX);
        app.add_folder("/nowhere/games".into());
        assert_eq!(app.library_folders.job, Some(u64::MAX));
        assert!(app.library_folders.add_next.is_some());
        app.finish_library_folders(Ok(LibraryFolders::default()));
        assert!(app.library_folders.add_next.is_none());
        assert!(app.library_folders.job.is_some_and(|job| job != u64::MAX));
    }

    /// The page may read beside a scan: what it read before the scan was saved
    /// ("Not scanned yet") must not stay.
    #[test]
    fn the_folders_are_read_again_when_the_library_changed() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        let (requests, taken) = std::sync::mpsc::channel();
        let (answers, events) = std::sync::mpsc::channel();
        app.backend = crate::gui_v2::backend::Backend::with_channels(requests, events);
        let read = || Ok(LibraryFolders::default());
        let library_arrives = |app: &mut App| {
            let library = app.library.clone();
            answers
                .send(crate::gui_v2::backend::Event::Finished {
                    id: u64::MAX - 7,
                    outcome: Ok(crate::gui_v2::backend::Payload::Library(library)),
                })
                .unwrap();
            app.poll(&context);
        };
        // The library changes after the page was read ...
        app.start_library_folders(FolderAction::Load);
        app.finish_library_folders(read());
        assert!(app.library_folders.loaded);
        library_arrives(&mut app);
        assert!(!app.library_folders.loaded);
        // ... and while it is being read.
        app.start_library_folders(FolderAction::Load);
        library_arrives(&mut app);
        app.finish_library_folders(read());
        assert!(!app.library_folders.loaded);
        app.start_library_folders(FolderAction::Load);
        app.finish_library_folders(read());
        assert!(app.library_folders.loaded);
        // What a person asked for and failed stays said.
        app.start_library_folders(FolderAction::Rescan(vec!["/a".into()]));
        app.finish_library_folders(Err("not connected".into()));
        app.start_library_folders(FolderAction::Load);
        app.finish_library_folders(read());
        assert_eq!(app.library_folders.error.as_deref(), Some("not connected"));
        drop(taken);
    }

    #[test]
    fn only_the_accepted_folder_is_searched_and_never_an_empty_drive() {
        let folder = PathBuf::from("/nowhere/games");
        assert!(matches!(
            accepted_action(folder.clone(), true),
            FolderAction::Rescan(folders) if folders == [folder.clone()]
        ));
        assert!(matches!(accepted_action(folder, false), FolderAction::Load));
    }

    #[test]
    fn an_accepted_folder_takes_only_its_own_message_away() {
        let warning = |folders: &[&str]| {
            crate::gui_v2::backend::scan_warning_text(&archivefs_core::ScanPersistSummary {
                folder_errors: folders
                    .iter()
                    .map(|folder| (PathBuf::from(folder), "on another drive".to_string()))
                    .collect(),
                ..Default::default()
            })
            .unwrap()
        };
        let games = Path::new("/nowhere/games");
        let one = warning(&["/nowhere/games"]);
        assert!(only_about(&one, games));
        assert!(!only_about(&one, Path::new("/nowhere/other")));
        assert!(!only_about(&one, Path::new("/nowhere/game")));
        assert!(!only_about(&warning(&["/nowhere/games", "/b"]), games));
        assert!(!only_about(&format!("{one}\n\nAnother problem"), games));
    }

    /// The choice says what it means and that nothing is lost, and only its own
    /// button saves it.
    #[test]
    fn a_folders_purpose_is_explained_before_it_is_saved() {
        use crate::gui_v2::tests::{frame, text};
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.router.current = Route::LibraryFolders;
        app.library_folders.loaded = true;
        let folder = FolderOverview {
            path: "/nowhere/bios".into(),
            enabled: true,
            games: Some(3),
            unidentified: 0,
            reach: FolderReach::Available,
            last_scan_at: None,
            last_scan_problem: None,
            check_needed: None,
            role: SourceRole::Games,
        };
        app.library_folders.folders = vec![folder.clone()];
        frame(&context, &mut app, [1280.0, 1600.0]);
        let shown = text(&frame(&context, &mut app, [1280.0, 1600.0]));
        let has = |shown: &[String], part: &str| shown.iter().any(|line| line.contains(part));
        assert!(has(&shown, "This folder holds"), "{shown:?}");
        assert!(!has(&shown, "Save this choice"));
        app.library_folders.role_choice = Some((folder.path.clone(), SourceRole::BiosFirmware));
        frame(&context, &mut app, [1280.0, 1600.0]);
        let shown = text(&frame(&context, &mut app, [1280.0, 1600.0]));
        assert!(has(&shown, "Save this choice"), "{shown:?}");
        assert!(has(&shown, "stay there, and no file is touched"));
        assert_eq!(app.library_folders.folders[0].role, SourceRole::Games);
    }

    #[test]
    fn a_folder_on_another_drive_says_so_and_leads_to_its_check() {
        use crate::gui_v2::tests::{frame, text};
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.router.current = Route::LibraryFolders;
        app.library_folders.loaded = true;
        let mut folder = FolderOverview {
            path: "/nowhere/games".into(),
            enabled: true,
            games: Some(3),
            unidentified: 0,
            reach: FolderReach::Available,
            last_scan_at: None,
            last_scan_problem: None,
            check_needed: Some(archivefs_core::catalogue_health::RebindReason::BackingChanged),
            role: SourceRole::Games,
        };
        app.library_folders.folders = vec![folder.clone()];
        frame(&context, &mut app, [1280.0, 1600.0]);
        let shown = text(&frame(&context, &mut app, [1280.0, 1600.0]));
        let has = |shown: &[String], part: &str| shown.iter().any(|line| line.contains(part));
        assert!(has(&shown, "now on a different drive"), "{shown:?}");
        assert!(has(&shown, crate::catalogue_health_ui::CHECK_FOLDER));
        assert!(!has(&shown, "Connected"));
        assert!(!has(&shown, "Rescan this folder"));

        folder.check_needed = None;
        app.library_folders.folders = vec![folder];
        let shown = text(&frame(&context, &mut app, [1280.0, 1600.0]));
        assert!(has(&shown, "Connected"));
        assert!(!has(&shown, crate::catalogue_health_ui::CHECK_FOLDER));
    }

    /// The owner's "Force rescan": for the whole folder, one game or one
    /// archive, on the scanning page; a folder not reached offers none of it.
    #[test]
    fn a_forced_rescan_is_offered_for_the_folder_a_game_and_an_archive() {
        use crate::gui_v2::tests::{frame, text};
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.router.current = Route::LibraryFolders;
        app.library_folders.loaded = true;
        app.library_folders.folders = vec![FolderOverview {
            path: "/nowhere/games".into(),
            enabled: true,
            games: Some(3),
            unidentified: 0,
            reach: FolderReach::Available,
            last_scan_at: None,
            last_scan_problem: None,
            check_needed: None,
            role: SourceRole::Games,
        }];
        frame(&context, &mut app, [1280.0, 1600.0]);
        let shown = text(&frame(&context, &mut app, [1280.0, 1600.0]));
        assert!(shown.iter().any(|line| line == "Force rescan"), "{shown:?}");
        let context = egui::Context::default();
        let mut words = Vec::new();
        for _ in 0..2 {
            let output = context.run(Default::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let asked = force_rescan_choice(ui, Path::new("/nowhere/games"), true);
                    assert_eq!(asked, None, "only when pressed");
                });
            });
            words = text(&output);
        }
        for part in ["This whole folder", "One game", "One archive or folder"] {
            assert!(words.iter().any(|line| line.contains(part)), "{words:?}");
        }
    }

    #[test]
    fn a_forced_rescan_of_one_game_reads_that_game_and_waits_for_a_running_scan() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.load_job = None;
        app.library = std::sync::Arc::new(crate::gui_v2::library::Library::new(vec![
            crate::gui_v2::tests::archive(1, "Mario", Some("SNES")),
        ]));
        let game = app.library.games[0].archive.id;
        app.load_job = Some(1);
        app.force_rescan_game(game);
        assert!(app.library_folders.job.is_none(), "a scan is running");
        app.load_job = None;
        app.force_rescan_game(-1);
        assert!(app.library_folders.job.is_none(), "no such game");
        app.force_rescan_game(game);
        assert!(app.library_folders.job.is_some());
        assert_eq!(app.router.current, Route::LibraryFolders);
    }

    /// A press while the library is still loading is kept, not lost.
    #[test]
    fn search_for_games_pressed_while_the_library_loads_starts_afterwards() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.load_job = Some(1);
        app.quick_target(QuickTarget::Rescan);
        assert_eq!(app.router.current, Route::LibraryFolders);
        assert_eq!((app.load_job, app.scan_job), (Some(1), None));
        assert!(!app.start_waiting_search(), "the library is still loading");
        app.library_folders.loaded = true;
        let output = context.run(Default::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| app.library_folders_page(ui));
        });
        let shown = crate::gui_v2::tests::text(&output);
        assert!(shown.iter().any(|line| line.contains(SEARCH_WAITS)));

        app.load_job = None;
        assert!(app.start_waiting_search());
        let search = app.scan_job;
        assert!(search.is_some() && app.load_job == search);

        // Pressed again during the search: no second one follows it.
        app.quick_target(QuickTarget::Rescan);
        (app.load_job, app.scan_job) = (None, None);
        assert!(!app.start_waiting_search());
    }

    /// One Escape closes the check of a folder and nothing more; the next one
    /// is Back again.
    #[test]
    fn escape_closes_the_folder_check_and_stays_on_the_page() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.go(Route::BrowsePlay);
        app.go(Route::LibraryFolders);
        app.library_folders.loaded = true;
        let show = |app: &mut App, escape: bool| {
            let events = if escape {
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            } else {
                Vec::new()
            };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 720.0),
                )),
                events,
                ..Default::default()
            };
            let _ = context.run(input, |context| app.show_with_shortcuts(context));
        };
        show(&mut app, false);
        app.check_folder_drive(&context, "/nowhere/games".into());
        for _ in 0..3 {
            show(&mut app, false);
        }
        assert!(app.library_folders.checking.is_some());
        show(&mut app, true);
        show(&mut app, false);
        assert!(app.library_folders.checking.is_none(), "still open");
        assert_eq!(app.router.current, Route::LibraryFolders);
        show(&mut app, true);
        assert_eq!(app.router.current, Route::BrowsePlay);
    }

    /// The list is read again when a search of all folders ends. What a person
    /// asked for and failed stays said.
    #[test]
    fn reading_the_list_after_a_search_keeps_the_persons_error() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.router.current = Route::LibraryFolders;
        app.start_library_folders(FolderAction::Rescan(vec!["/a".into()]));
        app.finish_library_folders(Err("not connected".into()));
        app.library_folders.loaded = true;
        app.library_folders.stale = true;
        app.load_job = None;
        crate::gui_v2::tests::frame(&context, &mut app, [1280.0, 720.0]);
        assert!(app.library_folders.job.is_some(), "the list is read again");
        assert!(!app.library_folders.stale);
        assert_eq!(app.library_folders.error.as_deref(), Some("not connected"));
    }

    #[test]
    fn several_folders_are_scanned_in_turn_into_one_report_and_a_failure_is_named() {
        let folders: Vec<PathBuf> = ["/a", "/b", "/c"].map(PathBuf::from).into();
        let mut scanned = Vec::new();
        let report = rescan_each(&folders, &mut |folder| {
            scanned.push(folder.to_path_buf());
            if folder == Path::new("/b") {
                return Err("not connected".into());
            }
            Ok(RescanReport {
                found: 10,
                new: 4,
                ..RescanReport::default()
            })
        })
        .unwrap();
        assert_eq!(scanned, folders);
        assert_eq!((report.found, report.new), (20, 8));
        assert_eq!(
            report.folders_not_read,
            [(PathBuf::from("/b"), "not connected".to_string())]
        );
        let none = rescan_each(&folders, &mut |_| Err("not connected".into()));
        assert_eq!(none.unwrap_err(), "not connected");
    }
}

#[cfg(test)]
mod friendly_time_tests {
    use super::friendly_time;

    #[test]
    fn a_saved_time_reads_like_a_time_and_odd_text_is_left_alone() {
        assert_eq!(
            friendly_time("2026-12-22T04:57:07Z"),
            "2026-12-22 04:57 (UTC)"
        );
        assert_eq!(friendly_time("yesterday"), "yesterday");
    }
}

#[cfg(test)]
mod next_step_tests {
    use super::{counted_once, detect_systems_is_main_step};

    #[test]
    fn the_count_is_taken_again_when_the_library_is_reloaded_with_the_same_number_of_games() {
        let mut cache = None;
        // 10 games, 4 without a system.
        assert_eq!(counted_once(&mut cache, 7, || 4), 4);
        // Redraws of the same library never count again.
        assert_eq!(
            counted_once(&mut cache, 7, || panic!("counted on a redraw")),
            4
        );
        // Detect Systems placed them; the library reloaded (still 10 games).
        let after = counted_once(&mut cache, 8, || 0);
        assert_eq!(after, 0);
        assert!(!detect_systems_is_main_step(true, after));
    }

    #[test]
    fn detect_systems_leads_when_games_have_no_system() {
        assert!(detect_systems_is_main_step(true, 3));
        // Not read yet: do not claim everything is placed.
        assert!(detect_systems_is_main_step(false, 0));
    }

    #[test]
    fn the_game_library_leads_when_every_game_has_a_system() {
        assert!(!detect_systems_is_main_step(true, 0));
    }
}

/// How many left-out files are listed at first, and per "Show more".
const LEFT_OUT_PAGE: usize = 200;

/// Which files were left out and why, behind the count. The list is what this
/// scan kept in memory; without it the number says to scan again.
fn show_left_out(ui: &mut egui::Ui, report: &archivefs_core::library_actions::RescanReport) {
    if report.skipped <= 0 && report.left_out.is_empty() {
        return;
    }
    if report.left_out.is_empty() {
        ui.weak("Scan again to see which files were left out and why.");
        return;
    }
    let shown_id = ui.id().with("left_out_shown");
    let mut shown: usize = ui
        .data_mut(|data| data.get_temp(shown_id))
        .unwrap_or(LEFT_OUT_PAGE);
    egui::CollapsingHeader::new(format!(
        "Which files were left out ({})",
        report.left_out.len()
    ))
    .id_salt("left_out_files")
    .show(ui, |ui| {
        for file in report.left_out.iter().take(shown) {
            let name = file
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let folder = file
                .path
                .parent()
                .map_or_else(String::new, |folder| folder.display().to_string());
            ui.add(egui::Label::new(format!("{name} \u{b7} {folder}: {}", file.reason)).wrap());
        }
        if report.left_out.len() > shown && ui.button("Show more").clicked() {
            shown += LEFT_OUT_PAGE;
        }
        if report.skipped > report.left_out.len() as i64 {
            ui.weak(format!(
                "{} more were left out and are not listed.",
                report.skipped - report.left_out.len() as i64
            ));
        }
    });
    ui.data_mut(|data| data.insert_temp(shown_id, shown));
}

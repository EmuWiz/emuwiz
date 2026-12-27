//! Blue page listing PS3 titles RPCS3 already has installed, with Play.
//!
//! Read-only over RPCS3: the page lists what each RPCS3 profile (native,
//! Flatpak, or a folder RPCS3's own settings name) has installed and starts
//! one title with RPCS3's own command. EmuWiz never installs, moves, renames
//! or deletes anything there. Every read (profiles, `PARAM.SFO`, package
//! headers of Library rows, the re-check before Play) runs on a background
//! worker; this thread only draws and starts the prepared command.
//!
//! A title the Library already has as a package is the same game: it is
//! marked "In your Library" and opens that entry, never listed as a second
//! game. The name shown is the title's own metadata, for display only.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use archivefs_core::InstalledCheck;
use archivefs_core::launch::installed_game::InstalledGameIdentity;
use archivefs_core::launch::process_spawn::{
    PreparedProcessCommand, WatchedProcess, spawn_watched_process,
};
use archivefs_core::launch::rpcs3_installed::{
    InstalledPs3Kind, Ps3InstalledEntry, Rpcs3HddLocation, Rpcs3InstalledProfile,
    Rpcs3InstalledScan, installed_ps3_entry_play_command, join_installed_with_library,
    rpcs3_dev_flash_location, scan_rpcs3_installed,
};
use archivefs_core::patch_manager::Rpcs3ProfileDiscoveryRoots;
use eframe::egui::{self, RichText};

use super::super::App;
use super::super::library::{Game, Library};
use super::super::routes::Route;
use super::super::routes::Section;

/// The most Library package rows whose headers one refresh reads.
const MAX_PACKAGE_ROWS: usize = 4000;

/// A PS3 package row of the Library, as the join needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) struct LibraryRow {
    pub id: i64,
    pub title: String,
    pub path: PathBuf,
    pub size: Option<u64>,
    pub modified: Option<i64>,
}

type HeaderKey = (PathBuf, Option<u64>, Option<i64>);
/// Title IDs already read from package headers this session, by the row's
/// path, size and modification time. Nothing is stored on disk.
type HeaderCache = Arc<Mutex<HashMap<HeaderKey, String>>>;

pub(in crate::gui_v2) struct Loaded {
    scan: Rpcs3InstalledScan,
    library: BTreeMap<String, Vec<LibraryRow>>,
}

#[derive(Default)]
enum Scan {
    #[default]
    NotStarted,
    Scanning(Receiver<Result<Loaded, String>>),
    Ready(Loaded),
    Failed(String),
}

#[derive(Default)]
pub(in crate::gui_v2) struct State {
    scan: Scan,
    headers: HeaderCache,
    /// The title being checked again before RPCS3 is started.
    preparing: Option<(String, Receiver<Result<PreparedProcessCommand, String>>)>,
    /// RPCS3 started by Play; only watched, never signalled.
    playing: Option<(String, Box<WatchedProcess>)>,
    message: Option<String>,
    /// "Remove <title> from EmuWiz?" waiting for an answer.
    confirm_remove: Option<(InstalledGameIdentity, String)>,
    /// A "Remove from EmuWiz" or "Show again" being written to EmuWiz's own
    /// library database on a worker.
    changing: Option<Receiver<Result<(), String>>>,
    /// The Library should be read again (an entry was hidden or shown).
    reload: bool,
    /// Library package rows (key) that are the same game as a shown
    /// installed entry (value): same title ID in the package's own header.
    twins: Arc<HashMap<i64, i64>>,
    /// The Library those were worked out for, and the work in progress.
    twins_for: usize,
    twin_check: Option<Receiver<HashMap<i64, i64>>>,
}

/// The PS3 package rows of the Library.
fn package_rows(library: &Library) -> Vec<LibraryRow> {
    library
        .games
        .iter()
        .filter(|game| {
            game.platform == "PS3"
                && crate::launch_readiness_page::ps3_package::is_package(
                    &game.archive.absolute_path,
                )
        })
        .map(|game| LibraryRow {
            id: game.archive.id,
            title: game.title.clone(),
            path: game.archive.absolute_path.clone(),
            size: game.archive.size_bytes,
            modified: game.archive.modified_time_unix_seconds,
        })
        .collect()
}

/// Library package rows by the title ID each states in its own header.
/// `read` reads one header; a row read before (same path, size and time) is
/// not read again. A row that cannot be read now is simply not matched, and
/// is tried again next time.
fn library_by_title(
    rows: &[LibraryRow],
    cache: &HeaderCache,
    read: impl Fn(&Path) -> Option<String>,
) -> BTreeMap<String, Vec<LibraryRow>> {
    let mut by_title: BTreeMap<String, Vec<LibraryRow>> = BTreeMap::new();
    for row in rows.iter().take(MAX_PACKAGE_ROWS) {
        let key = (row.path.clone(), row.size, row.modified);
        let known = cache.lock().ok().and_then(|cache| cache.get(&key).cloned());
        let title_id = known.or_else(|| {
            let found = read(&row.path)?;
            if let Ok(mut cache) = cache.lock() {
                cache.insert(key, found.clone());
            }
            Some(found)
        });
        if let Some(title_id) = title_id {
            by_title.entry(title_id).or_default().push(row.clone());
        }
    }
    by_title
}

impl State {
    fn start(&mut self, context: &egui::Context, rows: Vec<LibraryRow>) {
        let (sender, receiver) = mpsc::channel();
        self.scan = Scan::Scanning(receiver);
        let headers = self.headers.clone();
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = Rpcs3ProfileDiscoveryRoots::from_environment()
                .map_err(|error| error.to_string())
                .map(|roots| {
                    let scan = scan_rpcs3_installed(&roots);
                    // Package headers are read only when something is
                    // installed to match them against.
                    let anything = scan
                        .profiles
                        .iter()
                        .any(|profile| !profile.inventory.titles.is_empty());
                    let library = if anything {
                        library_by_title(
                            &rows,
                            &headers,
                            crate::launch_readiness_page::ps3_package::package_title_id,
                        )
                    } else {
                        BTreeMap::new()
                    };
                    Loaded { scan, library }
                });
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn poll(&mut self) {
        if let Scan::Scanning(receiver) = &self.scan {
            match receiver.try_recv() {
                Ok(Ok(loaded)) => self.scan = Scan::Ready(loaded),
                Ok(Err(error)) => self.scan = Scan::Failed(error),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.scan = Scan::Failed("the RPCS3 check stopped unexpectedly".into());
                }
            }
        }
        if let Some(receiver) = self.changing.take() {
            match receiver.try_recv() {
                Ok(Ok(())) => self.reload = true,
                Ok(Err(error)) => {
                    self.message = Some(format!("EmuWiz could not save that: {error}"));
                }
                Err(TryRecvError::Empty) => self.changing = Some(receiver),
                Err(TryRecvError::Disconnected) => {
                    self.message = Some("EmuWiz could not save that.".into());
                }
            }
        }
        if let Some((title_id, receiver)) = self.preparing.take() {
            match receiver.try_recv() {
                Ok(Ok(command)) => match spawn_watched_process(&command) {
                    Ok(process) => {
                        self.message = None;
                        self.playing = Some((title_id, Box::new(process)));
                    }
                    Err(error) => {
                        self.message = Some(format!("RPCS3 could not be started: {error}"));
                    }
                },
                Ok(Err(reason)) => self.message = Some(format!("Not started: {reason}")),
                Err(TryRecvError::Empty) => self.preparing = Some((title_id, receiver)),
                Err(TryRecvError::Disconnected) => {
                    self.message = Some("Not started: the check stopped unexpectedly".into());
                }
            }
        }
        let ended = self
            .playing
            .as_mut()
            .and_then(|(_, process)| process.poll().map(ended_message));
        if let Some(message) = ended {
            if message.is_some() {
                self.message = message;
            }
            self.playing = None;
        }
    }

    fn busy(&self) -> bool {
        self.preparing.is_some() || self.playing.is_some()
    }

    /// The RPCS3 profile whose game folder holds `install_folder`, once the
    /// check has finished.
    fn profile_of(&self, install_folder: &Path) -> Option<&Rpcs3InstalledProfile> {
        let Scan::Ready(loaded) = &self.scan else {
            return None;
        };
        let game_folder = install_folder.parent()?;
        loaded.scan.profiles.iter().find(|profile| {
            profile
                .dev_hdd0
                .as_deref()
                .is_some_and(|dev_hdd0| dev_hdd0.join("game") == game_folder)
        })
    }

    /// The Library's package rows for one title ID, once the check has
    /// finished.
    fn packages_of(&self, title_id: &str) -> &[LibraryRow] {
        match &self.scan {
            Scan::Ready(loaded) => loaded
                .library
                .get(title_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            _ => &[],
        }
    }

    /// Writes "Remove from EmuWiz" (`hidden`) or "Show again" for one
    /// installed game to EmuWiz's own library database, on a worker.
    /// Nothing in RPCS3 is touched.
    fn set_hidden(
        &mut self,
        context: &egui::Context,
        identity: InstalledGameIdentity,
        hidden: bool,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.changing = Some(receiver);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = archivefs_core::default_database_path()
                .and_then(archivefs_core::Database::open_existing)
                .and_then(|mut database| database.set_installed_game_hidden(&identity, hidden))
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    /// True once after an entry was hidden or shown: read the Library again.
    fn take_reload(&mut self) -> bool {
        std::mem::take(&mut self.reload)
    }

    /// Checks the title again on a worker and prepares RPCS3's command; the
    /// result is picked up by [`Self::poll`].
    fn play(&mut self, context: &egui::Context, profile: &Rpcs3InstalledProfile, title_id: &str) {
        let (Ok(binding), Some(dev_hdd0)) = (&profile.binding, &profile.dev_hdd0) else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.preparing = Some((title_id.to_string(), receiver));
        self.message = None;
        let (binding, dev_hdd0, title_id) =
            (binding.clone(), dev_hdd0.clone(), title_id.to_string());
        let configuration = profile.configuration_path.clone();
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(match firmware_missing_guidance(&configuration) {
                Some(guidance) => Err(guidance),
                None => installed_ps3_entry_play_command(&binding, &dev_hdd0, &title_id),
            });
            context.request_repaint();
        });
    }
}

/// Where Sony publishes the PS3 system software RPCS3 needs. EmuWiz never
/// downloads or installs it.
pub(crate) const PS3_FIRMWARE_URL: &str =
    "https://www.playstation.com/en-us/support/hardware/ps3/system-software/";

/// The plain guidance when this RPCS3 profile has no PS3 system software
/// (firmware): RPCS3 cannot start any game without it, and its own error
/// window is all a first-time player would otherwise see. `None` when the
/// profile has it, or when its `vfs.yml` names a place EmuWiz cannot work out:
/// RPCS3 then decides for itself. Reads only; nothing is installed.
fn firmware_missing_guidance(configuration: &Path) -> Option<String> {
    let folder = match rpcs3_dev_flash_location(configuration) {
        Rpcs3HddLocation::Default(path) | Rpcs3HddLocation::Custom(path) => path,
        Rpcs3HddLocation::Unresolved(_) => return None,
    };
    let installed = std::fs::read_dir(folder)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    (!installed).then(|| {
        format!(
            "RPCS3 has no PlayStation 3 system software yet, so it cannot start any game. Download the official update file (PS3UPDAT.PUP) from {PS3_FIRMWARE_URL}, then in RPCS3 choose File > Install Firmware. EmuWiz never downloads or installs it for you."
        )
    })
}

/// What to tell the player when RPCS3 stops: nothing for a normal exit, and
/// a plain line (with the first line RPCS3 printed) when it stopped with an
/// error, so a start that fails at once is never silent.
fn ended_message(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    let how = match &report.status {
        Ok(status) if status.success() => return None,
        Ok(status) => status.to_string(),
        Err(_) => "its exit could not be read".to_string(),
    };
    let first_line: String = String::from_utf8_lossy(&report.stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().filter(|c| !c.is_control()).take(160).collect())
        .unwrap_or_default();
    Some(if first_line.is_empty() {
        format!("RPCS3 stopped with an error ({how}).")
    } else {
        format!("RPCS3 stopped with an error ({how}): {first_line}")
    })
}

/// What the page should say for a finished check. Pure, for tests.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::gui_v2) enum Guidance {
    Rpcs3Missing,
    NoTitles,
    Titles,
}

pub(in crate::gui_v2) fn guidance(scan: &Rpcs3InstalledScan) -> Guidance {
    if scan.profiles.is_empty() {
        Guidance::Rpcs3Missing
    } else if scan.profiles.iter().all(|profile| {
        profile.inventory.titles.is_empty() && profile.note.is_none() && !profile.inventory.capped
    }) {
        Guidance::NoTitles
    } else {
        Guidance::Titles
    }
}

/// The line under a title: serial, version and what it is.
fn facts_line(entry: &Ps3InstalledEntry<'_, LibraryRow>) -> String {
    let mut facts = vec![entry.title.title_id.clone()];
    if let Some(version) = &entry.title.app_version {
        facts.push(format!("version {version}"));
    }
    facts.push(entry.title.kind.label().to_string());
    facts.join(" · ")
}

enum Clicked {
    Play(String),
    Open(i64),
}

fn show_entry(
    ui: &mut egui::Ui,
    entry: &Ps3InstalledEntry<'_, LibraryRow>,
    can_start: bool,
    busy: bool,
    running: Option<&str>,
) -> Option<Clicked> {
    let mut clicked = None;
    let title = entry.title;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(title.title.as_deref().unwrap_or("(untitled)")).strong());
        ui.small(facts_line(entry));
    });
    match &title.kind {
        InstalledPs3Kind::Game | InstalledPs3Kind::HomebrewApp => {
            ui.horizontal(|ui| {
                if running == Some(title.title_id.as_str()) {
                    ui.spinner();
                    ui.label("RPCS3 is running this game.");
                } else if ui
                    .add_enabled(can_start && !busy, egui::Button::new("Play"))
                    .clicked()
                {
                    clicked = Some(Clicked::Play(title.title_id.clone()));
                }
            });
        }
        InstalledPs3Kind::NotStartable(reason) => {
            ui.label(reason.sentence());
        }
        InstalledPs3Kind::GameData => {
            ui.label(
                "Game data (an update or add-on). The game it belongs to is not installed \
                 here, so there is nothing to start.",
            );
        }
    }
    for data in &entry.data {
        ui.small(format!(
            "Includes game data: {} ({})",
            data.title.as_deref().unwrap_or("update or add-on"),
            data.folder_name()
        ));
    }
    for row in entry.library_rows {
        ui.horizontal_wrapped(|ui| {
            ui.small(format!(
                "In your Library: {} (the same game, not another)",
                row.title
            ));
            if ui.small_button("Open in Library").clicked() {
                clicked = Some(Clicked::Open(row.id));
            }
        });
    }
    ui.separator();
    clicked
}

/// Draws the page. Returns the Library entry to open, when one was chosen.
/// `rows` is asked for the Library's PS3 package rows only when a check
/// starts.
pub(in crate::gui_v2) fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    rows: impl Fn() -> Vec<LibraryRow>,
) -> Option<i64> {
    if matches!(state.scan, Scan::NotStarted) {
        state.start(ui.ctx(), rows());
    }
    state.poll();
    if state.busy() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    }
    ui.label(
        "Games RPCS3 already has installed, whoever installed them. EmuWiz starts RPCS3 with the \
         game you choose; it never installs, moves, renames or deletes anything in RPCS3's \
         folders, and it cannot see whether the game then runs.",
    );
    let scanning = matches!(state.scan, Scan::Scanning(_));
    if ui
        .add_enabled(!scanning, egui::Button::new("Refresh list"))
        .clicked()
    {
        state.start(ui.ctx(), rows());
    }
    if let Some(message) = &state.message {
        ui.label(RichText::new(message).color(ui.visuals().warn_fg_color));
    }
    ui.separator();
    let mut clicked: Option<(usize, Clicked)> = None;
    match &state.scan {
        Scan::NotStarted | Scan::Scanning(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking at what RPCS3 has installed…");
            });
        }
        Scan::Failed(error) => {
            ui.label(format!("RPCS3 could not be checked: {error}"));
        }
        Scan::Ready(loaded) => match guidance(&loaded.scan) {
            Guidance::Rpcs3Missing => {
                ui.label(
                    "RPCS3 was not found. Set it up in Emulator Setup and run it once so it \
                     creates its folders, then refresh.",
                );
            }
            Guidance::NoTitles => {
                ui.label(
                    "RPCS3 was found, but it has no games installed. Install a package from \
                     its Library entry (Install Game) or inside RPCS3 itself, then refresh.",
                );
            }
            Guidance::Titles => {
                let busy = state.busy();
                let running = state.playing.as_ref().map(|(id, _)| id.as_str());
                egui::ScrollArea::vertical()
                    .min_scrolled_height(200.0)
                    .id_salt("v2_rpcs3_installed")
                    .show(ui, |ui| {
                        for (index, profile) in loaded.scan.profiles.iter().enumerate() {
                            ui.push_id(("rpcs3-profile", index), |ui| {
                                if let Some(chosen) =
                                    show_profile(ui, profile, &loaded.library, busy, running)
                                {
                                    clicked = Some((index, chosen));
                                }
                            });
                        }
                    });
            }
        },
    }
    match clicked {
        Some((index, Clicked::Play(title_id))) => {
            let profile = match &state.scan {
                Scan::Ready(loaded) => loaded.scan.profiles.get(index).cloned(),
                _ => None,
            };
            if let Some(profile) = profile {
                state.play(ui.ctx(), &profile, &title_id);
            }
            None
        }
        Some((_, Clicked::Open(id))) => Some(id),
        None => None,
    }
}

fn show_profile(
    ui: &mut egui::Ui,
    profile: &Rpcs3InstalledProfile,
    library: &BTreeMap<String, Vec<LibraryRow>>,
    busy: bool,
    running: Option<&str>,
) -> Option<Clicked> {
    let mut clicked = None;
    ui.heading(profile.label());
    if let Some(dev_hdd0) = &profile.dev_hdd0 {
        ui.small(format!(
            "Installed games folder: {}",
            dev_hdd0.join("game").display()
        ));
    }
    if let Some(note) = &profile.note {
        ui.label(format!("Nothing is listed for this RPCS3: {note}."));
    }
    if let Err(reason) = &profile.binding {
        ui.label(format!(
            "The RPCS3 program for these games could not be found ({reason}), so they are \
             listed but cannot be started from here. Set RPCS3 up in Emulator Setup."
        ));
    }
    let entries = join_installed_with_library(&profile.inventory, library);
    if entries.is_empty() && profile.note.is_none() {
        ui.label("No games are installed here.");
    }
    ui.separator();
    for entry in &entries {
        let chosen = ui
            .push_id(("ps3-title", entry.title.folder_name()), |ui| {
                show_entry(ui, entry, profile.binding.is_ok(), busy, running)
            })
            .inner;
        if chosen.is_some() {
            clicked = chosen;
        }
    }
    if profile.inventory.capped {
        ui.label(
            "This folder holds more entries than EmuWiz lists at once; the list above is not \
             complete.",
        );
    }
    if !profile.inventory.skipped.is_empty() {
        ui.collapsing(
            format!(
                "{} folders were not listed",
                profile.inventory.skipped.len()
            ),
            |ui| {
                for line in &profile.inventory.skipped {
                    ui.small(line);
                }
            },
        );
    }
    clicked
}

/// The package rows worth reading for the one-card join: those whose file
/// name carries the title ID of an installed game. The name only chooses
/// which headers are read; a row is matched by the title ID its own header
/// states, never by its name. A package named otherwise is matched when the
/// installed-games page reads every header.
pub(in crate::gui_v2) fn twin_candidates(
    rows: Vec<LibraryRow>,
    installed: &HashMap<String, i64>,
) -> Vec<LibraryRow> {
    rows.into_iter()
        .filter(|row| {
            let name = row
                .path
                .file_name()
                .map(|name| name.to_string_lossy().to_uppercase())
                .unwrap_or_default();
            installed
                .keys()
                .any(|title_id| name.contains(title_id.as_str()))
        })
        .take(MAX_PACKAGE_ROWS)
        .collect()
}

/// The candidate rows whose header states an installed title ID, each with
/// the installed entry it belongs to.
pub(in crate::gui_v2) fn package_twins(
    candidates: &[LibraryRow],
    installed: &HashMap<String, i64>,
    cache: &HeaderCache,
    read: impl Fn(&Path) -> Option<String>,
) -> HashMap<i64, i64> {
    library_by_title(candidates, cache, read)
        .into_iter()
        .filter_map(|(title_id, rows)| Some((*installed.get(&title_id)?, rows)))
        .flat_map(|(entry, rows)| rows.into_iter().map(move |row| (row.id, entry)))
        .collect()
}

/// The line under an installed game's actions: why it has no file tools.
pub(in crate::gui_v2) const NOT_ORGANISED: &str =
    "This game is installed in RPCS3. EmuWiz does not move or rename installed games.";
pub(in crate::gui_v2) const REMOVE_FROM_EMUWIZ: &str = "Remove from EmuWiz";
/// The body of the "Remove <title> from EmuWiz?" question.
pub(in crate::gui_v2) const REMOVE_BODY: &str = "The game stays installed in RPCS3 and its saves \
     are not touched. EmuWiz just stops showing it. It comes back if you choose Show hidden \
     installed games.";
pub(in crate::gui_v2) const HIDDEN_HEADING: &str = "Hidden installed games";
pub(in crate::gui_v2) const SHOW_AGAIN: &str = "Show again";

/// The title of the question asked before an entry is hidden.
pub(in crate::gui_v2) fn remove_title(title: &str) -> String {
    format!("Remove {title} from EmuWiz?")
}

/// Whether Play can be offered for an installed game, or why not. Pure.
pub(in crate::gui_v2) fn play_offer(
    check: InstalledCheck,
    scanned: bool,
    profile: Option<&Rpcs3InstalledProfile>,
) -> Result<(), String> {
    match check {
        InstalledCheck::Installed => {}
        InstalledCheck::CouldNotBeChecked => {
            return Err(
                "RPCS3's game folder could not be read just now, so EmuWiz cannot tell whether \
                 this game is still installed. Connect its storage, then refresh."
                    .into(),
            );
        }
        InstalledCheck::NotInstalled => {
            return Err("RPCS3 no longer has this game installed.".into());
        }
    }
    if !scanned {
        return Err("Checking RPCS3…".into());
    }
    match profile {
        None => Err("EmuWiz could not find the RPCS3 this game is installed in.".into()),
        Some(profile) => profile.binding.as_ref().map(|_| ()).map_err(Clone::clone),
    }
}

/// What a card or page needs to offer Play for one installed game.
pub(in crate::gui_v2) struct InstalledPlay {
    /// Play can be offered, or the plain reason it cannot.
    pub offer: Result<(), String>,
    /// No other installed game is being started or is running.
    pub idle: bool,
    /// RPCS3 was started with this game and is still running.
    pub playing: bool,
    /// What went wrong the last time Play was pressed.
    pub message: Option<String>,
    /// The game is installed and readable, but no RPCS3 EmuWiz can launch
    /// it with was found: the way out is Emulator Setup.
    pub rpcs3_missing: bool,
}

/// What to do when an installed game's own RPCS3 was not found. EmuWiz
/// never starts the game with a different RPCS3 profile: its saves and
/// trophies would end up somewhere else.
pub(in crate::gui_v2) const RPCS3_MISSING_GUIDANCE: &str = "Install RPCS3 or choose its \
     program in Emulator Setup, then this game can start. EmuWiz will not start it with a \
     different RPCS3 profile, because its saves and trophies would end up in another place.";
pub(in crate::gui_v2) const SET_UP_RPCS3: &str = "Set up RPCS3";

impl App {
    /// Keeps the check of RPCS3 going (on a worker) and says whether Play
    /// can be offered for the installed game `id`. `None` when the Library
    /// has no such installed game. Reads nothing of the installation here.
    pub(in crate::gui_v2) fn installed_play_state(
        &mut self,
        context: &egui::Context,
        id: i64,
    ) -> Option<InstalledPlay> {
        let library = self.library.clone();
        let row = library.installed.get(&id)?;
        let state = &mut self.tools.rpcs3_installed;
        if matches!(state.scan, Scan::NotStarted) {
            state.start(context, package_rows(&library));
        }
        state.poll();
        if state.busy() || state.changing.is_some() || matches!(state.scan, Scan::Scanning(_)) {
            context.request_repaint_after(std::time::Duration::from_millis(500));
        }
        let scanned = matches!(state.scan, Scan::Ready(_) | Scan::Failed(_));
        let profile = state.profile_of(&row.install_folder);
        Some(InstalledPlay {
            offer: play_offer(row.last_check, scanned, profile),
            idle: !state.busy(),
            playing: state
                .playing
                .as_ref()
                .is_some_and(|(title_id, _)| *title_id == row.identity.stable_id),
            message: state.message.clone(),
            rpcs3_missing: scanned
                && row.last_check == InstalledCheck::Installed
                && profile.is_none_or(|profile| profile.binding.is_err()),
        })
    }

    /// Play for the installed game `id`: RPCS3 is asked to start its own
    /// installed game. Does nothing when Play is not on offer.
    pub(in crate::gui_v2) fn installed_play(&mut self, context: &egui::Context, id: i64) {
        let library = self.library.clone();
        let Some(row) = library.installed.get(&id) else {
            return;
        };
        let state = &mut self.tools.rpcs3_installed;
        let scanned = matches!(state.scan, Scan::Ready(_) | Scan::Failed(_));
        let Some(profile) = state.profile_of(&row.install_folder).cloned() else {
            return;
        };
        if state.busy() || play_offer(row.last_check, scanned, Some(&profile)).is_err() {
            return;
        }
        state.play(context, &profile, &row.identity.stable_id);
    }

    /// Keeps the one-card join current: a package of the Library that is
    /// the same game as a shown installed entry is not listed beside it.
    /// Called every frame; the header reads run on a worker, once per
    /// loaded Library, and only for packages named after an installed game.
    pub(in crate::gui_v2) fn installed_twins_poll(&mut self, context: &egui::Context) {
        let library = self.library.clone();
        let key = Arc::as_ptr(&library) as usize;
        let state = &mut self.tools.rpcs3_installed;
        if state.twins_for != key {
            state.twins_for = key;
            state.twin_check = None;
            // Installed entries that are shown, by title ID.
            let installed: HashMap<String, i64> = library
                .installed
                .values()
                .filter(|row| library.by_id.contains_key(&row.archive_id))
                .map(|row| (row.identity.stable_id.clone(), row.archive_id))
                .collect();
            let candidates = twin_candidates(package_rows(&library), &installed);
            if candidates.is_empty() {
                state.twins = Arc::default();
            } else {
                let (sender, receiver) = mpsc::channel();
                state.twin_check = Some(receiver);
                let headers = state.headers.clone();
                let context = context.clone();
                crate::gui_v2::backend::spawn_worker(move || {
                    let _ = sender.send(package_twins(
                        &candidates,
                        &installed,
                        &headers,
                        crate::launch_readiness_page::ps3_package::package_title_id,
                    ));
                    context.request_repaint();
                });
            }
        }
        if let Some(receiver) = state.twin_check.take() {
            match receiver.try_recv() {
                Ok(twins) => state.twins = Arc::new(twins),
                Err(TryRecvError::Empty) => state.twin_check = Some(receiver),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        // The filter carries the join; anything that replaced the filter
        // (saved view restored, filters cleared) gets it back here.
        if *self.filter.installed_twins != *state.twins {
            self.filter.installed_twins = state.twins.clone();
            // List the games again; not a choice of the player's.
            self.filter_generation += 1;
            self.filter_dirty = Some(std::time::Instant::now());
        } else if !Arc::ptr_eq(&self.filter.installed_twins, &state.twins) {
            state.twins = self.filter.installed_twins.clone();
        }
    }

    pub(in crate::gui_v2) fn rpcs3_installed_page(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        let open = show(ui, &mut self.tools.rpcs3_installed, || {
            package_rows(&library)
        });
        // Entries the player removed from EmuWiz, with the way back.
        let hidden: Vec<_> = library
            .installed
            .values()
            .filter(|row| row.hidden)
            .collect();
        if !hidden.is_empty() {
            ui.separator();
            ui.heading(HIDDEN_HEADING);
            ui.label("These games are still installed in RPCS3. EmuWiz is not showing them.");
            let idle = self.tools.rpcs3_installed.changing.is_none();
            let mut sorted = hidden;
            sorted.sort_by(|left, right| left.title.cmp(&right.title));
            for row in sorted {
                ui.horizontal(|ui| {
                    ui.label(format!("{} ({})", row.title, row.identity.stable_id));
                    if ui
                        .add_enabled(idle, egui::Button::new(SHOW_AGAIN))
                        .clicked()
                    {
                        self.tools.rpcs3_installed.set_hidden(
                            ui.ctx(),
                            row.identity.clone(),
                            false,
                        );
                    }
                });
            }
        }
        if self.tools.rpcs3_installed.take_reload() {
            self.load(false);
        }
        if let Some(id) = open {
            self.go(Route::Game(id));
        }
    }

    /// Game details for an installed game. Nothing here reads, checks,
    /// hashes or changes a file of the installation: the only actions are
    /// Play (RPCS3 starts its own installed game), opening the folder,
    /// collections, and "Remove from EmuWiz" (which hides the entry in
    /// EmuWiz's own database and leaves RPCS3 alone).
    pub(in crate::gui_v2) fn installed_game_detail(&mut self, ui: &mut egui::Ui, game: &Game) {
        let id = game.archive.id;
        let library = self.library.clone();
        let Some(row) = library.installed.get(&id) else {
            ui.label("EmuWiz has no record of this installed game. Refresh the game list.");
            return;
        };
        let Some(InstalledPlay {
            offer,
            idle,
            playing,
            message,
            rpcs3_missing,
        }) = self.installed_play_state(ui.ctx(), id)
        else {
            return;
        };
        if self.tools.rpcs3_installed.take_reload() {
            self.load(false);
            self.go(Route::Section(Section::Games));
            return;
        }
        super::super::title_fit::title_label(
            ui,
            &game.title,
            crate::ui::theme::TextRole::PageTitle,
            3,
        );
        ui.label(format!("{} · {}", game.platform, game.installed_status()));
        ui.add_space(crate::ui::theme::SPACE_SM);

        let state = &self.tools.rpcs3_installed;
        let profile = state.profile_of(&row.install_folder).cloned();
        let packages: Vec<LibraryRow> = state.packages_of(&row.identity.stable_id).to_vec();

        let mut open_folder = false;
        ui.horizontal(|ui| {
            let play = ui.add_enabled(
                offer.is_ok() && idle,
                egui::Button::new(RichText::new("Play").strong()).min_size(egui::vec2(180.0, 44.0)),
            );
            if play.clicked() {
                self.installed_play(ui.ctx(), id);
            }
            open_folder = ui.button("Open installation folder").clicked();
        });
        if playing {
            ui.label(super::super::browse_play::INSTALLED_PLAY_STARTED);
        }
        if let Err(reason) = &offer {
            ui.label(RichText::new(reason).color(ui.visuals().warn_fg_color));
        }
        if rpcs3_missing {
            ui.label(RPCS3_MISSING_GUIDANCE);
            if ui.button(SET_UP_RPCS3).clicked() {
                super::super::setup_target::request(ui.ctx(), "RPCS3");
                self.go(Route::Section(Section::Emulators));
            }
        }
        if let Some(message) = &message {
            ui.label(RichText::new(message).color(ui.visuals().warn_fg_color));
        }
        if open_folder {
            let job = self
                .activity
                .queue("Opening the game folder", Route::Game(id), false);
            self.send(
                job,
                crate::gui_v2::backend::Command::OpenFolder(row.install_folder.clone()),
            );
        }
        ui.add_space(crate::ui::theme::SPACE_SM);
        self.collection_message(ui);
        self.game_collection_actions(ui, id, &game.title);
        self.collection_dialogs(ui.ctx());

        ui.add_space(crate::ui::theme::SPACE_SM);
        ui.heading("Where this game is");
        match &profile {
            Some(profile) => ui.label(format!("Installed in RPCS3 ({})", profile.label())),
            None => ui.label("Installed in RPCS3"),
        };
        ui.label(
            RichText::new(row.install_folder.display().to_string())
                .small()
                .color(crate::ui::theme::muted(ui)),
        );
        for package in &packages {
            ui.label(format!("Package file: {}", package.path.display()));
        }
        ui.label(format!("Title ID: {}", row.identity.stable_id));

        ui.add_space(crate::ui::theme::SPACE_SM);
        ui.label(RichText::new(NOT_ORGANISED).color(crate::ui::theme::muted(ui)));
        if ui
            .add_enabled(
                self.tools.rpcs3_installed.changing.is_none(),
                egui::Button::new(REMOVE_FROM_EMUWIZ),
            )
            .clicked()
        {
            self.tools.rpcs3_installed.confirm_remove =
                Some((row.identity.clone(), game.title.clone()));
        }
        if let Some((identity, title)) = self.tools.rpcs3_installed.confirm_remove.clone() {
            let mut answer = None;
            crate::ui::components::centered_window(remove_title(&title))
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(REMOVE_BODY);
                    ui.horizontal(|ui| {
                        if ui.button(REMOVE_FROM_EMUWIZ).clicked() {
                            answer = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            answer = Some(false);
                        }
                    });
                });
            match answer {
                Some(true) => {
                    self.tools.rpcs3_installed.confirm_remove = None;
                    self.tools
                        .rpcs3_installed
                        .set_hidden(ui.ctx(), identity, true);
                }
                Some(false) => self.tools.rpcs3_installed.confirm_remove = None,
                None => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::rpcs3_installed::Ps3InstalledInventory;
    use archivefs_core::patch_manager::Rpcs3InstallationType;
    use std::cell::RefCell;

    #[test]
    fn a_failed_start_is_told_to_the_player_and_a_normal_exit_is_silent() {
        use archivefs_core::launch::process_spawn::ProcessExitReport;
        use std::os::unix::process::ExitStatusExt;
        let report = |code: i32, stderr: &str| ProcessExitReport {
            status: Ok(std::process::ExitStatus::from_raw(code << 8)),
            stderr: stderr.as_bytes().to_vec(),
        };
        assert_eq!(ended_message(&report(0, "")), None);
        let failed = ended_message(&report(1, "\nfuse: device not found\nmore")).unwrap();
        assert!(failed.contains("stopped with an error"), "{failed}");
        assert!(failed.contains("fuse: device not found"), "{failed}");
        assert!(!failed.contains("more"), "only the first line: {failed}");
    }

    #[test]
    fn missing_firmware_is_explained_with_the_official_link_and_present_firmware_is_not() {
        let dir = std::env::temp_dir().join(format!("ps3-fw-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let guidance = firmware_missing_guidance(&dir).expect("no dev_flash");
        assert!(guidance.contains(PS3_FIRMWARE_URL), "{guidance}");
        assert!(guidance.contains("File > Install Firmware"), "{guidance}");
        std::fs::create_dir_all(dir.join("dev_flash/sys")).unwrap();
        assert_eq!(firmware_missing_guidance(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn firmware_is_looked_for_where_rpcs3s_own_vfs_file_says_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("rpcs3");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(elsewhere.join("sys")).unwrap();
        let write = |text: &str| std::fs::write(profile.join("vfs.yml"), text).unwrap();
        // Installed in the folder the file names: Play is not blocked.
        write(&format!("/dev_flash/: {}/\n", elsewhere.display()));
        assert_eq!(firmware_missing_guidance(&profile), None);
        // The named folder is empty: the default folder does not count for it.
        std::fs::create_dir_all(profile.join("dev_flash/sys")).unwrap();
        write(&format!("/dev_flash/: {}/empty/\n", dir.path().display()));
        assert!(firmware_missing_guidance(&profile).is_some());
        // A place EmuWiz cannot work out is left to RPCS3.
        write("/dev_flash/: $(HomeDir)dev_flash/\n");
        assert_eq!(firmware_missing_guidance(&profile), None);
    }

    fn profile(inventory: Ps3InstalledInventory, note: Option<&str>) -> Rpcs3InstalledProfile {
        Rpcs3InstalledProfile {
            profile_id: "rpcs3:/x".into(),
            installation: Rpcs3InstallationType::Native,
            configuration_path: PathBuf::from("/x"),
            dev_hdd0: Some(PathBuf::from("/x/dev_hdd0")),
            custom_location: false,
            binding: Err("no RPCS3 program was found".into()),
            inventory,
            note: note.map(str::to_string),
        }
    }

    #[test]
    fn rpcs3_installed_guidance_tells_missing_from_empty_from_listed() {
        assert_eq!(
            guidance(&Rpcs3InstalledScan::default()),
            Guidance::Rpcs3Missing
        );
        let empty = Rpcs3InstalledScan {
            profiles: vec![profile(Ps3InstalledInventory::default(), None)],
        };
        assert_eq!(guidance(&empty), Guidance::NoTitles);
        // A profile that says why nothing is listed is shown, not hidden
        // behind "no games installed".
        let unresolved = Rpcs3InstalledScan {
            profiles: vec![profile(
                Ps3InstalledInventory::default(),
                Some("RPCS3's vfs.yml could not be read"),
            )],
        };
        assert_eq!(guidance(&unresolved), Guidance::Titles);
    }

    fn row(id: i64, name: &str, size: u64) -> LibraryRow {
        LibraryRow {
            id,
            title: name.into(),
            path: PathBuf::from("/games/ps3").join(format!("{name}.pkg")),
            size: Some(size),
            modified: Some(1),
        }
    }

    #[test]
    fn rpcs3_installed_library_rows_are_matched_by_header_title_id_and_read_once() {
        let cache = HeaderCache::default();
        let reads = RefCell::new(Vec::new());
        let read = |path: &Path| {
            reads.borrow_mut().push(path.to_path_buf());
            match path.file_stem()?.to_str()? {
                "A Game" | "A Game update" => Some("NPEB00747".to_string()),
                "Other" => Some("NPUB30196".to_string()),
                // Unreadable now (for example its storage is away).
                _ => None,
            }
        };
        let rows = vec![
            row(1, "A Game", 10),
            row(2, "A Game update", 20),
            row(3, "Other", 30),
            row(4, "Away", 40),
        ];
        let by_title = library_by_title(&rows, &cache, read);
        assert_eq!(
            by_title["NPEB00747"]
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(by_title["NPUB30196"][0].id, 3);
        assert_eq!(by_title.len(), 2);
        assert_eq!(reads.borrow().len(), 4);
        // A second refresh reads only the row that could not be read, and a
        // row whose file changed.
        let mut changed = rows.clone();
        changed[2].size = Some(31);
        reads.borrow_mut().clear();
        let again = library_by_title(&changed, &cache, read);
        assert_eq!(again.len(), 2);
        assert_eq!(
            *reads.borrow(),
            [
                PathBuf::from("/games/ps3/Other.pkg"),
                PathBuf::from("/games/ps3/Away.pkg")
            ]
        );
    }

    #[test]
    fn installed_game_wording_is_the_agreed_wording() {
        assert_eq!(
            NOT_ORGANISED,
            "This game is installed in RPCS3. EmuWiz does not move or rename installed games."
        );
        assert_eq!(remove_title("A Game"), "Remove A Game from EmuWiz?");
        assert_eq!(
            REMOVE_BODY,
            "The game stays installed in RPCS3 and its saves are not touched. EmuWiz just stops \
             showing it. It comes back if you choose Show hidden installed games."
        );
        assert_eq!(REMOVE_FROM_EMUWIZ, "Remove from EmuWiz");
        assert_eq!(HIDDEN_HEADING, "Hidden installed games");
        assert_eq!(SHOW_AGAIN, "Show again");
    }

    #[test]
    fn play_is_offered_only_for_a_checked_installation_with_a_usable_rpcs3() {
        let usable = profile(Ps3InstalledInventory::default(), None);
        // Whatever the fixture's RPCS3 is, the offer follows it exactly.
        assert_eq!(
            play_offer(InstalledCheck::Installed, true, Some(&usable)).is_ok(),
            usable.binding.is_ok()
        );
        let mut without = usable.clone();
        without.binding = Err("RPCS3 is not installed.".into());
        assert_eq!(
            play_offer(InstalledCheck::Installed, true, Some(&without)),
            Err("RPCS3 is not installed.".into())
        );
        // The profile's folder could not be read: never offered, with why.
        let unchecked = play_offer(InstalledCheck::CouldNotBeChecked, true, Some(&usable));
        assert!(unchecked.unwrap_err().contains("could not be read"));
        assert!(play_offer(InstalledCheck::NotInstalled, true, Some(&usable)).is_err());
        // Not offered while RPCS3 is still being looked for, or not found.
        assert!(play_offer(InstalledCheck::Installed, false, None).is_err());
        assert!(
            play_offer(InstalledCheck::Installed, true, None)
                .unwrap_err()
                .contains("could not find")
        );
    }

    #[test]
    fn a_package_is_one_card_with_its_installed_game_by_header_title_id_only() {
        let installed: HashMap<String, i64> = [("NPEB00747".to_string(), 90)].into();
        let rows = vec![
            // Named after the installed game, and its header agrees.
            row(1, "Game [npeb00747]", 10),
            // Named after it, but the header states another title.
            row(2, "NPEB00747 lookalike", 11),
            // Its header would match, but the name does not say so: not
            // read here (the installed-games page reads every header).
            row(3, "Some Game", 12),
        ];
        let candidates = twin_candidates(rows, &installed);
        assert_eq!(
            candidates.iter().map(|row| row.id).collect::<Vec<_>>(),
            [1, 2]
        );
        let reads = std::cell::Cell::new(0);
        let cache = HeaderCache::default();
        let read = |path: &Path| {
            reads.set(reads.get() + 1);
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some(if name.starts_with("Game") {
                "NPEB00747".to_string()
            } else {
                "NPUB30196".to_string()
            })
        };
        let twins = package_twins(&candidates, &installed, &cache, read);
        assert_eq!(twins, HashMap::from([(1, 90)]));
        assert_eq!(reads.get(), 2);
        // Asked again (the Library was reloaded): nothing is read twice.
        assert_eq!(
            package_twins(&candidates, &installed, &cache, read),
            HashMap::from([(1, 90)])
        );
        assert_eq!(reads.get(), 2);
        // Nothing installed: nothing is a candidate, nothing is read.
        assert!(twin_candidates(vec![row(1, "NPEB00747", 10)], &HashMap::new()).is_empty());
    }
}

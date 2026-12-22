//! Blue page: memory cards (PS1, PS2 and Dreamcast VMU).
//!
//! Finds cards in the emulators' save folders, shows what is on them, backs
//! them up, exports single saves and builds a copy of a card with a save
//! added. It never writes to a card it shows: every result is a new file in
//! an EmuWiz-owned folder. All reading and writing happens on a worker
//! thread; this module owns only the page state and its drawing.

use crate::ui::components::{ActionStyle, StatusTone, action_button, banner, card, status_badge};
use archivefs_core::memory_card_manager::{
    self as manager, CardFormat, CardHealth, CardReport, SaveExport, SaveImport,
    backup::{self, BackupCheck, CardBackup},
    discovery::{self, CardSearch, FoundCard},
    external_tools::{self, ExternalTool},
    vmu::VmuIcon,
};
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const INTRO: &str = "Look inside PS1 and PS2 memory cards and Dreamcast VMUs and back them up. \
Single saves can be copied in and out of PS1, PS2 and Dreamcast cards. EmuWiz never changes a card shown \
here: backups, exported saves and new cards are always separate files.";

/// Where this page writes. All three are EmuWiz-owned folders.
#[derive(Clone, Debug)]
pub(super) struct Folders {
    pub backups: PathBuf,
    pub exports: PathBuf,
    pub copies: PathBuf,
}

impl Folders {
    fn live() -> Result<Self, String> {
        let backups = backup::default_backup_root().map_err(|error| error.to_string())?;
        let data = backups
            .parent()
            .ok_or("EmuWiz's data folder is unavailable")?
            .to_path_buf();
        Ok(Self {
            backups,
            exports: data.join("memory-card-exports"),
            copies: data.join("memory-card-copies"),
        })
    }
}

enum Outcome {
    Found {
        search: CardSearch,
        tools: Vec<ExternalTool>,
        backups: Vec<CardBackup>,
        gists: HashMap<PathBuf, Gist>,
    },
    Card(PathBuf, Result<CardReport, String>, Vec<VmuIcon>),
    Backup(Result<CardBackup, String>, Vec<CardBackup>),
    Export(Result<SaveExport, String>),
    Import(Result<SaveImport, String>),
    Check(PathBuf, Result<BackupCheck, String>),
    Started(Result<String, String>),
}

/// What a card tile says about the card's contents, read once on the worker.
#[derive(Clone, Debug, Default)]
pub(super) struct Gist {
    /// Saves on the card; `None` when the card could not be read.
    pub saves: Option<usize>,
    /// The first game title the saves name.
    pub title: Option<String>,
    /// Free space as the card reports it, for example `11 of 15 blocks free`.
    pub free: Option<String>,
    /// When the card file was last written, `YYYY-MM-DD`.
    pub changed: Option<String>,
    /// What the saves say about their games, for the cover pictures.
    pub games: Vec<super::card_art::Wanted>,
    /// The pictures of the first saves, read with the card (off the drawing
    /// thread) for the tile.
    pub icons: Vec<VmuIcon>,
}

/// Save pictures kept per tile.
const TILE_ICONS: usize = 2;

/// Most cards read for their tile; more than this stay plain tiles.
const GIST_LIMIT: usize = 300;

fn gist_of(found: &FoundCard) -> Gist {
    let changed = std::fs::metadata(&found.path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| {
            super::save_snapshots::format_unix_seconds(age.as_secs())
                .chars()
                .take(10)
                .collect()
        });
    match manager::read_card(&found.path) {
        Ok(report) => Gist {
            icons: manager::read_icons(&found.path, report.format)
                .map(|icons| icons.into_iter().take(TILE_ICONS).collect())
                .unwrap_or_default(),
            saves: Some(report.saves.len()),
            title: report.saves.iter().find_map(|save| save.title.clone()),
            free: report.free_space,
            changed,
            games: super::card_art::for_card(&found.path, &report.saves),
        },
        Err(_) => Gist {
            changed,
            games: super::card_art::for_card(&found.path, &[]),
            ..Gist::default()
        },
    }
}

#[derive(Default)]
pub(super) struct State {
    gists: HashMap<PathBuf, Gist>,
    art: super::card_art::ArtIndex,
    /// The library `art` was built from.
    art_library: std::sync::Weak<super::library::Library>,
    /// Show only cards of this console (`None`: all).
    filter: Option<super::card_picture::CardLook>,
    /// `None` until first use: then the folders under EmuWiz's data folder.
    folders: Option<Folders>,
    /// Look for cards only in this folder (tests); otherwise in the
    /// emulators' configured save folders.
    only_folder: Option<PathBuf>,
    started: bool,
    job: Option<Receiver<Outcome>>,
    busy: Option<&'static str>,
    cards: Vec<FoundCard>,
    unavailable: Vec<String>,
    /// Show the cards as a plain list instead of picture tiles.
    list_view: bool,
    /// Cards of consoles EmuWiz can see but not open yet.
    seen: Vec<archivefs_core::memory_card_manager::seen_cards::SeenCard>,
    tools: Vec<ExternalTool>,
    backups: Vec<CardBackup>,
    checks: HashMap<PathBuf, String>,
    selected: Option<PathBuf>,
    report: Option<Result<CardReport, String>>,
    /// Save pictures (Dreamcast, PS1, PS2) of the card in `report`.
    icons: Vec<VmuIcon>,
    /// The card just read is to be brought into view once.
    scroll_to_card: bool,
    pictures: super::save_icon::SaveIcons,
    message: Option<(bool, String)>,
    /// The message last brought into view, so a new one is scrolled to once.
    message_seen: Option<(bool, String)>,
    import_file: String,
}

impl State {
    #[cfg(test)]
    pub(super) fn for_folder(cards: PathBuf, folders: Folders) -> Self {
        Self {
            folders: Some(folders),
            only_folder: Some(cards),
            ..Self::default()
        }
    }

    fn folders(&mut self) -> Result<Folders, String> {
        if self.folders.is_none() {
            self.folders = Some(Folders::live()?);
        }
        Ok(self.folders.clone().expect("set above"))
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

    /// Takes the games for cover pictures when the library changes.
    pub(super) fn follow(&mut self, library: &super::SharedLibrary) {
        if !std::ptr::eq(self.art_library.as_ptr(), std::sync::Arc::as_ptr(library)) {
            self.art_library = std::sync::Arc::downgrade(library);
            self.art = super::card_art::ArtIndex::new(&library.games);
        }
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let outcome = match job.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.busy = None;
                self.message = Some((false, "The memory-card worker stopped. Try again.".into()));
                return;
            }
        };
        self.job = None;
        self.busy = None;
        match outcome {
            Outcome::Found {
                search,
                tools,
                backups,
                gists,
            } => {
                self.gists = gists;
                self.cards = search.cards;
                self.unavailable = search.unavailable;
                self.seen = search.seen;
                self.tools = tools;
                self.backups = backups;
            }
            Outcome::Card(path, report, icons) => {
                if self.selected.as_ref() == Some(&path) {
                    self.report = Some(report);
                    self.scroll_to_card = true;
                    self.icons = icons;
                    self.pictures.clear();
                }
            }
            Outcome::Backup(result, backups) => {
                self.backups = backups;
                self.message = Some(match result {
                    Ok(backup) => (
                        true,
                        format!(
                            "Backup saved and verified: {} ({} bytes, SHA-256 {}…). The card \
                             was only read.",
                            backup.backup_file.display(),
                            backup.size_bytes,
                            &backup.sha256[..12]
                        ),
                    ),
                    Err(error) => (false, format!("No backup was made: {error}")),
                });
            }
            Outcome::Export(result) => {
                self.message = Some(match result {
                    Ok(export) => (
                        true,
                        format!(
                            "Exported {} to {} (.{}, {} bytes). The card was only read.",
                            export.save_name,
                            export.destination.display(),
                            export.format,
                            export.bytes
                        ),
                    ),
                    Err(error) => (false, format!("Nothing was exported: {error}")),
                });
            }
            Outcome::Import(result) => {
                self.message = Some(match result {
                    Ok(import) => (
                        true,
                        format!(
                            "New card with {} added: {}. Checked: {}. The card you opened is \
                             unchanged.",
                            import.save_name,
                            import.new_card.display(),
                            import.checks.join("; ")
                        ),
                    ),
                    Err(error) => (false, format!("No new card was made: {error}")),
                });
            }
            Outcome::Check(record, result) => {
                let text = match result {
                    Ok(check) => check.detail,
                    Err(error) => format!("Could not check this backup: {error}"),
                };
                self.checks.insert(record, text);
            }
            Outcome::Started(result) => {
                self.message = Some(match result {
                    Ok(text) => (true, text),
                    Err(error) => (false, error),
                });
            }
        }
    }

    pub(super) fn refresh(&mut self, ctx: &egui::Context) {
        let only = self.only_folder.clone();
        let backups = self.folders().map(|folders| folders.backups).ok();
        self.start(ctx, "Looking for memory cards…", move || {
            let (search, tools) = match only {
                Some(folder) => (
                    CardSearch {
                        cards: discovery::find_cards_in(&folder, None),
                        unavailable: Vec::new(),
                        seen: Vec::new(),
                    },
                    Vec::new(),
                ),
                None => (
                    discovery::find_configured_cards(),
                    external_tools::find_external_tools(),
                ),
            };
            let gists = search
                .cards
                .iter()
                .take(GIST_LIMIT)
                .map(|card| (card.path.clone(), gist_of(card)))
                .collect();
            Outcome::Found {
                search,
                tools,
                gists,
                backups: backups
                    .map(|root| backup::list_backups(&root))
                    .unwrap_or_default(),
            }
        });
    }

    pub(super) fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.selected = Some(path.clone());
        self.report = None;
        self.message = None;
        self.start(ctx, "Reading the card…", move || {
            let report = manager::read_card(&path).map_err(|error| error.to_string());
            let icons = report
                .as_ref()
                .ok()
                .and_then(|report| manager::read_icons(&path, report.format).ok())
                .unwrap_or_default();
            Outcome::Card(path, report, icons)
        });
    }

    pub(super) fn back_up(&mut self, ctx: &egui::Context) {
        let (Some(card), Ok(folders)) = (self.selected.clone(), self.folders()) else {
            return;
        };
        self.start(ctx, "Backing up and verifying…", move || {
            let result =
                backup::backup_card(&card, &folders.backups).map_err(|error| error.to_string());
            Outcome::Backup(result, backup::list_backups(&folders.backups))
        });
    }

    pub(super) fn export(&mut self, ctx: &egui::Context, save_name: String, extension: &str) {
        let (Some(card), Ok(folders)) = (self.selected.clone(), self.folders()) else {
            return;
        };
        let extension = extension.to_string();
        self.start(ctx, "Exporting the save…", move || {
            let result = std::fs::create_dir_all(&folders.exports)
                .map_err(|error| error.to_string())
                .and_then(|()| {
                    let destination = unused_name(&folders.exports, &save_name, &extension);
                    manager::export_save(&card, &save_name, &destination)
                        .map_err(|error| error.to_string())
                });
            Outcome::Export(result)
        });
    }

    pub(super) fn import(&mut self, ctx: &egui::Context) {
        let (Some(card), Ok(folders)) = (self.selected.clone(), self.folders()) else {
            return;
        };
        let save_file = PathBuf::from(self.import_file.trim());
        let ps1 = matches!(&self.report, Some(Ok(report)) if report.format.platform()
            == Some(manager::CardPlatform::PlayStation));
        self.start(ctx, "Building and checking the new card…", move || {
            let result = std::fs::create_dir_all(&folders.copies)
                .map_err(|error| error.to_string())
                .and_then(|()| {
                    let stem = format!("{}-with-{}", file_stem(&card), file_stem(&save_file));
                    // A PS1 result is always a plain 128 KB image.
                    let extension = if ps1 {
                        "mcd".to_string()
                    } else {
                        card.extension()
                            .map(|extension| extension.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "ps2".into())
                    };
                    let new_card = unused_name(&folders.copies, &stem, &extension);
                    manager::import_save_into_copy(&card, &save_file, &new_card)
                        .map_err(|error| error.to_string())
                });
            Outcome::Import(result)
        });
    }

    fn check(&mut self, ctx: &egui::Context, record: PathBuf) {
        self.start(ctx, "Checking the backup…", move || {
            let result = backup::verify_backup(&record).map_err(|error| error.to_string());
            Outcome::Check(record, result)
        });
    }

    fn start_tool(&mut self, ctx: &egui::Context, tool: ExternalTool) {
        self.start(ctx, "Starting the editor…", move || {
            Outcome::Started(
                external_tools::launch(&tool)
                    .map(|_| {
                        format!(
                            "{} was started as its own program. Open a backup copy in it, not \
                             a card an emulator is using.",
                            tool.name
                        )
                    })
                    .map_err(|error| error.to_string()),
            )
        });
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "card".into())
}

/// `<folder>/<stem>.<extension>`, or with `-2`, `-3`… when that exists.
/// Characters outside letters, digits, `-`, `_` and `.` become `_`.
fn unused_name(folder: &Path, stem: &str, extension: &str) -> PathBuf {
    let safe: String = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || "-_.".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() {
        "save".to_string()
    } else {
        safe
    };
    let mut candidate = folder.join(format!("{safe}.{extension}"));
    let mut number = 2;
    while std::fs::symlink_metadata(&candidate).is_ok() {
        candidate = folder.join(format!("{safe}-{number}.{extension}"));
        number += 1;
    }
    candidate
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    mut artwork: Option<&mut super::artwork::Artwork>,
) {
    state.poll();
    if !state.started {
        state.started = true;
        state.refresh(ui.ctx());
    }
    let idle = state.job.is_none();
    use crate::ui::page_kit;
    page_kit::page_header(ui, "Memory Cards", INTRO, None);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 10.0);
        if page_kit::secondary_button(ui, "Look again").clicked() && idle {
            state.refresh(ui.ctx());
        }
        let pick_clicked = page_kit::secondary_button(ui, "Open a card file…").clicked() && idle;
        if let Some(path) = crate::ui::picker::Dialog::new()
            .set_title("Choose a PS1 or PS2 memory card, or a Dreamcast VMU file")
            .pick_file_if(ui.ctx(), pick_clicked)
        {
            state.open(ui.ctx(), path);
        }
        if let Some(busy) = state.busy {
            ui.spinner();
            ui.label(busy);
        }
    });
    // A result is shown at the top of the page, often far above the card the
    // person is looking at: bring each new one into view once.
    if state.message != state.message_seen {
        if state.message.is_some() {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        state.message_seen = state.message.clone();
    }
    if let Some((ok, text)) = &state.message {
        let (title, tone) = if *ok {
            ("Done", StatusTone::Success)
        } else {
            ("Not done", StatusTone::Blocked)
        };
        banner(ui, title, text, tone);
    }

    let mut open = None;
    let total = state.cards.len() + state.seen.len();
    page_kit::section_title(ui, &format!("Cards found ({total})"));
    if total == 0 && idle {
        ui.label(
            "No memory cards were found in the save folders of PCSX2, DuckStation, \
             RetroArch, RPCS3 or Flycast. Use “Open a card file…” for a card kept \
             elsewhere.",
        );
    }
    if total > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut state.list_view, false, "Tiles");
            ui.selectable_value(&mut state.list_view, true, "List");
            ui.separator();
            ui.selectable_value(&mut state.filter, None, format!("All ({total})"));
            for look in CONSOLE_FILTERS {
                let count = state
                    .cards
                    .iter()
                    .filter(|found| super::card_picture::CardLook::of(found.format) == look)
                    .count()
                    + state
                        .seen
                        .iter()
                        .filter(|card| seen_look(card) == look)
                        .count();
                if count > 0 {
                    ui.selectable_value(
                        &mut state.filter,
                        Some(look),
                        format!("{} ({count})", console_name(look)),
                    );
                }
            }
        });
    }
    let filter = state.filter;
    let mut shown: Vec<&FoundCard> = state
        .cards
        .iter()
        .filter(|found| {
            filter.is_none_or(|look| super::card_picture::CardLook::of(found.format) == look)
        })
        .collect();
    // Cards with saves first; the order found is kept within each group.
    shown.sort_by_key(|found| {
        state
            .gists
            .get(&found.path)
            .and_then(|gist| gist.saves)
            .is_some_and(|saves| saves == 0)
    });
    let seen: Vec<_> = state
        .seen
        .iter()
        .filter(|card| filter.is_none_or(|look| seen_look(card) == look))
        .collect();
    if !state.list_view {
        let selected_path = state.selected.clone();
        let (gists, art, pictures) = (&state.gists, &state.art, &mut state.pictures);
        let count = shown.len() + seen.len();
        page_kit::card_grid(ui, "memory-card-tiles", 220.0, count, |ui, index| {
            if let Some(found) = shown.get(index) {
                let selected = selected_path.as_ref() == Some(&found.path);
                let gist = gists.get(&found.path);
                let covers = gist.map_or_else(Vec::new, |gist| {
                    art.find(super::card_picture::CardLook::of(found.format), &gist.games)
                });
                let artwork = artwork.as_deref_mut();
                if card_tile(ui, found, gist, selected, &covers, artwork, pictures) && idle {
                    open = Some(found.path.clone());
                }
            } else {
                let card = seen[index - shown.len()];
                let covers = art.find(seen_look(card), &super::card_art::for_seen(card));
                seen_tile(ui, card, &covers, artwork.as_deref_mut(), pictures);
            }
        });
    }
    let listed: &[&FoundCard] = if state.list_view { &shown } else { &[] };
    for &found in listed {
        let name = found
            .path
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Two installs of one emulator often hold cards with the same file
        // name, so the folder stays one click away under Advanced.
        let folder = found
            .path
            .parent()
            .map(|parent| {
                let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
                match home.and_then(|home| parent.strip_prefix(home).ok()) {
                    Some(rest) => format!("~/{}", rest.display()),
                    None => parent.display().to_string(),
                }
            })
            .unwrap_or_default();
        let subtitle = format!(
            "{}  ·  {}",
            found.emulator.as_deref().unwrap_or("Folder"),
            found.format.label()
        );
        let selected = state.selected.as_ref() == Some(&found.path);
        let action = if selected { "Showing" } else { "Open" };
        ui.push_id(&found.path, |ui| {
            if page_kit::list_row(
                ui,
                &page_kit::ListRow {
                    name: &name,
                    subtitle: &subtitle,
                    date: "",
                    actions: &[action],
                    icon: Some(&|painter, rect, _| {
                        super::card_picture::paint(
                            painter,
                            rect,
                            super::card_picture::CardLook::of(found.format),
                        )
                    }),
                },
            ) == Some(0)
                && idle
            {
                open = Some(found.path.clone());
            }
            page_kit::advanced_section(ui, "card-where", |ui| {
                ui.label(format!("Folder: {folder}"));
                ui.label(found.path.display().to_string());
            });
        });
    }
    for &card in seen.iter().filter(|_| state.list_view) {
        let name = card
            .path
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let subtitle = format!("{}  ·  {}", card.emulator, card.device.label());
        ui.push_id(&card.path, |ui| {
            page_kit::list_row(
                ui,
                &page_kit::ListRow {
                    name: &name,
                    subtitle: &subtitle,
                    date: "",
                    actions: &[],
                    icon: Some(&|painter, rect, _| {
                        super::card_picture::paint(painter, rect, seen_look(card))
                    }),
                },
            );
            ui.label(
                egui::RichText::new(card.device.plan())
                    .small()
                    .color(ui.visuals().weak_text_color()),
            );
            if !card.lines.is_empty() {
                ui.collapsing(format!("Saves on it ({})", card.lines.len()), |ui| {
                    for line in &card.lines {
                        ui.label(line);
                    }
                });
            }
        });
    }
    for line in &state.unavailable {
        ui.colored_label(ui.visuals().warn_fg_color, format!("Not readable: {line}"));
    }
    if let Some(path) = open {
        state.open(ui.ctx(), path);
    }

    let mut export = None;
    let mut back_up = false;
    let mut import = false;
    let bring_into_view = state.report.is_some() && std::mem::take(&mut state.scroll_to_card);
    if let (Some(path), Some(report)) = (&state.selected, &state.report) {
        if bring_into_view {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        card(ui, |ui| match report {
            Err(error) => {
                banner(
                    ui,
                    "This file could not be read",
                    error,
                    StatusTone::Blocked,
                );
            }
            Ok(report) => {
                super::card_picture::with_label(
                    ui,
                    super::card_picture::CardLook::of(report.format),
                    56.0,
                );
                ui.heading(
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
                ui.label(egui::RichText::new(path.display().to_string()).small());
                ui.horizontal(|ui| {
                    let (label, tone) = match report.health {
                        CardHealth::Healthy if report.readers_agree.is_none() => {
                            ("Readable", StatusTone::Success)
                        }
                        CardHealth::Healthy => ("Readable: two readers agree", StatusTone::Success),
                        CardHealth::Warnings => ("Read with warnings", StatusTone::Warning),
                        CardHealth::Unreadable => ("Not readable", StatusTone::Blocked),
                    };
                    status_badge(ui, label, tone);
                    ui.label(report.format.label());
                    ui.label(size_text(report.size_bytes));
                    if let Some(free) = &report.free_space {
                        ui.label(free);
                    }
                });
                for note in &report.notes {
                    ui.colored_label(ui.visuals().warn_fg_color, note);
                }
                let can_back_up = !matches!(
                    report.format,
                    CardFormat::NotACard | CardFormat::Pcsx2Folder
                );
                if action_button(
                    ui,
                    "Back up this card",
                    ActionStyle::Primary,
                    idle && can_back_up,
                )
                .on_hover_text(
                    "Copies the card to EmuWiz's backup folder and checks the copy. The \
                         card is only read.",
                )
                .clicked()
                {
                    back_up = true;
                }
                ui.add_space(6.0);
                ui.strong(format!("Saves ({})", report.saves.len()));
                egui::Grid::new("memory_card_saves")
                    .striped(true)
                    .num_columns(7)
                    .show(ui, |ui| {
                        for heading in [
                            "Title",
                            "Game code",
                            "Region",
                            "Size",
                            "Date",
                            "Name on card",
                            "",
                        ] {
                            ui.label(egui::RichText::new(heading).small().strong());
                        }
                        ui.end_row();
                        for save in &report.saves {
                            ui.horizontal(|ui| {
                                if let Some(icon) =
                                    state.icons.iter().find(|icon| icon.save_name == save.name)
                                {
                                    let key = format!("{}:{}", path.display(), save.name);
                                    state.pictures.show(ui, &key, icon);
                                } else {
                                    super::save_icon::placeholder(
                                        ui,
                                        report.format.label(),
                                        save.title.as_deref().unwrap_or(&save.name),
                                    );
                                }
                                ui.label(save.title.as_deref().unwrap_or("(no title in the save)"));
                            });
                            ui.label(save.product_code.as_deref().unwrap_or("-"));
                            ui.label(save.region.unwrap_or("-"));
                            ui.label(match (save.blocks, save.file_count) {
                                (Some(blocks), _) => format!("{blocks} block(s)"),
                                (None, Some(files)) => {
                                    format!("{} · {files} file(s)", size_text(save.size_bytes))
                                }
                                (None, None) => size_text(save.size_bytes),
                            });
                            ui.label(save.modified.as_deref().map_or("-", |time| time))
                                .on_hover_text(
                                    "When the save was last written, by the card's own clock \
                                     (a dash: the card stores no date).",
                                );
                            ui.label(egui::RichText::new(&save.name).monospace().small());
                            match report.export_format {
                                Some(format) => {
                                    if action_button(
                                        ui,
                                        format!("Export .{format}"),
                                        ActionStyle::Secondary,
                                        idle,
                                    )
                                    .clicked()
                                    {
                                        export = Some((save.name.clone(), format));
                                    }
                                }
                                None => {
                                    ui.label("");
                                }
                            }
                            ui.end_row();
                        }
                    });
                if report.saves.is_empty() && report.format != CardFormat::NotACard {
                    ui.label("This card has no saves.");
                }
                if !report.import_formats.is_empty() {
                    ui.add_space(6.0);
                    ui.strong("Add a save to a copy of this card");
                    ui.label(format!(
                        "Accepts {}. EmuWiz writes a new card file with the save added and \
                         checks it; the card above is not changed.",
                        report
                            .import_formats
                            .iter()
                            .map(|format| format!(".{format}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut state.import_file)
                                .hint_text("Save file to add")
                                .desired_width(360.0),
                        );
                        let pick_clicked =
                            action_button(ui, "Choose…", ActionStyle::Quiet, idle).clicked();
                        if let Some(file) = crate::ui::picker::Dialog::new()
                            .of(&state.selected)
                            .set_title("Choose a save file")
                            .pick_file_if(ui.ctx(), pick_clicked)
                        {
                            state.import_file = file.display().to_string();
                        }
                        let ready = idle && !state.import_file.trim().is_empty();
                        if action_button(ui, "Make the new card", ActionStyle::Secondary, ready)
                            .clicked()
                        {
                            import = true;
                        }
                    });
                }
                if !report.unsupported.is_empty() {
                    ui.collapsing("What EmuWiz cannot do with this card", |ui| {
                        for line in &report.unsupported {
                            ui.label(line);
                        }
                    });
                }
            }
        });
    }
    if back_up {
        state.back_up(ui.ctx());
    }
    if let Some((save_name, format)) = export {
        state.export(ui.ctx(), save_name, format);
    }
    if import {
        state.import(ui.ctx());
    }

    let mut check = None;
    if !state.backups.is_empty() {
        card(ui, |ui| {
            ui.strong(format!("Backups ({})", state.backups.len()));
            for backup in &state.backups {
                let record = backup.record_file();
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "{}  ·  {}  ·  {}  ·  {} save(s)",
                        backup
                            .source
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        super::save_snapshots::format_unix_seconds(backup.created_unix_seconds),
                        backup.card_kind,
                        backup.save_names.len()
                    ))
                    .on_hover_text(backup.backup_file.display().to_string());
                    if action_button(ui, "Check", ActionStyle::Quiet, idle).clicked() {
                        check = Some(record.clone());
                    }
                });
                if let Some(detail) = state.checks.get(&record) {
                    ui.label(egui::RichText::new(detail).small());
                }
            }
        });
    }
    if let Some(record) = check {
        state.check(ui.ctx(), record);
    }

    let mut start_tool = None;
    card(ui, |ui| {
        ui.strong("Other card editors");
        if state.tools.is_empty() {
            ui.label(
                "Optional: if you install myMCpp (PS2) or PSMemoryManager (PS1 and PS2) \
                 yourself, EmuWiz can start it from here. They are separate GPL programs; \
                 EmuWiz does not include or download them.",
            );
        }
        for tool in &state.tools {
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{} ({}, {})",
                    tool.name, tool.handles, tool.licence
                ))
                .on_hover_text(tool.executable.display().to_string());
                if action_button(ui, format!("Start {}", tool.name), ActionStyle::Quiet, idle)
                    .on_hover_text(
                        "Starts it as its own program, without a card. Open a backup copy in \
                         it, not a card an emulator is using.",
                    )
                    .clicked()
                {
                    start_tool = Some(tool.clone());
                }
            });
        }
    });
    if let Some(tool) = start_tool {
        state.start_tool(ui.ctx(), tool);
    }
}

/// The consoles the filter offers, in the order shown.
const CONSOLE_FILTERS: [super::card_picture::CardLook; 5] = [
    super::card_picture::CardLook::Ps1,
    super::card_picture::CardLook::Ps2,
    super::card_picture::CardLook::Vmu,
    super::card_picture::CardLook::GameCube,
    super::card_picture::CardLook::N64Pak,
];

fn console_name(look: super::card_picture::CardLook) -> &'static str {
    use super::card_picture::CardLook;
    match look {
        CardLook::Ps1 => "PlayStation",
        CardLook::Ps2 => "PlayStation 2",
        CardLook::Vmu => "Dreamcast",
        CardLook::GameCube => "GameCube",
        CardLook::N64Pak => "Nintendo 64",
        _ => "Other",
    }
}

fn seen_look(
    card: &archivefs_core::memory_card_manager::seen_cards::SeenCard,
) -> super::card_picture::CardLook {
    use archivefs_core::memory_card_manager::seen_cards::SeenDevice;
    match card.device {
        SeenDevice::N64Pak { .. } => super::card_picture::CardLook::N64Pak,
        _ => super::card_picture::CardLook::GameCube,
    }
}

/// The card's picture with the covers of the games on it beside it.
/// What `tile_art` shows beside the card's own picture.
struct TileFacts<'a> {
    look: super::card_picture::CardLook,
    covers: &'a [super::card_art::Match],
    /// The pictures the saves carry: shown first.
    icons: &'a [VmuIcon],
    /// Names this tile among all the tiles, for the picture cache.
    key: &'a str,
    /// A card with nothing on it is drawn quieter.
    quiet: bool,
}

fn tile_art(
    ui: &mut egui::Ui,
    facts: &TileFacts,
    artwork: Option<&mut super::artwork::Artwork>,
    icon_pictures: &mut super::save_icon::SaveIcons,
) {
    use super::artwork::Picture;
    const CARD: f32 = 96.0;
    const COVER: egui::Vec2 = egui::vec2(54.0, 76.0);
    const GAP: f32 = 6.0;
    /// Pictures beside the card: the saves' own first, then covers.
    const BESIDE: usize = 2;
    let (look, covers) = (facts.look, facts.covers);
    let (row, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), CARD), egui::Sense::hover());
    let mut pictures = Vec::new();
    let icons = &facts.icons[..facts.icons.len().min(BESIDE)];
    if let Some(artwork) = artwork
        && ui.is_rect_visible(row)
    {
        for cover in covers.iter().take(BESIDE - icons.len()) {
            let key = artwork.request_local(cover.game, super::media_sources::Kind::Cover);
            match artwork.pictures.get(&key) {
                Some(Picture::Ready { texture, .. }) => {
                    pictures.push((cover, Some((texture.id(), texture.size_vec2()))));
                }
                Some(Picture::Missing) => {}
                _ => pictures.push((cover, None)),
            }
        }
    }
    let width = CARD + (icons.len() + pictures.len()) as f32 * (COVER.x + GAP);
    let mut left = row.center().x - width / 2.0;
    let card = egui::Rect::from_min_size(egui::pos2(left, row.top()), egui::Vec2::splat(CARD));
    let tint = if facts.quiet {
        egui::Color32::from_white_alpha(110)
    } else {
        egui::Color32::WHITE
    };
    super::card_picture::paint_tinted(ui.painter(), card, look, tint);
    ui.interact(card, ui.next_auto_id(), egui::Sense::hover())
        .on_hover_text(look.label());
    left += CARD + GAP;
    for (at, icon) in icons.iter().enumerate() {
        let rect = egui::Rect::from_center_size(
            egui::pos2(left + COVER.x / 2.0, row.center().y),
            egui::Vec2::splat(COVER.x),
        );
        left += COVER.x + GAP;
        ui.painter()
            .rect_filled(rect, 4.0, crate::ui::theme::deep_fill(ui));
        icon_pictures.paint_in(ui, rect, &format!("{}:{at}", facts.key), icon);
        ui.interact(rect, ui.id().with(("save-icon", at)), egui::Sense::hover())
            .on_hover_text("The picture this save carries");
    }
    for (cover, texture) in pictures {
        let rect =
            egui::Rect::from_min_size(egui::pos2(left, row.center().y - COVER.y / 2.0), COVER);
        left += COVER.x + GAP;
        ui.painter()
            .rect_filled(rect, 4.0, crate::ui::theme::deep_fill(ui));
        if let Some((texture, natural)) = texture {
            let factor = (COVER.x / natural.x).min(COVER.y / natural.y);
            ui.painter().image(
                texture,
                egui::Rect::from_center_size(rect.center(), natural * factor),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        let how = if cover.by_name {
            format!("{} (picture chosen by name)", cover.title)
        } else {
            cover.title.clone()
        };
        ui.interact(
            rect,
            ui.id().with(("cover", cover.game)),
            egui::Sense::hover(),
        )
        .on_hover_text(how);
    }
}

/// A card EmuWiz can list but not open yet, as a tile like the others.
fn seen_tile(
    ui: &mut egui::Ui,
    card: &archivefs_core::memory_card_manager::seen_cards::SeenCard,
    covers: &[super::card_art::Match],
    artwork: Option<&mut super::artwork::Artwork>,
    pictures: &mut super::save_icon::SaveIcons,
) {
    let look = seen_look(card);
    let name = card
        .path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    ui.vertical_centered(|ui| {
        let facts = TileFacts {
            look,
            covers,
            icons: &[],
            key: "",
            quiet: card.lines.is_empty(),
        };
        tile_art(ui, &facts, artwork, pictures);
        super::title_fit::title_label(ui, &name, crate::ui::theme::TextRole::CardTitle, 2)
            .on_hover_text(card.path.display().to_string());
        ui.weak(format!("{} · {}", console_name(look), card.emulator));
        let saves = match card.lines.len() {
            1 => "1 save".to_string(),
            count => format!("{count} saves"),
        };
        ui.weak(format!("{saves} · {}", size_text(card.size_bytes)));
        ui.add(egui::Label::new(
            egui::RichText::new("Cannot be opened yet").small().weak(),
        ))
        .on_hover_text(card.device.plan());
        if !card.lines.is_empty() {
            ui.push_id(&card.path, |ui| {
                ui.collapsing("Saves on it", |ui| {
                    for line in &card.lines {
                        ui.label(line);
                    }
                });
            });
        }
    });
}

/// One card as a tile (inside a [`page_kit::card_grid`] cell): its picture,
/// the game it holds, the console and what is on it, and an Open button.
/// Returns true when Open was clicked.
fn card_tile(
    ui: &mut egui::Ui,
    found: &FoundCard,
    gist: Option<&Gist>,
    selected: bool,
    covers: &[super::card_art::Match],
    artwork: Option<&mut super::artwork::Artwork>,
    pictures: &mut super::save_icon::SaveIcons,
) -> bool {
    let file = found
        .path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let look = super::card_picture::CardLook::of(found.format);
    // One game's card (or a VMU, whose files are per game) is named after
    // the game; a card holding several saves keeps its own name.
    let count = gist.and_then(|gist| gist.saves).unwrap_or(0);
    let title = gist.and_then(|gist| gist.title.clone());
    let by_game = count == 1 || (look == super::card_picture::CardLook::Vmu && count > 0);
    let heading = match (&title, by_game) {
        (Some(title), true) => title.clone(),
        _ => file.clone(),
    };
    let mut open = false;
    ui.vertical_centered(|ui| {
        let key = found.path.display().to_string();
        let facts = TileFacts {
            look,
            covers,
            icons: gist.map_or(&[][..], |gist| &gist.icons[..]),
            key: &key,
            quiet: count == 0 && gist.is_some_and(|gist| gist.saves == Some(0)),
        };
        tile_art(ui, &facts, artwork, pictures);
        // The whole name on two lines; the rest, and the file, on hover.
        super::title_fit::title_label(ui, &heading, crate::ui::theme::TextRole::CardTitle, 2);
        ui.weak(format!(
            "{} · {}",
            console_name(look),
            found.emulator.as_deref().unwrap_or("Folder")
        ))
        .on_hover_text(found.path.display().to_string());
        if heading != file {
            ui.add(egui::Label::new(egui::RichText::new(&file).small().weak()).truncate());
        } else if let (Some(title), true) = (&title, count > 1) {
            let line = format!("{title} + {} more", count - 1);
            ui.add(egui::Label::new(egui::RichText::new(line).small().weak()).truncate());
        }
        let saves = match gist.and_then(|gist| gist.saves) {
            Some(0) => "Empty".to_string(),
            Some(1) => "1 save".to_string(),
            Some(count) => format!("{count} saves"),
            None => "Contents not read".to_string(),
        };
        ui.weak(format!("{saves} · {}", size_text(found.size_bytes)));
        if let Some(free) = gist.and_then(|gist| gist.free.as_deref()) {
            ui.add(egui::Label::new(egui::RichText::new(free).small().weak()).truncate());
        }
        if let Some(changed) = gist.and_then(|gist| gist.changed.as_deref()) {
            ui.weak(format!("Changed {changed}"));
        }
        if ui
            .button(if selected { "Showing" } else { "Open" })
            .clicked()
        {
            open = true;
        }
    });
    open
}

#[cfg(test)]
#[path = "memory_cards_tests.rs"]
pub(super) mod tests;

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

const INTRO: &str = "See what is on your memory cards, and back them up.";

/// The rest of what this page says, kept one click away.
const MORE: &str = "Look inside PS1 and PS2 memory cards and Dreamcast VMUs and back them up. \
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

/// Cards (and GameCube cards / N64 paks) from the last search that this
/// one could not check: under a folder whose drive did not answer, found by
/// an emulator whose search was given up, or (for GameCube/N64) when that
/// search was given up. They are kept, and their paths returned to be
/// marked "not checked" (nothing opens or changes them).
fn keep_from_last_search(
    cards: &mut Vec<FoundCard>,
    before: Vec<FoundCard>,
    seen: &mut Vec<archivefs_core::memory_card_manager::seen_cards::SeenCard>,
    before_seen: Vec<archivefs_core::memory_card_manager::seen_cards::SeenCard>,
    unreachable: &[PathBuf],
    silent_jobs: &[String],
) -> std::collections::HashSet<PathBuf> {
    let mut not_checked = std::collections::HashSet::new();
    let under_silent =
        |path: &std::path::Path| unreachable.iter().any(|folder| path.starts_with(folder));
    for card in before {
        let silent_emulator = card
            .emulator
            .as_deref()
            .is_some_and(|name| silent_jobs.iter().any(|job| job == name));
        if (under_silent(&card.path) || silent_emulator)
            && !cards.iter().any(|now| now.path == card.path)
        {
            not_checked.insert(card.path.clone());
            cards.push(card);
        }
    }
    let seen_given_up = silent_jobs
        .iter()
        .any(|job| job == discovery::SEEN_CARDS_JOB);
    for card in before_seen {
        if (seen_given_up || under_silent(&card.path))
            && !seen.iter().any(|now| now.path == card.path)
        {
            not_checked.insert(card.path.clone());
            seen.push(card);
        }
    }
    not_checked
}

/// The name the search for card editors is given up under.
const CARD_EDITORS_JOB: &str = "Card editors";

/// The card editors found by `find`, as one bounded job on this thread's
/// gate: if it does not answer within `limit` (a program folder on a drive
/// that does not answer), simply no editor is offered.
fn card_editors_within(
    limit: std::time::Duration,
    find: impl FnOnce() -> Vec<ExternalTool> + Send + 'static,
) -> Vec<ExternalTool> {
    match archivefs_core::bounded_paths::bounded_job_within(CARD_EDITORS_JOB, limit, find) {
        archivefs_core::bounded_paths::Looked::Answered(tools) => tools,
        archivefs_core::bounded_paths::Looked::NotAnswering => Vec::new(),
    }
}

enum Outcome {
    Found {
        search: CardSearch,
        tools: Vec<ExternalTool>,
        backups: Vec<CardBackup>,
        gists: HashMap<PathBuf, Gist>,
        /// Folders whose drive did not answer or is disconnected: the cards
        /// listed there before are kept, marked, and not opened.
        unreachable: Vec<PathBuf>,
        /// Searches given up because a look inside waited on a drive that
        /// does not answer: an emulator's name, or the GameCube/N64 search.
        /// What they found before is kept the same way (review A3).
        silent_jobs: Vec<String>,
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
const TILE_ICONS: usize = 3;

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
    /// Cards kept from the last search because their drive did not answer
    /// or is disconnected this time: listed, never opened or changed.
    not_checked: std::collections::HashSet<PathBuf>,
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
                unreachable,
                silent_jobs,
            } => {
                self.gists = gists;
                let before = std::mem::take(&mut self.cards);
                let before_seen = std::mem::take(&mut self.seen);
                self.cards = search.cards;
                self.seen = search.seen;
                self.not_checked = keep_from_last_search(
                    &mut self.cards,
                    before,
                    &mut self.seen,
                    before_seen,
                    &unreachable,
                    &silent_jobs,
                );
                self.unavailable = search.unavailable;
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
            // Every look through one gate (owner 2026-12-24): a drive that
            // does not answer holds up nothing and loses no card.
            let gate = std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new());
            super::saves_states::folder_mounts::remember_saved(&gate);
            let (mut search, tools) = archivefs_core::bounded_paths::with_gate(&gate, || match only {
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
                    // Lists every program folder (review A2): bounded; if
                    // given up, simply no editor is offered.
                    card_editors_within(
                        std::time::Duration::from_secs(20),
                        external_tools::find_external_tools,
                    ),
                ),
            });
            let mut unreachable = Vec::new();
            for (folder, why) in gate.not_answering() {
                search.unavailable.push(format!(
                    "{} ({}). Cards listed there before are kept below, marked; nothing was changed.",
                    folder.display(),
                    if why == archivefs_core::bounded_paths::Storage::Disconnected {
                        "its drive is disconnected"
                    } else {
                        "its drive did not answer in time"
                    }
                ));
                unreachable.push(folder);
            }
            // Each card's contents through the same gate: one whose drive
            // stops answering gets no summary, never holds up the rest.
            let gists = archivefs_core::bounded_paths::with_gate(&gate, || {
                search
                    .cards
                    .iter()
                    .take(GIST_LIMIT)
                    .filter_map(|card| {
                        let asked = card.clone();
                        archivefs_core::bounded_paths::look_while_progressing(&card.path, move || gist_of(&asked))
                            .answered()
                            .map(|gist| (card.path.clone(), gist))
                    })
                    .collect()
            });
            let silent_jobs = gate.jobs_not_answering();
            for job in &silent_jobs {
                if job != CARD_EDITORS_JOB {
                    search.unavailable.push(format!(
                        "{job}: a drive its settings or folders name did not answer in time, so it was not searched now. Cards found there before are kept below, marked; nothing was changed."
                    ));
                }
            }
            Outcome::Found {
                search,
                tools,
                gists,
                unreachable,
                silent_jobs,
                backups: backups
                    .map(|root| {
                        archivefs_core::bounded_paths::with_gate(&gate, || {
                            backup::list_backups(&root)
                        })
                    })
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
        self.start(
            ctx,
            "Checking the card\u{2019}s drive, then backing up and verifying…",
            move || backup_job(&card, &folders),
        );
    }

    pub(super) fn export(&mut self, ctx: &egui::Context, save_name: String, extension: &str) {
        let (Some(card), Ok(folders)) = (self.selected.clone(), self.folders()) else {
            return;
        };
        let extension = extension.to_string();
        self.start(
            ctx,
            "Checking the card\u{2019}s drive, then exporting the save…",
            move || export_job(&card, &folders, &save_name, &extension),
        );
    }

    pub(super) fn import(&mut self, ctx: &egui::Context) {
        let (Some(card), Ok(folders)) = (self.selected.clone(), self.folders()) else {
            return;
        };
        let save_file = PathBuf::from(self.import_file.trim());
        let ps1 = matches!(&self.report, Some(Ok(report)) if report.format.platform()
            == Some(manager::CardPlatform::PlayStation));
        self.start(
            ctx,
            "Checking the card\u{2019}s drive, then building and checking the new card…",
            move || import_job(&card, &folders, &save_file, ps1),
        );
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

/// A5 (review of #1378): an open card's drive, and every other place a step
/// reads or writes, is looked at afresh with a time limit first: one that
/// stopped answering since the card was opened refuses at once, plainly,
/// with nothing changed, instead of holding the step up.
fn places_answer(places: &[&Path]) -> Result<(), String> {
    places
        .iter()
        .try_for_each(|place| archivefs_core::bounded_paths::refuse_unless_answering(place))
}

fn backup_job(card: &Path, folders: &Folders) -> Outcome {
    let result = places_answer(&[card, &folders.backups]).and_then(|()| {
        backup::backup_card(card, &folders.backups).map_err(|error| error.to_string())
    });
    Outcome::Backup(result, backup::list_backups(&folders.backups))
}

fn export_job(card: &Path, folders: &Folders, save_name: &str, extension: &str) -> Outcome {
    let result = places_answer(&[card, &folders.exports])
        .and_then(|()| std::fs::create_dir_all(&folders.exports).map_err(|error| error.to_string()))
        .and_then(|()| {
            let destination = unused_name(&folders.exports, save_name, extension);
            manager::export_save(card, save_name, &destination).map_err(|error| error.to_string())
        });
    Outcome::Export(result)
}

fn import_job(card: &Path, folders: &Folders, save_file: &Path, ps1: bool) -> Outcome {
    let result = places_answer(&[card, save_file, &folders.copies])
        .and_then(|()| std::fs::create_dir_all(&folders.copies).map_err(|error| error.to_string()))
        .and_then(|()| {
            let stem = format!("{}-with-{}", file_stem(card), file_stem(save_file));
            // A PS1 result is always a plain 128 KB image.
            let extension = if ps1 {
                "mcd".to_string()
            } else {
                card.extension()
                    .map(|extension| extension.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "ps2".into())
            };
            let new_card = unused_name(&folders.copies, &stem, &extension);
            manager::import_save_into_copy(card, save_file, &new_card)
                .map_err(|error| error.to_string())
        });
    Outcome::Import(result)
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
    // Said beside the card's own buttons too: the line at the top of the page
    // is out of sight once the person has scrolled down to the card.
    let busy_now = state.busy;
    use crate::ui::page_kit;
    page_kit::page_header(ui, "Memory Cards", INTRO, None);
    ui.collapsing("About this page", |ui| {
        ui.label(MORE);
    });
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
    if total == 0 && idle && state.unavailable.is_empty() {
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
    // "Card 1", "Card 2": a card with no game of its own is named by its
    // console and its place among that console's cards.
    let mut ordinals: HashMap<PathBuf, usize> = HashMap::new();
    let mut per_console: HashMap<super::card_picture::CardLook, usize> = HashMap::new();
    for found in &state.cards {
        let next = per_console
            .entry(super::card_picture::CardLook::of(found.format))
            .or_insert(0);
        *next += 1;
        ordinals.insert(found.path.clone(), *next);
    }
    for card in &state.seen {
        let next = per_console.entry(seen_look(card)).or_insert(0);
        *next += 1;
        ordinals.insert(card.path.clone(), *next);
    }
    if !state.list_view {
        let selected_path = state.selected.clone();
        let (gists, art, pictures) = (&state.gists, &state.art, &mut state.pictures);
        let count = shown.len() + seen.len();
        // The grid is given a little less than the page: a tile must never be
        // cut by the edge of the window or the scroll bar.
        let width = (ui.available_width() - 20.0).max(240.0);
        ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
            page_kit::card_grid(ui, "memory-card-tiles", 220.0, count, |ui, index| {
                if let Some(found) = shown.get(index) {
                    let selected = selected_path.as_ref() == Some(&found.path);
                    let gist = gists.get(&found.path);
                    let covers = gist.map_or_else(Vec::new, |gist| {
                        art.find(super::card_picture::CardLook::of(found.format), &gist.games)
                    });
                    let artwork = artwork.as_deref_mut();
                    let ordinal = ordinals.get(&found.path).copied().unwrap_or(1);
                    if card_tile(
                        ui,
                        found,
                        &TileState {
                            gist,
                            selected,
                            covers: &covers,
                            ordinal,
                        },
                        artwork,
                        pictures,
                    ) && idle
                    {
                        open = Some(found.path.clone());
                    }
                } else {
                    let card = seen[index - shown.len()];
                    let covers = art.find(seen_look(card), &super::card_art::for_seen(card));
                    let ordinal = ordinals.get(&card.path).copied().unwrap_or(1);
                    seen_tile(ui, card, &covers, ordinal, artwork.as_deref_mut(), pictures);
                }
            });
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
    if !state.not_checked.is_empty() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "{} card(s) are kept from the last search: their drive did not answer or is disconnected, so they were not checked now and cannot be opened or changed until it answers. Refresh tries again.",
                state.not_checked.len()
            ),
        );
    }
    if let Some(path) = open {
        if state.not_checked.contains(&path) {
            state.message = Some((
                false,
                "This card's drive did not answer or is disconnected, so it was not opened. Nothing was changed; Refresh tries again.".into(),
            ));
        } else {
            state.open(ui.ctx(), path);
        }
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
                let look = super::card_picture::CardLook::of(report.format);
                let gist = state.gists.get(path);
                let covers = gist.map_or_else(Vec::new, |gist| state.art.find(look, &gist.games));
                let ordinal = ordinals.get(path).copied().unwrap_or(1);
                ui.heading(card_heading(look, gist, &covers, ordinal))
                    .on_hover_text(
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    );
                ui.horizontal(|ui| {
                    let (label, tone) = match report.health {
                        CardHealth::Healthy => ("Readable", StatusTone::Success),
                        CardHealth::Warnings => ("Read with warnings", StatusTone::Warning),
                        CardHealth::Unreadable => ("Not readable", StatusTone::Blocked),
                    };
                    status_badge(ui, label, tone);
                    ui.label(size_text(report.size_bytes));
                    if let Some(free) = &report.free_space {
                        ui.label(free);
                    }
                    if let Some(emulator) = state
                        .cards
                        .iter()
                        .find(|found| &found.path == path)
                        .and_then(|found| found.emulator.as_deref())
                    {
                        ui.label(format!("Used by {emulator}"));
                    }
                });
                // Where the file is, what kind it is and how it was read:
                // for the curious, one click away.
                ui.collapsing("Details", |ui| {
                    ui.label(path.display().to_string());
                    ui.label(report.format.label());
                    if report.readers_agree.is_some() {
                        ui.label("Two independent readers agree on what is on this card.");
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
                if let Some(busy) = busy_now {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(busy);
                    });
                }
                ui.add_space(6.0);
                ui.strong(format!("Saves ({})", report.saves.len()));
                // A long title is shortened (the whole is on hover) so the
                // other columns and the Export buttons always stay on the page.
                let title_width = (ui.available_width() - 640.0).max(160.0);
                egui::Grid::new("memory_card_saves")
                    .striped(true)
                    .num_columns(6)
                    .show(ui, |ui| {
                        for heading in ["Title", "Game code", "Region", "Size", "Date", ""] {
                            ui.label(egui::RichText::new(heading).small().strong());
                        }
                        ui.end_row();
                        for save in &report.saves {
                            ui.horizontal(|ui| {
                                ui.set_max_width(title_width);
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
                                let title =
                                    save.title.as_deref().unwrap_or("(no title in the save)");
                                ui.add(egui::Label::new(title).truncate())
                                    .on_hover_text(format!(
                                        "{title}\nName on the card: {}",
                                        save.name
                                    ));
                            });
                            ui.label(save.product_code.as_deref().unwrap_or("-"));
                            ui.label(save.region.unwrap_or("-"));
                            ui.label(match (save.blocks, save.file_count) {
                                (Some(1), _) => "1 block".to_string(),
                                (Some(blocks), _) => format!("{blocks} blocks"),
                                (None, Some(files)) => {
                                    format!(
                                        "{} · {files} {}",
                                        size_text(save.size_bytes),
                                        if files == 1 { "file" } else { "files" }
                                    )
                                }
                                (None, None) => size_text(save.size_bytes),
                            });
                            ui.label(save.modified.as_deref().map_or("-", |time| time))
                                .on_hover_text(
                                    "When the save was last written, by the card's own clock \
                                     (a dash: the card stores no date).",
                                );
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
                    if let Some(busy) = busy_now {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(busy);
                        });
                    }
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
        CardLook::Saturn => "Saturn",
        CardLook::Xbox => "Xbox",
        CardLook::Handheld => "3DS",
        CardLook::Psp => "PSP",
        CardLook::Vita => "PS Vita",
        CardLook::Floppy => "Save disk",
        CardLook::Other => "Other",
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

/// What `tile_art` shows: the card itself, large, and beside it the pictures
/// of what is on it.
struct TileFacts<'a> {
    look: super::card_picture::CardLook,
    covers: &'a [super::card_art::Match],
    /// The pictures the saves carry: shown first.
    icons: &'a [VmuIcon],
    /// Saves on the card, for the "+N" after the pictures shown.
    saves: usize,
    /// Names this tile among all the tiles, for the picture cache.
    key: &'a str,
    /// A card with nothing on it is drawn quieter.
    quiet: bool,
}

/// Pictures shown beside the card; a fourth place says how many more saves.
const SAVE_PICTURES: usize = 3;

/// The card's own picture, as large as in the earlier tiles (96 px): it is the
/// main thing on the tile. Beside it, in two columns, the saves' own pictures
/// (up to three, then "+N"), or the covers of the games on it.
fn tile_art(
    ui: &mut egui::Ui,
    facts: &TileFacts,
    artwork: Option<&mut super::artwork::Artwork>,
    icon_pictures: &mut super::save_icon::SaveIcons,
) {
    use super::artwork::Picture;
    // The drawing fills about 60-80 % of its picture file (glow and margin),
    // so the file is drawn at 130 px for a card about 96 px high; the glow
    // may run a little under the text.
    const CARD: f32 = 130.0;
    const ROW: f32 = 104.0;
    const PIC: f32 = 44.0;
    const GAP: f32 = 6.0;
    let (look, covers) = (facts.look, facts.covers);
    let (row, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::hover());
    let icons = &facts.icons[..facts.icons.len().min(SAVE_PICTURES)];
    let mut pictures = Vec::new();
    // A game's cover stands for a save of it: an empty card (a per-game card
    // is named after its game) shows the card alone, never a game it does not
    // hold (owner 2026-12-25: artwork on cards marked Empty).
    if let Some(artwork) = artwork
        && facts.saves > 0
        && ui.is_rect_visible(row)
    {
        for cover in covers.iter().take(SAVE_PICTURES - icons.len()) {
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
    let shown = icons.len() + pictures.len();
    let more = if shown > 0 {
        facts.saves.saturating_sub(shown)
    } else {
        0
    };
    let places = shown + usize::from(more > 0);
    let beside = if places == 0 {
        0.0
    } else {
        GAP + PIC * 2.0 + 4.0
    };
    let left = row.center().x - (CARD + beside) / 2.0;
    let card = egui::Rect::from_min_size(
        egui::pos2(left, row.center().y - CARD / 2.0),
        egui::Vec2::splat(CARD),
    );
    let tint = if facts.quiet {
        egui::Color32::from_white_alpha(110)
    } else {
        egui::Color32::WHITE
    };
    super::card_picture::paint_tinted(ui.painter(), card, look, tint);
    ui.interact(card, ui.next_auto_id(), egui::Sense::hover())
        .on_hover_text(look.label());
    // Place `n` of up to four: two columns, two rows, beside the card.
    let place = |n: usize| {
        let (column, line) = ((n % 2) as f32, (n / 2) as f32);
        egui::Rect::from_min_size(
            egui::pos2(
                left + CARD + GAP + column * (PIC + 4.0),
                row.top() + 3.0 + line * (PIC + 4.0),
            ),
            egui::Vec2::splat(PIC),
        )
    };
    for (at, icon) in icons.iter().enumerate() {
        let rect = place(at);
        ui.painter()
            .rect_filled(rect, 4.0, crate::ui::theme::deep_fill(ui));
        icon_pictures.paint_in(ui, rect, &format!("{}:{at}", facts.key), icon);
        ui.interact(rect, ui.id().with(("save-icon", at)), egui::Sense::hover())
            .on_hover_text("The picture this save carries");
    }
    for (at, (cover, texture)) in pictures.into_iter().enumerate() {
        let rect = place(icons.len() + at);
        ui.painter()
            .rect_filled(rect, 4.0, crate::ui::theme::deep_fill(ui));
        if let Some((texture, natural)) = texture {
            let factor = (PIC / natural.x).min(PIC / natural.y);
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
    if more > 0 {
        let rect = place(shown);
        ui.painter()
            .rect_filled(rect, 4.0, crate::ui::theme::deep_fill(ui));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("+{more}"),
            egui::FontId::proportional(16.0),
            crate::ui::theme::blue::SECONDARY_TEXT,
        );
        ui.interact(rect, ui.id().with("more-saves"), egui::Sense::hover())
            .on_hover_text(format!("{more} more saves on this card"));
    }
}

/// The name a card goes by: the game it is for when it is for one game (the
/// library's own name for it when the code is verified, else the title its
/// save carries), otherwise its console and its place among that console's
/// cards. The file name is never the title; it is on hover.
fn card_name(
    look: super::card_picture::CardLook,
    by_game_title: Option<&str>,
    covers: &[super::card_art::Match],
    ordinal: usize,
) -> String {
    if let [only] = covers
        && !only.by_name
    {
        return only.title.clone();
    }
    if let Some(title) = by_game_title.filter(|title| !title.trim().is_empty()) {
        return title.to_string();
    }
    match console_name(look) {
        "Other" => format!("Memory card {ordinal}"),
        name => format!("{name} card {ordinal}"),
    }
}

/// The name of a card found in a save folder, from what was read from it.
fn card_heading(
    look: super::card_picture::CardLook,
    gist: Option<&Gist>,
    covers: &[super::card_art::Match],
    ordinal: usize,
) -> String {
    // One game's card (or a VMU, whose files are per game) is named after
    // the game; a card holding several saves has no one game to name.
    let count = gist.and_then(|gist| gist.saves).unwrap_or(0);
    let by_game = count == 1 || (look == super::card_picture::CardLook::Vmu && count > 0);
    card_name(
        look,
        gist.and_then(|gist| gist.title.as_deref())
            .filter(|_| by_game),
        if by_game { covers } else { &[] },
        ordinal,
    )
}

/// For an empty card named after a game: which game it was made for, said in
/// words (its cover is not shown: that would look like a save).
fn empty_card_for(saves: usize, read: bool, covers: &[super::card_art::Match]) -> Option<String> {
    let game = covers.first().filter(|_| read && saves == 0)?;
    Some(format!("Card for {} · nothing saved on it yet", game.title))
}

/// How a tile is wrapped: what it needs besides the card itself.
struct TileState<'a> {
    gist: Option<&'a Gist>,
    selected: bool,
    covers: &'a [super::card_art::Match],
    ordinal: usize,
}

/// Makes the whole tile one button: hover or keyboard focus outlines it and
/// says "Open"; a click opens the card. Returns true on a click.
fn tile_button(ui: &mut egui::Ui, name: &str, selected: bool) -> bool {
    // The whole width of the tile, from its top to the end of its content.
    let (content, full) = (ui.min_rect(), ui.max_rect());
    let rect = egui::Rect::from_min_max(
        egui::pos2(full.left(), content.top()),
        egui::pos2(full.right(), content.bottom()),
    )
    .expand(12.0);
    let response = ui.interact(rect, ui.id().with("tile-button"), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Open {name}"))
    });
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            12.0,
            egui::Stroke::new(1.5_f32, crate::ui::theme::blue::SELECTED_OUTLINE),
            egui::StrokeKind::Inside,
        );
    }
    let label = if selected {
        Some("Showing")
    } else if response.hovered() || response.has_focus() {
        Some("Open")
    } else {
        None
    };
    if let Some(label) = label {
        ui.painter().text(
            rect.center_bottom() - egui::vec2(0.0, 10.0),
            egui::Align2::CENTER_BOTTOM,
            label,
            egui::FontId::proportional(13.0),
            crate::ui::theme::blue::ACCENT,
        );
    }
    response.clicked()
}

/// A card EmuWiz can list but not open yet, as a tile like the others.
fn seen_tile(
    ui: &mut egui::Ui,
    card: &archivefs_core::memory_card_manager::seen_cards::SeenCard,
    covers: &[super::card_art::Match],
    ordinal: usize,
    artwork: Option<&mut super::artwork::Artwork>,
    pictures: &mut super::save_icon::SaveIcons,
) {
    let look = seen_look(card);
    let name = card_name(look, None, covers, ordinal);
    ui.vertical_centered(|ui| {
        let facts = TileFacts {
            look,
            covers,
            icons: &[],
            saves: card.lines.len(),
            key: "",
            quiet: card.lines.is_empty(),
        };
        tile_art(ui, &facts, artwork, pictures);
        super::title_fit::title_label(ui, &name, crate::ui::theme::TextRole::CardTitle, 2);
        let saves = match card.lines.len() {
            1 => "1 save".to_string(),
            count => format!("{count} saves"),
        };
        ui.add(egui::Label::new(
            egui::RichText::new(format!(
                "{} · {saves} · {}",
                console_name(look),
                size_text(card.size_bytes).replace(' ', "\u{a0}")
            ))
            .small()
            .weak(),
        ))
        .on_hover_text(format!(
            "{}\n{} · {}\nCannot be opened yet: {}",
            card.path.display(),
            card.emulator,
            card.device.label(),
            card.device.plan()
        ));
        ui.add(egui::Label::new(
            egui::RichText::new("Cannot be opened yet. Pictures from its saves are not shown yet.")
                .small()
                .weak(),
        ));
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
/// its name, what is on it in one line. The whole tile opens the card.
/// Returns true when it was clicked.
fn card_tile(
    ui: &mut egui::Ui,
    found: &FoundCard,
    state: &TileState,
    artwork: Option<&mut super::artwork::Artwork>,
    pictures: &mut super::save_icon::SaveIcons,
) -> bool {
    let (gist, covers) = (state.gist, state.covers);
    let file = found
        .path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let look = super::card_picture::CardLook::of(found.format);
    let count = gist.and_then(|gist| gist.saves).unwrap_or(0);
    let title = gist.and_then(|gist| gist.title.clone());
    let heading = card_heading(look, gist, covers, state.ordinal);
    let generic = card_name(look, None, &[], state.ordinal);
    let saves = match gist.and_then(|gist| gist.saves) {
        Some(0) => "Empty".to_string(),
        Some(1) => "1 save".to_string(),
        Some(count) => format!("{count} saves"),
        None => "Contents not read".to_string(),
    };
    let mut open = false;
    ui.vertical_centered(|ui| {
        let key = found.path.display().to_string();
        let facts = TileFacts {
            look,
            covers,
            icons: gist.map_or(&[][..], |gist| &gist.icons[..]),
            saves: count,
            key: &key,
            quiet: count == 0 && gist.is_some_and(|gist| gist.saves == Some(0)),
        };
        tile_art(ui, &facts, artwork, pictures);
        // The whole name on two lines; the file it comes from is on hover.
        // The heading is always the card; the game on it is named beneath.
        super::title_fit::title_label(ui, &generic, crate::ui::theme::TextRole::CardTitle, 2);
        if heading != generic {
            ui.add(egui::Label::new(egui::RichText::new(&heading).small()).truncate())
                .on_hover_text("The game this card is for");
        }
        let line = format!(
            "{} · {saves} · {}",
            console_name(look),
            size_text(found.size_bytes).replace(' ', "\u{a0}")
        );
        let mut hover = format!(
            "{file}\n{}\n{}",
            found.path.display(),
            found.emulator.as_deref().unwrap_or("Folder")
        );
        if let Some(free) = gist.and_then(|gist| gist.free.as_deref()) {
            hover.push_str(&format!("\n{free}"));
        }
        if let Some(changed) = gist.and_then(|gist| gist.changed.as_deref()) {
            hover.push_str(&format!("\nChanged {changed}"));
        }
        ui.add(egui::Label::new(egui::RichText::new(line).small().weak()))
            .on_hover_text(hover);
        if let Some(made_for) = empty_card_for(count, gist.is_some(), covers) {
            ui.add(egui::Label::new(egui::RichText::new(made_for).small().weak()).truncate())
                .on_hover_text("The card is named after this game; nothing is saved on it yet.");
        }
        // Under a one-save heading the console line says all; for several
        // saves the first game is named beneath.
        if let (Some(first), true) = (&title, count > 1) {
            let more = format!("{first} + {} more", count - 1);
            ui.add(egui::Label::new(egui::RichText::new(more).small().weak()).truncate());
        }
        ui.add_space(14.0);
        if tile_button(ui, &heading, state.selected) {
            open = true;
        }
    });
    open
}

#[cfg(test)]
#[path = "memory_cards_tests.rs"]
pub(super) mod tests;

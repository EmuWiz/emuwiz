//! What is left on Identify Games, and the list each of its numbers opens.
//!
//! Every number and every list comes from the one count of the collection
//! (`collection_counts`), the same one Activity shows, so a number opens
//! exactly the games it counted. Only two kinds need a person: a title to
//! choose where the contents match several exactly, and the system of a folder
//! whose name does not say it. The rest is shown quietly, as a result.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use archivefs_core::dat::catalogue_support::platform_catalogue_support;
use archivefs_core::dat::collection_counts::{CollectionCounts, WaitingFor};
use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
use archivefs_core::dat::model::DatEcosystem;
use archivefs_core::dat::open_decisions::{FolderSystem, OpenTitle, UnknownFolder};
use eframe::egui;

use super::super::App;
use super::super::activity::CancelPolicy;
use super::super::backend::Command;
use super::super::library::{UNKNOWN_PLATFORM, canonical_platform_name};
use super::super::routes::{Route, Section};
use super::NotConfirmedRows;
use crate::ui::page_kit::{self, ListRow};
use crate::ui::theme;

/// A list one of the page's numbers opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) enum Listed {
    /// Exact contents, several titles.
    Titles,
    /// Folders whose games have no system.
    Folders,
    /// Checked, but the catalogues do not confirm it.
    NotConfirmed,
    /// Checked, and in no installed catalogue.
    InNoCatalogue,
    /// Compared with special lists only: their system has no normal one.
    SpecialListsOnly,
}

impl Listed {
    /// The list's name in the breadcrumb ("Library / Identify Games / …").
    pub(in crate::gui_v2) fn crumb(self) -> &'static str {
        match self {
            Self::Titles => "Which title is yours?",
            Self::Folders => "Folders without a system",
            Self::NotConfirmed => "Not confirmed",
            Self::InNoCatalogue => "No catalogue match",
            Self::SpecialListsOnly => "Special lists only",
        }
    }
}

/// One line of "What is left".
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Point {
    pub listed: Listed,
    /// A person is needed. Everything else is a result.
    pub decision: bool,
    pub words: String,
    pub detail: &'static str,
    pub button: &'static str,
}

fn number(n: usize) -> String {
    super::super::job_card::count(n as u64)
}

pub(super) fn games(n: usize) -> String {
    format!("{} {}", number(n), if n == 1 { "game" } else { "games" })
}

/// What is left, decisions first. `titles` is given apart because titles just
/// chosen are left out before the next count.
pub(super) fn what_is_left(counts: &CollectionCounts, titles: usize) -> Vec<Point> {
    let mut points = Vec::new();
    if titles > 0 {
        points.push(Point {
            listed: Listed::Titles,
            decision: true,
            words: format!(
                "{} {} listed under more than one title",
                games(titles),
                if titles == 1 { "is" } else { "are" }
            ),
            detail: "The contents match exactly, so the game is certain. You only say which title is yours.",
            button: "Choose the titles",
        });
    }
    let folders = counts.decisions.folders_to_ask().count();
    if folders > 0 {
        points.push(Point {
            listed: Listed::Folders,
            decision: true,
            words: format!(
                "{} no system yet ({})",
                if folders == 1 {
                    "1 folder has".to_string()
                } else {
                    format!("{} folders have", number(folders))
                },
                games(counts.decisions.games_to_ask())
            ),
            detail: "Usually one answer per folder; a folder with mixed files asks once for each kind.",
            button: "Show the folders",
        });
    }
    let answered: Vec<_> = counts.decisions.folders_not_used().collect();
    if !answered.is_empty() {
        let left: usize = answered.iter().map(|folder| folder.games.len()).sum();
        points.push(Point {
            listed: Listed::Folders,
            decision: false,
            words: format!(
                "{} left out in {} that already {} a system",
                games(left),
                if answered.len() == 1 {
                    "1 folder".to_string()
                } else {
                    format!("{} folders", number(answered.len()))
                },
                if answered.len() == 1 { "has" } else { "have" }
            ),
            detail: "Nothing to decide. Each folder says which files and why.",
            button: "See why",
        });
    }
    // Those still wait for a normal list, as the catalogue page says.
    let (special_unlisted, special_unsettled) = counts.compared_with_special_lists();
    let unlisted = counts.all.checked_no_match.saturating_sub(special_unlisted);
    let unsettled = counts
        .all
        .checked_unsettled
        .saturating_sub(special_unsettled);
    if unlisted > 0 {
        points.push(Point {
            listed: Listed::InNoCatalogue,
            decision: false,
            words: format!(
                "{} checked, no catalogue match",
                games(unlisted)
            ),
            detail: "Nothing to decide, and you can still play them. See which catalogue could list more of them.",
            button: "Show by system",
        });
    }
    if unsettled > 0 {
        points.push(Point {
            listed: Listed::NotConfirmed,
            decision: false,
            words: format!("{} checked, but not confirmed", games(unsettled)),
            detail: "Nothing to decide. Each one says why.",
            button: "Show them",
        });
    }
    let special = special_unlisted + special_unsettled;
    if special > 0 {
        points.push(Point {
            listed: Listed::SpecialListsOnly,
            decision: false,
            words: format!("{} checked with special lists only", games(special)),
            detail: "Their system has no normal game list yet. When you add one, they are checked again by themselves.",
            button: "Show by system",
        });
    }
    points
}

/// The records a scan found gone from their place, said once and never asked
/// about. A drive that is only away is not among them: a record is marked gone
/// only by a complete scan of the same drive.
pub(super) fn gone_words(counts: &CollectionCounts) -> Option<String> {
    let gone = counts.all.file_moved;
    if gone == 0 {
        return None;
    }
    let no_system = counts
        .by_system
        .get("(no system)")
        .map_or(0, |part| part.file_moved);
    let records = if gone == 1 { "record" } else { "records" };
    let mut words = format!(
        "{} old {records} whose file is no longer there",
        number(gone)
    );
    if no_system > 0 {
        words.push_str(&format!(
            " ({} of them never had a system)",
            number(no_system)
        ));
    }
    Some(words)
}

/// The catalogue families that list games of `system` but have given no result
/// for it yet.
pub(super) fn families_missing(counts: &CollectionCounts, system: &str) -> Vec<DatEcosystem> {
    let used = counts.families_used.get(system);
    platform_catalogue_support(system, &Default::default(), &Default::default())
        .ecosystems
        .into_iter()
        .filter(|family| used.is_none_or(|used| !used.contains(family)))
        .collect()
}

/// What can be done about games of a system that are in no catalogue.
pub(super) fn unlisted_help(used: &[DatEcosystem], missing: &[DatEcosystem]) -> String {
    let names = |families: &[DatEcosystem]| {
        families
            .iter()
            .map(|family| family.label())
            .collect::<Vec<_>>()
            .join(" and ")
    };
    let checked = if used.is_empty() {
        String::new()
    } else {
        format!("Checked with {}. ", names(used))
    };
    if missing.is_empty() {
        format!(
            "{checked}No other catalogue is known for this system. These may be changed copies, homebrew or releases nobody has listed yet."
        )
    } else {
        format!(
            "{checked}Not used here yet: {}. It may know some of these.",
            names(missing)
        )
    }
}

/// A title to save for a game, chosen by the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) struct TitleToSave {
    pub archive_id: i64,
    pub source_id: String,
    pub title: String,
}

/// What saving several titles did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::gui_v2) struct TitlesSaved {
    pub done: Vec<TitleToSave>,
    /// Those that stayed as they were, each with its reason.
    pub stayed: Vec<(TitleToSave, String)>,
    pub undone: bool,
}

impl TitlesSaved {
    pub(in crate::gui_v2) fn sentence(&self) -> String {
        let titles = |n: usize| format!("{n} title{}", if n == 1 { "" } else { "s" });
        let mut said = Vec::new();
        if !self.done.is_empty() {
            said.push(format!(
                "{} {}. No game file was changed.",
                titles(self.done.len()),
                if self.undone {
                    "taken back"
                } else {
                    "saved as your choice"
                }
            ));
        }
        if !self.stayed.is_empty() {
            said.push(format!(
                "{} stayed as {}.",
                titles(self.stayed.len()),
                if self.stayed.len() == 1 {
                    "it was"
                } else {
                    "they were"
                }
            ));
        }
        said.join(" ")
    }
}

/// Said when a title was changed again after it was chosen: taking the first
/// choice back would lose the newer one.
const CHANGED_SINCE: &str = "it was changed again since, so your newer answer is kept";

/// Saves (or takes back) each title on its own, so one that no longer applies
/// never stops the others. Taking back touches only a game that still has
/// exactly the title chosen here. Only the saved results change.
pub(in crate::gui_v2) fn save_titles_at(
    database_path: &Path,
    titles: Vec<TitleToSave>,
    undo: bool,
) -> TitlesSaved {
    let mut saved = TitlesSaved {
        undone: undo,
        ..Default::default()
    };
    for title in titles {
        match save_one(database_path, &title, undo) {
            Ok(()) => saved.done.push(title),
            Err(why) => {
                let why = why.trim_start_matches("database error: ").to_string();
                saved.stayed.push((title, why));
            }
        }
    }
    saved
}

fn save_one(database_path: &Path, title: &TitleToSave, undo: bool) -> Result<(), String> {
    use super::super::identity_review_page::{choose_title_at, undo_title_at};
    let (id, source) = (title.archive_id, title.source_id.as_str());
    if !undo {
        return choose_title_at(database_path, id, source, &title.title);
    }
    let still_chosen = archivefs_core::Database::open_read_only(database_path)
        .and_then(|database| database.library_dat_identity_for_item(id, source))
        .map_err(|error| error.to_string())?
        .and_then(|saved| saved.person_choice)
        .is_some_and(|choice| choice.title == title.title);
    if !still_chosen {
        return Err(CHANGED_SINCE.into());
    }
    undo_title_at(database_path, id, source)
}

/// The titles a file's own name points at, ready to save.
pub(super) fn suggested(titles: &[OpenTitle]) -> Vec<TitleToSave> {
    titles
        .iter()
        .filter_map(|open| {
            Some(TitleToSave {
                archive_id: open.archive_id,
                source_id: open.source_id.clone(),
                title: open.suggested.clone()?,
            })
        })
        .collect()
}

pub(super) fn folder_words(folder: &UnknownFolder) -> String {
    let name = |platform: &str| archivefs_core::platform::display_name_for(platform).to_string();
    match &folder.system {
        FolderSystem::Ask(reason) => reason.clone(),
        FolderSystem::ConfirmedButNotUsed {
            platform,
            wrong_kind: true,
        } => {
            let kinds: Vec<&str> = folder.kinds.iter().map(String::as_str).collect();
            let kinds = match kinds.as_slice() {
                [] => "files of this kind".to_string(),
                kinds => format!("{} files", kinds.join(", ")),
            };
            format!(
                "The folder is set to {0}, but {0} does not use {kinds}, so they were left out.",
                name(platform)
            )
        }
        FolderSystem::ConfirmedButNotUsed { platform, .. } => format!(
            "The folder is set to {}, but that does not apply to these files now. Another drive may be at this place.",
            name(platform)
        ),
    }
}

/// What a click on a list asked for.
enum Pressed {
    Save(Vec<TitleToSave>),
    Undo(Vec<TitleToSave>),
    Go(Route),
    /// Detect Systems at a folder that has this system already.
    FolderSystem(PathBuf, String),
    /// Detect Systems at the question about this folder.
    AskFolder(PathBuf),
    System(String),
}

impl App {
    /// Opens Identify Games on one of its lists.
    pub(in crate::gui_v2) fn open_identify_list(&mut self, listed: Listed) {
        self.identify_games.listed = Some(listed);
        self.check_platform = None;
        self.verification = None;
        self.go(Route::Section(Section::Check));
    }

    /// The titles that still wait: those of the count, without the ones saved
    /// since it was made.
    /// How many titles are open, counted without copying the list (the page
    /// asks every frame; the list holds one entry per game that needs a choice).
    pub(in crate::gui_v2) fn open_title_count(&self) -> usize {
        let Some(counts) = &self.auto_identify.counts else {
            return 0;
        };
        let since = self
            .identify_games
            .titles_saved
            .as_ref()
            .filter(|(made, saved)| *made == self.auto_identify.counts_made && !saved.undone)
            .map(|(_, saved)| saved.done.as_slice())
            .unwrap_or_default();
        if since.is_empty() {
            return counts.decisions.titles.len();
        }
        counts
            .decisions
            .titles
            .iter()
            .filter(|open| {
                !since
                    .iter()
                    .any(|saved| saved.archive_id == open.archive_id)
            })
            .count()
    }

    pub(super) fn open_titles(&self) -> Vec<OpenTitle> {
        let Some(counts) = &self.auto_identify.counts else {
            return Vec::new();
        };
        let since = self
            .identify_games
            .titles_saved
            .as_ref()
            .filter(|(made, saved)| *made == self.auto_identify.counts_made && !saved.undone)
            .map(|(_, saved)| saved.done.as_slice())
            .unwrap_or_default();
        counts
            .decisions
            .titles
            .iter()
            .filter(|open| {
                !since
                    .iter()
                    .any(|saved| saved.archive_id == open.archive_id)
            })
            .cloned()
            .collect()
    }

    /// Whether the numbers on this page are final for now. The one place that
    /// decides it: while it says no, the page says "Checking". Folders may
    /// still get their system from their names, and then the library is read
    /// again.
    pub(in crate::gui_v2) fn identify_settled(&self) -> bool {
        self.library.settled()
            && !self.folder_names_running
            && !self.folder_names_reload
            && self.auto_identify.counts.is_some()
            && !self.auto_identify.counting_again()
    }

    /// "What is left": each number with the button that opens its games. No
    /// number is shown before the games were counted.
    pub(in crate::gui_v2) fn identify_what_is_left(&mut self, ui: &mut egui::Ui) {
        let titles = self.open_title_count();
        let Some(counts) = &self.auto_identify.counts else {
            if !self.library.games.is_empty() {
                ui.label("Checking\u{2026} What is left for you appears here when your games are counted.");
                ui.add_space(8.0);
            }
            return;
        };
        let points = what_is_left(counts, titles);
        if !self.identify_settled() {
            ui.label(
                "Checking\u{2026} these numbers are from the last count and may still change.",
            );
        }
        let gone = gone_words(counts);
        if points.is_empty() && gone.is_none() {
            return;
        }
        let mut open = None;
        let mut see_gone = false;
        page_kit::card_frame(ui, |ui| {
            ui.set_min_width(ui.available_width());
            page_kit::section_title(ui, "What is left");
            for point in &points {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let pressed = if point.decision {
                        page_kit::status_chip(ui, "Needs you", page_kit::Chip::Attention);
                        ui.strong(&point.words);
                        page_kit::primary_button(ui, point.button)
                    } else {
                        ui.label(&point.words);
                        page_kit::secondary_button(ui, point.button)
                    };
                    if pressed.clicked() {
                        open = Some(point.listed);
                    }
                });
                ui.label(egui::RichText::new(point.detail).size(page_kit::SMALL));
            }
            if let Some(words) = &gone {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(words);
                    see_gone = page_kit::secondary_button(ui, "Show them").clicked();
                });
                ui.label(
                    egui::RichText::new(
                        "Not counted as games on this page, and nothing to decide here. They are kept for Undo and History; Game Library \u{203a} How your library adds up shows where every record is counted. Games on a drive that is only disconnected are not in this number.",
                    )
                    .size(page_kit::SMALL),
                );
            }
        });
        ui.add_space(8.0);
        if open.is_some() {
            self.identify_games.listed = open;
        }
        if see_gone {
            // The review of missing games lists them and can forget them. Its
            // look at the drives starts now; it changes nothing.
            self.problem_nav.focus_missing_review = true;
            self.go(Route::Section(Section::Problems));
            self.start_missing_preview();
        }
    }

    /// The list a number opened.
    pub(in crate::gui_v2) fn identify_list(&mut self, ui: &mut egui::Ui, listed: Listed) {
        // The way back is the page's name in the breadcrumb above (one way
        // back per level); Escape does the same.
        // The classic layout has no trail, so it keeps its button.
        if ui.input(|input| input.key_pressed(egui::Key::Escape))
            || (!self.simple.simple_navigation()
                && page_kit::secondary_button(ui, "Back to Identify Games").clicked())
        {
            self.identify_games.listed = None;
            return;
        }
        ui.add_space(6.0);
        if self.auto_identify.counts.is_none() {
            ui.label("Checking\u{2026} The list appears here when your games are counted.");
            return;
        }
        let pressed = match listed {
            Listed::Titles => self.titles_list(ui),
            Listed::Folders => self.folders_list(ui),
            Listed::InNoCatalogue => self.not_listed_list(ui),
            Listed::NotConfirmed => self.not_confirmed_list(ui),
            Listed::SpecialListsOnly => self.special_lists_list(ui),
        };
        match pressed {
            Some(Pressed::Save(titles)) => self.save_titles(titles, false),
            Some(Pressed::Undo(titles)) => self.save_titles(titles, true),
            Some(Pressed::Go(route)) => self.go(route),
            Some(Pressed::FolderSystem(folder, system)) => {
                self.open_folder_systems(Some((folder, system)));
            }
            Some(Pressed::AskFolder(folder)) => self.open_folder_question(folder),
            Some(Pressed::System(system)) => self.check_platform(system),
            None => {}
        }
    }

    fn save_titles(&mut self, choices: Vec<TitleToSave>, undo: bool) {
        if self.identify_games.titles_job.is_some() || choices.is_empty() {
            return;
        }
        let label = if undo {
            "Taking back your choice of titles"
        } else {
            "Saving your choice of titles"
        };
        let job = self.activity.queue_with(
            label,
            Route::Section(Section::Check),
            CancelPolicy::NotCancellable,
        );
        self.identify_games.titles_job = Some(job);
        self.send(job, Command::TitleChoices { choices, undo });
    }

    pub(in crate::gui_v2) fn finish_titles(&mut self, saved: TitlesSaved) {
        self.identify_games.titles_job = None;
        self.identify_games.titles_saved = Some((self.auto_identify.counts_made, saved));
        self.review.invalidate();
        self.load(false);
    }

    fn titles_list(&mut self, ui: &mut egui::Ui) -> Option<Pressed> {
        let titles = self.open_titles();
        let library = self.library.clone();
        let mut pressed = None;
        ui.label(theme::card_title("Which title is yours?"));
        ui.label("The contents of these files match a catalogue exactly, under more than one title. Your choice is saved as yours, and you can take it back. No game file is changed.");
        let busy = self.identify_games.titles_job.is_some();
        if let Some((_, saved)) = &self.identify_games.titles_saved {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.strong(saved.sentence());
                if !saved.undone
                    && !saved.done.is_empty()
                    && ui.add_enabled(!busy, egui::Button::new("Undo")).clicked()
                {
                    pressed = Some(Pressed::Undo(saved.done.clone()));
                }
            });
            for (title, why) in &saved.stayed {
                let name = library
                    .game(title.archive_id)
                    .map_or(title.title.as_str(), |game| game.title.as_str());
                ui.label(format!("{name}: {why}"));
            }
        }
        if titles.is_empty() {
            ui.label("No title waits for you.");
            return pressed;
        }
        let ready = suggested(&titles);
        ui.add_enabled_ui(!busy, |ui| {
            if ready.len() > 1 {
                ui.add_space(6.0);
                let label = format!(
                    "Choose the {} titles the file names agree with",
                    ready.len()
                );
                if page_kit::primary_button(ui, &label).clicked() {
                    pressed = Some(Pressed::Save(ready.clone()));
                }
            }
            ui.add_space(6.0);
            for open in &titles {
                let Some(game) = library.game(open.archive_id) else {
                    continue;
                };
                let system = archivefs_core::platform::display_name_for(&game.platform);
                let (says, actions): (String, &[&str]) = match &open.suggested {
                    Some(title) => (
                        format!("the file\u{2019}s name agrees with: {title}"),
                        &["This is mine", "See all titles"],
                    ),
                    None => (
                        "the file\u{2019}s name does not point at one title".into(),
                        &["See the titles"],
                    ),
                };
                let clicked = page_kit::list_row(
                    ui,
                    &ListRow {
                        name: &game.title,
                        subtitle: &format!("{system}: {says}"),
                        date: "",
                        actions,
                        icon: None,
                    },
                );
                match (clicked, &open.suggested) {
                    (Some(0), Some(_)) => {
                        pressed = Some(Pressed::Save(suggested(std::slice::from_ref(open))));
                    }
                    (Some(_), _) => {
                        pressed = Some(Pressed::Go(Route::ReviewIdentity(open.archive_id)));
                    }
                    (None, _) => {}
                }
            }
        });
        pressed
    }

    fn folders_list(&mut self, ui: &mut egui::Ui) -> Option<Pressed> {
        let decisions = &self.auto_identify.counts.as_ref()?.decisions;
        let mut pressed = None;
        ui.label(theme::card_title("Folders without a system"));
        ui.label("EmuWiz cannot check a game before it knows its system. Usually one answer per folder; a folder with mixed files asks once for each kind. No file is moved or changed.");
        ui.add_space(6.0);
        for folder in decisions
            .folders_to_ask()
            .chain(decisions.folders_not_used())
        {
            let name = folder.folder.file_name().map_or_else(
                || folder.folder.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let subtitle = format!("{}. {}", games(folder.games.len()), folder_words(folder));
            let actions: &[&str] = match folder.system {
                FolderSystem::ConfirmedButNotUsed { .. } => &["See the folder"],
                FolderSystem::Ask(_) => &["Say which system"],
            };
            let row = ListRow {
                name: &name,
                subtitle: &subtitle,
                date: "",
                actions,
                icon: None,
            };
            if page_kit::list_row(ui, &row).is_some() {
                // A folder with a system opens Detect Systems on that one,
                // where it can be taken back or changed.
                let at = folder.folder.clone();
                pressed = Some(match &folder.system {
                    FolderSystem::ConfirmedButNotUsed { platform, .. } => {
                        Pressed::FolderSystem(at, platform.clone())
                    }
                    FolderSystem::Ask(_) => Pressed::AskFolder(at),
                });
            }
        }
        pressed
    }

    fn not_listed_list(&mut self, ui: &mut egui::Ui) -> Option<Pressed> {
        let counts = self.auto_identify.counts.as_ref()?;
        let mut pressed = None;
        ui.label(theme::card_title("Checked, no catalogue match"));
        ui.label("EmuWiz read these files and no installed catalogue lists them. You can still play them. Nothing here waits for you.");
        ui.add_space(6.0);
        let mut systems: Vec<(&String, usize)> = counts
            .by_system
            .iter()
            .filter(|(system, part)| {
                part.checked_no_match > 0 && !counts.special_lists_only(system)
            })
            .map(|(system, part)| (system, part.checked_no_match))
            .collect();
        systems.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        for (system, unlisted) in systems {
            let used: Vec<DatEcosystem> = counts
                .families_used
                .get(system)
                .into_iter()
                .flatten()
                .copied()
                .collect();
            let missing = families_missing(counts, system);
            let subtitle = format!("{}. {}", games(unlisted), unlisted_help(&used, &missing));
            let actions: &[&str] = if missing.is_empty() {
                &["Show this system"]
            } else {
                &["Show this system", "Get a catalogue"]
            };
            let row = ListRow {
                name: archivefs_core::platform::display_name_for(system),
                subtitle: &subtitle,
                date: "",
                actions,
                icon: None,
            };
            match page_kit::list_row(ui, &row) {
                Some(0) => pressed = Some(Pressed::System(library_name(system))),
                Some(_) => pressed = Some(Pressed::Go(Route::Section(Section::Dat))),
                None => {}
            }
        }
        pressed
    }

    /// The systems whose games were compared with special lists only.
    fn special_lists_list(&mut self, ui: &mut egui::Ui) -> Option<Pressed> {
        let counts = self.auto_identify.counts.as_ref()?;
        let mut pressed = None;
        ui.label(theme::card_title("Checked with special lists only"));
        ui.label("The lists in use for these systems name updates, demos or rare discs, not the ordinary games. A normal game list can verify more. You can still play these games.");
        ui.add_space(6.0);
        let mut systems: Vec<(&String, usize)> = counts
            .by_system
            .iter()
            .filter(|(system, _)| counts.special_lists_only(system))
            .map(|(system, part)| (system, part.checked_no_match + part.checked_unsettled))
            .filter(|(_, compared)| *compared > 0)
            .collect();
        systems.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        for (system, compared) in systems {
            let subtitle = format!("{}.", games(compared));
            let row = ListRow {
                name: archivefs_core::platform::display_name_for(system),
                subtitle: &subtitle,
                date: "",
                actions: &["Show this system", "Get a catalogue"],
                icon: None,
            };
            match page_kit::list_row(ui, &row) {
                Some(0) => pressed = Some(Pressed::System(library_name(system))),
                Some(_) => pressed = Some(Pressed::Go(Route::Section(Section::Dat))),
                None => {}
            }
        }
        pressed
    }

    fn not_confirmed_list(&mut self, ui: &mut egui::Ui) -> Option<Pressed> {
        let rows = self.not_confirmed_rows();
        let longest = rows.iter().map(|(_, why)| why.chars().count()).max();
        let row = not_confirmed_row(longest.unwrap_or(0), ui.available_width());
        let mut pressed = None;
        ui.label(theme::card_title("Checked, but not confirmed"));
        ui.label("There is nothing to choose here. You can still play these games.");
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt("identify-not-confirmed")
            .max_height(560.0)
            .min_scrolled_height(560.0)
            .show_rows(ui, row, rows.len(), |ui, range| {
                for (id, why) in &rows[range] {
                    let Some(game) = self.library.game(*id) else {
                        continue;
                    };
                    let size = egui::vec2(ui.available_width(), row);
                    ui.allocate_ui(size, |ui| {
                        ui.set_min_height(row);
                        ui.horizontal(|ui| {
                            ui.strong(&game.title);
                            if ui.link("See why").clicked() {
                                pressed = Some(Pressed::Go(Route::ReviewIdentity(*id)));
                            }
                        });
                        ui.add(egui::Label::new(why).wrap());
                    });
                }
            });
        pressed
    }

    /// The games checked but not confirmed, each with its reason. Made once
    /// for each count, not on every frame.
    pub(in crate::gui_v2) fn not_confirmed_rows(&mut self) -> NotConfirmedRows {
        let made = self.identify_made();
        if let Some((cached, rows)) = &self.identify_games.not_confirmed
            && *cached == made
        {
            return rows.clone();
        }
        let mut rows = Vec::new();
        if let Some(counts) = &self.auto_identify.counts {
            let reasons: HashMap<i64, &str> = counts
                .decisions
                .nothing_to_choose
                .iter()
                .filter_map(|nothing| Some((nothing.archive_id, nothing.sentence.as_deref()?)))
                .collect();
            let special: std::collections::HashSet<String> = counts
                .by_system
                .keys()
                .filter(|system| counts.special_lists_only(system))
                .map(|system| library_name(system))
                .collect();
            let of_special = |id: i64| {
                let game = self.library.game(id);
                game.is_some_and(|game| special.contains(&game.platform))
            };
            rows.extend(
                counts
                    .by_game
                    .iter()
                    .filter(|(_, check)| matches!(check.why, CheckWhy::Unsettled(_)))
                    .filter(|(id, _)| special.is_empty() || !of_special(**id))
                    .map(|(id, check)| {
                        let why = reasons
                            .get(id)
                            .map_or_else(|| check.sentence(), |reason| (*reason).to_string());
                        (*id, why)
                    }),
            );
            rows.sort_unstable_by_key(|(id, _)| *id);
        }
        let rows = NotConfirmedRows::new(rows);
        self.identify_games.not_confirmed = Some((made, rows.clone()));
        rows
    }
}

/// Where a game stands in its system's list, with its short label. `None` for
/// a game that is not listed there: its file has gone from this place.
/// `special_lists_only` as in [`super::Tally`].
pub(super) fn row_label(check: &GameCheck, special_lists_only: bool) -> Option<(u8, &'static str)> {
    Some(match &check.why {
        CheckWhy::FileMoved => return None,
        CheckWhy::NoMatch | CheckWhy::Unsettled(_) if special_lists_only => {
            (4, "checked with special lists only")
        }
        CheckWhy::NeedsChoice => (0, "needs you: which title is yours?"),
        CheckWhy::Waiting(WaitingFor::SystemKnown) => (1, "has no system yet"),
        CheckWhy::Unsettled(_) => (2, "checked, not confirmed"),
        CheckWhy::Ready => (3, "awaiting first check"),
        CheckWhy::TriedAgainLater => (3, "awaiting first check; tried again by itself"),
        CheckWhy::NeedsCheckingAgain | CheckWhy::CheckedAgainLater => {
            (3, archivefs_core::dat::game_check::CHECKED_BEFORE)
        }
        CheckWhy::Waiting(WaitingFor::Catalogue) => (4, "no suitable catalogue available"),
        CheckWhy::Waiting(WaitingFor::KindNotListed) => (4, "no list covers this kind of file"),
        CheckWhy::Waiting(WaitingFor::FileAccess) => (4, "file not reachable now"),
        CheckWhy::Waiting(WaitingFor::NetworkStorage) => {
            (4, "on network storage, read when you ask")
        }
        CheckWhy::NoMatch => (5, "checked, no catalogue match"),
    })
}

/// A system of the count under the name the Library uses for it.
pub(super) fn library_name(system: &str) -> String {
    if system == "(no system)" {
        UNKNOWN_PLATFORM.to_string()
    } else {
        canonical_platform_name(Some(system))
    }
}

/// The height of one row of the games not confirmed: the title, and the
/// longest reason in full at this width (every row of the list is as high).
fn not_confirmed_row(longest: usize, width: f32) -> f32 {
    // A letter of the page's text is under 9 points wide on average.
    let letters = ((width / 9.0) as usize).max(20);
    24.0 + 24.0 * longest.div_ceil(letters).clamp(1, 6) as f32
}

#[cfg(test)]
mod not_confirmed_row_tests {
    #[test]
    fn a_long_reason_has_room_for_all_its_lines() {
        let row = super::not_confirmed_row;
        assert_eq!(row(60, 900.0), 48.0);
        assert!(row(160, 700.0) >= 96.0);
        assert!(row(160, 500.0) > row(160, 900.0));
        assert_eq!(row(0, 0.0), 48.0);
    }
}

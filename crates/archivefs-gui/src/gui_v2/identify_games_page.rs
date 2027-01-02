//! Identify Games: what is left for the person, then one card per system with
//! its artwork, how many of its games are identified and the button to identify
//! the rest. Every number comes from the one count of the collection
//! ([`lists`]); nothing new is decided here and no game file is touched.

use std::collections::BTreeMap;

use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts, WaitingFor};
use archivefs_core::dat::open_decisions::decisions_sentence;
use eframe::egui;

use super::App;
use super::identity_review_page::{CheckSummary, summarize_platform};
use super::library::UNKNOWN_PLATFORM;
use super::routes::{Route, Section, ToolPage};
use crate::dat_sources_page::simple::ArcadeSetupState;
use crate::ui::page_kit::{self, Chip};

mod lists;
pub(super) use lists::{Listed, TitleToSave, TitlesSaved, save_titles_at};
use lists::{library_name, row_label};

/// What this page is for, under its heading.
pub(super) const PURPOSE: &str = "Check your games against trusted catalogues, system by system.";

/// The one big action on a system's card.
pub(super) const IDENTIFY: &str = "Identify these games";
/// The same place on a card or page whose games no check here can name: an
/// "Identify" button never stands where pressing it checks nothing.
pub(super) const SHOW_GAMES: &str = "Show these games";
pub(super) const SET_UP_LIST: &str = "Set up its catalogue";

/// Which library and which count something was worked out from.
type Made = (usize, u64);

/// The rows of one system's page.
type Rows = std::sync::Arc<Vec<(i64, &'static str)>>;

/// Games checked but not confirmed, with the reason.
pub(super) type NotConfirmedRows = std::sync::Arc<Vec<(i64, String)>>;

#[derive(Default)]
pub(super) struct State {
    /// The list one of the numbers opened, in place of the cards.
    pub(super) listed: Option<Listed>,
    /// Titles being saved or taken back.
    pub(super) titles_job: Option<u64>,
    /// The last titles saved, and the count they were still open in.
    pub(super) titles_saved: Option<(u64, TitlesSaved)>,
    cards: Option<(Made, Vec<Card>)>,
    /// The first count of each system's identified games (before the full
    /// check has numbers), worked out off the drawing thread: it reads every
    /// game of the library, 148,000 in the largest one.
    first_counts: Option<FirstCounts>,
    /// The arcade card's state, read in a worker and kept ten seconds: it is built from
    /// the whole DAT registry page, which the card used to rebuild in the frame.
    pub(super) arcade: Option<(std::time::Instant, ArcadeSetupState)>,
    /// The worker reading it now.
    arcade_job: Option<std::sync::mpsc::Receiver<ArcadeSetupState>>,
    rows: Option<(Made, String, Rows)>,
    not_confirmed: Option<(Made, NotConfirmedRows)>,
}

enum FirstCounts {
    Working(
        Made,
        std::sync::mpsc::Receiver<BTreeMap<String, CheckSummary>>,
    ),
    Done(Made, BTreeMap<String, CheckSummary>),
}

/// One system's games whose file is present, each in one part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    pub games: usize,
    pub identified: usize,
    /// Recognised by ScummVM's own detector: identified, not catalogue-checked.
    pub by_scummvm: usize,
    /// A person says which title it is.
    pub choose: usize,
    pub not_confirmed: usize,
    pub not_listed: usize,
    pub not_checked: usize,
    /// Of `not_checked`: checked before, and the file or a list changed
    /// since. Only these are ever told to be checked "again"; the rest of
    /// `not_checked` wait for their first check.
    pub check_again: usize,
    /// No catalogue that could check them is installed.
    pub no_catalogue: usize,
    pub no_system: usize,
    /// From the count of the collection. Before that is made, only what the
    /// saved library says is known, so nothing is called final.
    pub counted: bool,
}

impl Tally {
    /// `special_lists_only`: nothing but special lists were asked about these
    /// games, so what is not in them still waits for a normal one, as on the
    /// catalogue page.
    fn add(&mut self, part: &Buckets, special_lists_only: bool) {
        let waiting = |why| part.waiting.get(&why).copied().unwrap_or(0);
        self.games += part.current_games - part.file_moved;
        self.identified += part.verified + part.arcade_sets_checked;
        self.by_scummvm += part.identified_by_scummvm;
        self.choose += part.needs_choice;
        if special_lists_only {
            self.no_catalogue += part.checked_unsettled + part.checked_no_match;
        } else {
            self.not_confirmed += part.checked_unsettled;
            self.not_listed += part.checked_no_match;
        }
        self.not_checked += part.ready_to_check
            + part.tried_again_later
            + part.needs_checking_again
            + part.unplaced
            + waiting(WaitingFor::FileAccess)
            + waiting(WaitingFor::NetworkStorage);
        self.check_again += part.needs_checking_again;
        self.no_catalogue += waiting(WaitingFor::Catalogue);
        self.no_system += waiting(WaitingFor::SystemKnown);
        self.counted = true;
    }

    fn before_the_count(games: usize, summary: &CheckSummary) -> Self {
        Self {
            games,
            identified: summary.verified + summary.matched,
            ..Default::default()
        }
    }
}

/// The systems of a count under the names the Library uses, without the games
/// that have no system (they are a list of folders, not a system).
fn tallies(counts: &CollectionCounts) -> BTreeMap<String, Tally> {
    let mut systems: BTreeMap<String, Tally> = BTreeMap::new();
    for (system, part) in &counts.by_system {
        let special = counts.special_lists_only(system);
        let tally = systems.entry(library_name(system)).or_default();
        tally.add(part, special);
    }
    systems.remove(UNKNOWN_PLATFORM);
    systems.retain(|_, tally| tally.games > 0);
    systems
}

#[derive(Clone)]
struct Card {
    platform: String,
    tally: Tally,
    /// Games an emulator installed itself. With the tally's games they are the
    /// Library's number.
    installed: usize,
}

impl Card {
    /// Every game of the system, the installed ones by name.
    fn games_words(&self) -> String {
        let games = lists::games(self.tally.games);
        match self.installed {
            0 => games,
            1 => format!("{games} and 1 installed game"),
            n => format!(
                "{games} and {} installed games",
                super::job_card::count(n as u64)
            ),
        }
    }
}

/// Whether pressing "Identify" can check a game of this system. Arcade sets
/// are checked as whole sets, from their own page.
fn can_be_checked(platform: &str, tally: &Tally) -> bool {
    !platform.eq_ignore_ascii_case("Arcade") && (!tally.counted || tally.not_checked > 0)
}

/// The plain-words result for one system, in a sentence a player can read
/// without knowing what a catalogue is.
pub(super) fn plain_result(tally: &Tally) -> String {
    let games = lists::games;
    if tally.games == 0 {
        return "No games here yet.".into();
    }
    if !tally.counted {
        return format!("Checking\u{2026} {} here.", games(tally.games));
    }
    if tally.by_scummvm == 0 && tally.identified == tally.games {
        return format!("All {} content-verified.", games(tally.games));
    }
    if tally.by_scummvm == tally.games {
        return format!("All {} identified by ScummVM itself.", games(tally.games));
    }
    if tally.identified + tally.by_scummvm == tally.games {
        return format!(
            "All {}: {} content-verified, {} identified by ScummVM itself.",
            games(tally.games),
            tally.identified,
            tally.by_scummvm
        );
    }
    if tally.not_checked == tally.games {
        return format!(
            "Not identified yet: {} waiting. Press Identify these games.",
            games(tally.games)
        );
    }
    let mut parts = vec![format!("{} content-verified", games(tally.identified))];
    if tally.by_scummvm > 0 {
        parts.push(format!(
            "{} identified by ScummVM itself",
            super::job_card::count(tally.by_scummvm as u64)
        ));
    }
    for (n, words) in [
        (tally.choose, "need you to say which title is yours"),
        (tally.not_checked, "not checked yet"),
        (tally.no_catalogue, "waiting for a catalogue"),
        (tally.not_listed, "in none of your catalogues"),
        (tally.not_confirmed, "checked but not confirmed"),
    ] {
        if n > 0 {
            parts.push(format!("{} {words}", super::job_card::count(n as u64)));
        }
    }
    format!("{}.", parts.join(", "))
}

/// What a card's buttons asked for.
enum Pressed {
    Identify(String),
    SetUpArcade(String),
}

impl App {
    /// Opens a page from the sidebar. Its own entry, clicked while Identify
    /// Games shows one system or one list, goes back to the top of that page.
    /// Coming from another page keeps what was open there.
    pub(super) fn go_from_sidebar(&mut self, route: Route, context: &egui::Context) {
        if route == Route::Section(Section::Check) && self.router.current == route {
            self.check_platform = None;
            self.verification = None;
            self.identify_games.listed = None;
            super::page_memory::go_to_top(context);
        }
        self.go(route);
    }

    fn identify_made(&self) -> Made {
        (
            std::sync::Arc::as_ptr(&self.library) as usize,
            self.auto_identify.counts_made,
        )
    }

    fn identify_cards(&mut self, context: &egui::Context) -> Vec<Card> {
        let made = self.identify_made();
        if let Some((cached, cards)) = &self.identify_games.cards
            && *cached == made
        {
            return cards.clone();
        }
        // Before the full count there are only first numbers, read in a worker.
        let first = match self.auto_identify.counts {
            Some(_) => None,
            None => Some(self.first_counts_for(made, context)),
        };
        // Installed games have no file to compare, so they are in no part.
        let mut installed: BTreeMap<&str, usize> = BTreeMap::new();
        for game in self.library.games.iter().filter(|g| g.is_installed_game()) {
            *installed.entry(game.platform.as_str()).or_default() += 1;
        }
        let installed = |system: &str| installed.get(system).copied().unwrap_or(0);
        let cards: Vec<Card> = match &self.auto_identify.counts {
            Some(counts) => tallies(counts)
                .into_iter()
                .map(|(platform, tally)| Card {
                    installed: installed(&platform),
                    platform,
                    tally,
                })
                .collect(),
            None => {
                let first = first.unwrap_or_default();
                let waiting = first.is_none();
                let cards: Vec<Card> = self
                    .library
                    .totals()
                    .map(|(platform, games)| (platform, games.saturating_sub(installed(platform))))
                    // A game that is not here cannot be read.
                    .filter(|(_, games)| *games > 0)
                    .map(|(platform, games)| Card {
                        installed: installed(platform),
                        platform: platform.clone(),
                        tally: Tally::before_the_count(
                            games,
                            &first
                                .as_ref()
                                .and_then(|done| done.get(platform))
                                .cloned()
                                .unwrap_or_default(),
                        ),
                    })
                    .collect();
                if waiting {
                    // Not kept: the numbers are still being worked out.
                    return cards;
                }
                cards
            }
        };
        self.identify_games.cards = Some((made, cards.clone()));
        cards
    }

    /// What the Arcade card says about its catalogue. The registry is read by a worker and the last
    /// answer is kept; until the first one arrives the card says it is checking.
    fn arcade_state_for(&mut self, context: &egui::Context) -> ArcadeSetupState {
        if let Some(receiver) = &self.identify_games.arcade_job {
            match receiver.try_recv() {
                Ok(state) => {
                    self.identify_games.arcade = Some((std::time::Instant::now(), state));
                    self.identify_games.arcade_job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    context.request_repaint_after(std::time::Duration::from_millis(300));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.identify_games.arcade_job = None;
                }
            }
        }
        let due = self
            .identify_games
            .arcade
            .is_none_or(|(at, _)| at.elapsed() >= std::time::Duration::from_secs(10));
        if due && self.identify_games.arcade_job.is_none() {
            let (sender, receiver) = std::sync::mpsc::channel();
            let wake = context.clone();
            std::thread::spawn(move || {
                let _ = sender.send(crate::app::ArchiveFsApp::arcade_setup_state_apart());
                wake.request_repaint();
            });
            self.identify_games.arcade_job = Some(receiver);
            context.request_repaint_after(std::time::Duration::from_millis(300));
        }
        self.identify_games
            .arcade
            .map_or(ArcadeSetupState::Running, |(_, state)| state)
    }

    /// Every system's first numbers, or `None` while a worker still reads the
    /// games (the page draws at once and is repainted when it finishes).
    fn first_counts_for(
        &mut self,
        made: Made,
        context: &egui::Context,
    ) -> Option<BTreeMap<String, CheckSummary>> {
        match self.identify_games.first_counts.take() {
            Some(FirstCounts::Done(at, found)) if at == made => {
                self.identify_games.first_counts = Some(FirstCounts::Done(at, found.clone()));
                return Some(found);
            }
            Some(FirstCounts::Working(at, receiver)) if at == made => match receiver.try_recv() {
                Ok(found) => {
                    self.identify_games.first_counts = Some(FirstCounts::Done(at, found.clone()));
                    return Some(found);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.identify_games.first_counts = Some(FirstCounts::Working(at, receiver));
                    context.request_repaint_after(std::time::Duration::from_millis(200));
                    return None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            },
            _ => {}
        }
        let library = self.library.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let wake = context.clone();
        std::thread::spawn(move || {
            let platforms: Vec<String> = library.totals().map(|(name, _)| name.clone()).collect();
            let found = platforms
                .into_iter()
                .map(|platform| {
                    let summary = summarize_platform(&library, &platform);
                    (platform, summary)
                })
                .collect();
            let _ = sender.send(found);
            wake.request_repaint();
        });
        self.identify_games.first_counts = Some(FirstCounts::Working(made, receiver));
        context.request_repaint_after(std::time::Duration::from_millis(200));
        None
    }

    /// One system's numbers, the same as on its card.
    pub(super) fn system_tally(&mut self, platform: &str, context: &egui::Context) -> Tally {
        self.identify_cards(context)
            .into_iter()
            .find(|card| card.platform == platform)
            .map(|card| card.tally)
            .unwrap_or_default()
    }

    /// The games of one system that are not identified, those that need the
    /// person first. Empty until the games are counted.
    pub(super) fn system_rows(&mut self, platform: &str) -> Rows {
        let made = self.identify_made();
        if let Some((cached, name, rows)) = &self.identify_games.rows
            && *cached == made
            && name == platform
        {
            return rows.clone();
        }
        let mut rows = Vec::new();
        if let Some(counts) = &self.auto_identify.counts {
            let special = counts.special_lists_only(platform);
            for game in self
                .library
                .games
                .iter()
                .filter(|game| game.platform == platform)
            {
                let check = counts.by_game.get(&game.archive.id);
                if let Some((order, label)) = check.and_then(|check| row_label(check, special)) {
                    rows.push((order, game.archive.id, label));
                }
            }
            rows.sort_by_key(|(order, ..)| *order);
        }
        let rows: Rows =
            std::sync::Arc::new(rows.into_iter().map(|(_, id, label)| (id, label)).collect());
        self.identify_games.rows = Some((made, platform.to_string(), rows.clone()));
        rows
    }

    /// The system cards, shown where the plain list of systems used to be.
    pub(super) fn identify_system_cards(&mut self, ui: &mut egui::Ui) {
        let cards = self.identify_cards(ui.ctx());
        if cards.is_empty() {
            ui.label(match self.library.games.is_empty() {
                true => "Add a game folder first, then come back to identify your games.",
                false => {
                    "The files of all your games are missing, so there is nothing to identify."
                }
            });
            return;
        }
        // Arcade readiness is read from the saved DAT registry, the same way
        // the platform Check page decides whether it can verify arcade sets.
        let has_arcade = cards
            .iter()
            .any(|card| card.platform.eq_ignore_ascii_case("Arcade"));
        // The registry is read in a worker, never in the frame: the first answer, and one again
        // every ten seconds the page is open, arrive on their own.
        let arcade_state = has_arcade.then(|| self.arcade_state_for(ui.ctx()));
        let mut pressed = None;
        let settled = self.identify_settled();
        let count = |n: usize| super::job_card::count(n as u64);
        let imagery = &mut self.imagery;
        page_kit::card_grid(ui, "identify-systems", 340.0, cards.len(), |ui, index| {
            let card = &cards[index];
            ui.horizontal(|ui| {
                let side = 72.0;
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                imagery.paint_platform_asset(
                    ui,
                    rect,
                    &crate::ui::platform_artwork::platform_asset_id(&card.platform, false),
                    crate::ui::platform_artwork::platform_fallback_asset_id(&card.platform, false),
                    egui::Color32::WHITE,
                );
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new(archivefs_core::platform::display_name_for(
                            &card.platform,
                        ))
                        .size(page_kit::H3)
                        .strong(),
                    );
                    ui.label(card.games_words());
                });
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let tally = &card.tally;
                if !settled {
                    page_kit::status_chip(ui, "Checking\u{2026}", Chip::Neutral);
                }
                // Orange only where a person is needed; the rest is a result.
                for (n, words, tone) in [
                    (tally.identified, "content-verified", Chip::Good),
                    (tally.by_scummvm, "identified by ScummVM", Chip::Good),
                    (tally.choose, "need you", Chip::Attention),
                    (tally.not_checked, "not checked", Chip::Neutral),
                    (tally.not_listed, "in no catalogue", Chip::Neutral),
                    (tally.not_confirmed, "not confirmed", Chip::Neutral),
                ] {
                    if n > 0 {
                        page_kit::status_chip(ui, &format!("{} {words}", count(n)), tone);
                    }
                }
                let arcade_needs = arcade_state
                    .filter(|_| card.platform.eq_ignore_ascii_case("Arcade"))
                    .and_then(arcade_chip);
                if let Some(chip) = arcade_needs {
                    page_kit::status_chip(ui, chip, Chip::Attention);
                    if page_kit::secondary_button(ui, "Set up arcade verification")
                        .on_hover_text(
                            "Checks your MAME catalogue, gives it the Arcade system and saves \
                             it. Your game files are never changed.",
                        )
                        .clicked()
                    {
                        pressed = Some(Pressed::SetUpArcade(card.platform.clone()));
                    }
                } else if card.tally.no_catalogue > 0 {
                    page_kit::status_chip(ui, "Needs catalogue data", Chip::Neutral);
                }
            });
            ui.add_space(6.0);
            let label = if can_be_checked(&card.platform, &card.tally) {
                IDENTIFY
            } else {
                SHOW_GAMES
            };
            if page_kit::primary_button(ui, label).clicked() {
                pressed = Some(Pressed::Identify(card.platform.clone()));
            }
        });
        match pressed {
            Some(Pressed::Identify(platform)) => self.identify_system(platform, ui.ctx()),
            Some(Pressed::SetUpArcade(platform)) => {
                // The same guided page the readiness card opens, with the
                // workflows started if this is the first time they are needed.
                let context = ui.ctx().clone();
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(context))
                });
                workflows.app.sources_ui.arcade_setup_requested = true;
                self.go(super::Route::PlatformCheck(platform));
            }
            None => {}
        }
    }

    /// The one press of "Identify": the system's own page opens, and its games
    /// are checked there when a check can name any.
    fn identify_system(&mut self, platform: String, context: &egui::Context) {
        let tally = self.system_tally(&platform, context);
        if can_be_checked(&platform, &tally) {
            self.auto_identify.check_system(&platform);
        }
        self.check_platform(platform);
    }

    /// The system's action on its own page: the check with its progress and
    /// result, or the way to set up what it needs first.
    pub(super) fn identify_action(&mut self, ui: &mut egui::Ui, platform: &str, tally: &Tally) {
        use super::auto_identify::SystemCheck;
        let check = self.auto_identify.system_check(platform);
        let words = match &check {
            Some(SystemCheck::Running { done, planned }) => {
                let (done_words, planned_words) = (
                    super::job_card::count(*done as u64),
                    super::job_card::count(*planned as u64),
                );
                if *planned > 0 {
                    ui.add(
                        egui::ProgressBar::new(*done as f32 / *planned as f32).desired_width(360.0),
                    );
                    format!("Checking: {done_words} of {planned_words}. Your files are only read.")
                } else {
                    "Getting ready\u{2026}".into()
                }
            }
            Some(SystemCheck::Waiting(why)) => why.clone(),
            Some(SystemCheck::Ended(words)) => words.clone(),
            None => String::new(),
        };
        if !words.is_empty() {
            ui.label(words);
        }
        if matches!(
            check,
            Some(SystemCheck::Running { .. } | SystemCheck::Waiting(_))
        ) {
            ui.horizontal(|ui| {
                if page_kit::secondary_button(ui, "Stop")
                    .on_hover_text("Games already checked keep their result.")
                    .clicked()
                {
                    self.auto_identify.stop_system_check();
                }
                if self.auto_identify.held_by_game().is_some()
                    && !self.auto_identify.in_gaming_mode()
                    && page_kit::secondary_button(ui, super::auto_identify::ANYWAY).clicked()
                {
                    self.auto_identify
                        .identify_anyway(std::time::Instant::now());
                }
            });
        } else if can_be_checked(platform, tally) {
            if page_kit::primary_button(ui, IDENTIFY).clicked() {
                self.auto_identify.check_system(platform);
            }
        } else if tally.not_checked + tally.no_catalogue > 0
            && page_kit::primary_button(ui, SET_UP_LIST).clicked()
        {
            self.go(super::Route::PlatformCheck(platform.to_string()));
        }
    }

    /// Mr Wizzy at the top of the page: what to do next, with the button.
    pub(super) fn identify_wizzy(&mut self, ui: &mut egui::Ui) {
        let cards = self.identify_cards(ui.ctx());
        let decisions = self.auto_identify.counts.as_ref().map(|counts| {
            (
                self.open_title_count(),
                counts.decisions.folders_to_ask().count(),
                counts.decisions.games_to_ask(),
            )
        });
        let Some(mut advice) = advice(&cards, decisions) else {
            return;
        };
        if decisions.is_some() && !self.identify_settled() {
            advice
                .words
                .push_str(" I am still checking, so this may still change.");
        }
        let label = advice.opens.as_ref().map(|_| advice.button.as_str());
        if super::wizzy_line::wizzy_line(ui, &advice.words, label) {
            match advice.opens {
                Some(Opens::List(listed)) => self.identify_games.listed = Some(listed),
                Some(Opens::System(platform)) => self.identify_system(platform, ui.ctx()),
                Some(Opens::Catalogues) => {
                    self.go(super::routes::Route::Section(super::routes::Section::Dat));
                }
                None => {}
            }
        }
        ui.add_space(8.0);
    }

    /// The read-only promise, kept one click away rather than above the cards.
    pub(super) fn identify_read_only_note(&mut self, ui: &mut egui::Ui) {
        page_kit::advanced_section(ui, "identify-read-only", |ui| {
            ui.label(
                "Identifying only reads: your original game files are never renamed, moved or \
                 deleted here, and identifying is optional; you do not need it to play. \
                 Identified means an exact content fingerprint matched trusted catalogue data.",
            );
        });
    }

    /// The optional second stage: games no catalogue can name, looked up on
    /// Hasheous. Suggestions only; never counted as identified here.
    pub(super) fn identify_online_entry(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        page_kit::card_frame(ui, |ui| {
            ui.strong("Games your catalogues can\u{2019}t name?");
            ui.label(
                "Optionally ask Hasheous, an online service, what they are. Results are \
                 suggestions, shown separately from catalogue identification.",
            );
            if page_kit::secondary_button(ui, "Identify unknown games online").clicked() {
                self.go(Route::Tool(ToolPage::UnknownGames));
            }
        });
    }

    /// The page's heading, matching its sidebar entry.
    pub(super) fn identify_games_header(&mut self, ui: &mut egui::Ui) {
        page_kit::page_header(ui, "Identify Games", PURPOSE, None);
    }
}

/// What the Arcade card says about its MAME catalogue; `None` when nothing is
/// needed.
fn arcade_chip(state: ArcadeSetupState) -> Option<&'static str> {
    match state {
        ArcadeSetupState::Ready => None,
        ArcadeSetupState::Running => Some("Checking the MAME catalogue"),
        ArcadeSetupState::NeedsSystem => Some("MAME catalogue needs the Arcade system"),
        ArcadeSetupState::NeedsCheck => Some("MAME catalogue needs checking"),
        ArcadeSetupState::NoCatalogue => Some("Needs a MAME catalogue"),
    }
}

/// What a suggestion's button opens.
#[derive(Debug, PartialEq, Eq)]
enum Opens {
    List(Listed),
    System(String),
    /// The page where a list is added.
    Catalogues,
}

/// What Mr Wizzy suggests next.
struct Advice {
    words: String,
    button: String,
    opens: Option<Opens>,
}

/// What else waits while a decision is asked for, as figures only: the button
/// stays the decision's. Arcade sets are left out, as in [`advice`].
fn also_waiting(cards: &[Card]) -> String {
    let (mut first, mut again, mut no_list) = (0, 0, 0);
    for card in cards {
        if !card.platform.eq_ignore_ascii_case("Arcade") {
            first += card
                .tally
                .not_checked
                .saturating_sub(card.tally.check_again);
            again += card.tally.check_again;
            no_list += card.tally.no_catalogue;
        }
    }
    let mut words = String::new();
    if first > 0 {
        words.push_str(&format!(
            " {} {} awaiting {} first check.",
            lists::games(first),
            if first == 1 { "is" } else { "are" },
            if first == 1 { "its" } else { "their" },
        ));
    }
    if again > 0 {
        words.push_str(&format!(
            " {} {} checking again because a file or a list changed.",
            lists::games(again),
            if again == 1 { "needs" } else { "need" },
        ));
    }
    if no_list > 0 {
        words.push_str(&format!(
            " No suitable catalogue is available for {}; add a list under DAT Catalogues.",
            lists::games(no_list)
        ));
    }
    words
}

/// One next step: what only the person can decide, then unchecked games.
/// `decisions` is the titles to choose, the folders without a system and the
/// games in them; `None` before the games are counted.
fn advice(cards: &[Card], decisions: Option<(usize, usize, usize)>) -> Option<Advice> {
    if cards.is_empty() && decisions.is_none_or(|(titles, folders, _)| titles + folders == 0) {
        return None;
    }
    let Some((titles, folders, games)) = decisions else {
        return Some(Advice {
            words: "I am still counting your games. I will say here if anything needs you.".into(),
            button: String::new(),
            opens: None,
        });
    };
    if let Some(needed) = decisions_sentence(titles, folders, games) {
        let (button, listed) = if titles > 0 {
            ("Choose the titles", Listed::Titles)
        } else {
            ("Show the folders", Listed::Folders)
        };
        return Some(Advice {
            words: format!(
                "{needed} Nothing else needs a decision from you.{}",
                also_waiting(cards)
            ),
            button: button.into(),
            opens: Some(Opens::List(listed)),
        });
    }
    // Three different things, never one "check again": games waiting for
    // their first check, games whose earlier check no longer applies, and
    // games no installed list can check. The figures are the shared count's.
    // Arcade sets are checked as whole sets with the arcade catalogue, from
    // their own card: they are never sent through the ordinary check here.
    let is_arcade = |card: &Card| card.platform.eq_ignore_ascii_case("Arcade");
    let arcade_waits = cards
        .iter()
        .any(|card| is_arcade(card) && card.tally.not_checked + card.tally.no_catalogue > 0);
    let kept: Vec<Card> = cards
        .iter()
        .filter(|card| !is_arcade(card))
        .cloned()
        .collect();
    let cards = &kept[..];
    let arcade_too = |words: &mut String| {
        if arcade_waits {
            words.push_str(
                " Arcade sets are checked as whole sets with the arcade catalogue, on the \
                 Arcade card.",
            );
        }
    };
    let first_check = |card: &Card| {
        card.tally
            .not_checked
            .saturating_sub(card.tally.check_again)
    };
    let first: usize = cards.iter().map(first_check).sum();
    let again: usize = cards.iter().map(|card| card.tally.check_again).sum();
    let no_list: usize = cards.iter().map(|card| card.tally.no_catalogue).sum();
    let not_listed: usize = cards.iter().map(|card| card.tally.not_listed).sum();
    let no_list_too = |words: &mut String| {
        if no_list > 0 {
            words.push_str(&format!(
                " No suitable catalogue is available for another {}; add a list under DAT Catalogues.",
                lists::games(no_list)
            ));
        }
    };
    if let Some(card) = cards.iter().max_by_key(|card| first_check(card))
        && first > 0
    {
        let name = archivefs_core::platform::display_name_for(&card.platform);
        let mut words = format!(
            "{} {} awaiting {} first check. Start with {name}; it only reads your files.",
            lists::games(first),
            if first == 1 { "is" } else { "are" },
            if first == 1 { "its" } else { "their" },
        );
        if again > 0 {
            words.push_str(&format!(
                " Another {} {} checking again because a file or a list changed.",
                lists::games(again),
                if again == 1 { "needs" } else { "need" },
            ));
        }
        no_list_too(&mut words);
        arcade_too(&mut words);
        return Some(Advice {
            words,
            button: format!("Identify {name}"),
            opens: Some(Opens::System(card.platform.clone())),
        });
    }
    if let Some(card) = cards.iter().max_by_key(|card| card.tally.check_again)
        && again > 0
    {
        let name = archivefs_core::platform::display_name_for(&card.platform);
        let mut words = format!(
            "{} {} checking again: a file or a list changed since the last check. Start with \
             {name}; it only reads your files.",
            lists::games(again),
            if again == 1 { "needs" } else { "need" },
        );
        no_list_too(&mut words);
        arcade_too(&mut words);
        return Some(Advice {
            words,
            button: format!("Check {name} again"),
            opens: Some(Opens::System(card.platform.clone())),
        });
    }
    if let Some(card) = cards.iter().max_by_key(|card| card.tally.no_catalogue)
        && no_list > 0
    {
        let name = archivefs_core::platform::display_name_for(&card.platform);
        let mut words = format!(
            "No suitable catalogue is available for {}, most of them {name}: no list covers \
             them, so a check cannot name them. Add a list under DAT Catalogues; they then get \
             their first check.",
            lists::games(no_list),
        );
        arcade_too(&mut words);
        return Some(Advice {
            words,
            button: "Open DAT Catalogues".into(),
            opens: Some(Opens::Catalogues),
        });
    }
    let mut words = if arcade_waits {
        "Everything I check here is checked.".to_owned()
    } else {
        "Everything I can check is checked. Nothing needs you here.".to_owned()
    };
    arcade_too(&mut words);
    if not_listed > 0 {
        words.push_str(&format!(
            " {} {} checked, no catalogue match: checking again will not change that, another \
             list can.",
            lists::games(not_listed),
            if not_listed == 1 { "was" } else { "were" },
        ));
    }
    Some(Advice {
        words,
        button: String::new(),
        opens: None,
    })
}

#[cfg(test)]
mod tests;

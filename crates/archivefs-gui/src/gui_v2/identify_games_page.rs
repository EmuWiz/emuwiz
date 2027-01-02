//! Identify Games: what is left for the person, then one card per system with
//! its artwork, how many of its games are identified and the button to identify
//! the rest. Every number comes from the one count of the collection
//! ([`lists`]); nothing new is decided here and no game file is touched.

use std::collections::BTreeMap;

use archivefs_core::dat::collection_counts::{
    Buckets, CollectionCounts, REASON_FORMAT_NOT_COVERED, WaitingFor,
};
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
    /// What is left to read, in bytes: here and on network storage.
    sizes: Option<(Made, (u64, u64))>,
    /// For which library and count DAT Catalogues has the titles.
    titles_told: Option<Made>,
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
pub(crate) struct Tally {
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
    /// Of `not_checked`: the file cannot be reached now
    /// (`CheckState::StorageUnavailable`), so no check can start.
    pub out_of_reach: usize,
    /// Of `not_checked`: on network storage, read only when asked
    /// (`CheckState::ReadWhenAsked`). None of them waits for its turn.
    pub on_network: usize,
    /// No catalogue that could check them is installed.
    pub no_catalogue: usize,
    pub no_system: usize,
    /// Of `not_confirmed` or `no_catalogue`: of a kind none of the system's
    /// lists names, so checking again gives the same answer.
    pub kind_not_listed: usize,
    /// Of the games that are not identified: the title is known from the file
    /// itself or a saved checksum, not verified by a read. Part of the
    /// numbers above, from the Library's own count of them.
    pub title_known: usize,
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
        self.kind_not_listed += part
            .unsettled_reasons
            .get(REASON_FORMAT_NOT_COVERED)
            .copied()
            .unwrap_or_default()
            + waiting(WaitingFor::KindNotListed);
        self.out_of_reach += waiting(WaitingFor::FileAccess);
        self.on_network += waiting(WaitingFor::NetworkStorage);
        self.no_catalogue += waiting(WaitingFor::Catalogue) + waiting(WaitingFor::KindNotListed);
        self.no_system += waiting(WaitingFor::SystemKnown);
        self.counted = true;
    }

    /// The games awaiting their first check: what is left of `not_checked`.
    pub(crate) fn first_check(&self) -> usize {
        self.not_checked
            .saturating_sub(self.check_again + self.out_of_reach + self.on_network)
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
    let mut systems = every_tally(counts);
    systems.remove(UNKNOWN_PLATFORM);
    systems
}

/// The same with the games that have no system, under [`UNKNOWN_PLATFORM`].
/// DAT Catalogues shows these very figures, so the two pages cannot disagree.
pub(super) fn every_tally(counts: &CollectionCounts) -> BTreeMap<String, Tally> {
    let mut systems: BTreeMap<String, Tally> = BTreeMap::new();
    for (system, part) in &counts.by_system {
        let special = counts.special_lists_only(system);
        let tally = systems.entry(library_name(system)).or_default();
        tally.add(part, special);
    }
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

/// Whether the collection count has the game among those of a card that are
/// not identified: not a verified one, not one ScummVM recognised, not one
/// whose file has gone. Before the count, the Library's own word is all there is.
fn still_open(counts: Option<&CollectionCounts>, id: i64) -> bool {
    use archivefs_core::dat::game_check::CheckWhy;
    counts.is_none_or(|counts| {
        counts
            .by_game
            .get(&id)
            .is_some_and(|check| check.why != CheckWhy::FileMoved)
    })
}

fn know_titles(
    cards: &mut [Card],
    library: &super::library::Library,
    counts: Option<&CollectionCounts>,
) {
    let known = library.titles_known(|id| still_open(counts, id));
    for card in cards {
        card.tally.title_known = known.get(card.platform.as_str()).copied().unwrap_or(0);
    }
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

/// Whether pressing "Identify" can check a game of this system: not when all
/// that is open cannot be reached. Arcade sets are checked as whole sets, from
/// their own page.
fn can_be_checked(platform: &str, tally: &Tally) -> bool {
    !platform.eq_ignore_ascii_case("Arcade")
        && (!tally.counted || tally.not_checked > tally.out_of_reach)
}

/// Games that wait for the person, never for their turn.
const ON_NETWORK: &str = "on network storage, read when you ask";
pub(super) const NUMBERS_FOLLOW: &str = "The numbers follow when this check is done.";
/// Beside a check whose results the numbers above do not hold yet.
pub(super) const NUMBERS_BEFORE: &str = "The numbers above are from before this check.";

/// Whether setting up a catalogue helps this system. Arcade sets always start
/// from there.
fn needs_a_list(platform: &str, tally: &Tally) -> bool {
    tally.no_catalogue > 0 || (platform.eq_ignore_ascii_case("Arcade") && tally.not_checked > 0)
}

/// The plain-words result for one system, in a sentence a player can read
/// without knowing what a catalogue is.
pub(super) fn plain_result(tally: &Tally) -> String {
    let result = result_of_checks(tally);
    if !tally.counted || tally.title_known == 0 {
        return result;
    }
    format!(
        "{result} Of those not verified, {} known by title only.",
        match tally.title_known {
            1 => "1 is".to_owned(),
            n => format!("{} are", super::job_card::count(n as u64)),
        }
    )
}

fn result_of_checks(tally: &Tally) -> String {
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
    if tally.first_check() == tally.games {
        return format!(
            "{} awaiting first check. Press Identify these games.",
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
        (tally.first_check(), "awaiting first check"),
        (
            tally.check_again,
            archivefs_core::dat::game_check::CHECKED_BEFORE,
        ),
        (tally.on_network, ON_NETWORK),
        (tally.out_of_reach, "on storage that cannot be reached"),
        (tally.no_catalogue, "without a suitable catalogue"),
        (tally.not_listed, "checked, no catalogue match"),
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

    /// DAT Catalogues shows the same titles as the cards, by the same rule.
    /// Only worked out again when the library or the count is another one.
    pub(super) fn titles_for_dat_catalogues(&mut self) {
        let made = self.identify_made();
        if self.identify_games.titles_told == Some(made) {
            return;
        }
        let Some(tallies) = &mut self.auto_identify.tallies else {
            return;
        };
        let counts = self.auto_identify.counts.as_ref();
        let known = self.library.titles_known(|id| still_open(counts, id));
        for (system, tally) in std::sync::Arc::make_mut(tallies) {
            tally.title_known = known.get(system.as_str()).copied().unwrap_or(0);
        }
        self.identify_games.titles_told = Some(made);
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
        let mut cards: Vec<Card> = match &self.auto_identify.counts {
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
                let mut cards: Vec<Card> = self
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
                know_titles(&mut cards, &self.library, None);
                if waiting {
                    // Not kept: the numbers are still being worked out.
                    return cards;
                }
                cards
            }
        };
        know_titles(
            &mut cards,
            &self.library,
            self.auto_identify.counts.as_ref(),
        );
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

    /// The one action for everything, before the systems one by one.
    pub(super) fn identify_whole_library(&mut self, ui: &mut egui::Ui) {
        let left = self.auto_identify.counts.is_some().then(|| {
            let (local_bytes, network_bytes) = self.sizes_to_identify();
            super::auto_identify::ToIdentify {
                local_bytes,
                network_bytes,
                ..to_identify(&self.identify_cards(ui.ctx()))
            }
        });
        self.auto_identify
            .show_whole_library(ui, std::time::Instant::now(), left);
    }

    /// The recorded file sizes of the games [`to_identify`] counts: on this
    /// computer's drives, and on network storage. Added up once per count.
    fn sizes_to_identify(&mut self) -> (u64, u64) {
        use archivefs_core::dat::game_check::{CheckState, GameState};
        let made = self.identify_made();
        if let Some((cached, sizes)) = self.identify_games.sizes
            && cached == made
        {
            return sizes;
        }
        let mut sizes = (0_u64, 0_u64);
        if let Some(counts) = &self.auto_identify.counts {
            for game in &self.library.games {
                if game.platform.eq_ignore_ascii_case("Arcade") {
                    continue;
                }
                let size = game.archive.size_bytes.unwrap_or(0);
                match (counts.states.get(&game.archive.id)).and_then(GameState::open_state) {
                    Some(CheckState::NotCheckedYet | CheckState::CheckedBefore) => sizes.0 += size,
                    Some(CheckState::ReadWhenAsked) => sizes.1 += size,
                    _ => {}
                }
            }
        }
        self.identify_games.sizes = Some((made, sizes));
        sizes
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
                    (tally.first_check(), "awaiting first check", Chip::Neutral),
                    (
                        tally.check_again,
                        archivefs_core::dat::game_check::CHECKED_BEFORE,
                        Chip::Neutral,
                    ),
                    (tally.on_network, ON_NETWORK, Chip::Neutral),
                    (tally.out_of_reach, "cannot be reached", Chip::Neutral),
                    (
                        tally.no_catalogue,
                        "without a suitable catalogue",
                        Chip::Neutral,
                    ),
                    (tally.not_listed, "no catalogue match", Chip::Neutral),
                    (tally.not_confirmed, "not confirmed", Chip::Neutral),
                ] {
                    if n > 0 {
                        page_kit::status_chip(ui, &format!("{} {words}", count(n)), tone);
                    }
                }
                // Last, and "including": the chips before it add up to the
                // games, and these are among them.
                if tally.title_known > 0 {
                    let words =
                        format!("including {} known by title only", count(tally.title_known));
                    page_kit::status_chip(ui, &words, Chip::Neutral);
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

    /// The games of one system that wait only because they are on network
    /// storage.
    fn on_network_storage(&self, platform: &str) -> usize {
        let Some(counts) = &self.auto_identify.counts else {
            return 0;
        };
        counts
            .by_system
            .iter()
            .filter(|(system, _)| library_name(system) == platform)
            .filter_map(|(_, part)| part.waiting.get(&WaitingFor::NetworkStorage))
            .sum()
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
        if matches!(check, Some(SystemCheck::Running { .. })) && self.auto_identify.counts.is_none()
        {
            // The first count of the collection waits for this check.
            ui.weak(NUMBERS_FOLLOW);
        } else if self.auto_identify.counts.is_some()
            && match &check {
                Some(SystemCheck::Running { .. }) => true,
                Some(SystemCheck::Ended(_)) => self.auto_identify.counting_again(),
                _ => false,
            }
        {
            ui.weak(NUMBERS_BEFORE);
        }
        let away = out_of_reach_words(tally.out_of_reach);
        if !away.is_empty() {
            ui.weak(away.trim_start());
        }
        let on_network = self.on_network_storage(platform);
        if on_network > 0 && !self.auto_identify.reads_remote() {
            ui.weak(format!(
                "{} on network storage: \"{}\" on Identify Games reads them too.",
                lists::games(on_network),
                super::auto_identify::WHOLE_LIBRARY
            ));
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
        } else if needs_a_list(platform, tally)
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
        // Asked for already: nothing more to press, and the network is read.
        if self.auto_identify.whole.is_some() && !matches!(advice.opens, Some(Opens::List(_))) {
            advice.words = "I am identifying your whole library. You can go on using EmuWiz; how far I am stands below.".into();
            advice.opens = None;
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

/// What a check of the whole library would read, and what it leaves out.
fn to_identify(cards: &[Card]) -> super::auto_identify::ToIdentify {
    let mut left = super::auto_identify::ToIdentify::default();
    for card in cards {
        if !card.platform.eq_ignore_ascii_case("Arcade") {
            left.first += card.tally.first_check();
            left.again += card.tally.check_again;
            left.network += card.tally.on_network;
            left.no_catalogue += card.tally.no_catalogue;
            left.away += card.tally.out_of_reach;
        }
    }
    left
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
    let (mut first, mut again, mut no_list, mut away, mut network) = (0, 0, 0, 0, 0);
    for card in cards {
        if !card.platform.eq_ignore_ascii_case("Arcade") {
            first += card.tally.first_check();
            again += card.tally.check_again;
            no_list += card.tally.no_catalogue;
            away += card.tally.out_of_reach;
            network += card.tally.on_network;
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
    words.push_str(&on_network_words(network));
    words.push_str(&out_of_reach_words(away));
    words
}

/// Games on network storage, which no background check reads by itself.
fn on_network_words(games: usize) -> String {
    if games == 0 {
        return String::new();
    }
    format!(
        " {} {} on network storage, which is read only when you ask.",
        lists::games(games),
        if games == 1 { "is" } else { "are" },
    )
}

/// Games no check can get to now. Empty when there are none.
fn out_of_reach_words(games: usize) -> String {
    if games == 0 {
        return String::new();
    }
    format!(
        " {} {} on storage that cannot be reached now. Reconnect it to check them.",
        lists::games(games),
        if games == 1 { "is" } else { "are" },
    )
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
    let first_check = |card: &Card| card.tally.first_check();
    let first: usize = cards.iter().map(first_check).sum();
    let again: usize = cards.iter().map(|card| card.tally.check_again).sum();
    let no_list: usize = cards.iter().map(|card| card.tally.no_catalogue).sum();
    let not_listed: usize = cards.iter().map(|card| card.tally.not_listed).sum();
    let away: usize = cards.iter().map(|card| card.tally.out_of_reach).sum();
    let network: usize = cards.iter().map(|card| card.tally.on_network).sum();
    let no_list_too = |words: &mut String| {
        if no_list > 0 {
            words.push_str(&format!(
                " No suitable catalogue is available for another {}; add a list under DAT Catalogues.",
                lists::games(no_list)
            ));
        }
    };
    // Work in more than one system, or on network storage, is one press for
    // everything; a single system is named.
    let systems = cards
        .iter()
        .filter(|card| first_check(card) + card.tally.check_again > 0)
        .count();
    let everything = systems > 1 || network > 0;
    if let Some(card) = cards.iter().max_by_key(|card| first_check(card))
        && first > 0
    {
        let name = archivefs_core::platform::display_name_for(&card.platform);
        let mut words = format!(
            "{} {} awaiting {} first check. {}; it only reads your files.",
            lists::games(first),
            if first == 1 { "is" } else { "are" },
            if first == 1 { "its" } else { "their" },
            if everything {
                format!(
                    "\u{201c}{}\u{201d} below checks them in one go",
                    super::auto_identify::WHOLE_LIBRARY
                )
            } else {
                format!("Start with {name}")
            },
        );
        if again > 0 {
            words.push_str(&format!(
                " Another {} {} checking again because a file or a list changed.",
                lists::games(again),
                if again == 1 { "needs" } else { "need" },
            ));
        }
        no_list_too(&mut words);
        words.push_str(&on_network_words(network));
        words.push_str(&out_of_reach_words(away));
        arcade_too(&mut words);
        return Some(Advice {
            words,
            // The one button stands below, with the amount it reads.
            button: if everything {
                String::new()
            } else {
                format!("Identify {name}")
            },
            opens: (!everything).then(|| Opens::System(card.platform.clone())),
        });
    }
    if let Some(card) = cards.iter().max_by_key(|card| card.tally.check_again)
        && again > 0
    {
        let name = archivefs_core::platform::display_name_for(&card.platform);
        let mut words = format!(
            "{} {} checking again: a file or a list changed since the last check. {}; it only \
             reads your files.",
            lists::games(again),
            if again == 1 { "needs" } else { "need" },
            if everything {
                format!(
                    "\u{201c}{}\u{201d} below checks them in one go",
                    super::auto_identify::WHOLE_LIBRARY
                )
            } else {
                format!("Start with {name}")
            },
        );
        no_list_too(&mut words);
        words.push_str(&on_network_words(network));
        words.push_str(&out_of_reach_words(away));
        arcade_too(&mut words);
        return Some(Advice {
            words,
            // The one button stands below, with the amount it reads.
            button: if everything {
                String::new()
            } else {
                format!("Check {name} again")
            },
            opens: (!everything).then(|| Opens::System(card.platform.clone())),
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
        words.push_str(&on_network_words(network));
        words.push_str(&out_of_reach_words(away));
        arcade_too(&mut words);
        return Some(Advice {
            words,
            button: "Open DAT Catalogues".into(),
            opens: Some(Opens::Catalogues),
        });
    }
    let mut words = if arcade_waits || away + network > 0 {
        "Everything I can check here now is checked.".to_owned()
    } else {
        "Everything I can check is checked. Nothing needs you here.".to_owned()
    };
    words.push_str(&on_network_words(network));
    words.push_str(&out_of_reach_words(away));
    arcade_too(&mut words);
    if not_listed > 0 {
        words.push_str(&format!(
            " {} {} checked, no catalogue match: checking again will not change that, another \
             list can.",
            lists::games(not_listed),
            if not_listed == 1 { "was" } else { "were" },
        ));
    }
    // Only the person can have network storage read: never a dead end.
    if network > 0 {
        words.push_str(&format!(
            " \u{201c}{}\u{201d} below reads them, and says first how much that is.",
            super::auto_identify::WHOLE_LIBRARY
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

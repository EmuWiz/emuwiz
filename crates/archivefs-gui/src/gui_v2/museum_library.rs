//! The Museum's "In your library": which of the player's games have known
//! discoveries, worked out from what is already saved about each game.
//!
//! It runs by itself on a worker when the Museum opens, and again when the
//! library or the list changes, so a game added by a scan or identified later
//! finds its discoveries without another import. Nothing is read or hashed.
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use archivefs_core::game_identity_view::{GameIdentityView, RELEASE_SERIAL_KINDS};
use archivefs_core::patch_manager::{KnownDiscoveries, KnownGame, discovery_serial};
use eframe::egui;

use super::App;
use super::library::{Game, Library};
use super::museum_copies::Copies;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// The most games listed at once.
const MAX_GAMES: usize = 12;

/// Files whose own checksum is not the checksum of the game inside them, or,
/// for the N64's two other byte orders, of the game as catalogues list it.
const CONTAINERS: [&str; 15] = [
    "zip", "7z", "rar", "gz", "tar", "lha", "chd", "rvz", "wbfs", "cso", "pbp", "cue", "m3u",
    "v64", "n64",
];

/// What the library has saved about `game`, for matching discoveries only.
pub(super) fn known_game(game: &Game) -> KnownGame {
    let sha1 = |hashes: &Option<
        archivefs_core::dat::library_identity_summary::LibraryItemHashes,
    >| { hashes.as_ref().and_then(|hashes| hashes.sha1.clone()) };
    let content = game.verified_content.as_deref();
    let verified = content.and_then(|content| content.sha1.clone());
    let file = [&game.dat_exact_hashes, &game.saved_hashes]
        .into_iter()
        .find_map(sha1);
    let contained = game
        .archive
        .absolute_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| CONTAINERS.contains(&extension.to_ascii_lowercase().as_str()));
    // Finished-scan report only: the same rule as Save Manager.
    let serials = GameIdentityView::build(
        game.archive.identity_report.as_ref(),
        !game.inspection_incomplete,
        &[],
        &[],
    )
    .verified_values(RELEASE_SERIAL_KINDS);
    let mut catalogue_names = content.map(|c| c.names.clone()).unwrap_or_default();
    // An arcade exhibit is named by its MAME set, which is the copy's own
    // folder or archive name whatever title the library shows.
    let arcade = archivefs_core::canonical_platform_for_alias("Arcade");
    if archivefs_core::canonical_platform_for_alias(&game.platform) == arcade
        && let Some(set) = game
            .archive
            .absolute_path
            .file_stem()
            .and_then(|s| s.to_str())
    {
        catalogue_names.push(set.to_string());
    }
    KnownGame {
        platform: game.platform.clone(),
        made_for: content.and(game.made_for).map(str::to_string),
        file_name: game.title.clone(),
        catalogue_names,
        content_hashed: verified.is_some() || (file.is_some() && !contained),
        sha1s: verified.into_iter().chain(file).collect(),
        serials: serials.iter().filter_map(|s| discovery_serial(s)).collect(),
    }
}

/// One library game with discoveries.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    id: i64,
    title: String,
    platform: String,
    /// Entries made for this exact version.
    verified: usize,
    /// Entries that share its title or serial, not confirmed.
    possible: usize,
    /// Of those, the ones known to be for another version.
    other: usize,
    /// How many library entries are this one game (a loose file and a zip of it).
    copies: usize,
}

/// The title without a file extension that follows a closing bracket, as in
/// `6-Pak (USA).md`; lower case, for comparing copies of one game.
fn same_game_title(title: &str) -> String {
    let title = title.trim();
    if let Some((rest, extension)) = title.rsplit_once('.')
        && (1..=4).contains(&extension.len())
        && extension.chars().all(|c| c.is_ascii_alphanumeric())
        && rest.ends_with([')', ']'])
    {
        return rest.to_lowercase();
    }
    title.to_lowercase()
}

/// One row per game: the copies of a game in the library (the same name on
/// the same platform, with or without a file extension) become one row.
fn one_row_per_game(games: Vec<Found>) -> Vec<Found> {
    let mut rows: Vec<Found> = Vec::new();
    let mut seen: std::collections::HashMap<(String, String), usize> = Default::default();
    for game in games {
        let key = (game.platform.clone(), same_game_title(&game.title));
        match seen.get(&key) {
            Some(&at) => {
                let row = &mut rows[at];
                row.copies += game.copies;
                row.verified = row.verified.max(game.verified);
                row.possible = row.possible.max(game.possible);
                row.other = row.other.max(game.other);
            }
            None => {
                seen.insert(key, rows.len());
                rows.push(game);
            }
        }
    }
    rows
}

#[derive(Debug, Default)]
pub(super) struct Answer {
    games: Vec<Found>,
    verified: usize,
    /// For each exhibit, the copies it could be explored with.
    pub(super) copies: Arc<Copies>,
    /// How many games the library had.
    looked_at: usize,
}

pub(super) fn look(library: &Library, list: &KnownDiscoveries) -> Answer {
    let started = Instant::now();
    let mut games: Vec<Found> = Vec::new();
    let mut copies = Copies::default();
    for game in &library.games {
        let found = list.for_game(&known_game(game));
        if found.is_empty() {
            continue;
        }
        for found in &found {
            copies.add(found.entry, game, found.fit(), found.gap.clone());
        }
        let verified = found.iter().filter(|found| found.verified()).count();
        games.push(Found {
            id: game.archive.id,
            title: game.title.clone(),
            platform: game.platform.clone(),
            verified,
            possible: found.len() - verified,
            other: found
                .iter()
                .filter(|found| found.gap.as_ref().is_some_and(|gap| gap.other_version()))
                .count(),
            copies: 1,
        });
    }
    let mut games = one_row_per_game(games);
    games.sort_by_cached_key(|game| {
        (
            game.verified == 0,
            game.possible == game.other,
            game.title.to_lowercase(),
        )
    });
    let verified = games.iter().filter(|game| game.verified > 0).count();
    log::debug!(
        "museum: {} of {} games have discoveries, {} ms",
        games.len(),
        library.games.len(),
        started.elapsed().as_millis()
    );
    Answer {
        games,
        verified,
        copies: Arc::new(copies),
        looked_at: library.games.len(),
    }
}

#[derive(Debug, Default)]
pub(super) struct InLibrary {
    /// What the answer, or the running look, is about. Weak: neither the
    /// library nor the list is kept alive by it.
    about: Option<(Weak<Library>, Weak<KnownDiscoveries>)>,
    running: Option<Receiver<Answer>>,
    answer: Option<Answer>,
    words: String,
    /// The Museum was just entered: open it on the selected game, once the
    /// look is done, when it has something for that game.
    open_selected: bool,
    /// The selected game the Museum has nothing for, to say so.
    nothing_for: Option<i64>,
}

/// Whether one of the rows is this game: the row itself, or another copy of
/// the same game that was folded into it.
fn has_row(games: &[Found], id: i64, platform: &str, title: &str) -> bool {
    let same = same_game_title(title);
    games.iter().any(|found| {
        found.id == id || (found.platform == platform && same_game_title(&found.title) == same)
    })
}

impl InLibrary {
    /// Each exhibit's copies; `None` until the first look is done.
    pub(super) fn copies(&self) -> Option<Arc<Copies>> {
        self.answer.as_ref().map(|answer| answer.copies.clone())
    }

    /// The Museum was entered from another page.
    pub(super) fn entered(&mut self) {
        self.open_selected = true;
        self.nothing_for = None;
    }

    /// Whether the Museum has an entry for this game; `None` while looking.
    fn has(&self, game: &Game) -> Option<bool> {
        let answer = self.answer.as_ref()?;
        Some(has_row(
            &answer.games,
            game.archive.id,
            &game.platform,
            &game.title,
        ))
    }

    /// Starts a look when the library or the list is another one than last
    /// time, and takes in a finished one.
    fn follow(
        &mut self,
        context: &egui::Context,
        library: &Arc<Library>,
        list: &Arc<KnownDiscoveries>,
    ) {
        let now = (Arc::downgrade(library), Arc::downgrade(list));
        let same = self
            .about
            .as_ref()
            .is_some_and(|about| about.0.ptr_eq(&now.0) && about.1.ptr_eq(&now.1));
        if !same {
            let (sender, receiver) = channel();
            let (library, list, repaint) = (library.clone(), list.clone(), context.clone());
            super::backend::spawn_worker(move || {
                let _ = sender.send(look(&library, &list));
                repaint.request_repaint();
            });
            self.about = Some(now);
            // The last answer stays on screen; an older look is not taken in.
            self.running = Some(receiver);
        }
        let Some(running) = &self.running else {
            return;
        };
        match running.try_recv() {
            Ok(answer) => {
                self.answer = Some(answer);
                self.running = None;
            }
            Err(TryRecvError::Empty) => context.request_repaint_after(Duration::from_millis(100)),
            Err(TryRecvError::Disconnected) => self.running = None,
        }
    }

    /// Draws the section; returns the game to open.
    fn show(&mut self, ui: &mut egui::Ui) -> Option<i64> {
        kit::section_title(ui, "In your library");
        let small = |ui: &mut egui::Ui, text: String| {
            ui.label(
                egui::RichText::new(text)
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        };
        let Some(answer) = &self.answer else {
            small(ui, "Looking for discoveries for your games…".into());
            return None;
        };
        if answer.looked_at == 0 {
            small(
                ui,
                "Your games are still being read, or none have been added yet.".into(),
            );
            return None;
        }
        if answer.games.is_empty() {
            small(
                ui,
                "None of your games match this list yet. New games are matched by themselves."
                    .into(),
            );
            return None;
        }
        small(
            ui,
            format!(
                "{} of your games have discoveries: {} with at least one verified for your exact \
                 version, {} with possible matches only. New games are matched by themselves.",
                answer.games.len(),
                answer.verified,
                answer.games.len() - answer.verified
            ),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.words)
                .id_salt("museum_library_words")
                .hint_text("Find one of your games…")
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        let wanted = self.words.to_lowercase();
        let mut open = None;
        let mut matching = answer.games.iter().filter(|game| {
            let text = format!(
                "{} {} {}",
                game.title,
                game.platform,
                archivefs_core::platform::display_name_for(&game.platform)
            )
            .to_lowercase();
            wanted.split_whitespace().all(|word| text.contains(word))
        });
        for game in matching.by_ref().take(MAX_GAMES) {
            // The button stays put; the name and the facts sit beside it in
            // their own column, so a long name wraps there and can never push
            // the page wider than the window.
            ui.horizontal_top(|ui| {
                if kit::secondary_button(ui, "Show").clicked() {
                    open = Some(game.id);
                }
                ui.vertical(|ui| {
                    let room = ui.available_width().max(60.0);
                    ui.set_max_width(room);
                    wrapped_text(ui, &game.title, kit::BODY, true);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(archivefs_core::platform::display_name_for(
                                &game.platform,
                            ))
                            .size(kit::SMALL),
                        );
                        if game.verified > 0 {
                            kit::status_chip(
                                ui,
                                &format!("{} verified", game.verified),
                                Chip::Good,
                            );
                        }
                        let near = game.possible - game.other;
                        if near > 0 {
                            kit::status_chip(ui, &format!("{near} possible"), Chip::Attention);
                        }
                        if game.other > 0 {
                            kit::status_chip(
                                ui,
                                &format!("{} for another version", game.other),
                                Chip::Neutral,
                            );
                        }
                        if game.copies > 1 {
                            kit::status_chip(ui, &format!("{} copies", game.copies), Chip::Neutral);
                        }
                    });
                });
            });
        }
        let more = matching.count();
        if more > 0 {
            small(ui, format!("{more} more. Type a name to find one."));
        }
        ui.add_space(kit::GAP);
        open
    }
}

/// A name on as many rows as it needs inside the room there is; a name with no
/// spaces at all (a long file name) is broken at the edge instead of running
/// past it.
fn wrapped_text(ui: &mut egui::Ui, text: &str, size: f32, strong: bool) {
    let width = ui.available_width().max(1.0);
    let font = egui::FontId::proportional(size);
    let longest = text
        .split_whitespace()
        .map(|word| crate::gui_v2::title_fit::text_width(ui, word, &font))
        .fold(0.0_f32, f32::max);
    let mut format = egui::TextFormat {
        font_id: font,
        color: ui.visuals().text_color(),
        ..Default::default()
    };
    if strong {
        format.color = ui.visuals().strong_text_color();
    }
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), format);
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 3,
        break_anywhere: longest > width,
        overflow_character: Some('…'),
    };
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    ui.painter()
        .galley(rect.min, galley, ui.visuals().text_color());
    response.on_hover_text(text);
}

impl App {
    /// Keeps what the exhibits know about the library up to date, on every
    /// page that shows them. False until a list is loaded.
    pub(super) fn follow_discoveries(&mut self, context: &egui::Context) -> bool {
        let known = &mut self.cheats_centre.known;
        let Some(list) = known.list().cloned() else {
            return false;
        };
        known.in_library.follow(context, &self.library, &list);
        true
    }

    /// Starts checking the copy whose "add it to RetroArch" button was pressed,
    /// with the emulator that copy would play in.
    pub(super) fn check_pressed_code(&mut self, context: &egui::Context) {
        let code = &mut self.cheats_centre.known.code;
        let Some(file) = code.pressed_copy() else {
            return;
        };
        let game = (self.library.games.iter()).find(|game| game.archive.absolute_path == file);
        // Its catalogue results are still being read: answer once they are in.
        if game.is_some_and(|game| game.checks_pending) {
            context.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        let job = game.map(super::bg_readiness::Job::for_game);
        let env = self
            .native_workflows
            .as_ref()
            .and_then(|w| super::bg_readiness::EnvSnapshot::capture(w.emulator_readiness()));
        // Its answer decides whether the code may go in at all, so wait for it.
        if env.is_none()
            && code.may_wait()
            && let Some(workflows) = &mut self.native_workflows
            && workflows.look_for_emulators(context)
        {
            context.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        code.start_pressed(context, move || {
            super::bg_readiness::plays_in(env.as_ref(), job.as_ref())
        });
    }

    /// Starts the game whose Play was pressed on a discovery, the same way its
    /// own card does.
    pub(super) fn play_pressed(&mut self, context: &egui::Context) {
        let Some(file) = self.cheats_centre.known.code.take_play() else {
            return;
        };
        let game = (self.library.games.iter())
            .find(|game| game.archive.absolute_path == file)
            .map(|game| game.archive.id);
        match game {
            Some(id) => self.card_play(context, id),
            None => self.cheats_centre.known.code.game_gone(file),
        }
    }

    pub(super) fn museum_library(&mut self, ui: &mut egui::Ui) {
        if !self.follow_discoveries(ui.ctx()) {
            return;
        }
        self.museum_open_selected();
        let library = self.library.clone();
        let known = &mut self.cheats_centre.known;
        // One game's exhibits are open: they come first on the page.
        if known.museum_game().is_some() {
            known.update_museum_game(&library);
            return;
        }
        if let Some(game) = (known.in_library.nothing_for).and_then(|id| library.game(id)) {
            wrapped_text(
                ui,
                &format!(
                    "Not available for this game: the Museum has nothing for {} yet. The whole \
                     Museum is shown; {} stays your selected game.",
                    game.shown_title(),
                    game.shown_title()
                ),
                kit::SMALL,
                false,
            );
        }
        if let Some(game) = known.in_library.show(ui) {
            known.set_museum_game(library.game(game));
            known.in_library.nothing_for = None;
            // The game opened here is the selected game on every page.
            self.select_game(game);
        }
    }

    /// On entering the Museum: the selected game's exhibits open by
    /// themselves, so the game is not picked again. A game the Museum has
    /// nothing for is said so, and stays selected.
    fn museum_open_selected(&mut self) {
        if !self.cheats_centre.known.in_library.open_selected {
            return;
        }
        let selected = self.selected_game();
        let library = self.library.clone();
        let known = &mut self.cheats_centre.known;
        let game = selected.and_then(|id| library.game(id));
        let (Some(game), None) = (game, known.museum_game()) else {
            // No selected game, or a page opened the Museum on a game itself.
            known.in_library.open_selected = false;
            return;
        };
        let Some(has) = known.in_library.has(game) else {
            return;
        };
        known.in_library.open_selected = false;
        if has {
            known.set_museum_game(Some(game));
        } else {
            known.in_library.nothing_for = selected;
        }
    }
}

#[cfg(test)]
#[path = "museum_library_tests.rs"]
mod tests;

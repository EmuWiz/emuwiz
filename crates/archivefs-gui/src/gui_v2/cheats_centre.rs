//! Cheats Centre: one destination for cheats, built only from existing
//! pages and backends. It owns navigation and presentation: pick a game, say
//! what you want to do, and every action opens the existing page for it.
//! The saved-cheats list is Game Details' own card (`detail_cheats`), shown
//! here for the picked game, so there is no second copy of that page.
//!
//! Technical detail (where the cheat library is kept, the other cheat
//! tools) sits in a collapsed Advanced section.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::cheat_store::{CheatStore, Stage};
use eframe::egui::{self, Color32, Rect, RichText, Sense, Stroke, vec2};

use super::{
    App,
    backend::SpawnWorkerThread as _,
    home_blue::front,
    library::{Game, Library},
    media_sources::Kind,
    nav_groups::{NavIcon, paint_icon},
    routes::{Route, Section, ToolPage},
};
use crate::ui::theme::blue;
use crate::ui::{components::blue_compact, neon, page_kit as kit};

/// EmuWiz's own picture: mossy ruins and a golden crystal, drawn for this page.
const HERO: &[u8] = include_bytes!("../../assets/emuwiz_cheats_hero.jpg");

/// The most games listed at once under the search box.
const MAX_TILES: usize = 8;
const TILE_WIDTH: f32 = 168.0;
const PICKED_COVER: egui::Vec2 = egui::vec2(120.0, 160.0);
/// How many games with saved cheats are offered to go on with.
const MAX_CONTINUE: usize = 6;
/// The saved cheats are counted again this often while the page is shown.
const COUNT_AGAIN: Duration = Duration::from_secs(10);

/// A game in the library that has saved cheats.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedGame {
    id: i64,
    cheats: usize,
    /// How many of them the person saw change the game (stage 3). The rest
    /// are experimental: imported, or written to memory and not confirmed.
    confirmed: usize,
    last_saved: u64,
}

/// The page's own memory: which game is picked and the search typed.
#[derive(Debug, Default)]
pub(super) struct CheatsCentre {
    game: Option<i64>,
    search: String,
    /// The games found for a search, for the library they were found in.
    found: Option<(String, usize, Vec<i64>)>,
    saved: Vec<SavedGame>,
    /// Why the saved cheats could not be read, when they could not: shown as
    /// unavailable, never as "none saved".
    saved_unavailable: Option<String>,
    /// The saved cheats have been looked at once: only then is "none" an answer.
    pub(super) saved_known: bool,
    counting: Option<Receiver<Result<Vec<SavedGame>, String>>>,
    counted: Option<Instant>,
    /// Bring the game picker, or the saved cheats, into view once.
    to_picker: bool,
    to_saved: bool,
    pub(super) known: super::known_discoveries_view::KnownView,
}

/// One thing the person can do, with the page it opens.
struct Action {
    icon: NavIcon,
    accent: Color32,
    title: &'static str,
    say: &'static str,
    /// The button once it can be used.
    button: &'static str,
    /// The warning that belongs at this action, shown beside it.
    warning: Option<&'static str>,
    needs_game: bool,
    route: fn(Option<i64>) -> Route,
}

pub(super) fn game_route(game: Option<i64>, section: Section) -> Route {
    game.map_or(Route::Section(section), |game| Route::Task {
        section,
        game,
    })
}

/// The first [`MAIN_ACTIONS`] are the large cards; the rest follow below.
const MAIN_ACTIONS: usize = 3;
const FIND_CODES: usize = 0;
const MANAGE: usize = 2;
const CHOOSE: &str = "Choose a game";

const ACTIONS: [Action; 6] = [
    Action {
        icon: NavIcon::Magnifier,
        accent: blue::CYAN,
        title: "Find cheat codes",
        say: "Search the cheat catalogues for this game.",
        button: "Find codes",
        warning: None,
        needs_game: true,
        route: |game| game_route(game, Section::Mods),
    },
    Action {
        icon: NavIcon::Controller,
        accent: blue::VIOLET,
        title: "Find a value myself",
        say: "Play the game and search its memory for lives, health or money.",
        button: "Open Cheat Finder",
        warning: Some(
            "Runs the game in its own window. Your real saves are not touched unless you turn on Keep Progress there.",
        ),
        needs_game: true,
        route: |game| game.map_or(Route::Section(Section::Mods), Route::CheatFinder),
    },
    Action {
        icon: NavIcon::Sparkle,
        accent: neon::GOLD,
        title: "Manage cheats",
        say: "Turn on, edit, back up and restore the cheats you keep for this game.",
        button: "Show my cheats",
        warning: None,
        needs_game: true,
        route: |game| game.map_or(Route::Section(Section::Games), Route::Game),
    },
    Action {
        icon: NavIcon::Controller,
        accent: blue::CYAN,
        title: "Play with cheats",
        say: "Start the game with the cheats you ticked.",
        button: "Go to Play",
        warning: None,
        needs_game: true,
        route: |game| game_route(game, Section::Launch),
    },
    Action {
        icon: NavIcon::Disk,
        accent: blue::VIOLET,
        title: "Keep progress",
        say: "Save and recover what a cheat session did in the game.",
        button: "Open Save Manager",
        warning: Some(
            "Your own memory card is only changed after a backup, and Undo stays available.",
        ),
        needs_game: false,
        route: |_| Route::Tool(ToolPage::SaveManager),
    },
    Action {
        icon: NavIcon::Pencil,
        accent: blue::VIOLET,
        title: "Edit a save",
        say: "Change money, lives or items in a save file.",
        button: "Open Save Editor",
        warning: Some("You see the original and proposed values before anything is written."),
        needs_game: false,
        route: |_| Route::Tool(ToolPage::SaveEditor),
    },
];

impl CheatsCentre {
    /// Opens the page with this game already chosen.
    pub(super) fn pick(&mut self, game: i64) {
        self.game = Some(game);
    }

    /// The games with saved cheats as last counted, for the Museum's "Your own
    /// discoveries"; an unreadable store is an error, never an empty list.
    pub(super) fn own_discoveries(&self) -> Result<Vec<super::museum_own::Own>, String> {
        if let Some(why) = &self.saved_unavailable {
            return Err(why.clone());
        }
        Ok(self
            .saved
            .iter()
            .map(|saved| super::museum_own::Own {
                game: saved.id,
                cheats: saved.cheats,
                confirmed: saved.confirmed,
            })
            .collect())
    }

    #[cfg(test)]
    pub(super) fn is_counting(&self) -> bool {
        self.counting.is_some() || self.counted.is_some()
    }

    /// Counts the saved cheats away from the drawing thread, now and then.
    pub(super) fn count_saved(&mut self, context: &egui::Context, library: &Arc<Library>) {
        if let Some(counting) = &self.counting {
            match counting.try_recv() {
                Ok(Ok(saved)) => {
                    self.saved = saved;
                    self.saved_known = true;
                    self.saved_unavailable = None;
                    self.counting = None;
                }
                Ok(Err(why)) => {
                    self.saved_unavailable = Some(why);
                    self.counting = None;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.counting = None,
            }
        }
        if self.counted.is_some_and(|at| at.elapsed() < COUNT_AGAIN) {
            return;
        }
        // Before the library is read no saved cheat can be joined to a game:
        // counting now would answer "none" until the next count.
        if library.games.is_empty() || library.still_loading() {
            return;
        }
        self.counted = Some(Instant::now());
        let root = match super::game_cheats::store_root() {
            Ok(root) => root,
            Err(why) => {
                self.saved_unavailable = Some(why);
                return;
            }
        };
        let (library, repaint) = (library.clone(), context.clone());
        let (sender, receiver) = channel();
        let started = std::thread::Builder::new()
            .name("emuwiz-saved-cheats".into())
            .spawn_worker_thread(move || {
                let _ = sender.send(saved_games(&root, &library));
                repaint.request_repaint();
            });
        self.counting = started.is_ok().then_some(receiver);
    }

    /// The games whose name or system holds the words typed; looked for once
    /// per search, not once per frame.
    fn matching(&mut self, library: &Arc<Library>, shown_first: &[i64]) -> Vec<i64> {
        let wanted = self.search.trim().to_lowercase();
        if wanted.is_empty() && !shown_first.is_empty() {
            return shown_first.iter().take(MAX_TILES).copied().collect();
        }
        let at = Arc::as_ptr(library) as usize;
        if let Some((words, library, games)) = &self.found
            && *words == wanted
            && *library == at
        {
            return games.clone();
        }
        let strict = |game: &&super::library::Game| {
            wanted
                .split_whitespace()
                .all(|word| game.search.contains(word))
        };
        // The best matches first, so a cap never hides the game that was typed
        // behind ones that merely contain its words ("New Super Mario Land"
        // before "Super Mario World").
        let mut found: Vec<&super::library::Game> = library.games.iter().filter(strict).collect();
        found.sort_by_key(|game| match_rank(game, &wanted));
        let mut games: Vec<i64> = found
            .into_iter()
            .take(MAX_TILES)
            .map(|game| game.archive.id)
            .collect();
        if games.is_empty() {
            // Nothing holds the words exactly: look again ignoring punctuation
            // and the "1" or "I" people add for the first game of a series.
            let words = relaxed_words(&wanted);
            games = library
                .games
                .iter()
                .filter(|game| matches_relaxed(&game.search, &words))
                .take(MAX_TILES)
                .map(|game| game.archive.id)
                .collect();
        }
        self.found = Some((wanted, at, games.clone()));
        games
    }
}

/// What the picker offers before anything is typed: the games just opened
/// (most recent first), then the ones with a cover, each game once.
fn opened_then_covered(opened: &[i64], covered: &[i64]) -> Vec<i64> {
    let mut first: Vec<i64> = Vec::with_capacity(opened.len() + covered.len());
    for id in opened.iter().chain(covered) {
        if !first.contains(id) {
            first.push(*id);
        }
    }
    first
}

/// 0 when the title starts with what was typed, 1 when it holds it as typed,
/// 2 when it only holds all of its words.
fn match_rank(game: &super::library::Game, wanted: &str) -> u8 {
    if game.title.to_lowercase().starts_with(wanted) {
        0
    } else if game.search.contains(wanted) {
        1
    } else {
        2
    }
}

/// The words of a search with punctuation as spaces, and without a lone "1" or
/// "i": the first game of a series is often filed without its number.
fn relaxed_words(wanted: &str) -> Vec<String> {
    let words = plain_words(wanted);
    let kept: Vec<String> = words
        .iter()
        .filter(|word| !matches!(word.as_str(), "1" | "i"))
        .cloned()
        .collect();
    if kept.is_empty() { words } else { kept }
}

fn plain_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_relaxed(search: &str, words: &[String]) -> bool {
    let have = plain_words(search);
    !words.is_empty() && words.iter().all(|word| have.iter().any(|h| h == word))
}

/// What sets one tile apart from another that shows the same name: the
/// version and region tags of its file name ("USA", "Rev 1", "Disk 1"). They
/// come first and alone, because the system is already on the tile's banner
/// and a narrow tile cuts the end of its line off. Games whose names are not
/// shared keep their system.
fn tile_details(games: &[(String, String, String)]) -> Vec<String> {
    games
        .iter()
        .map(|(shown, platform, raw)| {
            let shared = games
                .iter()
                .filter(|(other, other_platform, _)| other == shown && other_platform == platform)
                .count()
                > 1;
            match (shared, tags_of(raw)) {
                (true, tags) if !tags.is_empty() => tags,
                (true, _) => "another copy".to_owned(),
                _ => platform.clone(),
            }
        })
        .collect()
}

/// The words inside the trailing ( ) and [ ] groups of a file name.
fn tags_of(name: &str) -> String {
    let mut tags = Vec::new();
    let mut rest = name.trim();
    while let Some(open) = rest.chars().last().and_then(|c| match c {
        ')' => Some('('),
        ']' => Some('['),
        _ => None,
    }) {
        let Some(at) = rest.rfind(open) else { break };
        let inner = rest[at + 1..rest.len() - 1].trim();
        if !inner.is_empty() {
            tags.insert(0, inner.to_owned());
        }
        rest = rest[..at].trim_end();
    }
    tags.join(" · ")
}

/// Library games whose file has the name and size of one with saved cheats,
/// last saved first. Only for finding the way back to a game: its cheats are
/// shown and used only after the file itself proved to be that game.
#[cfg(test)]
fn games_with_cheats(root: &Path, library: &Library) -> Vec<SavedGame> {
    saved_games(root, library).unwrap_or_default()
}

/// The same, telling a store that could not be read apart from one that
/// holds nothing: no store yet is "nothing saved", an unreadable one is an
/// error the page shows.
fn saved_games(root: &Path, library: &Library) -> Result<Vec<SavedGame>, String> {
    // Looking never makes a store that is not there.
    if !root.join("games").is_dir() {
        return Ok(Vec::new());
    }
    let games = CheatStore::open(root).and_then(|store| store.all_games())?;
    let mut wanted: std::collections::HashMap<(String, u64), (usize, usize, u64)> = games
        .into_iter()
        .map(|(key, cheats)| {
            let last = cheats.iter().map(|cheat| cheat.saved_at).max();
            let confirmed = cheats
                .iter()
                .filter(|cheat| cheat.stage == Stage::BehaviourVerified)
                .count();
            (
                (key.basename_hint, key.size),
                (cheats.len(), confirmed, last.unwrap_or(0)),
            )
        })
        .collect();
    let mut saved = Vec::new();
    for game in &library.games {
        if wanted.is_empty() {
            break;
        }
        let (Some(name), Some(size)) = (
            game.archive.absolute_path.file_name(),
            game.archive.size_bytes,
        ) else {
            continue;
        };
        let key = (name.to_string_lossy().into_owned(), size);
        if let Some((cheats, confirmed, last_saved)) = wanted.remove(&key) {
            saved.push(SavedGame {
                id: game.archive.id,
                cheats,
                confirmed,
                last_saved,
            });
        }
    }
    saved.sort_by_key(|game| std::cmp::Reverse(game.last_saved));
    Ok(saved)
}

fn cheats_word(count: usize) -> String {
    match count {
        1 => "1 cheat".into(),
        count => format!("{count} cheats"),
    }
}

/// Mr Wizzy's line, from what is known about the picked game.
fn wizzy_words(game: Option<&str>, saved: Option<usize>) -> String {
    match (game, saved) {
        (None, _) => {
            "Choose a game and I'll find its cheats. No codes for it? Try Find a value myself."
                .into()
        }
        (Some(game), Some(count)) => format!(
            "You have {} saved for {game}. Turn on the ones you want, then choose Play with cheats.",
            cheats_word(count)
        ),
        (Some(game), None) => format!(
            "No cheats saved for {game} yet. Start with Find cheat codes, or use Find a value myself to look for lives, health or money."
        ),
    }
}

/// Equal-width cells in as many columns as fit.
fn columns(
    ui: &mut egui::Ui,
    least: f32,
    most: usize,
    count: usize,
    mut cell: impl FnMut(&mut egui::Ui, usize),
) {
    let width = ui.available_width();
    let columns = kit::columns_for(width, least).clamp(1, most.min(count.max(1)));
    let each = (width - kit::GAP * (columns as f32 - 1.0)) / columns as f32;
    for first in (0..count).step_by(columns) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = kit::GAP;
            for index in first..(first + columns).min(count) {
                ui.allocate_ui_with_layout(
                    vec2(each, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(each);
                        cell(ui, index);
                    },
                );
            }
        });
        ui.add_space(kit::GAP);
    }
}

impl App {
    pub(super) fn cheats_centre(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        self.cheats_centre.count_saved(ui.ctx(), &library);
        let picked = self
            .cheats_centre
            .game
            .and_then(|id| library.game(id).cloned());
        egui::ScrollArea::vertical()
            .min_scrolled_height(200.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let margin = if blue_compact(ui) { 0 } else { 12 };
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(margin, 0))
                    .show(ui, |ui| {
                        self.cheats_hero(ui);
                        ui.add_space(kit::GAP);
                        if let Some(game) = &picked {
                            self.cheats_picked(ui, game);
                            ui.add_space(kit::GAP);
                        }
                        self.cheats_actions(ui, 0..MAIN_ACTIONS);
                        if picked.is_none() {
                            self.cheats_continue(ui, &library);
                            self.cheats_game_picker(ui, &library);
                        }
                        self.cheats_saved(ui, picked.as_ref());
                        neon::section_heading(
                            ui,
                            Some(&|p, r, c| paint_icon(p, NavIcon::Tools, r, c)),
                            "Play and progress",
                            false,
                        );
                        ui.add_space(6.0);
                        self.cheats_actions(ui, MAIN_ACTIONS..ACTIONS.len());
                        self.cheats_wizzy(ui, picked.as_ref());
                        ui.add_space(kit::GAP);
                        self.cheats_known(ui, picked.as_ref());
                        ui.add_space(kit::GAP);
                        self.cheats_advanced(ui);
                    });
            });
    }

    fn cheats_hero(&mut self, ui: &mut egui::Ui) {
        let compact = blue_compact(ui);
        let height = if compact { 120.0 } else { 190.0 };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let art = front::bundled_art(ui.ctx(), "cheats-hero", HERO);
        front::paint_hero(ui.painter(), rect, art.as_ref());
        let margin = if compact { 16.0 } else { 30.0 };
        let title = if compact { 28.0 } else { 44.0 };
        let top = rect.top() + ((height - title * 1.3 - 40.0) / 2.0).max(8.0);
        let mut words = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(margin, 0.0)).with_min_y(top))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        words.horizontal(|ui| {
            let (icon, _) = ui.allocate_exact_size(vec2(title, title), Sense::hover());
            paint_icon(ui.painter(), NavIcon::Controller, icon, blue::VIOLET);
            ui.add_space(4.0);
            ui.label(
                RichText::new("Cheats Centre")
                    .size(title)
                    .strong()
                    .color(Color32::WHITE),
            );
        });
        words.set_max_width((rect.width() * 0.55).max(240.0));
        words.label(
            RichText::new(Section::CheatsMods.purpose())
                .size(kit::BODY)
                .color(blue::PRIMARY_TEXT),
        );
    }

    /// The picked game with its cover.
    fn cheats_picked(&mut self, ui: &mut egui::Ui, game: &Game) {
        match self.selected_game_header(ui, game, &["Choose another game", "Game details"]) {
            Some(0) => self.cheats_centre.game = None,
            Some(_) => self.go(Route::Game(game.archive.id)),
            None => {}
        }
    }

    /// The game a page is about: its cover, its name, its system, and the
    /// page's own buttons. Returns the button pressed.
    pub(super) fn selected_game_header(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        buttons: &[&str],
    ) -> Option<usize> {
        let mut pressed = None;
        neon::panel(ui, Some(blue::CYAN), |ui| {
            ui.horizontal(|ui| {
                self.picture_tile(ui, game, Kind::Cover, PICKED_COVER);
                ui.add_space(kit::GAP);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(game.shown_title())
                            .size(kit::H2)
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    )
                    .on_hover_text(&game.title);
                    ui.label(
                        RichText::new(game.system_name())
                            .size(kit::BODY)
                            .color(blue::SECONDARY_TEXT),
                    );
                    ui.add_space(kit::GAP);
                    ui.horizontal_wrapped(|ui| {
                        for (index, label) in buttons.iter().enumerate() {
                            if neon::outline_button(ui, None, label).clicked() {
                                pressed = Some(index);
                            }
                        }
                    });
                });
            });
        });
        pressed
    }

    /// Games with saved cheats, the last saved first.
    fn cheats_continue(&mut self, ui: &mut egui::Ui, library: &Arc<Library>) {
        let saved: Vec<(Game, usize)> = self
            .cheats_centre
            .saved
            .iter()
            .filter_map(|saved| Some((library.game(saved.id)?.clone(), saved.cheats)))
            .take(MAX_CONTINUE)
            .collect();
        if saved.is_empty() {
            return;
        }
        neon::section_heading(
            ui,
            Some(&|p, r, _| paint_icon(p, NavIcon::Sparkle, r, neon::GOLD)),
            "Continue where you left off",
            false,
        );
        ui.add_space(6.0);
        let mut chosen = None;
        columns(ui, 300.0, 3, saved.len(), |ui, index| {
            let (game, cheats) = &saved[index];
            if self.cheats_continue_card(ui, game, *cheats) {
                chosen = Some(game.archive.id);
            }
        });
        if chosen.is_some() {
            self.cheats_centre.game = chosen;
        }
    }

    fn cheats_continue_card(&mut self, ui: &mut egui::Ui, game: &Game, cheats: usize) -> bool {
        const COVER: egui::Vec2 = egui::vec2(72.0, 84.0);
        let detail = format!("{} • {}", cheats_word(cheats), game.system_name());
        let title = game.shown_title();
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), COVER.y + 16.0), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{title}, {detail}"))
        });
        if !ui.is_rect_visible(rect) {
            return response.clicked();
        }
        ui.painter()
            .add(kit::glow(blue::VIOLET).as_shape(rect, neon::RADIUS));
        ui.painter().rect(
            rect,
            f32::from(neon::RADIUS),
            blue::CARD_SURFACE_TOP,
            Stroke::new(1.0_f32, blue::VIOLET.gamma_multiply(0.6)),
            egui::StrokeKind::Inside,
        );
        let mut inside = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("cheats-continue", game.archive.id))
                .max_rect(rect.shrink(8.0))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        self.picture_tile(&mut inside, game, Kind::Cover, COVER);
        inside.add_space(8.0);
        inside.vertical(|ui| {
            ui.add_space(16.0);
            ui.add(
                egui::Label::new(RichText::new(title).size(kit::BODY).strong())
                    .truncate()
                    .selectable(false),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(detail)
                        .size(kit::SMALL)
                        .color(blue::SECONDARY_TEXT),
                )
                .truncate()
                .selectable(false),
            );
        });
        front::lit_edge(ui, &response, f32::from(neon::RADIUS), blue::CYAN);
        response.clicked()
    }

    /// A search over the library, with covers.
    fn cheats_game_picker(&mut self, ui: &mut egui::Ui, library: &Arc<Library>) {
        let heading = ui.cursor().top();
        neon::section_heading(
            ui,
            Some(&|p, r, c| paint_icon(p, NavIcon::Grid, r, c)),
            CHOOSE,
            false,
        );
        ui.add_space(6.0);
        let search = ui.add(
            egui::TextEdit::singleline(&mut self.cheats_centre.search)
                .hint_text("Search your games by name…")
                .font(egui::FontId::proportional(kit::BODY))
                .margin(egui::Margin::symmetric(12, 10))
                .desired_width(f32::INFINITY),
        );
        if std::mem::take(&mut self.cheats_centre.to_picker) {
            search.request_focus();
            let at = Rect::from_min_max(egui::pos2(search.rect.left(), heading), search.rect.max);
            ui.scroll_to_rect(at.expand2(vec2(0.0, 240.0)), None);
        }
        ui.add_space(kit::GAP);
        let opened = self.imagery.recently_opened().to_vec();
        let covered = self
            .imagery
            .showcase(library, self.artwork.index.as_ref())
            .to_vec();
        let first = opened_then_covered(&opened, &covered);
        let games: Vec<Game> = self
            .cheats_centre
            .matching(library, &first)
            .into_iter()
            .filter_map(|id| library.game(id).cloned())
            .collect();
        if games.is_empty() {
            ui.label(
                RichText::new("No game matches. Add games from Game Library first.")
                    .size(kit::BODY),
            );
            ui.add_space(kit::GAP);
            return;
        }
        let details = tile_details(
            &games
                .iter()
                .map(|game| {
                    (
                        game.shown_title(),
                        game.platform.clone(),
                        game.title.clone(),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let mut chosen = None;
        let width = ui.available_width();
        let columns = kit::columns_for(width, TILE_WIDTH).clamp(1, MAX_TILES);
        let each = ((width - kit::GAP * (columns as f32 - 1.0)) / columns as f32).min(230.0);
        for (row, row_details) in games.chunks(columns).zip(details.chunks(columns)) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = kit::GAP;
                for (game, detail) in row.iter().zip(row_details) {
                    let title = game.shown_title();
                    if self.home_game_card(ui, game, (&title, detail), each, false) {
                        chosen = Some(game.archive.id);
                    }
                }
            });
            ui.add_space(kit::GAP);
        }
        if chosen.is_some() {
            self.cheats_centre.game = chosen;
        }
    }

    /// The large actions, each with the warning that belongs to it.
    fn cheats_actions(&mut self, ui: &mut egui::Ui, which: std::ops::Range<usize>) {
        let game = self.cheats_centre.game;
        let id = egui::Id::new(("cheats-actions-height", which.start));
        let width = ui.available_width();
        // Cards of one row end level: each is at least as tall as the tallest
        // was when last drawn at this width.
        let tallest = ui
            .data(|data| data.get_temp::<(f32, f32)>(id))
            .filter(|(at, _)| *at == width)
            .map_or(0.0, |(_, height)| height);
        let mut height: f32 = 0.0;
        let mut pressed = None;
        columns(ui, 300.0, 3, which.len(), |ui, offset| {
            let index = which.start + offset;
            let action = &ACTIONS[index];
            let ready = !action.needs_game || game.is_some();
            let mut used = 0.0;
            neon::panel(ui, Some(action.accent), |ui| {
                let top = ui.cursor().top();
                let (icon, _) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::hover());
                paint_icon(ui.painter(), action.icon, icon, action.accent);
                ui.label(
                    RichText::new(action.title)
                        .size(kit::H2)
                        .strong()
                        .color(blue::PRIMARY_TEXT),
                );
                ui.label(
                    RichText::new(action.say)
                        .size(kit::BODY)
                        .color(blue::BODY_TEXT),
                );
                if let Some(warning) = action.warning {
                    ui.label(
                        RichText::new(warning)
                            .size(kit::SMALL)
                            .color(ui.visuals().warn_fg_color),
                    );
                }
                ui.add_space(8.0);
                used = ui.cursor().top() - top;
                ui.add_space((tallest - used).max(0.0));
                let label = if ready { action.button } else { CHOOSE };
                let button = if ready && index < MAIN_ACTIONS {
                    neon::primary_button(ui, None, label)
                } else {
                    neon::outline_button(ui, None, label)
                };
                if button
                    .on_hover_text(if ready {
                        action.title
                    } else {
                        "Choose a game first"
                    })
                    .clicked()
                {
                    pressed = Some((index, ready));
                }
            });
            height = height.max(used);
        });
        if height != tallest {
            ui.data_mut(|data| data.insert_temp(id, (width, height)));
            ui.ctx().request_repaint();
        }
        match pressed {
            Some((_, false)) => self.cheats_centre.to_picker = true,
            // The list is on this page.
            Some((MANAGE, true)) => self.cheats_centre.to_saved = true,
            Some((index, true)) => {
                // "Find cheat codes" lands on the Cheats tab, not the Mods tab.
                if index == FIND_CODES {
                    self.mods.select_cheats();
                }
                self.go((ACTIONS[index].route)(game));
            }
            None => {}
        }
    }

    /// The picked game's saved cheats: Game Details' own card, unchanged.
    fn cheats_saved(&mut self, ui: &mut egui::Ui, game: Option<&Game>) {
        let Some(game) = game else {
            return;
        };
        let top = ui.cursor().min;
        neon::section_heading(
            ui,
            Some(&|p, r, _| paint_icon(p, NavIcon::Sparkle, r, neon::GOLD)),
            "Your cheats for this game",
            false,
        );
        ui.add_space(6.0);
        self.detail_cheats(ui, game);
        ui.add_space(kit::GAP);
        if std::mem::take(&mut self.cheats_centre.to_saved) {
            let end = egui::pos2(ui.max_rect().right(), ui.cursor().top());
            ui.scroll_to_rect(Rect::from_min_max(top, end), Some(egui::Align::Min));
        }
    }

    fn cheats_wizzy(&mut self, ui: &mut egui::Ui, game: Option<&Game>) {
        let saved = game.and_then(|game| {
            self.cheats_centre
                .saved
                .iter()
                .find(|saved| saved.id == game.archive.id)
                .map(|saved| saved.cheats)
        });
        let title = game.map(Game::shown_title);
        front::wizzy_strip(ui, true, &wizzy_words(title.as_deref(), saved), None);
    }

    /// The private list of known, untested discoveries (never applied here).
    fn cheats_known(&mut self, ui: &mut egui::Ui, game: Option<&Game>) {
        self.follow_discoveries(ui.ctx());
        self.cheats_centre.known.show(ui, game);
        self.check_pressed_code(ui.ctx());
        self.play_pressed(ui.ctx());
    }

    /// Technical detail and the other cheat tools, collapsed.
    fn cheats_advanced(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        kit::advanced_section(ui, "cheats_centre_advanced", |ui| {
            ui.label(
                RichText::new(
                    "Other cheat tools. Each opens the page that already does it; nothing here \
                     changes your files by itself.",
                )
                .size(kit::BODY),
            );
            ui.horizontal_wrapped(|ui| {
                if kit::secondary_button(ui, "Cheat extras").clicked() {
                    go = Some(Route::Tool(ToolPage::CheatExtras));
                }
                if kit::secondary_button(ui, "Mods & patches").clicked() {
                    go = Some(Route::Section(Section::Mods));
                }
                if kit::secondary_button(ui, "Memory cards").clicked() {
                    go = Some(Route::Tool(ToolPage::MemoryCards));
                }
            });
        });
        if let Some(route) = go {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_still_finds_the_first_game_of_a_series_filed_without_its_number() {
        let search = "simon the sorcerer (disk 1 of 6) amiga";
        let plain = "simon the sorcerer amiga";
        assert!(matches_relaxed(
            search,
            &relaxed_words("simon the sorcerer 1")
        ));
        assert!(matches_relaxed(
            plain,
            &relaxed_words("simon the sorcerer 1")
        ));
        assert!(matches_relaxed("dr. mario nes", &relaxed_words("dr mario")));
        assert!(!matches_relaxed(
            plain,
            &relaxed_words("simon the sorcerer 2")
        ));
        // A search of only "1" still means something.
        assert!(matches_relaxed("1942 arcade 1", &relaxed_words("1")));
        assert!(!matches_relaxed(plain, &[]));
    }

    #[test]
    fn the_game_that_was_typed_is_not_hidden_behind_games_that_only_contain_its_words() {
        let game =
            |title: &str| {
                let mut game = super::super::library::Game::from_archive(
                    super::super::tests::archive(1, title, Some("SNES")),
                );
                game.search = title.to_lowercase();
                game
            };
        let wanted = "super mario world";
        assert_eq!(match_rank(&game("Super Mario World (USA)"), wanted), 0);
        assert_eq!(match_rank(&game("Hack of Super Mario World"), wanted), 1);
        assert_eq!(match_rank(&game("New Super Mario Land (World)"), wanted), 2);
    }

    #[test]
    fn tiles_with_the_same_name_say_which_version_or_region_each_is() {
        let game = |shown: &str, platform: &str, raw: &str| {
            (shown.to_owned(), platform.to_owned(), raw.to_owned())
        };
        let details = tile_details(&[
            game("Sonic", "Game Gear", "Sonic (USA) (Rev 1)"),
            game("Sonic", "Game Gear", "Sonic (Europe)"),
            game("Sonic", "Game Gear", "Sonic"),
            game("Columns", "Game Gear", "Columns (Japan)"),
        ]);
        assert_eq!(details[0], "USA · Rev 1");
        assert_eq!(details[1], "Europe");
        assert_eq!(details[2], "another copy");
        assert_eq!(details[3], "Game Gear");
        assert_eq!(tags_of("Game [!] (USA)"), "! · USA");
    }

    #[test]
    fn every_action_opens_the_existing_page_for_the_picked_game() {
        let routes: Vec<Route> = ACTIONS.iter().map(|a| (a.route)(Some(7))).collect();
        assert_eq!(
            routes[0],
            Route::Task {
                section: Section::Mods,
                game: 7
            }
        );
        assert_eq!(routes[1], Route::CheatFinder(7));
        assert_eq!(routes[2], Route::Game(7));
        assert_eq!(
            routes[3],
            Route::Task {
                section: Section::Launch,
                game: 7
            }
        );
        // Save pages are the single existing implementations.
        assert_eq!(routes[4], Route::Tool(ToolPage::SaveManager));
        assert_eq!(routes[5], Route::Tool(ToolPage::SaveEditor));
    }

    #[test]
    fn only_game_actions_need_a_game_and_none_opens_without_one_by_accident() {
        let needs: Vec<bool> = ACTIONS.iter().map(|a| a.needs_game).collect();
        assert_eq!(needs, [true, true, true, true, false, false]);
        for action in ACTIONS.iter().filter(|a| a.needs_game) {
            // Without a game the button is disabled; the fallback is a page, never a launch.
            assert!(!matches!(
                (action.route)(None),
                Route::Task {
                    section: Section::Launch,
                    ..
                }
            ));
        }
    }

    #[test]
    fn the_warnings_stay_at_their_actions() {
        assert!(
            ACTIONS[1]
                .warning
                .is_some_and(|w| w.contains("Keep Progress"))
        );
        assert!(ACTIONS[4].warning.is_some_and(|w| w.contains("Undo")));
        assert!(
            ACTIONS[5]
                .warning
                .is_some_and(|w| w.contains("proposed values"))
        );
    }

    #[test]
    fn mr_wizzy_says_only_what_is_known_about_the_game() {
        assert!(wizzy_words(None, None).starts_with("Choose a game"));
        assert!(wizzy_words(Some("Moss Kingdom"), None).contains("No cheats saved"));
        assert!(wizzy_words(Some("Moss Kingdom"), Some(1)).contains("1 cheat saved"));
    }

    /// Finding the way back to a game never makes a cheat store.
    #[test]
    fn looking_for_saved_cheats_creates_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("cheat-workshop");
        assert!(games_with_cheats(&root, &Library::default()).is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn the_picker_offers_just_opened_games_before_covered_ones() {
        assert_eq!(
            opened_then_covered(&[7, 3], &[3, 9, 7, 4]),
            vec![7, 3, 9, 4]
        );
        assert_eq!(opened_then_covered(&[], &[5, 6]), vec![5, 6]);
        assert!(opened_then_covered(&[], &[]).is_empty());
    }
}

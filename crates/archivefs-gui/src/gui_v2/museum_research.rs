//! The Museum's "Research results": what the research tools already found, one
//! row per game, joined to the library by the file's SHA-1.
//!
//! Nothing is researched, verified or written here. The runs are read by the
//! reader the Research Centre uses (`archivefs_core::research_results`), away
//! from the drawing thread, when the Museum is entered. A finding is
//! "Confirmed by you" or "Experimental (not verified)" exactly as that reader
//! says; neither is ever called verified, and neither is mixed with the saved
//! cheats or the exhibits. Results that cannot be read are said to be
//! unavailable, never shown as none.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Weak};

use archivefs_core::research_results::{ResultsScan, RunSummary, Trust, scan};
use eframe::egui;

use super::{
    App,
    library::{Game, Library},
    museum_own::{CONFIRMED_BY_YOU, EXPERIMENTAL},
    nav_groups::{NavIcon, paint_icon},
    research_centre::{SYSTEMS, bridge_problem_text, system_label, when_text},
    routes::{Route, ToolPage},
};
use crate::ui::{neon, page_kit as kit};

/// The most games drawn at once, and findings named for each.
const MAX_ROWS: usize = 8;
const MAX_TITLES: usize = 4;

/// What the research tools found for one game, over all its runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Researched {
    /// The library game with these very bytes, when there is one.
    library: Option<i64>,
    name: String,
    system: String,
    sha1: String,
    runs: usize,
    /// The newest run, as its folder names it.
    when: String,
    /// Each finding once, by title; true when the person confirmed it.
    findings: Vec<(String, bool)>,
}

impl Researched {
    fn confirmed(&self) -> usize {
        self.findings.iter().filter(|finding| finding.1).count()
    }
}

/// One finished look: the games, and the systems whose results could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Look {
    games: Vec<Researched>,
    /// Runs that stopped before writing a report: never "nothing found".
    unfinished: usize,
    unavailable: Vec<(String, String)>,
}

/// A run that left neither a report nor a finding says nothing about its game.
fn finished(run: &RunSummary) -> bool {
    run.has_report || !run.findings.is_empty()
}

/// One row per game. Runs come newest first, so the first one names the game.
/// A finding two runs made is one finding, confirmed if either is.
fn per_game(runs: Vec<RunSummary>) -> Vec<Researched> {
    let mut games: BTreeMap<(String, String), Researched> = BTreeMap::new();
    for run in runs {
        let game = games
            .entry((run.system_id.clone(), run.sha1.clone()))
            .or_insert_with(|| Researched {
                name: run.game.clone(),
                system: run.system_id.clone(),
                sha1: run.sha1.clone(),
                ..Default::default()
            });
        game.runs += 1;
        game.when = game.when.clone().max(run.when);
        for finding in run.findings {
            let confirmed = matches!(finding.trust, Trust::ConfirmedByYou(_));
            match game.findings.iter_mut().find(|f| f.0 == finding.title) {
                Some(known) => known.1 |= confirmed,
                None => game.findings.push((finding.title, confirmed)),
            }
        }
    }
    let mut games: Vec<Researched> = games.into_values().collect();
    for game in &mut games {
        // Confirmed findings are named first; the rest keep their order.
        game.findings.sort_by_key(|finding| !finding.1);
    }
    games
}

/// The SHA-1s already saved for `game`: of its file, and of the game inside it.
fn sha1s(game: &Game) -> impl Iterator<Item = String> + '_ {
    let saved = [&game.dat_exact_hashes, &game.saved_hashes]
        .into_iter()
        .filter_map(|hashes| hashes.as_ref().and_then(|hashes| hashes.sha1.as_deref()));
    let content = game
        .verified_content
        .as_deref()
        .and_then(|content| content.sha1.as_deref());
    saved.chain(content).map(str::to_ascii_lowercase)
}

/// Finds each researched game in the library by checksum, and puts the games
/// with something the person confirmed first, then those with any finding,
/// the newest first in each.
fn join(mut games: Vec<Researched>, library: &Library) -> Vec<Researched> {
    if !games.is_empty() {
        let mut wanted: HashMap<String, Option<i64>> =
            games.iter().map(|game| (game.sha1.clone(), None)).collect();
        for game in &library.games {
            for sha1 in sha1s(game) {
                if let Some(found) = wanted.get_mut(&sha1) {
                    found.get_or_insert(game.archive.id);
                }
            }
        }
        for game in &mut games {
            game.library = wanted.get(&game.sha1).copied().flatten();
        }
    }
    games.sort_by(|a, b| {
        (b.confirmed() > 0)
            .cmp(&(a.confirmed() > 0))
            .then_with(|| a.findings.is_empty().cmp(&b.findings.is_empty()))
            .then_with(|| b.when.cmp(&a.when))
    });
    games
}

/// Reads every system's runs. Blocking file reads: for a worker only.
fn look(collection: &std::path::Path, library: &Library) -> Look {
    let mut runs = Vec::new();
    let mut unavailable = Vec::new();
    for (system, label, _) in SYSTEMS {
        match scan(collection, system) {
            ResultsScan::Runs(found) => runs.extend(found),
            ResultsScan::Unavailable(why) => unavailable.push((label.to_owned(), why)),
        }
    }
    let all = runs.len();
    runs.retain(finished);
    Look {
        unfinished: all - runs.len(),
        games: join(per_game(runs), library),
        unavailable,
    }
}

/// What a row says about its findings, counting the two kinds apart.
fn row_words(game: &Researched) -> String {
    let runs = match game.runs {
        1 => "1 research run".to_owned(),
        n => format!("{n} research runs"),
    };
    let all = game.findings.len();
    let confirmed = game.confirmed();
    let found = match (all, confirmed) {
        (0, _) => "nothing found".to_owned(),
        (1, 0) => "1 finding, experimental".to_owned(),
        (1, _) => "1 finding, confirmed by you".to_owned(),
        (n, 0) => format!("{n} findings, all experimental"),
        (n, c) if n == c => format!("{n} findings, all confirmed by you"),
        (n, c) => format!("{n} findings: {c} confirmed by you, {} experimental", n - c),
    };
    format!("{runs}, last {}: {found}", when_text(&game.when))
}

fn unfinished_words(runs: usize) -> String {
    if runs == 1 {
        "1 research run stopped before it wrote a report, so it says nothing about its game. It \
         is not listed here."
            .into()
    } else {
        format!(
            "{runs} research runs stopped before they wrote a report, so they say nothing about \
             their games. They are not listed here."
        )
    }
}

/// The Museum's memory of the last look.
#[derive(Debug, Default)]
pub(super) struct MuseumResearch {
    /// What the look is about. Weak: the library is not kept alive by it.
    about: Option<(PathBuf, Weak<Library>)>,
    running: Option<Receiver<Look>>,
    look: Option<Look>,
}

impl MuseumResearch {
    /// The Museum was entered: runs finished since are looked for once.
    pub(super) fn entered(&mut self) {
        self.about = None;
    }

    /// Starts a look when one is due, and takes in a finished one. The last
    /// answer stays on screen meanwhile.
    fn follow(&mut self, context: &egui::Context, collection: PathBuf, library: &Arc<Library>) {
        let now = Arc::downgrade(library);
        let same = (self.about.as_ref())
            .is_some_and(|(folder, about)| *folder == collection && about.ptr_eq(&now));
        if !same {
            self.about = Some((collection.clone(), now));
            let (sender, receiver) = channel();
            let (library, repaint) = (library.clone(), context.clone());
            super::backend::spawn_worker(move || {
                let _ = sender.send(look(&collection, &library));
                repaint.request_repaint();
            });
            self.running = Some(receiver);
        }
        let Some(running) = &self.running else {
            return;
        };
        match running.try_recv() {
            Ok(found) => {
                self.look = Some(found);
                self.running = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.running = None;
                self.look = Some(Look {
                    unavailable: vec![(
                        "All systems".into(),
                        "the look at the results stopped early".into(),
                    )],
                    ..Default::default()
                });
            }
        }
    }
}

fn small(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(kit::SMALL)).wrap());
}

impl App {
    /// The games the research tools looked at. With one game's exhibits open,
    /// only that game's results, and nothing when it has none.
    pub(super) fn museum_research_results(&mut self, ui: &mut egui::Ui) {
        let open_game = self.cheats_centre.known.museum_game();
        // Reading results needs the folder only: tools that are out of date or
        // not working must not make results that are there disappear.
        let (root, problem) = match &self.rosetta.bridge {
            Ok(bridge) => (bridge.collection_root(), None),
            Err(why) => (None, Some(bridge_problem_text(why))),
        };
        let folder = self.rosetta.folder.trim();
        let root = root.or_else(|| (!folder.is_empty()).then(|| PathBuf::from(folder)));
        let Some(collection) = root else {
            if let (None, Some(problem)) = (open_game, problem) {
                heading(ui);
                small(ui, problem);
                ui.add_space(kit::GAP);
            }
            return;
        };
        let library = self.library.clone();
        let memory = &mut self.rosetta.museum;
        memory.follow(ui.ctx(), collection, &library);
        let Some(look) = memory.look.clone() else {
            if open_game.is_none() {
                heading(ui);
                small(ui, "Looking at the earlier research results…");
                ui.add_space(kit::GAP);
            }
            return;
        };
        let games: Vec<&Researched> = look
            .games
            .iter()
            .filter(|game| open_game.is_none() || game.library == open_game)
            .collect();
        if let Some(problem) = problem
            && look.games.is_empty()
            && look.unfinished == 0
        {
            // No tools and no results: the folder has not been set up.
            if open_game.is_none() {
                heading(ui);
                small(ui, problem);
                ui.add_space(kit::GAP);
            }
            return;
        }
        if open_game.is_some() && games.is_empty() && look.unavailable.is_empty() {
            return;
        }
        heading(ui);
        small(
            ui,
            "What the research tools found, apart from the exhibits and from your saved cheats. A \
             finding stays experimental until you confirm it with the research tools.",
        );
        ui.add_space(6.0);
        if !look.unavailable.is_empty() {
            let systems: Vec<&str> = look.unavailable.iter().map(|one| one.0.as_str()).collect();
            small(
                ui,
                format!(
                    "Some results cannot be looked at right now ({}). This does not mean there \
                     are none.",
                    systems.join(", ")
                ),
            );
            egui::CollapsingHeader::new("Technical details")
                .id_salt("museum_research_unavailable")
                .show(ui, |ui| {
                    for (system, why) in &look.unavailable {
                        small(ui, format!("{system}: {why}"));
                    }
                });
        } else if games.is_empty() {
            small(
                ui,
                if look.unfinished > 0 {
                    "No research run has finished with a report yet."
                } else {
                    "No game has been researched yet."
                },
            );
        }
        if look.unfinished > 0 && open_game.is_none() {
            small(ui, unfinished_words(look.unfinished));
        }
        let mut open = None;
        for game in games.iter().take(MAX_ROWS) {
            kit::card_frame(ui, |ui| {
                let owned = game.library.and_then(|id| library.game(id));
                let title = owned.map_or_else(|| game.name.clone(), Game::shown_title);
                ui.add(
                    egui::Label::new(egui::RichText::new(&title).size(kit::BODY).strong()).wrap(),
                );
                let place = if owned.is_some() {
                    ""
                } else {
                    " · not found in your library by its checksum"
                };
                small(
                    ui,
                    format!(
                        "{}{place} · {}",
                        system_label(&game.system),
                        row_words(game)
                    ),
                );
                for (finding, confirmed) in game.findings.iter().take(MAX_TITLES) {
                    ui.horizontal_wrapped(|ui| {
                        if *confirmed {
                            kit::status_chip(ui, CONFIRMED_BY_YOU, kit::Chip::Good);
                        } else {
                            kit::status_chip(ui, EXPERIMENTAL, kit::Chip::Attention);
                        }
                        small(ui, finding.as_str());
                    });
                }
                if game.findings.len() > MAX_TITLES {
                    small(
                        ui,
                        format!(
                            "and {} more in the Research Centre",
                            game.findings.len() - MAX_TITLES
                        ),
                    );
                }
                let button = kit::secondary_button(ui, "Open in the Research Centre");
                button.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        format!("Open the research results of {title}"),
                    )
                });
                if button.clicked() {
                    open = Some((game.library, game.system.clone()));
                }
            });
            ui.add_space(6.0);
        }
        if games.len() > MAX_ROWS {
            small(
                ui,
                format!(
                    "and {} more games in the Research Centre",
                    games.len() - MAX_ROWS
                ),
            );
        }
        ui.add_space(kit::GAP);
        if let Some((game, system)) = open {
            match game {
                Some(game) => {
                    // The same game on every page: it is not picked again there.
                    self.select_game(game);
                    self.rosetta.preselect(game, Some(&system));
                }
                None => self.rosetta.research.system = system,
            }
            self.go(Route::Tool(ToolPage::ResearchCentre));
        }
    }
}

fn heading(ui: &mut egui::Ui) {
    neon::section_heading(
        ui,
        Some(&|p, r, _| paint_icon(p, NavIcon::Sparkle, r, neon::GOLD)),
        "Research results",
        false,
    );
}

#[cfg(test)]
#[path = "museum_research_tests.rs"]
mod tests;

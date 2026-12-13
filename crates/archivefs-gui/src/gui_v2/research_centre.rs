//! ROSETTA Research Centre: pick games from the library, choose how to investigate them,
//! then Start, Pause, Resume or Stop. The research runs in a separate worker process, so it
//! cannot freeze this window; the page only shows what the worker reports. Nothing starts until
//! Start is pressed, and only Mega Drive has the disassembler and emulator tools so far: other
//! systems are shown as not supported instead of pretending.
use std::collections::BTreeSet;

use archivefs_core::rosetta_bridge::JobRequest;
use eframe::egui;

use super::App;
use super::rosetta_hub::{Reply, Rosetta};
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Most games listed at once (the filter narrows the rest).
const MAX_LISTED: usize = 60;
const MODES: [(&str, &str, &str); 3] = [
    (
        "independent",
        "Investigate the game itself",
        "Read the game's code, follow references to hidden menus and test ideas in a disposable emulator session. No internet research.",
    ),
    (
        "documented",
        "Previously documented discoveries",
        "Try codes that others published for exactly this game file in a disposable emulator session.",
    ),
    (
        "combined",
        "Combined",
        "Investigate the code, using what is documented only as a hint to check.",
    ),
];

pub(super) struct Form {
    /// The system being researched (an id from `SYSTEMS`).
    pub system: String,
    pub mode: String,
    pub chosen_profiles: BTreeSet<String>,
    pub chosen_games: BTreeSet<i64>,
    pub filter: String,
    /// Same budget for every model in a comparison; empty = each profile's own.
    pub minutes: String,
    pub turns: String,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            system: "megadrive".into(),
            mode: "independent".into(),
            chosen_profiles: BTreeSet::new(),
            chosen_games: BTreeSet::new(),
            filter: String::new(),
            minutes: String::new(),
            turns: String::new(),
        }
    }
}

/// The systems this window knows how to pick games for: (id as the research tools know it, label, library platform name).
const SYSTEMS: [(&str, &str, &str); 2] = [
    ("megadrive", "Mega Drive", "MegaDrive"),
    ("snes", "Super Nintendo", "SNES"),
];

/// Which research system can take this library game as a plain game file, if any. Archives are never offered: research needs a
/// plain file it can copy. A game is matched by what it is, never by its name alone.
pub(super) fn research_system_of(game: &super::library::Game) -> Option<&'static str> {
    let kind = game.archive.archive_kind.as_str();
    if kind == "megadrive_rom" {
        return Some("megadrive");
    }
    let ext = game
        .archive
        .absolute_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if kind == "direct_game_image"
        && game.platform == SYSTEMS[1].2
        && matches!(ext.as_deref(), Some("sfc" | "smc"))
    {
        return Some("snes");
    }
    None
}

fn system_label(id: &str) -> &'static str {
    SYSTEMS
        .iter()
        .find(|s| s.0 == id)
        .map_or("this system", |s| s.1)
}

impl Rosetta {
    /// Opens the Research Centre with this game already ticked (from Game Details), on that game's system.
    pub(super) fn preselect(&mut self, game: i64, system: Option<&str>) {
        self.research.chosen_games = BTreeSet::from([game]);
        if let Some(system) = system {
            self.research.system = system.to_string();
        }
    }

    /// The research tools report this system as supported (before the list has loaded, only Mega Drive is assumed).
    pub(super) fn system_ready(&self, system: &str) -> bool {
        if self.systems.is_empty() {
            return system == "megadrive";
        }
        self.systems.iter().any(|(id, ok, _)| id == system && *ok)
    }
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<String>, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(size)).wrap());
}

impl App {
    pub(super) fn research_centre(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.rosetta.drain(&ctx);
        let mut open_setup = false;
        if let Err(message) = self.rosetta.bridge.clone() {
            kit::card_frame(ui, |ui| {
                wrapped(
                    ui,
                    format!("The research tools cannot be used. {message}"),
                    kit::BODY,
                );
                wrapped(
                    ui,
                    "Set the ROSETTA folder under Settings, AI Providers.",
                    kit::BODY,
                );
                super::ai_providers::helper_update_row(ui, &mut self.rosetta);
                if kit::primary_button(ui, "Open AI Providers").clicked() {
                    open_setup = true;
                }
            });
            if open_setup {
                self.open_ai_providers();
            }
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.research_model_state(ui) {
                    open_setup = true;
                }
                self.research_options(ui, &ctx);
                self.research_games(ui);
                self.research_controls(ui, &ctx);
                self.research_activity(ui);
                self.research_compare(ui, &ctx);
            });
        if open_setup {
            self.open_ai_providers();
        }
    }

    /// Takes the person to Settings > AI Providers, expanded, keeping everything chosen here for the way back.
    pub(super) fn open_ai_providers(&mut self) {
        self.rosetta.setup_from_research = true;
        self.go(super::routes::Route::Section(
            super::routes::Section::Settings,
        ));
    }

    /// Whether an AI model is ready for research, shown at the top of the page: a clear "ready" line, or a card with a button
    /// that opens provider setup. Returns true when that button was pressed.
    fn research_model_state(&mut self, ui: &mut egui::Ui) -> bool {
        let r = &self.rosetta;
        let ready: Vec<String> = r
            .profiles
            .iter()
            .filter(|p| p.tools_ok == Some(true) && !p.model.is_empty())
            .map(|p| format!("{} ({})", p.name, p.model))
            .collect();
        let mut open = false;
        if !ready.is_empty() {
            ui.horizontal_wrapped(|ui| {
                kit::status_chip(ui, "AI model ready", Chip::Good);
                wrapped(ui, ready.join(", "), kit::BODY);
                if kit::secondary_button(ui, "Change models").clicked() {
                    open = true;
                }
            });
            ui.add_space(kit::GAP);
            return open;
        }
        if !r.profiles_loaded {
            return false;
        }
        kit::card_frame(ui, |ui| {
            kit::status_chip(ui, "No AI model set up", Chip::Attention);
            wrapped(
                ui,
                if r.profiles.is_empty() {
                    "Researching a game needs an AI model that you run yourself, such as a llama.cpp or LM Studio server. Add its address, choose a model and test it. Your games and choices here are kept while you do."
                } else {
                    "A model is saved but has not passed its test yet. Open AI Providers, choose it and press Test, then Check capabilities."
                },
                kit::BODY,
            );
            if kit::primary_button(ui, "Set up an AI model").clicked() {
                open = true;
            }
            wrapped(
                ui,
                "The mode \"Previously documented discoveries\" below needs no AI model.",
                kit::SMALL,
            );
        });
        ui.add_space(kit::GAP);
        open
    }

    fn research_options(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let r = &mut self.rosetta;
        kit::section_title(ui, "1 · How to investigate");
        for (id, label, text) in MODES {
            kit::card_frame(ui, |ui| {
                ui.radio_value(
                    &mut r.research.mode,
                    id.to_string(),
                    egui::RichText::new(label).size(kit::H3).strong(),
                );
                wrapped(ui, text, kit::BODY);
            });
            ui.add_space(6.0);
        }
        kit::section_title(ui, "Systems");
        // Supported systems are chips; the rest is one wrapped sentence. A chip per unsupported system wrapped its
        // label inside whatever width was left on the row, so near the edge each word got its own line and the page
        // grew far past its content (seen in the real GUI).
        ui.horizontal_wrapped(|ui| {
            for (id, label, _) in SYSTEMS {
                if !r.system_ready(id) {
                    continue;
                }
                if ui
                    .selectable_label(
                        r.research.system == id,
                        egui::RichText::new(label).size(kit::BODY),
                    )
                    .clicked()
                    && r.research.system != id
                {
                    r.research.system = id.to_string();
                    r.research.chosen_games.clear();
                }
            }
        });
        let others: Vec<&str> = r
            .systems
            .iter()
            .filter(|(id, supported, _)| !*supported || !SYSTEMS.iter().any(|s| s.0 == id))
            .map(|(id, _, _)| id.as_str())
            .collect();
        if !others.is_empty() {
            wrapped(
                ui,
                format!("Not supported yet: {}.", others.join(", ")),
                kit::SMALL,
            );
        }
        wrapped(
            ui,
            "Choose the system above. Only systems with a disassembler and emulator tools can be researched; the others are not wired in yet.",
            kit::SMALL,
        );

        if r.research.mode != "documented" {
            ui.add_space(kit::GAP);
            kit::section_title(ui, "2 · Which model (choose two or more to compare)");
            if r.profiles.is_empty() {
                wrapped(
                    ui,
                    "No AI provider is set up. Add one under Settings, AI Providers.",
                    kit::BODY,
                );
            }
            for p in r.profiles.clone() {
                let ready = p.tools_ok == Some(true) && !p.model.is_empty();
                ui.horizontal_wrapped(|ui| {
                    let mut on = r.research.chosen_profiles.contains(&p.name);
                    if ui
                        .add_enabled(
                            ready,
                            egui::Checkbox::new(
                                &mut on,
                                egui::RichText::new(format!("{}  ({})", p.name, p.model))
                                    .size(kit::BODY),
                            ),
                        )
                        .changed()
                    {
                        if on {
                            r.research.chosen_profiles.insert(p.name.clone());
                        } else {
                            r.research.chosen_profiles.remove(&p.name);
                        }
                    }
                    if !ready {
                        kit::status_chip(
                            ui,
                            "Run Check capabilities in Settings first",
                            Chip::Attention,
                        );
                    }
                });
            }
            if r.research.chosen_profiles.len() > 1 {
                wrapped(
                    ui,
                    "Comparison: every model gets the same games, one after another. Set one budget so they are measured the same way.",
                    kit::SMALL,
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Minutes per game").size(kit::BODY));
                    ui.add(
                        egui::TextEdit::singleline(&mut r.research.minutes)
                            .desired_width(70.0)
                            .hint_text("12"),
                    );
                    ui.label(egui::RichText::new("Most steps").size(kit::BODY));
                    ui.add(
                        egui::TextEdit::singleline(&mut r.research.turns)
                            .desired_width(70.0)
                            .hint_text("50"),
                    );
                });
            }
        }
        let _ = ctx;
    }

    fn research_games(&mut self, ui: &mut egui::Ui) {
        ui.add_space(kit::GAP);
        kit::section_title(ui, "3 · Which games (from your library)");
        let system = self.rosetta.research.system.clone();
        let label = system_label(&system);
        ui.add(
            egui::TextEdit::singleline(&mut self.rosetta.research.filter)
                .hint_text(format!("Search your {label} games by name..."))
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        let wanted = self.rosetta.research.filter.trim().to_lowercase();
        let library = self.library.clone();
        let platform = SYSTEMS.iter().find(|s| s.0 == system).map_or("", |s| s.2);
        let mega: Vec<_> = library
            .games
            .iter()
            .filter(|g| research_system_of(g) == Some(system.as_str()))
            .collect();
        let others = library
            .games
            .iter()
            .filter(|g| research_system_of(g).is_none() && g.platform == platform)
            .count();
        let shown: Vec<_> = mega
            .iter()
            .filter(|g| wanted.is_empty() || g.title.to_lowercase().contains(&wanted))
            .take(MAX_LISTED)
            .collect();
        wrapped(
            ui,
            format!(
                "{} {label} game file(s) in your library; {} ticked.",
                mega.len(),
                self.rosetta.research.chosen_games.len()
            ),
            kit::SMALL,
        );
        if others > 0 {
            wrapped(
                ui,
                format!(
                    "{others} {label} game(s) inside archives are not listed: research needs a plain game file for now."
                ),
                kit::SMALL,
            );
        }
        if mega.is_empty() {
            wrapped(
                ui,
                format!("No plain {label} game files in your library yet."),
                kit::BODY,
            );
        }
        for g in shown {
            let mut on = self.rosetta.research.chosen_games.contains(&g.archive.id);
            if ui
                .checkbox(
                    &mut on,
                    egui::RichText::new(&g.title)
                        .size(kit::BODY)
                        .color(blue::PRIMARY_TEXT),
                )
                .changed()
            {
                if on {
                    self.rosetta.research.chosen_games.insert(g.archive.id);
                } else {
                    self.rosetta.research.chosen_games.remove(&g.archive.id);
                }
            }
        }
    }

    fn research_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(kit::GAP);
        kit::section_title(ui, "4 · Run");
        let running = self.rosetta.running();
        let paused = self.rosetta.status.state == "paused";
        let labels: &[&str] = if !running {
            &[]
        } else if paused {
            &["Resume", "Stop"]
        } else {
            &["Pause", "Stop"]
        };
        if !running {
            if kit::primary_button(ui, "Start research").clicked() {
                self.start_research(ctx);
            }
        } else if let Some(i) = kit::action_bar(ui, labels[0], &labels[1..]) {
            match (i, paused) {
                (0, true) => self.rosetta.resume(ctx),
                (0, false) => self.rosetta.pause(ctx),
                _ => self.rosetta.stop(ctx),
            }
        }
        wrapped(
            ui,
            "Research uses disposable copies of your game files; your originals, saves and settings are never touched. Anything found is saved turned off, for you to try.",
            kit::SMALL,
        );
    }

    pub(super) fn start_research(&mut self, ctx: &egui::Context) {
        let library = self.library.clone();
        let r = &mut self.rosetta;
        let games: Vec<String> = library
            .games
            .iter()
            .filter(|g| {
                r.research.chosen_games.contains(&g.archive.id)
                    && research_system_of(g) == Some(r.research.system.as_str())
            })
            .map(|g| g.archive.absolute_path.display().to_string())
            .collect();
        let documented = r.research.mode == "documented";
        if games.is_empty() {
            return r.note("Tick at least one game first.");
        }
        if !documented && r.research.chosen_profiles.is_empty() {
            return r.note("Choose at least one AI model first.");
        }
        let parse = |s: &str| s.trim().parse::<u32>().ok().filter(|n| *n > 0);
        let request = JobRequest {
            system: r.research.system.clone(),
            mode: r.research.mode.clone(),
            profiles: if documented {
                Vec::new()
            } else {
                r.research.chosen_profiles.iter().cloned().collect()
            },
            games,
            minutes: parse(&r.research.minutes),
            max_turns: parse(&r.research.turns),
        };
        r.start(ctx, request);
    }

    fn research_activity(&mut self, ui: &mut egui::Ui) {
        let r = &self.rosetta;
        ui.add_space(kit::GAP);
        kit::section_title(ui, "5 · Live activity");
        ui.horizontal_wrapped(|ui| {
            let (text, tone) = match r.status.state.as_str() {
                "running" => ("Running", Chip::Good),
                "paused" => ("Paused", Chip::Attention),
                "finished" => ("Finished", Chip::Neutral),
                _ => ("Not running", Chip::Neutral),
            };
            kit::status_chip(ui, text, tone);
            if let Some(p) = &r.status.progress {
                let g = |k: &str| {
                    p.get(k)
                        .map(|v| v.to_string().trim_matches('"').to_string())
                        .unwrap_or_default()
                };
                wrapped(
                    ui,
                    format!(
                        "Step {} of {}: {} with {}",
                        g("i"),
                        g("total"),
                        g("game"),
                        g("profile")
                    ),
                    kit::BODY,
                );
            }
        });
        for e in &r.status.errors {
            wrapped(
                ui,
                format!(
                    "Problem: {}",
                    e.get("text").and_then(|t| t.as_str()).unwrap_or("")
                ),
                kit::SMALL,
            );
        }
        for res in &r.status.results {
            let n = |k: &str| res.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            wrapped(
                ui,
                format!(
                    "Done: {}  with {}: {} finding(s), {} with a reproduced screen change, {} s, {} tokens",
                    res.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                    res.get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("documented codes"),
                    n("findings"),
                    n("reproduced"),
                    n("seconds"),
                    n("tokens_in") + n("tokens_out")
                ),
                kit::BODY,
            );
        }
        kit::card_frame(ui, |ui| {
            egui::ScrollArea::vertical().min_scrolled_height(240.0).max_height(320.0).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                if r.activity.is_empty() {
                    wrapped(ui, "Disassembly, references, emulator experiments and the model's reasoning appear here while research runs.", kit::SMALL);
                }
                for line in &r.activity {
                    ui.add(egui::Label::new(egui::RichText::new(line).monospace().size(kit::SMALL)).wrap());
                }
            });
        });
    }

    fn research_compare(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if !self.rosetta.compare_loaded && self.rosetta.busy == 0 {
            self.rosetta.compare_loaded = true;
            self.rosetta.spawn(ctx, |b| b.compare().map(Reply::Compare));
        }
        ui.add_space(kit::GAP);
        kit::section_title(ui, "6 · Comparing models");
        wrapped(
            ui,
            "Every finished run. A finding counts as verified here only when the emulator reproduced a change; you still look at the picture before trusting it.",
            kit::SMALL,
        );
        let mut per: std::collections::BTreeMap<String, [u64; 5]> = Default::default();
        for run in &self.rosetta.compare {
            let n = |k: &str| run.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            let m = per
                .entry(
                    run.get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string(),
                )
                .or_default();
            m[0] += 1;
            m[1] += n("reproduced");
            m[2] += n("findings");
            m[3] += n("seconds");
            m[4] += n("tokens_in") + n("tokens_out");
        }
        if per.is_empty() {
            wrapped(ui, "No runs yet.", kit::BODY);
        }
        for (model, [runs, verified, findings, secs, tokens]) in per {
            kit::card_frame(ui, |ui| {
                ui.label(egui::RichText::new(model).size(kit::H3).strong());
                wrapped(
                    ui,
                    format!(
                        "{runs} run(s)   {verified} reproduced   {findings} finding(s)   {} min   {tokens} tokens",
                        secs / 60
                    ),
                    kit::BODY,
                );
            });
            ui.add_space(6.0);
        }
    }
}

impl App {
    /// ROSETTA Museum: CALIBURN's Known discoveries list (documented, verified and unresolved), whole.
    /// No second database: this only shows the list the Cheats Centre already loads.
    pub(super) fn rosetta_museum(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                kit::hero_banner(
                    ui,
                    "ROSETTA Museum",
                    "Hidden menus, debug features and unused content.",
                    None,
                );
                self.museum_library(ui);
                self.cheats_centre.known.show_in_museum(ui, &library.games);
            });
    }
}

impl App {
    /// Game Details: one button that opens the Research Centre with this game ticked. A game whose
    /// system the research tools do not support yet is told so, instead of being offered a dead end.
    pub(super) fn detail_investigate_link(
        &mut self,
        ui: &mut egui::Ui,
        game: &super::library::Game,
    ) {
        let system = research_system_of(game);
        let supported = system.is_some_and(|s| self.rosetta.system_ready(s));
        if kit::secondary_button(ui, "Investigate with ROSETTA").clicked() {
            self.rosetta.preselect(game.archive.id, system);
            self.go(super::routes::Route::Tool(
                super::routes::ToolPage::ResearchCentre,
            ));
        }
        if !supported {
            wrapped(
                ui,
                "ROSETTA research supports plain Mega Drive and Super Nintendo game files for now; this game is not supported yet.",
                kit::SMALL,
            );
        }
    }
}

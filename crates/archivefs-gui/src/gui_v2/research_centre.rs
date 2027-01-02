//! ROSETTA Research Centre: pick games from the library, choose how to investigate them,
//! then Start, Pause, Resume or Stop. The research runs in a separate worker process, so it
//! cannot freeze this window; the page only shows what the worker reports. Nothing starts until
//! Start is pressed, and only Mega Drive has the disassembler and emulator tools so far: other
//! systems are shown as not supported instead of pretending.
use std::collections::BTreeSet;

use archivefs_core::cheat_finder::assistant_goals::Goal;
use archivefs_core::research_job::{JobObjective, MAX_QUESTION, Standing};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::rosetta_bridge::JobRequest;
use eframe::egui;

use super::App;
use super::rosetta_hub::{Reply, Rosetta};
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Most games listed at once (the filter narrows the rest).
const MAX_LISTED: usize = 60;
/// Most archived games prepared for one run. Each is opened only when the run starts, one after the other, so a large
/// library is never opened up front.
const MAX_ARCHIVED_PER_RUN: usize = 12;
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
    /// The model that was ticked for the person because it was the only ready one.
    pub offered_model: Option<String>,
    pub chosen_games: BTreeSet<i64>,
    /// Title of the selected game when its system has no research tools.
    pub not_available_for: Option<String>,
    /// What to look for: `hidden_content` (the usual search), `goal` (one of the guided cheat goals) or `question`.
    pub objective: String,
    pub goal_id: String,
    pub question: String,
    pub filter: String,
    /// Same budget for every model in a comparison; empty = each profile's own.
    pub minutes: String,
    pub turns: String,
    /// Plain game files the person picked by hand (for games that cannot be opened from their archive).
    pub manual: Vec<PathBuf>,
    /// Set by "Try again" for the next start only: repeat an investigation that already ended.
    again: bool,
    /// The investigation started from its card (its key, and the job that was current before), so the answer is shown there.
    started_record: Option<(String, Option<String>)>,
    /// Plain files waiting for the archived games to be prepared.
    pending_plain: Vec<String>,
    /// Archived games are being prepared on a worker thread: its answer, and the flag that cancels it.
    staging: Option<(Receiver<Staged>, Arc<AtomicBool>)>,
    /// The prepared copies/mounts of archived games; kept while the research runs, then released.
    prepared: Vec<archivefs_core::zip_cartridge_stage::StagedCartridge>,
}

/// What the worker thread preparing archived games answers.
struct Staged {
    cancelled: bool,
    ready: Vec<archivefs_core::zip_cartridge_stage::StagedCartridge>,
    /// (title, plain reason) for every game that could not be prepared.
    skipped: Vec<(String, String)>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            system: "megadrive".into(),
            mode: "independent".into(),
            chosen_profiles: BTreeSet::new(),
            offered_model: None,
            chosen_games: BTreeSet::new(),
            not_available_for: None,
            objective: "hidden_content".into(),
            goal_id: Goal::Lives.id().into(),
            question: String::new(),
            filter: String::new(),
            minutes: String::new(),
            turns: String::new(),
            manual: Vec::new(),
            again: false,
            started_record: None,
            pending_plain: Vec::new(),
            staging: None,
            prepared: Vec::new(),
        }
    }
}

/// The systems this window knows how to pick games for: (id as the research tools know it, label, library platform name).
pub(super) const SYSTEMS: [(&str, &str, &str); 2] = [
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

/// Which research system can take this library game from inside a ZIP or 7z, if any. Judged by what the archive is and the
/// game's platform only (nothing is opened here, so a library of thousands costs nothing); the one game file inside is
/// found when the research starts. RAR and the other archive kinds are not offered because no staging exists for them.
pub(super) fn archived_research_system_of(game: &super::library::Game) -> Option<&'static str> {
    use archivefs_core::ArchiveKind;
    let kind = ArchiveKind::from_storage(&game.archive.archive_kind)?;
    if !matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZip) {
        return None;
    }
    let system = SYSTEMS.iter().find(|s| s.2 == game.platform)?;
    let path = game.archive.absolute_path.as_path();
    (archivefs_core::zip_cartridge_stage::is_zipped_cartridge_request(path, &game.platform)
        || archivefs_core::archive_mount_stage::is_archive_mount_request(path, &game.platform))
    .then_some(system.0)
}

/// Prepares the one game file inside `archive` as an ordinary file, exactly as Play does (a ZIP's single ROM is copied to
/// a private temporary folder, a 7z is mounted read-only). The archive is never written. Reads only that archive.
pub(super) fn stage_archived(
    archive: &Path,
    platform: &str,
) -> Result<archivefs_core::zip_cartridge_stage::StagedCartridge, String> {
    use archivefs_core::zip_cartridge_stage::StageZipError;
    let result =
        if archivefs_core::zip_cartridge_stage::is_zipped_cartridge_request(archive, platform) {
            archivefs_core::zip_cartridge_stage::stage_zip_cartridge_for_launch(archive, platform)
        } else {
            archivefs_core::archive_mount_stage::stage_archive_mount_for_launch(
                archive,
                platform,
                |_| true,
            )
        };
    result.map_err(|e| match e {
        StageZipError::NotApplicable => "this kind of archive cannot be opened for research".into(),
        StageZipError::Refused(why) => why,
        StageZipError::NotAccepted => "the archive is not the file that was chosen".into(),
    })
}

pub(super) fn system_label(id: &str) -> &'static str {
    SYSTEMS
        .iter()
        .find(|s| s.0 == id)
        .map_or("this system", |s| s.1)
}

impl Rosetta {
    /// The system that research would use for this game, as a plain file or inside a ZIP or 7z, and whether it can be offered.
    /// Before the tools have been asked nothing is known about a system they may well take, so it is not called unsupported.
    pub(super) fn takes(&self, game: &super::library::Game) -> (Option<&'static str>, bool) {
        let system = research_system_of(game).or_else(|| archived_research_system_of(game));
        let supported = system.is_some_and(|s| self.systems.is_empty() || self.system_ready(s));
        (system, supported)
    }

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

/// What a person reads when the research tools are missing: what is needed
/// and where to set it, with the folder path left to the technical details.
pub(super) fn bridge_problem_text(message: &str) -> &'static str {
    if message.contains("no ROSETTA research tools found") {
        "The research tools need the ROSETTA folder, and none is set up yet. Choose it under Settings, AI Providers."
    } else {
        "The research tools cannot be used right now. Check the ROSETTA folder under Settings, AI Providers."
    }
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<String>, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(size)).wrap());
}

impl App {
    pub(super) fn research_centre(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.rosetta.drain(&ctx);
        self.finish_staging(&ctx);
        let mut open_setup = false;
        if let Err(message) = self.rosetta.bridge.clone() {
            kit::card_frame(ui, |ui| {
                wrapped(ui, bridge_problem_text(&message), kit::BODY);
                crate::ui::components::technical_details(ui, "research_bridge_detail", |ui| {
                    ui.label(&message);
                });
                super::ai_providers::helper_update_row(ui, &mut self.rosetta);
                if kit::primary_button(ui, "Open AI Providers").clicked() {
                    open_setup = true;
                }
            });
            // The automated tools being unavailable never hides what else can be done.
            ui.add_space(kit::GAP);
            egui::ScrollArea::vertical()
                .min_scrolled_height(200.0)
                .auto_shrink([false, false])
                .show(ui, |ui| self.research_coverage_panel(ui));
            if open_setup {
                self.open_ai_providers();
            }
            return;
        }
        egui::ScrollArea::vertical()
            .min_scrolled_height(200.0)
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
                self.research_investigations(ui, &ctx);
                self.research_earlier_results(ui, &ctx);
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
        // Exactly one model is ready and none is chosen yet: choose it, so Start works at once.
        // A person who unticks it is respected: this only runs while nothing is ticked and
        // the sole ready model has not been offered before.
        {
            let r = &mut self.rosetta;
            let sole: Vec<String> = r
                .profiles
                .iter()
                .filter(|p| p.tools_ok == Some(true) && !p.model.is_empty())
                .map(|p| p.name.clone())
                .collect();
            if let [only] = sole.as_slice()
                && r.research.chosen_profiles.is_empty()
                && r.research.offered_model.as_deref() != Some(only.as_str())
            {
                r.research.chosen_profiles.insert(only.clone());
                r.research.offered_model = Some(only.clone());
            }
        }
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
        if r.research.mode != "documented" {
            kit::card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("What to look for")
                        .size(kit::H3)
                        .strong(),
                );
                ui.radio_value(
                    &mut r.research.objective,
                    "hidden_content".to_string(),
                    "Hidden menus, debug modes and level selects (the usual search)",
                );
                ui.radio_value(
                    &mut r.research.objective,
                    "goal".to_string(),
                    "A cheat: choose which one",
                );
                if r.research.objective == "goal" {
                    let chosen = Goal::from_id(&r.research.goal_id).unwrap_or(Goal::Lives);
                    egui::ComboBox::from_id_salt("research_goal")
                        .selected_text(chosen.title())
                        .show_ui(ui, |ui| {
                            for goal in Goal::ALL {
                                ui.selectable_value(
                                    &mut r.research.goal_id,
                                    goal.id().to_string(),
                                    goal.title(),
                                );
                            }
                        });
                    wrapped(
                        ui,
                        "Anything found is saved turned off and marked Experimental (not verified) until you confirm it.",
                        kit::SMALL,
                    );
                }
                ui.radio_value(
                    &mut r.research.objective,
                    "question".to_string(),
                    "My own question about the game",
                );
                if r.research.objective == "question" {
                    ui.add(
                        egui::TextEdit::multiline(&mut r.research.question)
                            .hint_text("For example: is there a level select?")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    if r.research.question.chars().count() > MAX_QUESTION {
                        r.research.question =
                            r.research.question.chars().take(MAX_QUESTION).collect();
                    }
                }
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
        self.research_coverage_panel(ui);
        let r = &mut self.rosetta;
        wrapped(
            ui,
            "Choose a system above for automated investigation. Every other system is listed below with the best help available.",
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
        // The game picked anywhere in EmuWiz is ticked here too; this page keeps no picked game of its own.
        let mut seen = self.rosetta.seen_game;
        let changed = self.selected_game_changed(&mut seen);
        self.rosetta.seen_game = seen;
        let mut unsupported = None;
        if changed
            && let Some(id) = self.selected_game()
            && let Some(g) = self.library.game(id).cloned()
        {
            match research_system_of(&g).or_else(|| archived_research_system_of(&g)) {
                Some(sys) => self.rosetta.preselect(id, Some(sys)),
                None => unsupported = Some(g.title.clone()),
            }
        }
        if let Some(title) = unsupported {
            self.rosetta.research.not_available_for = Some(title);
        } else if changed {
            self.rosetta.research.not_available_for = None;
        }
        if let Some(title) = self.rosetta.research.not_available_for.clone() {
            wrapped(
                ui,
                format!(
                    "Research is not available for \"{title}\" (its system is not supported yet). Your other choices are unchanged."
                ),
                kit::SMALL,
            );
        }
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
        let archived: Vec<_> = library
            .games
            .iter()
            .filter(|g| archived_research_system_of(g) == Some(system.as_str()))
            .collect();
        let others = library
            .games
            .iter()
            .filter(|g| {
                research_system_of(g).is_none()
                    && archived_research_system_of(g).is_none()
                    && g.platform == platform
            })
            .count();
        let shown: Vec<_> = mega
            .iter()
            .chain(archived.iter())
            .filter(|g| wanted.is_empty() || g.title.to_lowercase().contains(&wanted))
            .take(MAX_LISTED)
            .collect();
        wrapped(
            ui,
            format!(
                "{} {label} game file(s) and {} game(s) inside ZIP or 7z archives in your library; {} ticked.",
                mega.len(),
                archived.len(),
                self.rosetta.research.chosen_games.len()
            ),
            kit::SMALL,
        );
        if !archived.is_empty() {
            wrapped(
                ui,
                format!(
                    "A game inside an archive is opened only when you press Start, one at a time, as an ordinary file. The archive is never changed. Up to {MAX_ARCHIVED_PER_RUN} per run."
                ),
                kit::SMALL,
            );
        }
        if others > 0 {
            wrapped(
                ui,
                format!(
                    "{others} {label} game(s) are not listed: they are in a kind of archive (RAR or similar) that cannot be opened for research yet. You can pick the game file yourself below."
                ),
                kit::SMALL,
            );
        }
        if mega.is_empty() && archived.is_empty() {
            wrapped(
                ui,
                format!("No {label} game files in your library yet."),
                kit::BODY,
            );
        }
        let pick_clicked = ui.button("Pick a game file myself...").clicked();
        if let Some(file) = crate::ui::picker::Dialog::new().pick_file_if(ui.ctx(), pick_clicked)
            && !self.rosetta.research.manual.contains(&file)
        {
            self.rosetta.research.manual.push(file);
        }
        let mut remove = None;
        for (i, file) in self.rosetta.research.manual.iter().enumerate() {
            ui.horizontal(|ui| {
                wrapped(ui, format!("Picked: {}", file.display()), kit::SMALL);
                if ui.small_button("Remove").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.rosetta.research.manual.remove(i);
        }
        let mut picked = None;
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
                    picked = Some(g.archive.id);
                    self.rosetta.research.chosen_games.insert(g.archive.id);
                } else {
                    self.rosetta.research.chosen_games.remove(&g.archive.id);
                }
            }
        }
        if let Some(id) = picked {
            // Ticking a game makes it the game every page works on.
            self.select_game(id);
            let mut seen = self.rosetta.seen_game;
            self.selected_game_changed(&mut seen);
            self.rosetta.seen_game = seen;
            self.rosetta.research.not_available_for = None;
        }
    }

    pub(super) fn research_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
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
        if let Some((_, cancel)) = &self.rosetta.research.staging {
            wrapped(ui, "Preparing the archived games...", kit::BODY);
            if ui.button("Cancel").clicked() {
                cancel.store(true, Ordering::Relaxed);
            }
        } else if !running {
            if let Some(need) = self.unmet_before_start() {
                wrapped(ui, need, kit::SMALL);
            }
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
        // What the last clicks said: refusals, helper errors and "Research started" were kept
        // but never drawn here (they only show under Settings > AI Providers).
        for note in self.rosetta.notes.iter().rev().take(3).rev() {
            wrapped(ui, note.as_str(), kit::SMALL);
        }
        wrapped(
            ui,
            "Research uses disposable copies of your game files; your originals, saves and settings are never touched. Anything found is saved turned off, for you to try.",
            kit::SMALL,
        );
    }

    /// What Start is still missing, in plain words, or `None` when it can go.
    fn unmet_before_start(&self) -> Option<String> {
        let r = &self.rosetta;
        let system = r.research.system.as_str();
        let ticked = self
            .library
            .games
            .iter()
            .filter(|g| r.research.chosen_games.contains(&g.archive.id))
            .filter(|g| {
                research_system_of(g) == Some(system)
                    || archived_research_system_of(g) == Some(system)
            })
            .count()
            + r.research.manual.len();
        if ticked == 0 {
            return Some("Before you start: tick at least one game of this system above.".into());
        }
        if r.research.mode != "documented" && r.research.chosen_profiles.is_empty() {
            return Some(
                "Before you start: choose an AI model above, or switch to \"Previously documented discoveries\", which needs none."
                    .into(),
            );
        }
        if r.research.mode != "documented"
            && let Err(why) = objective_of(&r.research)
        {
            return Some(format!("Before you start: {why}"));
        }
        None
    }

    pub(super) fn start_research(&mut self, ctx: &egui::Context) {
        let library = self.library.clone();
        let r = &mut self.rosetta;
        if r.research.staging.is_some() {
            return r.note("Still preparing archived games; wait or press Cancel.");
        }
        let system = r.research.system.clone();
        let chosen = |g: &&super::library::Game| r.research.chosen_games.contains(&g.archive.id);
        let mut games: Vec<String> = library
            .games
            .iter()
            .filter(chosen)
            .filter(|g| research_system_of(g) == Some(system.as_str()))
            .map(|g| g.archive.absolute_path.display().to_string())
            .collect();
        games.extend(r.research.manual.iter().map(|p| p.display().to_string()));
        let archived: Vec<(String, PathBuf, String)> = library
            .games
            .iter()
            .filter(chosen)
            .filter(|g| archived_research_system_of(g) == Some(system.as_str()))
            .take(MAX_ARCHIVED_PER_RUN)
            .map(|g| {
                (
                    g.title.clone(),
                    g.archive.absolute_path.clone(),
                    g.platform.clone(),
                )
            })
            .collect();
        let too_many = library
            .games
            .iter()
            .filter(chosen)
            .filter(|g| archived_research_system_of(g) == Some(system.as_str()))
            .count()
            .saturating_sub(MAX_ARCHIVED_PER_RUN);
        if too_many > 0 {
            r.note(format!(
                "Only the first {MAX_ARCHIVED_PER_RUN} archived games are used in one run; {too_many} left out."
            ));
        }
        if games.is_empty() && archived.is_empty() {
            return r.note("Tick at least one game first.");
        }
        if r.research.mode != "documented" && r.research.chosen_profiles.is_empty() {
            return r.note("Choose at least one AI model first.");
        }
        if r.research.mode != "documented"
            && let Err(why) = objective_of(&r.research)
        {
            return r.note(why);
        }
        if archived.is_empty() {
            return self.send_research(ctx, games);
        }
        // Archived games are prepared one at a time on a worker thread (never the window's), and can be cancelled.
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (flag, repaint) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut out = Staged {
                cancelled: false,
                ready: Vec::new(),
                skipped: Vec::new(),
            };
            for (title, path, platform) in archived {
                if flag.load(Ordering::Relaxed) {
                    out.cancelled = true;
                    break;
                }
                match stage_archived(&path, &platform) {
                    Ok(staged) => out.ready.push(staged),
                    Err(why) => out.skipped.push((title, why)),
                }
            }
            let _ = tx.send(out);
            repaint.request_repaint();
        });
        r.research.staging = Some((rx, cancel));
        r.research.pending_plain = games;
        r.note("Preparing the archived games...");
    }

    /// Sends the research job for these game files.
    fn send_research(&mut self, ctx: &egui::Context, games: Vec<String>) {
        let r = &mut self.rosetta;
        let documented = r.research.mode == "documented";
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
            objective: if documented {
                None
            } else {
                objective_of(&r.research).ok().flatten()
            },
            again: std::mem::take(&mut r.research.again),
        };
        r.start(ctx, request);
    }

    /// Takes the answer of the archived-game preparation, then starts the research; releases the prepared games once the
    /// research is over.
    fn finish_staging(&mut self, ctx: &egui::Context) {
        let answer = self
            .rosetta
            .research
            .staging
            .as_ref()
            .and_then(|(rx, _)| rx.try_recv().ok());
        if let Some(done) = answer {
            let r = &mut self.rosetta;
            r.research.staging = None;
            for (title, why) in &done.skipped {
                r.note(format!(
                    "{title} was left out: {why}. You can pick its game file yourself."
                ));
            }
            let mut games = std::mem::take(&mut r.research.pending_plain);
            games.extend(done.ready.iter().map(|s| s.path().display().to_string()));
            r.research.prepared = done.ready;
            if done.cancelled {
                r.research.prepared.clear();
                r.note("Cancelled before the research started.");
            } else if games.is_empty() {
                r.note("None of the ticked games could be prepared, so nothing was started.");
            } else {
                self.send_research(ctx, games);
            }
        } else if self.rosetta.research.staging.is_none()
            && !self.rosetta.running()
            && self.rosetta.busy == 0
        {
            self.rosetta.research.prepared.clear();
        }
    }

    fn research_activity(&mut self, ui: &mut egui::Ui) {
        let r = &self.rosetta;
        ui.add_space(kit::GAP);
        kit::section_title(ui, "5 · Live activity");
        ui.horizontal_wrapped(|ui| {
            let (text, tone) = match r.status.state.as_str() {
                "running" => ("Running", Chip::Good),
                "paused" => ("Paused", Chip::Attention),
                "finished" if ended_without_work(&r.status) => {
                    ("Ended without doing anything", Chip::Attention)
                }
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
            "Every finished run. \"Reproduced\" means the emulator showed the same screen change again; that is not verified. Look at the picture before trusting it.",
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
        for (model, [runs, reproduced, findings, secs, tokens]) in per {
            kit::card_frame(ui, |ui| {
                ui.label(egui::RichText::new(model).size(kit::H3).strong());
                wrapped(
                    ui,
                    format!(
                        "{runs} run(s)   {findings} finding(s), {reproduced} reproduced by the emulator (not verified)   {} min   {tokens} tokens",
                        secs / 60
                    ),
                    kit::BODY,
                );
            });
            ui.add_space(6.0);
        }
    }
}

/// What the person asked to look for, ready for the request. `Ok(None)` is the usual search for hidden menus and debug
/// modes (the request then stays exactly as it always was); a question with no words is refused in plain words.
pub(super) fn objective_of(form: &Form) -> Result<Option<JobObjective>, String> {
    match form.objective.as_str() {
        "goal" => Goal::from_id(&form.goal_id)
            .map(|g| Some(JobObjective::goal(g)))
            .ok_or_else(|| "Choose which cheat to look for.".to_string()),
        "question" => JobObjective::question(&form.question)
            .map(Some)
            .ok_or_else(|| "Type your question about the game first.".to_string()),
        _ => Ok(None),
    }
}

/// The job is over but no game was worked on: it could not start, or it had nothing to do. Never shown as plain "Finished".
pub(super) fn ended_without_work(status: &archivefs_core::rosetta_bridge::JobStatus) -> bool {
    status.state == "finished"
        && status.job_id.is_some()
        && status.progress.is_none()
        && status.results.is_empty()
}

/// Plain words for a job state.
fn job_state_text(state: &str) -> &'static str {
    match state {
        "queued" => "Waiting in line",
        "waiting_for_resources" => "Waiting for the AI model",
        "running" => "Running, or stopped by a crash",
        "verifying" => "Checking its result",
        "paused" => "Paused",
        "done" => "Finished",
        "stopped" => "Stopped",
        "failed" => "Did not finish",
        _ => "Unknown",
    }
}

/// The one library game a record is about: the record keeps only the file name. A game inside an archive is matched by the
/// archive's name without its extension. `None` when there is no such game or more than one.
fn game_of_record(library: &super::library::Library, system: &str, file: &str) -> Option<i64> {
    let stem = Path::new(file).file_stem();
    let mut found = library.games.iter().filter(|g| {
        let path = g.archive.absolute_path.as_path();
        if research_system_of(g) == Some(system) {
            path.file_name() == Some(std::ffi::OsStr::new(file))
        } else {
            archived_research_system_of(g) == Some(system) && path.file_stem() == stem
        }
    });
    let id = found.next()?.archive.id;
    found.next().is_none().then_some(id)
}

/// A repeat after the time ran out gets twice the time (at most two hours); the same time again would end the same way.
fn retry_minutes(rec: &archivefs_core::research_job::JobRecord) -> Option<u32> {
    use archivefs_core::research_job::Outcome;
    let used = rec.request.as_ref()?.minutes?;
    (rec.end_state() == Some(Outcome::BudgetUsed) && used < 120).then(|| (used * 2).min(120))
}

/// The label of one finding. The three are never mixed: proven says what the emulator showed, verified needs all four criteria.
fn standing_words(standing: Standing) -> (&'static str, Chip) {
    match standing {
        Standing::Experimental => ("Experimental (not verified)", Chip::Attention),
        Standing::ProvenInEmulator => ("Proven in the emulator", Chip::Neutral),
        Standing::Verified => ("Verified", Chip::Good),
    }
}

/// One screen picture under its caption, in a frame of one fixed size so nothing jumps when it arrives. Answers whether it
/// is in view; only then is it worth reading.
fn screen_box(
    ui: &mut egui::Ui,
    caption: &str,
    held: Option<&Option<Result<egui::TextureHandle, String>>>,
) -> bool {
    const SIZE: egui::Vec2 = egui::vec2(320.0, 240.0);
    ui.vertical(|ui| {
        ui.set_width(SIZE.x);
        ui.label(egui::RichText::new(caption).size(kit::BODY).strong());
        let (frame, _) = ui.allocate_exact_size(SIZE, egui::Sense::hover());
        ui.painter()
            .rect_filled(frame, 4.0, ui.visuals().extreme_bg_color);
        match held {
            Some(Some(Ok(texture))) => {
                let size = texture.size_vec2();
                let fit = (SIZE.x / size.x).min(SIZE.y / size.y);
                let place = egui::Rect::from_center_size(frame.center(), size * fit);
                egui::Image::new(texture).paint_at(ui, place);
            }
            Some(Some(Err(why))) => {
                ui.put(
                    frame.shrink(8.0),
                    egui::Label::new(format!("No picture: {why}.")).wrap(),
                );
            }
            _ => {
                ui.put(frame, egui::Label::new("Reading the picture…"));
            }
        }
        ui.is_rect_visible(frame)
    })
    .inner
}

/// Whether this page can start the investigation again: only the modes it offers itself. The jobs without a model need
/// more than the page has (a script, a catalogue entry), so started from here they would end without doing anything.
fn startable_here(rec: &archivefs_core::research_job::JobRecord) -> bool {
    rec.request
        .as_ref()
        .is_some_and(|q| MODES.iter().any(|m| m.0 == q.mode))
}

/// What a verified finding needs, each met or missing, with what was done and seen.
fn criteria_lines(
    rec: &archivefs_core::research_job::JobRecord,
    finding: &archivefs_core::research_job::RecordFinding,
) -> Vec<String> {
    const NAMES: [&str; 4] = [
        "Tested on exactly this game file",
        "Shows the effect you asked for",
        "Works every time it is repeated",
        "Nothing else causes it",
    ];
    NAMES
        .iter()
        .zip(rec.criteria(finding))
        .map(|(name, (met, text))| {
            let mark = if met { "Met" } else { "Missing" };
            match text {
                "" => format!("{mark}: {name}."),
                text => format!("{mark}: {name}. {text}"),
            }
        })
        .collect()
}

/// The chip for where a job stands, in the person's words.
fn end_words(rec: &archivefs_core::research_job::JobRecord) -> (&'static str, Chip) {
    use archivefs_core::research_job::Outcome;
    match rec.end_state() {
        Some(Outcome::PausedForGame) => ("Paused while a game is being played", Chip::Neutral),
        Some(Outcome::BudgetUsed) => ("Budget used, nothing verified", Chip::Neutral),
        Some(Outcome::NothingFound) if !rec.findings.is_empty() => {
            ("Finished: nothing verified", Chip::Neutral)
        }
        Some(Outcome::NothingFound) => ("Finished: nothing found", Chip::Neutral),
        Some(Outcome::Inconclusive) => ("Finished: could not be shown either way", Chip::Neutral),
        Some(Outcome::Failed) => ("Did not finish: something went wrong", Chip::Attention),
        Some(Outcome::FoundProven) => ("Found: proven in the emulator", Chip::Neutral),
        Some(Outcome::FoundVerified) => ("Found and verified", Chip::Good),
        None => (job_state_text(&rec.state), Chip::Neutral),
    }
}

/// One plain sentence under the chip: what happened and what to do next. A failure names its cause; the other ends say
/// plainly that they are not failures.
fn end_explanation(rec: &archivefs_core::research_job::JobRecord) -> Option<String> {
    use archivefs_core::research_job::Outcome;
    let Some(end) = rec.end_state() else {
        return (!rec.reason.is_empty()).then(|| rec.reason.clone());
    };
    Some(match end {
        Outcome::PausedForGame => "Research stepped aside so your game runs smoothly. It carries on by itself afterwards.".into(),
        Outcome::BudgetUsed => "It used all the time you allowed without proving anything. This is not a fault; you can try again with more time.".into(),
        Outcome::NothingFound if !rec.findings.is_empty() => "It finished with the experimental findings below. None of them is verified.".into(),
        Outcome::NothingFound => "It looked everywhere it planned to and found nothing for this goal. This is not a fault.".into(),
        Outcome::Inconclusive => "The check could not show whether it works. That says nothing against the code: it may need other button presses or another kind of check.".into(),
        Outcome::Failed => {
            let kind = match rec.failure_kind.as_deref() {
                Some("model") => "The AI model",
                Some("emulator") => "The emulator",
                Some("game_file") => "The game file",
                Some("storage") => "The storage",
                _ => "Something",
            };
            let cause = if rec.reason.is_empty() { "did not work" } else { rec.reason.as_str() };
            format!("{kind} failed: {cause}. What it had already tried is kept.")
        }
        Outcome::FoundProven => "The emulator proved something below, but not yet everything a verified result needs. What is still missing is kept with it.".into(),
        Outcome::FoundVerified => "A result was found and checked in the emulator. Look at the evidence, then add it to your cheats if you want it.".into(),
    })
}

impl App {
    /// Fills the page in exactly as the recorded investigation was asked and starts it through the usual Start, so an
    /// archived game is prepared the same way. An ended one is marked as a wanted repeat.
    pub(super) fn repeat_investigation(
        &mut self,
        ctx: &egui::Context,
        game: i64,
        rec: &archivefs_core::research_job::JobRecord,
    ) {
        let Some(q) = rec.request.as_ref() else {
            return;
        };
        self.select_game(game);
        let mut seen = self.rosetta.seen_game;
        self.selected_game_changed(&mut seen);
        self.rosetta.seen_game = seen;
        self.rosetta.preselect(game, Some(&q.system));
        let form = &mut self.rosetta.research;
        form.not_available_for = None;
        form.manual.clear();
        form.mode = q.mode.clone();
        form.chosen_profiles = q.profiles.iter().cloned().collect();
        let objective = q
            .objective
            .clone()
            .unwrap_or_else(JobObjective::hidden_content);
        form.objective = objective.kind.clone();
        if let Some(goal) = objective.goal_id {
            form.goal_id = goal;
        }
        if let Some(text) = objective.text {
            form.question = text;
        }
        let words = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        form.minutes = words(retry_minutes(rec).or(q.minutes));
        form.turns = words(q.max_turns);
        form.again = rec.end_state().is_some();
        form.started_record = Some((rec.job_key.clone(), self.rosetta.status.job_id.clone()));
        self.rosetta.note("Starting this investigation…");
        self.start_research(ctx);
        // A start that was refused must not leave the wish behind for a later, different start.
        if self.rosetta.research.staging.is_none() {
            self.rosetta.research.again = false;
        }
    }

    /// "Your investigations": every recorded investigation of this system, kept permanently. One that did not finish can be
    /// continued: it keeps its findings. A finished one, or one that used its whole budget, is shown, never started again.
    fn research_investigations(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        use archivefs_core::research_job::{Outcome, RecordsScan};
        let system = self.rosetta.research.system.clone();
        if (!self.rosetta.jobs_loaded || self.rosetta.jobs_for != system) && self.rosetta.busy == 0
        {
            self.rosetta.jobs_loaded = true;
            let wanted = system.clone();
            self.rosetta.spawn(ctx, move |b| {
                let scan = match b.collection_root() {
                    Some(root) => archivefs_core::research_job::list_records(&root, &wanted),
                    None => {
                        RecordsScan::Unavailable("the research folder could not be found".into())
                    }
                };
                Ok(Reply::Jobs(wanted, scan))
            });
        }
        ui.add_space(kit::GAP);
        kit::section_title(ui, "7 · Your investigations");
        wrapped(
            ui,
            "Each investigation is kept for good. One that did not finish can be continued and keeps what it found; one that has ended is repeated only when you ask.",
            kit::SMALL,
        );
        let scan = if self.rosetta.jobs_for == system {
            self.rosetta.jobs.clone()
        } else {
            None
        };
        let running = matches!(self.rosetta.status.state.as_str(), "running" | "paused");
        let library = self.library.clone();
        let mut go: Option<(i64, archivefs_core::research_job::JobRecord)> = None;
        let mut confirm: Option<(String, String, bool)> = None;
        let mut evidence: Option<String> = None;
        let mut pictures: Vec<(String, String)> = Vec::new();
        match scan {
            None => wrapped(ui, "Looking at your investigations…", kit::BODY),
            Some(RecordsScan::Unavailable(why)) => {
                kit::card_frame(ui, |ui| {
                    wrapped(
                        ui,
                        format!(
                            "Your investigations cannot be looked at right now: {why}. This does not mean there are none."
                        ),
                        kit::BODY,
                    );
                    if kit::secondary_button(ui, "Look again").clicked() {
                        self.rosetta.jobs_loaded = false;
                    }
                });
            }
            Some(RecordsScan::List(list)) if list.is_empty() => {
                wrapped(
                    ui,
                    "No investigations yet. Each one you start is listed here.",
                    kit::BODY,
                );
            }
            Some(RecordsScan::List(list)) => {
                for rec in list.iter().take(SHOWN_RUNS) {
                    let Some(q) = rec.request.as_ref() else {
                        continue;
                    };
                    let game = q
                        .game
                        .as_deref()
                        .and_then(|g| std::path::Path::new(g).file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "a game".into());
                    let objective = q
                        .objective
                        .clone()
                        .unwrap_or_else(JobObjective::hidden_content);
                    kit::card_frame(ui, |ui| {
                        ui.label(egui::RichText::new(&game).size(kit::H3).strong());
                        wrapped(ui, objective.describe(), kit::BODY);
                        ui.horizontal_wrapped(|ui| {
                            let (words, tone) = end_words(rec);
                            kit::status_chip(ui, words, tone);
                        });
                        if let Some(line) = end_explanation(rec) {
                            wrapped(ui, line, kit::BODY);
                        }
                        if let Some(p) = rec
                            .progress
                            .as_ref()
                            .filter(|_| !rec.is_finished() && rec.end_state().is_none())
                        {
                            if !p.step.is_empty() {
                                wrapped(ui, &p.step, kit::BODY);
                            }
                            let left = p
                                .candidates_left
                                .map(|n| format!(", {n} left to try"))
                                .unwrap_or_default();
                            wrapped(
                                ui,
                                format!(
                                    "{:.0} of {:.0} minutes used{left}",
                                    p.minutes_used, p.minutes_budget
                                ),
                                kit::SMALL,
                            );
                        }
                        for f in &rec.findings {
                            ui.horizontal_wrapped(|ui| {
                                let (label, tone) = standing_words(rec.standing(f));
                                kit::status_chip(ui, label, tone);
                                wrapped(ui, &f.title, kit::BODY);
                            });
                            if let Some(date) = &f.confirmed_by_owner {
                                kit::status_chip(
                                    ui,
                                    &format!("Confirmed by you, {date}"),
                                    Chip::Good,
                                );
                            }
                            if let Some(pair) = f.picture_pair() {
                                if !f.looked_for.is_empty() {
                                    wrapped(
                                        ui,
                                        format!("What the code is said to do: {}", f.looked_for),
                                        kit::BODY,
                                    );
                                }
                                ui.horizontal_wrapped(|ui| {
                                    for (caption, name) in
                                        ["With the code", "Without the code"].into_iter().zip(pair)
                                    {
                                        let id = (rec.job_key.clone(), name.to_string());
                                        let held = self.rosetta.pictures.get(&id);
                                        if screen_box(ui, caption, held) && held.is_none() {
                                            pictures.push(id);
                                        }
                                    }
                                });
                                wrapped(
                                    ui,
                                    "Both were taken at the same moment after the same button presses. Only you can say whether the left one shows what the code is said to do.",
                                    kit::SMALL,
                                );
                                if rec.standing(f) == Standing::Experimental
                                    && !f.verification.is_empty()
                                {
                                    wrapped(ui, &f.verification, kit::SMALL);
                                }
                            }
                            if rec.standing(f) != Standing::Experimental {
                                if !f.verification.is_empty() {
                                    wrapped(ui, &f.verification, kit::SMALL);
                                }
                                for line in criteria_lines(rec, f) {
                                    wrapped(ui, line, kit::SMALL);
                                }
                                let label = if rec.standing(f) == Standing::Verified {
                                    "How it was verified"
                                } else {
                                    "Open the evidence"
                                };
                                if kit::secondary_button(ui, label).clicked() {
                                    evidence = Some(rec.job_key.clone());
                                }
                            }
                            if let Some((_, _, text)) = self
                                .rosetta
                                .confirm_answer
                                .as_ref()
                                .filter(|(key, id, _)| *key == rec.job_key && *id == f.id)
                            {
                                wrapped(ui, text, kit::SMALL);
                            }
                            // The record is being written while research runs.
                            if !running {
                                let yes = f.confirmed_by_owner.is_none();
                                let label = if yes {
                                    "I have seen this work in my game"
                                } else {
                                    "Take back my confirmation"
                                };
                                if kit::secondary_button(ui, label).clicked() {
                                    confirm = Some((rec.job_key.clone(), f.id.clone(), yes));
                                }
                            }
                        }
                        if let Some((_, before)) = self
                            .rosetta
                            .research
                            .started_record
                            .as_ref()
                            .filter(|(key, _)| *key == rec.job_key)
                        {
                            let status = &self.rosetta.status;
                            let text = if status.job_id == *before {
                                // No new job yet: the page's own last answer (starting, started, or why it was refused).
                                self.rosetta.notes.back().cloned().unwrap_or_default()
                            } else {
                                match status.state.as_str() {
                                    "running" => "Started. Follow it under Live activity above.",
                                    "paused" => "Started, and paused now.",
                                    _ if ended_without_work(status) => {
                                        "It ended without doing anything. The reason is under Live activity above."
                                    }
                                    _ => "It has ended.",
                                }
                                .into()
                            };
                            wrapped(ui, text, kit::BODY);
                        }
                        let label = match rec.end_state() {
                            Some(_) if !rec.retry_offered() => {
                                wrapped(
                                    ui,
                                    "Already investigated; this is its result.",
                                    kit::SMALL,
                                );
                                return;
                            }
                            // It is waiting and carries on by itself.
                            Some(Outcome::PausedForGame) => return,
                            _ if !startable_here(rec) => {
                                wrapped(
                                    ui,
                                    "This kind of check cannot be started from this page; what it found is kept.",
                                    kit::SMALL,
                                );
                                return;
                            }
                            Some(_) => match retry_minutes(rec) {
                                Some(m) => format!("Try again with {m} minutes"),
                                None => "Try again".into(),
                            },
                            None => "Continue this investigation".into(),
                        };
                        let found = game_of_record(&library, &system, &game);
                        if running {
                            wrapped(
                                ui,
                                "An investigation is running; this one can be started after it.",
                                kit::SMALL,
                            );
                        } else if found.is_none() {
                            wrapped(
                                ui,
                                "This game file was not found in your library, or more than one has its name. Tick the game above to investigate it.",
                                kit::SMALL,
                            );
                        } else if kit::secondary_button(ui, &label).clicked() {
                            go = found.map(|id| (id, rec.clone()));
                        }
                    });
                    ui.add_space(6.0);
                }
            }
        }
        for (key, name) in pictures {
            self.rosetta.want_picture(ctx, &key, &name);
        }
        if let Some((key, id, yes)) = confirm {
            self.rosetta.confirm_finding(ctx, key, id, yes);
        }
        if let Some(key) = evidence
            && let Some(root) = self
                .rosetta
                .bridge
                .as_ref()
                .ok()
                .and_then(|b| b.collection_root())
        {
            // The numbers and pictures lie beside the record. A file manager is started off the window's thread.
            std::thread::spawn(move || {
                let _ = crate::open_folder_in_file_manager(
                    &root.join("research").join("jobs").join(key),
                );
            });
        }
        if let Some((id, rec)) = go {
            self.repeat_investigation(ctx, id, &rec);
        }
    }
}

/// `20261230T232710Z` as `2026-12-30 23:27 UTC`; anything else is shown as it is.
pub(super) fn when_text(raw: &str) -> String {
    let b = raw.as_bytes();
    if b.len() >= 13
        && b[8] == b'T'
        && raw[..8].bytes().all(|c| c.is_ascii_digit())
        && raw[9..13].bytes().all(|c| c.is_ascii_digit())
    {
        format!(
            "{}-{}-{} {}:{} UTC",
            &raw[..4],
            &raw[4..6],
            &raw[6..8],
            &raw[9..11],
            &raw[11..13]
        )
    } else {
        raw.to_string()
    }
}

/// How many earlier runs are drawn at once.
const SHOWN_RUNS: usize = 20;

impl App {
    /// "Earlier results": what the research tools already found for this system, read from their run folders.
    /// Findings are experimental until the person confirms them; the model's own words never change that.
    fn research_earlier_results(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        use archivefs_core::research_results::{
            ResultsScan, Trust, stopped_runs_text, with_results,
        };
        let system = self.rosetta.research.system.clone();
        if (!self.rosetta.results_loaded || self.rosetta.results_for != system)
            && self.rosetta.busy == 0
        {
            self.rosetta.results_loaded = true;
            let wanted = system.clone();
            self.rosetta.spawn(ctx, move |b| {
                let scan = match b.collection_root() {
                    Some(root) => archivefs_core::research_results::scan(&root, &wanted),
                    None => {
                        ResultsScan::Unavailable("the research folder could not be found".into())
                    }
                };
                Ok(Reply::Results(wanted, scan))
            });
        }
        ui.add_space(kit::GAP);
        kit::section_title(ui, "8 · Earlier results");
        wrapped(
            ui,
            format!(
                "What earlier {} runs found. A finding stays \"Experimental (not verified)\" until you have looked at its picture and confirmed it with the research tools; a model's own wording never changes that.",
                system_label(&system)
            ),
            kit::SMALL,
        );
        let scan = if self.rosetta.results_for == system {
            self.rosetta.results.clone()
        } else {
            None
        };
        let mut open: Option<std::path::PathBuf> = None;
        match scan {
            None => wrapped(ui, "Looking at the earlier results…", kit::BODY),
            Some(ResultsScan::Unavailable(why)) => {
                kit::card_frame(ui, |ui| {
                    wrapped(
                        ui,
                        format!(
                            "The earlier results cannot be looked at right now: {why}. This does not mean there are none."
                        ),
                        kit::BODY,
                    );
                    if kit::secondary_button(ui, "Look again").clicked() {
                        self.rosetta.results_loaded = false;
                    }
                });
            }
            Some(ResultsScan::Runs(runs)) if runs.is_empty() => {
                wrapped(
                    ui,
                    format!(
                        "No earlier {} runs yet. Results appear here after a run finishes.",
                        system_label(&system)
                    ),
                    kit::BODY,
                );
            }
            Some(ResultsScan::Runs(all)) => {
                let (runs, stopped) = with_results(&all);
                if stopped > 0 {
                    wrapped(ui, stopped_runs_text(stopped), kit::SMALL);
                }
                if runs.is_empty() {
                    wrapped(ui, "No run has left a result yet.", kit::BODY);
                }
                if runs.len() > SHOWN_RUNS {
                    wrapped(
                        ui,
                        format!("Showing the newest {SHOWN_RUNS} of {} runs.", runs.len()),
                        kit::SMALL,
                    );
                }
                for run in runs.iter().take(SHOWN_RUNS) {
                    kit::card_frame(ui, |ui| {
                        ui.label(egui::RichText::new(&run.game).size(kit::H3).strong());
                        let model = if run.model.is_empty() {
                            "a model".to_string()
                        } else {
                            run.model.clone()
                        };
                        wrapped(
                            ui,
                            format!(
                                "{} with {model}: {} finding(s), {} picture(s)",
                                when_text(&run.when),
                                run.findings.len(),
                                run.pictures
                            ),
                            kit::SMALL,
                        );
                        for f in &run.findings {
                            ui.horizontal_wrapped(|ui| {
                                match &f.trust {
                                    Trust::Experimental => kit::status_chip(
                                        ui,
                                        "Experimental (not verified)",
                                        Chip::Attention,
                                    ),
                                    Trust::ConfirmedByYou(date) => {
                                        let text = if date.is_empty() {
                                            "Confirmed by you".to_string()
                                        } else {
                                            format!("Confirmed by you, {date}")
                                        };
                                        kit::status_chip(ui, &text, Chip::Good)
                                    }
                                };
                                wrapped(ui, &f.title, kit::BODY);
                            });
                            if !f.description.is_empty() {
                                wrapped(ui, &f.description, kit::SMALL);
                            }
                        }
                        if (run.has_report || run.pictures > 0)
                            && kit::secondary_button(ui, "Open the report and pictures").clicked()
                        {
                            open = Some(run.folder.clone());
                        }
                    });
                    ui.add_space(6.0);
                }
            }
        }
        if let Some(folder) = open {
            // A file manager is started off the window's thread.
            std::thread::spawn(move || {
                let _ = crate::open_folder_in_file_manager(&folder);
            });
        }
    }
}

impl App {
    /// ROSETTA Museum: CALIBURN's Known discoveries list (documented, verified and unresolved), whole.
    /// No second database: this only shows the list the Cheats Centre already loads.
    pub(super) fn rosetta_museum(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .min_scrolled_height(200.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                super::hero_panel::page_hero(
                    ui,
                    super::hero_panel::PageHero::Museum,
                    "ROSETTA Museum",
                    "Hidden menus, debug features and unused content.",
                );
                self.cheats_centre.known.measured_width = ui.available_width();
                self.museum_library(ui);
                self.museum_investigate_link(ui);
                self.museum_own_discoveries(ui);
                self.museum_research_results(ui);
                self.cheats_centre
                    .known
                    .show_in_museum(ui, Some(&mut self.artwork));
                self.check_pressed_code(ui.ctx());
                self.play_pressed(ui.ctx());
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
        let (system, supported) = self.rosetta.takes(game);
        if kit::secondary_button(ui, "Investigate with ROSETTA").clicked() {
            self.rosetta.preselect(game.archive.id, system);
            self.go(super::routes::Route::Tool(
                super::routes::ToolPage::ResearchCentre,
            ));
        }
        if !supported {
            wrapped(
                ui,
                "ROSETTA research supports Mega Drive and Super Nintendo games for now, as plain files or inside a ZIP or 7z; this game is not supported yet.",
                kit::SMALL,
            );
        }
    }
}

#[cfg(test)]
mod bridge_text_tests {
    use super::{Form, bridge_problem_text, objective_of, when_text};

    #[test]
    fn what_to_look_for_becomes_the_request_or_a_plain_refusal() {
        let mut form = Form::default();
        assert_eq!(objective_of(&form), Ok(None));
        form.objective = "goal".into();
        let goal = objective_of(&form).unwrap().unwrap();
        assert_eq!(goal.goal_id.as_deref(), Some("lives"));
        form.goal_id = "nonsense".into();
        assert!(objective_of(&form).is_err());
        form.objective = "question".into();
        assert!(objective_of(&form).is_err());
        form.question = "  Is there a level select?  ".into();
        let q = objective_of(&form).unwrap().unwrap();
        assert_eq!(q.kind, "question");
        assert_eq!(q.text.as_deref(), Some("Is there a level select?"));
    }

    #[test]
    fn what_to_look_for_a_finished_job_with_findings_never_says_nothing_found() {
        let read = |findings: &str| {
            serde_json::from_str::<archivefs_core::research_job::JobRecord>(&format!(
                r#"{{"job_key":"k","state":"done","reason":"","findings":[{findings}]}}"#
            ))
            .unwrap()
        };
        let some = read(r#"{"id":"r1","title":"t","proof":"experimental"}"#);
        assert_eq!(super::end_words(&some).0, "Finished: nothing verified");
        assert!(
            super::end_explanation(&some)
                .unwrap()
                .contains("experimental findings below")
        );
        let none = read("");
        assert_eq!(super::end_words(&none).0, "Finished: nothing found");
        assert!(
            super::end_explanation(&none)
                .unwrap()
                .contains("found nothing")
        );
    }

    #[test]
    fn the_three_standings_of_a_finding_have_their_own_words() {
        use super::{Chip, Standing, standing_words};
        let words = |s| standing_words(s).0;
        assert_eq!(words(Standing::Experimental), "Experimental (not verified)");
        assert_eq!(words(Standing::ProvenInEmulator), "Proven in the emulator");
        assert_eq!(words(Standing::Verified), "Verified");
        assert!(matches!(
            standing_words(Standing::ProvenInEmulator).1,
            Chip::Neutral
        ));
        let rec = serde_json::from_str::<archivefs_core::research_job::JobRecord>(
            r#"{"job_key":"k","state":"done","outcome":"found_proven","findings":[{"id":"r1","title":"t","proof":"proven_in_emulator","verification":"seen","evidence":"v.json","check_version":3}]}"#,
        )
        .unwrap();
        assert_eq!(super::end_words(&rec).0, "Found: proven in the emulator");
    }

    #[test]
    fn what_to_look_for_a_check_without_a_model_is_not_offered_a_start_that_does_nothing() {
        let rec = |request: &str| {
            serde_json::from_str::<archivefs_core::research_job::JobRecord>(&format!(
                r#"{{"job_key":"k","state":"stopped"{request}}}"#
            ))
            .unwrap()
        };
        for mode in ["value_search", "switch_check"] {
            let check = rec(&format!(
                r#","request":{{"system":"megadrive","mode":"{mode}"}}"#
            ));
            assert!(check.retry_offered(), "the record alone would offer it");
            assert!(!super::startable_here(&check), "{mode}");
        }
        // Without a recorded request there is nothing to start either.
        assert!(!super::startable_here(&rec("")));
        for (mode, ..) in super::MODES {
            let model = rec(&format!(
                r#","request":{{"system":"megadrive","mode":"{mode}"}}"#
            ));
            assert!(super::startable_here(&model), "{mode}");
        }
    }

    #[test]
    fn what_to_look_for_a_proven_finding_says_which_requirement_is_missing() {
        let rec: archivefs_core::research_job::JobRecord = serde_json::from_str(
            r#"{"job_key":"k","state":"done","game_sha1":"AA","findings":[{"id":"r1","criteria":{
                "game_version":{"met":true,"text":"Tested on this file.","sha1":"aa"},
                "intended_effect":{"met":false,"text":"Not seen yet."},
                "repeatability":{"met":true,"text":""}}}]}"#,
        )
        .unwrap();
        let lines = super::criteria_lines(&rec, &rec.findings[0]);
        assert_eq!(
            lines[0],
            "Met: Tested on exactly this game file. Tested on this file."
        );
        assert_eq!(
            lines[1],
            "Missing: Shows the effect you asked for. Not seen yet."
        );
        // Without a word of what was seen, or not in the record at all, a requirement is missing.
        assert_eq!(lines[2], "Missing: Works every time it is repeated.");
        assert_eq!(lines[3], "Missing: Nothing else causes it.");
        let mut other = rec.clone();
        other.game_sha1 = Some("bb".into());
        assert!(super::criteria_lines(&other, &rec.findings[0])[0].starts_with("Missing"));
    }

    #[test]
    fn what_to_look_for_a_job_that_did_nothing_is_not_called_finished() {
        let read = |t: &str| serde_json::from_str(t).unwrap();
        assert!(super::ended_without_work(&read(
            r#"{"job_id":"J","state":"finished","lines":["Traceback"]}"#
        )));
        assert!(!super::ended_without_work(&read(
            r#"{"job_id":"J","state":"finished","progress":{"i":1},"results":[{"findings":0}]}"#
        )));
        assert!(!super::ended_without_work(&read(r#"{"state":"idle"}"#)));
    }

    #[test]
    fn earlier_results_dates_read_in_plain_words() {
        assert_eq!(when_text("20261230T232710Z"), "2026-12-30 23:27 UTC");
        assert_eq!(when_text("odd"), "odd");
    }

    #[test]
    fn a_missing_folder_is_said_in_plain_words_without_the_path() {
        let text = bridge_problem_text(
            "no ROSETTA research tools found in /x/y (expected tools/rosetta_bridge.py)",
        );
        assert!(text.contains("ROSETTA folder") && !text.contains('/'));
        assert!(!bridge_problem_text("something else").contains('/'));
    }
}

//! "Rename Games": the ONE rename page for any number of games. Choose
//! games or a platform, choose where the names come from (the verified
//! catalogue name, find and replace, a template, a tidy-up, or a name per game),
//! see ONE preview (names, folders, saves, titles, disc sets, refusals in
//! words), then ONE Apply and ONE Undo, which is one History entry. The
//! page is a thin view: previews and applies run on workers through the core
//! preview/approval/apply path (`rename_by_rule`).
use std::collections::BTreeSet;

use archivefs_core::platform::display_name_for;
use eframe::egui;

use super::App;
use super::routes::{Route, Section};
use crate::rom_organisation_page::RomOrganisationPageState;
use crate::rom_organisation_page::scope::OrganisationScope;
use crate::ui::page_kit::{self, Chip};

/// What the page asks the app to do. Every file change goes through the
/// existing organisation jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameAction {
    Preview,
    ChoosePlatform(String),
    /// Every game in the library.
    ChooseWholeLibrary,
    OpenQuickRename,
    OpenDatManagement,
    OpenAdvancedRename,
    OpenHistory,
}

/// Session-only page state (nothing here is saved).
#[derive(Default)]
pub(super) struct RenameGamesUi {
    /// Set when the page is opened for a chosen scope: the next frame asks for
    /// one preview (a worker job), then clears this.
    pub auto_preview: bool,
}

pub(super) struct PageInput<'a> {
    /// Mr Wizzy for the banner, when his picture has loaded.
    pub mascot: Option<egui::TextureId>,
    pub busy: bool,
    /// A preview is on show: the setup cards are folded into one line.
    pub folded: bool,
    /// Each with the number of its games, in words.
    pub platforms: &'a [(String, String)],
}

/// The page's own parts: header and scope. The card with the names, the
/// preview, Apply and Undo is `rename_by_rule::show_rule_card`.
pub(super) fn show_rename_games(
    ui: &mut egui::Ui,
    state: &RomOrganisationPageState,
    input: &PageInput<'_>,
) -> Option<RenameAction> {
    let mut action = None;
    // Unless the window is tall, a preview needs the banner's room; the breadcrumb
    // still names the page.
    if !(input.folded && ui.ctx().screen_rect().height() < 1200.0) {
        page_kit::hero_banner(
            ui,
            "Rename Games",
            "Give your games better names, one at a time or all together. Nothing changes until you apply, and you can undo it.",
            input.mascot,
        );
    }
    if !input.folded {
        scope_card(ui, state, input, &mut action);
    }
    action
}

/// What is true of every rename, shown before the first choice.
pub(super) const KEEP_NAMES_NOTE: &str = "Games inside collection archives keep their file names, and so do 7z and RAR files that EmuWiz has not matched to one game; their library title can change.";

/// The older rename views and DAT Catalogues, below the page's own work.
fn show_advanced(ui: &mut egui::Ui) -> Option<RenameAction> {
    let mut action = None;
    page_kit::advanced_section(ui, "rename-games-advanced", |ui| {
        ui.label(
            egui::RichText::new(
                "DAT Catalogues and naming policy live here. The older rename views are unchanged.",
            )
            .size(page_kit::SMALL),
        );
        let choices = [
            ("DAT Catalogues", RenameAction::OpenDatManagement),
            (
                "Naming policy and full rename options",
                RenameAction::OpenAdvancedRename,
            ),
            ("Quick Rename (older view)", RenameAction::OpenQuickRename),
            ("Undo history", RenameAction::OpenHistory),
        ];
        ui.horizontal_wrapped(|ui| {
            for (label, next) in choices {
                if page_kit::secondary_button(ui, label).clicked() {
                    action = Some(next);
                }
            }
        });
    });
    action
}

/// The system as people know it; with its stored name when another one in the
/// list reads the same.
fn listed_name(stored: &str, listed: &[(String, String)]) -> String {
    let shown = display_name_for(stored);
    let same = listed
        .iter()
        .filter(|(name, _)| display_name_for(name) == shown);
    if same.count() > 1 {
        format!("{shown} \u{b7} {stored}")
    } else {
        shown.to_string()
    }
}

/// The one platform chosen, when exactly one is.
fn one_platform(scope: Option<&OrganisationScope>) -> Option<String> {
    match scope {
        Some(OrganisationScope::Platforms { names, .. }) if names.len() == 1 => {
            names.first().cloned()
        }
        _ => None,
    }
}

/// What the closed platform list says: always what is chosen now.
fn chosen_words(scope: Option<&OrganisationScope>, platforms: &[(String, String)]) -> String {
    match scope {
        None => "Choose a platform".into(),
        Some(OrganisationScope::Platforms { names, .. }) => match names.first() {
            Some(name) if names.len() == 1 => listed_name(name, platforms),
            Some(_) if platforms.iter().all(|(name, _)| names.contains(name)) => {
                "The whole library".into()
            }
            _ => format!("{} platforms", names.len()),
        },
        Some(OrganisationScope::Games { .. }) => "Games you picked".into(),
        Some(OrganisationScope::Folders(_)) => "Folders you picked".into(),
    }
}

fn scope_card(
    ui: &mut egui::Ui,
    state: &RomOrganisationPageState,
    input: &PageInput<'_>,
    action: &mut Option<RenameAction>,
) {
    page_kit::card_frame(ui, |ui| {
        if state.scope().is_none() {
            ui.label(
                egui::RichText::new(
                    "Select games in the Library and choose Rename, or pick a platform here.",
                )
                .size(page_kit::BODY),
            );
        }
        // Said before anything is chosen, so nobody finds out at the end.
        ui.label(egui::RichText::new(KEEP_NAMES_NOTE).size(page_kit::SMALL));
        // On its own line: a disabled button cannot move to the next line,
        // so this row must stay short enough at 150%.
        match state.scope() {
            Some(scope) => {
                page_kit::status_chip(ui, &format!("Chosen: {}", scope.label()), Chip::Neutral)
            }
            None => page_kit::status_chip(ui, "Choose games or a platform", Chip::Attention),
        };
        ui.horizontal_wrapped(|ui| {
            // Read from what is really chosen, never remembered apart from it:
            // games also arrive from the Library or as the whole library.
            let chosen = one_platform(state.scope());
            let mut picked = chosen.clone();
            ui.add_enabled_ui(!input.busy, |ui| {
                egui::ComboBox::from_id_salt("rename-games-platform")
                    .selected_text(chosen_words(state.scope(), input.platforms))
                    .show_ui(ui, |ui| {
                        for (name, count) in input.platforms {
                            ui.selectable_value(
                                &mut picked,
                                Some(name.clone()),
                                format!("{} ({count})", listed_name(name, input.platforms)),
                            );
                        }
                    });
            });
            // Picking a platform in the list takes effect at once; there is
            // no second button to press, and the check starts by itself.
            if !input.busy
                && picked != chosen
                && let Some(name) = picked
            {
                *action = Some(RenameAction::ChoosePlatform(name));
            }
            ui.add_enabled_ui(!input.busy && !input.platforms.is_empty(), |ui| {
                if page_kit::secondary_button(ui, "Use the whole library").clicked() {
                    *action = Some(RenameAction::ChooseWholeLibrary);
                }
            });
        });
    });
    ui.add_space(page_kit::GAP);
}

impl App {
    /// The "Rename Games" page body. Reaches the worker only through
    /// `start_canonical_organisation_job`.
    pub(super) fn rename_games(&mut self, ui: &mut egui::Ui) {
        self.organisation_job_card(ui);
        self.invalidate_changed_canonical_organisation_plan();
        // Keep the engine in verified Rename mode (never while a job runs).
        if self.canonical_organisation_job.is_none() {
            self.canonical_organisation.ensure_mode(
                archivefs_core::dat::rom_organisation::OrganisationMode::RenameInPlace,
            );
        }
        // Also while a rename or its Undo runs: its games stay the chosen ones.
        let busy = self.canonical_organisation_job.is_some() || self.rename_rule.writing();
        let platforms: Vec<(String, String)> = self
            .library
            .platforms
            .keys()
            // A missing file cannot be renamed: the total is of present games.
            .map(|name| (name.clone(), self.library.present_of(name)))
            .collect();
        // The banner's picture already has him in it.
        let mascot = None;
        let folded = !self.rename_rule.rows.is_empty() && !super::rename_by_rule::setup_open(ui);
        let mut action = {
            let input = PageInput {
                mascot,
                folded,
                busy,
                platforms: &platforms,
            };
            show_rename_games(ui, &self.canonical_organisation, &input)
        };
        // What the "missing" of the chosen systems is made of, collapsed.
        if let Some(scope) = self.canonical_organisation.scope()
            && let OrganisationScope::Platforms { names, .. } = scope
        {
            super::missing_records::show(ui, &self.library, names);
        }
        self.rename_rule_card(ui);
        action = action.or(show_advanced(ui));
        if action.is_none() && self.rename_games.auto_preview && !busy {
            self.rename_games.auto_preview = false;
            action = Some(RenameAction::Preview);
        }
        if let Some(action) = action {
            self.rename_games_act(action);
        }
    }

    pub(super) fn rename_games_act(&mut self, action: RenameAction) {
        match action {
            RenameAction::Preview => self.start_rule_preview(),
            RenameAction::ChoosePlatform(name) => {
                let names: BTreeSet<String> = [name].into();
                let scope = super::rename_scope::platform_scope(&self.library, &names);
                self.open_rename_games(scope);
            }
            RenameAction::ChooseWholeLibrary => {
                let names: BTreeSet<String> = self.library.platforms.keys().cloned().collect();
                let scope = super::rename_scope::platform_scope(&self.library, &names);
                self.open_rename_games(scope);
            }
            RenameAction::OpenQuickRename => self.go(Route::QuickRename),
            RenameAction::OpenDatManagement => self.go(Route::Section(Section::Dat)),
            RenameAction::OpenAdvancedRename => {
                self.organisation.view = super::organisation::OrganisationView::VerifiedGames;
                self.go(Route::Section(Section::Build));
            }
            RenameAction::OpenHistory => self.go(Route::Section(Section::History)),
        }
    }

    /// Opens Rename Games for this scope and asks for one preview there.
    pub(super) fn open_rename_games(&mut self, scope: OrganisationScope) {
        if self.rename_rule.writing() || !self.organisation_may_change() {
            self.library_selection.notice = Some(
                "Rename Games is busy. Rename the selection when the current job has finished."
                    .into(),
            );
            return;
        }
        self.canonical_organisation
            .ensure_mode(archivefs_core::dat::rom_organisation::OrganisationMode::RenameInPlace);
        self.canonical_organisation.set_scope(Some(scope));
        self.rename_rule.for_new_scope();
        self.rename_games.auto_preview = true;
        self.go(Route::RenameGames);
    }

    /// Library right-click on a game: the game, or the whole multi-selection
    /// when it is part of one.
    pub(super) fn rename_from_game(&mut self, game: i64) {
        let library = self.library.clone();
        let ids: Vec<i64> = if self.library_selection.contains(game)
            && self.library_selection.ids().nth(1).is_some()
        {
            self.library_selection.ids().collect()
        } else {
            vec![game]
        };
        let picked = ids.iter().filter_map(|id| library.game(*id));
        let games = super::rename_scope::scoped_games(picked);
        if games.is_empty() {
            return;
        }
        self.open_rename_games(OrganisationScope::Games {
            games,
            hidden_by_filter: 0,
        });
    }

    /// Library right-click on a platform header.
    pub(super) fn rename_from_platform(&mut self, platform: &str) {
        let names: BTreeSet<String> = [platform.to_string()].into();
        let scope = super::rename_scope::platform_scope(&self.library, &names);
        self.open_rename_games(scope);
    }

    /// The right-click menu of a Library game row/card.
    pub(super) fn rename_game_menu(&mut self, response: &egui::Response, game: i64) {
        let mut chosen = false;
        let mut favourite = false;
        let mut go = None;
        let mut force_rescan = false;
        let can_rescan = !self.library_scan_running();
        // Same one-step toggle as the star; not offered while picking games
        // for artwork (owner decision 2026-11-15).
        let can_favourite = self.collections.ready() && !self.batch_selecting;
        let is_favourite = self.collections.is_favourite(game);
        let listed = self.library.game(game).is_some();
        response.context_menu(|ui| {
            if can_favourite {
                let text = if is_favourite {
                    "Remove from Favourites"
                } else {
                    "Add to Favourites"
                };
                if ui.button(text).clicked() {
                    favourite = true;
                    ui.close();
                }
            }
            // The game is already chosen: go straight to its cheats, patches
            // and enhancements, no picking it again.
            if ui
                .button("Cheats & Mods")
                .on_hover_text("Cheats, patches and enhancements for this game")
                .clicked()
            {
                go = Some(Route::Task {
                    section: Section::Mods,
                    game,
                });
                ui.close();
            }
            // A card shown before the library is read cannot be renamed yet.
            if ui
                .add_enabled(listed, egui::Button::new("Rename\u{2026}"))
                .on_disabled_hover_text(super::library::APPLY_AFTER_LOADING)
                .clicked()
            {
                chosen = true;
                ui.close();
            }
            if !listed {
                ui.small(super::library::APPLY_AFTER_LOADING);
            }
            if ui
                .add_enabled(listed && can_rescan, egui::Button::new("Force rescan"))
                .on_hover_text("Reads this game again although its file is the same. For a game that is listed wrongly.")
                .on_disabled_hover_text("Another scan is running, or the library is still loading")
                .clicked()
            {
                force_rescan = true;
                ui.close();
            }
        });
        if force_rescan {
            self.force_rescan_game(game);
        }
        if favourite {
            let library = self.library.clone();
            self.collections.toggle_favourite(game, &library);
        }
        if let Some(route) = go {
            self.go(route);
        }
        if chosen {
            self.rename_from_game(game);
        }
    }

    /// The right-click menu of a Library platform header.
    pub(super) fn rename_platform_menu(&mut self, response: &egui::Response, platform: &str) {
        let mut chosen = false;
        response.context_menu(|ui| {
            if ui
                .button(format!("Rename {platform} games\u{2026}"))
                .clicked()
            {
                chosen = true;
                ui.close();
            }
        });
        if chosen {
            self.rename_from_platform(platform);
        }
    }
}

#[cfg(test)]
#[path = "rename_games_tests.rs"]
mod tests;

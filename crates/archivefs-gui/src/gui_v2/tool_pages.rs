//! Dispatch for the native Blue pages of former legacy-only tools (Batch 10).
//! Each tool owns its module; this only routes to it and holds their state.

use eframe::egui;

use super::App;
use super::routes::{Route, ToolPage};

mod arcade_shelf;
mod openrct2;
pub(in crate::gui_v2) mod rpcs3_installed;
mod vita3k_titles;

#[derive(Default)]
pub(super) struct ToolPagesState {
    pub host_diagnostics: super::host_diagnostics::State,
    pub homebrew_browser: super::homebrew_browser::State,
    pub patch_package_preview: super::patch_package_preview::State,
    pub profile_settings_preview: super::profile_settings_preview::State,
    pub whdload_option_preview: super::whdload_option_preview::State,
    pub optical_compare: super::optical_compare::State,
    pub source_impact: super::source_impact::State,
    pub needs_attention: super::needs_attention_page::NeedsAttentionState,
    pub broken_links: super::doctor_links::State,
    pub mounts: super::mounts_page::MountsState,
    pub media_sets: super::media_sets_tool::MediaSetsToolState,
    pub library_views: super::library_views_page::State,
    pub view_history: super::view_history_page::ViewHistoryState,
    pub platform_aliases: super::platform_aliases_page::PlatformAliasesState,
    pub database: super::database_status_page::DatabaseStatusState,
    pub scan_history: super::scan_history::ScanHistoryState,
    pub save_continuity: super::save_continuity_page::State,
    pub played_filter: super::played_page::Filter,
    pub alternative_provider_preview: super::alternative_provider_preview::State,
    pub netplay: super::netplay_preview::State,
    pub cheat_extras: super::cheat_extras_page::CheatExtrasState,
    pub arcade_shelf: arcade_shelf::State,
    pub vita3k_titles: vita3k_titles::State,
    pub rpcs3_installed: rpcs3_installed::State,
    pub openrct2: openrct2::State,
    #[cfg(target_os = "linux")]
    pub relocation: super::relocation_page::State,
    pub memory_cards: super::memory_cards::State,
    pub save_manager: Box<super::save_manager::State>,
    pub save_editor: super::save_editor::State,
    pub hex_workshop: super::hex_workshop::State,
    pub game_recovery: super::game_recovery::State,
    pub unknown_games: super::unknown_identify::State,
    pub unknown_games_inventory: super::unknown_identify::InventoryCache,
}

impl ToolPagesState {
    pub(super) fn live() -> Self {
        Self {
            needs_attention: super::needs_attention_page::NeedsAttentionState::live(),
            broken_links: super::doctor_links::State::live(),
            mounts: super::mounts_page::MountsState::live(),
            media_sets: Default::default(),
            library_views: Default::default(),
            view_history: Default::default(),
            platform_aliases: super::platform_aliases_page::PlatformAliasesState::live(),
            database: super::database_status_page::DatabaseStatusState::live(),
            scan_history: super::scan_history::ScanHistoryState::live(),
            save_continuity: super::save_continuity_page::State::live(),
            played_filter: Default::default(),
            alternative_provider_preview: Default::default(),
            netplay: Default::default(),
            cheat_extras: Default::default(),
            arcade_shelf: Default::default(),
            vita3k_titles: Default::default(),
            rpcs3_installed: Default::default(),
            openrct2: Default::default(),
            #[cfg(target_os = "linux")]
            relocation: Default::default(),
            memory_cards: Default::default(),
            save_manager: Default::default(),
            save_editor: Default::default(),
            hex_workshop: Default::default(),
            game_recovery: Default::default(),
            unknown_games: Default::default(),
            unknown_games_inventory: Default::default(),
            host_diagnostics: Default::default(),
            homebrew_browser: Default::default(),
            patch_package_preview: Default::default(),
            profile_settings_preview: Default::default(),
            whdload_option_preview: Default::default(),
            optical_compare: Default::default(),
            source_impact: super::source_impact::State::live(),
        }
    }
}

impl App {
    pub(super) fn tool_page(&mut self, ui: &mut egui::Ui, tool: ToolPage) {
        if tool.follows_game() {
            self.game_context_strip(ui);
        }
        match tool {
            ToolPage::HostDiagnostics => {
                super::host_diagnostics::show(ui, &mut self.tools.host_diagnostics)
            }
            ToolPage::NetplayPreview => super::netplay_preview::show(ui, &mut self.tools.netplay),
            ToolPage::HomebrewBrowser => self.homebrew_page(ui),
            ToolPage::AlternativeProviders => super::alternative_provider_preview::show(
                ui,
                &mut self.tools.alternative_provider_preview,
            ),
            ToolPage::PatchPackagePreview => {
                super::patch_package_preview::show(ui, &mut self.tools.patch_package_preview)
            }
            ToolPage::ProfileSettings => {
                super::profile_settings_preview::show(ui, &mut self.tools.profile_settings_preview)
            }
            ToolPage::Graphics => self.graphics_page(ui),
            ToolPage::WhdloadOptions => {
                super::whdload_option_preview::show(ui, &mut self.tools.whdload_option_preview)
            }
            ToolPage::OpticalCompare => {
                super::optical_compare::show(ui, &mut self.tools.optical_compare)
            }
            ToolPage::SourceImpact => super::source_impact::show(ui, &mut self.tools.source_impact),
            ToolPage::NeedsAttention => {
                self.tools.needs_attention.poll(ui.ctx());
                if let Some(route) =
                    super::needs_attention_page::show(ui, &mut self.tools.needs_attention)
                {
                    self.go(route);
                }
            }
            ToolPage::MediaSets => self.media_sets_tool_page(ui),
            ToolPage::CheatExtras => {
                super::cheat_extras_page::show(ui, &mut self.tools.cheat_extras);
            }
            ToolPage::SaveContinuity => {
                super::save_continuity_page::show(ui, &mut self.tools.save_continuity)
            }
            ToolPage::DatabaseStatus => {
                use super::database_status_page::{Request, show};
                let app_scan =
                    self.load_job.is_some() || self.tools.homebrew_browser.changing_library();
                let state = &mut self.tools.database;
                state.poll(ui.ctx());
                // The app's own scan finished: show the new status.
                if state.saw_app_scan && !app_scan {
                    state.refresh(ui.ctx());
                }
                state.saw_app_scan = app_scan;
                let request = show(ui, state, app_scan);
                // Read-only history of saved runs, with Blue's own scan as
                // Activity tracks it. Starts, queues and cancels nothing new.
                let upgrading = state.upgrading();
                let scan_job = super::scan_history::session_scan_job(&self.activity, self.scan_job);
                super::scan_history::show(ui, &mut self.tools.scan_history, scan_job, upgrading);
                ui.horizontal_wrapped(|ui| self.show_scan_pause(ui, false));
                // Kept until no other load is in flight, so the reload is not lost.
                if self.load_job.is_none()
                    && std::mem::take(&mut self.tools.database.library_changed)
                {
                    self.load(false);
                }
                match request {
                    Some(Request::Scan) => self.confirm_scan = true,
                    Some(Request::OpenActivity) => self.go(super::routes::Route::Section(
                        super::routes::Section::Activity,
                    )),
                    None => {}
                }
            }
            ToolPage::PlatformAliases => {
                let state = &mut self.tools.platform_aliases;
                state.poll(ui.ctx());
                if let Some(action) = super::platform_aliases_page::show(ui, state) {
                    state.start(action, ui.ctx());
                }
            }
            ToolPage::LibraryViews => self.library_views_page(ui),
            ToolPage::GameCollections => self.game_collections_page(ui),
            ToolPage::ArcadeShelf => self.arcade_shelf_page(ui),
            ToolPage::ArcadeGames => {
                let library = &self.library;
                super::mame_collection_health::show_playable(
                    ui,
                    &mut self.organisation.mame_health,
                    || super::one_per_game::arcade_folders(library),
                );
            }
            ToolPage::Vita3kTitles => self.vita3k_titles_page(ui),
            ToolPage::Rpcs3Installed => self.rpcs3_installed_page(ui),
            ToolPage::FolderCheck => self.folder_check_page(ui),
            ToolPage::Relocation => {
                #[cfg(target_os = "linux")]
                super::relocation_page::show(ui, &mut self.tools.relocation);
                #[cfg(not(target_os = "linux"))]
                ui.label("Moving games between library folders is available on Linux only.");
            }
            ToolPage::UnknownGames => self.unknown_games_page(ui),
            ToolPage::OpenRct2 => self.openrct2_page(ui),
            ToolPage::MemoryCards => {
                self.ensure_artwork_index();
                let state = &mut self.tools.memory_cards;
                state.follow(&self.library);
                super::memory_cards::show(ui, state, Some(&mut self.artwork));
            }
            ToolPage::SaveManager => {
                use super::save_manager::{Request, show};
                let wanted = self
                    .active_game
                    .and_then(|id| self.library.game(id).map(|game| (id, game.title.clone())));
                self.ensure_artwork_index();
                let state = &mut self.tools.save_manager;
                state.follow(&self.library);
                if let Some((id, title)) = wanted {
                    state.start_on_game(id, &title);
                }
                match show(ui, state, &mut self.artwork) {
                    Some(Request::OpenGame(id)) => self.go(super::routes::Route::Game(id)),
                    Some(Request::OpenCard(path)) => {
                        self.tools.memory_cards.open(ui.ctx(), path);
                        self.go(super::routes::Route::Tool(ToolPage::MemoryCards));
                    }
                    None => {}
                }
            }
            ToolPage::SaveEditor => super::save_editor::show(ui, &mut self.tools.save_editor),
            ToolPage::RecentlyPlayed => self.recently_played_page(ui),
            ToolPage::ModsPatches => {
                if let Some(route) = super::mods_patches::show(ui) {
                    let route = mods_hub_route(route, self.active_game);
                    self.go(route);
                }
            }
            ToolPage::ResearchCentre => self.research_centre(ui),
            ToolPage::RosettaMuseum => self.rosetta_museum(ui),
            ToolPage::WhatsNew => {
                if let Some(route) = super::whats_new::show(ui) {
                    self.go(route);
                }
            }
            ToolPage::HexWorkshop => super::hex_workshop::show(ui, &mut self.tools.hex_workshop),
            ToolPage::GameRecovery => {
                use super::game_recovery::{Request, Target, show};
                // "Prepare a copy" on a game's card: this page is about it.
                if let Some(game) = self
                    .native_workflows
                    .as_mut()
                    .and_then(|workflows| workflows.recover_game.take())
                    .and_then(|id| self.library.game(id))
                {
                    self.tools
                        .game_recovery
                        .open_for(ui.ctx(), Target::of(game));
                }
                // Walked only when the person asks for the list.
                let library = self.library.clone();
                let eligible = move || {
                    library
                        .games
                        .iter()
                        .filter_map(|game| {
                            let platform =
                                archivefs_core::canonical_platform_for_alias(&game.platform)?;
                            archivefs_core::recovery::bulk_preparation_may_apply(
                                &game.archive.absolute_path,
                                Some(platform),
                            )
                            .then(|| {
                                archivefs_core::recovery::BulkCandidate {
                                    path: game.archive.absolute_path.clone(),
                                    platform_id: platform.to_string(),
                                    title: game.title.clone(),
                                }
                            })
                        })
                        .collect()
                };
                match show(ui, &mut self.tools.game_recovery, &eligible) {
                    Some(Request::OpenLaunch(game)) => self.go(super::routes::Route::Task {
                        section: super::routes::Section::Launch,
                        game,
                    }),
                    Some(Request::OpenGame(game)) => self.go(super::routes::Route::Game(game)),
                    None => {}
                }
            }
            ToolPage::ViewHistory => {
                use super::view_history_page::{Request, show};
                match show(ui, &mut self.tools.view_history) {
                    Some(Request::OpenViews) => {
                        self.go(super::routes::Route::Tool(ToolPage::LibraryViews))
                    }
                    Some(Request::OpenActivity) => self.go(super::routes::Route::Section(
                        super::routes::Section::Activity,
                    )),
                    None => {}
                }
            }
            ToolPage::Mounts => {
                use super::mounts_page::{PageRequest, show};
                self.tools.mounts.poll(ui.ctx());
                match show(ui, &mut self.tools.mounts) {
                    Some(PageRequest::Run(job)) => {
                        self.tools.mounts.spawn(job, ui.ctx());
                    }
                    Some(PageRequest::OpenSources) => {
                        self.go(super::routes::Route::Section(
                            super::routes::Section::Sources,
                        ));
                    }
                    Some(PageRequest::OpenInLibrary(path)) => {
                        let game = self
                            .library
                            .games
                            .iter()
                            .find(|game| game.archive.absolute_path == path)
                            .map(|game| game.archive.id);
                        match game {
                            Some(id) => self.go(super::routes::Route::Game(id)),
                            None => {
                                self.tools.mounts.feedback = Some((
                                    false,
                                    format!(
                                        "{} is not in the game list yet. Scan your game folders, then try again.",
                                        path.display()
                                    ),
                                ));
                            }
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

impl ToolPage {
    /// Tools that work on a game's saves, cheats or options: they show which
    /// game the person came from instead of asking again.
    pub(super) fn follows_game(self) -> bool {
        matches!(
            self,
            Self::SaveManager
                | Self::SaveEditor
                | Self::MemoryCards
                | Self::SaveContinuity
                | Self::WhdloadOptions
                | Self::CheatExtras
                | Self::ModsPatches
                | Self::Graphics
                | Self::GameRecovery
        )
    }
}

/// The hub says "Working on: <game>", so "Improve a game" opens that game's
/// Mods rather than asking for the game again.
fn mods_hub_route(route: super::routes::Route, game: Option<i64>) -> super::routes::Route {
    use super::routes::{Route, Section};
    match (route, game) {
        (Route::Section(Section::Mods), Some(game)) => Route::Task {
            section: Section::Mods,
            game,
        },
        (route, _) => route,
    }
}

impl App {
    /// "Working on: <game>" with a way back to the game and a way to drop it.
    /// Draws nothing when no game has been opened or it left the library.
    pub(super) fn game_context_strip(&mut self, ui: &mut egui::Ui) {
        if let Some(id) = self.working_on_strip(ui, "Open this game") {
            self.go(Route::Game(id));
        }
    }

    /// The strip with the page's own main action; the game when it is pressed.
    pub(super) fn working_on_strip(&mut self, ui: &mut egui::Ui, action: &str) -> Option<i64> {
        let id = self.active_game?;
        let Some(title) = self.library.game(id).map(|game| game.title.clone()) else {
            self.active_game = None;
            return None;
        };
        let mut pressed = false;
        let mut forget = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Working on:").weak());
            ui.label(egui::RichText::new(title).strong());
            pressed = ui.button(action).clicked();
            forget = ui
                .button("Not this game")
                .on_hover_text("Stop carrying this game between pages.")
                .clicked();
        });
        ui.add_space(6.0);
        if forget {
            self.active_game = None;
        }
        pressed.then_some(id)
    }
}

#[cfg(test)]
mod mods_hub_route_tests {
    use super::*;
    use crate::gui_v2::routes::{Route, Section, ToolPage};

    #[test]
    fn improve_a_game_opens_the_game_the_hub_says_it_is_working_on() {
        let mods = Route::Section(Section::Mods);
        assert_eq!(
            mods_hub_route(mods.clone(), Some(7)),
            Route::Task {
                section: Section::Mods,
                game: 7
            }
        );
        assert_eq!(mods_hub_route(mods.clone(), None), mods);
        let other = Route::Tool(ToolPage::HexWorkshop);
        assert_eq!(mods_hub_route(other.clone(), Some(7)), other);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::gui_v2::{Route, all_tools, tests};

    #[test]
    fn promotion_routes_remain_reachable_without_authorizing_mutation() {
        let context = egui::Context::default();
        let mut app = tests::fixture(&context);
        let tools: Vec<_> = all_tools::groups()
            .into_iter()
            .flat_map(|group| group.tools)
            .collect();
        for page in [
            ToolPage::SourceImpact,
            ToolPage::PatchPackagePreview,
            ToolPage::ProfileSettings,
            ToolPage::WhdloadOptions,
            ToolPage::OpticalCompare,
        ] {
            let route = Route::Tool(page);
            assert_eq!(tools.iter().filter(|tool| tool.route == route).count(), 1);
            assert!(ToolPage::ALL.contains(&page));
            assert_eq!(
                tools
                    .iter()
                    .find(|tool| tool.route == route)
                    .unwrap()
                    .safety,
                all_tools::ToolSafety::LookingOnly
            );
            app.go(route.clone());
            let output = tests::frame(&context, &mut app, [1280.0, 900.0]);
            assert_eq!(app.router.current, route);
            assert!(tests::page_reachability::visible_text(
                &output,
                page.title()
            ));
            app.back();
            assert_eq!(app.router.current, Route::Home);
        }
    }
}

//! Paint-only pages: layout, in-memory projections and explicit user intents.
use super::nav_groups::NavIcon;
use super::{
    App,
    activity::Phase,
    artwork::Picture,
    backend::Command,
    imagery::{EmptyArt, empty_state},
    library::{Game, Library, media_kind_label},
    media_sources::{Kind, Source},
    onboarding,
    problems::{Category, Problem, ProblemFilter, Severity},
    romm_library::PresenceFilter,
    routes::{
        FamilyVariant, FeatureFamily, HOME_TASKS, Route, SECTIONS, Section, breadcrumb_labels,
        family_children, family_for_route, family_home,
    },
};
use crate::dat_sources_page::front::DatPagePart;
use crate::ui::{
    components::{StatusTone, page_hero},
    theme,
};
use crate::workflow_status_view::StatusPart;
use eframe::egui::{self, Color32, RichText};

pub(super) fn primary(ui: &mut egui::Ui, text: &str) -> bool {
    ui.add(
        egui::Button::new(RichText::new(text).strong())
            .fill(theme::primary_action_fill(ui))
            .min_size(egui::vec2(180.0, 44.0)),
    )
    .clicked()
}

/// Below this much body height (points) contextual guidance scrolls with the page.
const COMPACT_BODY_HEIGHT: f32 = 260.0;
/// On Game Details: to the lists its system is checked against.
pub(super) const LISTS_FOR_A_GAME: &str = "Catalogues used";
/// Below this window height Game Details keeps Play in the first screen: no
/// page heading, a small cover, and contextual guidance after the page.
pub(super) const SHORT_GAME_WINDOW: f32 = 760.0;
/// A pinned notice can expand its technical details; the page keeps the rest.
const MAX_PINNED_NOTICE_SHARE: f32 = 0.4;
const ALL_TOOLS_SCROLL: &str = "v2_all_tools_scroll";

/// One bounded main-content scroller; sidebar and header are outside it.
pub(super) fn check_scroll(
    ui: &mut egui::Ui,
    platform: Option<&str>,
    content: impl FnOnce(&mut egui::Ui),
) {
    let salt = ("v2_check_scroll", platform);
    let id = ui.make_persistent_id(egui::Id::new(salt));
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false]);
    // This page has buttons, not text inputs. Button focus must not disable paging.
    if ui.input(|i| !i.modifiers.alt && !i.modifiers.ctrl) {
        let previous = egui::scroll_area::State::load(ui.ctx(), id)
            .unwrap_or_default()
            .offset
            .y;
        let maximum = ui
            .ctx()
            .data(|d| d.get_temp::<f32>(id.with("content_height")))
            .map(|height| (height - ui.available_height()).max(0.0))
            .unwrap_or(0.0);
        let page = ui.available_height() * 0.9;
        let target = ui.input(|i| {
            if i.key_pressed(egui::Key::Home) {
                Some(0.0)
            } else if i.key_pressed(egui::Key::End) {
                Some(maximum)
            } else if i.key_pressed(egui::Key::PageDown) {
                Some((previous + page).min(maximum))
            } else if i.key_pressed(egui::Key::PageUp) {
                Some((previous - page).max(0.0))
            } else {
                None
            }
        });
        if let Some(target) = target {
            scroll = scroll.vertical_scroll_offset(target);
        }
    }
    let output = scroll.show(ui, content);
    ui.ctx()
        .data_mut(|d| d.insert_temp(id.with("content_height"), output.content_size.y));
}

pub(super) fn short_window(context: &egui::Context) -> bool {
    context.content_rect().height() < SHORT_GAME_WINDOW
}

/// Game details opened before the game list is read.
const DETAILS_AFTER_LOADING: &str =
    "Loading your game list. This game's details open as soon as it is ready.";

impl App {
    fn romm_library_page(&mut self, ui: &mut egui::Ui) {
        ui.label("Read-only provider browsing. Local EmuWiz evidence is never replaced by RomM metadata.");
        let busy = self.romm_library.operation.is_some();
        let mut refresh = false;
        let mut preview = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Refresh RomM data"))
                .clicked()
            {
                refresh = true;
            }
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(romm_preview_button_label(
                        crate::romm_source::SAMPLE_IMPORT_RECORDS,
                    )),
                )
                .on_hover_text(
                    "Fetches a small sample of games from your RomM server to show what an import would add. Nothing is saved or published.",
                )
                .clicked()
            {
                preview = true;
            }
            if busy {
                ui.label("RomM operation in progress…");
            }
        });
        if refresh {
            self.start_romm_library_operation(
                crate::gui_v2::romm_library::RommLibraryOperation::Refresh,
            );
        }
        if preview {
            self.start_romm_library_operation(
                crate::gui_v2::romm_library::RommLibraryOperation::PreviewImport,
            );
        }
        if let Some(error) = &self.romm_library.operation_error {
            ui.colored_label(theme::warning(ui), error);
        }
        if let Some(summary) = &self.romm_library.last_preview {
            ui.label(format!(
                "Import preview: {} game(s) on {} platform(s) in the sample; nothing was saved or published.",
                summary.records, summary.platforms
            ));
        }
        let Some(snapshot) = self.romm_library.snapshot.as_ref() else {
            ui.label(if self.romm_library.loading {
                "Loading the cached RomM snapshot…"
            } else {
                "No RomM snapshot loaded."
            });
            return;
        };
        ui.label(&snapshot.status);
        if let Some(cache) = &snapshot.cache {
            ui.label(format!(
                "Last refreshed: {} · Cached platforms: {} · Cached games: {}",
                cache.imported_at_unix_seconds,
                cache.platforms.len(),
                cache.records.len()
            ));
        }
        if let Some(delta) = self.romm_library.last_delta {
            ui.label(format!(
                "Changes since previous refresh: +{} game(s), −{} game(s), {} unchanged; +{} platform(s), −{} platform(s).",
                delta.added_games,
                delta.removed_games,
                delta.unchanged_games,
                delta.added_platforms,
                delta.removed_platforms
            ));
        }
        if snapshot.cache.is_none() {
            ui.colored_label(
                theme::warning(ui),
                "RomM is unavailable, unauthenticated, or has no usable cached library.",
            );
            ui.label("Configure RomM in Sources if needed. Existing local games remain available.");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Search");
            if ui
                .text_edit_singleline(&mut self.romm_library.search)
                .changed()
            {
                self.romm_library.page = 0;
            }
            ui.label("Platform");
            let current = self
                .romm_library
                .platform
                .clone()
                .unwrap_or_else(|| "All platforms".into());
            egui::ComboBox::from_id_salt("romm_platform")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.romm_library.platform.is_none(), "All platforms")
                        .clicked()
                    {
                        self.romm_library.platform = None;
                    }
                    for platform in self.romm_library.platforms() {
                        let value = platform
                            .canonical
                            .clone()
                            .unwrap_or_else(|| platform.slug.clone());
                        if ui
                            .selectable_label(
                                self.romm_library.platform.as_deref() == Some(value.as_str()),
                                &value,
                            )
                            .clicked()
                        {
                            self.romm_library.platform = Some(value);
                        }
                    }
                });
            ui.label("Local state");
            egui::ComboBox::from_id_salt("romm_presence")
                .selected_text(match self.romm_library.presence {
                    PresenceFilter::Any => "Any",
                    PresenceFilter::Present => "Present",
                    PresenceFilter::Missing => "Missing",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.romm_library.presence,
                        PresenceFilter::Any,
                        "Any",
                    );
                    ui.selectable_value(
                        &mut self.romm_library.presence,
                        PresenceFilter::Present,
                        "Present",
                    );
                    ui.selectable_value(
                        &mut self.romm_library.presence,
                        PresenceFilter::Missing,
                        "Missing",
                    );
                });
        });
        let rows = self.romm_library.filtered_games();
        ui.label(format!(
            "{} matching game(s) · deterministic title/id order · showing at most {}",
            rows.len(),
            crate::gui_v2::romm_library::MAX_VISIBLE
        ));
        for row in rows {
            let selected = self.romm_library.selected.as_deref() == Some(row.id.as_str());
            if ui
                .selectable_label(
                    selected,
                    format!("{} · {} · RomM id {}", row.title, row.platform, row.id),
                )
                .clicked()
            {
                self.romm_library.selected = Some(row.id.clone());
            }
            ui.small(format!(
                "RomM slug/name: {} · local: {} · {} file(s) · artwork: {}",
                row.platform_slug,
                row.local_path.as_deref().unwrap_or("unmapped"),
                row.files,
                if row.artwork { "available" } else { "none" }
            ));
        }
        if let Some(record) = self.romm_library.selected_record() {
            ui.separator();
            ui.heading("Selected game");
            ui.label(format!(
                "RomM metadata: {}",
                record.title.as_deref().unwrap_or("(untitled)")
            ));
            ui.label(format!(
                "RomM id {} · platform id {} · slug/name {}",
                record.provider_game_id,
                record.provider_platform_id.as_deref().unwrap_or("-"),
                record.provider_platform_name.as_deref().unwrap_or("-")
            ));
            ui.label(format!(
                "RomM path: {} · file id {} · size {}",
                record.provider_path,
                record.provider_file_id.as_deref().unwrap_or("-"),
                record
                    .file_size_bytes
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ));
            ui.label(format!(
                "Local EmuWiz evidence: {} · local path {}",
                record.verification.label(),
                record
                    .archivefs_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "unmapped".into())
            ));
            ui.label(format!(
                "Provenance: {} · artwork reference: {} · related files: {}",
                record.server_id,
                if record.artwork.is_some() {
                    "present"
                } else {
                    "none"
                },
                record.related_files.len()
            ));
            if record.platform_candidate.is_none() {
                ui.colored_label(
                    theme::warning(ui),
                    "RomM platform is unmapped; native identity is unchanged.",
                );
            }
        }
    }
    pub(super) fn show(&mut self, context: &egui::Context) {
        // A close asked for while a package change or an Undo runs is held and
        // the person asked. Here, on the path every frame takes (eframe and
        // tests alike), so the tests reach the real guard.
        self.hold_exit_during_apt(context);
        self.hold_exit_during_undo(context);
        self.recording_integrity.retain_route(&self.router.current);
        self.game_enhancements.retain_route(&self.router.current);
        super::frame_watch::checkpoint("shell: exit holds and route retain");
        // Presentation only: a no-op unless the Simple v1 preference changed.
        if self.simple.apply_zoom_shortcuts(context) {
            self.preferences_dirty = Some(std::time::Instant::now());
        }
        self.simple.sync_style(context);
        // Database status's upgrade may finish while another page is shown.
        self.tools.database.settle(context);
        super::frame_watch::checkpoint("shell: database settle");
        self.poll_library_upgrade(context);
        super::frame_watch::checkpoint("shell: library upgrade poll");
        // The saved emulator-maintenance schedule, whichever page is open (on
        // the one path every frame takes, so tests reach it too).
        self.tick_emulator_maintenance(context);
        super::frame_watch::checkpoint("shell: emulator maintenance tick");
        // Blue's folder scan and database upgrade write the catalogue; the
        // native Sources page must not start its own writer meanwhile. Set
        // here, on the one path every frame takes (eframe and tests alike).
        if let Some(workflows) = &mut self.native_workflows {
            workflows.app.external_catalogue_writer_busy = self.scan_job.is_some()
                || self.tools.database.upgrading()
                || self.tools.homebrew_browser.changing_library();
        }
        // "Check again" on a game asks for the library to be read again, so a
        // renamed or moved game is looked for at its path in the database.
        // Here, on the path every frame takes (eframe and tests alike).
        // Every request is taken when it is made and kept until the library
        // can be read (`library_reload_due`): one that arrives while another
        // load runs, or while something holds the catalogue, is read later,
        // never used up by a load that was refused.
        let asked = self.native_workflows.as_mut().is_some_and(|workflows| {
            // Evaluate both: each flag is taken once.
            let scanned = workflows.take_scan_finished();
            workflows.take_library_reload() || scanned
        }) | std::mem::take(&mut self.tools.database.library_changed);
        if self.library_reload_due(asked) {
            self.load(false);
        }
        super::frame_watch::checkpoint("shell: library reload check");
        super::simple_shell::prepare_keyboard_reveal(context);
        super::frame_watch::checkpoint("shell: keyboard reveal");
        // Before anything is drawn: a file chosen for a page the person has
        // left is dropped, not handed to the page now showing.
        crate::ui::picker::set_page(context, format!("{:?}", self.router.current));
        if self.show_manual_viewer(context) || self.show_text_guide_viewer(context) {
            return;
        }
        super::frame_watch::checkpoint("shell: manual and guide viewers");
        if self.show_big_picture(context) {
            return;
        }
        self.drive_pad_shell(context);
        super::frame_watch::checkpoint("shell: controller shell");
        crate::ui::picker::show(context);
        super::frame_watch::checkpoint("shell: file picker");
        // Escape and Alt+Left, after the viewers, Big Picture and the
        // controller keyboard above have had their keys.
        self.apply_back_keys(context);
        super::frame_watch::checkpoint("shell: back keys");
        if context.input(|input| input.modifiers.alt && input.key_pressed(egui::Key::Home)) {
            self.go(Route::Home);
        }
        let metrics = super::simple_shell::shell_metrics(
            context.content_rect().width(),
            context.content_rect().height(),
        );
        let mut status_bar = egui::TopBottomPanel::bottom("v2_activity_bar");
        if self.simple.simple_navigation() {
            status_bar = status_bar
                .min_height(metrics.status)
                .frame(super::simple_shell::status_frame());
        }
        status_bar.show(context, |ui| {
            // One row while it fits: summary, the running job, then the
            // actions. It wraps to a second row only in a narrow window, so
            // the page body keeps the height.
            ui.horizontal_wrapped(|ui| {
                let running = self.activity.running();
                let queued = self.activity.queued();
                // A clean-up is what the person waits for: named before any
                // background job (Activity lists those too).
                let cleaning_up = super::library_cleanup_ui::work_line();
                if let Some(line) = cleaning_up {
                    super::busy_symbol::show(ui);
                    ui.label(line);
                    context.request_repaint_after(std::time::Duration::from_millis(500));
                } else if running == 0 && queued == 0 {
                    let note = self
                        .native_workflows
                        .as_ref()
                        .and_then(|workflows| workflows.cancelled_note());
                    if let Some(note) = note {
                        ui.label(note);
                        context.request_repaint_after(std::time::Duration::from_secs(31));
                    } else if let Some(line) = self.unlisted_work().into_iter().next() {
                        // Moves, an Undo, a rename preview, another change to
                        // the library or the collection count are running:
                        // never "Ready" then. Activity reads the same list.
                        super::busy_symbol::show(ui);
                        ui.label(line);
                        context.request_repaint_after(std::time::Duration::from_millis(500));
                    } else {
                        ui.label("Ready · browsing does not change your game files");
                    }
                } else {
                    if running > 0 {
                        super::busy_symbol::show(ui);
                    }
                    let jobs = |n: usize| if n == 1 { "job" } else { "jobs" };
                    ui.label(match (running, queued) {
                        (0, _) => format!("{queued} {} waiting", jobs(queued)),
                        (_, 0) => format!("{running} {} running", jobs(running)),
                        _ => format!("{running} {} running, {queued} waiting", jobs(running)),
                    });
                }
                // The running job's own title, progress and Cancel only fit
                // beside the summary in a wide window. In a narrow one they
                // would wrap the bar to three rows and crush the page, and the
                // same job is on Activity (View Activity).
                let mut job_card_shown = false;
                if cleaning_up.is_none()
                    && ui.available_width() >= 560.0
                    && let Some(job) = self
                        .activity
                        .jobs
                        .values()
                        .rev()
                        .find(|job| job.phase == Phase::Running)
                {
                    job_card_shown = true;
                    if super::job_card::show_inline(ui, job).cancel {
                        job.request_cancel();
                    }
                }
                // Pause for a running scan; a paused scan's line and Resume.
                self.show_scan_pause(ui, job_card_shown);
                let failed = self.activity.failed();
                if failed > 0
                    && ui
                        .button(format!(
                            "{failed} {} attention",
                            if failed == 1 {
                                "job needs"
                            } else {
                                "jobs need"
                            }
                        ))
                        .clicked()
                {
                    self.activity_attention_only = true;
                    self.go(Route::Section(Section::Activity));
                }
                if ui.button("View Activity").clicked() {
                    self.activity_attention_only = false;
                    self.go(Route::Section(Section::Activity));
                }
            });
        });
        super::frame_watch::checkpoint("shell: status bar and what precedes");
        // Just above the status bar, on every page except the finder's own:
        // a running (or closing) Cheat Finder session is never hidden.
        self.cheat_finder_banner(context);
        super::frame_watch::checkpoint("shell: cheat finder banner");
        // Classic: the header spans the window. Simple: the sidebar runs the
        // full height and the header starts beside it, so it is added first.
        if !self.simple.simple_navigation() {
            self.app_chrome(context);
        }
        let sidebar_width = if context.content_rect().width() < 900.0 {
            178.0
        } else {
            230.0
        };
        if self.simple.simple_navigation() {
            // Eight destinations over the same routes; All Tools (in the
            // header and the Tools row) lists every location.
            let width = metrics.sidebar;
            let mut chosen = None;
            // The bundled badge, through the existing off-thread loader.
            let mascot = self.imagery.mascot(context).cloned();
            egui::SidePanel::left("v2_simple_navigation")
                .exact_width(width)
                .resizable(false)
                .frame(super::simple_shell::sidebar_frame(metrics.rail))
                .show(context, |ui| {
                    chosen = super::nav_groups::show_grouped_sidebar(
                        ui,
                        &self.router.current,
                        mascot.as_ref(),
                        self.simple.all_tools_open(),
                        metrics.rail,
                        &mut self.simple.nav,
                    );
                });
            self.app_chrome(context);
            match chosen {
                Some(super::nav_groups::NavChoice::Open(route)) => {
                    self.go_from_sidebar(route, context)
                }
                Some(super::nav_groups::NavChoice::OpenTools) => self.open_all_tools(),
                Some(super::nav_groups::NavChoice::OpenCleanUp) => {
                    super::library_cleanup_ui::open(context)
                }
                None => {}
            }
        } else {
            egui::SidePanel::left("v2_navigation")
                .exact_width(sidebar_width)
                .resizable(false)
                .show(context, |ui| {
                    ui.heading("EmuWiz");
                    ui.label("Your game library");
                    ui.push_id("v2_sidebar_browse_play", |ui| {
                        if ui
                            .add_sized(
                                [ui.available_width(), 40.0],
                                egui::Button::new("Game Library")
                                    .selected(matches!(
                                        self.router.current,
                                        Route::BrowsePlay | Route::BrowsePlayGame(_)
                                    ))
                                    .wrap(),
                            )
                            .clicked()
                        {
                            self.go(Route::BrowsePlay);
                        }
                    });
                    super::simple_shell::show_focus_reveal_scroll(
                        ui,
                        "v2_sidebar_scroll",
                        [true, true],
                        |ui| {
                            // One heading per group, followed by all of its entries;
                            // ungrouped entries keep their position.
                            let mut shown_groups: Vec<&str> = Vec::new();
                            let mut ordered: Vec<Section> = Vec::new();
                            for section in SECTIONS {
                                match section.group() {
                                    None => ordered.push(*section),
                                    Some(group) if !shown_groups.contains(&group) => {
                                        shown_groups.push(group);
                                        ordered.extend(
                                            SECTIONS
                                                .iter()
                                                .copied()
                                                .filter(|other| other.group() == Some(group)),
                                        );
                                    }
                                    Some(_) => {}
                                }
                            }
                            let mut current_group: Option<&str> = None;
                            for section in &ordered {
                                if let Some(group) = section.group()
                                    && current_group != Some(group)
                                {
                                    ui.separator();
                                    ui.strong(group);
                                }
                                current_group = section.group();
                                // Browse & Play has its own button above; it must not also
                                // light up the older Games catalogue entry.
                                let selected = self.router.current.section() == *section
                                    && !matches!(
                                        self.router.current,
                                        Route::BrowsePlay | Route::BrowsePlayGame(_)
                                    );
                                ui.push_id(("v2_sidebar_section", *section), |ui| {
                                    if ui
                                        .add_sized(
                                            [ui.available_width(), 40.0],
                                            egui::Button::new(section.sidebar_title())
                                                .selected(selected)
                                                .wrap(),
                                        )
                                        .clicked()
                                    {
                                        self.go(if *section == Section::Home {
                                            Route::Home
                                        } else {
                                            Route::Section(*section)
                                        });
                                    }
                                });
                            }
                            ui.label("Tab: move focus\nEnter: open\nAlt+Left: back");
                        },
                    );
                });
        }
        super::frame_watch::checkpoint("shell: header and sidebar");
        egui::CentralPanel::default().show(context, |ui| {
            // Organisation's views share the page scroller; each starts at its top.
            let view_changed = self.organisation.view != self.scrolled_organisation_view;
            self.scrolled_organisation_view = self.organisation.view;
            // Going to a page and coming back returns to where the person was
            // (page_memory); only a view change inside one page starts at the top.
            self.reset_page_scroll = false;
            super::page_memory::apply(ui, &self.router.current, view_changed);
            if self.simple.all_tools_open() {
                self.all_tools_page(ui);
                return;
            }
            let health_page = self.organisation.view
                == super::organisation::OrganisationView::MameHealth
                && matches!(
                    self.router.current,
                    Route::Section(Section::Build)
                        | Route::Task {
                            section: Section::Build,
                            ..
                        }
                        | Route::MameWorkflow
                );
            let blue = self.simple.simple_navigation();
            let browse_play = matches!(
                self.router.current,
                Route::BrowsePlay | Route::BrowsePlayGame(_)
            );
            let scrolling_intro = matches!(
                self.router.current,
                Route::Section(
                    Section::Emulators | Section::Sources | Section::Dat | Section::Check
                ) | Route::Tool(_)
                    | Route::Task {
                        section: Section::Launch,
                        ..
                    }
            ) || health_page
                || (blue && !browse_play);
            // These pages own one page scroller. Their introduction must share
            // it: at 1024x600 or large text sizes pinning it consumes the
            // viewport. Blue keeps only the location and any notice pinned, so
            // Back and a failure raised while scrolled down stay in view.
            if blue && scrolling_intro {
                self.simple_breadcrumbs(ui);
                let height = ui.available_height() * MAX_PINNED_NOTICE_SHARE;
                egui::ScrollArea::vertical()
                    .id_salt("v2_page_notices")
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.page_notices(ui));
            } else if !scrolling_intro {
                self.page_intro(ui);
            }
            let route = self.router.current.clone();
            // Health owns read-only guidance; publication tips do not apply.
            // Blue Home shows its tip in the Mr Wiz card instead.
            let blue_home = self.simple.simple_navigation()
                && matches!(route, Route::Home | Route::Section(Section::Home));
            // Blue Game Details says the same beside Play and under Identity.
            let blue_game = self.simple.simple_navigation() && matches!(route, Route::Game(_));
            let guidance = (!health_page && !blue_home && !blue_game)
                .then(|| self.guidance_context(&route))
                .flatten();
            // Keep contextual guidance in the bounded upper interaction area.
            // A virtualised/nested page body can occupy thousands of rows;
            // appending the strip after that body makes it effectively invisible.
            // When the viewport is short (a large scale on a small window)
            // the strip would leave the page almost no body, so it scrolls
            // with the page instead of pinning above it.
            let compact = scrolling_intro
                || (ui.available_height() < COMPACT_BODY_HEIGHT
                    && !matches!(route, Route::BrowsePlay | Route::BrowsePlayGame(_)));
            let mut pinned_guidance = None;
            if self.beginner_hints_enabled
                && let Some(guidance) = guidance
            {
                if compact {
                    pinned_guidance = Some(guidance);
                } else {
                    super::guidance::show(ui, &mut self.guidance, guidance);
                    ui.add_space(theme::SPACE_SM);
                }
            }
            self.show_library_upgrade(ui);
            // A failed library load is shown as a failure, never as a loading
            // spinner or an empty catalogue.
            if super::library_failure::needs_library(&route) {
                // The failure panel replaces the page, so it needs the title
                // the page scroller would otherwise have painted.
                if blue && scrolling_intro && self.library_failure.is_some() && !self.loaded {
                    self.page_header(ui);
                }
                if self.library_failure.is_none() && self.library_repair.takes_over_failure() {
                    // A finished repair reports above the page it gave back.
                    self.show_library_repair(ui, true);
                }
                if self.show_library_failure(ui) {
                    return;
                }
            } else if self.library_repair.takes_over_failure() {
                // Said where the player is, not only on the Library pages.
                // Bounded, so that the page below stays reachable; tall enough
                // that the button is in view at 1280x720.
                let height = ui.available_height() * 0.7;
                egui::ScrollArea::vertical()
                    .id_salt("v2_library_repair_elsewhere")
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.show_library_repair(ui, false));
            }
            if matches!(route, Route::Home | Route::Section(Section::Home)) {
                self.show_library_failure_on_home(ui);
            }
            // Browse & Play is an application layout: the shelf scrolls, the page
            // does not, so the selected game and its Play button stay in view.
            if let Route::BrowsePlay | Route::BrowsePlayGame(_) = route {
                let selected = route.game();
                let minimum = super::browse_play::minimum_body_height(
                    ui.available_width(),
                    selected.is_some(),
                    self.simple.simple_navigation(),
                );
                if ui.available_height() < minimum {
                    // A large size on a small window: keep the application
                    // layout at a usable height and let the page scroll to it,
                    // so Play is reachable instead of cut off.
                    // The shared page scroller, so keyboard focus on a game
                    // card or Play brings it into view like on every page.
                    super::simple_shell::show_page_scroll(ui, Section::Games, false, |ui| {
                        let width = ui.available_width();
                        ui.allocate_ui(egui::vec2(width, minimum), |ui| {
                            self.browse_play(ui, selected)
                        });
                    });
                } else {
                    self.browse_play(ui, selected);
                }
                return;
            }
            super::simple_shell::show_page_scroll(
                ui,
                route.section(),
                self.simple.simple_navigation()
                    && route == Route::Section(Section::OrganisationFamily),
                |ui| {
                    if blue && scrolling_intro {
                        self.page_header(ui);
                    } else if scrolling_intro {
                        self.page_intro(ui);
                    }
                    // Settings leads with its size controls, so there the
                    // strip follows the page rather than preceding it.
                    // Organisation's one primary action must not sit under a
                    // multi-line strip on a short window; the strip follows it.
                    // Museum's title cards need that height for their buttons.
                    let guidance_last =
                        matches!(route, Route::Section(Section::Settings | Section::Build))
                            || (matches!(route, Route::Game(_) | Route::Section(Section::Museum))
                                && short_window(ui.ctx()));
                    if !guidance_last && let Some(guidance) = pinned_guidance.clone() {
                        super::guidance::show(ui, &mut self.guidance, guidance);
                        ui.add_space(theme::SPACE_SM);
                    }
                    match route {
                        Route::Home | Route::Section(Section::Home) => self.home(ui),
                        Route::BrowsePlay => self.browse_play(ui, None),
                        Route::BrowsePlayGame(id) => self.browse_play(ui, Some(id)),
                        Route::MameWorkflow => {
                            // A restored or deep-linked MAME route skips `go`,
                            // so never paint the generic Organise hub under it.
                            if !matches!(
                                self.organisation.view,
                                super::organisation::OrganisationView::MameNormalizer
                                    | super::organisation::OrganisationView::MameHealth
                            ) {
                                self.organisation.view =
                                    super::organisation::OrganisationView::MameNormalizer;
                            }
                            self.organisation_page(ui)
                        }
                        Route::TosecInventory => {
                            let route = self
                                .native_workflows
                                .get_or_insert_with(|| {
                                    Box::new(super::native_workflows::NativeWorkflows::new(
                                        ui.ctx().clone(),
                                    ))
                                })
                                .tosec_inventory
                                .show(ui);
                            if let Some(route) = route {
                                self.go(route);
                            }
                        }
                        Route::Section(Section::Games | Section::Launch) => self.games(ui),
                        Route::Section(Section::Saves) => self.saves_states(ui, None),
                        Route::Section(Section::Emulators) => self.emulator_setup(ui),
                        Route::Section(Section::Firmware) => self.firmware(ui),
                        Route::Section(Section::Sources) => self.sources(ui),
                        Route::Section(Section::Romm) => self.romm_library_page(ui),
                        Route::Section(Section::Dat) => {
                            self.dat_page_for_a_game(ui);
                            self.show_workflow_status(ui, StatusPart::Top);
                            ui.add_space(8.0);
                            self.dat_page_part(ui, DatPagePart::Systems);
                            self.dat_page_part(ui, DatPagePart::Front);
                            self.show_workflow_status(ui, StatusPart::Offers);
                            self.dat_page_part(ui, DatPagePart::List);
                            egui::CollapsingHeader::new("Details")
                                .id_salt("dat-page-details")
                                // Page tests look at what is inside.
                                .default_open(cfg!(test))
                                .show(ui, |ui| {
                                    self.show_workflow_status(ui, StatusPart::Details);
                                    self.dat_sources(ui);
                                    if ui.button("Open TOSEC Collection Inventory").clicked() {
                                        self.go(Route::TosecInventory);
                                    }
                                });
                        }
                        Route::Section(Section::Artwork) => self.artwork_metadata(ui, None),
                        Route::Section(Section::Mods) => self.mods_page(ui, None),
                        Route::CheatFinder(game) => self.cheat_finder(ui, game),
                        Route::Section(Section::Check) => self.check_games(ui, None),
                        Route::QuickRename => self.quick_rename(ui),
                        Route::RenameGames => self.rename_games(ui),
                        Route::PlatformCheck(platform) => self.platform_check(ui, &platform),
                        Route::GameCheck(id) => self.game_dat_check(ui, id),
                        Route::LibraryFiles => self.library_files_page(ui),
                        Route::FolderSystems => self.folder_systems_page(ui),
                        Route::LibraryFolders => self.library_folders_page(ui),
                        Route::Tool(tool) => self.tool_page(ui, tool),
                        Route::Section(Section::Duplicates) => self.duplicates(ui),
                        Route::Section(Section::Storage) => self.storage_page(ui),
                        Route::Section(Section::MultiDisc) => self.multi_disc_page(ui),
                        Route::Section(Section::Problems) => self.problems(ui, None),
                        Route::Section(Section::Build) => self.organisation_page(ui),
                        Route::Section(Section::Converter) => self.converter(ui),
                        Route::Section(Section::Tape) => self.tape_inspector(ui, None),
                        Route::Section(Section::Museum) => self.museum(ui),
                        Route::Section(Section::Setup) => self.setup_doctor(ui),
                        Route::Section(Section::Platforms) => self.platforms(ui),
                        Route::Game(id) => self.game_detail(ui, id),
                        Route::ReviewIdentity(id) => self.review_identity(ui, id),
                        Route::Section(Section::Activity) => self.activities(ui),
                        Route::Section(Section::History)
                        | Route::Task {
                            section: Section::History,
                            ..
                        } => self.history(ui),
                        Route::Section(Section::Settings) => self.settings(ui),
                        Route::Section(Section::Advanced) => self.advanced(ui),
                        // Simple view only: the same location is the Manage
                        // Library hub. All Tools shows the overview below.
                        Route::Section(Section::OrganisationFamily)
                            if self.simple.simple_navigation() =>
                        {
                            if let Some(section) = super::simple_shell::show_manage_library(ui) {
                                self.go(Route::Section(section));
                            }
                        }
                        Route::Section(Section::EmulatorsFamily) => self.emulator_centre(ui),
                        Route::Section(Section::CheatsMods) => self.cheats_centre(ui),
                        Route::Section(
                            section @ (Section::DatVerification
                            | Section::SavesStates
                            | Section::Mame
                            | Section::ArtworkExtras
                            | Section::Conversion
                            | Section::OrganisationFamily
                            | Section::ProblemsRepair
                            | Section::SourcesProviders
                            | Section::HistoryUndo
                            | Section::AdvancedDiagnostics),
                        ) => self.family_page(ui, section),
                        Route::Task {
                            section: Section::Build,
                            ..
                        } => self.organisation_page(ui),
                        Route::Task {
                            section: Section::Mods,
                            game,
                        } => self.mods_page(ui, Some(game)),
                        Route::Task {
                            section: Section::Launch,
                            game,
                        } => self.launch(ui, game),
                        Route::Task {
                            section: Section::Artwork,
                            game,
                        } => self.artwork_metadata(ui, Some(game)),
                        Route::Task {
                            section: Section::Saves,
                            game,
                        } => self.saves_states(ui, Some(game)),
                        Route::Task {
                            section: Section::Check,
                            game,
                        } => self.check_games(ui, Some(game)),
                        Route::Task {
                            section: Section::Problems,
                            game,
                        } => self.problems(ui, Some(game)),
                        Route::Task {
                            section: Section::Advanced,
                            game,
                        } => self.archive_inspector(ui, Some(game)),
                        Route::Task {
                            section: Section::Tape,
                            game,
                        } => self.tape_inspector(ui, Some(game)),
                        Route::Task { section, .. } => self.handoff(ui, section),
                    }
                    if guidance_last && let Some(guidance) = pinned_guidance {
                        ui.add_space(theme::SPACE_SM);
                        super::guidance::show(ui, &mut self.guidance, guidance);
                    }
                    // Contextual guidance stays above this potentially unbounded body.
                },
            );
        });
        super::frame_watch::checkpoint("shell: central panel (page and header)");
        if self.confirm_scan {
            egui::Window::new("Scan your game folders?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(context, |ui| {
                ui.set_max_width(440.0);
                ui.label("This reads your configured game folders and updates EmuWiz's game list. It does not rename, repair or change your original games.");
                ui.label("You can keep browsing while it runs, and pause it at any time: what it has scanned is saved.");
                if primary(ui, "Scan configured folders") { self.confirm_scan = false; self.load(true); }
                if ui.button("Cancel — keep browsing").clicked() { self.confirm_scan = false; }
            });
        }
        self.share_copy_evidence();
        if let Some(kind) = super::cleanup_duplicates_ui::take_wanted(context) {
            super::library_cleanup_ui::close();
            self.duplicate_review.kind = Some(kind);
            self.go(Route::Section(Section::Duplicates));
        }
        if super::library_cleanup_ui::show(context) {
            self.load(false);
        }
        if super::cleanup_folders_ui::show(context) {
            self.load(false);
        }
        if super::cleanup_folders_ui::take_to_games() {
            self.go(Route::BrowsePlay);
        }
        self.text_was_focused = context.text_edit_focused();
    }

    pub(super) fn guidance_context(
        &self,
        route: &Route,
    ) -> Option<super::guidance::GuidanceContext> {
        use super::guidance::{GuidanceContext, GuidancePage};
        let page = match route {
            Route::Home | Route::Section(Section::Home) => GuidancePage::Home,
            // The page explains itself; a tip repeating it would only cost room.
            Route::BrowsePlay | Route::BrowsePlayGame(_) => return None,
            // The publication tip is about Organisation; MAME explains itself.
            Route::MameWorkflow => return None,
            Route::Game(_) | Route::Section(Section::Games) => GuidancePage::Games,
            Route::Section(Section::Sources) => GuidancePage::Sources,
            Route::Section(Section::Launch)
            | Route::Task {
                section: Section::Launch,
                ..
            } => GuidancePage::Launch,
            Route::Section(Section::Problems) => GuidancePage::ProblemsRepair,
            // Identify Games has its own next-step line from Mr Wizzy, and Detect
            // Game Systems is about folders: the catalogue tip fits neither.
            Route::Section(Section::Check) | Route::FolderSystems => return None,
            Route::Section(Section::Setup) => GuidancePage::Setup,
            Route::Section(Section::Activity) => GuidancePage::Activity,
            Route::Section(Section::History)
            | Route::Task {
                section: Section::History,
                ..
            } => GuidancePage::History,
            Route::Section(Section::Saves) => GuidancePage::Saves,
            Route::Section(Section::Converter) => GuidancePage::Converter,
            Route::Section(Section::Artwork) => GuidancePage::Artwork,
            Route::Section(Section::Romm) => GuidancePage::Romm,
            Route::Section(Section::Advanced) => GuidancePage::Advanced,
            Route::Section(Section::Settings) => GuidancePage::Settings,
            Route::Section(Section::Build) => GuidancePage::Organisation,
            // The only script here is about the Enable / disable tab.
            Route::Section(Section::Mods) if !self.mods.activation_open() => return None,
            Route::Section(Section::Mods) => GuidancePage::CheatsMods,
            Route::Section(Section::Museum) => GuidancePage::Museum,
            Route::Section(Section::Tape)
            | Route::Task {
                section: Section::Tape,
                ..
            } => GuidancePage::TapeInspector,
            Route::Task {
                section: Section::Advanced,
                ..
            } => GuidancePage::ArchiveInspector,
            Route::PlatformCheck(_) | Route::GameCheck(_) => GuidancePage::CheckGames,
            Route::LibraryFolders => GuidancePage::Sources,
            Route::LibraryFiles => GuidancePage::ProblemsRepair,
            // It explains what a catalogue is: for a person who has none.
            Route::Section(Section::Dat)
                if !self
                    .native_workflows
                    .as_ref()
                    .is_some_and(|workflows| workflows.has_no_catalogue()) =>
            {
                return None;
            }
            Route::Section(Section::Dat) | Route::QuickRename => GuidancePage::DatManagement,
            Route::RenameGames => return None,
            Route::Section(Section::Firmware) => GuidancePage::BiosFirmware,
            Route::Section(Section::Emulators) => GuidancePage::EmulatorSetup,
            Route::CheatFinder(_) => GuidancePage::CheatFinder,
            // No page-specific guidance: show none rather than an unrelated tip.
            _ => return None,
        };
        let mut context = GuidanceContext::new(page);
        match route {
            Route::Home | Route::Section(Section::Home) => {
                context.evidence.has_games = Some(!self.library.games.is_empty())
            }
            Route::Game(id) | Route::Task { game: id, .. } => {
                if let Some(game) = self.library.game(*id) {
                    super::guidance::add_selected_game(&mut context, game);
                }
            }
            Route::Section(Section::Problems) => {
                if let Some(summary) = &self.problem_summary {
                    context.evidence.problems_actionable = Some(summary.actionable_count());
                    context.evidence.problems_needing_attention = Some(summary.attention_count());
                }
            }
            Route::Section(Section::Activity) => {
                // Work with no job card counts too: the status bar reads the same list.
                context.evidence.jobs_running = Some(self.running_work_count());
            }
            Route::CheatFinder(_) => super::guidance::add_cheat_finder(&mut context),
            _ => {}
        }
        Some(context)
    }

    /// The live VMU screen, offered only while a listener is attached.
    fn vmu_entry(&mut self, ui: &mut egui::Ui) {
        if self.vmu_window.available() && ui.button("Show live VMU screen").clicked() {
            self.vmu_window.open();
        }
    }

    fn saves_states(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        self.vmu_entry(ui);
        let library = self.library_number;
        self.saves_states.take_kept_check(&self.library.games);
        // The kept list's game names, once for each library (it may arrive
        // before the library has loaded; then it had no games to name).
        if self.saves_states.kept_from.is_some()
            && self.library_ready_for_saves()
            && self.saves_states.kept_rows_for != Some(library)
            && let Some(inventory) = &self.saves_states.inventory
        {
            self.saves_states.row_games =
                super::save_centre_rows::confirmed_games(&inventory.records, &self.library.games);
            self.saves_states.kept_rows_for = Some(library);
        }
        // Another library arrived while a check runs: that check stops early
        // and the next frame starts one for the new library.
        if self.saves_states.loading
            && self
                .saves_states
                .matched_library
                .is_some_and(|seen| seen != library)
        {
            self.saves_states.supersede_running_check();
        }
        // A PS2 Save Vault restore or a Save Editor Apply/Undo (their own
        // threads) changes saves like the page's own commands (R6).
        self.saves_states
            .follow_outside_writes(crate::save_writes::status());
        // Names need the game list: a check before it has loaded matched
        // nothing and was done again at once (cold start, 2026-12-23).
        if self.library_ready_for_saves()
            && !self.saves_states.loading
            && ((self.saves_states.inventory.is_none() && self.saves_states.error.is_none())
                || (self.saves_states.kept_from.is_some() && self.saves_states.error.is_none())
                || self.saves_states.wants_recheck()
                // Listed before the library was there: matched again now.
                || self.saves_states.before_library
                || self
                    .saves_states
                    .matched_library
                    .is_some_and(|seen| seen != library))
        {
            self.start_saves_inventory();
        }
        super::saves_states::show(self, ui, game_id);
    }

    fn app_chrome(&mut self, context: &egui::Context) {
        if self.simple.simple_navigation() {
            self.simple_header(context);
            return;
        }
        let route = self.router.current.clone();
        let game_title = route
            .game()
            .and_then(|id| self.library.game(id))
            .map(|game| game.list_title());
        let breadcrumbs = breadcrumb_labels(&route, game_title.as_deref());
        egui::TopBottomPanel::top("v2_app_chrome").show(context, |ui| {
            ui.set_min_height(48.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ui
                    .add_enabled(
                        self.router.can_back(),
                        egui::Button::new("Back").min_size(egui::vec2(76.0, 32.0)),
                    )
                    .on_hover_text("Return to the previous GUI v2 location.")
                    .clicked()
                {
                    self.back();
                }
                if ui
                    .button("Home")
                    .on_hover_text("Return to the GUI v2 home page.")
                    .clicked()
                {
                    self.go(Route::Home);
                }
                ui.separator();
                // The trail may use what the right-hand controls leave, so a
                // long title is cut here rather than pushing Jump to out.
                let button_font = egui::TextStyle::Button.resolve(ui.style());
                let pad = 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x;
                let mut reserve = super::title_fit::text_width(ui, "Jump to…", &button_font) + pad;
                if self.simple.enabled {
                    reserve += super::title_fit::text_width(ui, "Simple view", &button_font) + pad;
                }
                ui.push_id("v2_breadcrumbs", |ui| {
                    ui.horizontal(|ui| {
                        let last_index = breadcrumbs.len().saturating_sub(1);
                        for (index, label) in breadcrumbs.iter().enumerate() {
                            if index > 0 {
                                ui.label("›");
                            }
                            let is_game = index == last_index && route.game().is_some();
                            let font = egui::TextStyle::Body.resolve(ui.style());
                            let budget = if index == last_index {
                                ui.available_width() - reserve - if is_game { pad } else { 0.0 }
                            } else {
                                (ui.available_width() * 0.4).max(120.0)
                            };
                            let shown = super::title_fit::fit(ui, label, &font, budget);
                            if is_game {
                                let response = ui
                                    .button(egui::RichText::new(&shown).strong())
                                    .on_hover_text(format!("{label}\nOpen Game Details."));
                                if response.clicked() {
                                    if let Some(id) = route.game() {
                                        self.go(Route::Game(id));
                                    }
                                }
                            } else if shown != *label {
                                ui.strong(&shown).on_hover_text(label.as_str());
                            } else {
                                ui.strong(label);
                            }
                        }
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Reached only in All Tools; the way back to the short view.
                    if self.simple.enabled
                        && ui
                            .button("Simple view")
                            .on_hover_text("Return to the seven main destinations.")
                            .clicked()
                    {
                        self.simple.all_tools = false;
                    }
                    self.auto_identify
                        .gaming_mode_control(ui, std::time::Instant::now());
                    // Keep the popup inside the window; the list scrolls when it cannot fit.
                    let popup_height = (ui.ctx().content_rect().height() - 90.0).max(120.0);
                    ui.menu_button("Jump to…", |ui| {
                        // egui caps a menu at about half the window; lift that cap, then scroll if needed.
                        ui.set_max_height(popup_height);
                        ui.label("Feature families");
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .min_scrolled_height(200.0)
                            .max_height(popup_height)
                            .show(ui, |ui| {
                                for family in [
                                    FeatureFamily::DatsVerification,
                                    FeatureFamily::CheatsMods,
                                    FeatureFamily::SavesStates,
                                    FeatureFamily::Emulators,
                                    FeatureFamily::Mame,
                                    FeatureFamily::ArtworkExtras,
                                    FeatureFamily::Conversion,
                                    FeatureFamily::Organisation,
                                    FeatureFamily::ProblemsRepair,
                                    FeatureFamily::SourcesProviders,
                                    FeatureFamily::HistoryUndo,
                                    FeatureFamily::AdvancedDiagnostics,
                                ] {
                                    if ui.button(family.label()).clicked() {
                                        self.go(family_home(family));
                                        ui.close();
                                    }
                                }
                            });
                    });
                });
            });
        });
    }

    /// Simple v1 header: a wide search on the left that feeds the existing
    /// library filter, and the outlined All Tools button on the right. Back,
    /// Home and Jump to are not repeated here; the sidebar, the breadcrumb row
    /// and the existing shortcuts (Escape, Alt+Left, Alt+Home) cover them.
    fn simple_header(&mut self, context: &egui::Context) {
        use super::simple_shell::{self, palette};
        let window = context.content_rect();
        let metrics = simple_shell::shell_metrics(window.width(), window.height());
        egui::TopBottomPanel::top("v2_simple_header")
            .exact_height(metrics.header)
            .frame(simple_shell::header_frame())
            .show(context, |ui| {
                ui.horizontal_centered(|ui| {
                    let width = simple_shell::search_width(ui.available_width());
                    let field = egui::Frame::new()
                        .fill(palette::DEEP_BACKGROUND)
                        .stroke(egui::Stroke::new(1.0_f32, palette::BORDER_SUBTLE))
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            let (icon, _) = ui
                                .allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                            simple_shell::paint_search_icon(
                                ui.painter(),
                                icon.center(),
                                palette::SECONDARY_TEXT,
                            );
                            let field = ui.add(
                                egui::TextEdit::singleline(&mut self.filter.search)
                                    .id(egui::Id::new("v2_header_search"))
                                    .hint_text("Search your games or systems…")
                                    .frame(egui::Frame::NONE)
                                    .desired_width(width - 60.0),
                            );
                            super::pad_shell::mark_suggestions(&field);
                            field
                        });
                    let response = field.inner;
                    // Clicking into old text selects it all, so typing replaces it
                    // instead of adding to it; Esc clears the search.
                    if response.gained_focus() && !self.filter.search.is_empty() {
                        let id = response.id;
                        let mut state = egui::widgets::text_edit::TextEditState::load(ui.ctx(), id)
                            .unwrap_or_default();
                        state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(self.filter.search.chars().count()),
                            )));
                        state.store(ui.ctx(), id);
                    }
                    if response.has_focus()
                        && !self.filter.search.is_empty()
                        && ui.input(|input| input.key_pressed(egui::Key::Escape))
                    {
                        self.filter.search.clear();
                        self.change_filter();
                    }
                    if response.changed() {
                        self.change_filter();
                    }
                    if response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                        && !matches!(
                            self.router.current,
                            Route::BrowsePlay | Route::BrowsePlayGame(_)
                        )
                    {
                        // The results live in the existing Browse & Play view.
                        self.go(Route::BrowsePlay);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let open = self.simple.all_tools_open();
                        if simple_shell::all_tools_button(ui, open).clicked() {
                            if open {
                                self.simple.all_tools = false;
                            } else {
                                self.open_all_tools();
                            }
                        }
                        self.auto_identify
                            .gaming_mode_control(ui, std::time::Instant::now());
                    });
                });
            });
    }

    /// The All Tools browser over the current location (Blue view only).
    /// A fresh visit starts at the top; Back keeps its place.
    pub(super) fn open_all_tools(&mut self) {
        self.simple.all_tools = true;
        // A fresh visit starts with an empty tool search and the All filter.
        self.simple.tools.reset();
        self.reset_all_tools_scroll = true;
    }

    fn all_tools_page(&mut self, ui: &mut egui::Ui) {
        if std::mem::take(&mut self.reset_all_tools_scroll) {
            super::simple_shell::reset_scroll(ui, ALL_TOOLS_SCROLL);
        }
        let mut chosen = None;
        super::simple_shell::show_focus_reveal_scroll(ui, ALL_TOOLS_SCROLL, [false, false], |ui| {
            ui.heading(super::all_tools::TITLE);
            ui.label(super::all_tools::PURPOSE);
            ui.add_space(8.0);
            chosen = super::all_tools::show(ui, &mut self.simple.tools);
        });
        if let Some(route) = chosen {
            self.go(route);
        }
    }

    /// Simple v1: the location trail sits under the header on contextual
    /// pages (anything deeper than a top-level destination), with Back.
    fn simple_breadcrumbs(&mut self, ui: &mut egui::Ui) {
        let route = self.router.current.clone();
        // A compact Library has no trail: selecting a game would push the
        // search and cards down under the pointer. Its title row has Back.
        // (At every size: the empty row once kept for it only pushed the
        // games down.)
        if matches!(route, Route::BrowsePlay | Route::BrowsePlayGame(_)) {
            return;
        }
        let game_title = route
            .game()
            .and_then(|id| self.library.game(id))
            .map(|game| game.list_title());
        let mut breadcrumbs =
            super::simple_shell::simple_breadcrumb_labels(&route, game_title.as_deref());
        // One header standard: every sidebar page shows "group / page", not
        // only the contextual ones. Home and the Library keep their own top.
        // Only where there is room: on short windows the extra row would push
        // controls (Settings scale, paged content) out of view.
        if breadcrumbs.len() == 1
            && ui.ctx().content_rect().height() >= 800.0
            && !matches!(
                route,
                Route::BrowsePlay | Route::Home | Route::Section(Section::Home)
            )
            && let Some(entry) = super::nav_groups::ENTRIES
                .iter()
                .find(|entry| entry.route().as_ref() == Some(&route))
            && !matches!(
                entry.group,
                super::nav_groups::NavGroup::Pinned | super::nav_groups::NavGroup::Home
            )
        {
            breadcrumbs.insert(0, entry.group.label().to_string());
        }
        // An opened Identify Games list is one more level of the trail; the
        // page's own name above it goes back to the counts (one way back per
        // level, instead of a second "Back to Identify Games" button).
        let mut list_parent = None;
        if matches!(route, Route::Section(Section::Check))
            && let Some(listed) = self.identify_games.listed
            && !breadcrumbs.is_empty()
        {
            list_parent = Some(breadcrumbs.len() - 1);
            breadcrumbs.push(listed.crumb().to_string());
        }
        if breadcrumbs.len() < 2 {
            // Library: selecting a card adds the trail, which used to push
            // the chips and cards down under the pointer. Keep the row's
            // height reserved so the layout is identical either way.
            if matches!(route, Route::BrowsePlay) && !super::browse_play::library_compact(ui.ctx())
            {
                ui.horizontal(|ui| {
                    ui.label(" ");
                });
                ui.add_space(4.0);
            }
            return;
        }
        ui.push_id("v2_simple_breadcrumbs", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if self.router.can_back()
                    && ui
                        .link("‹ Back")
                        .on_hover_text("Return to the previous location (Alt+Left).")
                        .clicked()
                {
                    self.back();
                }
                let muted = super::simple_shell::palette::SECONDARY_TEXT;
                let body = egui::TextStyle::Body.resolve(ui.style());
                for (index, label) in breadcrumbs.iter().enumerate() {
                    if index > 0 || self.router.can_back() {
                        ui.label(egui::RichText::new("/").color(muted));
                    }
                    let last = index + 1 == breadcrumbs.len();
                    // Parents keep their natural width up to 40% of the row;
                    // the current location takes what remains, then elides.
                    let budget = if last {
                        ui.available_width() - 4.0
                    } else {
                        (ui.available_width() * 0.4).max(120.0)
                    };
                    let shown = super::title_fit::fit(ui, label, &body, budget);
                    if last && route.game().is_some() {
                        if ui
                            .link(egui::RichText::new(&shown).strong())
                            .on_hover_text(format!("{label}\nOpen Game Details."))
                            .clicked()
                            && let Some(id) = route.game()
                        {
                            self.go(Route::Game(id));
                        }
                    } else if last {
                        let response = ui.label(egui::RichText::new(&shown).strong());
                        if shown != *label {
                            response.on_hover_text(label.as_str());
                        }
                    } else if list_parent == Some(index) {
                        let response = ui.link(&shown).on_hover_text("Back to the counts");
                        if response.clicked() {
                            self.identify_games.listed = None;
                        }
                    } else {
                        let response = ui.label(egui::RichText::new(&shown).color(muted));
                        if shown != *label {
                            response.on_hover_text(label.as_str());
                        }
                    }
                }
            });
        });
        ui.add_space(4.0);
    }

    /// The saved interface size, shared by Simple and Classic. Wraps, so
    /// Reset size is never pushed past the edge at large scales.
    fn interface_scale_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let step = super::simple_shell::UI_SCALE_STEP;
            let mut scale = self.simple.ui_scale;
            if ui
                .add_enabled(
                    scale > super::simple_shell::UI_SCALE_MIN,
                    egui::Button::new("Smaller")
                        .min_size(egui::vec2(120.0, crate::ui::page_kit::TARGET)),
                )
                .clicked()
            {
                scale -= step;
            }
            if ui
                .add_enabled(
                    scale < super::simple_shell::UI_SCALE_MAX,
                    egui::Button::new("Larger")
                        .min_size(egui::vec2(120.0, crate::ui::page_kit::TARGET)),
                )
                .clicked()
            {
                scale += step;
            }
            if ui
                .add(
                    egui::Button::new("Reset size")
                        .min_size(egui::vec2(120.0, crate::ui::page_kit::TARGET)),
                )
                .on_hover_text("Ctrl+Plus, Ctrl+Minus and Ctrl+0 change this same saved size.")
                .clicked()
            {
                scale = 1.0;
            }
            if scale != self.simple.ui_scale {
                self.simple.set_ui_scale(scale);
                self.preferences_dirty = Some(std::time::Instant::now());
            }
        });
    }

    fn page_intro(&mut self, ui: &mut egui::Ui) {
        if self.simple.simple_navigation() {
            self.simple_breadcrumbs(ui);
        }
        self.page_header(ui);
        self.page_notices(ui);
    }

    /// Puts the message at the top of the page away. Only the message goes:
    /// what it speaks of (the journal, the interrupted-rename card in Rename
    /// Games, History) is not touched.
    pub(super) fn dismiss_notice(&mut self) {
        self.notice = None;
        self.notice_action = None;
        self.done_notice_page = None;
    }

    fn page_notices(&mut self, ui: &mut egui::Ui) {
        // A finished action is told on the page it came from only: on any
        // other page it is put away (the message only; the journal and
        // History keep their record, and Undo stays in History).
        if let Some(notice) = &self.notice
            && notice.done
            && !done_notice_visible(
                &mut self.done_notice_page,
                &notice.message,
                &self.router.current,
            )
        {
            self.dismiss_notice();
        }
        if let Some(notice) = &self.notice {
            let mut dismiss = false;
            let mut upgrade = false;
            let mut open = None;
            let ready = self.library_upgrade_ready();
            // The one button this notice offers, only while it is the notice
            // the button was made for.
            let action = notice_button(self.notice_action.as_ref(), &notice.message)
                .map(|(label, route)| (label.to_owned(), route.clone()));
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    // One compact row: what it is, what to do, and the way to
                    // put it away. The buttons are in the first line: a long
                    // technical text below must never push them out of reach.
                    // Putting the message away only hides it; the record it
                    // speaks of (the journal) is not touched.
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(if notice.done {
                            "Done"
                        } else {
                            "Needs attention"
                        });
                        if let Some((label, route)) = &action
                            && ui.button(label).clicked()
                        {
                            open = Some(route.clone());
                        }
                        dismiss = ui.button("Dismiss").clicked();
                    });
                    ui.label(&notice.message);
                    // The notice's own words come first; a raw refusal behind
                    // it that is really "upgrade the library" gets its button.
                    let plain = super::error_summary::plain_error(&notice.technical);
                    if plain.needs_upgrade
                        && ui
                            .add_enabled(ready, egui::Button::new("Upgrade library"))
                            .clicked()
                    {
                        upgrade = true;
                    }
                    super::error_summary::details(ui, "notice_technical", &notice.technical);
                });
            if upgrade {
                self.notice = None;
                self.begin_library_upgrade();
            } else if let Some(route) = open {
                self.go(route);
            } else if dismiss {
                self.dismiss_notice();
            }
        }
        // Never on the pages where renaming is done, nor on History, which
        // holds the entry itself.
        if !matches!(
            self.router.current,
            Route::RenameGames
                | Route::QuickRename
                | Route::Section(Section::Build | Section::History)
        ) && self.repair_notes.show_notice(ui)
        {
            self.go(Route::Section(Section::History));
        }
        if let Some(status) = self.handoff_status.clone() {
            let mut dismiss = false;
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Separate window");
                ui.label(status);
                dismiss = ui.button("Dismiss").clicked();
            });
            if dismiss {
                self.handoff_status = None;
            }
        }
    }

    fn page_header(&mut self, ui: &mut egui::Ui) {
        // Blue Home paints its own welcome title.
        if self.simple.simple_navigation()
            && matches!(
                self.router.current,
                Route::Home | Route::Section(Section::Home)
            )
        {
            return;
        }
        // Save Centre, Rename Games and the Museum paint their own header, so
        // the generic title and tip would only repeat it.
        if self.simple.simple_navigation()
            && matches!(
                self.router.current,
                Route::Section(Section::Saves)
                    | Route::Tool(super::routes::ToolPage::MemoryCards)
                    | Route::Tool(super::routes::ToolPage::SaveEditor)
                    | Route::RenameGames
                    | Route::Tool(super::routes::ToolPage::RosettaMuseum)
            )
        {
            return;
        }
        if self.simple.simple_navigation()
            && self.router.current == Route::Section(Section::OrganisationFamily)
        {
            ui.heading(super::simple_shell::MANAGE_TITLE);
            ui.label(super::simple_shell::MANAGE_PURPOSE);
            ui.add_space(8.0);
            return;
        }
        // The breadcrumb and hero already name the game; on a short window
        // this heading would cost the first screen its Play button.
        if matches!(self.router.current, Route::Game(_))
            && self.simple.simple_navigation()
            && short_window(ui.ctx())
        {
            return;
        }
        // Emulators takes the hero in place of the heading. DAT Catalogues does
        // not: with a hero its first catalogue row would leave a 1280x720 window.
        if self.simple.simple_navigation()
            && self.router.current == Route::Section(Section::EmulatorsFamily)
        {
            super::hero_panel::page_hero(
                ui,
                super::hero_panel::PageHero::Emulators,
                FeatureFamily::Emulators.label(),
                FeatureFamily::Emulators.purpose(),
            );
            return;
        }
        // Cheats Centre draws its own page-kit header; the old "Cheats & Mods"
        // family title stays for the jump-to list and search.
        if self.router.current == Route::Section(Section::CheatsMods) {
            return;
        }
        // These pages draw their own page-kit header with the sidebar name.
        if matches!(
            self.router.current,
            Route::FolderSystems | Route::LibraryFolders
        ) || (self.router.current == Route::Section(Section::Check)
            && self.check_platform.is_none())
        {
            return;
        }
        let family = family_for_route(&self.router.current);
        let title = match &self.router.current {
            Route::BrowsePlay | Route::BrowsePlayGame(_) => "Game Library",
            // The title is the first thing in the page body (and in the
            // breadcrumb); repeating it as the page heading made it appear twice.
            Route::Game(id) => self
                .library
                .game(*id)
                .map(|_| "Game Details")
                .unwrap_or("Game no longer listed"),
            Route::Task { game: id, .. } => self
                .library
                .game(*id)
                .map(|game| game.title.as_str())
                .unwrap_or("Game no longer listed"),
            Route::Tool(tool) => tool.title(),
            route if super::routes::sidebar_name(route).is_some() => {
                super::routes::sidebar_name(route).unwrap_or_default()
            }
            _ => family
                .filter(|family| family_home(*family).section() == self.router.current.section())
                .map(FeatureFamily::label)
                .unwrap_or_else(|| self.router.current.section().title()),
        };
        if matches!(
            self.router.current,
            Route::BrowsePlay | Route::BrowsePlayGame(_)
        ) && self.simple.simple_navigation()
        {
            // The Library's quick actions sit on the title row: no extra
            // height, and the same row whether or not a game is selected.
            let mut chosen = None;
            let back =
                matches!(self.router.current, Route::BrowsePlayGame(_)) && self.router.can_back();
            let mut go_back = false;
            ui.horizontal_wrapped(|ui| {
                ui.heading(title);
                if back {
                    go_back = ui
                        .link("\u{2039} Back")
                        .on_hover_text("Return to the previous location (Alt+Left).")
                        .clicked();
                }
                ui.add_space(16.0);
                chosen = super::quick_actions::title_row_actions(ui);
            });
            if go_back {
                self.back();
                return;
            }
            if let Some(target) = chosen {
                if target == super::quick_actions::QuickTarget::CleanUp {
                    super::library_cleanup_ui::open(ui.ctx());
                } else if target == super::quick_actions::QuickTarget::VerifyGames {
                    self.open_verify_games();
                } else if target == super::quick_actions::QuickTarget::SurpriseMe {
                    self.open_surprise_me();
                } else {
                    self.quick_target(target);
                }
            }
        } else {
            ui.heading(title);
        }
        if matches!(
            self.router.current,
            Route::BrowsePlay | Route::BrowsePlayGame(_)
        ) {
            // The Library says nothing under its title: the games, not a
            // sentence, are what belongs in the top third of the window.
        } else if self.router.current == Route::Section(Section::Dat) {
            // The status below says it, and this height is the catalogues'.
        } else if let Route::Tool(tool) = &self.router.current {
            ui.label(tool.purpose());
        } else if matches!(self.router.current, Route::GameCheck(_)) {
            ui.label("Check just this game against a trusted catalogue. You see a preview first.");
        } else if matches!(self.router.current, Route::ReviewIdentity(_)) {
            ui.label("See how this game was identified and what you can do next.");
        } else if let Route::Task { section, .. } = &self.router.current {
            // A task page (Mods & Patches for one game, ...) says what the task
            // is; the game's own details page has the readiness line below.
            ui.label(section.purpose());
        } else if self.router.current.game().is_some() {
            ui.label("Your game's information, readiness and next actions, in one place.");
        } else if let Some(family) = family {
            if family_home(family).section() == self.router.current.section() {
                // One concise description; the body must not repeat it.
                ui.label(family.purpose());
            } else {
                ui.label(self.router.current.section().purpose());
            }
        } else {
            ui.label(self.router.current.section().purpose());
        }
        ui.separator();
    }

    fn family_page(&mut self, ui: &mut egui::Ui, section: Section) {
        let Some(family) = family_for_route(&Route::Section(section)) else {
            return;
        };
        if family == FeatureFamily::SourcesProviders {
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    ui.ctx().clone(),
                ))
            });
            if let Some(route) = workflows.show_sources_providers_overview(ui) {
                self.go(route);
            }
            return;
        }
        // Title and purpose come from the page header; only the shortcut note
        // is specific to this body.
        ui.label("These are shortcuts to existing workflows; opening a shortcut does not change your files.");
        ui.add_space(theme::SPACE_SM);
        for action in family_children(family) {
            let variant = match action.variant {
                FamilyVariant::Normal => "",
                FamilyVariant::Easy => " · Easy",
                FamilyVariant::Advanced => " · Advanced",
            };
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.push_id(("v2_family_action", family, action.id), |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.heading(format!("{}{}", action.label, variant));
                    ui.label(action.description);
                    if ui.button(format!("Open {}", action.label)).clicked() {
                        self.go(action.route.clone());
                    }
                });
            });
        }
    }

    fn setup_doctor(&mut self, ui: &mut egui::Ui) {
        // First, so its status and next step are visible without scrolling.
        self.doctor_launch_check(ui);
        self.folder_check_cards(ui);
        self.doctor_storage_card(ui);
        self.doctor_links_card(ui);
        // A summary that arrived since the last frame goes to the clipboard once.
        if let Some(summary) = self.setup_actions.summary.take() {
            ui.ctx().copy_text(summary);
            self.setup_actions.summary_copied = true;
        }
        let action = onboarding::show(
            ui,
            self.environment.as_ref(),
            &self.library,
            self.welcome_dismissed,
            self.doctor_platform.as_deref(),
            &mut self.imagery,
            &self.setup_actions,
        );
        self.handle_onboarding_action(ui.ctx(), action);
        if let Some(confirm) = self.setup_actions.confirm.clone() {
            match onboarding::confirm_dialog(ui.ctx(), &confirm) {
                Some(true) => {
                    self.setup_actions.confirm = None;
                    self.setup_actions.feedback = None;
                    let (title, command) = match &confirm {
                        onboarding::SetupConfirm::StarterConfig(path) => (
                            "Creating a starter configuration",
                            Command::CreateStarterConfig {
                                expected: path.clone(),
                            },
                        ),
                        onboarding::SetupConfirm::MountRoot(path) => (
                            "Creating the mount folder",
                            Command::CreateMountRoot {
                                expected: path.clone(),
                            },
                        ),
                    };
                    let id = self
                        .activity
                        .queue(title, Route::Section(Section::Setup), false);
                    self.setup_actions.job = Some(id);
                    self.send(id, command);
                }
                Some(false) => self.setup_actions.confirm = None,
                None => {}
            }
        }
    }

    /// The selected game's launch check: read-only, from the readiness
    /// answer Blue already holds. Its one button opens an existing screen.
    fn doctor_launch_check(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        // A game chosen here runs the same quick readiness check as selecting
        // it in the Library (no whole-file checksum). Otherwise the card
        // follows the game last opened in Browse & Play, read-only.
        let on_screen = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.selected_game_on_screen())
            .map(|(id, _)| id);
        let picked = self
            .doctor_picker
            .current(on_screen)
            .and_then(|id| library.game(id))
            .cloned();
        // A game whose catalogue results are still being read gets no check
        // yet: the card says Checking until they are in.
        let summary = if let Some(game) = &picked {
            if game.checks_pending {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(200));
                None
            } else {
                let id = game.archive.id;
                let path = &game.archive.absolute_path;
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(
                        ui.ctx().clone(),
                    ))
                });
                workflows.note_catalogue_row(&game.archive);
                workflows.note_verified_system(game, game.dat_exact.is_some());
                let (summary, _) = workflows.readiness_projection(
                    ui.ctx(),
                    id,
                    path,
                    game.archive.identity_report.as_ref(),
                    game.dat_exact.is_some(),
                    false,
                    &mut self.activity,
                );
                // Only this game's own answer is ever shown.
                (workflows.selected_game_on_screen().as_ref() == Some(&(id, path.clone())))
                    .then_some((id, summary))
            }
        } else {
            self.native_workflows
                .as_ref()
                .and_then(|workflows| workflows.selected_game_on_screen())
                .filter(|(id, path)| {
                    library.game(*id).is_some_and(|game| {
                        game.archive.absolute_path == *path && !game.checks_pending
                    })
                })
                .and_then(|(id, path)| {
                    self.native_workflows
                        .as_ref()
                        .and_then(|workflows| workflows.readiness_summary(id, &path))
                        .map(|summary| (id, summary))
                })
        };
        if let Some((id, summary)) = &summary
            && let Some(game) = library.game(*id)
            && let Some(view) = self
                .native_workflows
                .as_ref()
                .map(|w| w.compact_of(summary))
        {
            self.note_checked_readiness(game, &view);
        }
        let diagnosis = match (&picked, &summary) {
            (Some(_), None) => super::doctor_launch_check::checking(),
            _ => super::doctor_launch_check::diagnose(summary.as_ref().map(|(_, summary)| summary)),
        };
        if diagnosis.verdict == super::doctor_launch_check::Verdict::Checking {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        let shown = summary.as_ref().map(|(id, _)| *id);
        let title = shown
            .and_then(|id| library.game(id))
            .or(picked.as_ref())
            .map(|game| game.title.clone());
        let pressed = super::doctor_launch_check::show(
            ui,
            title.as_deref(),
            &diagnosis,
            &mut self.doctor_picker.query,
        );
        if let Some(id) =
            super::doctor_launch_check::show_matches(ui, &self.doctor_picker.query, &library.games)
        {
            self.doctor_picker.pick(id);
            ui.ctx().request_repaint();
        }
        ui.add_space(theme::SPACE_SM);
        if let (Some(action), Some(id)) = (pressed, shown)
            && let Some(route) = super::doctor_launch_check::route(action, id)
        {
            self.go(route);
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        // A choice for RetroArch settings from a game, when one is open.
        self.waiting_settings.show(ui);
        if self.simple.simple_navigation() {
            self.home_blue(ui);
            return;
        }
        self.home_hero(ui);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(theme::card_title("Game Library"));
            ui.label("A simple game-first view for platforms, artwork and launching.");
            if primary(ui, "Game Library") {
                self.go(Route::BrowsePlay);
            }
        });
        ui.add_space(theme::SPACE_SM);
        if self.loaded && self.library.games.is_empty() {
            if empty_state(
                ui,
                &mut self.imagery,
                EmptyArt::Mascot,
                "Let's find your games",
                "No games are listed yet. Choose the folder your games are in: EmuWiz adds it, looks through it, and then you can see which system each folder is for.",
                Some("Add my games"),
            ) {
                self.quick_target(super::quick_actions::QuickTarget::AddFolder);
            }
        } else if self.loaded {
            self.home_systems(ui);
            self.home_showcase(ui);
            ui.add_space(theme::SPACE_SM);
            ui.label(theme::section_title("Things you can do"));
        }
        for (section, title, purpose, action) in HOME_TASKS {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width(ui.available_width()); ui.label(theme::card_title(*title)); ui.label(*purpose);
                if primary(ui, action) { self.go(Route::Section(*section)); }
                ui.label(match section { Section::Games | Section::Launch | Section::Mods => "Next: choose a platform or game.", _ => "Next: review setup and continue in the existing workflow. Nothing changes by opening it." });
            });
        }
    }

    pub(super) fn games(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Find a game");
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.filter.search)
                    .hint_text("Search title or system")
                    .desired_width(240.0),
            );
            super::pad_shell::mark_suggestions(&search);
            let mut changed = search.changed();
            let previous_platform = self.filter.platform.clone();
            egui::ComboBox::from_id_salt("v2_platform_filter")
                .selected_text(if self.filter.platform.is_empty() {
                    "All systems"
                } else {
                    archivefs_core::platform::display_name_for(&self.filter.platform)
                })
                .show_ui(ui, |ui| {
                    changed |= ui
                        .selectable_value(&mut self.filter.platform, String::new(), "All systems")
                        .changed();
                    for (platform, count) in self.library.systems(self.filter.shows_missing()) {
                        changed |= ui
                            .selectable_value(
                                &mut self.filter.platform,
                                platform.clone(),
                                format!(
                                    "{} ({count})",
                                    archivefs_core::platform::display_name_for(platform)
                                ),
                            )
                            .changed();
                    }
                });
            if self.filter.platform != previous_platform {
                self.filter.select_platform(self.filter.platform.clone());
            }
            let mut attention =
                self.filter.readiness == super::library::ReadinessFilter::NeedsAttention;
            changed |= ui
                .checkbox(&mut self.filter.show_missing, "Show missing games")
                .changed();
            if !self.library.installed.is_empty() || self.filter.installed_only {
                changed |= ui
                    .checkbox(
                        &mut self.filter.installed_only,
                        super::browse_play::INSTALLED_FILTER,
                    )
                    .changed();
            }
            if ui.checkbox(&mut attention, "Needs attention").changed() {
                self.filter.readiness = if attention {
                    super::library::ReadinessFilter::NeedsAttention
                } else {
                    super::library::ReadinessFilter::All
                };
                changed = true;
            }
            changed |= ui
                .selectable_value(&mut self.filter.list, false, "Grid")
                .changed();
            changed |= ui
                .selectable_value(&mut self.filter.list, true, "List")
                .changed();
            if changed {
                self.change_filter();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if !self.filter_inflight && self.filter_dirty.is_none() {
                ui.label(format!("{} catalogued games shown", self.indices.len()));
                // Home and this list leave out the games known to be missing;
                // say how to see them.
                if !self.filter.shows_missing() && self.filter.search.trim().is_empty() {
                    let hidden: usize = if self.filter.platform.is_empty() {
                        self.library.known_missing.values().sum()
                    } else {
                        self.library
                            .known_missing
                            .get(&self.filter.platform)
                            .copied()
                            .unwrap_or(0)
                    };
                    if hidden > 0 {
                        ui.label(format!(
                            "({hidden} more known to be missing; tick Show missing games to list them)"
                        ));
                    }
                }
            }
            if self.filter_inflight || self.filter_dirty.is_some() {
                ui.spinner();
                ui.label("Updating results…");
            }
            if ui.button("Clear filters").clicked() {
                self.filter = Default::default();
                self.change_filter();
            }
            if ui
                .add_enabled(
                    self.load_job.is_none(),
                    egui::Button::new("Reload game list"),
                )
                .clicked()
            {
                self.load(false);
            }
        });
        if !self.filter.platform.is_empty() {
            ui.label(format!("{}: {} catalogued games{} before search or health filters. Other systems remain separate.", archivefs_core::platform::display_name_for(&self.filter.platform), self.library.systems(self.filter.shows_missing()).find(|(name, _)| **name == self.filter.platform).map_or(0, |(_, games)| games), archivefs_core::dat::workflow_status::plus_updates_and_dlc(self.library.updates_and_dlc(Some(&self.filter.platform), self.filter.shows_missing()))));
            if self.filter.platform == "Arcade" {
                ui.label("This is the saved game list, not a count of files on disk. Extracted arcade ROM parts may not be catalogued as games.");
            }
            if ui
                .small_button("Missing games? Review folders and scan")
                .clicked()
            {
                self.go(Route::Section(Section::Sources));
            }
            if self.filter.platform == "PS3" && ui.button("Games installed in RPCS3").clicked() {
                self.go(Route::Tool(super::routes::ToolPage::Rpcs3Installed));
            }
        }
        ui.collapsing("Advanced details", |ui| {
            egui::ScrollArea::vertical().id_salt("v2_filter_details").max_height(150.0).min_scrolled_height(150.0).show(ui, |ui| {
            ui.label(format!("Selected platform ID: {} · display label: {}", self.filter.platform, archivefs_core::platform::display_name_for(&self.filter.platform)));
            ui.label("Platform IDs are the catalogue's exact current assignments; no alias grouping or artwork filter is applied.");
            ui.label(format!("Search: {:?} · readiness: {} · source/path filter: none", self.filter.search, self.filter.readiness.label()));
            ui.label(format!("Logical filtered rows: {} · updating: {}", self.indices.len(), self.filter_inflight || self.filter_dirty.is_some()));
            for (platform, sources) in &self.library.platform_sources {
                if self.filter.platform.is_empty() || *platform == self.filter.platform {
                    ui.label(format!("{platform}: {} total catalogue rows", self.library.all_of(platform)));
                    for ((id, path), count) in sources {
                        ui.label(format!("Source {id}: {} · {count} rows", path.display()));
                    }
                }
            }
            });
        });
        if !self.loaded {
            ui.spinner();
            ui.label("Loading your game list in the background. Progress is in Activity.");
            return;
        }
        if self.filter_inflight || self.filter_dirty.is_some() {
            // Never paint the previous platform's result under the new selection.
            return;
        }
        if self.indices.is_empty() && !self.filter_inflight && self.filter_dirty.is_none() {
            let platform = self.filter.platform.clone();
            if empty_state(
                ui,
                &mut self.imagery,
                if self.library.games.is_empty() || platform.is_empty() {
                    EmptyArt::Mascot
                } else {
                    EmptyArt::Platform(&platform)
                },
                if self.library.games.is_empty() {
                    "Your games can go here"
                } else {
                    "No games match these choices"
                },
                if self.library.games.is_empty() {
                    "Add a folder of games and EmuWiz will list them here. Nothing is moved or changed."
                } else {
                    "Try another system or clear the search. If a game folder is missing, add it through Sources."
                },
                Some(if self.library.games.is_empty() {
                    "Add my games"
                } else {
                    "Show all games"
                }),
            ) {
                if self.library.games.is_empty() {
                    self.go(Route::Section(Section::Sources));
                } else {
                    self.filter = Default::default();
                    self.change_filter();
                }
            }
            return;
        }
        let list = self.filter.list;
        let columns = if list {
            1
        } else {
            ((ui.available_width() + 12.0) / 205.0).floor().max(1.0) as usize
        };
        let width = ((ui.available_width() - 12.0 * columns.saturating_sub(1) as f32)
            / columns as f32)
            .max(150.0);
        let height = if list { 94.0 } else { 272.0 };
        let rows = self.indices.len().div_ceil(columns);
        let library = self.library.clone();
        egui::ScrollArea::vertical()
            .id_salt(("v2_games", list, &self.filter.platform))
            // A short window leaves no height below the filters; keep one row
            // so the page scrolls to it instead of hiding every game.
            .min_scrolled_height(height)
            .show_rows(ui, height, rows, |ui, visible| {
                for row in visible {
                    ui.horizontal(|ui| {
                        for column in 0..columns {
                            let Some(index) = self.indices.get(row * columns + column) else {
                                continue;
                            };
                            let Some(game) = library.games.get(*index) else {
                                continue;
                            };
                            ui.push_id(game.archive.id, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(width, height),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        egui::Frame::group(ui.style()).show(ui, |ui| {
                                            ui.set_width(width - 18.0);
                                            if list {
                                                ui.horizontal(|ui| {
                                                    self.picture(
                                                        ui,
                                                        game,
                                                        Kind::Cover,
                                                        egui::vec2(46.0, 62.0),
                                                    );
                                                    ui.vertical(|ui| {
                                                        self.game_link(ui, game);
                                                        self.duplicate_badge(ui, game);
                                                        ui.add(
                                                            egui::Label::new(format!(
                                                                "{} · {}",
                                                                game.status(),
                                                                game.system_name()
                                                            ))
                                                            .truncate(),
                                                        );
                                                    });
                                                });
                                            } else {
                                                self.picture(
                                                    ui,
                                                    game,
                                                    Kind::Cover,
                                                    egui::vec2((width - 20.0).min(175.0), 150.0),
                                                );
                                                self.game_link(ui, game);
                                                self.duplicate_badge(ui, game);
                                                ui.add(
                                                    egui::Label::new(game.system_name()).truncate(),
                                                );
                                                ui.add(egui::Label::new(game.status()).truncate());
                                            }
                                        });
                                    },
                                );
                            });
                        }
                    });
                }
            });
    }

    pub(super) fn game_link(&mut self, ui: &mut egui::Ui, game: &Game) {
        if ui
            .add_sized(
                [ui.available_width(), 40.0],
                egui::Button::new(game.list_title()).truncate(),
            )
            .on_hover_text("Open game details")
            .clicked()
        {
            self.go(Route::Game(game.archive.id));
        }
    }

    /// The current result a duplicate problem names. Found by its SHA-256: the
    /// position in the list changes when a moved group leaves it.
    pub(super) fn duplicate_index_of(&self, problem_id: &str) -> Option<usize> {
        let sha = problem_id.strip_prefix("duplicate-")?.split_once('-')?.1;
        self.duplicate_report
            .as_ref()?
            .exact_groups
            .iter()
            .position(|group| group.sha256 == sha)
    }

    fn duplicate_badge(&mut self, ui: &mut egui::Ui, game: &Game) {
        let Some((count, _key)) = self.duplicate_report.as_ref().and_then(|report| {
            report.groups.iter().find_map(|group| {
                group
                    .members
                    .iter()
                    .any(|member| member.path == game.archive.absolute_path)
                    .then_some((group.members.len(), group.sha256.clone()))
            })
        }) else {
            return;
        };
        if ui.small_button(format!("{count} exact copies")).clicked() {
            self.go(Route::Section(Section::Duplicates));
        }
    }

    pub(super) fn picture(&mut self, ui: &mut egui::Ui, game: &Game, kind: Kind, size: egui::Vec2) {
        self.picture_in(ui, game, kind, size, true);
    }

    /// A picture for a crowded shelf: the short reason is painted on the tile,
    /// the longer explanation is left to the tooltip.
    pub(super) fn picture_tile(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        kind: Kind,
        size: egui::Vec2,
    ) {
        self.picture_in(ui, game, kind, size, false);
    }

    fn picture_in(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        kind: Kind,
        size: egui::Vec2,
        detail_on_tile: bool,
    ) {
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        // Showing a picture is what starts artwork discovery.
        self.ensure_artwork_index();
        let key = self.artwork.request(game.archive.id, kind);
        if let Some(Picture::Ready { texture, .. }) = self.artwork.pictures.get(&key) {
            ui.painter().rect_filled(rect, 8.0, theme::deep_fill(ui));
            let aspect = texture.size_vec2();
            let factor = (size.x / aspect.x).min(size.y / aspect.y);
            let target = egui::Rect::from_center_size(rect.center(), aspect * factor);
            ui.painter().image(
                texture.id(),
                target,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            if self.artwork.index.as_ref().and_then(|index| index.source(game.archive.id, kind))
                .is_some_and(|source| matches!(source, Source::Remote { record, .. }
                    if record.verification == archivefs_core::identity_source::model::ExternalVerification::Stale))
            {
                let compact = rect.width() < 100.0 || rect.height() < 100.0;
                let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
                let galley = painter.layout(
                    if compact { "Stale" } else { "Saved artwork · stale record" }.into(),
                    egui::FontId::proportional(if compact { 11.0 } else { theme::METADATA_SIZE }),
                    theme::SECONDARY_TEXT,
                    (rect.width() - 12.0).max(1.0),
                );
                let height = (galley.size().y + 8.0).min(rect.height());
                let plate = egui::Rect::from_min_size(
                    egui::pos2(rect.left(), rect.bottom() - height),
                    egui::vec2(rect.width(), height),
                );
                painter.rect_filled(plate, 4.0, theme::deep_fill(ui));
                painter.galley(plate.min + egui::vec2(6.0, 4.0), galley, theme::SECONDARY_TEXT);
                response.on_hover_text("RomM's saved record is out of date because its game file changed or disappeared. This picture is retained as display evidence. Refresh the RomM index to recheck its association.");
            }
        } else {
            // No cover (yet): a platform-coloured plate with the platform's
            // name, its hardware picture and the title (`artwork_fallback`).
            let label = self.artwork.label(key);
            super::artwork_fallback::paint(
                ui,
                &mut self.imagery,
                rect,
                &game.shown_title(),
                &game.platform,
                &label,
                detail_on_tile,
            );
            // Small tiles have no room for words; the tooltip carries them.
            // Where the words fit they are drawn on the tile already; a
            // tip then adds only what is not drawn (never the same words).
            let labelled = rect.width() > 90.0 && rect.height() > 90.0;
            let hover = match (&label.detail, labelled) {
                (Some(detail), false) => Some(format!("{}\n{detail}", label.headline)),
                (None, false) => Some(label.headline.to_string()),
                (Some(detail), true) if !detail_on_tile => Some(detail.clone()),
                (_, true) => None,
            };
            if let Some(hover) = hover {
                response.on_hover_text(hover);
            }
        }
    }

    fn platforms(&mut self, ui: &mut egui::Ui) {
        self.platforms_grid(ui);
    }

    /// Native v2 Museum projection. This deliberately uses the same loaded
    /// `Library` and artwork worker as Games and Game Details; it must never
    /// open the legacy `ArchiveFsApp` or maintain a second catalogue.
    pub(super) fn museum(&mut self, ui: &mut egui::Ui) {
        // Like every other page: built once, from the complete library. Built
        // earlier, it lacked the results still being read and was thrown away
        // and made a second time when they arrived.
        self.ensure_artwork_index();

        let library = self.library.clone();
        // The titles below and every number follow the same choice as Games.
        let with_missing = self.filter.shows_missing();
        let total: usize = library.systems(with_missing).map(|(_, games)| games).sum();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{total} catalogued games{}",
                archivefs_core::dat::workflow_status::plus_updates_and_dlc(
                    library.updates_and_dlc(None, with_missing)
                )
            ));
            ui.label(format!("{} platforms", library.platforms.len()));
            if self.artwork.index_loading {
                ui.spinner();
                ui.label("Finding existing artwork…");
            } else if self.artwork.index_unavailable() {
                ui.label(super::ARTWORK_STOPPED);
            }
        });

        if library.games.is_empty() {
            if empty_state(
                ui,
                &mut self.imagery,
                EmptyArt::Mascot,
                "No games in the current catalogue",
                "Museum is using the same catalogue as Games. Add or scan a game folder to browse platforms, titles and artwork here.",
                Some("Open Sources"),
            ) {
                self.go(Route::Section(Section::Sources));
            }
            return;
        }

        let selected_platform = self.filter.platform.clone();
        ui.separator();
        ui.strong("Browse platforms");
        ui.horizontal_wrapped(|ui| {
            let all_selected = selected_platform.is_empty();
            if ui
                .selectable_label(all_selected, format!("All systems ({total})"))
                .clicked()
            {
                self.filter.select_platform(String::new());
                self.interacted = true;
            }
            for (platform, count) in library.systems(with_missing) {
                if ui
                    .selectable_label(
                        selected_platform == *platform,
                        format!(
                            "{} ({count})",
                            archivefs_core::platform::display_name_for(platform)
                        ),
                    )
                    .clicked()
                {
                    self.filter.select_platform(platform.clone());
                    self.interacted = true;
                }
            }
        });

        if selected_platform.is_empty() {
            ui.add_space(theme::SPACE_SM);
            ui.strong("Choose a platform to browse its titles");
            ui.label("The counts above come directly from the loaded v2 catalogue and stay consistent with Games.");
            return;
        }

        let games = library
            .by_platform
            .get(&selected_platform)
            .map_or(&[][..], Vec::as_slice);
        let games: std::borrow::Cow<'_, [usize]> =
            if with_missing || library.left_out(Some(&selected_platform)) == 0 {
                games.into()
            } else {
                let here = |at: &&usize| !library.games[**at].may_be_missing();
                games.iter().filter(here).copied().collect()
            };
        ui.add_space(theme::SPACE_SM);
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::card_title(
                archivefs_core::platform::display_name_for(&selected_platform),
            ));
            ui.label(format!("{} title(s) in the current catalogue", games.len()));
            if ui.button("Open this platform in Games").clicked() {
                self.go(Route::Section(Section::Games));
            }
        });

        let columns = ((ui.available_width() + 16.0) / 210.0).floor().max(1.0) as usize;
        let card_width = ((ui.available_width() - 16.0 * columns.saturating_sub(1) as f32)
            / columns as f32)
            .max(160.0);
        let rows = games.len().div_ceil(columns);
        // The grid has whatever height the page above it leaves. A card that
        // is taller than that hides its Details and Play buttons below the
        // grid's edge, so the cover is sized to keep a whole card in view.
        let cover_height = super::museum_card::cover_height(ui, ui.available_height());
        let row_height = cover_height + super::museum_card::height_around_cover(ui);
        egui::ScrollArea::vertical()
            .min_scrolled_height(200.0)
            .id_salt(("v2_museum_titles", &selected_platform))
            .show_rows(ui, row_height, rows, |ui, visible| {
                for row in visible {
                    ui.horizontal(|ui| {
                        for column in 0..columns {
                            let Some(game) = games
                                .get(row * columns + column)
                                .and_then(|index| library.games.get(*index))
                            else {
                                continue;
                            };
                            ui.push_id(("museum-game", game.archive.id), |ui| {
                                let status = game.status();
                                let click = super::museum_card::show(
                                    ui,
                                    card_width,
                                    &game.title,
                                    status,
                                    !game.no_file_launch(),
                                    cover_height < super::museum_card::COVER_HEIGHT,
                                    |ui| {
                                        self.picture(
                                            ui,
                                            game,
                                            Kind::Cover,
                                            egui::vec2(card_width, cover_height),
                                        );
                                    },
                                );
                                match click {
                                    Some(super::museum_card::Click::Details) => {
                                        self.go(Route::Game(game.archive.id));
                                    }
                                    Some(super::museum_card::Click::Play) => {
                                        self.go(Route::Task {
                                            section: Section::Launch,
                                            game: game.archive.id,
                                        });
                                    }
                                    None => {}
                                }
                            });
                            if column + 1 < columns {
                                ui.add_space(16.0);
                            }
                        }
                    });
                    ui.add_space(16.0);
                }
            });
    }

    /// The existing platform-first Check My Games flow, opened on `platform`.
    fn platform_check(&mut self, ui: &mut egui::Ui, platform: &str) {
        // The link shares the Back button's row, which is as tall already.
        let (back, folders) = ui
            .horizontal(|ui| {
                let back = ui.button("‹ Back to Check Games").clicked();
                let folders = ui
                    .link("Folder systems…")
                    .on_hover_text("Confirm once that organised folders hold games for one system, so their games play without asking. Shows what it would do first; you can undo it.")
                    .clicked();
                (back, folders)
            })
            .inner;
        if back {
            self.check_platform = Some(platform.to_string());
            self.go(Route::Section(Section::Check));
        }
        if folders {
            self.open_folder_systems(None);
            return;
        }
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        if let Some(route) = workflows.show_platform_check(ui, &mut self.activity, platform) {
            self.go(route);
        }
    }

    fn game_dat_check(&mut self, ui: &mut egui::Ui, id: i64) {
        use super::game_dat_check::{self, PageAction, Target};
        let Some(game) = self.library.game(id).cloned() else {
            ui.label("This game is no longer in the library. Nothing was checked.");
            return;
        };
        self.game_dat_check
            .open(Target::of(&game), game_dat_check::load_inputs);
        self.game_dat_check.confirmed = game.dat_exact.is_some()
            && self
                .game_dat_check
                .target
                .as_ref()
                .is_some_and(|target| target.archive_id == id);
        match game_dat_check::show(ui, &mut self.game_dat_check, id) {
            Some(PageAction::BackToGame) => self.go(Route::Game(id)),
            Some(PageAction::CheckWholePlatform) => self.go_verification(
                super::identity_review_page::setup_verification_route(Some(&game.platform)),
            ),
            Some(PageAction::SetUpCatalogues) => self.go(Route::Section(Section::Dat)),
            Some(PageAction::UseCatalogueForSystem {
                source_id,
                platform,
            }) => {
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(
                        ui.ctx().clone(),
                    ))
                });
                // Offered only after this game's Verified check (see
                // `game_dat_check::assignable_after`); saved through the
                // existing Check My Games assignment with all its refusals.
                let result = workflows.assign_catalogue_platform(&source_id, &platform);
                self.game_dat_check.assignable = None;
                self.game_dat_check.assignment = Some(result);
            }
            None => {}
        }
    }

    fn check_games(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        if let Some(game_id) = game_id
            && let Some((title, platform_name)) = self
                .library
                .game(game_id)
                .map(|game| (game.title.clone(), game.platform.clone()))
        {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Opened from this game");
                ui.label(format!("{title} · {platform_name}"));
                ui.label("A check started on this page covers every game on the chosen system. To read and check only this game, use Check only this game.");
                ui.horizontal(|ui| {
                    if ui.button("Check only this game").clicked() {
                        self.go(Route::GameCheck(game_id));
                    }
                    if ui.button("Back to Game Details").clicked() {
                        self.go(Route::Game(game_id));
                    }
                });
            });
        }
        if self.check_platform.is_none() {
            self.identify_games_header(ui);
            if let Some(listed) = self.identify_games.listed {
                self.identify_list(ui, listed);
                return;
            }
            super::frame_watch::checkpoint("Identify Games: header");
            self.identify_wizzy(ui);
            super::frame_watch::checkpoint("Identify Games: Mr Wizzy line");
            self.identify_what_is_left(ui);
            super::frame_watch::checkpoint("Identify Games: what is left");
            // Saved results that stopped counting, and the way to check
            // those games again. Shows nothing when there are none.
            self.show_auto_identify(ui);
            super::frame_watch::checkpoint("Identify Games: the identify card");
            if self.saved_recheck.show(ui) {
                self.go(Route::Section(Section::Home));
            }
            super::frame_watch::checkpoint("Identify Games: saved checks");
            self.identify_read_only_note(ui);
            // The systems come first where there is little height: the
            // optional online step must not push them all below the window.
            let systems_first = short_window(ui.ctx());
            if !systems_first {
                self.identify_online_entry(ui);
            }
            ui.add_space(8.0);
            self.identify_system_cards(ui);
            super::frame_watch::checkpoint("Identify Games: the system cards");
            if systems_first {
                self.identify_online_entry(ui);
            }
            return;
        }
        let platform = self.check_platform.clone().unwrap_or_default();
        ui.label(theme::card_title(format!(
            "{} games",
            archivefs_core::platform::display_name_for(&platform)
        )));
        let tally = self.system_tally(&platform, ui.ctx());
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new(super::identify_games_page::plain_result(&tally))
                    .size(theme::BODY_SIZE)
                    .strong(),
            );
            // One big action: it checks these games here, or sets up first
            // what the check needs.
            self.identify_action(ui, &platform, &tally);
            crate::ui::page_kit::advanced_section(ui, ("identify-counts", &platform), |ui| {
                ui.label(
                    "Identified means an exact content fingerprint matched trusted catalogue data.",
                );
                if ui
                    .button("Check step by step, with a preview")
                    .on_hover_text(
                        "Choose the catalogue and the folders yourself before anything is read.",
                    )
                    .clicked()
                {
                    self.go(Route::PlatformCheck(platform.clone()));
                }
            });
        });
        let rows = self.system_rows(&platform);
        if !tally.counted {
            ui.label("Checking\u{2026} The games that are not identified are listed here when they are counted.");
        } else if rows.is_empty() {
            ui.label("Every game here is identified. Nothing needs your help.");
        } else {
            ui.add_space(6.0);
            ui.strong(format!(
                "Not identified ({})",
                super::job_card::count(rows.len() as u64)
            ));
            let mut open = None;
            egui::ScrollArea::vertical()
                .id_salt(("v2_check_rows", &platform))
                .max_height(360.0)
                .min_scrolled_height(360.0)
                .show_rows(ui, 30.0, rows.len(), |ui, range| {
                    for (id, label) in &rows[range] {
                        if let Some(game) = self.library.game(*id) {
                            ui.horizontal(|ui| {
                                if ui.link(&game.title).clicked() {
                                    open = Some(*id);
                                }
                                ui.label(*label);
                            });
                        }
                    }
                });
            if let Some(id) = open {
                self.go(Route::ReviewIdentity(id));
            }
        }
        ui.add_space(6.0);
        if ui.button("Choose another platform").clicked() {
            self.check_platform = None;
            self.verification = None;
        }
        if let Some(job) = self
            .verification_job
            .and_then(|id| self.activity.jobs.get(&id))
            .filter(|job| job.active())
        {
            ui.separator();
            super::job_card::show(ui, job, true);
        } else if let Some(result) = self.verification.clone() {
            ui.label(format!(
                "File check: {} missing · {} with a saved health warning",
                result.missing, result.attention
            ));
        } else if !self.library.settled() {
            // Its answer depends on the catalogue results still being read.
            ui.add_enabled(
                false,
                egui::Button::new("Also check that these files are still present"),
            );
            super::browse_play::pending_answer(ui);
        } else if ui
            .button("Also check that these files are still present")
            .clicked()
        {
            self.start_verification();
        }
    }

    fn duplicates(&mut self, ui: &mut egui::Ui) {
        self.duplicates_page(ui);
    }

    pub(super) fn duplicate_narrow_empty_state(&mut self, ui: &mut egui::Ui) -> bool {
        let mut clicked = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                if let Some(texture) = self.imagery.mascot(ui.ctx()) {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(58.0, 58.0)));
                }
                ui.heading("Nothing has been compared yet");
                ui.label("Mr Wizzy compares verified file evidence, not filenames alone.");
                ui.label("Finding duplicates never deletes anything; review comes first.");
                clicked = primary(ui, "Find duplicates");
            });
        });
        clicked
    }

    fn problems(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        if self.problem_summary.is_none() {
            self.start_problem_summary();
        }
        ui.vertical(|ui| {
            let summary = self.problem_summary.clone();
            let (attention, warnings) = summary
                .as_ref()
                .map(|summary| (summary.attention_count(), summary.count(Severity::Warning)))
                .unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                ui.strong("Inbox view");
                if ui
                    .selectable_label(
                        self.problem_filter == ProblemFilter::Actionable,
                        ProblemFilter::Actionable.label(),
                    )
                    .clicked()
                {
                    self.problem_filter = ProblemFilter::Actionable;
                }
                if ui
                    .selectable_label(
                        self.problem_filter == ProblemFilter::All,
                        ProblemFilter::All.label(),
                    )
                    .clicked()
                {
                    self.problem_filter = ProblemFilter::All;
                }
                ui.label("Search");
                let search = ui.add_sized(
                    [220.0, 28.0],
                    egui::TextEdit::singleline(&mut self.problem_query)
                        .hint_text("title, game or path"),
                );
                super::shortcuts::register_search(&search);
                if !self.problem_query.is_empty() && ui.button("Clear").clicked() {
                    self.problem_query.clear();
                }
                ui.separator();
                if ui
                    .button("Check library files")
                    .on_hover_text("Library files check: which files EmuWiz has never catalogued, and which entries point at files that are gone. Read-only: nothing is imported, moved or deleted.")
                    .clicked()
                {
                    self.go(Route::LibraryFiles);
                }
            });
            if game_id.is_none() && ui.button("Duplicates").clicked() {
                self.go(Route::Section(Section::Duplicates));
            }
            let problem_query = self.problem_query.trim().to_lowercase();
            let problem_filter = self.problem_filter;
            if let Some(game_id) = game_id
                && let Some((title, platform)) = self
                    .library
                    .game(game_id)
                    .map(|game| (game.title.clone(), game.platform.clone()))
            {
                // The same identity wording as Game Details.
                let identity = self
                    .library
                    .game(game_id)
                    .and_then(|game| self.detail_identity_wording(game));
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.heading(&title);
                    ui.label(format!("Problems for this game · {}", archivefs_core::platform::display_name_for(&platform)));
                    if let Some(identity) = &identity {
                        ui.label(format!("Identity: {}", identity.label));
                        if !identity.is_verified() && ui.button("Review identity").clicked() {
                            self.go(Route::ReviewIdentity(game_id));
                        }
                    }
                    ui.label("Only findings recorded for this game are shown here.");
                    if ui.button("Back to game").clicked() {
                        self.go(Route::Game(game_id));
                    }
                });
            }
            // For one game the selected-game section is the page; the library-wide
            // inbox (and its large counts) is secondary and stays out of the way.
            if game_id.is_none() {
            let mascot = self.imagery.mascot(ui.ctx()).cloned();
            page_hero(
                ui,
                move |ui, size| {
                    let rect = ui.max_rect().shrink(5.0);
                    ui.painter().rect_filled(rect, 8.0, theme::deep_fill(ui));
                    ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(1.0_f32, theme::accent(ui).gamma_multiply(0.65)), egui::StrokeKind::Inside);
                    ui.painter().rect_stroke(rect.shrink(10.0), 3.0, egui::Stroke::new(1.0_f32, theme::PRIMARY_ACTION.gamma_multiply(0.65)), egui::StrokeKind::Inside);
                    if let Some(mascot) = mascot {
                        ui.put(rect.shrink(7.0), egui::Image::new(&mascot).fit_to_exact_size(size - egui::vec2(14.0, 14.0)));
                    }
                },
                "Review what needs attention",
                "Check the evidence and choose a supported next step.",
                Some((if summary.is_none() { "Checking saved evidence" } else if attention > 0 { "Needs attention" } else { "Ready for review" }, if summary.is_none() { StatusTone::Active } else if attention > 0 { StatusTone::Warning } else { StatusTone::Success })),
                Some("Read-only first. Preview any supported repair before it changes a file."),
                |ui| {
                    let lines = match summary.as_ref() {
                        Some(summary) => vec![
                            "PROBLEM INBOX".to_string(),
                            format!("ACTIONABLE {:>3}", summary.actionable_count()),
                            format!("WARNINGS   {warnings:>3}"),
                            format!("TOTAL      {:>3}", summary.problems.len()),
                        ],
                        None => vec!["PROBLEM INBOX".to_string(), "CHECKING...".to_string()],
                    };
                    crate::ui::components::signal_panel(ui, egui::vec2(180.0, 86.0), &lines, |_, _| {});
                },
                |ui| {
                    if let Some(summary) = summary.as_ref() {
                        if !summary.problems.is_empty()
                            && primary(ui, "Review problems")
                            && self.problem_selected.is_none()
                        {
                            self.problem_selected = summary
                                .problems
                                .first()
                                .map(|problem| problem.id.clone());
                        }
                    } else {
                        ui.add_enabled(false, egui::Button::new("Checking saved evidence"));
                    }
                },
            );
            }
            if let Some(message) = self.repair_result.clone() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong("Repair complete");
                    ui.label(message);
                    if ui.button("Open History").clicked() { self.go(Route::Section(Section::History)); }
                });
            }
            if let Some(preview) = self.repair_preview.clone() {
                self.duplicate_preview(ui, &preview);
            }
            let Some(summary) = summary else {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| { ui.spinner(); ui.label("Checking the saved catalogue evidence… You can keep browsing while this finishes."); });
                });
                return;
            };
            let visible = |problem: &Problem| {
                game_id.is_none_or(|id| problem.game_id == Some(id))
                    && problem_filter.accepts(problem)
                    && (problem_query.is_empty()
                        || problem.title.to_lowercase().contains(&problem_query)
                        || problem.affected.to_lowercase().contains(&problem_query)
                        || problem.location.to_lowercase().contains(&problem_query))
            };
            let visible_count = summary.problems.iter().filter(|problem| visible(problem)).count();
            if let Some(game_id) = game_id
                && !summary
                    .problems
                    .iter()
                    .any(|problem| problem.game_id == Some(game_id))
            {
                let unresolved = self
                    .identity_review_for(game_id)
                    .is_some_and(|review| !review.is_verified());
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.heading("No current problems are recorded for this game.");
                    if unresolved {
                        ui.label("It still needs identifying. That is shown separately from file problems.");
                        if primary(ui, "Review identity") {
                            self.go(Route::ReviewIdentity(game_id));
                        }
                    } else if primary(ui, "Back to game") {
                        self.go(Route::Game(game_id));
                    }
                });
                if ui.small_button(format!("{} findings elsewhere in your library", summary.problems.len())).clicked() {
                    self.go(Route::Section(Section::Problems));
                }
                return;
            }
            if summary.problems.is_empty() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.heading("Nothing currently needs your attention.");
                    ui.label("No current file, identity, or duplicate findings are recorded.");
                    if primary(ui, "Verify my games") { self.go(Route::Section(Section::Check)); }
                });
                if game_id.is_none() { self.missing_review_panel(ui); }
                return;
            }
            if game_id.is_none() {
                if std::mem::take(&mut self.problem_nav.focus_missing_review) {
                    ui.scroll_to_cursor(Some(egui::Align::TOP));
                }
                self.missing_review_panel(ui);
            }
            let informational = summary
                .problems
                .iter()
                .filter(|problem| !problem.state.is_actionable())
                .count();
            if visible_count == 0
                && game_id.is_none()
                && problem_query.is_empty()
                && problem_filter == ProblemFilter::Actionable
                && informational > 0
            {
                // Nothing to do: say so plainly, with the notes one click away.
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.heading("Nothing needs your attention right now.");
                    ui.label(format!(
                        "{informational} informational note{} {} available. They need no action.",
                        if informational == 1 { "" } else { "s" },
                        if informational == 1 { "is" } else { "are" }
                    ));
                    if ui.button("Show informational notes").clicked() {
                        self.problem_filter = ProblemFilter::All;
                    }
                });
                return;
            }
            if visible_count == 0 {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.heading("No problems match the current filters.");
                    ui.label("Clear the search or show all current findings to review the rest of the inbox.");
                    if primary(ui, "Show all current findings") {
                        self.problem_filter = ProblemFilter::All;
                        self.problem_query.clear();
                    }
                });
                return;
            }
            if game_id.is_none() { ui.horizontal_wrapped(|ui| {
                ui.strong(format!("Needs attention: {}", summary.attention_count()));
                ui.label(format!("Warnings: {}", summary.count(Severity::Warning)));
                ui.label(format!("Informational: {}", summary.count(Severity::Informational)));
            }); }
            if self.duplicate_report.is_none() {
                ui.label("Exact duplicates have not been checked in this session.");
                if ui.button("Check for exact duplicates").clicked() { self.start_duplicate_scan(); }
            }
            let mut selected = self.problem_selected.clone();
            let mut run: Option<super::problems::ProblemAction> = None;
            for category in [Category::Files, Category::Duplicates, Category::Identity, Category::Verification] {
                let Some(entries) = summary.category_indices.get(&category) else { continue; };
                let entries: Vec<_> = entries
                    .iter()
                    .copied()
                    .filter(|&index| visible(&summary.problems[index]))
                    .collect();
                if entries.is_empty() {
                    continue;
                }
                ui.separator();
                ui.heading(category.label());
                if let Some(&problem_index) = entries
                    .iter()
                    .find(|&&index| selected.as_deref() == Some(summary.problems[index].id.as_str()))
                {
                    egui::Frame::group(ui.style())
                        .show(ui, |ui| self.problem_details(ui, &summary.problems[problem_index]));
                }
                // Sized from its rows, never from the room left on the page: far down
                // the page that room is nothing and the list became one clipped row.
                // A short list is as tall as its rows really are (a row can grow with a long
                // name), up to a cap; only a long list is drawn by row index, and then at a
                // row height that is an estimate, so a row is never judged by it.
                let mut draw_row = |ui: &mut egui::Ui, index: usize| {
                        let problem = &summary.problems[entries[index]];
                        let is_selected = selected.as_deref() == Some(problem.id.as_str());
                    ui.push_id(&problem.id, |ui| {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&problem.title);
                                ui.label(problem.severity.label());
                                ui.label(problem.state.label());
                            if ui.button(if is_selected { "Hide details" } else { "View details" }).clicked() {
                                selected = (!is_selected).then(|| problem.id.clone());
                            }
                        });
                        ui.label(&problem.affected);
                        ui.label(&problem.location);
                        ui.label(&problem.action);
                        ui.horizontal_wrapped(|ui| {
                            if let Some(action) = problem.primary.as_ref()
                                && primary(ui, &action.label)
                            {
                                run = Some(action.clone());
                            }
                            if let Some(action) = problem.secondary.as_ref()
                                && ui.button(&action.label).clicked()
                            {
                                run = Some(action.clone());
                            }
                        });
                        if problem.category == Category::Duplicates
                            && self.repair_preview.is_none()
                            && self.repair_job.is_none()
                            && let Some(index) = self.duplicate_index_of(&problem.id)
                            && ui.button("Preview safe quarantine").clicked()
                        {
                            self.start_duplicate_preview(index);
                        }
                        });
                    });
                };
                const SHORT_LIST: usize = 40;
                if entries.len() <= SHORT_LIST {
                    egui::ScrollArea::vertical()
                        .id_salt(("v2_problem_rows", category))
                        .max_height(480.0)
                        .min_scrolled_height(200.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for index in 0..entries.len() {
                                draw_row(ui, index);
                            }
                        });
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt(("v2_problem_rows", category))
                        .max_height(480.0)
                        .min_scrolled_height(480.0)
                        .show_rows(ui, 150.0, entries.len(), |ui, range| {
                            for index in range {
                                draw_row(ui, index);
                            }
                        });
                }
            }
            self.problem_selected = selected;
            if let Some(action) = run {
                self.run_problem_action(&action);
            }
        });
    }

    pub(super) fn duplicate_preview(
        &mut self,
        ui: &mut egui::Ui,
        preview: &super::backend::DuplicateRepairPreview,
    ) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.heading("Repair preview: quarantine duplicate files");
            ui.label("EmuWiz will move only the redundant byte-identical copies into its recoverable quarantine. It will not delete the retained copy or alter unrelated files.");
            ui.label(format!("{} file(s) will move · {} · retained copy: {}", preview.proposals.len(), super::equivalent_duplicates::bytes(preview.group.reclaimable_bytes), preview.group.recommendation.retained_path().map_or("unknown".into(), |path| path.display().to_string())));
            for proposal in &preview.proposals {
                if let archivefs_core::repair::RepairAction::MovePath { destination } = &proposal.action {
                    ui.label(format!("Move {} -> {}", proposal.source_path.display(), destination.display()));
                }
            }
            ui.label("The transaction journal records the move; nothing is deleted and no disk space is freed while the files are in quarantine.");
            ui.label(super::quarantine_confirm::UNDO_WHEN);
            ui.horizontal_wrapped(|ui| {
                if primary(ui, "Confirm quarantine") { self.repair_confirm = true; }
                if ui.button("Cancel preview").clicked() { self.repair_preview = None; }
            });
            ui.collapsing("Advanced Details", |ui| {
                ui.monospace(format!("Trusted root: {}\nJournal directory: {}", preview.trusted_root.display(), preview.journal_dir.display()));
            });
        });
        if self.repair_confirm {
            // The final confirmation names what stays, what moves and where.
            let plan = super::quarantine_confirm::QuarantinePlan {
                note: super::duplicates_page::saves_doubt(&preview.group)
                    .into_iter()
                    .chain(super::duplicates_page::lists_left_behind(
                        std::slice::from_ref(&preview.group),
                    ))
                    .reduce(|all, line| format!("{all}\n{line}")),
                kept: preview
                    .group
                    .recommendation
                    .retained_path()
                    .map(|path| path.display().to_string()),
                moved: preview
                    .proposals
                    .iter()
                    .map(|proposal| proposal.source_path.display().to_string())
                    .collect(),
                destination: super::quarantine_confirm::quarantine_folder(&preview.trusted_root),
            };
            match super::quarantine_confirm::show(
                ui.ctx(),
                egui::Id::new("v2_duplicate_quarantine_confirm"),
                &plan,
            ) {
                Some(true) => self.apply_duplicate_preview(),
                Some(false) => self.repair_confirm = false,
                None => {}
            }
        }
    }

    fn problem_details(&mut self, ui: &mut egui::Ui, problem: &Problem) {
        ui.separator();
        ui.strong("What happened");
        ui.label(&problem.title);
        ui.strong("Why it matters");
        ui.label(&problem.why);
        ui.strong("What EmuWiz can do");
        ui.label(&problem.action);
        ui.strong("Current state");
        ui.label(problem.state.label());
        ui.label(&problem.location);
        ui.strong("Safety and undo");
        ui.label(&problem.safety);
        ui.label(&problem.undo);
        if let Some(game_id) = problem.game_id
            && ui.button("Open Game Details").clicked()
        {
            self.go(Route::Game(game_id));
        }
        if let Some(action) = problem.primary.clone()
            && primary(ui, &action.label)
        {
            self.run_problem_action(&action);
        }
        ui.collapsing("Advanced details", |ui| {
            ui.monospace(&problem.technical);
        });
    }

    fn game_detail(&mut self, ui: &mut egui::Ui, id: i64) {
        let library = self.library.clone();
        if !self.loaded && library.game(id).is_none() {
            // Opened from a remembered card: its details open with the list.
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(DETAILS_AFTER_LOADING);
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        let Some(game) = library.game(id) else {
            ui.label("This game is not in the current game list. It may have moved or its folder may be disconnected.");
            if primary(ui, "Return to games") {
                self.go(Route::Section(Section::Games));
            }
            return;
        };
        // An installed game has its own details: nothing below (the file
        // checks, readiness, identity and advanced panels) may read, hash or
        // offer a change to an installation.
        if game.is_installed_game() {
            self.installed_game_detail(ui, game);
            return;
        }
        self.imagery.note_opened(id);
        let latest_verification = self
            .verification
            .as_ref()
            .filter(|result| result.platform == game.platform)
            .and_then(|result| result.statuses.get(&id))
            .cloned();
        self.hackhash
            .inspect_selected_rom(&game.archive.absolute_path);
        let key = self.artwork.key(id, Kind::Cover);
        // One scroll area holds the whole page. Specialist evidence used to be
        // drawn above it, which pushed the title and Play off small windows.
        // The shared page scroller carries this page, so its title scrolls too.
        ui.vertical(|ui| {
            self.steamgriddb_pictures
                .banner(ui, game, self.artwork.index.as_deref());
            self.vmu_entry(ui);
            if self.moved_game == Some(id) {
                ui.group(|ui| {
                    ui.strong("This game has moved");
                    ui.label("This catalogue entry is from an older library location. EmuWiz found the current copy.");
                    ui.label("No action is needed.");
                });
                ui.add_space(theme::SPACE_SM);
            }
            let blue = self.simple.simple_navigation();
            // Blue, with room: the hero beside "Can I play it?", Game
            // information and Advanced details (boards D6/D7-Game-Main).
            // The page scroller can report more room than its viewport shows
            // (content that widened it); decide and place by what is visible.
            let visible = visible_width(ui);
            if blue && let Some((left, right, gap)) = game_columns(blue, visible) {
                // Each column gets an explicit rectangle, so a wide left
                // column can never push the right-hand controls past the
                // window edge; overflow is clipped inside its own column.
                let origin = ui.cursor().min;
                let total = visible;
                let height = ui.available_height();
                let left_rect = egui::Rect::from_min_size(origin, egui::vec2(left, height));
                let right_rect = egui::Rect::from_min_size(
                    egui::pos2(origin.x + left + gap, origin.y),
                    egui::vec2(right, height),
                );
                let left_bottom = ui
                    .scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(left_rect)
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                        |ui| {
                            let clip = ui.clip_rect().intersect(egui::Rect::from_x_y_ranges(
                                left_rect.x_range(),
                                f32::NEG_INFINITY..=f32::INFINITY,
                            ));
                            ui.set_clip_rect(clip);
                            self.detail_on_artwork(ui, game, left, |app, ui| {
                                ui.horizontal_top(|ui| {
                                    app.detail_cover(ui, game, super::game_detail_blue::HERO_COVER);
                                    ui.add_space(theme::SPACE_LG);
                                    ui.vertical(|ui| {
                                        app.detail_heading(ui, &library, game);
                                        app.detail_story(ui, game);
                                        app.collection_message(ui);
                                        app.game_collection_actions(ui, game.archive.id, &game.title);
                                        ui.add_space(theme::SPACE_SM);
                                        app.detail_facts(ui, game);
                                        ui.add_space(theme::SPACE_MD);
                                        app.detail_more(ui, game);
                                    });
                                });
                                None
                            });
                            self.collection_dialogs(ui.ctx());
                            // Here rather than beside Play: its pages need the width.
                            super::pico_book::show(ui, game);
                            self.detail_body(ui, game, &key);
                            // This layout returns early, so it draws it too.
                            self.detail_online_artwork(ui, game);
                        },
                    )
                    .response
                    .rect
                    .bottom();
                let right_bottom = ui
                    .scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(right_rect)
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                        |ui| {
                            super::game_detail_blue::side_card(ui, "Can I play it?", |ui| {
                                self.detail_readiness(ui, game);
                            });
                            super::satellaview_card::show(ui, game);
                            self.game_enhancements.show(ui, game);
                            self.detail_museum(ui, game);
                            super::game_detail_blue::side_card(ui, "", |ui| {
                                self.detail_readiness_notes(ui, game, latest_verification.as_deref());
                                self.show_arcade_input_details(ui, game);
                                self.classic_trainers.show(ui, game);
                                self.detail_cheats(ui, game);
                                self.detail_cheats_link(ui, game);
                                self.detail_investigate_link(ui, game);
                            });
                            super::game_detail_blue::information_card(ui, game, self.artwork.index.as_deref());
                            self.detail_pbp_export(ui, game);
                            super::game_detail_blue::side_card(ui, "", |ui| {
                                ui.collapsing("Advanced details", |ui| {
                                    self.detail_advanced(ui, &library, game, &key);
                                });
                            });
                        },
                    )
                    .response
                    .rect
                    .bottom();
                ui.allocate_rect(
                    egui::Rect::from_min_max(
                        origin,
                        egui::pos2(origin.x + total, left_bottom.max(right_bottom)),
                    ),
                    egui::Sense::hover(),
                );
                if super::recording_integrity::eligible(game) {
                    super::game_detail_blue::side_card(ui, "Recording integrity", |ui| {
                        self.recording_integrity.show(ui, game);
                    });
                }
                return;
            }
            let wide = ui.available_width() >= 760.0;
            let cover = if blue && wide && short_window(ui.ctx()) {
                egui::vec2(168.0, 224.0)
            } else if short_window(ui.ctx()) {
                egui::vec2(120.0, 160.0)
            } else if wide {
                egui::vec2(240.0, 320.0)
            } else {
                egui::vec2(168.0, 224.0)
            };
            let notes = latest_verification.as_deref();
            // A short window reaches quick actions and facts before the long
            // notes; taller ones keep the notes beside Play.
            let short = short_window(ui.ctx());
            if blue {
                // On the artwork: what the game is and whether it plays. The
                // rest follows at the full width of the page.
                self.detail_on_artwork(ui, game, visible, |app, ui| {
                    let mut art_end = None;
                    ui.horizontal_top(|ui| {
                        app.detail_cover(ui, game, cover);
                        ui.add_space(theme::SPACE_LG);
                        ui.vertical(|ui| {
                            app.detail_heading(ui, &library, game);
                            app.detail_story(ui, game);
                            app.collection_message(ui);
                            app.game_collection_actions(ui, game.archive.id, &game.title);
                            app.collection_dialogs(ui.ctx());
                            ui.add_space(theme::SPACE_SM);
                            art_end = Some(ui.cursor().top());
                            app.detail_readiness(ui, game);
                        });
                    });
                    art_end
                });
            }
            let rest = |app: &mut Self, ui: &mut egui::Ui| {
                if !short {
                    app.detail_readiness_notes(ui, game, notes);
                }
                ui.add_space(theme::SPACE_SM);
                app.detail_more(ui, game);
                ui.add_space(theme::SPACE_MD);
                app.detail_facts(ui, game);
                if short {
                    ui.add_space(theme::SPACE_MD);
                    app.detail_readiness_notes(ui, game, notes);
                }
                app.show_arcade_input_details(ui, game);
            };
            if blue {
                Self::detail_play_help(ui, game);
                self.detail_museum(ui, game);
                rest(self, ui);
            } else {
                ui.horizontal_top(|ui| {
                    self.detail_cover(ui, game, cover);
                    ui.add_space(theme::SPACE_LG);
                    ui.vertical(|ui| {
                        self.detail_heading(ui, &library, game);
                        self.collection_message(ui);
                        self.game_collection_actions(ui, game.archive.id, &game.title);
                        self.collection_dialogs(ui.ctx());
                        ui.add_space(theme::SPACE_SM);
                        self.detail_readiness(ui, game);
                        rest(self, ui);
                    });
                });
            }
            if blue && super::recording_integrity::eligible(game) {
                super::game_detail_blue::side_card(ui, "Recording integrity", |ui| {
                    self.recording_integrity.show(ui, game);
                });
            }
            if blue {
                self.game_enhancements.show(ui, game);
                super::game_detail_blue::information_card(ui, game, self.artwork.index.as_deref());
            }
            self.detail_body(ui, game, &key);
            self.detail_pbp_export(ui, game);
            self.classic_trainers.show(ui, game);
            self.detail_cheats(ui, game);
            self.detail_cheats_link(ui, game);
            self.detail_online_artwork(ui, game);
            ui.add_space(theme::SPACE_MD);
            ui.collapsing("Advanced details", |ui| {
                self.detail_advanced(ui, &library, game, &key);
            });
        });
    }

    /// "Get or choose artwork", for both layouts of the game page.
    fn detail_online_artwork(&mut self, ui: &mut egui::Ui, game: &Game) {
        let screenscraper = self.native_workflows.as_mut().and_then(|workflows| {
            workflows.app.screenscraper_page.poll();
            workflows.app.screenscraper_page.credentials()
        });
        if self
            .steamgriddb_pictures
            .show(ui, game, self.artwork.index.as_deref(), screenscraper)
        {
            self.refresh_artwork_index();
        }
    }

    /// Title, platform and (only when another game shares the title) a hint
    /// that tells the two apart.
    fn detail_heading(&mut self, ui: &mut egui::Ui, library: &Library, game: &Game) {
        let id = game.archive.id;
        let shown = game.shown_title();
        let title = super::title_fit::title_label(ui, &shown, theme::TextRole::PageTitle, 3);
        if shown != game.title && short_window(ui.ctx()) {
            // No height to spare above Play: the full name is one hover away.
            title.on_hover_text(&game.title);
        } else if shown != game.title {
            // Which edition this is, in full.
            ui.add(
                egui::Label::new(RichText::new(&game.title).small().color(theme::muted(ui))).wrap(),
            );
        }
        ui.horizontal(|ui| {
            self.imagery.platform_icon(ui, &game.platform, 28.0);
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    game.system_name(),
                    media_kind_label(&game.archive.archive_kind)
                ))
                .color(theme::muted(ui)),
            );
        });
        // Only when another game shares this title (regions, revisions,
        // duplicates): a friendly hint, never a full path - the file
        // name when it says more than the title, else the folder.
        let has_twin = library.has_title_twin(id);
        if let Some(hint) = has_twin
            .then(|| {
                disambiguating_hint(
                    &game.title,
                    &game.archive.relative_path,
                    &game.archive.absolute_path,
                )
            })
            .flatten()
        {
            ui.label(RichText::new(hint).small().color(theme::muted(ui)));
        }
    }

    fn show_arcade_input_details(&mut self, ui: &mut egui::Ui, game: &Game) {
        let arcade_platform = game.platform.eq_ignore_ascii_case("arcade");
        let arcade_identity = game.archive.identity_report.as_ref().is_some_and(|report| {
            report.platform == archivefs_core::game_identity::IdentityPlatform::Arcade
        });
        if !arcade_platform && !arcade_identity {
            return;
        }
        let open_catalogue_setup = self.arcade_input_details.show(
            ui,
            game.archive.id,
            game.archive.identity_report.as_ref(),
            &self.organisation.mame_health,
        );
        if open_catalogue_setup {
            self.organisation.view = super::organisation::OrganisationView::MameHealth;
            self.go(Route::MameWorkflow);
        }
        self.arcade_compat_panel.show(
            ui,
            game.archive.id,
            super::arcade_input_details::verified_machine(game.archive.identity_report.as_ref()),
            game.archive.absolute_path.clone(),
            &self.organisation.mame_health,
        );
    }

    /// "At a glance": saved facts and the file check, never a Play decision.
    fn detail_facts(&mut self, ui: &mut egui::Ui, game: &Game) {
        let id = game.archive.id;
        let readiness = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.readiness_summary(id, &game.archive.absolute_path));
        if readiness.is_none() {
            // The readiness card selects this game later in the same frame.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let index = self.artwork.index.as_deref();
        let region = super::game_detail_blue::region(game, index);
        let whdload = super::whdload_name_lookup::name_for(&game.archive.absolute_path);
        if super::whdload_name_lookup::reading() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        let rows = super::game_detail_facts::facts(
            game,
            super::game_detail_facts::Sources {
                detail: self.detail.as_ref().filter(|detail| detail.game == id),
                detail_failed: self.detail_failed == Some(id),
                readiness: readiness.as_ref(),
                region: region
                    .as_ref()
                    .map(|(value, source)| (value.as_str(), source.as_str())),
                region_checked: index.is_some(),
                dat_region: self
                    .detail
                    .as_ref()
                    .filter(|detail| detail.game == id)
                    .and_then(|detail| detail.dat_region.as_ref())
                    .map(|(value, source)| (value.as_str(), source.as_str())),
                dat_current: super::game_verification_guidance::dat_verified_now(
                    game,
                    self.review.verification_guidance.result_for(id),
                ),
                whdload: whdload.as_ref(),
                discs: self
                    .game_detail_facts
                    .discs_for(id, &self.library)
                    .map(|found| {
                        found
                            .certain
                            .as_deref()
                            .unwrap_or(found.guidance.headline.as_str())
                    }),
                // From the BIOS panel's worker; absent until it has answered,
                // and then the row names the copy and says nothing about
                // who chose it.
                shown_copy: self
                    .native_workflows
                    .as_ref()
                    .and_then(|workflows| workflows.shown_copy_for(id)),
            },
        );
        super::game_detail_facts::show(ui, game, &rows);
        self.ps4_package_section(ui, game);
        // Setting sections that used to be only in the Library's side panel
        // (dropped in the compact layout): one shared drawing, same state.
        self.game_setting_sections(ui, game);
    }

    /// The readiness card, which owns the single primary action.
    fn detail_readiness(&mut self, ui: &mut egui::Ui, game: &Game) {
        self.nkit_guidance(ui, game, false);
        let id = game.archive.id;
        if game.checks_pending {
            // The same answer as the Library card: no check without the
            // catalogue results, Play remembered until they are in.
            let width = ui.available_width().min(360.0);
            Self::pending_play(self, ui, id, width);
            return;
        }
        // The readiness card owns the single primary action: Play
        // when the game is ready, otherwise the step that fixes it.
        let file_missing = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.game == id && !detail.file_present);
        // The Identity line's own answer (see `detail_identity`): a DAT match
        // counts only once this game's panel has confirmed current proof.
        // Launch readiness stays separate; verified identity never enables Play.
        self.forget_disproved_dat_match(id);
        let identity = self.detail_identity(game);
        let identity_verified = identity.as_ref().is_some_and(|i| i.is_verified());
        let dat_identity = identity.as_ref().and_then(|i| i.card_identity());
        // The card's identity line says what the Identity line says.
        let identity_label = self.detail_identity_wording(game).map(|w| w.label);
        let readiness_route = {
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    ui.ctx().clone(),
                ))
            });
            workflows.note_catalogue_row(&game.archive);
            workflows.note_detail_identity(game, identity.as_ref());
            workflows.show_readiness_summary(
                ui,
                id,
                &game.archive.absolute_path,
                game.archive.identity_report.as_ref(),
                super::native_workflows::SavedFileFacts {
                    catalogue_verified: identity_verified,
                    dat_identity,
                    identity_label,
                    file_missing,
                },
                &mut self.activity,
            )
        };
        let shown = self.native_workflows.as_ref().and_then(|workflows| {
            let summary = workflows.shown_readiness(id, &game.archive.absolute_path)?;
            Some(workflows.compact_of(summary))
        });
        let mut remembered = None;
        if let Some(view) = shown {
            self.note_checked_readiness(game, &view);
            remembered = Self::remembered_play_now(self, ui, id, &view);
        }
        if let Some(route) = remembered {
            self.go(route);
        }
        let refused_route = self
            .native_workflows
            .as_mut()
            .and_then(|workflows| workflows.take_card_play_route(ui.ctx(), id));
        if let Some(route) = readiness_route.or(refused_route) {
            self.go(route);
        }
        if self
            .native_workflows
            .as_mut()
            .is_some_and(|workflows| workflows.take_lookup_online())
        {
            self.hasheous_check.reveal(id);
        }
        super::launch_readiness_summary::folder_games::show(self, ui, game);
        super::launch_readiness_summary::text_damage::show(self, ui, game);
    }

    /// Everything else "Can I play it?" holds: saves, discs, verification and
    /// identity notes. Long enough that small windows place it after the facts.
    /// The recovery engine's card, for games it has a validated preparation
    /// for (decided by two string checks; nothing is read here). The diagnosis
    /// itself runs once on the Game recovery page's worker thread.
    /// Stage B: the person's own cheats for this game, beside the other
    /// game add-ons (after the facts, so Play and the facts come first).
    pub(super) fn detail_cheats(&mut self, ui: &mut egui::Ui, game: &Game) {
        let id = game.archive.id;
        let path = &game.archive.absolute_path;
        let running = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.live_cheats(path));
        match self.game_cheats.show(ui, path, running) {
            Some(super::game_cheats::CardAction::FindCheat) => self.go(Route::Task {
                section: Section::Mods,
                game: id,
            }),
            Some(super::game_cheats::CardAction::PlayWithoutCheats) => {
                let route = self
                    .native_workflows
                    .as_mut()
                    .and_then(|w| w.play_without_cheats(ui.ctx(), id));
                if let Some(route) = route {
                    self.go(route);
                }
            }
            None => {}
        }
    }

    /// Shortcut to the Cheats Centre with this game already picked.
    fn detail_cheats_link(&mut self, ui: &mut egui::Ui, game: &Game) {
        if ui.button("Open Cheats Centre").clicked() {
            self.cheats_centre.pick(game.archive.id);
            self.go(Route::Section(Section::CheatsMods));
        }
    }

    fn detail_recovery(&mut self, ui: &mut egui::Ui, game: &Game) {
        let path = &game.archive.absolute_path;
        let platform = archivefs_core::canonical_platform_for_alias(&game.platform);
        if !archivefs_core::recovery::preparation_may_apply(path, platform) {
            return;
        }
        let recovery = &mut self.tools.game_recovery;
        recovery.poll();
        recovery.maintain(ui.ctx());
        let target = super::game_recovery::Target::of(game);
        // Looking opens the file (its index): not for a system whose games
        // may be remote, until the person opens the recovery page.
        let idle = recovery.report_for(path).is_none() && !recovery.is_working_on(path);
        if idle && super::game_recovery::reads_unasked(path, platform) {
            recovery.open_for(ui.ctx(), target.clone());
        }
        if super::game_recovery::show_game_card(ui, &self.tools.game_recovery, path) {
            self.tools.game_recovery.open_for(ui.ctx(), target);
            self.go(Route::Tool(super::routes::ToolPage::GameRecovery));
        }
    }

    fn detail_readiness_notes(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        latest_verification: Option<&str>,
    ) {
        self.detail_recovery(ui, game);
        let id = game.archive.id;
        let state_target = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.save_state_target(id, &game.archive.absolute_path));
        super::save_state_guidance::show_game(
            ui,
            game,
            self.saves_states.inventory.as_ref(),
            state_target.as_ref(),
        );
        #[cfg(target_os = "linux")]
        super::electron_preview::show(ui, game);
        // Multi-disc guidance, read-only, under the same readiness card.
        // The launch-aware answer needs the database snapshot, which this page
        // never loads; without it the bounded background lookup answers.
        let disc_guidance = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.disc_guidance(&game.archive.absolute_path))
            .or_else(|| {
                self.game_detail_facts
                    .discs_for(id, &self.library)
                    .map(|found| found.guidance.clone())
            });
        if let Some(guidance) = &disc_guidance {
            ui.add_space(theme::SPACE_SM);
            crate::multidisc_launch_view::show_guidance(ui, guidance);
            let links = self
                .game_detail_facts
                .discs_for(id, &self.library)
                .map_or(&[][..], |found| &found.links);
            if let Some(other) = super::game_detail_facts::show_disc_links(ui, links) {
                self.go(Route::Game(other));
            }
        }
        ui.add_space(theme::SPACE_SM);
        self.updates_and_dlc_panel(ui, game);
        self.editions_panel(ui, game);
        // Amiga format, machine and readiness; links only, never Play.
        if super::amiga_game::machine(game).is_some() {
            ui.add_space(theme::SPACE_SM);
            if let Some(route) = super::amiga_game::show(ui, game, disc_guidance.as_ref()) {
                self.go(route);
            }
        }
        // A CUE disc whose saved verification is waiting on a re-check (a
        // file changed, is missing, or the drive looks remounted). Only an
        // explicit click re-hashes that one disc.
        if let Some((reason, running, message)) = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.disc_recheck_view(&game.archive.absolute_path))
        {
            ui.add_space(theme::SPACE_SM);
            if !reason.is_empty() {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Verification needs a re-check: {reason}"),
                );
                let label = if running {
                    "Re-checking this disc…"
                } else {
                    "Re-check this disc"
                };
                if ui.add_enabled(!running, egui::Button::new(label)).clicked()
                    && let Some(workflows) = self.native_workflows.as_mut()
                {
                    workflows.start_disc_recheck(&game.archive.absolute_path);
                }
            }
            if let Some(message) = message {
                ui.label(message);
            }
        }
        ui.add_space(theme::SPACE_SM);
        if let Some(status) = latest_verification {
            ui.label(format!("Latest verification: {status}"));
        }
        // General file identification and launch readiness remain separate.
        // The identity result leads; the longer verification guidance follows.
        // Identification confidence only; requirements and Play stay on the card.
        if let Some(identity) = self.detail_identity_wording(game) {
            ui.horizontal_wrapped(|ui| {
                // One status line. The catalogue (DAT) half is added only where
                // it says something else; both facts are in the hover text.
                let dat = game.dat_identity_summary();
                ui.strong(format!("Identity: {}", identity.label))
                    .on_hover_text(super::status_words::hover(game));
                if dat != identity.label
                    && super::status_words::dat_adds_something(identity.label, dat)
                {
                    ui.small(format!("· Catalogue (DAT): {dat}"));
                }
                let label = if identity.is_verified() {
                    "View evidence"
                } else {
                    "Review identity"
                };
                if ui.button(label).clicked() {
                    self.go(Route::ReviewIdentity(id));
                }
                if archivefs_core::canonical_platform_for_alias(&game.platform).is_some()
                    && ui
                        .button(LISTS_FOR_A_GAME)
                        .on_hover_text(
                            "Which of your catalogues this game is checked against, and why others are not used",
                        )
                        .clicked()
                {
                    self.open_catalogue_for_system(
                        &game.platform,
                        (Route::Game(id), "Back to the game"),
                    );
                }
            });
            // What a verified answer rests on. An unverified one is explained
            // by the likely-match card and the Verification card below.
            if identity.is_verified()
                && let Some(note) = identity.note
            {
                ui.small(note);
            }
            if !identity.is_verified() {
                let review = self.identity_review_for(id);
                let guess = super::detail_identity::likely_match(game, review.as_ref());
                let route = if theme::blue_profile(ui) {
                    egui::CollapsingHeader::new("Is this the right game?")
                        .id_salt(("v2_detail_likely_match", id))
                        .show(ui, |ui| {
                            super::detail_identity::show_likely_match(ui, game, &guess)
                        })
                        .body_returned
                        .flatten()
                } else {
                    super::detail_identity::show_likely_match(ui, game, &guess)
                };
                if let Some(route) = route {
                    match route {
                        Route::GameCheck(_) => self.go_verification(route),
                        other => self.go(other),
                    }
                }
            }
        }
        self.detail_verification_guidance(ui, game);
        if let Some(detail) = self.detail.as_ref().filter(|detail| detail.game == id) {
            if !detail.file_present {
                ui.colored_label(
                    theme::warning(ui),
                    "Needs attention · game file is unavailable",
                );
            } else if !detail.unchanged {
                ui.colored_label(
                    theme::warning(ui),
                    "Needs attention · game file changed since the last scan",
                );
            }
            // This opens the whole system's Check Games tally, not this
            // game's saved result (the card's "View verification result"
            // opens that), so it is named for where it goes.
            if detail.saved_checks > 0
                && ui
                    .button(system_check_summary_label(&game.platform))
                    .on_hover_text(
                        "Opens Check Games for every game on this system. This game's own saved result is shown on its verification card.",
                    )
                    .clicked()
            {
                // Keep this game and its system: Check Games otherwise opens
                // on whichever platform was chosen last (or none), and the
                // person has to find their way back to the game they came from.
                self.check_platform = Some(game.platform.clone());
                self.go(Route::Task {
                    section: Section::Check,
                    game: game.archive.id,
                });
            }
        } else if self.detail_failed == Some(id) {
            ui.label("Saved checks could not be read. Your game has not been changed.");
            if ui.button("Try again").clicked() {
                self.detail_failed = None;
            }
        }
    }

    fn detail_pbp_export(&mut self, ui: &mut egui::Ui, game: &Game) {
        if game.platform != "PSX" {
            return;
        }
        let set = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.selected_media_set(&game.archive.absolute_path));
        if let Some(route) = self.pbp_export.show(
            ui,
            game,
            set.as_ref(),
            std::sync::Arc::as_ptr(&self.library) as usize,
        ) {
            self.go(route);
        }
    }

    /// "More for this game": the existing per-game pages, and Open Folder.
    fn detail_more(&mut self, ui: &mut egui::Ui, game: &Game) {
        let id = game.archive.id;
        // Rename sits on the heading line so the action grid keeps its
        // rows (and the facts stay on a short window's first screen).
        ui.horizontal(|ui| {
            ui.label(RichText::new("More for this game").color(theme::muted(ui)));
            if ui
                .button("Rename this game\u{2026}")
                .on_hover_text(
                    "Rename this game's file. You see exactly what changes first; Undo is in History.",
                )
                .clicked()
            {
                self.game_rename.open(game);
            }
        });
        let button_width = ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0)
            .clamp(140.0, 240.0)
            .min(ui.available_width());
        let button_height = if short_window(ui.ctx()) { 52.0 } else { 64.0 };
        let size = egui::vec2(button_width, button_height);
        let blue = self.simple.simple_navigation();
        ui.horizontal_wrapped(|ui| {
            // Room for a label on two lines, so every button stays one height.
            ui.spacing_mut().button_padding.y = 4.0;
            // This game only, through the existing one-game DAT check (or the
            // existing system choice when the game has no known system). That
            // page explains a missing catalogue and links DAT Catalogues.
            // Read the card's answer first, so this label and the card's
            // pointer to it agree on the frame that answer arrives.
            self.review.verification_guidance.poll(game, ui.ctx());
            let check = super::game_verification_guidance::Action::one_game_check(
                game,
                self.review.verification_guidance.result_for(id),
            );
            let tile = |ui: &mut egui::Ui, icon: NavIcon, label: &str| {
                if blue {
                    super::game_detail_blue::tool_tile(ui, icon, label, size)
                } else {
                    ui.add_sized(size, egui::Button::new(label).wrap())
                }
            };
            use super::game_verification_guidance::Action as Check;
            let says = match check {
                Check::AddCatalogue => {
                    "This game is verified. A catalogue with file names can also name it. Opens your catalogues."
                }
                Check::Review => "This game is verified. Opens its saved result.",
                _ => {
                    "Checks only this game's file against a trusted catalogue. You see a preview first; the file is not read until you confirm."
                }
            };
            if tile(ui, NavIcon::Magnifier, check.label())
                .on_hover_text(says)
                .clicked()
            {
                // No known system: Check Games opens on its system list, not
                // on whichever system was chosen there last.
                let route = check.route(game);
                if super::game_verification_guidance::opens_catalogues_for(&route, game) {
                    self.review.dat_context = Some((id, game.platform.clone()));
                self.review.dat_back = None;
                }
                self.go_verification(route);
            }
            for (icon, label, section) in [
                (NavIcon::Picture, "Artwork, Manuals & Extras", Section::Artwork),
                (NavIcon::Sparkle, "Mods & Patches", Section::Mods),
                (NavIcon::Disk, "Saves & States", Section::Saves),
                (NavIcon::Wrench, "Fix Problems", Section::Problems),
            ] {
                if tile(ui, icon, label).clicked() {
                    self.go(Route::Task { section, game: id });
                }
            }
            if tile(ui, NavIcon::Folder, "Open Folder").clicked() {
                let job = self
                    .activity
                    .queue("Opening the game folder", Route::Game(id), false);
                self.send(job, Command::OpenFolder(game.archive.absolute_path.clone()));
            }
        });
        self.game_rename_card(ui, game);
    }

    /// What playing this game needs at hand: a PICO game's picture book, a
    /// Satellaview broadcast's steps. Nothing for any other game.
    fn detail_play_help(ui: &mut egui::Ui, game: &Game) {
        super::pico_book::show(ui, game);
        super::satellaview_card::show(ui, game);
    }

    /// Picture retry, description, screenshots, saves, documents and the
    /// collapsed disc and ROM evidence.
    fn detail_body(&mut self, ui: &mut egui::Ui, game: &Game, key: &super::artwork::Key) {
        super::hdf_contents::show(ui, game);
        // Blue shows these close to Play instead.
        if !self.simple.simple_navigation() {
            Self::detail_play_help(ui, game);
        }
        if super::psp_iso_analyser::show(ui, game) {
            self.go(Route::Section(Section::Converter));
        }
        let id = game.archive.id;
        if matches!(
            self.artwork.pictures.get(key),
            Some(Picture::Failed(_) | Picture::Unavailable { .. })
        ) && ui.button("Retry picture").clicked()
        {
            self.artwork.retry(key.clone());
        }
        if let Some(description) = self
            .artwork
            .index
            .as_ref()
            .and_then(|index| index.descriptions.get(&id))
        {
            ui.add_space(theme::SPACE_MD);
            ui.label(theme::section_title("About this game"));
            ui.scope(|ui| {
                // Keep long descriptions at a readable line length.
                ui.set_max_width(ui.available_width().min(920.0));
                ui.label(description);
            });
        }
        self.detail_screenshots(ui, game);
        self.save_backups_panel(ui, game);
        self.documents_panel(ui, id, game);
        // Optional online lookup: only an explicit click contacts Hasheous.
        ui.add_space(theme::SPACE_MD);
        ui.label(theme::section_title("Look up online"));
        let reveal = self.hasheous_check.take_reveal(id);
        let view = self.hasheous_check.view(game);
        match super::hasheous_check::show(ui, &view, reveal) {
            Some(super::hasheous_check::Request::Check) => {
                self.hasheous_check.start(game, Some(ui.ctx().clone()));
            }
            Some(super::hasheous_check::Request::Cancel) => self.hasheous_check.cancel(game),
            None => {}
        }
        // Reference material, closed by default, after the useful parts so it
        // never pushes them down.
        if super::dreamcast_ipbin::applies(game)
            || super::wiiu_disc::applies(game)
            || super::saturn_manifest::applies(game)
            || self.hackhash.has_selected_evidence()
        {
            ui.add_space(theme::SPACE_MD);
            egui::CollapsingHeader::new("Disc & ROM evidence")
                .id_salt(("v2_detail_evidence", id))
                .default_open(false)
                .show(ui, |ui| {
                    self.hackhash.show_selected_rom_evidence(ui);
                    super::dreamcast_ipbin::show(ui, game);
                    super::wiiu_disc::show(ui, game);
                    super::saturn_manifest::show(ui, game);
                });
            self.open_patched_copy(ui.ctx());
        }
        // RetroAchievements: only an explicit click contacts the service.
        // After the page's own evidence, whose last lines it would push down.
        ui.add_space(theme::SPACE_MD);
        ui.label(theme::section_title("Achievements"));
        self.retroachievements.show(ui, game);
        // Closed by default and last, so it never moves anything above it.
        self.show_game_doctor(ui, game);
    }

    /// Advanced details: identity, source, media kind, old locations,
    /// saved diagnostics, artwork diagnosis and specialist inspectors.
    fn detail_advanced(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        game: &Game,
        key: &super::artwork::Key,
    ) {
        let id = game.archive.id;
        let key = key.clone();
        // The page's one identity answer; a saved record is labelled as saved.
        if let Some(identity) = self.detail_identity_wording(game) {
            ui.label(format!("Identity: {}", identity.label));
        }
        if let Some(record) = game.dat_exact_label() {
            ui.label(format!("Saved catalogue record: {record}"));
        }
        if let Some(note) = game.title_without_read_note() {
            ui.label(note);
        } else if let Some(from) = library.title_facts.source_of(id, &game.title) {
            let proved = if game.dat_exact.is_some() {
                ""
            } else {
                "Not verified. "
            };
            ui.label(format!(
                "{}. Title from {from}. {proved}The file keeps its name.",
                game.title
            ));
        }
        ui.monospace(format!("Source: {}", game.archive.relative_path.display()));
        ui.monospace(format!("Media kind: {}", game.archive.archive_kind));
        for old in library.historical_for(id) {
            ui.label(format!(
                "Old library location (no action needed): {}",
                old.archive.relative_path.display()
            ));
            if let Some(link) = library.historical_links.get(&old.archive.id) {
                ui.label(format!(
                    "Why EmuWiz treats it as the same game: {}.",
                    link.evidence.describe()
                ));
            }
        }
        if let Some(detail) = self.detail.as_ref().filter(|detail| detail.game == id) {
            ui.label(detail.emulator_status());
            ui.label(&detail.technical);
        }
        if let Some(index) = &self.artwork.index
            && let Some(diagnostic) = index.diagnostic_for(game)
        {
            ui.label(diagnostic);
        }
        ui.label("An installed emulator is not proof that this game can launch. The launch check also rechecks identity, media, firmware and profiles.");
        match self.artwork.pictures.get(&key) {
            Some(Picture::Ready { timings, .. }) => {
                ui.monospace(format!("{timings:#?}"));
            }
            Some(Picture::Failed(error)) => {
                ui.label(error);
            }
            _ => {}
        }
        self.artwork_provenance(ui, id, game.screenscraper.as_ref());
        self.artwork_provider_details(ui, id);
        if crate::tape_analysis_page::is_tape_path(&game.archive.absolute_path)
            && ui.button("Inspect tape").clicked()
        {
            self.go(Route::Task {
                section: Section::Tape,
                game: id,
            });
        }
        if super::archive_inspector::is_supported_archive(&game.archive.archive_kind)
            && ui.button("Inspect archive").clicked()
        {
            self.go(Route::Task {
                section: Section::Advanced,
                game: id,
            });
        }
    }

    /// Technical artwork diagnosis for Advanced details. Never shows a token;
    /// the endpoint is shown as configured, without any user-information part.
    pub(super) fn artwork_provider_details(&self, ui: &mut egui::Ui, id: i64) {
        use archivefs_core::identity_source::romm::connectivity::displayable_endpoint;
        let key = self.artwork.key(id, Kind::Cover);
        let Some(index) = self.artwork.index.as_ref() else {
            ui.label("Artwork: the artwork index is still being prepared.");
            return;
        };
        let source = &index.settings.source;
        let endpoint = if source.url.trim().is_empty() {
            "not configured".to_string()
        } else {
            displayable_endpoint(&source.url)
        };
        ui.label(format!("RomM endpoint: {endpoint}"));
        ui.label(format!(
            "RomM online artwork: {}",
            if source.enabled { "on" } else { "off" }
        ));
        match self.artwork.health.snapshot() {
            Some((state, age)) => ui.label(format!(
                "RomM provider state: {} (last checked {}s ago)",
                state.technical_label(),
                age.as_secs()
            )),
            None => ui.label("RomM provider state: no online request has been needed yet"),
        };
        ui.label(format!(
            "Cover source: {}",
            match index.source(id, Kind::Cover) {
                Some(super::media_sources::Source::Local(path)) =>
                    format!("local file {}", path.display()),
                Some(super::media_sources::Source::Remote { .. }) =>
                    "RomM (remote; served from the local cache when cached)".to_string(),
                None => "none found".to_string(),
            }
        ));
        match self.artwork.pictures.get(&key) {
            Some(Picture::Ready { timings, .. }) => {
                ui.label(format!(
                    "Cached image used: {}",
                    if timings.cache_hit { "yes" } else { "no" }
                ));
            }
            Some(Picture::Unavailable { issue, message }) => {
                ui.label(format!(
                    "An uncached RomM picture exists but could not be fetched: {} ({message})",
                    issue.technical_label()
                ));
            }
            _ => {}
        }
        if let Some(wait) = self.artwork.retry_in(key) {
            ui.label(format!(
                "Automatic retry: in about {}s while this picture stays on screen",
                wait.as_secs()
            ));
        }
    }

    fn save_backups_panel(&mut self, ui: &mut egui::Ui, game: &Game) {
        if !game.archive.absolute_path.exists() {
            return;
        }
        ui.add_space(theme::SPACE_MD);
        ui.collapsing("Saves & Backups", |ui| {
            // The kind of storage this console's saves live on, when it has a
            // recognisable one.
            if let Some(look) = super::card_picture::CardLook::for_system(&game.platform) {
                super::card_picture::with_label(ui, look, 72.0);
            }
            ui.label("Create a local backup of your save before making changes.");
            ui.label("Save files and save states are kept as different kinds of data.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open Saves & States").clicked() {
                    self.go(Route::Task {
                        section: Section::Saves,
                        game: game.archive.id,
                    });
                }
            });
            ui.collapsing("Advanced details", |ui| {
                ui.label("Snapshots are stored locally, hashed on this machine, and published only after the copy is complete.");
                ui.label("EmuWiz will require the emulator to be closed before snapshot or restore work.");
            });
        });
    }

    fn mods_page(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        let now = std::time::Instant::now();
        if self.mods.poll_finder_offer(now) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let platform_of = |id: i64| self.library.game(id).map(|g| g.platform.clone());
        if let Some(id) = game_id.filter(|id| {
            self.mods.finder_offer_needed(*id, now)
                && !platform_of(*id).is_some_and(|platform| {
                    self.mods.offer_finder_on_standalone(*id, &platform, now)
                })
        }) {
            // Read only, no process: does the launched core match a finder
            // profile? The launch request is looked up here (in memory);
            // the file checks run on their own thread. An answer is kept for
            // this game; "could not tell yet" (the game's launch check has
            // not finished) is asked again after a short wait.
            let revalidate = self.mods.take_finder_offer_revalidate(id);
            match self.finder_launch_request(ui.ctx(), id, revalidate) {
                Ok(request) => {
                    self.mods.start_finder_offer_check(id, move || {
                        crate::gui_v2::cheat_finder_page::launch::resolve_launch(request)
                            .ok()
                            .map(|paths| {
                                !matches!(
                                    archivefs_core::cheat_finder::profiles::for_core(&paths.core),
                                    archivefs_core::cheat_finder::profiles::CoreProfiles::NoProfile
                                )
                            })
                    });
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
                Err(_) => {
                    self.mods.set_finder_offer(id, None, now);
                    ui.ctx()
                        .request_repaint_after(crate::gui_v2::mods::FINDER_OFFER_RETRY);
                }
            }
        }
        if self.simple.simple_navigation()
            && let Some(game) = game_id.and_then(|id| self.library.game(id)).cloned()
        {
            if self
                .selected_game_header(ui, &game, &["Game details"])
                .is_some()
            {
                self.go(Route::Game(game.archive.id));
            }
            ui.add_space(theme::SPACE_MD);
        }
        // The game's enhancements belong with its patches: shown here, in
        // place, instead of only on the game's page in Game Library.
        if self.mods.on_game_view()
            && let Some(game) = game_id.and_then(|id| self.library.game(id)).cloned()
            && super::enhancements_panel::applies_to_platform(&game.platform)
        {
            super::enhancements_panel::show_in_place(
                ui,
                &mut self.enhancements,
                game.archive.id,
                &game.archive.absolute_path,
                &game.title,
            );
            ui.add_space(theme::SPACE_MD);
        }
        let selected = game_id.and_then(|id| self.library.game(id));
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        let destination = crate::gui_v2::mods::show_mods_page(
            ui,
            &mut self.mods,
            selected,
            workflows,
            &mut self.activity,
        );
        if let Some(destination) = destination {
            self.go(destination);
        }
        self.open_patched_copy(ui.ctx());
    }

    /// Goes to the patched copy the person asked for: its game page when the
    /// library has it, otherwise the ordinary search of the game folders.
    fn open_patched_copy(&mut self, ctx: &egui::Context) {
        let Some(folder) = super::optical_patch_apply::take_open_request(ctx) else {
            return;
        };
        let known = self
            .library
            .games
            .iter()
            .find(|game| game.archive.absolute_path.starts_with(&folder))
            .map(|game| game.archive.id);
        match known {
            Some(id) => self.go(Route::Game(id)),
            // The copy was just added: wait for the library that lists it.
            None if self.load_job.is_some() || self.library_reload_wanted => {
                super::optical_patch_apply::keep_open_request(ctx, folder);
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            None => self.quick_target(super::quick_actions::QuickTarget::Rescan),
        }
    }

    pub(super) fn launch(&mut self, ui: &mut egui::Ui, game_id: i64) {
        let Some(game) = self.library.game(game_id).cloned() else {
            ui.label("This game is no longer in the current library.");
            if primary(ui, "Return to games") {
                self.go(Route::Section(Section::Games));
            }
            return;
        };
        // Read-only: the live readiness the rest of this page already shows.
        let live_identity = self
            .native_workflows
            .as_ref()
            .and_then(|workflows| workflows.readiness_summary(game_id, &game.archive.absolute_path))
            .map(|summary| (summary.status, summary.identity));
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                // Launch reuses the same bounded cover/platform pipeline as
                // Games and Game Details. It never performs its own artwork
                // lookup or eagerly scans the catalogue.
                self.picture(ui, &game, Kind::Cover, egui::vec2(128.0, 172.0));
                ui.add_space(theme::SPACE_MD);
                ui.vertical(|ui| {
                    ui.heading(game.title_to_read());
                    ui.horizontal(|ui| {
                        self.imagery.platform_icon(ui, &game.platform, 40.0);
                        ui.vertical(|ui| {
                            ui.label(format!("Platform: {}", game.system_name()));
                            ui.label(format!(
                                "Media: {}",
                                media_kind_label(&game.archive.archive_kind)
                            ));
                        });
                    });
                    ui.label(launch_identity_line(game.identified, live_identity));
                });
            });
        });
        ui.add_space(12.0);
        if let Some(route) = self
            .native_workflows
            .as_mut()
            .and_then(|workflows| workflows.show_launch_refusal(ui, game_id))
        {
            self.go(route);
        }
        self.nkit_guidance(ui, &game, true);
        super::kept_copies::launch_offer(self, ui, &game);
        super::computer_play::show(self, ui, &game);
        super::launch_readiness_summary::folder_games::show(self, ui, &game);
        super::launch_readiness_summary::text_damage::show(self, ui, &game);
        if game.checks_pending {
            // The same answer as the Library card and the readiness card.
            let width = ui.available_width().min(360.0);
            Self::pending_play(self, ui, game_id, width);
            return;
        }
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        workflows.note_catalogue_row(&game.archive);
        workflows.note_verified_system(&game, game.dat_exact.is_some());
        let route = workflows.show_launch(
            ui,
            game_id,
            &game.archive.absolute_path,
            game.archive.identity_report.as_ref(),
            &mut self.activity,
        );
        let folder_confirm = workflows.take_folder_confirm();
        let folder_review = workflows.take_folder_review();
        // A Play pressed here while the catalogue results were read starts
        // now by the usual rules, as on the Library card and Game details.
        let shown = workflows
            .shown_readiness(game_id, &game.archive.absolute_path)
            .map(|summary| workflows.compact_of(summary));
        let remembered = shown.and_then(|view| Self::remembered_play_now(self, ui, game_id, &view));
        if let Some(route) = route.or(remembered) {
            self.go(route);
        }
        if let Some(wanted) = folder_confirm {
            self.open_folder_systems(Some(wanted));
        } else if folder_review {
            self.open_folder_systems(None);
        }
    }

    fn emulator_setup(&mut self, ui: &mut egui::Ui) {
        let environment = self.environment.clone();
        let alone = super::setup_target::open_page(ui.ctx(), |is| {
            use archivefs_core::launch::LAUNCH_COMPATIBILITY;
            environment
                .as_ref()
                .is_some_and(|environment| environment.lifecycle.iter().any(|p| is(&p.emulator_id)))
                || LAUNCH_COMPATIBILITY
                    .iter()
                    .any(|system| system.standalone_adapters.iter().any(|id| is(id)))
                || is("RetroArch")
        });
        if let Some(emulator) = &alone
            && let Some(route) =
                super::emulator_centre::one_emulator_header(ui, emulator, environment.as_ref())
        {
            self.go(route);
        }
        // First: without this step nothing else here makes Play work.
        if let Some(route) = self.fetched_first_start_section(ui) {
            self.go(route);
        }
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        let setup_game = setup_game(workflows.setup_for_game, &self.library);
        let panel = setup_game.as_ref().and_then(|game| {
            let rows = environment.as_ref().map_or_else(
                || super::setup_for_game::rows(&game.platform, &[], &Default::default()),
                |environment| {
                    super::setup_for_game::rows(
                        &game.platform,
                        &environment.lifecycle,
                        &environment.retroarch_cores_by_install,
                    )
                },
            );
            super::setup_for_game::emulator_panel(ui, game, &rows)
        });
        // The shared page owns wheel input and keyboard focus reveal.
        // A program chosen since the last setup check is checked again on
        // the check's worker; the card shows "Checking…" until then.
        let answer = workflows.show_setup(ui, environment.as_ref());
        if answer.recheck {
            self.refresh_environment(ui.ctx());
        }
        if answer.open_bios {
            self.go(Route::Section(Section::Firmware));
        }
        self.setup_panel_action(ui.ctx(), panel);
    }

    /// Back to game, Check again or Hide from the "Setting up for" panel.
    fn setup_panel_action(
        &mut self,
        context: &egui::Context,
        action: Option<super::setup_for_game::Action>,
    ) {
        use super::setup_for_game::Action;
        let Some(action) = action else { return };
        match action {
            Action::BackToGame(game) => {
                self.clear_setup_for_game();
                // The Launch page checks readiness again on arrival.
                self.go(Route::Task {
                    section: Section::Launch,
                    game,
                });
            }
            Action::CheckAgain => {
                self.refresh_environment(context);
                if let Some(workflows) = self.native_workflows.as_mut() {
                    workflows.look_for_play_setups_again(context);
                }
            }
            Action::Dismiss => self.clear_setup_for_game(),
            Action::OpenFirmware => self.go(Route::Section(Section::Firmware)),
            // The same start the Download emulator button below makes: the
            // plan is shown there and nothing is installed without approval.
            Action::Download(id) => {
                if let Some(workflows) = self.native_workflows.as_mut() {
                    workflows.app.emulator_download_page.handle(
                        crate::emulator_download_page::EmulatorDownloadPageAction::Resolve(
                            id.to_string(),
                        ),
                        context.clone(),
                    );
                }
            }
        }
    }

    fn clear_setup_for_game(&mut self) {
        if let Some(workflows) = self.native_workflows.as_mut() {
            workflows.setup_for_game = None;
        }
    }

    fn firmware(&mut self, ui: &mut egui::Ui) {
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        let setup_game = setup_game(workflows.setup_for_game, &self.library);
        // The BIOS-for-cores section needs RetroArch's own system folder. The scan is read-only
        // and runs on a worker; it starts here once, when nothing has asked for it yet.
        if matches!(
            workflows.app.emulator_readiness.retroarch_profiles,
            crate::emulator_setup::RetroArchProfilesState::NotScanned
        ) && !cfg!(test)
        {
            workflows.app.start_retroarch_profile_scan(ui.ctx().clone());
        }
        let readiness = &mut workflows.app.emulator_readiness;
        readiness
            .bios_projection_page
            .information()
            .set_installed(readiness.emulator_inventory_page.inventory.as_ref());
        {
            use crate::emulator_setup::RetroArchProfilesState;
            use archivefs_core::emulator_environment::retroarch::{PathPurpose, ResolutionState};
            let dirs: Vec<std::path::PathBuf> = match &readiness.retroarch_profiles {
                RetroArchProfilesState::Ready(discovery) => discovery
                    .environment
                    .profiles
                    .iter()
                    .filter_map(|profile| {
                        profile
                            .paths
                            .iter()
                            .find(|path| {
                                path.purpose == PathPurpose::System
                                    && path.resolution == ResolutionState::ConfiguredResolved
                            })
                            .and_then(|path| path.resolved_path.as_ref())
                            .filter(|path| !path.lossy)
                            .map(|path| std::path::PathBuf::from(&path.display))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            readiness
                .bios_projection_page
                .set_retroarch_system_dirs(dirs);
        }
        let panel = setup_game.as_ref().and_then(|game| {
            if let Some(key) = super::setup_for_game::firmware_key(&game.platform) {
                readiness
                    .bios_projection_page
                    .information()
                    .show_platform_once(game.id, key);
            }
            super::setup_for_game::firmware_panel(ui, game)
        });
        workflows.show_firmware(ui);
        // Files were copied for a RetroArch core, or taken back: look at RetroArch's folders again
        // (a read-only look at RetroArch alone, not the library) so the game cards, which are
        // worked out from that look, answer for what is there now.
        if workflows
            .app
            .emulator_readiness
            .bios_projection_page
            .take_core_files_changed()
            && !matches!(
                workflows.app.emulator_readiness.retroarch_profiles,
                crate::emulator_setup::RetroArchProfilesState::Scanning { .. }
            )
        {
            workflows.app.start_retroarch_profile_scan(ui.ctx().clone());
        }
        let navigation = workflows
            .app
            .emulator_readiness
            .bios_projection_page
            .information()
            .take_navigation();
        match navigation {
            Some(crate::bios_projection_page::FirmwareNavigation::SetupDoctor) => {
                self.go(Route::Section(Section::Setup));
            }
            Some(crate::bios_projection_page::FirmwareNavigation::EmulatorSetup) => {
                self.go(Route::Section(Section::Emulators));
            }
            None => {}
        }
        self.setup_panel_action(ui.ctx(), panel);
    }

    /// "Find missing artwork": counts what has a picture and which configured
    /// provider knows each game without one. Reads only; nothing is
    /// downloaded or written.
    fn show_find_missing_artwork(&mut self, ui: &mut egui::Ui) {
        let id = egui::Id::new("find-missing-artwork-report");
        crate::ui::components::card(ui, |ui| {
            ui.strong("Find missing artwork");
            ui.label("See which games have no picture, and whether RomM or ES-DE knows them.");
            if ui.button("Find missing artwork").clicked() {
                let report = self
                    .artwork
                    .index
                    .as_ref()
                    .map(|index| index.missing_artwork(&self.library))
                    .unwrap_or_default();
                ui.ctx().data_mut(|data| data.insert_temp(id, report));
            }
            let shown: Option<super::media_sources::MissingArtwork> =
                ui.ctx().data(|data| data.get_temp(id));
            if let Some(report) = shown {
                for line in report.lines() {
                    ui.label(line);
                }
            }
        });
    }

    fn sources(&mut self, ui: &mut egui::Ui) {
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        if let Some(route) = workflows.show_sources(ui, &mut self.activity) {
            self.go(route);
        }
        ui.separator();
        self.show_find_missing_artwork(ui);
        ui.separator();
        self.hackhash.show(ui);
        ui.separator();
        self.whdload_names.show(ui);
        ui.separator();
    }

    /// Opened from one game: its system first, marked, with the way back.
    fn dat_page_for_a_game(&mut self, ui: &mut egui::Ui) {
        let Some((game, platform)) = self.review.dat_context.clone() else {
            return;
        };
        let mark = egui::Stroke::new(2.0_f32, ui.visuals().selection.stroke.color);
        egui::Frame::group(ui.style()).stroke(mark).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.heading(format!(
                    "Catalogues for {}",
                    archivefs_core::platform::display_name_for(&platform)
                ));
                let (back, label) = self
                    .review
                    .dat_back
                    .clone()
                    .unwrap_or((Route::ReviewIdentity(game), "Back to the game"));
                if ui.button(label).clicked() {
                    self.review.dat_context = None;
                    self.review.dat_back = None;
                    self.go(back);
                }
            });
            self.dat_page_part(ui, DatPagePart::System);
        });
        ui.add_space(8.0);
        // The file chosen on Rename Games goes through the page's own import
        // (its check, its save, its Undo) once the page is free.
        let free = self.catalogue_page().is_some_and(|page| !page.is_busy());
        if free
            && let Some(path) = self.review.dat_pending_add.take()
            && let Some(page) = self.catalogue_page()
        {
            page.apply(crate::dat_sources_page::DatSourcesPageAction::AddCatalogues { path });
        }
    }

    fn dat_sources(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Verify library games…").clicked() {
                let platform = self
                    .review
                    .dat_context
                    .as_ref()
                    .map(|(_, platform)| platform.to_owned());
                let route =
                    super::identity_review_page::setup_verification_route(platform.as_deref());
                if platform.is_some() {
                    // Opened for one game: a game whose system is unknown sees
                    // the system list, not a system chosen there earlier.
                    self.go_verification(route);
                } else {
                    self.go(route);
                }
            }
            ui.label("Need to rename verified files to their trusted DAT names?");
            if ui.button("Quick Rename").clicked() {
                self.go(Route::RenameGames);
            }
            if ui.button("Identify Games").clicked() {
                if self.review.dat_context.is_some() {
                    // Opened for one game: no stale system from earlier.
                    self.go_verification(Route::Section(Section::Check));
                } else {
                    self.go(Route::Section(Section::Check));
                }
            }
            if ui.button("Advanced Rename").clicked() {
                self.go(Route::Section(Section::Build));
            }
            if ui.button("History & Undo").clicked() {
                self.go(Route::Section(Section::History));
            }
        });
        self.dat_page_part(ui, DatPagePart::Details);
    }

    fn dat_page_part(&mut self, ui: &mut egui::Ui, part: DatPagePart) {
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        let game = self.review.dat_context.as_ref();
        workflows.dat_page_system(game.map(|(_, platform)| platform.clone()));
        if let Some(route) = workflows.show_dat_sources(ui, &mut self.activity, part) {
            self.go(route);
        }
    }

    fn advanced(&mut self, ui: &mut egui::Ui) {
        let archive_games = self.archive_inspector.rows(&self.library);
        let mut inspect_game = None;
        check_scroll(ui, None, |ui| {
            if primary(ui, "Open specialist interface") {
                self.legacy(Section::Advanced);
            }
            ui.separator();
            ui.strong("Archive Inspector");
            ui.label("Review ZIP, 7z and RAR member metadata without extracting anything.");
            if archive_games.is_empty() {
                ui.label("No archive-backed games are currently in the catalogue.");
            } else {
                for row in &archive_games {
                    ui.push_id(("archive-game", row.id), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(match &row.location {
                                Some(location) => {
                                    format!("{} · {} · {location}", row.title, row.media)
                                }
                                None => format!("{} · {}", row.title, row.media),
                            });
                            if ui.button("Inspect contents").clicked() {
                                inspect_game = Some(row.id);
                            }
                        });
                    });
                }
            }
            ui.separator();
            ui.strong("Specialist tools");
            ui.label("Mounts, media-set inspection, storage and journal details remain available in the existing technical interface.");
            ui.add_space(8.0);
            ui.strong("Normal pages");
            if ui.button("Open DAT Catalogues").clicked() {
                self.go(Route::Section(Section::Dat));
            }
            if ui.button("Open Organisation").clicked() {
                self.go(Route::Section(Section::Build));
            }
            if ui.button("Open Tape Inspector").clicked() {
                self.go(Route::Section(Section::Tape));
            }
            ui.collapsing("Advanced details", |ui| {
                ui.label("The specialist interface preserves legacy mount, media, storage and history tools. Opening it changes nothing.");
            });
        });
        if let Some(game) = inspect_game {
            self.go(Route::Task {
                section: Section::Advanced,
                game,
            });
        }
    }

    fn archive_inspector(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        let target = game_id.and_then(|id| {
            self.library.game(id).and_then(|game| {
                super::archive_inspector::ArchiveInspectorTarget::from_game(id, game)
            })
        });
        super::archive_inspector::show(ui, &mut self.archive_inspector, target);
    }

    fn artwork_metadata(&mut self, ui: &mut egui::Ui, selected: Option<i64>) {
        // Like every other page: built once, from the complete library. Built
        // earlier, it lacked the results still being read and was thrown away
        // and made a second time when they arrived.
        self.ensure_artwork_index();
        let library = self.library.clone();
        let mut metadata_changed = false;
        ui.vertical(|ui| {
                ui.label("Review artwork, manuals and supported extras for one game. Provider setup stays in Sources & Providers.");
                if ui
                    .add_enabled(
                        !self.artwork.index_loading && !self.artwork.index_unavailable(),
                        egui::Button::new("Recheck providers"),
                    )
                    .clicked()
                {
                    self.refresh_artwork_index();
                }
                if self.artwork.index_loading {
                    ui.spinner();
                    ui.label("Checking metadata and artwork providers…");
                } else if self.artwork.index_unavailable() {
                    ui.label(super::ARTWORK_STOPPED);
                }
                let Some(game_id) = selected else {
                    let (covers, screenshots, descriptions) = self.artwork.index.as_ref().map_or(
                        (0, 0, 0),
                        |index| (index.covers.len(), index.screenshots.len(), index.descriptions.len()),
                    );
                    ui.heading("Library artwork");
                    ui.label(format!("{covers} covers · {screenshots} games with screenshots · {descriptions} metadata descriptions"));
                    let mut folders = super::local_artwork_folders::configured();
                    let folders_changed = ui.add_enabled_ui(!self.artwork.index_loading, |ui| {
                        super::local_artwork_folders::show(ui, &mut folders)
                    }).inner;
                    if folders_changed {
                        self.refresh_artwork_index();
                    }
                    if ui.button("Configure artwork sources").clicked() {
                        self.go(Route::Section(Section::SourcesProviders));
                    }
                    if library.games.is_empty() {
                        ui.label("No games are available yet. Add or scan a source first.");
                        if primary(ui, "Open Sources") {
                            self.go(Route::Section(Section::Sources));
                        }
                    } else {
                        if library.games.len() > 200 {
                            ui.label("Showing the first 200 games here. Open any other game from Games, then choose Artwork, Manuals & Extras.");
                        }
                        for game in library.games.iter().take(200) {
                            ui.push_id(game.archive.id, |ui| {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    self.picture(ui, game, Kind::Cover, egui::vec2(72.0, 96.0));
                                    ui.vertical(|ui| {
                                        ui.strong(&game.title);
                                        ui.label(game.system_name());
                                        ui.label(self.artwork_summary(game.archive.id, game.screenscraper.is_some()));
                                        if ui.button("View artwork, manuals & extras").clicked() {
                                            self.go(Route::Task { section: Section::Artwork, game: game.archive.id });
                                        }
                                    });
                                });
                                });
                            });
                        }
                    }
                    return;
                };
                let Some(game) = library.game(game_id) else {
                    ui.label("This game is no longer in the current library.");
                    return;
                };
                ui.heading(game.title_to_read());
                ui.label(game.system_name());
                ui.label("Artwork and documents shown here use the selected game's existing identity and association evidence.");
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(ui.ctx().clone()))
                });
                workflows.revalidate_retroarch(ui.ctx());
                let retroarch_scope = workflows.retroarch_bezel_scope();
                let launch_request =
                    workflows.retroarch_bezel_request(game_id, &game.archive.absolute_path);
                if let Some((config, overlays, core)) = retroarch_scope {
                    self.bezel.set_retroarch_scope(Some(config), Some(overlays), core);
                }
                self.bezel.set_launch_request(launch_request);
                ui.heading("Extras");
                self.bezel.set_game(&game.title, &game.platform);
                egui::CollapsingHeader::new("Bezel & decorations")
                    .id_salt(("v2_bezel_panel", game_id))
                    .default_open(false)
                    .show(ui, |ui| super::bezel::show(ui, &mut self.bezel));
                ui.separator();
                ui.horizontal_top(|ui| {
                    self.picture(ui, game, Kind::Cover, egui::vec2(180.0, 240.0));
                    ui.vertical(|ui| {
                        ui.strong("Box art");
                        if self.artwork.index.as_ref().is_some_and(|index| index.source(game_id, Kind::Cover).is_none()) {
                            ui.label("No box art is available for this game.");
                            if ui.button("Configure artwork sources").clicked() {
                                self.go(Route::Section(Section::SourcesProviders));
                            }
                        }
                        self.artwork_provenance(ui, game_id, game.screenscraper.as_ref());
                        ui.strong("Metadata");
                        if let Some(description) = self.artwork.index.as_ref().and_then(|index| index.descriptions.get(&game_id)) {
                            ui.scope(|ui| {
                    // Keep long descriptions at a readable line length.
                    ui.set_max_width(ui.available_width().min(920.0));
                    ui.label(description);
                });
                        } else if let Some(saved) = &game.screenscraper {
                            ui.label(saved.values.synopsis.as_deref().unwrap_or("ScreenScraper metadata is saved for this game."));
                        } else if !game.identified {
                            ui.label("Identity needs review before provider metadata can be matched safely.");
                        } else if self.artwork.index.as_ref().is_some_and(|index| !index.warnings.is_empty()) {
                            ui.label("A metadata provider is unavailable, so this search may be incomplete. Existing local artwork remains usable.");
                        } else {
                            ui.label("No metadata record matched this game.");
                        }
                    });
                });
                self.documents_panel(ui, game_id, game);
                let count = self.artwork.index.as_ref().map_or(0, |index| index.screenshots_of(game_id).len());
                ui.separator();
                ui.heading("Artwork");
                ui.strong("Screenshots");
                if count == 0 {
                    ui.label(if self.artwork.index_loading {
                        "Looking for screenshots…"
                    } else if self.artwork.index_unavailable() {
                        super::ARTWORK_STOPPED
                    } else {
                        "No screenshot is available for this game."
                    });
                } else {
                    for ordinal in 0..count {
                        self.picture(ui, game, Kind::Screenshot(ordinal), egui::vec2(320.0, 220.0));
                    }
                }
                ui.collapsing("Advanced Details", |ui| {
                    ui.monospace(format!("Original path: {}", game.archive.absolute_path.display()));
                    if let Some(saved) = &game.screenscraper {
                        ui.label(format!("ScreenScraper record: {}", saved.receipt.provider_record_id));
                        ui.label(format!("Match evidence: {}", saved.receipt.match_basis));
                    }
                    if let Some(index) = &self.artwork.index {
                        if let Some(Source::Local(path)) = index.source(game_id, Kind::Cover) {
                            ui.monospace(format!("Artwork path: {}", path.display()));
                        }
                        { let resolved = index.resolved_for(game);
                            for (kind, candidate) in &resolved.artwork {
                                ui.label(format!("{kind:?}: {} · {} · cached={}", candidate.provenance.provider.label(), candidate.path.display(), candidate.cached));
                                ui.label(format!("Provenance: {:?}", candidate.provenance));
                            }
                            super::game_detail_blue::metadata_sources(ui, &resolved);
                        }
                        if let Some(diagnostic) = index.diagnostic_for(game) { ui.label(diagnostic); }
                        ui.label(format!("Cover diagnosis: {}", index.explain_cover(&game)));
                        ui.label(format!("Provider lookup: {} ms", index.elapsed_ms));
                        for warning in &index.warnings { ui.label(warning); }
                    }
                });
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(ui.ctx().clone()))
                });
                metadata_changed = workflows.show_metadata_tools(
                    ui,
                    Some((game_id, &game.archive, &game.title, game.screenscraper.as_ref())),
                    &mut self.activity,
                );
            });
        if metadata_changed {
            self.load(false);
        }
    }

    fn artwork_summary(&self, game: i64, screenscraper: bool) -> String {
        let Some(index) = &self.artwork.index else {
            return "Checking providers…".into();
        };
        let cover = index.source(game, Kind::Cover).is_some();
        let screenshots = index.screenshots_of(game).len();
        let metadata = index.descriptions.contains_key(&game) || screenscraper;
        format!(
            "{} · {screenshots} screenshot(s) · {}",
            if cover {
                "Cover ready"
            } else {
                "No cover found"
            },
            if metadata {
                "Metadata ready"
            } else {
                "No metadata match"
            }
        )
    }

    fn artwork_provenance(
        &self,
        ui: &mut egui::Ui,
        game: i64,
        screenscraper: Option<
            &archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment,
        >,
    ) {
        ui.strong("Artwork source");
        let index = self.artwork.index.as_ref();
        if index.and_then(|index| index.covers.get(&game)).is_some_and(|source|
            matches!(source, Source::Remote { record, .. }
                if record.verification == archivefs_core::identity_source::model::ExternalVerification::Stale))
        {
            ui.label("Saved artwork · stale record. RomM's game association needs a refresh. Any displayed picture is saved provider evidence.");
        }
        let resolved_winner =
            index
                .filter(|index| !index.own_cover_held_back(game))
                .and_then(|index| index.resolved.get(&game))
                .and_then(|resolved| {
                    resolved
                        .artwork
                        .get(&archivefs_core::metadata_aggregation::AssetKind::CoverFront)
                });
        if let Some(candidate) = resolved_winner {
            ui.label(format!("Using: {}", candidate.provenance.provider.label()));
            ui.monospace(format!("Source file: {}", candidate.path.display()));
            ui.label(format!(
                "Provider evidence: {}",
                candidate.provenance.detail
            ));
            if candidate.cached {
                ui.label("Artwork is read from this local file. Display thumbnails use a separate cache.");
            }
        } else if let Some(source) = index.and_then(|index| index.source(game, Kind::Cover)) {
            ui.label(match source {
                Source::Local(_) => "Using local artwork".to_string(),
                Source::Remote { .. } => "Using RomM artwork".to_string(),
            });
        }
        if screenscraper.is_some() && index.is_none_or(|index| index.source(game, Kind::Cover).is_none()) {
            ui.label("ScreenScraper metadata is saved for this game.");
        }
        if index.is_some_and(|index| {
            index.source(game, Kind::Cover).is_none() && !index.descriptions.contains_key(&game)
        }) && screenscraper.is_none()
        {
            ui.label("No artwork source matched this game.");
        }
    }

    fn handoff(&mut self, ui: &mut egui::Ui, section: Section) {
        // Launch is a native v2 workflow. Keep a stale or converted launch
        // task from ever falling through to the deliberate legacy subprocess
        // handoff; explicit legacy actions for every other section remain
        // available below.
        if let Some(route) = native_route_for_handoff(section, self.router.current.game()) {
            self.go(route);
            return;
        }
        ui.vertical(|ui| {
            ui.heading("This workflow is available in the existing interface");
            ui.label("This task opens the existing interface in a separate window. GUI v2 stays open so you can return safely.");
            if let Some(game) = self.router.current.game().and_then(|id| self.library.game(id)) { ui.strong(format!("Selected game: {}", game.title)); }
            let action = if section == Section::Launch { "Continue to Play" } else if section == Section::Mods { "Open this game's Mods & Patches" } else { section.action() };
            if primary(ui, action) { self.legacy(section); }
            ui.label("Next: review what EmuWiz found. Opening the workflow does not approve changes or launch a game.");
            ui.separator();
            if ui.button("View games").clicked() { self.go(Route::Section(Section::Games)); }
            if section == Section::Sources {
                ui.label(format!("{} configured game folders are enabled.", self.library.sources));
                if self.library.sources > 0 && ui.add_enabled(self.load_job.is_none() && !self.native_catalogue_writer_busy(), egui::Button::new("Scan configured folders…")).clicked() { self.confirm_scan = true; }
                ui.label("Discovery comes first. You can choose folders manually in the existing workflow if discovery cannot find them.");
            }
            ui.collapsing("Advanced details", |ui| {
                ui.label("Migration status: deliberate legacy handoff. Existing safety checks, previews and confirmations remain authoritative.");
                ui.label("Opening the separate window is an immediate handoff. Jobs started there report progress inside that window, not here.");
                if ui.button("Open full technical interface").clicked() { self.legacy(Section::Advanced); }
            });
        });
    }

    fn converter(&mut self, ui: &mut egui::Ui) {
        ui.label("Queue WUD ↔ WUX here. Disc Conversion · CUE/BIN -> CHD and the existing PSP and ZIP tools are below.");
        if super::wiiu_disc::show_conversion_queue(ui) {
            self.go(Route::Section(Section::History));
        }
        ui.separator();
        crate::optical_conversion_page::show_optical_conversion_page(ui, &mut self.converter);
    }

    fn tape_inspector(&mut self, ui: &mut egui::Ui, game_id: Option<i64>) {
        let selected = game_id.and_then(|id| {
            self.library.game(id).map(|game| {
                (
                    game.title.as_str(),
                    game.archive.absolute_path.as_path(),
                    game.platform.as_str(),
                )
            })
        });
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        workflows.show_tape(ui, selected);
    }

    /// Catalogues and identification in one status: what is going on, the
    /// numbers, and the next step.
    fn show_workflow_status(&mut self, ui: &mut egui::Ui, shown: StatusPart) {
        use crate::workflow_status_view::Ask;
        use archivefs_core::dat::workflow_status::Step;
        self.auto_identify.library_numbers = self.verified_now();
        self.titles_for_dat_catalogues();
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                ui.ctx().clone(),
            ))
        });
        // Before the status is made: after Undo no old number is drawn once.
        self.auto_identify
            .note_lists(workflows.lists_without_system());
        let part = self.auto_identify.status_part();
        let now = std::time::Instant::now();
        match workflows.show_workflow_status(ui, part, shown) {
            Some(Ask::Pause) => self.auto_identify.stop_for_session(),
            Some(Ask::Step(Step::IdentifyAnyway)) => self.auto_identify.identify_anyway(now),
            Some(Ask::Step(Step::ResumeIdentification)) => self.auto_identify.resume(now),
            Some(Ask::Step(Step::SwitchIdentificationOn)) => {
                self.auto_identify.set_enabled(true, now);
                self.preferences_dirty = Some(now);
            }
            Some(Ask::Step(Step::ReadAgain)) => self.auto_identify.count_again(),
            Some(Ask::Step(Step::ChooseMatches)) => {
                self.open_identify_list(super::identify_games_page::Listed::Titles);
            }
            Some(Ask::Step(Step::ChooseSystems | Step::ShowUnused) | Ask::FindCatalogue(_)) => {
                self.go(Route::Section(Section::Dat));
            }
            _ => {}
        }
    }

    fn activities(&mut self, ui: &mut egui::Ui) {
        ui.label("Work continues when you leave this page. No estimated completion time is shown unless it is known.");
        self.show_workflow_status(ui, StatusPart::Whole);
        egui::CollapsingHeader::new("Details")
            .id_salt("activity-status-details")
            .default_open(cfg!(test))
            .show(ui, |ui| {
                self.show_workflow_status(ui, StatusPart::ActivityDetails);
                self.show_auto_identify(ui);
            });
        self.artwork_fill_card(ui);
        self.show_unlisted_catalogues(ui);
        // Work with no job card, as the status bar names it.
        let unlisted = self.unlisted_work();
        for line in &unlisted {
            ui.horizontal(|ui| {
                super::busy_symbol::show(ui);
                ui.label(line);
            });
        }
        if !unlisted.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
        if self.activity.jobs.is_empty()
            && unlisted.is_empty()
            && empty_state(
                ui,
                &mut self.imagery,
                EmptyArt::Mascot,
                "Nothing is running yet",
                "Scans, checks and picture loading appear here while they work, with their result afterwards. Browse your games to get started.",
                Some("Browse my games"),
            )
        {
            self.go(Route::Section(Section::Games));
        }
        let mut destination = None;
        let mut upgrade = false;
        let upgrade_ready = self.library_upgrade_ready();
        if self.activity_attention_only {
            let needing = self.activity.failed();
            ui.horizontal(|ui| {
                ui.strong(if needing == 0 {
                    "No jobs need attention".to_string()
                } else {
                    format!(
                        "Showing {needing} {} that need attention",
                        if needing == 1 { "job" } else { "jobs" }
                    )
                });
                if ui.button("Show all activity").clicked() {
                    self.activity_attention_only = false;
                }
            });
        }
        let attention_only = self.activity_attention_only;
        ui.vertical(|ui| {
            for (id, job) in super::activity::visible_jobs(&self.activity, attention_only) {
                ui.push_id(id, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let card = super::job_card::show(ui, job, false);
                        if card.cancel {
                            job.request_cancel();
                        }
                        if !job.active()
                            && primary(
                                ui,
                                if job.phase == Phase::Failed {
                                    "Return to task / retry"
                                } else {
                                    "View result"
                                },
                            )
                        {
                            destination = Some(job.result.clone());
                        }
                        if job.phase == Phase::Failed && !job.technical.is_empty() {
                            let plain = super::error_summary::plain_error(&job.technical);
                            ui.label(&plain.summary);
                            if plain.needs_upgrade
                                && ui
                                    .add_enabled(
                                        upgrade_ready,
                                        egui::Button::new("Upgrade library"),
                                    )
                                    .clicked()
                            {
                                upgrade = true;
                            }
                        }
                        super::error_summary::details(
                            ui,
                            ("activity_technical", id),
                            &job.technical,
                        );
                    });
                });
            }
        });
        if upgrade {
            self.begin_library_upgrade();
        }
        if let Some(route) = destination {
            self.go(route);
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        use crate::ui::page_kit;
        let mut go = None;
        let mut prompt_upgrade = false;
        ui.checkbox(
            &mut self.settings_expand_all,
            "Show every setting (open all the collapsed sections below)",
        );
        ui.add_space(page_kit::GAP);
        let expand = self.settings_expand_all;
        let collapsible_section =
            |ui: &mut egui::Ui,
             id: &str,
             title: &str,
             _default_open: bool,
             add: &mut dyn FnMut(&mut egui::Ui)| {
                let mut header = egui::CollapsingHeader::new(egui::RichText::new(title).strong())
                    .id_salt(id)
                    .default_open(false);
                if expand {
                    header = header.open(Some(true));
                }
                header.show(ui, |ui| add(ui));
            };
        // Everyday choices first, each in a card of large controls; rarely
        // needed items are collapsed below. Nothing was removed.
        let open = |ui: &mut egui::Ui, title: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
            page_kit::card_frame(ui, |ui| {
                ui.label(egui::RichText::new(title).size(page_kit::H3).strong());
                ui.add_space(8.0);
                add(ui);
            });
            ui.add_space(page_kit::GAP);
        };
        open(
            ui,
            &format!(
                "Text and interface size: {}%",
                (self.simple.ui_scale * 100.0).round() as u32
            ),
            &mut |ui| {
                // First, so recovery from a too-large size is the first thing reached.
                self.interface_scale_controls(ui);
                ui.add_space(8.0);
                ui.label(egui::RichText::new("EmuWiz Blue is the standard view. The Classic view keeps the previous layout and colours. It changes how EmuWiz looks, not what it does.").size(page_kit::BODY));
                let mut classic = !self.simple.enabled;
                if ui.checkbox(&mut classic, "Use the Classic view").changed() {
                    self.simple.enabled = !classic;
                    self.simple.all_tools = false;
                    self.preferences_dirty = Some(std::time::Instant::now());
                }
            },
        );
        open(ui, "About EmuWiz and updates", &mut |ui| {
            super::update_check::show(ui, &mut self.update_check);
        });
        open(ui, "Setup and health", &mut |ui| {
            ui.label(egui::RichText::new("Check that your emulators and the basics are ready, or review what EmuWiz needs.").size(page_kit::BODY));
            ui.horizontal_wrapped(|ui| {
                if page_kit::primary_button(ui, "Emulators").clicked() {
                    go = Some(Route::Section(Section::EmulatorsFamily));
                }
                if page_kit::secondary_button(ui, "Setup & Doctor").clicked() {
                    go = Some(Route::Section(Section::Setup));
                }
                if page_kit::secondary_button(ui, "Platform aliases").clicked() {
                    go = Some(Route::Tool(super::routes::ToolPage::PlatformAliases));
                }
                if page_kit::secondary_button(ui, "Database status").clicked() {
                    go = Some(Route::Tool(super::routes::ToolPage::DatabaseStatus));
                }
                if self.library.upgrade.is_some()
                    && page_kit::primary_button(ui, "Upgrade library").clicked()
                {
                    prompt_upgrade = true;
                }
            });
        });
        open(ui, "Identifying games automatically", &mut |ui| {
            if self
                .auto_identify
                .show_remote_setting(ui, std::time::Instant::now())
            {
                self.preferences_dirty = Some(std::time::Instant::now());
            }
        });
        open(ui, "Beginner guidance", &mut |ui| {
            ui.label(egui::RichText::new("These hints explain EmuWiz terms and suggest next steps. They never remove controls or advanced routes.").size(page_kit::BODY));
            if ui
                .checkbox(&mut self.beginner_hints_enabled, "Show beginner hints")
                .changed()
            {
                self.preferences_dirty = Some(std::time::Instant::now());
            }
            ui.label("Advanced tools remain available in the sidebar and through Advanced Details, even when hints are disabled.");
        });
        open(ui, "Local manuals and guides", &mut |ui| {
            ui.label(egui::RichText::new("EmuWiz checks each game's folder and these optional folders for documents. It never searches the whole filesystem.").size(page_kit::BODY));
            let pick_clicked = page_kit::secondary_button(ui, "Add documentation root").clicked();
            if let Some(root) =
                crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), pick_clicked)
                && !self.document_preferences.roots.contains(&root)
            {
                self.document_preferences.roots.push(root);
                self.document_preferences.roots.sort();
                self.document_cache = None;
                self.preferences_dirty = Some(std::time::Instant::now());
            }
            let mut remove_root = None;
            for (index, root) in self.document_preferences.roots.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(root.display().to_string());
                    if ui.small_button("Remove").clicked() {
                        remove_root = Some(index);
                    }
                });
            }
            if let Some(index) = remove_root {
                self.document_preferences.roots.remove(index);
                self.document_cache = None;
                self.preferences_dirty = Some(std::time::Instant::now());
            }
            ui.label("PDF and CBZ open in your desktop viewer. CBR is recognised but requires an installed viewer that EmuWiz cannot verify.");
        });
        // Rarely needed: collapsed, still one click away.
        collapsible_section(
            ui,
            "settings_portability",
            "Move your setup to another device",
            false,
            &mut |ui| {
                self.setup_portability.render(ui);
            },
        );
        collapsible_section(
            ui,
            "settings_storage",
            "Amiga, storage and kept copies",
            false,
            &mut |ui| {
                self.amiga_hdf_storage.render(ui);
                super::kept_copies::settings(self, ui);
                super::disc_play_settings::show(ui, &mut self.disc_play);
                super::vmu_window::settings(ui);
            },
        );
        collapsible_section(
            ui,
            "settings_naming",
            "Name my games by",
            false,
            &mut |ui| {
                super::naming_settings::show(ui, &mut self.naming);
            },
        );
        collapsible_section(ui, "settings_history", "Play history", false, &mut |ui| {
            super::play_history_settings::show(ui, &mut self.play_history);
        });
        let open_providers = std::mem::take(&mut self.rosetta.setup_from_research);
        if open_providers {
            // Arrived from the Research Centre: bring the section into view (it is opened below), and offer the way back.
            ui.scroll_to_cursor(Some(egui::Align::TOP));
            self.rosetta.back_to_research = true;
        }
        if self.rosetta.back_to_research
            && crate::ui::page_kit::secondary_button(ui, "‹ Back to the Research Centre").clicked()
        {
            self.rosetta.back_to_research = false;
            self.go(Route::Tool(super::routes::ToolPage::ResearchCentre));
        }
        // Opened with egui's own `open`, so it never depends on matching the header's hashed id.
        let mut providers = egui::CollapsingHeader::new(
            egui::RichText::new("AI Providers (for ROSETTA research)").strong(),
        )
        .id_salt("settings_ai_providers")
        .default_open(false);
        if expand || open_providers {
            providers = providers.open(Some(true));
        }
        providers.show(ui, |ui| super::ai_providers::show(ui, &mut self.rosetta));
        collapsible_section(
            ui,
            "settings_shortcuts",
            "Keyboard shortcuts",
            false,
            &mut |ui| {
                super::shortcuts::show_help(ui);
            },
        );
        collapsible_section(
            ui,
            "settings_terms",
            "What do these terms mean?",
            false,
            &mut |ui| {
                ui.label("DAT — a versioned release catalogue used as identity evidence.");
                ui.label("BIOS / firmware — system software an emulator may require.");
                ui.label("Provenance — where a fact came from and when it was observed.");
                ui.label("Verified evidence comes from matching local checks; external evidence comes from a provider and cannot silently override stronger local identity.");
                ui.label("MAME preservation keeps original set relationships; a playing library is a reviewed frontend-oriented projection.");
            },
        );
        ui.add_space(page_kit::GAP);
        if page_kit::primary_button(ui, "Return Home").clicked() {
            go = Some(Route::Home);
        }
        ui.collapsing("Advanced details", |ui| {
            ui.label(format!(
                "Library load: {} ms · {} game records",
                self.library.load_ms,
                self.library.games.len()
            ));
            if let Some(index) = &self.artwork.index {
                ui.label(format!(
                    "Artwork lookup index: {} ms · {} covers",
                    index.elapsed_ms,
                    index.covers.len()
                ));
                for warning in &index.warnings {
                    ui.label(warning);
                }
            }
            ui.label(format!(
                "Artwork workers: {} local + {} remote. Timing details are on each game.",
                super::artwork::LOCAL_WORKERS,
                super::artwork::REMOTE_WORKERS
            ));
            if ui.button("Open existing application settings").clicked() {
                self.legacy(Section::Settings);
            }
        });
        if prompt_upgrade {
            self.show_library_upgrade_prompt();
        } else if let Some(route) = go {
            self.go(route);
        }
    }
}

pub(super) fn native_route_for_handoff(section: Section, game: Option<i64>) -> Option<Route> {
    (section == Section::Launch).then(|| {
        game.map_or(Route::Section(Section::Games), |game| Route::Task {
            section: Section::Launch,
            game,
        })
    })
}

pub(super) fn duplicate_readiness_label(
    readiness: &archivefs_core::repair::GroupQuarantineReadiness,
) -> &'static str {
    use archivefs_core::repair::GroupQuarantineReadiness;

    match readiness {
        GroupQuarantineReadiness::Safe => "Exact duplicate · safe to preview",
        GroupQuarantineReadiness::NeedsReview(_) => "Review needed · no automatic action",
        GroupQuarantineReadiness::Blocked(_) => "Blocked from automatic action",
    }
}

/// Button label for the RomM sample preview, from the real sample size.
pub(super) fn romm_preview_button_label(games: usize) -> String {
    format!("Preview import (first {games} games)")
}

/// A short, friendly hint for telling same-title games apart. Prefers a file
/// name that says more than the title; otherwise names the *source* the copy
/// lives in (the last two folders of its scan root), which is what actually
/// differs between duplicates of one file. Never a full path.
pub(super) fn disambiguating_hint(
    title: &str,
    relative_path: &std::path::Path,
    absolute_path: &std::path::Path,
) -> Option<String> {
    let name = relative_path.file_name()?.to_string_lossy().into_owned();
    let stem = relative_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !stem.eq_ignore_ascii_case(title.trim()) {
        return Some(format!("File: {name}"));
    }
    let root = absolute_path
        .to_string_lossy()
        .strip_suffix(relative_path.to_string_lossy().as_ref())
        .map(|root| std::path::PathBuf::from(root.trim_end_matches('/')));
    if let Some(root) = root {
        let names: Vec<_> = root
            .components()
            .filter_map(|part| match part {
                std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if !names.is_empty() {
            let tail = &names[names.len().saturating_sub(2)..];
            return Some(format!("Source: {}", tail.join("/")));
        }
    }
    let folder = relative_path
        .parent()?
        .file_name()?
        .to_string_lossy()
        .into_owned();
    (!folder.is_empty()).then(|| format!("Folder: {folder}"))
}

/// Width really visible to the right of the cursor. The page scroller's own
/// available width and clip rectangle can both be inflated by content wider
/// than its viewport, so the window's right edge (less the scroll bar and
/// panel margin) bounds them as well.
fn visible_width(ui: &egui::Ui) -> f32 {
    bounded_visible_width(
        ui.available_width(),
        ui.clip_rect().right() - ui.cursor().min.x,
        ui.ctx().content_rect().right() - ui.cursor().min.x - VIEWPORT_RIGHT_MARGIN,
    )
}

/// Scroll bar plus central-panel margin at the window's right edge.
const VIEWPORT_RIGHT_MARGIN: f32 = 16.0;

fn bounded_visible_width(available: f32, clip: f32, window: f32) -> f32 {
    available.min(clip).min(window).max(0.0)
}

/// Blue Game Details columns `(left, right, gap)` for a visible width, or
/// `None` to use the stacked layout.
fn game_columns(blue: bool, visible: f32) -> Option<(f32, f32, f32)> {
    if !blue || visible < super::game_detail_blue::SIDE_BY_SIDE_MIN_WIDTH {
        return None;
    }
    let gap = 20.0;
    let right = (visible * 0.3).clamp(360.0, 440.0);
    Some((visible - right - gap, right, gap))
}

/// The button made for the notice that is showing: only while the notice's
/// message is the one the button was made for.
fn notice_button<'a>(
    action: Option<&'a (String, Route, String)>,
    shown_message: &str,
) -> Option<(&'a str, &'a Route)> {
    action
        .filter(|(_, _, message)| message == shown_message)
        .map(|(label, route, _)| (label.as_str(), route))
}

/// Whether a finished ("Done") notice may show on `current`: the first page it
/// shows on is the page it came from; on another page it is not shown.
fn done_notice_visible(
    origin: &mut Option<(String, Route)>,
    message: &str,
    current: &Route,
) -> bool {
    match origin {
        Some((shown, page)) if shown == message => page == current,
        _ => {
            *origin = Some((message.to_owned(), current.clone()));
            true
        }
    }
}

#[cfg(test)]
mod game_columns_tests {
    use super::game_columns;

    #[test]
    fn inflated_available_width_cannot_choose_two_columns() {
        // Real window: layout reported ~1116 while ~1078 was visible.
        assert_eq!(game_columns(true, 1078.0), None);
        assert_eq!(game_columns(false, 1600.0), None);
    }

    #[test]
    fn the_window_edge_bounds_an_inflated_scroller() {
        // Scroller reports 1117 both ways; the window leaves 1070.
        let width = super::bounded_visible_width(1117.0, 1117.0, 1070.0);
        assert_eq!(width, 1070.0);
        assert_eq!(game_columns(true, width), None);
    }

    #[test]
    fn columns_always_fit_inside_the_visible_width() {
        for visible in [1100.0_f32, 1280.0, 1500.0, 1900.0] {
            let (left, right, gap) = game_columns(true, visible).unwrap();
            assert!((left + gap + right - visible).abs() < 0.01);
            assert!(left > 0.0 && right >= 360.0);
        }
    }
}

/// Identity line in the Launch header. Saved verification is only one source
/// of identity; when the live readiness read the game file's own identity
/// (strong local identity), say so rather than claiming review is needed.
fn launch_identity_line(
    identified: bool,
    live: Option<(
        super::launch_readiness_summary::ReadinessPresentationState,
        super::launch_readiness_summary::IdentitySummary,
    )>,
) -> &'static str {
    use super::launch_readiness_summary::{IdentitySummary, ReadinessPresentationState};
    if identified {
        return "Verified identity is available";
    }
    match live {
        Some((
            ReadinessPresentationState::Ready | ReadinessPresentationState::ReadyWithWarnings,
            IdentitySummary::StrongLocal,
        )) => "Identity read from the game file. No saved catalogue check yet.",
        _ => "Game identity needs review",
    }
}

#[cfg(test)]
mod launch_identity_line_tests {
    use super::launch_identity_line;
    use crate::gui_v2::launch_readiness_summary::{
        IdentitySummary::{LaunchableWithWarning, NeedsReview, StrongLocal},
        ReadinessPresentationState::{Checking, NeedsIdentityReview, Ready, ReadyWithWarnings},
    };

    const NEUTRAL: &str = "Identity read from the game file. No saved catalogue check yet.";

    #[test]
    fn live_ready_identity_without_saved_check_is_neutral() {
        assert_eq!(
            launch_identity_line(false, Some((Ready, StrongLocal))),
            NEUTRAL
        );
        assert_eq!(
            launch_identity_line(false, Some((ReadyWithWarnings, StrongLocal))),
            NEUTRAL
        );
    }

    #[test]
    fn unknown_or_review_states_still_need_review() {
        let review = "Game identity needs review";
        assert_eq!(launch_identity_line(false, None), review);
        assert_eq!(
            launch_identity_line(false, Some((Checking, NeedsReview))),
            review
        );
        assert_eq!(
            launch_identity_line(false, Some((NeedsIdentityReview, NeedsReview))),
            review
        );
        assert_eq!(
            launch_identity_line(false, Some((Ready, NeedsReview))),
            review
        );
    }

    #[test]
    fn launchable_with_warning_keeps_the_cautious_wording() {
        let review = "Game identity needs review";
        assert_eq!(
            launch_identity_line(false, Some((Ready, LaunchableWithWarning))),
            review
        );
        assert_eq!(
            launch_identity_line(false, Some((ReadyWithWarnings, LaunchableWithWarning))),
            review
        );
    }

    #[test]
    fn saved_identity_keeps_the_verified_line() {
        assert_eq!(
            launch_identity_line(true, None),
            "Verified identity is available"
        );
    }
}

#[cfg(test)]
mod disambiguation_tests {
    use super::disambiguating_hint;
    use std::path::Path;

    #[test]
    fn a_file_name_that_only_repeats_the_title_and_has_no_source_adds_nothing() {
        assert_eq!(
            disambiguating_hint(
                "Example Game",
                Path::new("Example Game.iso"),
                Path::new("Example Game.iso")
            ),
            None
        );
    }

    #[test]
    fn a_differing_file_name_is_shown() {
        assert_eq!(
            disambiguating_hint(
                "Sonic",
                Path::new("megadrive/Sonic (Rev A).zip"),
                Path::new("/mnt/games/roms/megadrive/Sonic (Rev A).zip")
            ),
            Some("File: Sonic (Rev A).zip".into())
        );
    }

    #[test]
    fn identical_copies_in_two_sources_are_told_apart_by_their_source() {
        let relative = Path::new("snes/'89 Dennou Kyuusei Uranai (Japan).zip");
        let first = disambiguating_hint(
            "'89 Dennou Kyuusei Uranai (Japan)",
            relative,
            Path::new("/mnt/games/roms/snes/'89 Dennou Kyuusei Uranai (Japan).zip"),
        );
        let second = disambiguating_hint(
            "'89 Dennou Kyuusei Uranai (Japan)",
            relative,
            Path::new("/mnt/usbdrive/games/snes/'89 Dennou Kyuusei Uranai (Japan).zip"),
        );
        assert_eq!(first.as_deref(), Some("Source: games/roms"));
        assert_eq!(second.as_deref(), Some("Source: usbdrive/games"));
        assert_ne!(first, second);
    }
}

/// Game Details' link to the system-wide Check Games tally. It must never
/// share the card's "View verification result" label: that one opens this
/// game's own saved result.
pub(super) fn system_check_summary_label(platform: &str) -> String {
    if platform.trim().is_empty() {
        "View Check Games summary".into()
    } else {
        format!(
            "View {} check summary",
            archivefs_core::platform::display_name_for(platform)
        )
    }
}

/// The game a setup page was opened for, while it is still in the library.
fn setup_game(
    game: Option<i64>,
    library: &super::library::Library,
) -> Option<super::setup_for_game::SetupGame> {
    let id = game?;
    let found = library.game(id)?;
    Some(super::setup_for_game::SetupGame {
        id,
        title: found.title.clone(),
        platform: found.platform.clone(),
    })
}

#[cfg(test)]
mod notice_dismiss_tests {
    use super::{done_notice_visible, notice_button};
    use crate::gui_v2::routes::Route;
    #[test]
    fn a_notice_button_belongs_to_its_own_message_only() {
        let made = (
            "Open Rename Games".to_string(),
            Route::RenameGames,
            "one".to_string(),
        );
        assert_eq!(
            notice_button(Some(&made), "one"),
            Some(("Open Rename Games", &Route::RenameGames))
        );
        assert_eq!(notice_button(Some(&made), "another notice"), None);
        assert_eq!(notice_button(None, "one"), None);
    }

    #[test]
    fn a_finished_notice_shows_only_on_the_page_it_came_from() {
        let mut origin = None;
        assert!(done_notice_visible(
            &mut origin,
            "Renamed 3",
            &Route::RenameGames
        ));
        assert!(done_notice_visible(
            &mut origin,
            "Renamed 3",
            &Route::RenameGames
        ));
        assert!(!done_notice_visible(&mut origin, "Renamed 3", &Route::Home));
        // A different finished message starts on whatever page shows it.
        assert!(done_notice_visible(&mut origin, "Scan done", &Route::Home));
        assert!(!done_notice_visible(
            &mut origin,
            "Scan done",
            &Route::RenameGames
        ));
    }

    #[test]
    fn the_notice_puts_its_dismiss_button_before_the_long_technical_text() {
        let source = include_str!("pages.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        let button = code.find("\"Dismiss\"").unwrap();
        let details = code.find("\"notice_technical\"").unwrap();
        assert!(button < details);
    }
}

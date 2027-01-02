//! The Review Identity screen: why a game did not verify automatically, and
//! what the person can do about it. Browsing it is read-only; the only
//! mutation is the explicit, confirmed "Choose system" action, which goes
//! through the canonical manual platform assignment.
use super::{
    App,
    activity::CancelPolicy,
    backend::Command,
    identity_review::{
        DatKnowledge, DumpQuality, Review, ReviewState, provenance_text, review_for,
    },
    library::Game,
    routes::{Route, Section},
};
use archivefs_core::dat::library_identity_summary::DatVerificationState;
use eframe::egui;
use std::path::Path;

mod contextual_actions;
pub(super) mod get_catalogue;
pub(super) mod selected_evidence;

/// Heights for the Choose system window's two scrolling parts: the system
/// list and, once a system is picked, the confirmation text. Together with
/// the fixed rows they always fit the window, so the buttons stay on screen.
/// Measured on Fox (jobs 20261204T040157, T042446, T045335): this window
/// is never taller than about 530 px, whatever the screen height (top 85
/// and bottom 615 at 700; top 160 and bottom 690 at 850), and content past
/// that is not drawn at all. That fixed cap is why Confirm was clipped at
/// 900 px in the field. Title, margins and the fixed rows take about 340,
/// so the list and the scrolling text share at most 170 px: the split that
/// kept both buttons on screen at 1000x700. Shorter screens get less.
pub(super) fn choose_system_heights(screen_height: f32, selected: bool) -> (f32, f32) {
    const FIXED: f32 = 530.0;
    if selected {
        let room = (screen_height - FIXED).clamp(120.0, 170.0);
        let list = (room * 0.3).clamp(48.0, 120.0);
        (list, (room - list).clamp(72.0, 420.0))
    } else {
        // Unchanged from before a system is picked.
        ((screen_height - 330.0).clamp(80.0, 260.0), 0.0)
    }
}

#[cfg(test)]
mod dat_freshness_tests;

/// The system picker: nothing is preselected and nothing changes until the
/// person confirms.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SystemChoice {
    pub query: String,
    pub selected: Option<&'static str>,
}

/// A platform's identity tally, from the same state function every page uses.
/// Its parts add up to the platform's number in [`Library::totals`]: games
/// known to be missing are in none.
///
/// [`Library::totals`]: super::library::Library::totals
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CheckSummary {
    pub verified: usize,
    pub matched: usize,
    pub need_choice: usize,
    /// Not verified yet: data may exist, but nothing has been compared yet.
    pub not_checked: usize,
    /// No usable identification data is installed for this platform.
    pub no_data: usize,
    /// The data was searched (or the file could not be read) and nothing matched.
    pub no_match: usize,
    /// The games that failed automatic verification, in library order.
    pub rows: Vec<(i64, &'static str)>,
}

pub(super) fn summarize_platform(
    library: &super::library::Library,
    platform: &str,
) -> CheckSummary {
    let mut summary = CheckSummary::default();
    for game in library.games.iter().filter(|game| {
        game.platform == platform && !game.may_be_missing() && game.counts_as_a_game()
    }) {
        let review = review_for(game, &library.identity_context, None);
        match review.state {
            ReviewState::Verified(_) => {
                summary.verified += 1;
                continue;
            }
            ReviewState::ReferenceMatched => {
                summary.matched += 1;
                continue;
            }
            ReviewState::Conflict { .. }
            | ReviewState::Ambiguous { .. }
            | ReviewState::NoSystem => {
                summary.need_choice += 1;
            }
            ReviewState::NotCompared => summary.not_checked += 1,
            ReviewState::NoData { .. } => summary.no_data += 1,
            ReviewState::NoMatch(_) => summary.no_match += 1,
        }
        summary.rows.push((game.archive.id, review.list_label()));
    }
    summary
}

#[derive(Default)]
pub(super) struct ReviewUi {
    /// Read-only Game Details guidance; separate from identity decisions.
    pub verification_guidance: super::game_verification_guidance::State,
    /// Recorded DAT answer for `knowledge_for`, once loaded.
    pub knowledge: Option<DatKnowledge>,
    pub knowledge_for: Option<i64>,
    pub knowledge_job: Option<u64>,
    /// The game the running read is for (a read can start from Game Details).
    pub knowledge_requested: Option<i64>,
    /// Reading it failed for this game: said, and read again when asked.
    pub knowledge_failed: Option<i64>,
    pub choosing: Option<SystemChoice>,
    pub assign_job: Option<(u64, i64)>,
    /// The system choices History lists (its page state is taken while it draws).
    pub history_choices: super::history_system_choices::State,
    pub history_emulator_versions: super::history_emulator_versions::State,
    pub removed_catalogues: super::history_removed_catalogues::State,
    /// "Get the catalogue and check this game", and what it last said.
    pub get_catalogue: get_catalogue::State,
    /// Set when a setup page was opened from a review, so it can offer a way back.
    pub dat_context: Option<(i64, String)>,
    /// Where "back" goes and what it says, when the setup page was opened
    /// from somewhere other than one game (Rename Games): then `dat_context`
    /// holds no single game (id 0).
    pub dat_back: Option<(Route, &'static str)>,
    /// A catalogue file the person chose on Rename Games: the catalogue page
    /// imports it as soon as it is free.
    pub dat_pending_add: Option<std::path::PathBuf>,
}

impl ReviewUi {
    /// Forget what was loaded so the next view re-reads it (for example after
    /// returning from identification-data setup).
    pub(super) fn invalidate(&mut self) {
        self.knowledge = None;
        self.knowledge_for = None;
        self.knowledge_job = None;
        self.knowledge_requested = None;
        self.knowledge_failed = None;
    }
}

/// How many systems the picker lists at once.
const MAX_CHOICES: usize = 12;

/// Canonical systems matching `query`, plus how many matched in all.
pub(super) fn system_choices(query: &str) -> (Vec<(&'static str, &'static str)>, usize) {
    let needle = query.trim().to_lowercase();
    let all: Vec<_> = archivefs_core::platform::canonical_ids()
        .into_iter()
        .map(|id| (id, archivefs_core::platform::display_name_for(id)))
        .filter(|(id, name)| {
            needle.is_empty()
                || name.to_lowercase().contains(&needle)
                || id.to_lowercase().contains(&needle)
        })
        .collect();
    let total = all.len();
    (all.into_iter().take(MAX_CHOICES).collect(), total)
}

/// Read-only: the recorded DAT answer for one library item.
pub(super) fn knowledge_at(
    database_path: &Path,
    archive_id: i64,
) -> Result<Option<DatKnowledge>, String> {
    let catalogues = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path))
        .unwrap_or_default();
    knowledge_with_catalogues(database_path, archive_id, &catalogues)
}

pub(super) fn knowledge_with_catalogues(
    database_path: &Path,
    archive_id: i64,
    catalogues: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
) -> Result<Option<DatKnowledge>, String> {
    let database = archivefs_core::Database::open_read_only(database_path)
        .map_err(|error| error.to_string())?;
    let mut all = Vec::new();
    let mut by_older = Vec::new();
    for persisted in database
        .library_dat_identities_for_item(archive_id)
        .map_err(|error| error.to_string())?
    {
        let source = catalogues.get(&persisted.source.source_id);
        if let Some(known) = known_by_older(&database, archive_id, &persisted, source)? {
            by_older.push(known);
            continue;
        }
        let Some(source) = source else {
            continue;
        };
        if let Some(mut summary) = database
            .library_dat_identity_summary_for_item(
                archive_id,
                &persisted.source.source_id,
                None,
                source.revision.as_deref(),
                true,
            )
            .map_err(|error| error.to_string())?
        {
            source.check_saved_identity(&mut summary);
            // Browsing saved evidence cannot renew an unavailable, changed or
            // unproven audit. Full per-source history remains in the DAT panel.
            if summary.provenance_freshness
                == archivefs_core::dat::library_identity_summary::DatProvenanceFreshness::Current
            {
                let mut known = DatKnowledge::from_summary(&summary);
                known.saved = Some(Box::new(persisted.clone()));
                all.push(known);
            }
        }
    }
    // An older revision speaks only where no list in use verifies the game.
    if !(all.iter())
        .any(|one| matches!(one.state, DatVerificationState::VerifiedSingleMatch { .. }))
    {
        all.append(&mut by_older);
    }
    Ok(DatKnowledge::best(all))
}

/// What a match says that an earlier revision of its catalogue made: it stands
/// until the game is checked again, and the page names that revision.
fn known_by_older(
    database: &archivefs_core::Database,
    archive_id: i64,
    saved: &archivefs_core::dat::library_identity_summary::PersistedLibraryDatIdentity,
    source: Option<&archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
) -> Result<Option<DatKnowledge>, String> {
    use archivefs_core::dat::library_identity_summary::DatProvenanceFreshness;
    let older = match source {
        Some(now) => {
            let (then, now) = (&saved.source.catalogue_sha256, &now.sha256);
            then.is_some() && now.is_some() && then != now
        }
        None => archivefs_core::is_of_a_kept_list(&saved.source.source_id),
    };
    if !older
        || !matches!(
            saved.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        )
    {
        return Ok(None);
    }
    let revision = saved.source.source_revision.as_deref();
    let summary = database
        .library_dat_identity_summary_for_item(
            archive_id,
            &saved.source.source_id,
            None,
            revision,
            true,
        )
        .map_err(|error| error.to_string())?
        .filter(|summary| summary.provenance_freshness == DatProvenanceFreshness::Current);
    Ok(summary.map(|summary| {
        let mut known = DatKnowledge::from_summary(&summary);
        known.source_name = match revision {
            Some(revision) => format!("{}, earlier revision {revision}", known.source_name),
            None => format!("{}, an earlier revision", known.source_name),
        };
        known.saved = Some(Box::new(saved.clone()));
        known
    }))
}

/// A completed per-game lookup supersedes the library's older DAT flag.
/// Independent file evidence still goes through the canonical review function.
/// The live evidence block and blocker note for one game. `live` is the
/// finished live inspection (path, identity report, structural facts), used
/// only when it is for this exact file and no report is saved. The blocker
/// note uses the Launch page's inputs (recorded platform hint plus the report)
/// and is withheld for any resolved review state.
pub(super) fn extras_for(
    game: &Game,
    review: &Review,
    live: Option<(
        &Path,
        &archivefs_core::game_identity::GameIdentityReport,
        &[archivefs_core::content_evidence::ContentEvidence],
    )>,
) -> selected_evidence::Extras {
    let saved = game
        .archive
        .identity_report
        .as_ref()
        .filter(|report| report.archive_path == game.archive.absolute_path);
    let live = live.filter(|(path, ..)| *path == game.archive.absolute_path);
    let unresolved = !matches!(
        review.state,
        ReviewState::Verified(_)
            | ReviewState::ReferenceMatched
            | ReviewState::Conflict { .. }
            | ReviewState::Ambiguous { .. }
    );
    let report = live.map(|(_, report, _)| report).or(saved);
    let reason = crate::emulator_setup::readiness_input::identity_unknown_reason(
        Some(&game.archive.absolute_path),
        report,
        Some(
            game.archive
                .platform
                .as_deref()
                .filter(|platform| *platform != super::library::UNKNOWN_PLATFORM),
        ),
    );
    selected_evidence::Extras {
        live_lines: live
            .filter(|_| saved.is_none())
            .map(|(_, report, facts)| selected_evidence::live_evidence_lines(report, facts))
            .unwrap_or_default(),
        blocker_note: (unresolved && !reason.has_identity_screen())
            .then(|| format!("{}: {}", reason.banner_title(), reason.banner_body())),
    }
}

fn review_with_current_knowledge(
    game: &Game,
    context: &super::library::IdentityContext,
    knowledge: Option<&DatKnowledge>,
) -> Review {
    let mut current = game.clone();
    current.dat_exact = None;
    review_for(&current, context, knowledge)
}

/// What the page says about the game's system: the catalogue that confirms it
/// while the match is current, otherwise where it was recorded from.
pub(super) fn current_system_note(game: &Game, state: &ReviewState) -> String {
    game.system_confirmed_note()
        .filter(|_| matches!(state, ReviewState::Verified(facts) if !facts.by_file_evidence))
        .map_or_else(
            || system_source_note(game.archive.platform_source.as_deref()).to_string(),
            |note| format!("{note}."),
        )
}

/// Where the recorded system came from, in words.
pub(super) fn system_source_note(source: Option<&str>) -> &'static str {
    match source {
        Some(archivefs_core::MANUAL_PLATFORM_SOURCE) => "You chose this system.",
        Some("header_identity") => "Detected from the file's own header.",
        Some("archive_member_structure") => {
            "Detected from bounded structure inside the ZIP; this does not identify the game or verify a catalogue match."
        }
        Some(archivefs_core::DISC_LAYOUT_PLATFORM_SOURCE) => {
            "Filed by the layout of the disc image in the ZIP: it is an Xbox 360 one. This does not verify the game."
        }
        Some("verified_dat") | Some("verified_dat+romm") => {
            "Established by a verified catalogue match."
        }
        Some("source_assignment") => "Assigned to this folder in Sources.",
        Some("folder_alias") | Some("custom_folder_alias") => "Taken from the folder name.",
        Some(_) => "Detected automatically.",
        None => "How this system was set is not recorded.",
    }
}

/// Said before a choice that goes against what EmuWiz read from the game
/// itself or found in a catalogue. The choice stays the person's.
fn against_the_game_itself(current: &str, source: Option<&str>, chosen: &str) -> Option<String> {
    let source = source?;
    let id = |name| archivefs_core::canonical_platform_for_alias(name).unwrap_or(name);
    if source == archivefs_core::MANUAL_PLATFORM_SOURCE
        || archivefs_core::system_is_only_from_a_folder(source)
        || id(current) == id(chosen)
    {
        return None;
    }
    Some(format!(
        "EmuWiz has better evidence than a folder name that this is a {} game. You can still choose {}.",
        archivefs_core::platform::display_name_for(id(current)),
        archivefs_core::platform::display_name_for(id(chosen)),
    ))
}

#[cfg(test)]
#[test]
fn a_choice_against_the_game_itself_is_said_and_never_refused() {
    let said = |source, chosen| against_the_game_itself("Xbox360", source, chosen);
    let words = said(Some("disc_image_layout"), "Xbox").expect("said");
    assert!(words.contains("You can still choose"), "{words}");
    assert_eq!(said(Some("disc_image_layout"), "Xbox360"), None);
    assert_eq!(said(Some("confirmed_folder"), "Xbox"), None);
    assert_eq!(
        said(Some(archivefs_core::MANUAL_PLATFORM_SOURCE), "Xbox"),
        None
    );
    assert_eq!(said(None, "Xbox"), None);
}

/// Removes the person's own system choice; the canonical clear restores the
/// automatic assignment that was recorded before it, if any.
pub(super) fn clear_system_at(database_path: &Path, archive_path: &Path) -> Result<(), String> {
    crate::platform_source_actions::apply_platform_action_at(
        database_path,
        archive_path,
        &crate::platform_source_actions::PlatformAction::Clear,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// The explicit system choice, through the canonical manual assignment. Only a
/// system from the registry is accepted: nothing is guessed or typed freehand.
pub(super) fn assign_system_at(
    database_path: &Path,
    archive_path: &Path,
    platform_id: &str,
) -> Result<(), String> {
    if !archivefs_core::platform::canonical_ids().contains(&platform_id) {
        return Err("That is not a system EmuWiz knows.".into());
    }
    crate::platform_source_actions::apply_platform_action_at(
        database_path,
        archive_path,
        &crate::platform_source_actions::PlatformAction::Set(platform_id.to_string()),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn file_name(game: &Game) -> String {
    game.archive.relative_path.file_name().map_or_else(
        || game.title.clone(),
        |name| name.to_string_lossy().into_owned(),
    )
}

impl App {
    /// Where a person goes to set up identification data for `game`'s system,
    /// remembering which game they came from.
    pub(super) fn open_identification_data(&mut self, game: i64, platform: &str) {
        self.review.dat_context = Some((game, platform.to_string()));
        self.review.dat_back = None;
        self.go(Route::Section(Section::Dat));
    }

    /// The same, from a page about no single game (Rename Games): the system
    /// first, with the way back to `back`.
    pub(super) fn open_catalogue_for_system(
        &mut self,
        platform: &str,
        back: (Route, &'static str),
    ) {
        self.review.dat_context = Some((0, platform.to_string()));
        self.review.dat_back = Some(back);
        self.go(Route::Section(Section::Dat));
    }

    /// Starts the read-only read of what EmuWiz has saved about this game,
    /// unless it is loaded or loading.
    pub(super) fn ensure_identity_knowledge(&mut self, id: i64) {
        if self.review.knowledge_for != Some(id)
            && self.review.knowledge_job.is_none()
            && self.review.knowledge_failed != Some(id)
        {
            self.review.knowledge_requested = Some(id);
            let job = self.activity.queue_with(
                "Reading what EmuWiz knows about this game",
                Route::ReviewIdentity(id),
                CancelPolicy::NotCancellable,
            );
            self.review.knowledge_job = Some(job);
            self.send(job, Command::LoadIdentityKnowledge { archive_id: id });
        }
    }

    /// "Read again" after a failed read, wherever the read was started: forgets
    /// the failure for this game and starts exactly one new read.
    pub(super) fn read_identity_again(&mut self, id: i64) {
        if self.review.knowledge_failed == Some(id) {
            self.review.knowledge_failed = None;
        }
        self.ensure_identity_knowledge(id);
    }

    pub(super) fn review_identity(&mut self, ui: &mut egui::Ui, id: i64) {
        let library = self.library.clone();
        let Some(game) = library.game(id) else {
            ui.heading("Review identity");
            ui.label("This game is not in the current game list. It may have moved or its folder may be disconnected.");
            if ui.button("Return to games").clicked() {
                self.go(Route::Section(Section::Games));
            }
            return;
        };
        self.ensure_identity_knowledge(id);
        let failed = self.review.knowledge_failed == Some(id);
        let loaded = self.review.knowledge_for == Some(id);
        let knowledge = loaded.then(|| self.review.knowledge.clone()).flatten();
        let review =
            review_with_current_knowledge(game, &library.identity_context, knowledge.as_ref());
        let extras = self.identity_extras(game, &review);
        let mut route = None;
        let mut choose_system = false;
        let mut clear_system = false;
        let mut title_action = None;
        let mut contextual_action = None;
        egui::ScrollArea::vertical()
            .id_salt(("v2_review_identity", id))
            .show(ui, |ui| {
                ui.heading("Review identity");
                ui.strong(file_name(game));
                ui.label(if game.platform == super::library::UNKNOWN_PLATFORM {
                    "System not chosen yet".to_string()
                } else {
                    game.platform.clone()
                });
                ui.add_space(8.0);
                // Actions sit above the status block so loading evidence never
                // moves them.
                if game.platform != super::library::UNKNOWN_PLATFORM {
                    let manual = game.archive.platform_source.as_deref()
                        == Some(archivefs_core::MANUAL_PLATFORM_SOURCE);
                    ui.small(current_system_note(game, &review.state));
                    ui.horizontal(|ui| {
                        if ui
                            .button(super::native_workflows::CHANGE_SYSTEM_PERMANENTLY)
                            .on_hover_text("A lasting change for this game: your choice outranks later automatic detection until you choose \"Use the detected system again\". To try a launch once without saving anything, use Try anyway on the Launch page.")
                            .clicked()
                        {
                            choose_system = true;
                        }
                        if manual
                            && ui
                                .button("Use the detected system again")
                                .on_hover_text("Removes your choice. The system EmuWiz detected before applies again, if there was one.")
                                .clicked()
                        {
                            clear_system = true;
                        }
                    });
                }
                if ui.button("Back to game").clicked() {
                    route = Some(Route::Game(id));
                }
                ui.add_space(8.0);
                if failed && !loaded {
                    ui.label("What EmuWiz has recorded for this game could not be read. Your game has not been changed.");
                    if ui.button("Try again").clicked() {
                        self.review.knowledge_failed = None;
                    }
                } else if !loaded {
                    ui.label("Checking what EmuWiz has recorded for this game…");
                }
                if loaded {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        show_state(
                            ui,
                            game,
                            &review,
                            knowledge.as_ref(),
                            &mut route,
                            &mut choose_system,
                            &mut title_action,
                        );
                        self.show_catalogue_step(ui, game, &review);
                    });
                }
                ui.add_space(8.0);
                egui::CollapsingHeader::new("Why this identity?").show(ui, |ui| {
                    let guidance = self
                        .review
                        .verification_guidance
                        .current(game, ui.ctx())
                        .cloned();
                    contextual_action = contextual_actions::show(
                        ui,
                        game,
                        &review,
                        loaded,
                        guidance.as_ref(),
                        &self.router.current,
                    );
                    selected_evidence::show_with(
                        ui,
                        &game.archive.absolute_path,
                        game.archive.identity_report.as_ref(),
                        &extras,
                    );
                });
                ui.collapsing("Technical details", |ui| {
                    ui.label(format!(
                        "File: {}",
                        provenance_text(&game.archive.absolute_path.display().to_string())
                    ));
                    ui.label(format!("Catalogue id: {}", game.archive.id));
                    match &knowledge {
                        Some(known) => {
                            let platform = (game.platform != super::library::UNKNOWN_PLATFORM)
                                .then_some(game.platform.as_str());
                            let note = known.fit_note(platform).unwrap_or_default();
                            ui.label(format!("{}\n{note}", known.technical))
                        }
                        None => ui.label("No recorded identification-data check for this game."),
                    };
                });
            });
        if choose_system {
            self.review.choosing = Some(SystemChoice::default());
        }
        if clear_system {
            self.start_system_clear(id);
        }
        if let Some(action) = title_action {
            self.start_title_action(id, action);
        }
        if let Some(action) = contextual_action {
            self.run_identity_context_action(id, action);
            return;
        }
        self.show_system_chooser(ui.ctx(), id);
        if let Some(route) = route {
            self.go(route);
        }
    }

    /// Read-only live evidence and the blocker-specific reason for a game.
    /// Only an already-finished live inspection of this exact file is used;
    /// nothing is started, read or saved here, and the report is borrowed.
    fn identity_extras(&self, game: &Game, review: &Review) -> selected_evidence::Extras {
        let native = self.native_workflows.as_ref();
        let live =
            native.and_then(
                |native| match &native.app.selected_evidence_ui.selected_evidence {
                    crate::selected_evidence_page::SelectedEvidenceState::Ready {
                        report, ..
                    } => Some(report),
                    _ => None,
                },
            );
        extras_for(
            game,
            review,
            live.map(|r| {
                (
                    r.path.as_path(),
                    &r.game_identity_report,
                    r.structural_facts.as_slice(),
                )
            }),
        )
    }

    fn show_system_chooser(&mut self, context: &egui::Context, id: i64) {
        let Some(mut choice) = self.review.choosing.clone() else {
            return;
        };
        let Some(game) = self.library.game(id) else {
            self.review.choosing = None;
            return;
        };
        let name = file_name(game);
        let current_system = game.platform.clone();
        let archive_path = game.archive.absolute_path.clone();
        let source_code = game.archive.platform_source.clone();
        let source_note = system_source_note(source_code.as_deref());
        let suggestion = self.folder_check.finding_for(id).cloned();
        // Leave room for the heading, search, confirmation text and buttons.
        // Once a system is picked the confirmation text appears below the
        // list: the list shrinks and that text scrolls in the rest of the
        // window, so "Confirm system" is never pushed off the screen.
        let screen_height = context.screen_rect().height();
        let (list_height, details_height) =
            choose_system_heights(screen_height, choice.selected.is_some());
        let busy = self.review.assign_job.is_some();
        let mut confirm = None;
        let mut cancel = false;
        egui::Window::new("Choose system")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(context, |ui| {
                ui.set_max_width(460.0);
                ui.label(format!("Which system is {name} for?"));
                ui.label("EmuWiz does not guess. Pick the system yourself; nothing changes until you confirm.");
                if current_system != super::library::UNKNOWN_PLATFORM {
                    ui.label(format!("Currently: {current_system}. Your choice replaces it for this game only."));
                }
                ui.add(egui::TextEdit::singleline(&mut choice.query).hint_text("Search systems"));
                let (matches, total) = system_choices(&choice.query);
                // The list scrolls so the confirmation row below always stays
                // on screen, even in a short window.
                egui::ScrollArea::vertical()
                    .id_salt("v2_choose_system_list")
                    .max_height(list_height)
                    .show(ui, |ui| {
                        for (system, display) in &matches {
                            if ui
                                .selectable_label(choice.selected == Some(*system), *display)
                                .clicked()
                            {
                                choice.selected = Some(*system);
                            }
                        }
                    });
                if total > matches.len() {
                    ui.label(format!("Showing {} of {total}. Type to narrow the list.", matches.len()));
                }
                if let Some(selected) = choice.selected {
                    ui.separator();
                    ui.strong(format!(
                        "Assign {} to {name}?",
                        archivefs_core::platform::display_name_for(selected)
                    ));
                    egui::ScrollArea::vertical()
                        .id_salt("v2_choose_system_details")
                        .max_height(details_height)
                        .show(ui, |ui| {
                    ui.label("This is a lasting change for this one game: it outranks later automatic detection until you choose \"Use the detected system again\". No game file is changed. To try a launch once without saving anything, use Try anyway on the Launch page.");
                    if let Some(words) =
                        against_the_game_itself(&current_system, source_code.as_deref(), selected)
                    {
                        ui.colored_label(ui.visuals().warn_fg_color, words);
                    }
                    for line in super::folder_check::system_change_preview(
                        &current_system,
                        source_note,
                        source_code.as_deref(),
                        selected,
                        suggestion.as_ref(),
                    ) {
                        ui.small(line);
                    }
                    if let Some(warning) =
                        crate::emulator_setup::unverified_media::manual_choice_warning(
                            &archive_path,
                            selected,
                        )
                    {
                        ui.colored_label(ui.visuals().warn_fg_color, warning);
                    }
                        });
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(choice.selected.is_some() && !busy, egui::Button::new("Confirm system"))
                        .clicked()
                    {
                        confirm = choice.selected;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            self.review.choosing = None;
        } else if let Some(system) = confirm {
            self.start_system_assignment(id, system);
        } else {
            self.review.choosing = Some(choice);
        }
    }

    pub(super) fn start_system_assignment(&mut self, id: i64, system: &'static str) {
        if self.review.assign_job.is_some() {
            return;
        }
        let Some(game) = self.library.game(id) else {
            self.review.choosing = None;
            return;
        };
        let archive_path = game.archive.absolute_path.clone();
        let job = self.activity.queue_with(
            "Saving your system choice",
            Route::ReviewIdentity(id),
            CancelPolicy::NotCancellable,
        );
        self.review.assign_job = Some((job, id));
        self.review.choosing = None;
        self.send(
            job,
            Command::AssignSystem {
                archive_id: id,
                archive_path,
                platform: system.to_string(),
            },
        );
    }

    /// The person's choice of title (or its Undo) for a file whose exact
    /// bytes match several entries. One job at a time, like the system choice.
    pub(super) fn start_title_action(&mut self, id: i64, action: TitleAction) {
        if self.review.assign_job.is_some() {
            return;
        }
        let (label, command) = match action {
            TitleAction::Choose { source_id, title } => (
                "Saving your choice of title",
                Command::ChooseTitle {
                    archive_id: id,
                    source_id,
                    title,
                },
            ),
            TitleAction::Undo { source_id } => (
                "Undoing your choice of title",
                Command::UndoTitleChoice {
                    archive_id: id,
                    source_id,
                },
            ),
        };
        let job = self.activity.queue_with(
            label,
            Route::ReviewIdentity(id),
            CancelPolicy::NotCancellable,
        );
        self.review.assign_job = Some((job, id));
        self.send(job, command);
    }

    pub(super) fn start_system_clear(&mut self, id: i64) {
        if self.review.assign_job.is_some() {
            return;
        }
        let Some(game) = self.library.game(id) else {
            return;
        };
        let archive_path = game.archive.absolute_path.clone();
        let job = self.activity.queue_with(
            "Removing your system choice",
            Route::ReviewIdentity(id),
            CancelPolicy::NotCancellable,
        );
        self.review.assign_job = Some((job, id));
        self.send(
            job,
            Command::ClearSystem {
                archive_id: id,
                archive_path,
            },
        );
    }

    /// The assignment finished: re-read only what changed (this game's recorded
    /// answer) and reload the saved library so every page sees the new system.
    pub(super) fn finish_system_assignment(&mut self, id: i64) {
        self.review.assign_job = None;
        self.review.invalidate();
        let _ = id;
        self.load(false);
    }

    /// The one-line identity status every page shows for a game.
    pub(super) fn identity_review_for(&self, id: i64) -> Option<Review> {
        let game = self.library.game(id)?;
        Some(if self.review.knowledge_for == Some(id) {
            review_with_current_knowledge(
                game,
                &self.library.identity_context,
                self.review.knowledge.as_ref(),
            )
        } else {
            review_for(game, &self.library.identity_context, None)
        })
    }
}

/// What the person pressed on the several-matches page.
pub(super) enum TitleAction {
    Choose { source_id: String, title: String },
    Undo { source_id: String },
}

/// Saves the person's choice of title: only the saved result changes.
pub(super) fn choose_title_at(
    database_path: &Path,
    archive_id: i64,
    source_id: &str,
    title: &str,
) -> Result<(), String> {
    let mut database = archivefs_core::Database::open_or_create(database_path)
        .map_err(|error| error.to_string())?;
    database
        .choose_library_dat_title(archive_id, source_id, title)
        .map_err(|error| error.to_string())
}

/// Puts back the several possible matches a choice of title replaced.
pub(super) fn undo_title_at(
    database_path: &Path,
    archive_id: i64,
    source_id: &str,
) -> Result<(), String> {
    let mut database = archivefs_core::Database::open_or_create(database_path)
        .map_err(|error| error.to_string())?;
    database
        .undo_library_dat_title_choice(archive_id, source_id)
        .map_err(|error| error.to_string())
}

fn show_state(
    ui: &mut egui::Ui,
    game: &Game,
    review: &Review,
    knowledge: Option<&DatKnowledge>,
    route: &mut Option<Route>,
    choose_system: &mut bool,
    title_action: &mut Option<TitleAction>,
) {
    ui.heading(review.headline());
    match &review.state {
        ReviewState::Verified(facts) => {
            ui.strong(&facts.title);
            ui.label(format!(
                "{}{}",
                game.platform,
                facts
                    .region
                    .as_ref()
                    .map_or(String::new(), |region| format!(" · {region}"))
            ));
            if let Some(release) = facts.release {
                ui.label(format!("Release: {release}"));
            }
            if let Some(label) = facts.dump.label() {
                ui.colored_label(
                    egui::Color32::from_rgb(200, 120, 20),
                    format!("{label}. Identified, but not a clean preservation dump."),
                );
            }
            ui.label(match (&facts.source, facts.by_file_evidence) {
                (Some(source), _) => {
                    format!("Evidence: trusted hash match · Reference source: {source}")
                }
                (None, true) => {
                    "Evidence: the file itself (not checked against a catalogue)".to_string()
                }
                (None, false) => "Evidence: trusted identification data".to_string(),
            });
            let saved = knowledge.and_then(|known| known.saved.as_deref());
            for listed in saved.map_or(&[][..], |saved| &saved.also_listed_as) {
                ui.add(
                    egui::Label::new(format!(
                        "Also listed as: {} ({})",
                        listed.name, listed.catalogue
                    ))
                    .wrap(),
                );
            }
            if let Some((source_id, choice)) = knowledge
                .and_then(|known| known.saved.as_deref())
                .and_then(|saved| Some((&saved.source.source_id, saved.person_choice.as_ref()?)))
            {
                ui.label(format!(
                    "The contents match exactly; you chose the title. The same contents are listed under {} entries, so EmuWiz did not pick between them.",
                    choice.offered.len()
                ));
                if ui
                    .button("Undo my choice")
                    .on_hover_text(
                        "Puts back the several possible matches. No game file is changed.",
                    )
                    .clicked()
                {
                    *title_action = Some(TitleAction::Undo {
                        source_id: source_id.clone(),
                    });
                }
            }
            // Automatic: there is deliberately nothing to confirm.
        }
        _ => {
            ui.label(verification_guidance(review));
            if let ReviewState::Ambiguous { candidates } = &review.state {
                let saved = knowledge.and_then(|known| known.saved.as_deref());
                let case = saved.and_then(|saved| {
                    archivefs_core::dat::title_choice::match_case(saved, &file_name(game))
                });
                // Several short codes of a MAME software list: nothing to choose.
                let no_titles = saved
                    .filter(|_| case.is_none())
                    .and_then(archivefs_core::dat::title_choice::no_choice_sentence);
                match (saved, case) {
                    _ if no_titles.is_some() => {
                        ui.add(egui::Label::new(no_titles.unwrap_or_default()).wrap());
                    }
                    (
                        Some(saved),
                        Some(archivefs_core::dat::title_choice::MatchCase::SameBytes {
                            entries,
                            name_agrees,
                        }),
                    ) => {
                        ui.strong("Which title is yours?");
                        ui.label("This file's contents match each of these entries exactly, so the game itself is certain. Only the title is open.");
                        if let Some(first) = &name_agrees {
                            ui.label(format!(
                                "Listed first because the file's own name agrees with it: {first}. Nothing is chosen until you press This is mine."
                            ));
                        }
                        for entry in entries.iter().take(SHOWN_TITLES) {
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("This is mine").clicked() {
                                    *title_action = Some(TitleAction::Choose {
                                        source_id: saved.source.source_id.clone(),
                                        title: entry.clone(),
                                    });
                                }
                                ui.label(entry);
                            });
                        }
                        more_titles(ui, entries.len());
                        ui.small("Your choice is saved as yours, never as EmuWiz's own. You can undo it here. No game file is changed.");
                    }
                    (
                        _,
                        Some(archivefs_core::dat::title_choice::MatchCase::Resemble { entries }),
                    ) => {
                        ui.strong("Possible matches");
                        for entry in entries.iter().take(SHOWN_TITLES) {
                            ui.label(format!("• {entry}"));
                        }
                        more_titles(ui, entries.len());
                        ui.label("These entries only resemble the file (a name, a size or a checksum that proves little). Choosing between them would prove nothing, so there is nothing to choose. A different dump or catalogue is needed.");
                    }
                    _ => {
                        ui.strong("Possible matches");
                        if candidates.is_empty() {
                            ui.label("The candidate names were not kept with this check.");
                        }
                        for candidate in candidates.iter().take(SHOWN_TITLES) {
                            ui.label(format!("• {candidate}"));
                        }
                        more_titles(ui, candidates.len());
                        ui.label("EmuWiz cannot choose between these for you yet. More evidence (a different dump or data source) is needed.");
                    }
                }
            }
            if let (ReviewState::Conflict { .. }, Some(known)) = (&review.state, knowledge) {
                ui.label(format!("Reference source: {}", known.source_name));
            }
            ui.add_space(4.0);
            match &review.state {
                ReviewState::NoSystem => {
                    if ui.button("Choose system").clicked() {
                        *choose_system = true;
                    }
                }
                ReviewState::NoData {
                    reference_source_exists: true,
                }
                | ReviewState::NotCompared
                | ReviewState::NoMatch(_)
                | ReviewState::Conflict { .. }
                | ReviewState::Ambiguous { .. }
                    if super::archive_inspector::is_supported_archive(
                        &game.archive.archive_kind,
                    ) =>
                {
                    // Not a verification step: the next step is the contextual
                    // action above. The Archive Inspector (under Settings) is
                    // only for looking inside the file, so a direct file it
                    // cannot open (an .hdf, say) is never routed there.
                    ui.collapsing("Advanced", |ui| {
                        if ui
                            .button("Inspect archive contents (opens Archive Inspector)")
                            .clicked()
                        {
                            *route = Some(Route::Task {
                                section: Section::Advanced,
                                game: game.archive.id,
                            });
                        }
                    });
                }
                _ => {}
            }
        }
    }
    let _ = DumpQuality::Clean;
}

/// Navigation and explanations only: installed catalogues never establish a
/// content-verification result or permission to skip the existing Preview.
pub(super) fn setup_verification_route(platform: Option<&str>) -> Route {
    platform
        .and_then(archivefs_core::canonical_platform_for_alias)
        .map(|p| Route::PlatformCheck(p.to_owned()))
        .unwrap_or(Route::Section(Section::Check))
}

fn verification_guidance(review: &Review) -> String {
    let mut guidance: String = match &review.state {
        ReviewState::NoData { reference_source_exists:true } => "EmuWiz recognises games by comparing them with a catalogue: a list of known good copies. There is none for this system yet.".into(),
        ReviewState::NotCompared => "No completed content check is recorded for this game yet. Checking reads only this game's file and never changes it.".into(),
        ReviewState::NoMatch(super::identity_review::NoMatchReason::NoUsableEvidence) => "No usable content-verification result is recorded. This does not prove that the file is bad. A check may still be required, or its format/evidence may be unsupported or unavailable; Preview explains what can be checked. Catalogue installation is not a Verified match.".into(),
        _ => return review.explanation(),
    };
    if let Some(release) = review.apparent_release {
        guidance.push_str(&format!(
            " This appears to be a {} release. It may not exist in the standard identification data; that is not a fault with the file.",
            release.to_ascii_lowercase()
        ));
    }
    guidance
}

#[cfg(test)]
mod catalogue_journey_tests;

/// How many titles a review page lists; the rest are counted, never dropped
/// silently.
const SHOWN_TITLES: usize = 50;

fn more_titles(ui: &mut egui::Ui, total: usize) {
    if total > SHOWN_TITLES {
        ui.label(format!("…and {} more entries.", total - SHOWN_TITLES));
    }
}

//! Native EmuWiz GUI v2 presentation layer.
mod activity;
mod ai_providers;
mod all_tools;
mod alternative_provider_preview;
mod amiga_game;
mod arcade_compat_panel;
mod arcade_input_details;
mod archive_inspector;
mod archive_unsupported;
mod artwork;
mod artwork_fallback;
mod artwork_fill;
mod ask_wizzy;
mod ask_wizzy_state;
mod auto_identify;
mod automatic_titles;
pub(crate) mod backend;
mod backups_panel;
mod bezel;
mod bezel_history;
mod bg_readiness;
mod big_picture;
mod browse_play;
pub(crate) mod busy_symbol;
mod card_restore;
mod catch_up_panel;
mod catch_up_wiring;
mod cheat_assistant_kit;
mod cheat_extras_page;
mod cheat_finder_page;
mod cheats_centre;
pub(crate) mod classic_trainers;
mod collection_reconcile;
mod collections;
mod confirmed_folders_page;
mod copy_button;
mod custom_emulators;
mod dat_auto_update;
#[cfg(test)]
mod dat_exact_tests;
mod database_recovery;
mod database_status_page;
mod detail_identity;
mod doctor_launch_check;
mod doctor_links;
mod doctor_storage;
mod documents;
mod dreamcast_ipbin;
mod duplicate_undo;
mod folder_names_look;
pub(crate) use duplicate_undo::undo_quarantine_journal;
mod duplicates_bulk;
mod duplicates_known;
mod duplicates_page;
#[cfg(target_os = "linux")]
mod electron_preview;
mod emulator_bulk_setup;
mod emulator_centre;
mod emulator_coverage_panel;
mod environment;
mod equivalent_duplicates;
mod error_summary;
mod fetched_first_start;
mod file_look;
mod folder_check;
mod frame_watch;
pub(crate) mod free_later;
pub(crate) mod game_changes;
mod game_cheats;
mod game_dat_check;
mod game_detail_blue;
mod game_detail_facts;
mod game_doctor;
mod game_documents;
mod game_recovery;
mod game_rename;
mod game_verification_guidance;
mod get_artwork;
#[cfg(test)]
mod glyph_coverage_tests;
mod graphics_page;
mod grouped_reasons;
mod guidance;
mod hackhash;
pub(crate) mod hasheous_check;
mod hdf_contents;
pub(crate) mod hero_panel;
mod hex_view;
mod hex_workshop;
mod hex_workshop_large;
mod history_build;
mod history_changes;
mod history_discovery_import;
mod history_duckstation;
mod history_emulator_versions;
mod history_follow;
mod history_kinds;
mod history_link_repair;
mod history_newest;
mod history_removed_catalogues;
mod history_retroarch_cheats;
mod history_save_restores;
mod history_still;
mod history_system_choices;
mod history_view;
mod home_blue;
mod homebrew_browser;
mod host_diagnostics;
mod identify_games_page;
pub(crate) use identify_games_page::Tally;
pub(crate) use library::UNKNOWN_PLATFORM;
mod identity_review;
mod identity_review_page;
mod igdb_panel;
mod imagery;
mod installed_look;
mod installed_retry;
mod job_card;
mod kept_cheat_files;
mod known_discoveries_view;
mod old_location_looks;
#[cfg(test)]
mod one_number_tests;
mod ps4_package_check;
mod research_coverage;
mod retroachievements_panel;
mod running_work;
pub(crate) mod setup_target;
mod thegamesdb_panel;
mod untested_leads_view;
mod waiting_settings;
// Placed on the cheats card by that page's own change (agreed with WIZZY).
mod cleanup_duplicates_ui;
mod cleanup_empty_records_ui;
mod cleanup_folders_ui;
mod cleanup_window;
pub(crate) mod launch_readiness_summary;
mod legacy;
pub(crate) mod library;
mod library_cleanup_ui;
mod library_failure;
mod library_folders_page;
mod library_reconciliation;
mod library_renewal;
mod library_repair;
mod library_selection;
mod library_upgrade;
mod library_views_page;
mod link_repair_section;
#[allow(dead_code)]
pub(crate) mod live_cheats;
mod local_artwork_folders;
mod mame_collection_health;
mod mame_reconstruction;
pub(crate) mod mame_software_setup;
mod manual_viewer;
mod marked_zips;
mod media_sets;
mod museum_copies;
mod museum_explore;
mod museum_library;
mod museum_own;
mod museum_research;
mod museum_starts;
mod page_reads;
mod playlist_repair_card;
#[cfg(test)]
pub(crate) use media_sets::{
    confirm_as_the_page_does, launch_context_after_blue_start, picker_rows,
    remove_as_the_page_does, shown_after_library_load,
};
mod controller_panel;
mod duckstation_style;
mod enhancements_panel;
mod media_sets_tool;
mod media_sources;
mod memory_cards;
mod missing_review;
mod mod_discovery;
mod mods;
mod mounts_page;
mod multi_selection;
mod museum_card;
mod native_workflows;
mod needs_attention_page;
mod netplay_preview;
mod new_arrivals;
mod next_disc_guidance;
mod nkit;
mod onboarding;
pub(crate) mod one_per_game;
mod optical_compare;
mod organisation;
mod organise;
mod osk;
mod pad_mouse;
mod pad_play;
mod pad_shell;
mod pico_book;
mod picture_style;
mod ps2_style;
#[cfg(target_os = "linux")]
mod relocation_page;
mod romm_title;
mod satellaview_card;
mod save_editor;
mod save_editor_creator;
mod saved_recheck;
mod suggest;
pub(crate) use pad_shell::mark_secret;
mod amiga_display;
mod amiga_hdf_storage;
mod missing_records;
mod optical_patch_apply;
mod pages;
mod patch_composition;
mod patch_package_preview;
mod plain_words;
mod platform_aliases_page;
mod platform_families;
mod platform_motifs;
mod platforms_wizzy;
mod played_page;
mod plays_best;
mod problem_actions;
mod problems;
mod profile_settings_preview;
mod ps1_pbp_export;
mod psp_iso_analyser;
mod quarantine_confirm;
mod quarantine_earlier;
mod quarantine_outcome;
mod quarantine_page;
mod r2_rename;
mod redraw_log;
mod rename_by_rule;
mod rename_games;
mod rename_scope;
mod repair_notes;
mod research_centre;
mod rosetta_hub;
mod setup_for_game;
mod wizzy_faces;
#[cfg(test)]
pub(crate) use r2_rename::validate_selection_for_test;
mod card_art;
mod card_picture;
mod collections_page;
mod computer_play;
mod disc_play_settings;
#[cfg(test)]
mod folder_check_scope_tests;
mod forget_drive;
mod game_enhancements_card;
#[cfg(test)]
mod installed_game_guard_tests;
mod keep_progress_view;
mod kept_copies;
mod mods_patches;
mod naming_settings;
mod nav_groups;
mod page_memory;
mod play_history_settings;
mod preferences_saves;
mod provider_order;
mod provider_status;
mod quick_actions;
mod recently_played;
mod recording_integrity;
#[cfg(test)]
mod retroarch_journey_tests;
mod romm_library;
mod routes;
mod saturn_manifest;
mod save_centre_kept;
mod save_centre_rows;
mod save_compatibility;
mod save_content_hints;
mod save_continuity_page;
mod save_icon;
mod save_manager;
mod save_snapshots;
mod save_state_guidance;
mod save_tracking;
mod saves_states;
mod scan_history;
mod scan_pause;
mod scan_stopped;
#[cfg(test)]
mod scummvm_journey_tests;
mod selected_game;
mod session_tracking;
mod setup_portability;
#[cfg(test)]
#[path = "tests/shared_scroll.rs"]
mod shared_scroll_tests;
mod shortcuts;
mod simple_shell;
mod single_file_restore;
mod source_impact;
mod sources_providers;
#[cfg(test)]
mod stale_inspection_tests;
mod start_page;
mod status_words;
mod steamgriddb_panel;
mod steamgriddb_pictures;
mod storage_recompress;
mod storage_return;
mod storage_review;
mod surprise_me;
#[cfg(test)]
mod tape_tests;
/// Whether History must be read again because recovery review settled a
/// journal in EmuWiz's own journal folder since History was read. `anywhere`
/// is cheap and looked at every frame; the folder's own count only when it
/// moved. `seen` is (anywhere, this folder) as last read.
fn history_reload_due(seen: &mut (u64, u64), anywhere: u64, here: impl FnOnce() -> u64) -> bool {
    if anywhere == seen.0 {
        return false;
    }
    seen.0 = anywhere;
    let here = here();
    if here == seen.1 {
        return false;
    }
    seen.1 = here;
    true
}

#[cfg(test)]
mod tests;
mod text_guide_viewer;
mod thumbnail;
mod title_fit;
mod tool_pages;
mod tosec_inventory;
mod unknown_identify;
mod update_check;
#[cfg(test)]
pub(crate) mod verified_game_fixture;
#[cfg(test)]
mod verified_game_fixture_tests;
#[cfg(test)]
mod verify_journey_tests;
pub(crate) mod vice_evidence;
mod view_history_page;
mod visual_pages;
mod vmu_window;
mod whats_new;
mod whdload_name_lookup;
mod whdload_names_panel;
mod whdload_option_preview;
mod wiiu_disc;
mod wizzy_line;
mod xbox_saves;
mod zip_loose_duplicates;

use crate::optical_conversion_page::OpticalConversionPageState;
use crate::playing_library_page::{PlayingLibraryPageAction, PlayingLibraryPageState};
use activity::Activity;

pub(super) const DUPLICATE_SCAN_TITLE: &str = "Finding exact duplicate files";
/// Most worker messages taken in one frame.
const EVENTS_A_FRAME: usize = 32;
/// New games and identification wait this long at most for artwork to be
/// prepared. Normally it is done far sooner; a drive that never answers must
/// not hold them up until EmuWiz is restarted.
const ARTWORK_HOLDS_OTHERS_FOR: Duration = Duration::from_secs(5 * 60);
/// Shown once the artwork index worker has stopped; it cannot restart.
pub(super) const ARTWORK_STOPPED: &str =
    "Artwork discovery has stopped. Restart EmuWiz to show pictures again.";
use artwork::Artwork;
use backend::{
    Backend, Command, DuplicateRepairPreview, DuplicateRepairRecord, Event, Payload, Preferences,
    VerificationResult,
};
use eframe::egui;
use library::{Detail, DuplicateReport, Filter, Library, SharedLibrary};
use mods::ModsPageState;
use routes::{Route, Router, Section, migrate_route};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Stable release identity used by packaging and `--version` verification.
pub const GUI_GENERATION: &str = "native-v2";

/// The catch-up of playlists, gamelists and artwork that renames still owe
/// (at start, and when storage that was away answers again), on a worker of
/// its own; it takes the follow turn, so two never run at once.
fn catch_up_follows_in_background() {
    if cfg!(test) {
        return;
    }
    let _ = catch_up_follows(None);
}

/// At the start: finishes what can be finished now, then looks every so often
/// whether what kept the rest waiting (an open ES-DE or RetroArch, a folder
/// that may not be changed) is over, and finishes that too. Nothing is tried
/// again while its reason is unchanged.
/// Set once the first library read has ended, so start-up work that would
/// compete with it for the disks waits until the library is on screen.
static LIBRARY_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set when the start-up settling put games' names back (or found them
/// done): the library read before it holds the old paths, so it is read again.
static SWAP_SETTLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn finish_waiting_follows_when_possible() {
    use archivefs_core::dat::rom_organisation::follow_waiting::due;
    if cfg!(test) {
        return;
    }
    std::thread::spawn(|| {
        // The library is shown first: these follows read and write the same
        // disks, so they start once the first load has ended (or after ten
        // minutes, so a load that never ends does not hold them back).
        let waited = std::time::Instant::now();
        while !LIBRARY_SHOWN.load(std::sync::atomic::Ordering::Acquire)
            && waited.elapsed() < Duration::from_secs(600)
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut starting = true;
        let mut handed_over = false;
        loop {
            if let Ok(journal) =
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
            {
                if !handed_over {
                    handed_over = duplicate_undo::finish_handovers(&journal);
                }
                // Games left trading names by a program that stopped.
                for settled in
                    archivefs_core::dat::rom_organisation::swap_groups::settle_unfinished(&journal)
                {
                    if !matches!(
                        settled,
                        archivefs_core::dat::rom_organisation::swap_groups::Settled::Waiting(..)
                    ) {
                        eprintln!("EmuWiz: swap of game names settled: {settled:?}");
                        SWAP_SETTLED.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                let ids = due(&journal, starting);
                if !ids.is_empty()
                    && let Ok(worker) = catch_up_follows(Some(ids))
                {
                    let _ = worker.join();
                }
            }
            starting = false;
            std::thread::sleep(Duration::from_secs(20));
        }
    });
}

fn catch_up_follows(only: Option<Vec<String>>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().spawn(move || {
        use archivefs_core::dat::rom_organisation::{follow_waiting, playlist_follow as follow};
        if let Ok(journal) =
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        {
            if let Some(line) =
                follow::finish_follows(follow::home_folder().as_deref(), &journal, only.as_deref())
            {
                eprintln!("EmuWiz: {line}");
            }
            // What is still waiting after this try failed: it is not tried
            // again by itself until what it depended on changes.
            let still: std::collections::BTreeSet<String> =
                follow::pending_follow_ids(&journal).into_iter().collect();
            for id in only.iter().flatten().filter(|id| still.contains(*id)) {
                follow_waiting::remember_failure(&journal, id);
            }
        }
    })
}

/// Run the native EmuWiz GUI v2 application.
pub fn run() -> eframe::Result<()> {
    // The libretro core probe child must be recognised before anything else:
    // no thread, file or registration may exist before it sandboxes itself.
    #[cfg(target_os = "linux")]
    archivefs_core::launch::libretro_probe::dispatch_if_probe_child();
    // So must the storage probe's reader: it runs against a deadline and
    // needs no writer, seal, database or configuration state.
    archivefs_core::source_availability::dispatch_if_probe_child();
    // So must the other helpers that read storage on EmuWiz's behalf (a
    // manual's pages, a disc's check): one that storage holds must hold no
    // writer registration, seal or database with it.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == archivefs_core::manual_document::pdf_render::HELPER_ARGUMENT)
    {
        std::process::exit(
            if archivefs_core::manual_document::pdf_render::run_helper().is_ok() {
                0
            } else {
                1
            },
        );
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == archivefs_core::save_library::disc_check::HELPER_ARGUMENT)
    {
        let arguments: Vec<_> = std::env::args_os().skip(2).collect();
        std::process::exit(
            archivefs_core::save_library::disc_check::run_helper(&arguments).is_err() as i32,
        );
    }
    // `--version` needs no Undo or writer state: it registers only in the
    // per-user runtime registry (never the data directory, no seal store),
    // and without one it runs unregistered.
    if std::env::args_os().any(|arg| arg == "--version") {
        let _reader =
            archivefs_core::dat::rename_apply::writer_gate::register_reader_at_startup().ok();
        println!(
            "{} · GUI v2 ({})",
            crate::gui_version_line(),
            GUI_GENERATION
        );
        return Ok(());
    }
    // Registered before anything else EmuWiz itself does, so other
    // sealing-capable instances never mistake this one for an older build.
    let _sealed_writer = archivefs_core::dat::rename_apply::writer_gate::register_at_startup()
        .map_err(|error| eprintln!("EmuWiz: {error}"))
        .ok();
    crate::init_logging();
    let args: Vec<_> = std::env::args_os().collect();
    if args.iter().any(|arg| arg == "--measure-library") {
        match archivefs_core::default_database_path()
            .map_err(|error| error.to_string())
            .and_then(|path| backend::load_library(&path))
        {
            Ok(library) => {
                println!(
                    "GUI v2 read-only load: {} games, {} platforms, {} ms",
                    library.games.len(),
                    library.platforms.len(),
                    library.load_ms
                );
                let index = media_sources::MediaIndex::discover(&library);
                println!(
                    "GUI v2 read-only artwork index: {} covers, {} screenshot groups, {} ms; no artwork network requests",
                    index.covers.len(),
                    index.screenshots.len(),
                    index.elapsed_ms
                );
            }
            Err(error) => eprintln!("Library measurement failed: {error}"),
        }
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--diagnose-artwork") {
        match archivefs_core::default_database_path()
            .map_err(|error| error.to_string())
            .and_then(|path| backend::load_library(&path))
        {
            Ok(library) => {
                let index = media_sources::MediaIndex::discover_with_stats(&library);
                println!("{}", index.diagnostic_report(&library));
                // The step the window does next, for games still without one.
                let start = std::time::Instant::now();
                let late = media_sources::late_beside_games(
                    &index,
                    &library,
                    &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                );
                let took = start.elapsed().as_millis();
                println!("{}", late.diagnostic_report(&index, &library, took));
                print!("{}", index.cover_lines(&library, &late.covers));
            }
            Err(error) => eprintln!("Artwork diagnosis failed: {error}"),
        }
        return Ok(());
    }
    // A rename or Undo that was stopped, or met an open ES-DE or RetroArch,
    // may still owe its playlists, gamelists and artwork: finish those now,
    // or as soon as what they wait for is over.
    finish_waiting_follows_when_possible();
    let handoff = args.iter().position(|arg| arg == "--legacy").map(|index| {
        let section = args
            .get(index + 1)
            .and_then(|arg| serde_json::from_str(&arg.to_string_lossy()).ok())
            .unwrap_or(Section::Advanced);
        (section, args.get(index + 2).map(std::path::PathBuf::from))
    });
    let big_picture = args.iter().any(|arg| arg == "--big-picture");
    crate::shutdown::install();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([620.0, 480.0])
        .with_app_id("org.emuwiz.gui-v2");
    if let Some(icon) = crate::app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let title = if handoff.is_some() {
        "EmuWiz — Legacy / Advanced interface".to_string()
    } else {
        crate::build_identity::window_title()
    };
    eframe::run_native(
        &title,
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |context| {
            crate::storage_gate::attach(&context.egui_ctx);
            if let Some((section, path)) = handoff {
                Ok(Box::new(legacy::LegacyHost::new(
                    context.egui_ctx.clone(),
                    section,
                    path,
                )))
            } else {
                museum_explore::retire_left_over_sessions();
                let mut app = App::new(context.egui_ctx.clone());
                // Files a game stored during an earlier Play with cheats that
                // a restart would empty: one look, on a worker.
                app.kept_cheat_files.start(&context.egui_ctx);
                if big_picture {
                    app.enter_big_picture(&context.egui_ctx);
                }
                Ok(Box::new(app))
            }
        }),
    )
}

pub(super) fn readable_style(context: &egui::Context) {
    // Start from the one application palette so embedded legacy workflow
    // widgets and native-v2 pages share surfaces, borders, selection and
    // semantic status colors. Only typography and spacing are enlarged here.
    crate::ui::theme::apply(context);
    let mut style = (*context.style()).clone();
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(18.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(18.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(27.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(16.0));
    style.spacing.item_spacing = egui::vec2(12.0, 10.0);
    style.spacing.button_padding = egui::vec2(14.0, 9.0);
    style.spacing.interact_size.y = 40.0;
    style.visuals.override_text_color = Some(crate::ui::theme::PRIMARY_TEXT);
    style.visuals.selection.bg_fill = crate::ui::theme::PRIMARY_ACTION;
    style.visuals.widgets.active.bg_stroke = egui::Stroke::new(2.0_f32, egui::Color32::WHITE);
    context.set_style(style);
}

struct Notice {
    message: String,
    /// A completed action (shown as "Done"), not a problem.
    done: bool,
    technical: String,
}

/// Shows `found`, never replacing a notice already showing: its words, its
/// technical details and a failure in it are all kept.
fn add_to_notice(shown: &mut Option<Notice>, found: Notice) {
    match shown {
        Some(shown) => {
            shown.message.push_str("\n\n");
            shown.message.push_str(&found.message);
            if !found.technical.is_empty() {
                if !shown.technical.is_empty() {
                    shown.technical.push_str("\n\n");
                }
                shown.technical.push_str(&found.technical);
            }
            // A problem in either is not "Done".
            shown.done &= found.done;
        }
        None => *shown = Some(found),
    }
}

/// The activity of reading the library.
const LOADING_LIBRARY: &str = "Loading your library";

fn notice_for_background_error(title: Option<&str>, error: &str) -> Option<Notice> {
    let title = title?;
    Some(Notice {
        message: format!(
            "{title} could not finish. You can keep browsing the last loaded games. Retry it from this page; your game files were not changed."
        ),
        done: false,
        technical: error.to_string(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayingLibraryJobKind {
    Preview,
    Apply,
    PreviewRomm,
    ApplyRomm,
    PreviewRetroDeck,
    ApplyRetroDeck,
    PreviewEsde,
    PublishEsde,
    RecoverEsde,
    Rollback,
    RollbackRomm,
    RollbackRetroDeck,
    /// Read-only: the Undo preview of an export (game lists and sheets).
    PrepareUndoPreview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanonicalOrganisationJobKind {
    Preview,
    Apply,
    Rollback,
    /// Re-read and re-walk the configured source folders (read-only).
    Rescan,
}

#[derive(Clone, Debug)]
struct PlayingLibraryJob {
    id: u64,
    kind: PlayingLibraryJobKind,
    generation: u64,
    input_fingerprint: String,
}

#[derive(Clone, Debug)]
struct CanonicalOrganisationJob {
    id: u64,
    kind: CanonicalOrganisationJobKind,
    generation: u64,
    input_fingerprint: String,
}

/// The Activity entry of the read behind Game Details.
const READING_A_GAME: &str = "Checking this game's saved information and installed emulators";

pub(super) struct App {
    router: Router,
    backend: Backend,
    library: SharedLibrary,
    indices: Vec<usize>,
    filter: Filter,
    collections: collections::State,
    bulk_setup: emulator_bulk_setup::BulkSetup,
    /// Scheduled emulator maintenance: owned here, not by a page, so it runs
    /// whichever page is showing (and before any native page was opened).
    emulator_scheduler: crate::emulator_scheduler::EmulatorScheduler,
    one_per_game: one_per_game::State,
    game_rename: game_rename::State,
    rename_rule: rename_by_rule::RuleState,
    filter_generation: u64,
    filter_inflight: bool,
    /// When the filter in flight was sent (for the timing line in the log).
    filter_sent: Option<Instant>,
    /// The start-up catalogue check's verdicts this library was read with
    /// (see `dat_catalogue_picker::startup_verdicts_generation`).
    catalogue_verdicts_seen: u64,
    /// The newest Setup check whose answer was shown: an older one finishing
    /// later never replaces it.
    environment_shown: u64,
    /// The next load is the start-up check's reload, not the person's.
    quiet_reload: bool,
    /// After an interrupted swap was settled: 1 = the library reload is
    /// asked for, 2 = it is running. When it ends the Rename preview is made
    /// again, because one started earlier judged the names before the
    /// settling.
    swap_reload: u8,
    /// The load whose first rows are shown: its finish completes them in
    /// place instead of replacing the library a second time.
    first_rows_of: Option<u64>,
    /// "Find duplicates" was pressed while catalogue results were being read.
    duplicates_after_checks: bool,
    big_picture: Option<Box<big_picture::BigPicture>>,
    pad_shell: Option<Box<pad_shell::PadShell>>,
    filter_dirty: Option<Instant>,
    detail: Option<Detail>,
    detail_pending: Option<i64>,
    /// The job reading it, and the [`Self::library_number`] it reads for.
    detail_job: Option<(u64, u64)>,
    /// Counts the libraries shown: a new one takes the place of the last.
    library_number: u64,
    detail_generation: u64,
    detail_failed: Option<i64>,
    activity: Activity,
    artwork: Artwork,
    imagery: imagery::Imagery,
    load_job: Option<u64>,
    /// Games a background check saved results for that the list does not show
    /// yet, and the library a worker is renewing them in (see
    /// [`library_renewal`]), with its number.
    games_to_renew: Option<Vec<i64>>,
    renewing: Option<(SharedLibrary, u64)>,
    marked_game: marked_zips::MarkedGame,
    frame_watch: Option<frame_watch::FrameWatch>,
    /// The `load_job` when it is a folder scan (a catalogue writer), so the
    /// native Sources page refuses its own writers meanwhile (Night Watch S06-04).
    scan_job: Option<u64>,
    artwork_job: Option<u64>,
    /// Picture totals for this session, shown on one grouped Activity entry.
    artwork_totals: activity::ArtworkTotals,
    index_job: Option<u64>,
    /// What the library said when the artwork index was last started
    /// ([`media_sources::inputs_of`]): a library read again that says the
    /// same keeps the index.
    artwork_built_from: Option<u64>,
    /// Set by the worker that looked at held matches again when it found something.
    catch_up_done: Arc<std::sync::atomic::AtomicBool>,
    artwork_fill: artwork_fill::State,
    /// Wakes the window when that worker is done.
    catch_up_context: egui::Context,
    /// How many shelf cards Browse & Play draws, and the scope it was chosen for.
    browse_play: browse_play::BrowsePlayState,
    /// Ctrl/Shift multi-select over the Library list (read-only bulk actions).
    library_selection: library_selection::LibrarySelection,
    rename_games: rename_games::RenameGamesUi,
    batch_selection: multi_selection::MultiSelection,
    batch_state: crate::screenscraper_batch_enrichment_page::ScreenScraperBatchState,
    batch_open: bool,
    batch_selecting: bool,
    batch_message: Option<String>,
    preferences_dirty: Option<Instant>,
    preferences_saves: Arc<preferences_saves::PreferencesSaves>,
    /// When the session verifications were last looked at again, and the
    /// answer still on its way: the games whose verification ended.
    session_checks: (Option<Instant>, Option<std::sync::mpsc::Receiver<Vec<i64>>>),
    /// Initial Restore must finish before a settings snapshot can be queued.
    preferences_restored: bool,
    interacted: bool,
    loaded: bool,
    /// Why the library could not load; `None` once a load succeeds.
    library_failure: Option<library_failure::LibraryLoadFailure>,
    library_upgrade: library_upgrade::LibraryUpgrade,
    /// Guided repair of a library left with an unfinished change.
    library_repair: library_repair::LibraryRepair,
    /// The current game a navigation was redirected to because the requested
    /// catalogue entry is from an older library location.
    moved_game: Option<i64>,
    /// A library reload that was asked for and has not started yet.
    library_reload_wanted: bool,
    /// Reads of the library that met a busy library and were tried again by
    /// themselves since one last went well: a lock that does not clear is shown.
    busy_rereads: u8,
    /// Storage the library holds as away, asked again now and then.
    storage_return: storage_return::StorageReturn,
    new_arrivals: new_arrivals::State,
    /// The game the person last worked on. Tools that are not about one game
    /// (saves, cards, cheats extras, options) open already knowing it, so the
    /// game never has to be picked again.
    active_game: Option<i64>,
    review: identity_review_page::ReviewUi,
    game_dat_check: game_dat_check::State,
    saved_recheck: saved_recheck::State,
    /// Pause and Resume for the folder scan.
    scan_pause: scan_pause::ScanPause,
    auto_identify: auto_identify::State,
    dat_auto_update: dat_auto_update::State,
    folder_check: folder_check::State,
    hasheous_check: hasheous_check::State,
    ps4_package_check: ps4_package_check::State,
    retroachievements: retroachievements_panel::State,
    notice: Option<Notice>,
    /// Non-alarming confirmation that a separate window was opened; cleared on
    /// navigation or dismissal.
    handoff_status: Option<String>,
    confirm_scan: bool,
    /// egui drops focus on Escape before `show` runs, so remember last frame's.
    text_was_focused: bool,
    screenshots: bool,
    check_platform: Option<String>,
    /// Activity is showing only the jobs that need attention.
    activity_attention_only: bool,
    verification: Option<VerificationResult>,
    verification_job: Option<u64>,
    duplicate_report: Option<DuplicateReport>,
    duplicate_job: Option<u64>,
    problem_summary: Option<Arc<problems::ProblemSummary>>,
    problem_summary_job: Option<u64>,
    duplicate_review: duplicates_page::State,
    problem_selected: Option<String>,
    problem_filter: problems::ProblemFilter,
    problem_nav: problem_actions::ProblemNav,
    problem_query: String,
    repair_preview: Option<DuplicateRepairPreview>,
    repair_confirm: bool,
    repair_job: Option<u64>,
    repair_history: history_build::Shared<DuplicateRepairRecord>,
    /// The rename history has been read once: until then History shows
    /// [`history_view::CHECKING_RENAME_HISTORY`] and offers no Undo.
    repair_history_read: bool,
    /// When History last asked again for journals a drive did not answer for.
    history_looked_again: Option<std::time::Instant>,
    /// That read has been asked for and not answered yet.
    history_asked_again: bool,
    /// Why the rename history could not be read; History says so, offers
    /// Try again and no Undo for renames.
    repair_history_failed: Option<String>,
    undo_confirm: Option<usize>,
    undo_job: Option<duplicate_undo::DuplicateUndoJob>,
    undo_generation: u64,
    repair_result: Option<String>,
    playing_library: PlayingLibraryPageState,
    playing_library_history:
        history_build::Shared<archivefs_core::dat::rename_apply::model::RenameTransaction>,
    /// History records that are shown but never undone (legacy, unsealed,
    /// changed or unreadable).
    journal_evidence:
        history_build::Shared<archivefs_core::dat::rename_apply::seal::JournalEvidence>,
    playing_library_job: Option<PlayingLibraryJob>,
    playing_library_generation: u64,
    organisation: organisation::OrganisationState,
    arcade_input_details: arcade_input_details::State,
    arcade_compat_panel: arcade_compat_panel::State,
    classic_trainers: classic_trainers::State,
    recording_integrity: recording_integrity::State,
    game_enhancements: game_enhancements_card::State,
    steamgriddb_pictures: steamgriddb_pictures::State,
    game_detail_facts: game_detail_facts::State,
    canonical_organisation: crate::rom_organisation_page::RomOrganisationPageState,
    canonical_organisation_job: Option<CanonicalOrganisationJob>,
    history_view: history_view::HistoryViewState,
    /// What followed each rename, read away from the window.
    history_follow: history_follow::HistoryFollow,
    /// Background Undo checks by job, for clearing "Checking…" on failure.
    undo_checks: std::collections::BTreeMap<u64, String>,
    discovery_import_history: history_discovery_import::State,
    database_recovery: database_recovery::State,
    /// Cheat-launch files left in the temporary folder, looked for at start.
    kept_cheat_files: kept_cheat_files::StartupCheck,
    /// RetroArch settings from a Play with cheats still to be saved.
    waiting_settings: waiting_settings::WaitingSettings,
    duckstation_history: history_duckstation::State,
    /// Boxed: `App` values are large and some tests hold several on one stack.
    retroarch_cheat_history: Box<history_retroarch_cheats::State>,
    /// Library title changes, listed on History with their own Undo.
    title_history: Box<rename_by_rule::titles::TitleHistory>,
    repair_notes: Box<repair_notes::RepairNotes>,
    /// Link repairs (Library files check → Repair links), with Undo.
    link_repair_history: Box<history_link_repair::State>,
    /// Home's "Continue playing" row, from RetroArch's own history.
    recently_played: recently_played::State,
    /// Settings: the play-history switch and "Clear play history".
    play_history: play_history_settings::State,
    naming: naming_settings::State,
    /// Settings: how zipped discs are played, and their kept copies.
    disc_play: disc_play_settings::State,
    canonical_organisation_generation: u64,
    canonical_organisation_history:
        history_build::Shared<archivefs_core::dat::rename_apply::model::RenameTransaction>,
    /// The list of History being made again on a worker.
    history_building: Option<history_build::Building>,
    /// Settled-journal counts (any folder, this folder) History was read after (see
    /// [`archivefs_core::dat::rename_apply::settled_generation`]).
    history_settled_seen: (u64, u64),
    /// Renames EmuWiz ended in the middle of, from the last History read.
    interrupted_renames: Vec<organise::InterruptedRename>,
    /// The once-per-start notice about them was shown.
    interrupted_rename_told: bool,
    /// The one button beside the notice at the top of a page: its label, the
    /// page it opens and the notice message it belongs to (it is drawn only
    /// while that message is the one showing).
    notice_action: Option<(String, Route, String)>,
    /// The page a finished ("Done") notice first showed on, with its message:
    /// it is shown there only, never on the other pages.
    done_notice_page: Option<(String, Route)>,
    /// An Undo started from the interrupted-rename card is running.
    interrupted_rename_undoing: bool,
    /// Which of several interrupted renames the card shows.
    interrupted_rename_shown: usize,
    mods: ModsPageState,
    /// Where the person wanted to go while a Cheat Finder game runs: asked
    /// first ("Close the game window?").
    finder_leave: Option<FinderLeave>,
    native_workflows: Option<Box<native_workflows::NativeWorkflows>>,
    /// Stage B: the cheats card on Game Details.
    game_cheats: game_cheats::GameCheats,
    cheats_centre: cheats_centre::CheatsCentre,
    /// ROSETTA research (Research Centre, Settings > AI Providers): bridge to the separate worker.
    rosetta: rosetta_hub::Rosetta,
    environment: Option<environment::EnvironmentSnapshot>,
    /// Settings: open every collapsed section at once (not saved).
    settings_expand_all: bool,
    environment_job: Option<u64>,
    /// Setup & Doctor's confirmed create actions and Copy summary.
    setup_actions: onboarding::SetupActions,
    welcome_dismissed: bool,
    beginner_hints_enabled: bool,
    /// Amiga display choices applied when Amiberry starts a floppy game.
    amiga_display: archivefs_core::launch::AmigaDisplaySettings,
    doctor_platform: Option<String>,
    /// Setup & Doctor's chosen game for its launch check.
    doctor_picker: doctor_launch_check::Picker,
    guidance: guidance::GuidanceState,
    saves_states: saves_states::SavesStatesState,
    /// The live Dreamcast VMU window (shown once a Flycast session attaches).
    vmu_window: vmu_window::VmuWindow,
    archive_inspector: archive_inspector::ArchiveInspectorPageState,
    converter: OpticalConversionPageState,
    bezel: bezel::BezelPanelState,
    picture_style: picture_style::PictureStyleState,
    ps2_style: ps2_style::Ps2StyleState,
    duckstation_style: duckstation_style::DuckStationStyleState,
    enhancements: enhancements_panel::EnhancementsState,
    pcsx2_controller: controller_panel::ControllerState,
    hackhash: hackhash::HackHashPageState,
    whdload_names: whdload_names_panel::WhdloadNamesPanel,
    romm_library: romm_library::RommBrowserState,
    romm_library_job: Option<u64>,
    reset_page_scroll: bool,
    /// Set by Back: the next page change returns to where the page was left.
    came_back: bool,
    /// The game the Museum was open on when it was left (see navigation_changed).
    parked_museum_game: Option<Box<library::Game>>,
    reset_all_tools_scroll: bool,
    /// Last window size seen, so a resize can ask for a follow-up repaint.
    last_screen_size: Option<egui::Vec2>,
    scrolled_organisation_view: organisation::OrganisationView,
    manual_viewer: manual_viewer::ManualViewer,
    text_guide_viewer: text_guide_viewer::TextGuideViewer,
    document_preferences: documents::DocumentPreferences,
    document_index: Option<std::sync::Arc<media_sources::MediaIndex>>,
    document_issue: Option<String>,
    document_cache: Option<(i64, std::path::PathBuf, Vec<documents::GameDocument>)>,
    document_refresh: game_documents::DocumentRefresh,
    setup_portability: setup_portability::SetupPortabilityState,
    amiga_hdf_storage: amiga_hdf_storage::AmigaHdfStorageState,
    update_check: update_check::UpdateCheckState,
    missing: missing_review::MissingReviewState,
    equiv: equivalent_duplicates::EquivalentState,
    storage: storage_review::StorageState,
    reconcile: library_reconciliation::ReconcileState,
    folder_systems: confirmed_folders_page::State,
    /// The look at folder names is running now.
    folder_names_running: bool,
    /// The look changed something: the library is read again, quietly.
    folder_names_reload: bool,
    automatic_titles: automatic_titles::AutomaticTitles,
    /// What the look at folder names just did, shown once on Home and the
    /// Library with Show and Undo, until it is used or hidden.
    folder_names_notice: Option<String>,
    /// How many PlayStation packages this start put back, until hidden.
    packages_notice: Option<usize>,
    library_folders: library_folders_page::State,
    identify_games: identify_games_page::State,
    multi: media_sets::MultiDiscState,
    pbp_export: Box<ps1_pbp_export::State>,
    /// Simple v1 shell: presentation state only.
    simple: simple_shell::ShellState,
    /// Native pages of former legacy-only tools. Boxed: tests hold several
    /// `App` values in one frame of a 2 MiB test thread.
    tools: Box<tool_pages::ToolPagesState>,
}

impl App {
    fn new(context: egui::Context) -> Self {
        readable_style(&context);
        let library_repair = library_repair::LibraryRepair::live(&context);
        let backend = Backend::start(context.clone());
        let mut app = Self {
            catch_up_context: context.clone(),
            router: Router::default(),
            backend,
            library: Arc::new(Library::default()),
            indices: Vec::new(),
            filter: Filter::default(),
            bulk_setup: emulator_bulk_setup::BulkSetup::default(),
            emulator_scheduler: Default::default(),
            collections: collections::State::with_database(
                archivefs_core::default_database_path().ok(),
                context.clone(),
            ),
            one_per_game: one_per_game::State::default(),
            game_rename: game_rename::State::default(),
            rename_rule: Default::default(),
            filter_generation: 0,
            filter_inflight: false,
            filter_sent: None,
            catalogue_verdicts_seen: crate::dat_catalogue_picker::startup_verdicts_generation(),
            environment_shown: 0,
            quiet_reload: false,
            swap_reload: 0,
            first_rows_of: None,
            duplicates_after_checks: false,
            big_picture: None,
            pad_shell: None,
            filter_dirty: None,
            detail: None,
            detail_pending: None,
            detail_job: None,
            library_number: 0,
            detail_generation: 0,
            detail_failed: None,
            activity: Activity::default(),
            artwork: Artwork::start(context),
            imagery: imagery::Imagery::default(),
            load_job: None,
            games_to_renew: None,
            renewing: None,
            marked_game: Default::default(),
            frame_watch: None,
            scan_job: None,
            artwork_job: None,
            artwork_totals: activity::ArtworkTotals::default(),
            index_job: None,
            artwork_built_from: None,
            catch_up_done: Default::default(),
            artwork_fill: Default::default(),
            browse_play: Default::default(),
            library_selection: Default::default(),
            rename_games: Default::default(),
            batch_selection: multi_selection::MultiSelection::with_limit(
                archivefs_core::screenscraper_enrichment::MAX_EXPLICIT_BATCH_SIZE,
            ),
            batch_state: Default::default(),
            batch_open: false,
            batch_selecting: false,
            batch_message: None,
            preferences_dirty: None,
            preferences_saves: Default::default(),
            session_checks: (None, None),
            preferences_restored: false,
            interacted: false,
            loaded: false,
            library_failure: None,
            library_upgrade: Default::default(),
            library_repair,
            moved_game: None,
            library_reload_wanted: false,
            busy_rereads: 0,
            storage_return: Default::default(),
            new_arrivals: Default::default(),
            active_game: None,
            review: Default::default(),
            game_dat_check: Default::default(),
            saved_recheck: Default::default(),
            scan_pause: Default::default(),
            auto_identify: Default::default(),
            dat_auto_update: Default::default(),
            folder_check: Default::default(),
            hasheous_check: Default::default(),
            ps4_package_check: Default::default(),
            retroachievements: Default::default(),
            notice: None,
            handoff_status: None,
            confirm_scan: false,
            text_was_focused: false,
            screenshots: false,
            check_platform: None,
            activity_attention_only: false,
            verification: None,
            verification_job: None,
            duplicate_report: None,
            duplicate_job: None,
            problem_summary: None,
            problem_summary_job: None,
            duplicate_review: Default::default(),
            problem_selected: None,
            problem_filter: problems::ProblemFilter::default(),
            problem_nav: Default::default(),
            problem_query: String::new(),
            repair_preview: None,
            repair_confirm: false,
            repair_job: None,
            repair_history: Default::default(),
            repair_history_read: false,
            history_looked_again: None,
            history_asked_again: false,
            repair_history_failed: None,
            undo_confirm: None,
            undo_job: None,
            undo_generation: 0,
            repair_result: None,
            playing_library: PlayingLibraryPageState::load(),
            playing_library_history: Default::default(),
            journal_evidence: Default::default(),
            playing_library_job: None,
            playing_library_generation: 0,
            organisation: organisation::OrganisationState::default(),
            arcade_input_details: arcade_input_details::State::default(),
            arcade_compat_panel: arcade_compat_panel::State::default(),
            classic_trainers: classic_trainers::State::default(),
            recording_integrity: recording_integrity::State::default(),
            game_enhancements: Default::default(),
            steamgriddb_pictures: Default::default(),
            game_detail_facts: game_detail_facts::State::default(),
            // The candidate walk runs on the worker at the first Preview, never
            // on the GUI thread at start-up (Night Watch S06-02).
            canonical_organisation:
                crate::rom_organisation_page::RomOrganisationPageState::load_deferred(),
            canonical_organisation_job: None,
            history_view: Default::default(),
            history_follow: Default::default(),
            undo_checks: Default::default(),
            discovery_import_history: Default::default(),
            database_recovery: Default::default(),
            kept_cheat_files: Default::default(),
            waiting_settings: Default::default(),
            duckstation_history: Default::default(),
            retroarch_cheat_history: Default::default(),
            title_history: Default::default(),
            repair_notes: Default::default(),
            link_repair_history: Default::default(),
            recently_played: Default::default(),
            play_history: Default::default(),
            naming: Default::default(),
            disc_play: Default::default(),
            canonical_organisation_generation: 0,
            canonical_organisation_history: Default::default(),
            history_building: None,
            history_settled_seen: (0, 0),
            interrupted_renames: Vec::new(),
            interrupted_rename_told: false,
            notice_action: None,
            done_notice_page: None,
            interrupted_rename_undoing: false,
            interrupted_rename_shown: 0,
            mods: ModsPageState::default(),
            finder_leave: None,
            native_workflows: None,
            game_cheats: Default::default(),
            cheats_centre: Default::default(),
            rosetta: Default::default(),
            environment: None,
            settings_expand_all: false,
            environment_job: None,
            setup_actions: Default::default(),
            welcome_dismissed: false,
            beginner_hints_enabled: true,
            amiga_display: Default::default(),
            doctor_platform: None,
            doctor_picker: Default::default(),
            guidance: guidance::GuidanceState::default(),
            saves_states: saves_states::SavesStatesState::default(),
            vmu_window: vmu_window::VmuWindow::default(),
            archive_inspector: archive_inspector::ArchiveInspectorPageState::default(),
            converter: OpticalConversionPageState::default(),
            bezel: bezel::BezelPanelState::default(),
            picture_style: picture_style::PictureStyleState::default(),
            ps2_style: ps2_style::Ps2StyleState::default(),
            duckstation_style: duckstation_style::DuckStationStyleState::default(),
            enhancements: enhancements_panel::EnhancementsState::default(),
            pcsx2_controller: controller_panel::ControllerState::default(),
            hackhash: hackhash::HackHashPageState::new(),
            whdload_names: whdload_names_panel::WhdloadNamesPanel::default(),
            romm_library: romm_library::RommBrowserState::default(),
            romm_library_job: None,
            reset_page_scroll: false,
            came_back: false,
            parked_museum_game: None,
            reset_all_tools_scroll: false,
            last_screen_size: None,
            scrolled_organisation_view: organisation::OrganisationView::default(),
            manual_viewer: manual_viewer::ManualViewer::default(),
            text_guide_viewer: text_guide_viewer::TextGuideViewer::default(),
            document_preferences: documents::DocumentPreferences::default(),
            document_index: None,
            document_issue: None,
            document_cache: None,
            document_refresh: Default::default(),
            setup_portability: setup_portability::SetupPortabilityState::default(),
            amiga_hdf_storage: amiga_hdf_storage::AmigaHdfStorageState::default(),
            update_check: update_check::UpdateCheckState::default(),
            missing: Default::default(),
            equiv: Default::default(),
            storage: Default::default(),
            reconcile: Default::default(),
            folder_systems: Default::default(),
            folder_names_running: false,
            folder_names_reload: false,
            automatic_titles: Default::default(),
            folder_names_notice: None,
            packages_notice: None,
            library_folders: Default::default(),
            identify_games: Default::default(),
            multi: Default::default(),
            pbp_export: Default::default(),
            simple: Default::default(),
            tools: Box::new(tool_pages::ToolPagesState::live()),
        };
        let environment_job = app.activity.queue(
            "Checking EmuWiz setup",
            Route::Section(Section::Setup),
            false,
        );
        app.activity.not_library_work(environment_job);
        app.environment_job = Some(environment_job);
        app.send(environment_job, Command::EnvironmentCheck);
        app.send(0, Command::Restore);
        // The library first: reading the rename history looks at the folders
        // it names, and the first games never wait for that. Until it has
        // answered, History says so and offers no Undo.
        app.load(false);
        if !app.send(0, Command::LoadRepairHistory) {
            app.repair_history_failed = Some("the rename history could not be asked for".into());
        }
        app
    }
    fn send(&mut self, id: u64, command: Command) -> bool {
        match command.save_change() {
            backend::SaveChange::WhileRunning => self.saves_states.change_started(id),
            backend::SaveChange::OnceFinished => self.saves_states.quiet_change_started(id),
            backend::SaveChange::WritesChoices => self.saves_states.choices_write_started(id),
            backend::SaveChange::None => {}
        }
        if let Err(error) = self.backend.send(id, command) {
            self.saves_states.change_finished(id);
            self.activity.finish(
                id,
                "This action could not start. Reopen GUI v2 to retry.".into(),
                Some(error.clone()),
            );
            self.notice = Some(Notice {
                message: error,
                done: false,
                technical: String::new(),
            });
            false
        } else {
            true
        }
    }

    /// RomM reports its own failures on its page, and Activity keeps the job.
    /// The page-wide notice would follow the person onto unrelated pages.
    fn failure_stays_on_its_page(&self, id: u64) -> bool {
        self.activity
            .jobs
            .get(&id)
            .is_some_and(|job| job.result == Route::Section(Section::Romm))
    }

    fn romm_library_load_needed(&self) -> bool {
        self.router.current.section() == Section::Romm
            && self.romm_library.snapshot.is_none()
            && self.romm_library_job.is_none()
    }

    fn settle_romm_library_load(
        &mut self,
        id: u64,
        result: Result<romm_library::RommBrowserSnapshot, String>,
    ) -> bool {
        if self.romm_library_job != Some(id) {
            return false;
        }
        self.romm_library_job = None;
        self.romm_library.loading = false;
        self.romm_library.snapshot = Some(match result {
            Ok(snapshot) => snapshot,
            Err(error) => romm_library::RommBrowserSnapshot::unavailable(error),
        });
        true
    }

    fn start_romm_library_operation(&mut self, operation: romm_library::RommLibraryOperation) {
        if self.romm_library.operation.is_some() {
            return;
        }
        let (romm_operation, label) = match operation {
            romm_library::RommLibraryOperation::Refresh => (
                crate::romm_source::RommOperation::Refresh,
                "Refreshing RomM data",
            ),
            romm_library::RommLibraryOperation::RefreshNames => (
                crate::romm_source::RommOperation::RefreshNames,
                "Reading RomM's list again for renaming",
            ),
            romm_library::RommLibraryOperation::PreviewImport => (
                crate::romm_source::RommOperation::SampleImport {
                    records: crate::romm_source::SAMPLE_IMPORT_RECORDS,
                },
                "Previewing RomM import",
            ),
        };
        let id = self
            .activity
            .queue(label, Route::Section(Section::Romm), false);
        self.romm_library.operation = Some((id, operation));
        self.romm_library.operation_error = None;
        if matches!(
            operation,
            romm_library::RommLibraryOperation::Refresh
                | romm_library::RommLibraryOperation::RefreshNames
        ) {
            self.romm_library.refresh_baseline = self
                .romm_library
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.cache.clone());
        }
        if !self.send(
            id,
            Command::RommOperation {
                operation: Box::new(romm_operation),
            },
        ) {
            self.romm_library.operation = None;
        }
    }

    fn handle_romm_library_operation(
        &mut self,
        operation: crate::romm_source::RommOperation,
        outcome: crate::romm_source::RommOperationOutcome,
        snapshot: Option<romm_library::RommBrowserSnapshot>,
    ) {
        let Some((job_id, kind)) = self.romm_library.operation.take() else {
            return;
        };
        match (kind, operation, outcome) {
            (
                romm_library::RommLibraryOperation::Refresh
                | romm_library::RommLibraryOperation::RefreshNames,
                crate::romm_source::RommOperation::Refresh
                | crate::romm_source::RommOperation::RefreshNames,
                crate::romm_source::RommOperationOutcome::Import(summary),
            ) => {
                self.romm_library.last_import = Some(*summary.clone());
                if let Some(snapshot) = snapshot {
                    if let Some(cache) = snapshot.cache.as_ref() {
                        self.romm_library.last_delta = Some(romm_library::RommCacheDelta::between(
                            self.romm_library.refresh_baseline.as_ref(),
                            cache,
                        ));
                    }
                    self.romm_library.snapshot = Some(romm_library::RommBrowserSnapshot {
                        status: format!("Cached from {}", snapshot.status),
                        cache: snapshot.cache.clone(),
                    });
                }
                self.romm_library.refresh_baseline = None;
                self.activity.finish(
                    job_id,
                    format!(
                        "RomM cache refreshed: {} game(s), {} platform(s). Local identity and ROM files were not changed.",
                        summary.records, summary.platforms
                    ),
                    None,
                );
            }
            (
                romm_library::RommLibraryOperation::PreviewImport,
                crate::romm_source::RommOperation::SampleImport { .. },
                crate::romm_source::RommOperationOutcome::Sample(summary),
            ) => {
                self.romm_library.last_preview = Some(*summary);
                self.activity.finish(
                    job_id,
                    "RomM import preview ready. Nothing was published and local identity was not changed.".into(),
                    None,
                );
            }
            (_, _, other) => {
                let error = "RomM returned an unexpected operation result; the cached browser state was kept.".to_string();
                self.romm_library.operation_error = Some(error.clone());
                self.activity
                    .finish(job_id, error, Some(format!("Unexpected result: {other:?}")));
            }
        }
    }
    /// Shows `library` in place of the one shown. What was being read about
    /// the old one is not shown for the new one, but read again.
    fn replace_library(&mut self, library: SharedLibrary) {
        // The old list is freed elsewhere: this frame still holds a copy, and
        // freeing it here could hold the window for seconds.
        free_later::free_shared_large(std::mem::replace(&mut self.library, library));
        self.library_number += 1;
        self.detail = None;
        if let Some(summary) = self.problem_summary.take() {
            free_later::free_shared(summary);
        }
        self.problem_summary_job = None;
        self.review.invalidate();
    }
    /// A load's first part: every game, ready to select, scroll, search and
    /// open, with its catalogue results still to come. This is the one real
    /// replacement for the load (the library number rises once); the repair
    /// state, the Activity outcome and everything else that needs the whole
    /// library wait for the load to finish ([`Self::library_loaded`]).
    fn first_rows_arrived(&mut self, id: u64, library: SharedLibrary) {
        if self.quiet_reload {
            self.browse_play_remember_place();
        }
        self.replace_library(library);
        self.first_rows_of = Some(id);
        self.library.publish_launch_media();
        self.forget_duplicate_results();
        if let Some(cancel) = self
            .repair_job
            .and_then(|id| self.activity.jobs.get(&id))
            .and_then(|job| job.cancel.as_ref())
        {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.collections.library_changed(&self.library);
        self.recording_integrity.clear();
        self.game_enhancements.clear();
        let before = self.router.current.game();
        self.router.remap_games(|id| self.library.resolve(id));
        self.mods.remap_finder_game(|id| self.library.resolve(id));
        let after = self.router.current.game();
        self.moved_game = (before != after).then_some(after).flatten();
        self.library_failure = None;
        self.missing.plan = None;
        self.loaded = true;
        self.indices.clear();
        self.refilter();
        // The remembered cards hand over to the same games here: the shelf
        // keeps drawing them, in their order, until the filter answers.
        // Only while the shelf still shows the view the cards were made for.
        let view = self.browse_play_start_view();
        if let Some(page) = self
            .browse_play
            .start_page
            .take()
            .filter(|page| view.as_ref() == Some(&page.view))
        {
            // A card the whole library lists under another id (an older
            // location) is shown as that game; one it does not list is left
            // out, never the whole shelf.
            let mut seen = std::collections::HashSet::new();
            let seeded: Vec<usize> = (page.indices.iter())
                .filter_map(|&index| {
                    let id = self.library.resolve(page.library.games[index].archive.id);
                    self.library.by_id.get(&id).copied()
                })
                .filter(|index| seen.insert(*index))
                .collect();
            if !seeded.is_empty() {
                self.browse_play.indices = Arc::new(seeded);
                self.browse_play.keep_list_until_answer = true;
                self.browse_play.start_shown = Some(browse_play::StartShown {
                    total: page.total,
                    ids: page.ids(),
                    view: page.view.clone(),
                });
            }
        }
        self.review.verification_guidance.invalidate();
        self.detail_failed = None;
        // These rows have no catalogue results yet, so they cannot say
        // whether the artwork index is still right: the complete library
        // decides. An index of a library never completed goes now.
        if self.artwork_built_from.is_none() {
            self.drop_artwork_index();
        }
    }

    /// The rest of the load failed: the rows stay where they are, no longer
    /// "Checking…" and verified by nothing; the banner says only part loaded.
    fn first_rows_failed(&mut self, library: SharedLibrary) {
        self.first_rows_of = None;
        self.browse_play_remember_place();
        if self.library.same_games_as(&library) {
            free_later::free_shared_large(std::mem::replace(&mut self.library, library));
        } else {
            // Other games (read again after an installed game was found):
            // an ordinary replacement, so no index names another game.
            self.replace_library(library);
        }
        // Multi-disc sets read before the failure still start together.
        self.library.publish_launch_media();
        self.browse_play_drop_remembered_play();
        self.review.invalidate();
        self.refilter();
        self.review.verification_guidance.invalidate();
    }

    /// The same load finished: its catalogue results complete the rows already
    /// shown. Same games, same order: the place in the list, the selection and
    /// open Details stay, and the library number does not rise again.
    fn first_rows_completed(&mut self, library: SharedLibrary) {
        let was_exact = catch_up_wiring::exact_ids(&self.library);
        self.busy_rereads = 0;
        self.browse_play_remember_place();
        self.browse_play.keep_list_until_answer = true;
        free_later::free_shared_large(std::mem::replace(&mut self.library, library));
        // Multi-disc sets are in now: a disc lookup is asked again.
        self.library.publish_launch_media();
        self.game_detail_facts = game_detail_facts::State::default();
        // Also when only the games of a background check were renewed: the box
        // of games to check again follows the numbers beside it.
        self.saved_recheck.results_changed();
        // Same files at the same paths: a ZIP and loose-copy scan running or
        // finished meanwhile stays valid. Only the exact-duplicate report
        // (which compares saved hashes) is made again.
        if let Some(report) = self.duplicate_report.take() {
            free_later::free(report);
        }
        self.collections.library_changed(&self.library);
        // A file check counted from the rows without results is read again.
        self.verification = None;
        // Counted again with the identity results.
        if let Some(summary) = self.problem_summary.take() {
            free_later::free_shared(summary);
        }
        self.problem_summary_job = None;
        // What the review pages knew came from the rows without results.
        self.review.invalidate();
        self.refilter();
        self.review.verification_guidance.invalidate();
        if std::mem::take(&mut self.duplicates_after_checks) {
            self.start_duplicate_scan();
        }
        // Games that have just become verified: held matches are looked at again, on a worker,
        // once the pictures on hand have been gone through.
        self.catch_up_newly_verified(&was_exact);
        // An index built from other rows than these is made again when a
        // page next asks; one built from the same is kept as it is.
        self.drop_artwork_index_unless_same_library();
    }

    /// Applies a finished library load or scan: the catalogue, the
    /// routes that name games, and the one Activity outcome for the job.
    /// After the complete library is shown (at the start and after each scan):
    /// games with no system take the one their folder's name gives, in the
    /// background below other work, with one line in Activity when something
    /// changed and one Undo in Detect Systems. When nothing is due it costs
    /// one small query and leaves no trace.
    fn look_at_folder_names_if_due(&mut self) {
        // Until the catalogue results are in, nothing is decided from games
        // that are still arriving or checking, and after a failed read nothing
        // is verified: nothing is looked at then.
        if self.folder_names_running
            || !self.library.settled()
            || self.library.results_failed()
            || self.library.games.is_empty()
            || self.load_job.is_some()
            || self.catalogue_being_changed()
            || self.library_upgrade.running()
            || self.library_repair.holds_automatic_changes()
            || self.library_repair.working()
        {
            return;
        }
        self.folder_names_running = true;
        let job = self.activity.queue_with(
            "Setting systems from folder names",
            Route::FolderSystems,
            activity::CancelPolicy::NotCancellable,
        );
        self.send(job, Command::LookAtFolderNames);
    }

    /// What waited for the complete library, however it was put in place.
    fn complete_library_is_in(&mut self) {
        self.library_repair.library_loaded();
        if self.saved_recheck.waits_for_library() {
            self.saved_recheck.list();
        } else {
            // Whatever saved results since (the automatic pass, a check on
            // another page), the box follows the numbers beside it.
            self.saved_recheck.results_changed();
        }
        self.look_at_folder_names_if_due();
        self.titles_are_due();
    }

    /// The same reading went well after it had failed: its message goes by
    /// itself. Every other message stays until it is dismissed.
    fn reading_succeeded(&mut self, title: &str) {
        if let Some(gone) = notice_for_background_error(Some(title), "") {
            waiting_settings::drop_line(&mut self.notice, &gone.message);
        }
    }

    fn library_loaded(&mut self, id: u64, library: SharedLibrary) {
        self.reading_succeeded(LOADING_LIBRARY);
        self.busy_rereads = 0;
        self.scan_pause
            .library_arrived(library.scan_stopped_at.as_ref());
        // A scan stopped with Cancel says so, and what it had already saved.
        // A paused scan has its own line with Resume instead.
        let stopped = scan_stopped::said(library.scan_stopped, self.scan_pause.paused().is_some());
        // One settle per job: a scan that skipped
        // unreadable folders is "Needs attention",
        // never a plain success (Night Watch S06-06).
        let loaded = format!(
            "{}{} games{} available to browse. Original game files were not changed.{}{}",
            stopped
                .as_deref()
                .map(|stopped| format!("{stopped} "))
                .unwrap_or_default(),
            browse_play::thousands(library.total()),
            library.plus_updates_and_dlc(),
            library
                .scan_note
                .as_deref()
                .map(|note| format!(" {note}"))
                .unwrap_or_default(),
            if library.details_unavailable {
                format!(" {}", library::DETAILS_UNAVAILABLE)
            } else {
                String::new()
            }
        );
        if library.details_unavailable && library.scan_warning.is_none() {
            self.notice = Some(Notice {
                message: library::DETAILS_UNAVAILABLE.into(),
                done: false,
                technical: String::new(),
            });
        }
        match &library.scan_warning {
            Some(warning) => {
                self.activity
                    .finish(id, format!("{warning} {loaded}"), Some(warning.clone()));
                self.notice = Some(Notice {
                    message: warning.clone(),
                    done: false,
                    technical: String::new(),
                });
            }
            None => self.activity.finish(id, loaded, None),
        }
        if let Some(stopped) = stopped {
            add_to_notice(&mut self.notice, scan_stopped::notice(stopped));
        }
        // Verdicts this library was read with need no second load.
        self.catalogue_verdicts_seen = self.catalogue_verdicts_seen.max(library.catalogue_verdicts);
        if self.first_rows_of.take() == Some(id) {
            // Its rows are shown already. Completed in place only when it
            // lists the same games in the same order: every index the window
            // holds then still names the same game.
            if self.library.same_games_as(&library) {
                // Only now has the load really opened the library.
                self.quiet_reload = false;
                self.first_rows_completed(library);
                self.complete_library_is_in();
                return;
            }
            // Different games (one was installed meanwhile): an ordinary
            // reload, which keeps the person's place by game, not by index.
            self.quiet_reload = true;
        }
        // A reload nobody asked for keeps the list where the person left it.
        if std::mem::take(&mut self.quiet_reload) {
            self.browse_play_remember_place();
        }
        let was_exact = catch_up_wiring::exact_ids(&self.library);
        self.replace_library(library);
        // Play asks this library which discs make one game: the launch side
        // holds no library snapshot of its own until a scan loads one.
        self.library.publish_launch_media();
        // Checked against what the library said before.
        self.forget_duplicate_results();
        // A move still waiting was judged against that library too.
        if let Some(cancel) = self
            .repair_job
            .and_then(|id| self.activity.jobs.get(&id))
            .and_then(|job| job.cancel.as_ref())
        {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.collections.library_changed(&self.library);
        self.recording_integrity.clear();
        self.game_enhancements.clear();
        // Remembered pages may name a game by an older catalogue
        // entry; point them at the current copy.
        let before = self.router.current.game();
        self.router.remap_games(|id| self.library.resolve(id));
        self.mods.remap_finder_game(|id| self.library.resolve(id));
        let after = self.router.current.game();
        self.moved_game = (before != after).then_some(after).flatten();
        self.library_failure = None;
        self.complete_library_is_in();
        self.problem_summary = None;
        self.missing.plan = None;
        self.loaded = true;
        self.indices.clear();
        // Loading is not the person choosing anything: a new computer's
        // empty library must not keep the welcome from opening.
        self.refilter();
        self.detail = None;
        self.review.verification_guidance.invalidate();
        self.detail_failed = None;
        // Artwork discovery walks every provider snapshot and every
        // catalogue row.  It is useful when the Artwork page is
        // opened, but it is not needed to make Home or Games usable.
        // Starting it here made a 132k-game load overlap the library
        // projection and could retain several full provider indexes.
        self.catch_up_newly_verified(&was_exact);
        self.drop_artwork_index_unless_same_library();
        // "Find duplicates" pressed while the results were unavailable.
        if std::mem::take(&mut self.duplicates_after_checks) {
            self.start_duplicate_scan();
        }
    }
    #[track_caller]
    fn load(&mut self, scan: bool) {
        let from = std::panic::Location::caller();
        log::info!(
            "gui_v2 library: read asked from {}:{} (scan {scan}; already running {}; reload wanted {})",
            from.file(),
            from.line(),
            self.load_job.is_some(),
            self.library_reload_wanted
        );
        self.load_from(scan, None);
    }

    /// Whether to read the library again now. A page that changed it asks
    /// once (`asked`); while something holds the catalogue the load would be
    /// refused, so the request is kept until it can be served.
    fn library_reload_due(&mut self, asked: bool) -> bool {
        // Its worker may finish while History is not being redrawn.
        self.database_recovery.poll();
        self.library_reload_wanted |= asked;
        self.load_job.is_none()
            && !self.catalogue_being_changed()
            && !self.database_recovery.working()
            && !self.library_repair.working()
            && !self.library_upgrade.running()
            && std::mem::take(&mut self.library_reload_wanted)
    }

    /// Results were carried over to the installed lists: the library is read
    /// again, as it may have read them before, and the list of games that need
    /// checking again is made again. No check is offered until the rows follow.
    fn take_results_carried_over(&mut self) -> bool {
        let moved = self.auto_identify.take_results_moved();
        if moved {
            self.rename_rule.hold_checks_until_rows_follow();
            self.saved_recheck.results_changed();
        }
        moved
    }

    /// Has the games a background check named judged again, off the window's
    /// thread, once the library is complete and nothing is changing it. A
    /// whole read that starts meanwhile shows them itself.
    fn renew_checked_games(&mut self) {
        if self.games_to_renew.is_none()
            || self.renewing.is_some()
            || self.load_job.is_some()
            || !self.library.settled()
            || self.catalogue_being_changed()
        {
            return;
        }
        let games = self.games_to_renew.take().unwrap_or_default();
        self.renewing = Some((self.library.clone(), self.library_number));
        let sent = self.send(
            0,
            Command::RenewGames {
                library: self.library.clone(),
                games,
            },
        );
        if !sent {
            self.games_renewed(None);
        }
    }

    /// The worker's answer: taken over when the window still shows the very
    /// library it was made from. A whole read that began since has read the
    /// saved results itself.
    fn games_renewed(&mut self, library: Option<SharedLibrary>) {
        let Some((from, number)) = self.renewing.take() else {
            return;
        };
        if self.load_job.is_some() || self.library_number != number {
            return;
        }
        match library {
            Some(library) if Arc::ptr_eq(&from, &self.library) => {
                drop(from);
                self.first_rows_completed(library);
            }
            _ => {
                self.auto_identify.library_is_read_for_it();
                self.library_reload_wanted = true;
            }
        }
    }

    /// The start-up check gave catalogues a new verdict after the library
    /// read the list (it is never waited for long): read it again, once,
    /// when no load is running and nothing the person is looking through
    /// would be thrown away by it. True when the library should be read.
    fn take_later_catalogue_verdicts(&mut self) -> bool {
        let verdicts = crate::dat_catalogue_picker::startup_verdicts_generation();
        if verdicts > self.catalogue_verdicts_seen
            && self.load_job.is_none()
            && !self.reviewing_library_results()
        {
            self.catalogue_verdicts_seen = verdicts;
            self.quiet_reload = true;
            return true;
        }
        false
    }

    /// The look at folder names changed something: read the library again
    /// the same quiet way as for later catalogue verdicts (the list stays
    /// where the person left it), and not while a review would be lost.
    fn take_folder_names_reload(&mut self) -> bool {
        if self.folder_names_reload && self.load_job.is_none() && !self.reviewing_library_results()
        {
            self.folder_names_reload = false;
            self.quiet_reload = true;
            return true;
        }
        false
    }

    /// Whether a review a fresh library would throw away is open: missing
    /// games, duplicate results or a duplicate-move preview.
    fn reviewing_library_results(&self) -> bool {
        self.missing.plan.is_some()
            || self.duplicate_report.is_some()
            || self.repair_preview.is_some()
            || self.duplicate_review.view.is_some()
    }

    /// Whether a rename, Undo or organisation is applying changes to the
    /// library right now. A load reads the whole library for a minute or more
    /// and, in the library's journal mode, would keep that operation from
    /// saving, so none starts until it has finished.
    fn catalogue_being_changed(&self) -> bool {
        self.rename_rule.writing()
            // The Organise Library page is moving games or putting them back.
            || self.folder_check.organise.changing()
            || self.canonical_organisation_job.as_ref().is_some_and(|job| {
                matches!(
                    job.kind,
                    CanonicalOrganisationJobKind::Apply | CanonicalOrganisationJobKind::Rollback
                )
            })
    }

    /// `resume`: scan only what a paused scan left (see `scan_pause`).
    fn load_from(&mut self, scan: bool, resume: Option<archivefs_core::ScanStoppedAt>) {
        if self.load_job.is_some() {
            return;
        }
        // A load during the upgrade would read the library it is rewriting;
        // the upgrade asks for the load itself when it has finished.
        if self.catalogue_being_changed() || self.library_upgrade.running() {
            self.library_reload_wanted = true;
            return;
        }
        // A database rollback or reconciliation holds the catalogue's
        // exclusion; a load or scan would only be refused by its locks.
        if self.library_repair.working() {
            self.notice = Some(Notice {
                message: "Your library is being checked or repaired. It loads by itself when that has finished; nothing was started.".into(),
                done: false,
                technical: "Refused: the library repair worker holds the catalogue.".into(),
            });
            return;
        }
        if self.database_recovery.working() {
            self.notice = Some(Notice {
                message: "A database recovery action is running. Load or scan again when it has finished; nothing was started.".into(),
                done: false,
                technical: "Refused: History's database restore/rollback worker holds the catalogue.".into(),
            });
            return;
        }
        // A scan saves into the library, which waits for its upgrade.
        if scan && (self.library.upgrade.is_some() || self.library_upgrade.running()) {
            self.notice = Some(Notice {
                message: "Upgrade the library database before scanning; nothing was started."
                    .into(),
                done: false,
                technical: library_upgrade::UNTIL_THEN.into(),
            });
            return;
        }
        // Database status's upgrade scan writes the same catalogue.
        if scan && self.tools.database.upgrading() {
            self.notice = Some(Notice {
                message: "A library database upgrade is running. Scan again when it has finished; nothing was started.".into(),
                done: false,
                technical: "Refused: Database status is scanning to upgrade the catalogue.".into(),
            });
            return;
        }
        // So does adding or taking out a homebrew game.
        if scan && self.tools.homebrew_browser.changing_library() {
            self.notice = Some(Notice {
                message: "A homebrew game is being added or taken out. Scan again when it has finished; nothing was started.".into(),
                done: false,
                technical: "Refused: the Homebrew page holds the catalogue writer.".into(),
            });
            return;
        }
        // So does a Sources-page action on the embedded native app (Night Watch S06-04).
        if scan && self.native_catalogue_writer_busy() {
            self.notice = Some(Notice {
                message: "A Sources action is still running. Scan again when it has finished; nothing was started.".into(),
                done: false,
                technical: "Refused: the native Sources page holds the catalogue writer.".into(),
            });
            return;
        }
        let id = self.activity.queue_with(
            if scan {
                scan_history::SCAN_JOB_TITLE
            } else {
                LOADING_LIBRARY
            },
            Route::Section(Section::Games),
            if scan {
                activity::CancelPolicy::AfterCurrentStep
            } else {
                activity::CancelPolicy::NotCancellable
            },
        );
        let cancel = self.job_cancel_flag(id);
        self.load_job = Some(id);
        self.saves_states.library_load_started = Some(std::time::Instant::now());
        self.scan_job = scan.then_some(id);
        if scan && let Some(workflows) = &mut self.native_workflows {
            // Close the one-frame window before the next per-frame sync.
            workflows.app.external_catalogue_writer_busy = true;
        }
        // This read shows every saved result itself.
        self.games_to_renew = None;
        self.renewing = None;
        if !self.send(
            id,
            Command::Load {
                scan,
                cancel,
                resume,
            },
        ) {
            // load_job keeps its existing contract (the refused job stays
            // recorded, as the disconnected-backend tests rely on). Only the
            // scan state added for the writer gate is released, so a refused
            // scan cannot hold the native Sources writers forever.
            self.scan_job = None;
            if let Some(workflows) = &mut self.native_workflows {
                workflows.app.external_catalogue_writer_busy = false;
            }
        } else if scan {
            self.scan_pause.scan_started();
        }
    }
    /// A retry of the installed-games refresh ended (the library database was
    /// busy at first): load the Library again to show what it added, or say
    /// once, in one plain sentence, that it could not.
    fn installed_games_retry_ended(&mut self, end: installed_retry::End) {
        match end {
            // Not `load` itself: a load may be running (the retry can end
            // before it does) and would be skipped silently. The request is
            // kept until `library_reload_due` can serve it.
            installed_retry::End::Refreshed => self.library_reload_wanted = true,
            installed_retry::End::GaveUp => {
                self.notice = Some(Notice {
                    message: installed_retry::GAVE_UP.into(),
                    done: false,
                    technical: "The installed-games refresh could not write the library database after several tries.".into(),
                });
            }
        }
    }
    /// Whether the embedded native app is writing the catalogue (a Sources
    /// action, an alias or platform change, a missing-entry removal, or a
    /// database load). Blue's own scan must not start meanwhile.
    fn native_catalogue_writer_busy(&self) -> bool {
        self.native_workflows
            .as_ref()
            .is_some_and(|workflows| !workflows.app.native_writers_idle())
    }
    /// While an Undo of an organisation runs on its worker, closing the window
    /// asks first: it can keep waiting, or stop after the record in progress
    /// and close when that has finished. Either way the journal stays clean
    /// (every record is journalled; one not reached is undone by pressing
    /// Undo again). Logging out or shutting down is never blocked by this.
    fn hold_exit_during_undo(&mut self, context: &egui::Context) {
        use std::time::Instant;
        let organise = &mut self.folder_check.organise;
        let held = egui::Id::new("undo_exit_held_notice");
        let seen = egui::Id::new("undo_progress_seen");
        let wished = egui::Id::new("undo_wish_seen");
        if !organise.changing() {
            context.data_mut(|d| {
                d.remove::<bool>(held);
                d.remove::<(usize, Instant)>(seen);
                d.remove::<Instant>(wished);
            });
            organise.close_anyway = false;
            if std::mem::take(&mut organise.close_when_done) {
                context.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        // "Close anyway" was chosen after a stuck step: let the close through.
        if organise.close_anyway {
            return;
        }
        let now = Instant::now();
        // How long ago progress last moved (it moves per library folder or
        // record, so a long healthy step looks quiet too).
        let done = organise.progress.counts().0;
        let quiet = context.data_mut(|d| {
            let entry = d.get_temp_mut_or_insert_with(seen, || (done, now));
            if entry.0 != done {
                *entry = (done, now);
            }
            now.duration_since(entry.1)
        });
        // How long ago the person asked to stop or to close.
        let wish = organise
            .progress
            .cancel
            .load(std::sync::atomic::Ordering::Relaxed)
            || organise.close_when_done;
        let since_wish = if wish {
            Some(now.duration_since(
                context.data_mut(|d| *d.get_temp_mut_or_insert_with(wished, || now)),
            ))
        } else {
            // No wish now: a later one counts from its own start.
            context.data_mut(|d| d.remove::<Instant>(wished));
            None
        };
        if context.input(|i| i.viewport().close_requested()) {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            context.data_mut(|d| d.insert_temp(held, true));
        }
        // Stays on screen while the close waits for the step to end.
        let shown =
            context.data(|d| d.get_temp::<bool>(held)).unwrap_or(false) || organise.close_when_done;
        if shown {
            crate::ui::components::centered_window("EmuWiz is changing your library")
                .collapsible(false)
                .resizable(false)
                .show(context, |ui| {
                    ui.label(if organise.close_when_done {
                        "EmuWiz will close as soon as the step in progress is finished."
                    } else if organise.settling {
                        "EmuWiz is finishing interrupted folder moves. Closing now is safe only after the one in progress, so the window closes when it is done."
                    } else if organise.undoing {
                        "An Undo is still running. Everything it has put back is journalled, and what is not reached yet stays undoable: press Undo again later to finish it."
                    } else {
                        "Games are being moved. Each move is journalled and Undo puts it back; stopping finishes the game in progress first."
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Keep waiting").clicked() {
                            // Also withdraws a close that was only waiting.
                            organise.close_when_done = false;
                            context.data_mut(|d| d.remove::<bool>(held));
                        }
                        if !organise.close_when_done {
                            let stop_label = if organise.settling {
                                "Close when it is done"
                            } else {
                                "Stop after this move, then close"
                            };
                            if ui.button(stop_label).clicked() {
                                // Settling a folder move is never cut short:
                                // only the close waits for it.
                                if !organise.settling {
                                    organise
                                        .progress
                                        .cancel
                                        .store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                organise.close_when_done = true;
                                context.data_mut(|d| d.remove::<bool>(held));
                            }
                        }
                    });
                    // A drive that no longer answers can hold the step for
                    // ever. Closing is offered after a long wait; the words are
                    // honest: EmuWiz cannot tell whether the step still works.
                    if organise::close_anyway_offered(since_wish, quiet) {
                        ui.separator();
                        ui.label(
                            "EmuWiz cannot tell whether this step is still working (its drive may no longer answer). It is recorded in the journal and can be finished the next time EmuWiz starts.",
                        );
                        if ui.button("Close anyway").clicked() {
                            organise.close_anyway = true;
                            context.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                });
        }
        context.request_repaint_after(std::time::Duration::from_millis(500));
    }

    /// Every frame, whatever page is showing: runs the saved maintenance
    /// schedule on a worker, waiting while a game or library work is running.
    /// While a package change waits for the system password prompt, nothing
    /// has changed: say what it waits for and let the player cancel. Once apt
    /// is really working, closing the window is held (closing would break
    /// apt's output pipe in the middle of dpkg) and a notice says why.
    /// Logging out or shutting down is never blocked by this.
    fn hold_exit_during_apt(&mut self, context: &egui::Context) {
        use archivefs_core::emulator_maintenance::{
            AptStepState, apt_step_state, cancel_apt_password_wait,
        };
        let held = egui::Id::new("apt_exit_held_notice");
        match apt_step_state() {
            AptStepState::Idle => {
                context.data_mut(|d| d.remove::<bool>(held));
            }
            AptStepState::WaitingForPassword => {
                crate::ui::components::centered_window("Waiting for your password")
                    .collapsible(false)
                    .resizable(false)
                    .show(context, |ui| {
                        ui.label(
                            "EmuWiz is waiting for you to enter your password in the system prompt before it changes the package. Nothing has been changed yet.",
                        );
                        if ui.button("Cancel (change nothing)").clicked() {
                            cancel_apt_password_wait();
                        }
                    });
                context.request_repaint_after(std::time::Duration::from_millis(500));
            }
            AptStepState::Working => {
                if context.input(|i| i.viewport().close_requested()) {
                    context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    context.data_mut(|d| d.insert_temp(held, true));
                }
                if context.data(|d| d.get_temp::<bool>(held)).unwrap_or(false) {
                    crate::ui::components::centered_window("EmuWiz is finishing a package change")
                        .collapsible(false)
                        .resizable(false)
                        .show(context, |ui| {
                            ui.label(
                                "The package manager is working. Closing now could leave the package half changed, so the window stays open until it is done; try closing again then.",
                            );
                        });
                }
                context.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
    }

    fn tick_emulator_maintenance(&mut self, context: &egui::Context) {
        let hold_off = self
            .native_workflows
            .as_ref()
            .is_some_and(|w| w.maintenance_hold_off());
        if let Some(summary) = self.emulator_scheduler.tick(context, hold_off) {
            let job = self.activity.queue(
                "Emulator maintenance",
                routes::Route::Section(routes::Section::Emulators),
                false,
            );
            self.activity.not_library_work(job);
            self.activity.start(job);
            self.activity.finish(job, summary, None);
        }
    }

    fn refresh_environment(&mut self, context: &egui::Context) {
        if self.environment_job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Checking EmuWiz setup",
            Route::Section(Section::Setup),
            false,
        );
        self.activity.not_library_work(id);
        self.environment_job = Some(id);
        if self.send(id, Command::EnvironmentCheck) {
            context.request_repaint();
        }
    }
    fn start_snapshot_history(
        &mut self,
        root: std::path::PathBuf,
        targets: Vec<save_snapshots::SnapshotTarget>,
        game_content: Option<archivefs_core::save_library::pre_cheat::CataloguedGame>,
        for_key: (i64, u64),
    ) {
        let generation = self.saves_states.generation;
        // Every read says whose it is: its answer is listed only while that
        // game is still the one shown.
        self.saves_states.snapshots.history_for = Some(for_key);
        self.saves_states.snapshots.history_started = Some(std::time::Instant::now());
        let id = self.activity.queue(
            "Checking save snapshots",
            Route::Section(Section::Saves),
            false,
        );
        self.saves_states.snapshots.history_job = Some(id);
        if !self.send(
            id,
            Command::SaveSnapshotHistory {
                root,
                targets,
                game_content,
                generation,
            },
        ) {
            self.saves_states.snapshots.history_job = None;
        }
    }
    fn start_snapshot_create(
        &mut self,
        root: std::path::PathBuf,
        target: save_snapshots::SnapshotTarget,
        off_queue: bool,
    ) {
        let panel = &mut self.saves_states.snapshots;
        if panel.create_job.is_some() || panel.history_job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Creating a save snapshot",
            Route::Section(Section::Saves),
            false,
        );
        self.saves_states.snapshots.create_job = Some(id);
        self.saves_states.snapshots.feedback = None;
        if !self.send(
            id,
            Command::CreateSaveSnapshot {
                root,
                target,
                off_queue,
            },
        ) {
            self.saves_states.snapshots.create_job = None;
        }
    }
    fn start_save_tracking(&mut self, job: save_tracking::Job) {
        if self.saves_states.tracking.job.is_some() {
            return;
        }
        let label = match job {
            save_tracking::Job::Confirm { .. } => "Tracking an existing save",
            save_tracking::Job::Withdraw { .. } => "Taking back a save confirmation",
            save_tracking::Job::RememberStateChoices(_) => "Remembering your choice of game",
        };
        let id = self
            .activity
            .queue(label, Route::Section(Section::Saves), false);
        self.saves_states.tracking.job = Some(id);
        if !self.send(id, Command::SaveTracking(job)) {
            self.saves_states.tracking.job = None;
        }
    }
    fn start_card_restore(&mut self, label: &'static str, job: card_restore::Job) {
        if self.saves_states.card_restore.job.is_some() {
            return;
        }
        let id = self
            .activity
            .queue(label, Route::Section(Section::Saves), false);
        self.saves_states.card_restore.job = Some(id);
        if !self.send(id, Command::CardRestore(Box::new(job))) {
            self.saves_states.card_restore.job = None;
        }
    }
    fn start_xbox_saves(&mut self, label: &'static str, job: xbox_saves::Job) {
        if self.saves_states.xbox.job.is_some() {
            return;
        }
        let id = self
            .activity
            .queue(label, Route::Section(Section::Saves), false);
        self.saves_states.xbox.job = Some(id);
        if !self.send(id, Command::XboxSaves(Box::new(job))) {
            self.saves_states.xbox.job = None;
        }
    }
    /// "Copy this save to this computer": one copy at a time.
    /// `remember`: keep the copy as this save's working copy. Off for a save
    /// listed only by its file name, whose copy claims no owner.
    fn start_save_local_copy(
        &mut self,
        original: std::path::PathBuf,
        folder: std::path::PathBuf,
        remember: bool,
    ) {
        let copy = &mut self.saves_states.snapshots.local_copy;
        if copy.job.is_some() {
            return;
        }
        let id = self.activity.queue(
            "Copying a save to this computer",
            Route::Section(Section::Saves),
            false,
        );
        copy.job = Some(id);
        copy.original = Some(original.clone());
        copy.result = None;
        copy.untied = !remember;
        let records = self
            .saves_states
            .snapshots
            .root
            .as_deref()
            .filter(|_| remember)
            .map(archivefs_core::save_storage_guard::working_copy_root_beside);
        if !self.send(
            id,
            Command::SaveLocalCopy {
                original,
                folder,
                records,
            },
        ) {
            self.saves_states.snapshots.local_copy.job = None;
        }
    }
    /// Looks again at Xbox drives that were open, keeping the list shown.
    /// Every such re-check reuses one Activity entry.
    fn start_xbox_recheck(&mut self) {
        const LABEL: &str = "Checking an Xbox drive that was open";
        let xbox = &self.saves_states.xbox;
        if xbox.job.is_some() {
            return;
        }
        let id = match xbox.recheck_entry {
            Some(id) if self.activity.reopen(id, LABEL) => id,
            _ => self
                .activity
                .queue(LABEL, Route::Section(Section::Saves), false),
        };
        self.saves_states.xbox.recheck_entry = Some(id);
        self.saves_states.xbox.job = Some(id);
        if !self.send(id, Command::XboxSaves(Box::new(xbox_saves::Job::Read))) {
            self.saves_states.xbox.job = None;
        }
    }
    fn start_single_file_restore(&mut self, label: &'static str, job: single_file_restore::Job) {
        if self.saves_states.single_file.job.is_some() {
            return;
        }
        let id = self
            .activity
            .queue(label, Route::Section(Section::Saves), false);
        self.saves_states.single_file.job = Some(id);
        self.saves_states.single_file.started_for = self.saves_states.snapshots.wanted;
        if !self.send(id, Command::SingleFileRestore(Box::new(job))) {
            self.saves_states.single_file.job = None;
        }
    }
    /// Records how a save, card or snapshot step ended. A refused or failed
    /// step is "Needs attention" in Activity and Home, never a green
    /// "Finished": the message is what the person was shown inline.
    fn start_untied_check(
        &mut self,
        saves: Vec<(
            archivefs_core::persistent_state_inventory::StateEmulator,
            std::path::PathBuf,
        )>,
        key: (i64, u64),
    ) {
        let id = self.activity.queue(
            "Checking saves EmuWiz has not tied to this game",
            Route::Section(Section::Saves),
            false,
        );
        self.saves_states.snapshots.untied.job = Some(id);
        if !self.send(id, Command::UntiedSaveCheck { saves, key }) {
            self.saves_states.snapshots.untied.job = None;
        }
    }
    /// Starts, off the window thread, each requested Undo check: the safety
    /// check and what happens to saves made since (History shows both).
    fn start_undo_checks(&mut self) {
        for (txn, number) in std::mem::take(&mut self.history_view.check_requests) {
            let Some(entry) = self
                .history_view
                .entries
                .iter()
                .find(|entry| entry.transaction_id == txn)
            else {
                self.history_view.check_failed(&txn);
                continue;
            };
            let entry = Box::new(entry.clone());
            let id = self.activity.queue(
                "Checking what Undo would do",
                Route::Section(Section::History),
                false,
            );
            self.undo_checks.insert(id, txn.clone());
            if !self.send(
                id,
                Command::UndoCheck {
                    id: txn.clone(),
                    number,
                    entry,
                },
            ) {
                self.undo_checks.remove(&id);
                self.history_view.check_failed(&txn);
            }
        }
    }
    fn settle_save_step(&mut self, id: u64, message: String, ok: bool) {
        if ok {
            self.activity.finish(id, message, None);
        } else {
            self.activity
                .settle(id, message.clone(), activity::Settled::Failed(message));
        }
    }
    /// The game list the Save Centre matches saves against is there: loaded,
    /// or it failed to load (saves are still listed, without game names).
    /// Only with every row known: a partial first page (`Library::arriving`)
    /// would show saves as unmatched and read the folders again later.
    fn library_ready_for_saves(&self) -> bool {
        (self.loaded && !self.library.still_loading()) || self.library_failure.is_some()
    }
    fn start_saves_inventory(&mut self) {
        if !self.library_ready_for_saves() {
            return;
        }
        if self.start_saves_check() {
            self.saves_states.before_library = false;
        }
    }
    /// "Look for saves now" while the library is still loading (a drive
    /// that hangs, a very large library): the saves are listed at once and
    /// matched to games again as soon as the library is there.
    fn look_for_saves_before_library(&mut self) {
        if self.library_ready_for_saves() {
            self.start_saves_inventory();
            return;
        }
        if self.start_saves_check() {
            self.saves_states.before_library = true;
        }
    }
    /// Starts a check with the library as it is now; false when none started.
    fn start_saves_check(&mut self) -> bool {
        // A PS2 Save Vault or Save Editor write since the last look (R6).
        self.saves_states
            .follow_outside_writes(crate::save_writes::status());
        if self.saves_states.loading || !self.saves_states.changing.is_empty() {
            return false;
        }
        self.saves_states.generation = self.saves_states.generation.wrapping_add(1);
        let generation = self.saves_states.generation;
        let id = self.activity.queue(
            "Checking save locations",
            Route::Section(Section::Saves),
            false,
        );
        self.saves_states.loading = true;
        self.saves_states.check_started = Some(std::time::Instant::now());
        self.saves_states.job = Some(id);
        self.saves_states.matched_library = Some(self.library_number);
        // Xbox drives are read again with the saves.
        self.saves_states.xbox.drives = None;
        // A failed title-ID read is tried again (its drive may be back).
        self.saves_states.xbox.forget_failed_title_reads();
        self.saves_states.error = None;
        // Finding the save locations, reading the person's remembered game
        // choices and matching states by file name all happen in the worker
        // (review of #780: no filesystem work on this thread).
        let library_stamp = self.library_number;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.saves_states.cancel = Some(cancel.clone());
        self.saves_states.started_epoch = Some(self.saves_states.change_epoch);
        if !self.send(
            id,
            Command::PersistentStateInventory {
                roots: Vec::new(),
                snes9x_keys: saves_states::verified_cartridge_keys(&self.library.games),
                queued_at: std::time::Instant::now(),
                library_stamp,
                change_epoch: self.saves_states.change_epoch,
                cancel,
                games: saves_states::name_candidates(&self.library.games),
                titles: self
                    .library
                    .games
                    .iter()
                    .map(|game| (game.archive.id, game.title.clone()))
                    .collect(),
                generation,
            },
        ) {
            self.saves_states.loading = false;
            return false;
        }
        true
    }
    /// Any surface that shows artwork calls this. The first request after a
    /// catalogue load builds the index in the background (never on the UI
    /// thread); later requests find it building or built and do nothing, so
    /// there is one index however many surfaces ask. Browse & Play is a
    /// consumer like any other: nothing needs to visit Museum first.
    fn ensure_artwork_index(&mut self) {
        // Built once from complete rows: ScreenScraper details and pictures
        // are part of the catalogue results still being read.
        if self.loaded
            && self.library.settled()
            && self.artwork.index.is_none()
            && !self.artwork.index_loading
        {
            self.start_artwork_index("Preparing artwork");
        }
    }
    /// The library was read again: the index under way is for the old rows.
    /// Its Activity entry ends with it. Left open, it counted as library work
    /// for the rest of the session, and whatever waits for other library work
    /// (listing new games, identification) waited for ever.
    fn artwork_index_given_up(&mut self) {
        self.artwork.index_loading = false;
        if let Some(id) = self.index_job.take() {
            self.activity.finish(
                id,
                "Started again: the library was read again meanwhile.".into(),
                None,
            );
        }
    }
    fn drop_artwork_index(&mut self) {
        self.artwork_built_from = None;
        if let Some(index) = self.artwork.index.take() {
            free_later::free_shared_large(index);
        }
        self.artwork_index_given_up();
    }
    /// The complete library is in. The index, built or under way, stays when
    /// the library says the same about every game as when it was started:
    /// reading the library again is then no reason to prepare artwork again.
    fn drop_artwork_index_unless_same_library(&mut self) {
        if self.artwork_built_from.is_some()
            && self.artwork_built_from == Some(media_sources::inputs_of(&self.library))
        {
            return;
        }
        self.drop_artwork_index();
    }
    fn refresh_artwork_index(&mut self) {
        self.start_artwork_index("Refreshing metadata and artwork");
    }
    fn start_artwork_index(&mut self, label: &str) {
        // A stopped index worker cannot restart: it was asked once and said
        // so, and asking again on every frame would only clear pictures and
        // add an activity entry each time.
        if self.artwork.index_loading || self.artwork.index_unavailable() {
            return;
        }
        self.artwork_built_from = Some(media_sources::inputs_of(&self.library));
        self.artwork.reload(self.library.clone());
        let id = self
            .activity
            .queue(label, Route::Section(Section::Artwork), false);
        self.activity
            .library_work_at_most(id, ARTWORK_HOLDS_OTHERS_FOR);
        self.activity.start(id);
        if self.artwork.index_unavailable() {
            self.activity.finish(
                id,
                ARTWORK_STOPPED.into(),
                Some("The artwork index worker is no longer running.".into()),
            );
            return;
        }
        self.index_job = Some(id);
    }
    fn go(&mut self, route: Route) {
        if self.leaving_running_finder(&route) {
            self.finder_leave = Some(FinderLeave::Go(route));
            return;
        }
        // The vault is a view inside the Save Centre: asking for the Save
        // Centre again leaves it.
        if route == Route::Section(Section::Saves) {
            self.saves_states.vault_open = false;
        }
        if route == Route::MameWorkflow {
            self.organisation.view = organisation::OrganisationView::MameNormalizer;
        }
        let resolved = match route.game() {
            Some(id) if self.library.resolve(id) != id => route.with_game(self.library.resolve(id)),
            _ => route.clone(),
        };
        self.moved_game = (resolved != route).then(|| resolved.game()).flatten();
        // Every page that works on a game's file (checks, identity review,
        // launch tasks, cheats) is closed to an installed game: it opens the
        // game's own details instead.
        let resolved = match resolved.game() {
            Some(id)
                if !matches!(resolved, Route::Game(_) | Route::BrowsePlayGame(_))
                    && self
                        .library
                        .game(id)
                        .is_some_and(|game| game.is_installed_game()) =>
            {
                Route::Game(id)
            }
            _ => resolved,
        };
        if matches!(resolved, Route::ReviewIdentity(_)) {
            // Re-read what is recorded each time the review is opened, so a
            // check or setup done elsewhere is reflected on return.
            self.review.invalidate();
        }
        if !matches!(resolved, Route::PlatformCheck(_))
            && let Some(workflows) = &mut self.native_workflows
        {
            workflows.leave_platform_check();
        }
        if let Some(id) = resolved.game() {
            self.active_game = Some(id);
        }
        self.router.go(resolved);
        // The page scroller position is remembered per page (page_memory).
        self.reset_page_scroll = true;
        self.handoff_status = None;
        self.navigation_changed();
    }

    fn handle_onboarding_action(
        &mut self,
        context: &egui::Context,
        action: Option<onboarding::Action>,
    ) {
        match action {
            None => {}
            Some(onboarding::Action::DismissAndAddFolder) => {
                self.welcome_dismissed = true;
                self.preferences_dirty = Some(Instant::now());
                self.quick_target(quick_actions::QuickTarget::AddFolder);
            }
            Some(onboarding::Action::DismissAndGoHome) => {
                self.welcome_dismissed = true;
                self.preferences_dirty = Some(Instant::now());
                self.go(Route::Home);
            }
            Some(onboarding::Action::Refresh) => self.refresh_environment(context),
            // Adding a game folder is the one-step picker, not the technical
            // Sources page.
            Some(onboarding::Action::Open(Section::Sources)) => {
                self.quick_target(quick_actions::QuickTarget::AddFolder)
            }
            Some(onboarding::Action::Open(section)) => self.go(Route::Section(section)),
            Some(onboarding::Action::OpenTool(page)) => self.go(Route::Tool(page)),
            Some(onboarding::Action::OpenPlatform(platform)) => {
                self.doctor_platform = Some(platform);
            }
            Some(onboarding::Action::OpenGame(game)) => {
                self.go(Route::Task {
                    section: Section::Launch,
                    game,
                });
            }
            // Only remembered: the dialog asks before anything is created.
            Some(onboarding::Action::RequestCreate(confirm)) => {
                self.setup_actions.confirm = Some(confirm);
            }
            Some(onboarding::Action::CopySummary) => {
                self.setup_actions.summary_copied = false;
                let id = self.activity.queue(
                    "Preparing the Doctor summary",
                    Route::Section(Section::Setup),
                    false,
                );
                self.setup_actions.summary_job = Some(id);
                self.send(id, Command::DoctorSummary);
            }
        }
    }
    /// Some window managers deliver a resize without a following event, which
    /// left the surface at its old size until the next input. A size change
    /// asks for an immediate repaint and one settling repaint after it.
    fn note_window_resize(&mut self, context: &egui::Context) {
        let size = context.content_rect().size();
        if resize_needs_repaint(self.last_screen_size, size) {
            context.request_repaint();
            context.request_repaint_after(Duration::from_millis(50));
        }
        self.last_screen_size = Some(size);
    }

    fn navigation_changed(&mut self) {
        // Choosing any location closes the All Tools browser.
        self.simple.all_tools = false;
        // Only the tile on Game Details opens the Museum on one game. Leaving
        // the Museum (to Cheats & Mods from its card, say) parks that game;
        // Back brings the same game back, any other way in shows the whole
        // Museum.
        if self.router.current != Route::Tool(routes::ToolPage::RosettaMuseum) {
            if let Some(game) = self.cheats_centre.known.take_museum_game() {
                self.parked_museum_game = Some(game);
            }
        } else if self.came_back {
            if let Some(game) = self.parked_museum_game.take() {
                self.cheats_centre.known.set_museum_game(Some(&game));
            }
        } else {
            self.parked_museum_game = None;
            // Entered from another page: the selected game's exhibits open.
            self.cheats_centre.known.in_library.entered();
            self.rosetta.museum.entered();
        }
        // A held "Close the game window?" belongs to the page just left.
        self.finder_leave = None;
        // Back and forward land on a game too: that game is the one being
        // worked on.
        if let Some(id) = self.router.current.game() {
            self.active_game = Some(id);
        }
        self.interacted = true;
        self.preferences_dirty = Some(Instant::now());
        self.screenshots = false;
        self.detail_generation += 1;
        // Cheat Finder (or any other page) may have saved, edited or deleted
        // cheats: the Cheats card reads the store again on the next visit.
        self.game_cheats.invalidate();
        // A file that was missing may be back: look again on the next visit.
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| !detail.file_present)
        {
            self.detail = None;
        }
        self.review.verification_guidance.invalidate();
        self.detail_failed = None;
        // Cancelled artwork remains resumable; entering a game/browser resumes it.
        self.artwork.paused = false;
    }
    fn back(&mut self) {
        // Back first closes the All Tools browser, returning to the page
        // underneath it.
        if self.simple.all_tools_open() {
            self.simple.all_tools = false;
            return;
        }
        if self.leaving_running_finder(&Route::Home) {
            self.finder_leave = Some(FinderLeave::Back);
            return;
        }
        self.router.back();
        self.came_back = true;
        self.navigation_changed();
        self.came_back = false;
    }
    /// Reads the Cheat Finder session's events (every frame) and gives a
    /// closing report to the Activity entry waiting for it, a kept folder
    /// as needing attention.
    fn poll_finder_and_report(&mut self) {
        let Some(end) = self.mods.poll_finder() else {
            return;
        };
        let error = end.kept.then(|| end.summary.clone());
        match end.job {
            Some(job) => self.activity.finish(job, end.summary, error),
            // A kept folder always reaches Activity, however the session
            // was stopped and wherever the person is.
            None if end.kept => {
                let route = end
                    .game
                    .map_or(Route::Section(Section::Mods), Route::CheatFinder);
                let job = self
                    .activity
                    .queue("Cheat Finder: temporary folder kept", route, false);
                self.activity.start(job);
                self.activity.finish(job, end.summary, error);
            }
            None => {}
        }
    }

    /// A finished platform check opens its results, unless that would leave
    /// a running Cheat Finder game without asking: the results then wait on
    /// the Check page.
    fn show_check_results(&mut self) {
        let check = Route::Section(Section::Check);
        if !self.leaving_running_finder(&check) {
            self.router.current = check;
        }
    }

    /// True when this navigation would leave the Cheat Finder page while
    /// its game runs, so the person is asked first.
    fn leaving_running_finder(&self, to: &Route) -> bool {
        matches!(self.router.current, Route::CheatFinder(_))
            && !matches!(to, Route::CheatFinder(_))
            && self.mods.finder_running()
            && !self.mods.finder_stopping()
    }

    /// The answer to "Close the game window?". `close`: the game is closed
    /// through the finder's normal quit path and the navigation goes on;
    /// otherwise the person stays.
    fn answer_finder_leave(&mut self, close: bool) {
        let Some(leave) = self.finder_leave.take() else {
            return;
        };
        if !close {
            return;
        }
        // The closing report goes to the Activity list, since the page is
        // left before it arrives.
        if let Some(game) = self.mods.finder_game() {
            let job = self.activity.queue(
                "Closing the Cheat Finder game",
                Route::CheatFinder(game),
                false,
            );
            self.activity.start(job);
            self.mods.set_finder_close_job(job);
        }
        self.mods.stop_finder();
        // The session is now closing (it stays in the slot until it has),
        // so the guard does not ask again.
        match leave {
            FinderLeave::Go(route) => self.go(route),
            FinderLeave::Back => self.back(),
        }
    }

    /// Writes what was changed and is not on disk yet. Before the settings
    /// were read there is nothing of the person's to write.
    fn save_preferences_before_closing(&mut self) {
        if !self.preferences_restored
            || self.preferences_dirty.is_none() && !self.preferences_saves.waiting()
        {
            return;
        }
        let save = self.preferences_saves.ask(self.saved_preferences());
        match save.write() {
            Ok(()) => self.preferences_dirty = None,
            Err(error) => eprintln!("The settings could not be saved while closing: {error}"),
        }
    }

    /// What Blue writes to `gui-v2.json`: the live state, not a default.
    fn saved_preferences(&self) -> Preferences {
        Preferences {
            route: self.router.current.clone(),
            filter: self.filter.clone(),
            playing_library: crate::playing_library_page::preferences::SavedPreferences::from_state(
                &self.playing_library,
            ),
            welcome_dismissed: self.welcome_dismissed,
            cheat_tracking_dismissed: self.saves_states.cheat_tracking_dismissed.clone(),
            beginner_hints_enabled: self.beginner_hints_enabled,
            amiga_display: self.amiga_display,
            auto_identify: self.auto_identify.enabled,
            auto_identify_remote: self.auto_identify.include_remote,
            auto_identify_local_archives: self.auto_identify.include_local_archives,
            list_new_games: self.new_arrivals.enabled,
            document_roots: self.document_preferences.roots.clone(),
            document_associations: self.document_preferences.associations.clone(),
            document_reading: self.document_preferences.reading.clone(),
            simple_shell: self.simple.enabled,
            classic_view: !self.simple.enabled,
            ui_scale: self.simple.ui_scale,
            nav_pinned: self.simple.nav.pinned.clone(),
            nav_collapsed: self.simple.nav.collapsed.clone(),
            collection_sort: self.collections.sort,
            one_per_game: self.one_per_game.view,
        }
    }

    fn restore_preferences(&mut self, mut preferences: Preferences) {
        self.welcome_dismissed = preferences.welcome_dismissed;
        self.saves_states.cheat_tracking_dismissed = preferences.cheat_tracking_dismissed.clone();
        self.beginner_hints_enabled = preferences.beginner_hints_enabled;
        self.auto_identify.enabled = preferences.auto_identify;
        self.auto_identify.include_remote = preferences.auto_identify_remote;
        self.auto_identify.include_local_archives = preferences.auto_identify_local_archives;
        self.new_arrivals.enabled = preferences.list_new_games;
        self.amiga_display = preferences.amiga_display;
        self.simple.enabled = simple_shell::blue_enabled(&preferences);
        self.simple.set_ui_scale(preferences.ui_scale);
        self.simple.nav.pinned = preferences.nav_pinned.clone();
        self.simple.nav.collapsed = preferences.nav_collapsed.clone();
        self.document_preferences.roots = preferences.document_roots.clone();
        self.document_preferences.associations = preferences.document_associations.clone();
        self.document_preferences.reading = preferences.document_reading.clone();
        preferences.route = migrate_route(preferences.route);
        preferences
            .playing_library
            .restore(&mut self.playing_library);
        if !self.interacted {
            let keep_onboarding = self
                .environment
                .as_ref()
                .is_some_and(|snapshot| snapshot.is_fresh() && !self.welcome_dismissed);
            if !keep_onboarding {
                self.router.current = preferences.route;
            }
            self.filter = preferences.filter;
            self.collections.sort = preferences.collection_sort;
            self.one_per_game.view = preferences.one_per_game;
            self.filter_dirty = Some(Instant::now());
        }
        self.preferences_restored = true;
    }

    /// After a search or filter, a selected game the new list does not hold is
    /// deselected, so the side panel never shows a game that is not in the
    /// results (the same rule choosing a system already follows).
    fn drop_selection_the_list_no_longer_has(&mut self) {
        let Route::BrowsePlayGame(id) = self.router.current else {
            return;
        };
        let listed = self
            .library
            .by_id
            .get(&id)
            .is_some_and(|position| self.indices.contains(position));
        if !listed {
            self.go(Route::BrowsePlay);
        }
    }
    fn change_filter(&mut self) {
        self.refilter();
        self.interacted = true;
        self.preferences_dirty = Some(Instant::now());
    }
    /// Works the list out again (a new library, a changed filter).
    fn refilter(&mut self) {
        self.filter_generation += 1;
        self.filter_dirty = Some(Instant::now());
    }
    fn check_platform(&mut self, platform: String) {
        self.check_platform = Some(platform);
        self.verification = None;
        self.go(Route::Section(Section::Check));
    }
    fn start_verification(&mut self) {
        // Counted from complete rows only (see the Check page).
        if !self.library.settled() {
            return;
        }
        let Some(platform) = self.check_platform.clone() else {
            return;
        };
        let games = self
            .library
            .games
            .iter()
            .filter(|game| game.platform == platform)
            .cloned()
            .collect::<Vec<_>>();
        let id = self.activity.queue(
            &format!(
                "Checking {}",
                archivefs_core::platform::display_name_for(&platform)
            ),
            Route::Section(Section::Check),
            true,
        );
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
        self.verification_job = Some(id);
        self.send(
            id,
            Command::Verify {
                platform,
                games,
                cancel,
            },
        );
    }
    fn start_duplicate_scan(&mut self) {
        if self.duplicate_job.is_some() {
            return;
        }
        // Saved hashes are part of the catalogue results: compare once they
        // are in (started by `first_rows_completed`), never from a list
        // whose results could not be read.
        if !self.library.settled() || self.library.results_failed() {
            self.duplicates_after_checks = true;
            return;
        }
        self.duplicates_after_checks = false;
        let id = self.activity.queue_with(
            DUPLICATE_SCAN_TITLE,
            Route::Section(Section::Duplicates),
            activity::CancelPolicy::SafeNow,
        );
        let cancel = self.job_cancel_flag(id);
        self.duplicate_job = Some(id);
        self.send(
            id,
            Command::ScanDuplicates {
                // Installed games are never compared, hashed or offered.
                games: self.library.file_games(),
                scope: duplicates_known::Scope::WholeLibrary,
                cancel,
            },
        );
    }
    /// The cancel flag the job's worker polls; the Activity model owns it.
    fn job_cancel_flag(&self, id: u64) -> Arc<std::sync::atomic::AtomicBool> {
        self.activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)))
    }
    fn start_problem_summary(&mut self) {
        // Identity problems need the catalogue results: counted once, after
        // they are in (Home and Problems say "Checking…" until then).
        if self.problem_summary_job.is_some() || !self.library.settled() {
            return;
        }
        let id = self.activity.queue(
            "Checking saved problem evidence",
            Route::Section(Section::Problems),
            false,
        );
        self.problem_summary_job = Some(id);
        self.send(
            id,
            Command::BuildProblemSummary {
                library: self.library.clone(),
                // Only files that were compared are a problem to report.
                duplicates: self
                    .duplicate_report
                    .as_ref()
                    .filter(|report| report.origin == library::ReportOrigin::WholeLibrary)
                    .cloned(),
            },
        );
    }
    fn start_duplicate_preview(&mut self, index: usize) {
        let Some(report) = self.duplicate_report.as_ref() else {
            return;
        };
        let Some(group) = report.exact_groups.get(index) else {
            return;
        };
        // The person's own choice of copy to keep, when they made one.
        let group = self.duplicate_review.effective(group);
        let matched = report.matched.clone();
        if let Some(reason) = duplicates_page::library_refusal(&group, &self.library) {
            self.repair_result = Some(format!("Nothing was moved: {reason}."));
            return;
        }
        let id = self.activity.queue(
            "Preparing the duplicate quarantine preview",
            Route::Section(Section::Duplicates),
            false,
        );
        self.repair_preview = None;
        self.repair_result = None;
        self.send(
            id,
            Command::PrepareDuplicateRepair {
                group: Box::new(group),
                library: self.library.clone(),
                matched,
            },
        );
    }
    fn apply_duplicate_preview(&mut self) {
        if self.repair_job.is_some() {
            return;
        }
        if self.load_job.is_some() {
            self.repair_result =
                Some("Nothing was moved: your library is being read. Try again after.".into());
            return;
        }
        let Some(preview) = self.repair_preview.clone() else {
            return;
        };
        if let Some(reason) = duplicates_page::library_refusal(&preview.group, &self.library) {
            self.forget_duplicate_results();
            self.repair_result = Some(format!("Nothing was moved: {reason}."));
            return;
        }
        let id = self.activity.queue(
            "Applying the approved duplicate quarantine",
            Route::Section(Section::History),
            true,
        );
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
        self.repair_job = Some(id);
        self.repair_confirm = false;
        self.send(
            id,
            Command::ApplyDuplicateRepair {
                preview: Box::new(preview),
                library: self.library.clone(),
                cancel,
            },
        );
    }
    fn legacy(&mut self, section: Section) {
        let path = self
            .router
            .current
            .game()
            .and_then(|id| self.library.game(id))
            .map(|game| game.archive.absolute_path.clone());
        match legacy::open(section, path.as_deref()) {
            Ok(()) => {
                self.handoff_status = Some(
                    "Opened in a separate window. If you cannot see it, look behind this window; GUI v2 is still open."
                        .into(),
                );
            }
            Err(error) => {
                self.notice = Some(Notice {
                    message: "The existing workflow could not be opened.".into(),
                    done: false,
                    technical: error,
                });
            }
        }
    }

    fn start_canonical_organisation_job(&mut self, kind: CanonicalOrganisationJobKind) {
        if self.canonical_organisation_job.is_some() {
            return;
        }
        // Never beside the Organise Library page moving or undoing games: both
        // change the same files. Said on the page, not dropped quietly.
        if self.folder_check.organise.changing() {
            self.organisation.busy_notice = Some(rename_scope::ORGANISE_RUNNING_NOTICE.into());
            return;
        }
        self.organisation.busy_notice = None;
        self.canonical_organisation_generation =
            self.canonical_organisation_generation.wrapping_add(1);
        let generation = self.canonical_organisation_generation;
        let input_fingerprint = self.canonical_organisation.input_fingerprint();
        let id = self.activity.queue_with(
            match kind {
                CanonicalOrganisationJobKind::Preview => "Planning verified-game organisation",
                CanonicalOrganisationJobKind::Apply => "Organising verified games",
                CanonicalOrganisationJobKind::Rollback => "Undoing game organisation",
                CanonicalOrganisationJobKind::Rescan => "Finding your game files",
            },
            // A verified rename's job card reopens Rename Games.
            if self.canonical_organisation.uses_scope() {
                Route::RenameGames
            } else {
                Route::Section(Section::Build)
            },
            match kind {
                // A preview only reads files, so it can stop between files.
                CanonicalOrganisationJobKind::Preview => activity::CancelPolicy::SafeNow,
                // The journalled executor stops only at its own safe checkpoints.
                CanonicalOrganisationJobKind::Apply => activity::CancelPolicy::AfterCurrentStep,
                // Undo must run to the end so the library is left consistent.
                CanonicalOrganisationJobKind::Rollback => activity::CancelPolicy::NotCancellable,
                // A bounded read-only walk; it finishes on its own.
                CanonicalOrganisationJobKind::Rescan => activity::CancelPolicy::NotCancellable,
            },
        );
        let cancel = self.job_cancel_flag(id);
        self.canonical_organisation_job = Some(CanonicalOrganisationJob {
            id,
            kind,
            generation,
            input_fingerprint,
        });
        let command = Command::CanonicalOrganisation {
            state: Box::new(self.canonical_organisation.clone()),
            generation,
            kind,
            cancel,
        };
        if !self.send(id, command) {
            self.canonical_organisation_job = None;
        }
    }

    fn finish_canonical_organisation_job(
        &mut self,
        id: u64,
        kind: CanonicalOrganisationJobKind,
        state: Box<crate::rom_organisation_page::RomOrganisationPageState>,
        generation: u64,
    ) {
        let Some(job) = self.canonical_organisation_job.as_ref() else {
            self.activity.supersede(
                id,
                "The organisation result no longer has an active request.".into(),
            );
            return;
        };
        if job.id != id {
            self.activity.supersede(
                id,
                "A newer organisation request replaced this result.".into(),
            );
            return;
        }
        let job = self
            .canonical_organisation_job
            .take()
            .expect("matching current job checked above");
        if job.kind != kind || job.generation != generation {
            self.activity.supersede(
                job.id,
                "The organisation result did not match its request and was discarded.".into(),
            );
            return;
        }
        if kind == CanonicalOrganisationJobKind::Preview
            && (generation != self.canonical_organisation_generation
                || job.input_fingerprint != self.canonical_organisation.input_fingerprint())
        {
            self.activity.supersede(
                job.id,
                "The preview was discarded because the organisation settings changed. Preview again.".into(),
            );
            return;
        }
        if matches!(
            kind,
            CanonicalOrganisationJobKind::Apply | CanonicalOrganisationJobKind::Rollback
        ) {
            // Files may have moved, also when it stopped part way.
            self.forget_zip_loose_results();
        }
        if kind == CanonicalOrganisationJobKind::Rollback
            && state
                .applied()
                .or(state.last_rollback())
                .and_then(archivefs_core::dat::rom_organisation::game_rename::rename_group_of)
                .is_some()
        {
            // A bulk rename's Undo changes several journals, also when it
            // stops part way: read them all again.
            self.send(0, Command::LoadRepairHistory);
        }
        if matches!(
            kind,
            CanonicalOrganisationJobKind::Apply | CanonicalOrganisationJobKind::Rollback
        ) {
            // The library rows were re-pointed, also by an Apply or Undo that
            // stopped part way: read them again, so the Library and Game
            // Details show the names and paths on disk (not "file not found"
            // until a restart). A refused or empty run costs one harmless
            // re-read.
            self.game_rename.reload_pending = true;
        }
        let previous_transaction_id = self
            .canonical_organisation
            .applied()
            .map(|transaction| transaction.transaction_id.clone());
        let error = state.error().map(str::to_owned);
        let stopped = state.was_stopped();
        let complete = state.result_complete();
        let result_message = state.result_message().map(str::to_owned);
        let held = state.last_held().cloned();
        let transaction = state.applied().cloned();
        let rolled_back = state.last_rollback().cloned();
        self.canonical_organisation = *state;
        let new_transaction = transaction
            .as_ref()
            .filter(|t| previous_transaction_id.as_deref() != Some(t.transaction_id.as_str()));
        // Every journalled transaction belongs in History, whatever its outcome.
        if let Some(transaction) = new_transaction
            && !self
                .canonical_organisation_history
                .iter()
                .any(|item| item.transaction_id == transaction.transaction_id)
        {
            self.canonical_organisation_history
                .push(transaction.clone());
        }
        if kind == CanonicalOrganisationJobKind::Rollback
            && let Some(transaction_id) = previous_transaction_id.as_deref()
            && let Some(existing) = self
                .canonical_organisation_history
                .iter_mut()
                .find(|item| item.transaction_id == transaction_id)
        {
            match transaction
                .as_ref()
                .filter(|t| t.transaction_id == transaction_id)
            {
                // Undo kept its handle: show the journal's real state.
                Some(kept) => *existing = kept.clone(),
                // Rolled back only after the page proved a complete rollback;
                // record that journal receipt, not just its state.
                None if error.is_none() && complete => {
                    match rolled_back.filter(|receipt| receipt.transaction_id == transaction_id) {
                        Some(receipt) => *existing = receipt,
                        None => {
                            existing.state =
                            archivefs_core::dat::rename_apply::model::TransactionState::RolledBack;
                        }
                    }
                }
                None => {}
            }
        }
        // Games an Undo held back are listed on their History row, whichever
        // route the Undo took (one operation, or a bulk rename's steps).
        if kind == CanonicalOrganisationJobKind::Rollback
            && let Some((txn, back, total, games)) = held.clone()
        {
            self.history_view
                .held
                .insert(txn, history_view::HeldAfterUndo { back, total, games });
        }
        if error.is_some() && stopped {
            // The executor honoured Cancel at one of its own safe checkpoints.
            self.activity.settle(
                job.id,
                "Stopped at a safe point. Check History for anything already recorded; any Undo this page still holds stays available here.".into(),
                activity::Settled::Stopped,
            );
        } else if let Some(error) = error {
            self.activity.finish(
                job.id,
                match kind {
                    CanonicalOrganisationJobKind::Preview => {
                        "The organisation preview could not be completed. Nothing was changed."
                    }
                    CanonicalOrganisationJobKind::Rescan => {
                        "The source folders could not be re-scanned. Nothing was changed."
                    }
                    CanonicalOrganisationJobKind::Apply if new_transaction.is_some() => {
                        "The organisation stopped before finishing. Some changes may have been made; Undo is available on this page and History records it for review."
                    }
                    CanonicalOrganisationJobKind::Apply => {
                        "The organisation stopped safely. Review the details before trying again."
                    }
                    CanonicalOrganisationJobKind::Rollback if held.is_some() => {
                        "Undo put back what it could; the games it left as they are are listed in History with why."
                    }
                    CanonicalOrganisationJobKind::Rollback
                        if archivefs_core::dat::rename_apply::is_journal_integrity_loss(&error) =>
                    {
                        "Undo was refused: its journal changed outside this session. Nothing was moved or written. This Undo is set aside for this session; review its journal in History."
                    }
                    CanonicalOrganisationJobKind::Rollback if previous_transaction_id.is_none() => {
                        "There was nothing to undo. Nothing was changed."
                    }
                    CanonicalOrganisationJobKind::Rollback
                        if crate::library_busy::is_busy(&error) =>
                    {
                        "Undo paused because your library was busy loading and could not note every change yet. Your game files are safe and nothing is lost. Open History, choose Open Undo in Rename Games on this entry, then press Undo this rename to finish it."
                    }
                    CanonicalOrganisationJobKind::Rollback
                        if archivefs_core::dat::rom_organisation::game_rename::is_save_in_the_way(
                            &error,
                        ) =>
                    {
                        "Not undone yet: a save is in the way. History says which and what to do."
                    }
                    // In plain words already: how many, which, why, what now.
                    CanonicalOrganisationJobKind::Rollback
                        if error.starts_with("Partly undone: ") =>
                    {
                        error.split(" Technical details: ").next().unwrap_or(&error)
                    }
                    CanonicalOrganisationJobKind::Rollback => {
                        "Undo could not finish safely. The operation needs review."
                    }
                }
                .into(),
                Some(error),
            );
        } else if kind == CanonicalOrganisationJobKind::Preview {
            self.activity.finish(
                job.id,
                "Organisation preview ready. Review every move, rename, link and blocker before confirming.".into(),
                None,
            );
        } else if kind == CanonicalOrganisationJobKind::Rescan {
            let incomplete = self.canonical_organisation.source_scan_incomplete().len();
            if incomplete == 0 {
                self.activity.finish(
                    job.id,
                    "Source folders re-scanned. Nothing was changed.".into(),
                    None,
                );
            } else {
                self.activity.finish(
                    job.id,
                    format!("Source folders re-scanned, but the scan stopped early ({incomplete} reason(s)). Apply stays off until a complete scan. Nothing was changed."),
                    Some(self.canonical_organisation.source_scan_incomplete().join("; ")),
                );
            }
        } else if complete {
            if let Some(id) = previous_transaction_id.as_deref() {
                self.history_view.held.remove(id);
            }
            // Undoing one game's rename puts its old name back: its catalogue
            // result is tied to the name, so that game is checked again.
            if kind == CanonicalOrganisationJobKind::Rollback
                && let Some(undone) = previous_transaction_id.as_deref().and_then(|id| {
                    self.canonical_organisation_history
                        .iter()
                        .find(|item| item.transaction_id == id)
                })
                // A step of a bulk rename is not one game's rename, and where
                // games trade names its old name is only a parking place.
                && archivefs_core::dat::rom_organisation::game_rename::rename_group_of(undone)
                    .is_none_or(|group| group.games <= 1)
                // The one library game (saves renamed with it have no row).
                && let [entry] = undone
                    .entries
                    .iter()
                    .filter(|entry| entry.unknown.contains_key("organisation_catalogue_v1"))
                    .collect::<Vec<_>>()
                    .as_slice()
            {
                let restored = entry.source_path.clone();
                let transaction_id = undone.transaction_id.clone();
                self.start_rename_recheck(game_rename::RecheckTarget::Path(restored));
                // The RomM title, if EmuWiz changed it for this rename.
                self.start_romm_title(romm_title::RommTitleAction::AfterUndo { transaction_id });
            }
            self.activity.finish(
                job.id,
                match kind {
                    CanonicalOrganisationJobKind::Rollback => "Organisation was undone safely.",
                    _ => {
                        "Verified-game organisation completed. The durable journal records its undo state."
                    }
                }
                .into(),
                None,
            );
        } else if kind == CanonicalOrganisationJobKind::Rollback
            && let Some((_, back, total, games)) = held
        {
            // Games held back on purpose (a save in the way, RetroArch): a
            // calm result naming how many are back; History lists each.
            let summary = if back == 0 {
                if games.len() == 1 {
                    "Not undone yet: the game stays as it is. History says why.".to_string()
                } else {
                    format!(
                        "Not undone yet: {} games stay as they are. History says why.",
                        games.len()
                    )
                }
            } else {
                format!(
                    "Partly undone: {back} of {total} games {} back. History says why the rest stay.",
                    if back == 1 { "is" } else { "are" }
                )
            };
            self.activity.finish(job.id, summary, result_message);
        } else {
            self.activity.finish(
                job.id,
                match kind {
                    CanonicalOrganisationJobKind::Rollback => {
                        "Undo did not finish. Some files could not be put back yet; History shows which and why. Undo stays available and retries a file only after checking it is safe; the reviewed plan is kept."
                    }
                    _ => {
                        "Organisation did not complete. Some approved changes were not made; Undo and the reviewed plan are kept. Check History before trying again."
                    }
                }
                .into(),
                Some(result_message.unwrap_or_else(|| {
                    "The outcome could not be confirmed as complete.".into()
                })),
            );
        }
    }

    fn invalidate_changed_canonical_organisation_plan(&mut self) {
        let Some(job) = self.canonical_organisation_job.as_ref() else {
            return;
        };
        if job.kind == CanonicalOrganisationJobKind::Preview
            && job.generation == self.canonical_organisation_generation
            && job.input_fingerprint != self.canonical_organisation.input_fingerprint()
        {
            self.canonical_organisation_generation =
                self.canonical_organisation_generation.wrapping_add(1);
        }
    }

    fn start_playing_library_job(&mut self, kind: PlayingLibraryJobKind) {
        if self.playing_library_job.is_some() {
            return;
        }
        self.playing_library_generation = self.playing_library_generation.wrapping_add(1);
        let generation = self.playing_library_generation;
        let input_fingerprint = self.playing_library.input_fingerprint();
        let id = self.activity.queue_with(
            match kind {
                PlayingLibraryJobKind::Preview => "Planning your playing library",
                PlayingLibraryJobKind::Apply => "Building your playing library",
                PlayingLibraryJobKind::PreviewRomm => "Checking the RomM library layout",
                PlayingLibraryJobKind::ApplyRomm => "Creating the RomM library",
                PlayingLibraryJobKind::PreviewRetroDeck => "Checking the RetroDECK layout",
                PlayingLibraryJobKind::ApplyRetroDeck => "Creating the RetroDECK library",
                PlayingLibraryJobKind::PreviewEsde => "Checking ES-DE metadata",
                PlayingLibraryJobKind::PublishEsde => "Publishing ES-DE metadata",
                PlayingLibraryJobKind::RecoverEsde => "Restoring ES-DE metadata",
                PlayingLibraryJobKind::Rollback
                | PlayingLibraryJobKind::RollbackRomm
                | PlayingLibraryJobKind::RollbackRetroDeck => "Undoing linked-library changes",
                PlayingLibraryJobKind::PrepareUndoPreview => "Preparing the Undo preview",
            },
            Route::Section(Section::Build),
            // A preview only reads files, so it can stop between files; every
            // other kind writes or undoes and must run to its own safe end.
            if matches!(
                kind,
                PlayingLibraryJobKind::Preview | PlayingLibraryJobKind::PrepareUndoPreview
            ) {
                activity::CancelPolicy::SafeNow
            } else {
                activity::CancelPolicy::NotCancellable
            },
        );
        self.playing_library_job = Some(PlayingLibraryJob {
            id,
            kind,
            generation,
            input_fingerprint,
        });
        let state = Box::new(self.playing_library.clone());
        let command = match kind {
            PlayingLibraryJobKind::Preview => Command::PlayingLibraryPreview {
                state,
                generation,
                cancel: self.job_cancel_flag(id),
            },
            PlayingLibraryJobKind::Apply => Command::PlayingLibraryApply { state, generation },
            _ => Command::PlayingLibrarySpecial {
                state,
                generation,
                kind,
                cancel: self.job_cancel_flag(id),
            },
        };
        if !self.send(id, command) {
            self.playing_library_job = None;
        }
    }

    /// Asks for an Undo preview and prepares it in the background. One
    /// library job runs at a time, so repeated previews or Rechecks never
    /// pile up: while one is still running, the request is refused.
    fn request_undo_preview(
        &mut self,
        target: crate::playing_library_page::UndoTarget,
        transaction: Option<archivefs_core::dat::rename_apply::RenameTransaction>,
    ) {
        if let Some(job) = &self.playing_library_job {
            if job.kind == PlayingLibraryJobKind::PrepareUndoPreview
                && self
                    .playing_library
                    .undo_preview_preparing_for(target, transaction.as_ref())
            {
                // Already being prepared: a second request starts no second
                // reader; the running one answers both.
                return;
            }
            self.playing_library.undo_preview_refused(
                target,
                transaction,
                crate::playing_library_page::UNDO_PREVIEW_BUSY,
            );
            return;
        }
        self.playing_library.request_undo_for(target, transaction);
        self.start_playing_library_job(PlayingLibraryJobKind::PrepareUndoPreview);
        if self.playing_library_job.is_none() {
            self.playing_library.cancel_undo();
        }
    }

    /// Closes the Undo preview, stopping its preparation if it is running.
    fn cancel_undo_preview(&mut self) {
        if let Some(job) = &self.playing_library_job
            && job.kind == PlayingLibraryJobKind::PrepareUndoPreview
        {
            self.job_cancel_flag(job.id)
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.playing_library.cancel_undo();
    }

    fn handle_playing_library_action(&mut self, action: PlayingLibraryPageAction) {
        use PlayingLibraryPageAction::*;
        match action {
            Preview => {
                self.start_playing_library_job(PlayingLibraryJobKind::Preview);
            }
            SelectFamily(name) => self.playing_library.select_family(name),
            OverrideCandidate { family, source } => {
                self.playing_library.set_candidate_override(family, source);
                self.start_playing_library_job(PlayingLibraryJobKind::Preview);
            }
            ClearOverrides => {
                self.playing_library.clear_candidate_overrides();
                self.start_playing_library_job(PlayingLibraryJobKind::Preview);
            }
            RequestApply => match self.playing_library.destination {
                crate::playing_library_page::PlayingLibraryDestination::Romm => {
                    self.playing_library.request_romm_apply()
                }
                crate::playing_library_page::PlayingLibraryDestination::RetroDeck => {
                    self.playing_library.request_retrodeck_apply()
                }
                crate::playing_library_page::PlayingLibraryDestination::Generic
                | crate::playing_library_page::PlayingLibraryDestination::EsDe => {
                    self.playing_library.request_apply()
                }
            },
            CancelApply => match self.playing_library.destination {
                crate::playing_library_page::PlayingLibraryDestination::Romm => {
                    self.playing_library.cancel_romm_apply()
                }
                crate::playing_library_page::PlayingLibraryDestination::RetroDeck => {
                    self.playing_library.cancel_retrodeck_apply()
                }
                crate::playing_library_page::PlayingLibraryDestination::Generic
                | crate::playing_library_page::PlayingLibraryDestination::EsDe => {
                    self.playing_library.cancel_apply()
                }
            },
            ConfirmApply => {
                let kind = match self.playing_library.destination {
                    crate::playing_library_page::PlayingLibraryDestination::Romm => {
                        PlayingLibraryJobKind::ApplyRomm
                    }
                    crate::playing_library_page::PlayingLibraryDestination::RetroDeck => {
                        PlayingLibraryJobKind::ApplyRetroDeck
                    }
                    crate::playing_library_page::PlayingLibraryDestination::Generic
                    | crate::playing_library_page::PlayingLibraryDestination::EsDe => {
                        PlayingLibraryJobKind::Apply
                    }
                };
                self.start_playing_library_job(kind);
            }
            RequestUndo(target) => self.request_undo_preview(target, None),
            CancelUndo => self.cancel_undo_preview(),
            RollbackLast => {
                self.start_playing_library_job(PlayingLibraryJobKind::Rollback);
            }
            SelectEsdePlatform(platform) => {
                self.playing_library.select_esde_platform(Some(platform))
            }
            PreviewEsde => self.start_playing_library_job(PlayingLibraryJobKind::PreviewEsde),
            RequestEsdePublish => self.playing_library.request_esde_publish(),
            CancelEsdePublish => self.playing_library.cancel_esde_publish(),
            ConfirmEsdePublish => {
                self.start_playing_library_job(PlayingLibraryJobKind::PublishEsde)
            }
            RequestEsdeRecovery => self.playing_library.request_esde_recovery(),
            CancelEsdeRecovery => self.playing_library.cancel_esde_recovery(),
            ConfirmEsdeRecovery => {
                self.start_playing_library_job(PlayingLibraryJobKind::RecoverEsde)
            }
            PreviewRomm => self.start_playing_library_job(PlayingLibraryJobKind::PreviewRomm),
            RollbackRomm => self.start_playing_library_job(PlayingLibraryJobKind::RollbackRomm),
            PreviewRetroDeck => {
                self.start_playing_library_job(PlayingLibraryJobKind::PreviewRetroDeck)
            }
            RollbackRetroDeck => {
                self.start_playing_library_job(PlayingLibraryJobKind::RollbackRetroDeck)
            }
        }
    }

    fn finish_playing_library_job(
        &mut self,
        id: u64,
        kind: PlayingLibraryJobKind,
        state: Box<PlayingLibraryPageState>,
        generation: u64,
    ) {
        let Some(job) = self.playing_library_job.as_ref() else {
            self.activity.supersede(
                id,
                "The library result no longer has an active request.".into(),
            );
            return;
        };
        if job.id != id {
            self.activity
                .supersede(id, "A newer library request replaced this result.".into());
            return;
        }
        let job = self
            .playing_library_job
            .take()
            .expect("matching current job checked above");
        if job.kind != kind || job.generation != generation {
            self.activity.supersede(
                job.id,
                "The library result did not match its request and was discarded.".into(),
            );
            return;
        }
        match kind {
            PlayingLibraryJobKind::PrepareUndoPreview => {
                // Only the preview is taken: the page may have moved on
                // while it was prepared, and nothing else changed.
                self.playing_library.accept_undo_preview(&state);
                if self.playing_library.undo_preview_preparing() {
                    // Stopped before it finished (Cancel on its activity).
                    self.playing_library.cancel_undo();
                    self.activity.finish(
                        job.id,
                        "The Undo preview was stopped. Nothing was changed.".into(),
                        None,
                    );
                } else {
                    self.activity.finish(
                        job.id,
                        "Undo preview ready. Nothing has been changed.".into(),
                        None,
                    );
                }
            }
            PlayingLibraryJobKind::Preview => {
                if generation != self.playing_library_generation
                    || job.input_fingerprint != self.playing_library.input_fingerprint()
                {
                    self.activity.supersede(
                        job.id,
                        "The preview was discarded because the library settings changed. Plan again to review the new settings.".into(),
                    );
                    return;
                }
                self.playing_library = *state;
                if let Some(error) = self.playing_library.error().map(str::to_owned) {
                    self.activity.finish(
                        job.id,
                        "The preview could not be completed. Nothing was changed.".into(),
                        Some(error.clone()),
                    );
                    self.notice = Some(Notice {
                        message: "The playing-library preview needs attention.".into(),
                        done: false,
                        technical: error,
                    });
                } else {
                    self.activity.finish(
                        job.id,
                        "Preview ready. Review the selected games before creating links.".into(),
                        None,
                    );
                }
            }
            PlayingLibraryJobKind::Apply => {
                let transaction = state.applied().cloned();
                let error = state.apply_error().map(str::to_owned);
                self.playing_library.merge_async_apply_result(*state);
                if let Some(transaction) = &transaction
                    && !self
                        .playing_library_history
                        .iter()
                        .any(|item| item.transaction_id == transaction.transaction_id)
                {
                    self.playing_library_history.push(transaction.clone());
                }
                if let Some(error) = error {
                    self.activity.finish(
                        job.id,
                        format!("The playing library was not completed. {} link(s) are recorded in the receipt; review and Undo them if needed. Your original collection remains unchanged.", transaction.as_ref().map_or(0, |tx| tx.applied_count())),
                        Some(error),
                    );
                } else if let Some(transaction) = transaction {
                    let complete = transaction.state
                        == archivefs_core::dat::rename_apply::model::TransactionState::Applied;
                    self.activity.finish(job.id,
                        if complete {
                            format!("Playing library created: {} links. Your original collection was not changed.", transaction.applied_count())
                        } else {
                            format!("Playing library stopped after {} links. Review the receipt and use Undo for recorded links.", transaction.applied_count())
                        },
                        if complete { None } else { Some("Some links were not created; the journal records the partial result.".into()) });
                } else {
                    self.activity.finish(
                        job.id,
                        "No playing-library changes were made.".into(),
                        None,
                    );
                }
            }
            PlayingLibraryJobKind::PreviewRomm
            | PlayingLibraryJobKind::PreviewRetroDeck
            | PlayingLibraryJobKind::PreviewEsde
            | PlayingLibraryJobKind::ApplyRomm
            | PlayingLibraryJobKind::ApplyRetroDeck
            | PlayingLibraryJobKind::PublishEsde
            | PlayingLibraryJobKind::RecoverEsde
            | PlayingLibraryJobKind::Rollback
            | PlayingLibraryJobKind::RollbackRomm
            | PlayingLibraryJobKind::RollbackRetroDeck => {
                let planning = matches!(
                    kind,
                    PlayingLibraryJobKind::PreviewRomm
                        | PlayingLibraryJobKind::PreviewRetroDeck
                        | PlayingLibraryJobKind::PreviewEsde
                );
                if planning
                    && (generation != self.playing_library_generation
                        || job.input_fingerprint != self.playing_library.input_fingerprint())
                {
                    self.activity.supersede(
                        job.id,
                        "The result was discarded because the source, destination or preferences changed. Preview again.".into(),
                    );
                    return;
                }
                let error = if matches!(
                    kind,
                    PlayingLibraryJobKind::PreviewEsde
                        | PlayingLibraryJobKind::PublishEsde
                        | PlayingLibraryJobKind::RecoverEsde
                ) {
                    state.esde_operation_error().map(str::to_owned)
                } else {
                    state.destination_error().map(str::to_owned)
                };
                let transaction = state.destination_transaction().cloned();
                let undo_summary = state.esde_undo_summary().map(str::to_owned);
                self.playing_library = *state;
                if let Some(transaction) = transaction {
                    if let Some(existing) = self
                        .playing_library_history
                        .iter_mut()
                        .find(|item| item.transaction_id == transaction.transaction_id)
                    {
                        *existing = transaction;
                    } else {
                        self.playing_library_history.push(transaction);
                    }
                }
                if let Some(error) = error {
                    self.activity.finish(
                        job.id,
                        "The organisation operation stopped safely. Review the explanation before retrying.".into(),
                        Some(error),
                    );
                } else {
                    let summary = match kind {
                        PlayingLibraryJobKind::PreviewRomm => {
                            "RomM layout preview ready. Source files remain untouched."
                        }
                        PlayingLibraryJobKind::PreviewRetroDeck => {
                            "RetroDECK layout preview ready, including sandbox visibility."
                        }
                        PlayingLibraryJobKind::PreviewEsde => {
                            "ES-DE metadata preview ready. Existing entries will be preserved."
                        }
                        PlayingLibraryJobKind::ApplyRomm => {
                            "RomM linked library created. No RomM server data was edited."
                        }
                        PlayingLibraryJobKind::ApplyRetroDeck => {
                            "RetroDECK linked library created. Metadata publication remains a separate step."
                        }
                        PlayingLibraryJobKind::PublishEsde => "ES-DE metadata published safely.",
                        PlayingLibraryJobKind::RecoverEsde => {
                            "ES-DE's previous metadata was restored safely."
                        }
                        PlayingLibraryJobKind::Rollback
                        | PlayingLibraryJobKind::RollbackRomm
                        | PlayingLibraryJobKind::RollbackRetroDeck => {
                            "Linked-library changes were undone safely."
                        }
                        PlayingLibraryJobKind::Preview
                        | PlayingLibraryJobKind::Apply
                        | PlayingLibraryJobKind::PrepareUndoPreview => {
                            unreachable!()
                        }
                    };
                    let summary = match (&undo_summary, kind) {
                        // Say what the Undo kept, not just that it ran.
                        // It leads with what happened (complete, partly
                        // undone, or nothing removed yet), so no opening
                        // "undone safely" that could contradict it.
                        (
                            Some(game_lists),
                            PlayingLibraryJobKind::Rollback | PlayingLibraryJobKind::RollbackRomm,
                        ) => game_lists.clone(),
                        (Some(game_lists), PlayingLibraryJobKind::RollbackRetroDeck) => {
                            format!("RetroDECK Undo finished. {game_lists}")
                        }
                        _ => summary.to_string(),
                    };
                    self.activity.finish(job.id, summary, None);
                }
            }
        }
    }

    fn invalidate_changed_playing_library_plan(&mut self) {
        let Some(job) = self.playing_library_job.as_ref() else {
            return;
        };
        if matches!(
            job.kind,
            PlayingLibraryJobKind::Preview
                | PlayingLibraryJobKind::PreviewRomm
                | PlayingLibraryJobKind::PreviewRetroDeck
                | PlayingLibraryJobKind::PreviewEsde
        ) && job.generation == self.playing_library_generation
            && job.input_fingerprint != self.playing_library.input_fingerprint()
        {
            // The worker owns a snapshot. Once the user edits any planning
            // input, its eventual result must not be accepted—even if the
            // user changes the value back before the worker replies.
            self.playing_library_generation = self.playing_library_generation.wrapping_add(1);
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        // History's Undo checks, sent off the window thread as soon as asked.
        self.start_undo_checks();
        kept_copies::poll(self);
        launch_readiness_summary::text_damage::poll(self, context);
        self.installed_twins_poll(context);
        self.reload_after_disc_order_change(context);
        snes9x_settings_notices(
            &mut self.activity,
            archivefs_core::launch::snes9x_saves::take_settings_notices(),
        );
        snes9x_retention_notices(
            &mut self.activity,
            archivefs_core::launch::snes9x_saves::take_retention_notices(),
        );
        self.pbp_export.poll();
        // A retry of the installed-games refresh (the library database was
        // busy) ended: show what it added, or say once that it could not.
        if let Some(end) = installed_retry::RETRIER.take_end() {
            self.installed_games_retry_ended(end);
        }
        if self.pbp_export.take_history_refresh() {
            self.send(0, Command::LoadRepairHistory);
        }
        // Recovery review settled an interrupted journal after History read
        // it (EmuWiz ended mid-run): read History again, or its Undo would be
        // refused as "no longer matches" until EmuWiz was started twice.
        if history_reload_due(
            &mut self.history_settled_seen,
            archivefs_core::dat::rename_apply::settled_anywhere(),
            || {
                archivefs_core::dat::rename_apply::default_rename_transaction_dir()
                    .map_or(0, |dir| {
                        archivefs_core::dat::rename_apply::settled_generation(&dir)
                    })
            },
        ) {
            self.send(0, Command::LoadRepairHistory);
        }
        if self.discovery_import_history.poll_background() {
            self.load(false);
            if let Some(native) = &mut self.native_workflows {
                native.refresh_after_discovery_undo(context.clone());
            }
        }
        self.organisation.frontend_export.poll(context);
        self.artwork.begin_frame(context);
        self.imagery.begin_frame(context);
        let library = self.library.clone();
        // While a scan of this EmuWiz runs, a save the library refuses says so.
        self.collections.scanning = self.scan_job.map(|_| self.scan_pause.files_looked_at());
        self.collections.poll(&library);
        self.one_per_game.poll(&library);
        for taken in 1..=EVENTS_A_FRAME {
            let Ok(event) = self.backend.rx.try_recv() else {
                break;
            };
            if taken == EVENTS_A_FRAME {
                // More may be waiting; the next look must not be a slow one.
                context.request_repaint();
            }
            match event {
                Event::Started(id) => self.activity.start(id),
                Event::Progress { id, progress } => {
                    if self.scan_job == Some(id) {
                        self.scan_pause.scan_said(&progress);
                    }
                    self.activity.update_progress(id, progress)
                }
                // Only for the load still wanted (an older load's part is
                // dropped), and only while no library is shown: a reload keeps
                // the rows and verdicts on screen until the whole one is read,
                // never turning verified games back into "Checking…".
                Event::StartPage { id, page } => {
                    // Only for the start the window waits for, and only if
                    // the shelf opens with the view the cards were for.
                    let view = start_page::view_of(
                        &self.filter,
                        self.one_per_game.view.enabled,
                        self.collections.scoped().is_some(),
                    );
                    if self.load_job == Some(id)
                        && !self.loaded
                        && self.first_rows_of.is_none()
                        && view.as_ref() == Some(&page.view)
                    {
                        self.browse_play.start_page = Some(Arc::from(page));
                    }
                }
                Event::FirstRows { id, library } => {
                    if self.load_job == Some(id) && !self.loaded {
                        self.first_rows_arrived(id, library);
                    }
                }
                Event::RestFailed { id, library } => {
                    if self.load_job == Some(id) && self.first_rows_of == Some(id) {
                        self.first_rows_failed(library);
                    }
                }
                Event::Finished { id, outcome } => {
                    self.saves_states.change_finished(id);
                    let was_load_job = self.load_job == Some(id);
                    if was_load_job {
                        // Remembered cards never outlive their start.
                        self.browse_play.start_page = None;
                        self.load_job = None;
                        self.scan_job = None;
                    }
                    let wanted_summary = self.problem_summary_job == Some(id);
                    if wanted_summary {
                        self.problem_summary_job = None;
                    }
                    match outcome {
                        Ok(payload) => {
                            match payload {
                                Payload::SetupCreated(message) => {
                                    self.setup_actions.job = None;
                                    self.setup_actions.feedback = Some((true, message));
                                    // Show the new state straight away.
                                    self.environment_job = None;
                                    let refresh = self.activity.queue(
                                        "Checking EmuWiz setup",
                                        Route::Section(Section::Setup),
                                        false,
                                    );
                                    self.activity.not_library_work(refresh);
                                    self.environment_job = Some(refresh);
                                    self.send(refresh, Command::EnvironmentCheck);
                                }
                                Payload::DoctorSummary(text) => {
                                    self.setup_actions.summary_job = None;
                                    self.setup_actions.summary = Some(text);
                                }
                                Payload::DatabaseFacts(facts) => {
                                    if let Some(environment) = &mut self.environment {
                                        environment.set_database(facts);
                                    }
                                }
                                Payload::Environment(_)
                                    if id < self.environment_shown
                                        || self.environment_job.is_some_and(|job| job != id) =>
                                {
                                    // An older check finishing after a newer one
                                    // started (it runs beside the queue now): its
                                    // picture is out of date.
                                }
                                Payload::Environment(mut snapshot) => {
                                    self.environment_job = None;
                                    self.environment_shown = id;
                                    // What is known about the database stays
                                    // shown until DatabaseFacts answers again.
                                    if let Some(shown) = &self.environment {
                                        snapshot.database_schema = shown.database_schema;
                                        snapshot.database_error = shown.database_error.clone();
                                        snapshot.database_upgrade_required =
                                            shown.database_upgrade_required;
                                    }
                                    let fresh = snapshot.is_fresh();
                                    self.environment = Some(snapshot);
                                    // The database part follows on the queue,
                                    // after anything already using the file.
                                    self.send(0, Command::DatabaseFacts);
                                    if fresh && !self.welcome_dismissed && !self.interacted {
                                        self.router.current = Route::Section(Section::Setup);
                                    }
                                }
                                Payload::RommLibrary(snapshot) => {
                                    self.settle_romm_library_load(id, Ok(snapshot));
                                }
                                Payload::RommOperation {
                                    operation,
                                    outcome,
                                    snapshot,
                                } => {
                                    self.handle_romm_library_operation(
                                        operation, *outcome, snapshot,
                                    );
                                }
                                Payload::PersistentStateInventory {
                                    mut inventory,
                                    silent,
                                    silent_emulators,
                                    disconnected,
                                    cheat_failures,
                                    adoption_offers,
                                    adopted,
                                    state_names,
                                    mut name_matches,
                                    suggestions,
                                    content_hints,
                                    mut modified,
                                    mut card_looks,
                                    change_epoch,
                                    generation,
                                } => {
                                    if self.saves_states.job == Some(id) {
                                        self.saves_states.job = None;
                                        self.saves_states.loading = false;
                                        self.saves_states.cancel = None;
                                    }
                                    if self.saves_states.accepts_check(generation, change_epoch) {
                                        // Folders that did not answer keep the
                                        // saves the list had there (marked).
                                        saves_states::keep_unanswered_saves(
                                            &mut inventory,
                                            &mut modified,
                                            &mut name_matches,
                                            self.saves_states.inventory.as_ref().map(|before| {
                                                (
                                                    before,
                                                    &self.saves_states.modified,
                                                    &self.saves_states.name_matches,
                                                )
                                            }),
                                            &silent,
                                            &silent_emulators,
                                        );
                                        // Their cards keep the picture they had: the
                                        // worker never opened a card on a drive that
                                        // did not answer.
                                        for record in &inventory.records {
                                            if saves_states::not_checked_now(record)
                                                && let Some(look) =
                                                    self.saves_states.card_looks.get(&record.path)
                                            {
                                                card_looks.insert(record.path.clone(), *look);
                                            }
                                        }
                                        // Its disconnected drives may be forgotten.
                                        self.saves_states.forget.disconnected = disconnected;
                                        // A fresh check replaces the kept one whole.
                                        self.saves_states.fresh_list_shown();
                                        // Kept for the next opening: only a check
                                        // that was shown, written off this thread.
                                        #[cfg(not(test))]
                                        save_centre_kept::keep_in_background(
                                            inventory.clone(),
                                            modified.clone(),
                                            name_matches.clone(),
                                        );
                                        self.saves_states.inventory = Some(inventory);
                                        self.saves_states.state_names = state_names;
                                        self.saves_states.name_matches = name_matches;
                                        self.saves_states.suggestions = suggestions;
                                        self.saves_states.content_hints = content_hints;
                                        self.saves_states.modified = modified;
                                        self.saves_states.card_looks = card_looks;
                                        self.saves_states.row_games = self
                                            .saves_states
                                            .inventory
                                            .as_ref()
                                            .map(|inventory| {
                                                save_centre_rows::confirmed_games(
                                                    &inventory.records,
                                                    &self.library.games,
                                                )
                                            })
                                            .unwrap_or_default();
                                        self.saves_states.cheat_failures = cheat_failures;
                                        self.saves_states.tracking.offers = adoption_offers;
                                        self.saves_states.tracking.adopted = adopted;
                                        self.activity.finish(
                                            id,
                                            "Save locations checked. No files were changed.".into(),
                                            None,
                                        );
                                    } else {
                                        self.activity.finish(id, "An older save inventory was discarded; refresh to check the current locations.".into(), None);
                                    }
                                }
                                Payload::SaveCheckSuperseded => {
                                    if self.saves_states.job == Some(id) {
                                        self.saves_states.job = None;
                                        self.saves_states.loading = false;
                                        self.saves_states.cancel = None;
                                    }
                                    self.activity.finish(
                                        id,
                                        "An older save check stopped; a newer one replaces it. No files were changed.".into(),
                                        None,
                                    );
                                }
                                Payload::SaveSnapshotHistory { report, generation } => {
                                    save_snapshots::history_received(
                                        self,
                                        id,
                                        Ok((report, generation)),
                                    );
                                    self.activity.finish(
                                        id,
                                        "Save snapshots checked. No files were changed.".into(),
                                        None,
                                    );
                                }
                                Payload::XboxSaves(outcome) => {
                                    let (message, ok) = xbox_saves::receive(self, id, *outcome);
                                    self.settle_save_step(id, message, ok);
                                }
                                Payload::SingleFileRestore(outcome) => {
                                    let (message, ok) =
                                        single_file_restore::receive(self, id, *outcome);
                                    self.settle_save_step(id, message, ok);
                                }
                                Payload::UndoCheck {
                                    id: txn,
                                    number,
                                    preview,
                                    outlook,
                                } => {
                                    self.undo_checks.remove(&id);
                                    self.history_view
                                        .check_received(txn, number, *preview, outlook);
                                    self.activity.finish(id, "Checked".into(), None);
                                }
                                Payload::UntiedSaveCheck { checked, key } => {
                                    save_snapshots::untied_received(self, id, key, checked);
                                    self.activity.finish(id, "Checked".into(), None);
                                }
                                Payload::SaveLocalCopy { original, result } => {
                                    let (message, ok) = save_snapshots::local_copy_received(
                                        self, id, original, result,
                                    );
                                    self.settle_save_step(id, message, ok);
                                }
                                Payload::SaveTracking(result) => {
                                    let tracking = &mut self.saves_states.tracking;
                                    if tracking.job == Some(id) {
                                        tracking.job = None;
                                    }
                                    tracking.message = Some(result.clone());
                                    let ok = result.is_ok();
                                    let message = result.unwrap_or_else(|why| why);
                                    self.settle_save_step(id, message, ok);
                                }
                                Payload::CardRestore(outcome) => {
                                    let (message, ok) = card_restore::receive(self, id, *outcome);
                                    self.settle_save_step(id, message, ok);
                                }
                                Payload::SaveSnapshotCreated { result } => {
                                    let panel = &mut self.saves_states.snapshots;
                                    if panel.create_job == Some(id) {
                                        panel.create_job = None;
                                    }
                                    // Re-read history so the new snapshot and
                                    // fresh closure evidence are shown.
                                    panel.loaded_for = None;
                                    let message = match &result {
                                        Ok(snapshot) => format!(
                                            "Snapshot {snapshot} created and verified. Your save was only read."
                                        ),
                                        Err(error) => error.clone(),
                                    };
                                    panel.feedback = Some((result.is_ok(), message.clone()));
                                    self.settle_save_step(id, message, result.is_ok());
                                }
                                Payload::Library(library) => {
                                    self.library_loaded(id, library);
                                    LIBRARY_SHOWN.store(true, std::sync::atomic::Ordering::Release);
                                    // The library changed (a scan, a confirmation,
                                    // an Undo): the folder preview and any error
                                    // it showed are read again, ticks kept.
                                    self.folder_systems.loaded = false;
                                    // A read that is running now started before
                                    // this change: it is read again when it ends.
                                    self.folder_systems.library_changed_during_read =
                                        self.folder_systems.job.is_some();
                                    // The same for the list of game folders.
                                    self.library_folders.loaded = false;
                                    self.library_folders.library_changed_during_read =
                                        self.library_folders.job.is_some();
                                }
                                Payload::Filter {
                                    indices,
                                    generation,
                                } => {
                                    self.filter_inflight = false;
                                    if let Some(sent) = self.filter_sent.take() {
                                        log::debug!(
                                            "Game list: filter answered after {} ms ({} games)",
                                            sent.elapsed().as_millis(),
                                            indices.len()
                                        );
                                    }
                                    if generation == self.filter_generation {
                                        self.indices = indices;
                                        self.drop_selection_the_list_no_longer_has();
                                    }
                                }
                                Payload::Detail { detail, generation } => {
                                    let read = self.detail_job.filter(|(job, _)| *job == id);
                                    if read.is_some() {
                                        self.detail_job = None;
                                        self.detail_pending = None;
                                    }
                                    if generation == self.detail_generation
                                        && read.is_some_and(|(_, number)| {
                                            number == self.library_number
                                        })
                                    {
                                        self.detail = Some(detail);
                                    }
                                }
                                Payload::Verification(result) => {
                                    // A late answer for a platform the person has
                                    // since left is evidence about that platform
                                    // only; it never becomes the current check.
                                    let current = self.verification_job == Some(id);
                                    if current {
                                        self.verification_job = None;
                                    }
                                    if current
                                        && self.check_platform.as_deref()
                                            == Some(result.platform.as_str())
                                    {
                                        self.verification = Some(result);
                                        self.show_check_results();
                                    }
                                }
                                // Another check was asked for since: this one is not shown.
                                Payload::Duplicates(report)
                                    if self.duplicate_job.is_some_and(|current| current != id) =>
                                {
                                    self.activity.settle(
                                        id,
                                        "Replaced by a newer check".into(),
                                        activity::Settled::Stopped,
                                    );
                                    free_later::free(report);
                                }
                                Payload::Duplicates(report) => {
                                    self.duplicate_job = None;
                                    self.activity.settle(
                                        id,
                                        format!(
                                            "{} files checked · {} duplicate group{} found",
                                            job_card::count(report.files_examined as u64),
                                            job_card::count(report.exact_groups.len() as u64),
                                            if report.exact_groups.len() == 1 {
                                                ""
                                            } else {
                                                "s"
                                            },
                                        ),
                                        activity::Settled::Done,
                                    );
                                    // A fresh check changes no file, so the ZIP
                                    // results beside it still stand.
                                    let zips = std::mem::take(&mut self.equiv.zips);
                                    self.forget_duplicate_results();
                                    self.equiv.zips = zips;
                                    self.duplicate_report = Some(report);
                                }
                                Payload::GamesRenewed(library) => self.games_renewed(library),
                                Payload::ProblemSummary(summary) => {
                                    // One built from results dropped since is not shown.
                                    let unused = if wanted_summary {
                                        self.problem_summary.replace(summary)
                                    } else {
                                        Some(summary)
                                    };
                                    if let Some(unused) = unused {
                                        free_later::free_shared(unused);
                                    }
                                }
                                Payload::DuplicatesCompared(report) => {
                                    self.ticked_duplicates_compared(id, report);
                                }
                                Payload::DuplicatePreview(preview) => {
                                    self.repair_preview = Some(*preview);
                                    self.repair_result = None;
                                }
                                Payload::DuplicateApplied(record) => {
                                    self.duplicate_applied(id, *record);
                                }
                                Payload::DuplicateGroupsApplied(outcome) => {
                                    self.duplicate_groups_applied(id, *outcome);
                                }
                                Payload::QuarantinedRemoved(result) => {
                                    self.quarantined_removed(id, *result);
                                    continue;
                                }
                                Payload::EarlierQuarantined(found) => {
                                    self.earlier_quarantined_read(id, found);
                                    continue;
                                }
                                Payload::QuarantinedPassedOn(done) => {
                                    let (work, done) = *done;
                                    self.quarantined_passed_on(id, &work, done, context);
                                    continue;
                                }
                                Payload::DuplicateUndone(result) => {
                                    self.duplicate_undo_done(id, *result);
                                    self.put_back_next();
                                    continue;
                                }
                                Payload::RepairHistoryFailed(error) => {
                                    self.history_asked_again = false;
                                    self.repair_history_failed = Some(error);
                                }
                                Payload::RepairHistory {
                                    duplicates,
                                    playing_libraries,
                                    organisations,
                                    mame_reconstructions,
                                    evidence,
                                    interrupted_renames,
                                    cut_off,
                                } => {
                                    if let Some(message) = cut_off {
                                        self.repair_result = Some(message.clone());
                                        self.notice = Some(Notice {
                                            message,
                                            done: true,
                                            technical: String::new(),
                                        });
                                    }
                                    self.interrupted_renames_read(interrupted_renames);
                                    self.history_view.built_for = None;
                                    self.repair_history_read = true;
                                    self.history_asked_again = false;
                                    self.repair_history_failed = None;
                                    self.journal_evidence = evidence.into();
                                    self.repair_history = duplicates.into();
                                    self.playing_library_history = playing_libraries.into();
                                    self.canonical_organisation_history = organisations.into();
                                    self.organisation.mame_reconstruction.history =
                                        mame_reconstructions;
                                }
                                Payload::LooseChecksums(report) => {
                                    self.loose_checksums_done(id, report)
                                }
                                Payload::ZipLooseScan(report) => {
                                    self.zip_loose_scan_done(id, *report)
                                }
                                Payload::EquivalentScan(scan) => self.equivalent_scan_done(*scan),
                                Payload::EquivalentApplied(record) => {
                                    self.equivalent_applied(*record)
                                }
                                Payload::MediaSetReview(review) => self.media_sets_done(*review),
                                Payload::DiscOrderChanged(message) => {
                                    self.disc_order_changed(id, message, context)
                                }
                                Payload::DiscLookup(found) => {
                                    if let Some(found) = found {
                                        self.game_detail_facts.finish(*found);
                                    }
                                }
                                Payload::StorageReview(review) => self.storage_review_done(*review),
                                Payload::Recompressed(done) => self.recompress_done(*done),
                                Payload::RecompressUndone(message) => {
                                    self.recompress_undone(message)
                                }
                                Payload::Reconciliation(view) => self.reconcile_done(view),
                                Payload::ReconciliationHashes(run) => self.reconcile_hash_done(run),
                                Payload::ReconciliationSupportCheck(run) => {
                                    self.reconcile_support_check_done(id, *run)
                                }
                                Payload::MissingPreview(plan) => {
                                    self.missing.job = None;
                                    self.missing.plan = Some(plan);
                                }
                                Payload::MissingApplied(result) => self.missing_apply_done(*result),
                                Payload::MissingUndone(restored) => {
                                    self.missing_undo_done(restored)
                                }
                                Payload::MissingReceipts(receipts) => {
                                    self.missing_receipts_loaded(receipts)
                                }
                                Payload::Preferences(preferences) => {
                                    self.restore_preferences(preferences)
                                }
                                Payload::PlayingLibraryPreview { state, generation } => {
                                    self.finish_playing_library_job(
                                        id,
                                        PlayingLibraryJobKind::Preview,
                                        state,
                                        generation,
                                    );
                                }
                                Payload::PlayingLibraryApply { state, generation } => {
                                    self.finish_playing_library_job(
                                        id,
                                        PlayingLibraryJobKind::Apply,
                                        state,
                                        generation,
                                    );
                                }
                                Payload::PlayingLibrarySpecial {
                                    state,
                                    generation,
                                    kind,
                                } => {
                                    self.finish_playing_library_job(id, kind, state, generation);
                                }
                                Payload::CanonicalOrganisation {
                                    state,
                                    generation,
                                    kind,
                                } => {
                                    self.finish_canonical_organisation_job(
                                        id, kind, state, generation,
                                    );
                                }
                                Payload::IdentityKnowledge {
                                    archive_id,
                                    knowledge,
                                } => {
                                    // One begun before a change is read again.
                                    if self.review.knowledge_job == Some(id) {
                                        self.review.knowledge_job = None;
                                        self.review.knowledge = knowledge;
                                        self.review.knowledge_for = Some(archive_id);
                                        self.review.knowledge_failed = None;
                                    }
                                    self.activity.settle(
                                        id,
                                        "Read what EmuWiz has recorded. Nothing was changed."
                                            .into(),
                                        activity::Settled::Done,
                                    );
                                }
                                Payload::SystemCleared { archive_id } => {
                                    self.activity.settle(
                                        id,
                                        "Your system choice was removed. Your game file was not changed."
                                            .into(),
                                        activity::Settled::Done,
                                    );
                                    self.finish_system_assignment(archive_id);
                                }
                                Payload::FolderSystems(found) => {
                                    let note = found.note.clone().unwrap_or_else(|| {
                                        "Read the folder systems. Nothing was changed.".into()
                                    });
                                    let settled = match &found.stopped_part_way {
                                        Some(error) => activity::Settled::Failed(error.clone()),
                                        None => activity::Settled::Done,
                                    };
                                    self.activity.settle(id, note, settled);
                                    self.finish_folder_systems(Ok(found));
                                }
                                Payload::FolderNamesLooked {
                                    note,
                                    packages,
                                    read_again,
                                } => {
                                    self.folder_names_reload |= read_again;
                                    if packages > 0 {
                                        self.packages_notice = Some(packages);
                                        self.review.history_choices.read_again();
                                    }
                                    match note {
                                        Some(summary) => {
                                            self.folder_names_running = false;
                                            self.folder_names_notice = Some(summary.clone());
                                            self.activity.settle(
                                                id,
                                                summary.clone(),
                                                activity::Settled::Done,
                                            );
                                            self.folder_systems.loaded = false;
                                        }
                                        None => {
                                            self.folder_names_running = false;
                                            self.activity.settle(
                                                id,
                                                String::new(),
                                                activity::Settled::Done,
                                            );
                                            self.activity.forget_quiet(id);
                                        }
                                    }
                                }
                                Payload::LibraryFolders(found) => {
                                    let arrived = found.arrived.as_ref();
                                    let note = arrived.map(|a| new_arrivals::said(a).join(" "));
                                    let note = note.unwrap_or_else(|| {
                                        found.report.as_ref().map_or_else(
                                            || {
                                                "Read your game folders. Nothing was changed."
                                                    .to_string()
                                            },
                                            |(_, report)| report.headline(),
                                        )
                                    });
                                    self.activity.settle(id, note, activity::Settled::Done);
                                    self.finish_library_folders(Ok(found));
                                }
                                Payload::TitleChosen { archive_id } => {
                                    self.activity.settle(
                                        id,
                                        "Your choice of title was saved as yours. Your game file was not changed."
                                            .into(),
                                        activity::Settled::Done,
                                    );
                                    self.finish_system_assignment(archive_id);
                                }
                                Payload::TitlesSaved(saved) => {
                                    let settled = if saved.stayed.is_empty() {
                                        activity::Settled::Done
                                    } else {
                                        activity::Settled::Failed(saved.sentence())
                                    };
                                    self.activity.settle(id, saved.sentence(), settled);
                                    self.finish_titles(saved);
                                }
                                Payload::TitleChoiceUndone { archive_id } => {
                                    self.activity.settle(
                                        id,
                                        "Your choice of title was undone. Your game file was not changed."
                                            .into(),
                                        activity::Settled::Done,
                                    );
                                    self.finish_system_assignment(archive_id);
                                }
                                Payload::SystemAssigned { archive_id } => {
                                    self.activity.settle(
                                        id,
                                        "System saved. Your game file was not changed.".into(),
                                        activity::Settled::Done,
                                    );
                                    self.finish_system_assignment(archive_id);
                                }
                                Payload::Done => {}
                            }
                            self.activity.finish(
                                id,
                                "Complete. Open the result to continue.".into(),
                                None,
                            );
                        }
                        Err(error) => {
                            // The start is carrying the earlier checks over, and that
                            // writer holds the library for a moment: reading it was
                            // only early. Not an error: the library is read again.
                            let wait_out_busy = was_load_job
                                && crate::library_busy::is_busy(&error)
                                && (self.auto_identify.carrying_over() || self.busy_rereads < 3);
                            if wait_out_busy {
                                self.busy_rereads = self.busy_rereads.saturating_add(1);
                            }
                            // A check that failed must not leave "Checking…".
                            if let Some(txn) = self.undo_checks.remove(&id) {
                                self.history_view.check_failed(&txn);
                            }
                            if self.duplicate_job == Some(id) {
                                self.duplicate_job = None;
                                self.duplicate_review.comparing.clear();
                            }
                            if self.review.knowledge_job == Some(id) {
                                self.review.knowledge_job = None;
                                self.review.knowledge_for = None;
                                // The game this read was for, wherever it was started
                                // (Game Details too), not the page open now.
                                self.review.knowledge_failed = self.review.knowledge_requested;
                            }
                            if self.review.assign_job.is_some_and(|(job, _)| job == id) {
                                self.review.assign_job = None;
                                // "The check changed, look again": the page reads
                                // the saved check again instead of showing the old one.
                                self.review.invalidate();
                            }
                            if self.identify_games.titles_job == Some(id) {
                                self.identify_games.titles_job = None;
                            }
                            if self.folder_systems.job == Some(id) {
                                self.finish_folder_systems(Err(error.clone()));
                            }
                            if self.library_folders.job == Some(id) {
                                self.finish_library_folders(Err(error.clone()));
                            }
                            if was_load_job {
                                // Rows shown whose rest ended without saying so
                                // (a worker that stopped): they stop waiting
                                // the same way, verified by nothing.
                                if self.first_rows_of == Some(id) {
                                    let mut rows = (*self.library).clone();
                                    rows.checks_failed();
                                    self.first_rows_failed(Arc::new(rows));
                                }
                                self.first_rows_of = None;
                                self.scan_pause.scan_failed();
                                if !wait_out_busy {
                                    self.library_load_failed(&error);
                                }
                            }
                            if self
                                .playing_library_job
                                .as_ref()
                                .is_some_and(|job| job.id == id)
                            {
                                self.playing_library_job = None;
                            }
                            if self
                                .canonical_organisation_job
                                .as_ref()
                                .is_some_and(|job| job.id == id)
                            {
                                self.canonical_organisation_job = None;
                                self.forget_zip_loose_results();
                            }
                            if self.environment_job == Some(id) {
                                self.environment_job = None;
                            }
                            if self.setup_actions.job == Some(id) {
                                self.setup_actions.job = None;
                                self.setup_actions.feedback =
                                    Some((false, format!("Nothing was created. {error}")));
                            }
                            if self.setup_actions.summary_job == Some(id) {
                                self.setup_actions.summary_job = None;
                            }
                            if self.saves_states.job == Some(id) {
                                self.saves_states.job = None;
                                self.saves_states.loading = false;
                                self.saves_states.cancel = None;
                                // Said beside the list, which stays as it was.
                                self.saves_states.error = Some(error.clone());
                            }
                            if self.saves_states.snapshots.history_job == Some(id) {
                                save_snapshots::history_received(self, id, Err(error.clone()));
                            }
                            if self.saves_states.card_restore.job == Some(id) {
                                card_restore::job_failed(self, &error);
                            }
                            if self.saves_states.single_file.job == Some(id) {
                                single_file_restore::job_failed(self, &error);
                            }
                            if self.saves_states.xbox.job == Some(id) {
                                xbox_saves::job_failed(self, &error);
                            }
                            if self.saves_states.snapshots.create_job == Some(id) {
                                self.saves_states.snapshots.create_job = None;
                                self.saves_states.snapshots.loaded_for = None;
                                self.saves_states.snapshots.feedback = Some((
                                    false,
                                    format!(
                                        "The snapshot was not created. Your save was not changed. {error}"
                                    ),
                                ));
                            }
                            if self.repair_job == Some(id) {
                                self.repair_job = None;
                                // Refused or uncertain: no earlier result stands.
                                self.forget_duplicate_results();
                            }
                            if self.undo_job.as_ref().is_some_and(|job| job.id == id) {
                                self.undo_job = None;
                                self.forget_duplicate_results();
                            }
                            if self.missing.job == Some(id) {
                                self.missing_failed(&error);
                            }
                            if id == 0 && self.missing.receipts_inflight {
                                // Untracked jobs share id 0; the flag says ours was out.
                                self.missing_receipts_failed();
                            }
                            self.zip_loose_scan_failed(id, &error);
                            if self.equiv.job == Some(id) {
                                self.equivalent_failed(&error);
                            }
                            if self.storage.job == Some(id) {
                                self.storage_review_failed();
                            }
                            self.recompress_failed(id, &error);
                            self.reconcile_failed(id, &error);
                            if self.multi.job == Some(id) {
                                self.media_sets_failed();
                            }
                            self.disc_order_failed(id, &error);
                            self.settle_romm_library_load(id, Err(error.clone()));
                            if self
                                .romm_library
                                .operation
                                .as_ref()
                                .is_some_and(|(job, _)| *job == id)
                            {
                                self.romm_library.operation = None;
                                self.romm_library.refresh_baseline = None;
                                self.romm_library.operation_error = Some(error.clone());
                            }
                            // Commands run beside each other: the end of one says
                            // nothing about a detail still on its way.
                            let mut outdated = false;
                            if let Some((_, number)) =
                                self.detail_job.take_if(|(job, _)| *job == id)
                            {
                                let game = self.detail_pending.take();
                                // It failed for the library shown before: the
                                // game is read again for this one.
                                outdated = number != self.library_number;
                                if !outdated {
                                    self.detail_failed = game;
                                }
                            }
                            // Only the list's own failure ends its wait: it
                            // runs on its own lane, so nothing else's does.
                            if id == backend::LIST_REQUEST_ID {
                                self.filter_inflight = false;
                                self.filter_sent = None;
                            }
                            let title = self.activity.jobs.get(&id).map(|job| job.title.clone());
                            let left = title.as_deref() == Some(READING_A_GAME)
                                && self.activity.jobs.get(&id).is_some_and(|job| !job.active());
                            if left || outdated {
                                // Nobody waits for that answer any more.
                                self.activity.settle(
                                    id,
                                    "Not needed any more: the library was read again.".into(),
                                    activity::Settled::Done,
                                );
                                log::debug!("Details that are not needed any more: {error}");
                            } else if error == activity::CANCELLED {
                                // The worker stopped on request: say so, with no error banner.
                                self.activity.settle(
                                    id,
                                    "Stopped at your request. Nothing was changed.".into(),
                                    activity::Settled::Stopped,
                                );
                            } else if wait_out_busy {
                                self.activity.settle(
                                    id,
                                    "Your earlier checks are being carried over; the library is read again in a moment.".into(),
                                    activity::Settled::Done,
                                );
                                self.library_reload_wanted = true;
                            } else if let Some(notice) =
                                notice_for_background_error(title.as_deref(), &error)
                            {
                                self.activity.settle(
                                    id,
                                    notice.message.clone(),
                                    activity::Settled::Failed(error.clone()),
                                );
                                let reading = was_load_job
                                    || title.as_deref()
                                        == Some(confirmed_folders_page::READING_FOLDER_SYSTEMS);
                                if reading && error_summary::is_empty_library(&error) {
                                    // Home, the Library pages and Detect Systems say
                                    // it themselves, with the way out; Retry would
                                    // not be one.
                                } else if was_load_job && self.library_repair.takes_over_failure() {
                                    // The repair card says it; only one message.
                                    self.library_repair.keep_load_notice(notice);
                                } else if !self.failure_stays_on_its_page(id) {
                                    self.notice = Some(notice);
                                }
                            } else {
                                // Startup housekeeping (preference restore and history
                                // discovery) is intentionally untracked. It must not turn a
                                // recoverable diagnostic detail into a global warning banner.
                                if let Some(title) = title {
                                    self.activity.finish(
                                        id,
                                        format!(
                                            "{title} failed. See activity details for the reason."
                                        ),
                                        Some(error.clone()),
                                    );
                                }
                                log::warn!("GUI v2 background operation {id} failed: {error}");
                            }
                        }
                    }
                }
            }
        }
        if !self.artwork.index_loading
            && let Some(id) = self.index_job.take()
        {
            let (said, error) = if self.artwork.index_unavailable() {
                (
                    ARTWORK_STOPPED,
                    Some("The artwork index worker stopped while it was working.".into()),
                )
            } else {
                (
                    "Artwork locations checked. Pictures load only when you browse them.",
                    None,
                )
            };
            self.activity.finish(id, said.into(), error);
        }
        if self
            .filter_dirty
            .is_some_and(|time| time.elapsed() >= Duration::from_millis(120))
            && !self.filter_inflight
            && self.loaded
        {
            self.filter_dirty = None;
            self.filter_inflight = true;
            self.filter_sent = Some(Instant::now());
            let sent = self.send(
                backend::LIST_REQUEST_ID,
                Command::Filter {
                    library: self.library.clone(),
                    filter: self.filter.clone(),
                    generation: self.filter_generation,
                },
            );
            if !sent {
                // Nothing will answer: the list must not wait for ever. The
                // notice already says the action could not start.
                self.filter_inflight = false;
                self.filter_sent = None;
            }
        }
        if self.romm_library_load_needed() {
            let id =
                self.activity
                    .queue("Loading RomM library", Route::Section(Section::Romm), false);
            self.romm_library.loading = true;
            self.romm_library_job = Some(id);
            self.send(id, Command::LoadRommLibrary);
        }
        if let Some(game) = self
            .router
            .current
            .game()
            .and_then(|id| self.library.game(id))
            && self.game_detail_facts.should_look_up(game, &self.library)
        {
            let (id, library) = (game.archive.id, self.library.clone());
            self.send(0, Command::DiscLookup { library, game: id });
        }
        if let Some(id) = self.router.current.game()
            && self.detail_pending != Some(id)
            && self.detail_failed != Some(id)
            && self.detail.as_ref().is_none_or(|detail| detail.game != id)
            && let Some(game) = self.library.game(id).cloned()
        {
            // The game looked at before gives up its place.
            if let Some((left, _)) = self.detail_job.take() {
                self.activity.settle(
                    left,
                    "Not needed any more: another game was opened.".into(),
                    activity::Settled::Done,
                );
            }
            let job = self.activity.queue(READING_A_GAME, Route::Game(id), false);
            self.detail_pending = Some(id);
            self.detail_job = Some((job, self.library_number));
            self.send(
                job,
                Command::Detail {
                    game: Box::new(game),
                    generation: self.detail_generation,
                },
            );
        }
        if self.preferences_restored
            && self
                .preferences_dirty
                .is_some_and(|time| time.elapsed() > Duration::from_millis(500))
        {
            self.preferences_dirty = None;
            let save = self.preferences_saves.ask(self.saved_preferences());
            self.send(0, Command::Save(save));
        }
        if self.artwork.active() > 0
            || self.filter_dirty.is_some()
            || self.preferences_dirty.is_some()
        {
            context.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(wait) = self.activity.look_again_after() {
            context.request_repaint_after(wait);
        }
    }
    fn finish_frame(&mut self) {
        self.artwork.end_frame();
        if self.artwork.active() > 0 && self.artwork_job.is_none() {
            // Every batch of on-screen pictures reuses one grouped entry, so
            // scrolling never stacks up repeated "Loading artwork" rows.
            let id = match self.artwork_totals.entry {
                Some(id) if self.activity.reopen(id, "Loading artwork") => id,
                _ => {
                    let id = self.activity.queue(
                        "Loading artwork",
                        Route::Section(Section::Games),
                        true,
                    );
                    self.activity.not_library_work(id);
                    self.activity.start(id);
                    self.artwork_totals.entry = Some(id);
                    id
                }
            };
            self.artwork_job = Some(id);
        }
        if let Some(id) = self.artwork_job {
            if let Some(job) = self.activity.jobs.get_mut(&id) {
                job.progress = Some(
                    activity::JobProgress::new("Loading pictures", "pictures")
                        .with_total(self.artwork.requested)
                        .at(self.artwork.completed),
                );
                job.summary = "Loading visible pictures. Off-screen requests are cancelled.".into();
                if job
                    .cancel
                    .as_ref()
                    .is_some_and(|cancel| cancel.load(std::sync::atomic::Ordering::Relaxed))
                {
                    self.artwork.cancel();
                }
            }
            if self.artwork.active() == 0 {
                self.artwork_totals.add(
                    self.artwork.completed,
                    self.artwork.cancelled,
                    self.artwork.failures,
                );
                // Missing pictures are minor: the entry finishes (it is not
                // pending work and not a global "Needs attention"), while the
                // summary and technical note keep the truthful failure count.
                let stopped = self.activity.jobs.get(&id).is_some_and(|job| {
                    job.cancel
                        .as_ref()
                        .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
                });
                if stopped {
                    // Cancel still reads "Stopped", as before.
                    self.activity
                        .finish(id, self.artwork_totals.summary(), None);
                } else {
                    self.activity.finish_minor(
                        id,
                        ARTWORK_FINISHED_TITLE,
                        self.artwork_totals.summary(),
                        self.artwork_totals.technical(),
                    );
                }
                self.artwork_job = None;
                self.artwork.requested = 0;
                self.artwork.completed = 0;
                self.artwork.failures = 0;
                self.artwork.cancelled = 0;
            }
        }
    }
}

/// True when the window size differs from the last frame's (not on first run).
fn resize_needs_repaint(previous: Option<egui::Vec2>, now: egui::Vec2) -> bool {
    previous.is_some_and(|previous| (previous - now).abs().max_elem() > 0.5)
}

/// A navigation held back while a Cheat Finder game runs.
#[derive(Debug, Clone, PartialEq)]
enum FinderLeave {
    Go(Route),
    Back,
}

/// The grouped artwork entry's title once no pictures are loading.
pub(super) const ARTWORK_FINISHED_TITLE: &str = "Artwork";

impl eframe::App for App {
    /// Closing EmuWiz closes a running Cheat Finder session first.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        crate::shutdown::window_closing();
        // The automatic folder passes stop between two write steps.
        archivefs_core::folder_redetect::CLOSING.store(true, std::sync::atomic::Ordering::Relaxed);
        // Every check of games finishes and saves the small set it is on and
        // starts no other. Asking is all this does here: the process waits a
        // few seconds for that set after the window has gone
        // (`shutdown::finish_before_exit`). Not in the test program, where
        // it would stop the checks of every other test.
        if !cfg!(test) {
            archivefs_core::dat::reaudit::finish_for_closing();
        }
        self.auto_identify.closing_cuts_off();
        self.auto_identify.stop_for_session();
        self.saved_recheck.stop();
        // A running MAME check ends with the window, never left behind.
        crate::arcade_mame_probe::cancel_all();
        self.mods.shutdown_finder();
        self.save_preferences_before_closing();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let _counted = redraw_log::frame(ui.ctx());
        archivefs_core::identity_source::hashing::mark_interface_thread();
        // The Emulators card asks for the installations to be read again after
        // a copy was installed beside, undone or chosen.
        let updated = self.native_workflows.as_mut().is_some_and(|workflows| {
            workflows
                .app
                .emulator_readiness
                .emulator_inventory_page
                .take_installations_changed()
        });
        // An emulator opened once to set it up was closed, or a downloaded
        // one got its settings in another way (on whatever page the person is
        // now): the cards, the count and Play look again.
        let closed = fetched_first_start::closed_now(ui.ctx());
        if !closed.is_empty() {
            emulator_coverage_panel::refresh_fetched_copies();
        }
        let changed = emulator_coverage_panel::settings_changed_now(ui.ctx());
        for emulator in closed.into_iter().chain(changed) {
            fetched_first_start::count_change();
            if let Some(workflows) = self.native_workflows.as_mut() {
                workflows
                    .app
                    .emulator_readiness
                    .installation_choice_changed(&emulator);
            }
            native_workflows::note_installations_changed(ui.ctx());
        }
        if native_workflows::take_installations_changed(ui.ctx()) | updated {
            if self.environment_job.is_some() {
                // The check under way may have looked before the change: look
                // once more after it, instead of forgetting that it was asked.
                native_workflows::note_installations_changed(ui.ctx());
            } else {
                self.refresh_environment(ui.ctx());
            }
        }
        if std::mem::take(&mut self.pcsx2_controller.open_setup)
            | std::mem::take(&mut self.ps2_style.open_setup)
        {
            setup_target::request(ui.ctx(), "PCSX2");
            self.go(Route::Section(Section::Emulators));
        }
        if std::mem::take(&mut self.duckstation_style.open_setup) {
            setup_target::request(ui.ctx(), "DuckStation");
            self.go(Route::Section(Section::Emulators));
        }
        // A frame that stalls says where it was (never in tests).
        if !cfg!(test) {
            let action = ui.input(|input| {
                if input.pointer.any_released() {
                    Some("click")
                } else if input.viewport().close_requested() {
                    Some("close")
                } else if input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Key { pressed: true, .. }))
                {
                    Some("key press")
                } else {
                    None
                }
            });
            let section = self.router.current.section();
            self.frame_watch
                .get_or_insert_with(frame_watch::FrameWatch::of_this_thread)
                .begin(|| format!("{section:?}"), action);
        }
        self.mods.poll();
        copy_button::deliver_pending(ui.ctx());
        // The Museum's cheat-list card: straight to this game's codes in
        // Cheats & Mods (the route the Cheats Centre's "Find codes" card
        // takes), or to Cheats & Mods itself where the list is downloaded.
        if let Some((game, place)) = self.cheats_centre.known.take_open_cheats() {
            use untested_leads_view::Destination;
            // The catalogue list and the game's codes are seen from the top.
            page_memory::go_to_top(ui.ctx());
            if place == Destination::Catalogues {
                self.mods.select_catalogues();
            } else {
                self.mods.select_cheats();
            }
            self.go(if place == Destination::GameCodes {
                Route::Task {
                    section: Section::Mods,
                    game,
                }
            } else {
                Route::Section(Section::Mods)
            });
        }
        // Follow the running Flycast launch's listener (set when it starts,
        // cleared when the game closes).
        match crate::vmu_link::current() {
            Some(listener) => self.vmu_window.attach(listener),
            None => self.vmu_window.detach(),
        }
        if self.vmu_window.wants_icon()
            && let Some(path) = crate::vmu_link::game()
            && let Some(game) = self
                .library
                .games
                .iter()
                .find(|game| game.archive.absolute_path == path)
            && let Some((key, icon)) = self.tools.save_manager.picture_for_game(game.archive.id)
        {
            let ctx = ui.ctx().clone();
            let (key, icon) = (key, icon.clone());
            self.vmu_window.set_fallback_icon(&ctx, &key, &icon);
        }
        self.vmu_window.show(ui.ctx());
        frame_watch::checkpoint("loop: mods, museum and VMU window");
        // Every frame, whatever page is open, so a session's end is always
        // read and its slot emptied.
        self.poll_finder_and_report();
        self.poll_library_repair();
        if let Some(found) = self.kept_cheat_files.poll() {
            add_to_notice(&mut self.notice, found);
        }
        // At start and every half minute, on a worker.
        self.waiting_settings.poll_start(ui.ctx());
        self.waiting_settings
            .poll(&mut self.notice, &mut self.activity);
        frame_watch::checkpoint("loop: cheat finder, repair and settings");
        let mut reasons: Vec<&'static str> = Vec::new();
        let mut reload_artwork = false;
        if let Some(workflows) = &mut self.native_workflows {
            workflows.prepare_blue_history(self.router.current.section() == Section::History);
            workflows.poll(ui.ctx(), &mut self.activity);
            if self.load_job.is_none() {
                if workflows.take_source_library_reload() {
                    reasons.push("a source or scan job");
                }
                if workflows.take_dat_identity_reload() {
                    reasons.push("catalogue identification saved");
                }
            }
            if !self.artwork.index_loading {
                reload_artwork = workflows.take_artwork_reload();
            }
        }
        frame_watch::checkpoint("loop: workflows");
        saves_states::poll_completed_sessions(self);
        // A finished one-game check saves new evidence even when its page is
        // no longer showing; reload so Game Details reads it.
        self.game_dat_check.poll();
        self.poll_get_catalogue(ui.ctx());
        self.poll_session_checks(ui.ctx());
        frame_watch::checkpoint("loop: game checks");
        self.poll_rename_rule(ui.ctx());
        self.poll_rename_recheck();
        self.poll_romm_title();
        self.saved_recheck.poll();
        frame_watch::checkpoint("loop: rename page");
        // On every page: "Resume" is pressed where no picture is shown.
        self.catch_up_refresh_if_found();
        self.poll_artwork_fill();
        self.poll_auto_identify(ui.ctx());
        self.poll_automatic_titles(ui.ctx());
        frame_watch::checkpoint("loop: catch-up and identification");
        self.note_quiet(ui.ctx());
        self.sync_organise_lockout();
        self.folder_check.poll();
        self.sync_folder_check_activity();
        self.folder_check.organise.poll();
        if self.load_job.is_none() && self.folder_check.organise.take_library_changed() {
            // Moved games have new paths: reload, and check again from fresh.
            reasons.push("organise moved games");
            // The move (or its Undo) wrote an Organisation record: History
            // reads those only when asked, so ask now. Without this the
            // record first appeared in History after EmuWiz was reopened.
            self.send(0, Command::LoadRepairHistory);
            self.folder_check.ran = false;
            self.folder_check.findings.clear();
            self.folder_check.unknown.clear();
            self.folder_check.candidates.clear();
            self.folder_check.next = 0;
            // Picked folders and sets were part of that run.
            self.folder_check.picked_files.clear();
            self.folder_check.picked_folders.clear();
        }
        frame_watch::checkpoint("loop: folder check and organising");
        self.hasheous_check.poll();
        if self.load_job.is_none() && self.game_dat_check.take_saved() {
            reasons.push("one-game catalogue check saved");
        }
        if self.load_job.is_none() {
            match self.auto_identify.take_what_was_saved() {
                auto_identify::Saved::Nothing => {}
                auto_identify::Saved::Games(games) => self
                    .games_to_renew
                    .get_or_insert_with(Vec::new)
                    .extend(games),
                auto_identify::Saved::Anything => reasons.push("automatic identification saved"),
            }
        }
        // A catalogue an automatic update changed: identification looks again.
        if self.load_job.is_none() && self.poll_dat_auto_update(ui.ctx()) {
            self.rename_rule.catalogues_changed();
            reasons.push("catalogue updated automatically");
        }
        if self.load_job.is_none() && self.saved_recheck.take_saved() {
            reasons.push("re-check saved");
        }
        if self.load_job.is_none() && SWAP_SETTLED.swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.send(0, Command::LoadRepairHistory);
            reasons.push("an interrupted swap of names was settled");
            self.swap_reload = 1;
        }
        if duplicate_undo::take_handed_over() {
            self.collections.library_changed(&self.library);
            self.tools.save_continuity.reload(ui.ctx());
        }
        if self.load_job.is_none() && std::mem::take(&mut self.game_rename.reload_pending) {
            reasons.push("games renamed");
        }
        // Whatever page is open, so a finished download reaches the library.
        self.tools.homebrew_browser.poll();
        if self.load_job.is_none() && self.tools.homebrew_browser.take_library_changed() {
            reasons.push("homebrew download");
        }
        #[cfg(target_os = "linux")]
        {
            self.tools.relocation.poll();
            if self.load_job.is_none() && self.tools.relocation.take_library_changed() {
                reasons.push("relocation");
            }
        }
        if self.take_later_catalogue_verdicts() {
            reasons.push("later catalogue verdicts");
        }
        if self.take_folder_names_reload() {
            reasons.push("folder names gave systems");
        }
        if self.take_automatic_titles_reload() {
            reasons.push("games got their real titles");
        }
        // Storage that comes back reads the library again quietly, and never
        // while a review a fresh library would throw away is open.
        let reviewing = self.reviewing_library_results();
        if self.storage_return.reload_due(
            ui.ctx(),
            &self.library,
            self.load_job.is_some(),
            reviewing,
        ) {
            self.quiet_reload = true;
            self.new_arrivals.folders_changed();
            self.auto_identify.storage_came_back();
            reasons.push("storage came back");
        }
        if self.poll_new_arrivals(ui.ctx(), reviewing) {
            self.quiet_reload = true;
            reasons.push("new games were listed");
        }
        if optical_patch_apply::take_reload_request(ui.ctx()) {
            reasons.push("disc patch applied");
        }
        if self.take_results_carried_over() {
            reasons.push("saved results carried over to updated lists");
        }
        frame_watch::checkpoint("loop: library changes");
        // Why the library is read again (r4 could not tell; a log line only).
        if !reasons.is_empty() {
            log::info!("gui_v2 library: reload asked by {}", reasons.join(", "));
        }
        let reload_library = !reasons.is_empty();
        // Rename Games follows whatever saved something, on its own.
        if self.auto_identify.take_set_saved() || reload_library {
            self.rename_rule.saved_checks_changed();
        }
        // A preview made before the count finished judges its unnamed games again.
        if self.auto_identify.take_count_arrived() {
            self.rename_rule.count_arrived();
        }
        // Until the start has carried the earlier checks over, a check would
        // only repeat saved work: none is offered.
        let carrying = self.auto_identify.carrying_over();
        if self.rename_rule.set_carrying_over(carrying) {
            // The line that says so goes away at once, not at the next input.
            ui.ctx().request_repaint();
        }

        if self.start_waiting_search() {
            // Kept: the search may be stopped before it reads the library.
            self.library_reload_wanted |= reload_library;
        } else if self.library_reload_due(reload_library) {
            self.load(false);
        } else if !self.library_reload_wanted {
            self.renew_checked_games();
            self.recover_marked_game();
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        match self.swap_reload {
            1 if self.load_job.is_some() => self.swap_reload = 2,
            2 if self.load_job.is_none() => {
                self.swap_reload = 0;
                if self.rename_rule.has_preview() {
                    self.start_rule_preview();
                }
            }
            _ => {}
        }
        if reload_artwork {
            self.refresh_artwork_index();
        }
        frame_watch::checkpoint("loop: library and artwork reload");
        frame_watch::timed("app poll", || self.poll(ui.ctx()));
        self.note_window_resize(ui.ctx());
        frame_watch::timed("pages and shell", || self.show_with_shortcuts(ui.ctx()));
        self.simple.paint_focus_ring(ui.ctx());
        self.ask_wizzy(ui.ctx());
        frame_watch::timed("finish frame", || self.finish_frame());
        if let Some(watch) = &self.frame_watch {
            watch.end();
        }
    }
}

/// Each Snes9x session whose changed settings could not go back to the
/// person's own settings file becomes an Activity entry that needs
/// attention, naming where the settings were kept.
fn snes9x_settings_notices(activity: &mut Activity, notices: Vec<String>) {
    for reason in notices {
        let id = activity.queue(
            "Snes9x settings not saved",
            Route::Section(Section::Launch),
            false,
        );
        activity.start(id);
        activity.finish(
            id,
            "Settings changed while playing were not written to your Snes9x settings file. \
             They are kept in a copy; see the details."
                .into(),
            Some(reason),
        );
    }
}

/// Owner 2026-12-04: a pause in clearing older Snes9x restore points is
/// shown in Activity, once per pause, never only in a log.
fn snes9x_retention_notices(activity: &mut Activity, notices: Vec<String>) {
    for reason in notices {
        let id = activity.queue(
            "Older Snes9x restore points not cleared",
            Route::Section(Section::Launch),
            false,
        );
        activity.start(id);
        activity.finish(
            id,
            "A kept save could not be read, so EmuWiz stopped clearing older restore points \
             rather than risk removing one you need. Nothing was deleted or changed; see the \
             details."
                .into(),
            Some(reason),
        );
    }
}

#[cfg(test)]
mod snes9x_settings_notice_tests {
    use super::*;

    /// Owner 2026-12-03: settings that could not be saved are shown in
    /// Activity, with where they were kept, never only in a log.
    #[test]
    fn unsaved_snes9x_settings_need_attention_in_activity() {
        let mut activity = Activity::default();
        snes9x_settings_notices(&mut activity, Vec::new());
        assert!(activity.jobs.is_empty());
        let reason = "/home/p/.config/snes9x/snes9x.conf is a link, so EmuWiz left it unchanged. \
                      The settings changed while playing are kept in /data/b/1-snes9x.conf.session.";
        snes9x_settings_notices(&mut activity, vec![reason.into()]);
        assert_eq!(activity.failed(), 1);
        let job = activity.jobs.values().next().unwrap();
        assert_eq!(job.title, "Snes9x settings not saved");
        assert_eq!(job.phase.label(), "Needs attention");
        assert_eq!(job.technical, reason);
    }

    #[test]
    fn paused_snes9x_restore_point_clearing_needs_attention_in_activity() {
        let mut activity = Activity::default();
        snes9x_retention_notices(&mut activity, Vec::new());
        assert!(activity.jobs.is_empty());
        let reason = "EmuWiz has stopped clearing older Snes9x restore points for the game \
                      whose kept saves are in /data/snapshots/g: /data/snapshots/g/s: bad.";
        snes9x_retention_notices(&mut activity, vec![reason.into()]);
        assert_eq!(activity.failed(), 1);
        let job = activity.jobs.values().next().unwrap();
        assert_eq!(job.title, "Older Snes9x restore points not cleared");
        assert_eq!(job.phase.label(), "Needs attention");
        assert_eq!(job.technical, reason);
    }
}

#[cfg(test)]
mod rosetta_tests;

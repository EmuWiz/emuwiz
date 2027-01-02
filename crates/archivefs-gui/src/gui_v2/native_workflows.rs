//! Native v2 host for the established emulator setup and launch coordinator.
//!
//! The coordinator remains the single owner of evidence gathering, adapter
//! discovery, launch planning and process execution. This bridge only gives
//! those existing workflows v2 navigation and Activity integration.

#[path = "native_romm.rs"]
pub(super) mod native_romm;

mod disc_save_choice;
mod interrupted_installs;

#[cfg(test)]
mod interrupted_installs_tests;
mod save_choice;

#[cfg(all(test, target_os = "linux"))]
#[path = "native_workflows/cemu_stop_tests.rs"]
mod cemu_stop_tests;
#[cfg(test)]
mod fresh_session_cheats_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "native_workflows/mesen_stop_tests.rs"]
mod mesen_stop_tests;
#[cfg(test)]
mod play_once_tests;
#[cfg(test)]
mod program_press_tests;
#[cfg(all(test, target_os = "linux"))]
mod retroarch_stop_tests;
#[cfg(test)]
mod screenscraper_row_tests;

#[path = "native_collection.rs"]
mod native_collection;

#[path = "native_cheat_catalogues.rs"]
pub(super) mod native_cheat_catalogues;
#[path = "native_mod_activation.rs"]
mod native_mod_activation;
#[path = "native_texture_packs.rs"]
mod native_texture_packs;

#[path = "game_firmware_guidance.rs"]
mod game_firmware_guidance;
mod launch_input_memo;

#[path = "dat_name_review.rs"]
mod dat_name_review;

use super::{
    activity::Activity,
    environment::EnvironmentSnapshot,
    launch_readiness_summary::{self, ReadinessAction, ReadinessFreshness},
    routes::{Route, Section},
};
use crate::emulator_setup::firmware_answers::LaunchAnswer;
use crate::emulator_setup::media_checks;
use crate::{
    ArchiveFsApp, DolphinLocalProfilesState, FlycastProfilesState, LoadState,
    Pcsx2FirmwareEvidenceState, Pcsx2LaunchProfilesState, RetroArchProfilesState, app_polling,
    identity_sources_page, launch_readiness_page, selected_evidence_page,
};
use archivefs_core::emulator_environment::retroarch::PathPurpose;
use archivefs_core::remote_source_health::{
    RemoteSourceAvailability, RemoteSourceProbeRequest, RemoteSourceProbeResult,
};
use archivefs_core::{SourceAvailability, SourceFolderView, SourceScanStatus};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// How long the status bar keeps the line after Cancel at the save question.
const CANCELLED_NOTE_FOR: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) struct NativeWorkflows {
    pub(super) app: ArchiveFsApp,
    /// Set by the readiness card's Hasheous shortcut; Game Details takes it.
    lookup_online_requested: bool,
    /// Set by an explicit "Check again": the library is read again too.
    library_reload_requested: bool,
    /// The last scan run seen here (None: not looked yet), so a scan started
    /// from Sources reaches the Library and the other pages.
    scan_run_seen: Option<Option<i64>>,
    /// Set by the Launch page's "Confirm for this folder…" shortcut: the
    /// folder and system for the Folder systems page to tick.
    folder_confirm_requested: Option<(PathBuf, String)>,
    /// The Launch page's "several folders at once" shortcut was pressed.
    folder_review_requested: bool,
    /// Folders the question "are all these games for one system?" is not
    /// asked for: one the person said "Not now" to (kept while the app runs,
    /// so it is not asked on every game's page), and folders that hold games
    /// of several systems, where one answer cannot be right.
    folder_question_off: std::collections::BTreeSet<PathBuf>,
    mixed_folders: std::collections::BTreeSet<PathBuf>,
    /// "Rename also updates RomM's title", read when the RomM card is first
    /// drawn and after each change (and why saving it failed, if it did).
    romm_title_setting: Option<bool>,
    romm_title_setting_error: Option<String>,
    romm_title_token_draft: Option<String>,
    native_romm: native_romm::State,
    steamgriddb_panel: super::steamgriddb_panel::State,
    igdb_panel: super::igdb_panel::State,
    catch_up_panel: super::catch_up_panel::State,
    thegamesdb_panel: super::thegamesdb_panel::State,
    provider_order: super::provider_order::State,
    interrupted_installs: interrupted_installs::State,
    selected: Option<PathBuf>,
    catalogue_identity_report: Option<archivefs_core::game_identity::GameIdentityReport>,
    selected_game: Option<i64>,
    readiness_job: Option<u64>,
    setup_job: Option<u64>,
    launch_job: Option<u64>,
    /// Whether this launch's failed cheat tracking is already in Activity
    /// (once per launch; owner 2026-12-03).
    launch_tracking_reported: bool,
    launch_game_at_start: Option<i64>,
    /// The file the launch in progress was started from.
    launch_played: Option<PathBuf>,
    /// How many launches have finished: what a game's page shows from them
    /// is read again after each.
    launches_finished: u64,
    launch_was_active: bool,
    /// Offers Play for this game whatever its checks say.
    #[cfg(test)]
    pub(super) offer_play_for_test: Option<i64>,
    /// Whether the last Launch page drawn had its launch panel enabled.
    #[cfg(test)]
    pub(super) launch_panel_enabled: Option<bool>,
    /// Draws a stand-in launch button inside the launch panel.
    #[cfg(test)]
    pub(super) launch_test_button: bool,
    /// How often that stand-in was pressed through to a launch.
    #[cfg(test)]
    pub(super) test_launches: usize,
    /// The stand-in launch button's id, once drawn.
    #[cfg(test)]
    pub(super) test_launch_id: Option<egui::Id>,
    /// What the readiness checks answer for the drawn pages, in place of
    /// scanning emulators this test does not have. Play itself still builds
    /// its own input.
    #[cfg(test)]
    pub(super) shown_input_for_test: Option<launch_readiness_page::LaunchReadinessInput>,
    launch_kind: Option<LaunchKind>,
    /// Records each launch in the save-continuity session journal (records
    /// only; never touches a save).
    session_tracking: super::session_tracking::SessionTracking,
    /// The process log's next sequence number, as last noted while no
    /// launch was active.
    launch_sequence_mark: u64,
    launch_attempts: launch_readiness_summary::AttemptTracker,
    /// A failed launch that has not been brought into view yet.
    launch_refusal_new: bool,
    /// The summary the Game Details readiness card last displayed, keyed by
    /// game and path; read-only input for the Game Doctor.
    shown_readiness: Option<(i64, PathBuf, launch_readiness_summary::GameReadinessSummary)>,
    /// Set when Play was pressed before the launch plan could be built; the
    /// Launch page then starts the game itself the moment the plan is ready.
    /// The pass number is the last egui pass this game's Launch page was
    /// drawn in: see [`pending_play_is_live`].
    pending_play: Option<(i64, u64)>,
    /// The pending Play is a PlayStation game played from its ZIP: it goes
    /// through the same questions as any Play and swaps the disc at the end.
    zip_play: Option<i64>,
    /// The game whose "Set up emulator" or "Check BIOS / Firmware" opened
    /// Emulators or Firmware, so those pages can name it and lead back.
    pub(super) setup_for_game: Option<i64>,
    /// The game whose "Prepare a copy" opens Game recovery; taken by that page.
    pub(super) recover_game: Option<i64>,
    /// The pending Play waits on the card it was pressed on, not on the
    /// Launch page: only its BIOS check is unfinished.
    pending_on_card: bool,
    /// When the Play being answered was pressed, and for which game: its BIOS
    /// answers are verified after that.
    play_asked: Option<(i64, std::time::Instant)>,
    /// What the card showed about PCSX2's BIOS when Play was pressed on this game,
    /// taken once at the press and kept as long as `play_asked`.
    play_shown_firmware: Option<(i64, archivefs_core::launch::Pcsx2ExpectedFirmware)>,
    /// The last answer to Play was that its BIOS check is still running.
    waiting_for_bios: bool,
    /// The save check of the current Play press (see `save_choice`).
    save_check: Option<save_choice::SaveCheck>,
    /// A Play waiting for the person to choose a save.
    save_choice: Option<save_choice::SaveChoice>,
    /// The disc-save check of the current Play press (see `disc_save_choice`).
    disc_check: Option<disc_save_choice::DiscCheck>,
    /// A multi-disc Play waiting for the person to choose a save.
    disc_choice: Option<disc_save_choice::DiscChoice>,
    /// The game whose Play was refused because its BIOS check never answered.
    play_check_failed: Option<i64>,
    /// A disc Play that was refused before anything was unpacked: the file and
    /// the plain reason, shown on the card and the details page it was pressed on.
    disc_play_refused: Option<(PathBuf, String)>,
    /// What "Play once with Dolphin" beside that refusal would use, where
    /// another emulator is the saved choice and one Dolphin is ready.
    disc_play_once: Option<archivefs_core::launch::launch_choice::LaunchOnceChoice>,
    /// The game whose Play was cancelled at the save question: nothing was started.
    choice_cancelled: Option<(i64, std::time::Instant)>,
    /// The game whose "Use … instead" saved nothing, because the copies
    /// changed after the button was drawn.
    copies_changed: Option<i64>,
    /// Stage B: the next Play is plain, without the cheats ("Play without
    /// cheats"). Consumed by that Play.
    plain_next: bool,
    /// The cheats switched on in the file EmuWiz wrote for the game on screen
    /// (read on a worker; see `launch_readiness_page::installed_cheats`).
    installed: Option<InstalledEntry>,
    /// The game whose "Play once using …" set the in-memory one-time
    /// emulator choice. It is dropped as soon as that Play has started, was
    /// refused or stopped waiting, so the next Play asks again; nothing of
    /// it is ever saved.
    play_once_for: Option<i64>,
    /// A Play that waited on its card was refused: its game, and the pass.
    card_play_refused: Option<(i64, u64)>,
    /// Scan history read straight from the library database on a background
    /// thread, so Sources shows real history while the full library snapshot
    /// is still loading.
    saved_source_history: SavedSourceHistory,
    /// The last "can a launch request be built" answer, for the game shown.
    route_truth: std::cell::RefCell<launch_readiness_summary::route_truth::RouteCache>,
    /// The saved matches Game Details has confirmed since EmuWiz started.
    confirmed_matches: std::collections::BTreeMap<i64, archivefs_core::VerifiedSystem>,
    /// Whether the shown game's storage is delivering its file right now.
    /// Boxed: `App` holds this state inline, and every byte here is on the
    /// stack of each frame that moves an `App` (a GUI test overflowed).
    source_check:
        Box<std::cell::RefCell<launch_readiness_summary::source_availability::SourceCheck>>,
    /// A Recheck asked for this game's file to be read again; it is, once
    /// its storage has answered.
    reload_when_open: Option<PathBuf>,
    /// The last answer to Play was that its storage check is still running.
    waiting_for_source: bool,
    /// A pressed Play is waiting for MAME's answer (shown on the card).
    waiting_for_arcade_check: bool,
    /// The pressed Play is the one that asks MAME again.
    rechecking_arcade: bool,
    /// The last Play was refused because its storage is not delivering the
    /// file: the card says so, and the Launch page is not opened for it.
    source_refused: bool,
    /// The launch input the pages are drawing. Never read by Play or any
    /// other action; see [`launch_input_memo`].
    launch_input_memo: launch_input_memo::LaunchInputMemo,
    /// The last "why won't it start" answer, held against the very launch
    /// input it was worked out from: the same input (the memo hands out the
    /// same one while nothing changed) gives the same answer, and any new
    /// input is a new look.
    why_held: std::cell::RefCell<Option<WhyHeld>>,
    /// The interface's context: where background readiness workers count
    /// the answers they hand back, and what a drawn input asks for its next
    /// frame.
    context: egui::Context,
    /// The scan-result part of the emulator-environment signature, shared by
    /// the drawing memo and the Library's background readiness checks.
    environment_heavy: std::cell::RefCell<super::bg_readiness::HeavySignatureCache>,
    source_job: Option<u64>,
    cheat_catalogues: native_cheat_catalogues::State,
    provider_job: Option<u64>,
    metadata_job: Option<u64>,
    dat_job: Option<u64>,
    /// Last audit-save generation seen, and whether the library should be
    /// re-read because a newer one landed.
    dat_identity_seen: u64,
    dat_identity_reload: bool,
    dat_verification_seen: u64,
    /// The explicit CUE disc re-check running for one game, if any.
    disc_recheck_job: Option<(PathBuf, std::sync::mpsc::Receiver<String>)>,
    status_ui: crate::workflow_status_view::StatusUi,
    /// The last re-check's result, for the game it was run on.
    disc_recheck_message: Option<(PathBuf, String)>,
    /// The platform the Check My Games page was last aimed at from a route.
    platform_check_applied: Option<String>,
    cheat_job: Option<u64>,
    source_library_reload: bool,
    artwork_reload: bool,
    sources_discovery: bool,
    collection: native_collection::State,
    dat_name_review: dat_name_review::State,
    pub(super) tosec_inventory: super::tosec_inventory::State,
    firmware_guidance: game_firmware_guidance::State,
    scummvm_trainer: crate::cheats_mods::scummvm_trainer::State,
    remote_probe_results: BTreeMap<PathBuf, RemoteSourceProbeResult>,
    remote_probe_jobs: BTreeMap<PathBuf, Receiver<RemoteSourceProbeResult>>,
}

#[derive(Clone, Copy)]
enum LaunchKind {
    RetroArch,
    Dolphin,
    Pcsx2,
    Standalone,
    AmigaWhdLoad,
}

/// Play waits a moment because another game of the same mounted archive is
/// being read: said after a second, with a way not to wait.
fn show_wait_for_archive(context: &egui::Context) {
    use archivefs_core::source_availability::{wait_no_longer, waiting_for_a_turn};
    context.request_repaint_after(std::time::Duration::from_millis(250));
    if waiting_for_a_turn().is_none_or(|waited| waited.as_secs() < 1) {
        return;
    }
    egui::Window::new("Waiting for the archive")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -70.0))
        .show(context, |ui| {
            ui.label("Another game in the same archive is being read. EmuWiz reads them one after the other, so that each is read reliably, and waits 15 seconds at most.");
            if ui.button("Don't wait").clicked() {
                wait_no_longer();
            }
        });
}

/// The card's and Play's shared answer when the chosen RetroArch cannot run.
fn note_retroarch_refusal(
    summary: &mut launch_readiness_summary::GameReadinessSummary,
    input: &launch_readiness_page::LaunchReadinessInput,
) {
    if let launch_readiness_page::LaunchReadinessInput::Plan {
        plan, retroarch, ..
    } = input
        && let Some(candidate) = launch_readiness_summary::selected_candidate(plan)
        && matches!(
            candidate.target,
            archivefs_core::launch::LaunchTarget::RetroArchCore { .. }
        )
        && let Err(refusal) = launch_readiness_page::retroarch_launch_request_checked(
            plan,
            candidate,
            retroarch.as_ref(),
        )
    {
        launch_readiness_summary::note_retroarch_installation_refusal(summary, &refusal);
    }
}

fn dat_health_label(state: archivefs_core::dat::sources::DatHealthState) -> &'static str {
    use archivefs_core::dat::sources::DatHealthState;
    match state {
        DatHealthState::NotChecked => "Not validated",
        DatHealthState::Valid => "Valid",
        DatHealthState::ValidWithWarnings => "Valid with warnings",
        DatHealthState::Invalid => "Invalid",
        DatHealthState::Unreadable => "Unreadable",
    }
}

fn source_availability_label(availability: SourceAvailability) -> &'static str {
    match availability {
        SourceAvailability::Available => "Available",
        SourceAvailability::Unavailable => "Unavailable",
        SourceAvailability::PermissionDenied => "Permission denied",
        SourceAvailability::Disabled => "Disabled",
        SourceAvailability::ScanFailed => "Scan failed",
    }
}

fn source_availability_tone(availability: SourceAvailability) -> crate::ui::components::StatusTone {
    match availability {
        SourceAvailability::Available => crate::ui::components::StatusTone::Success,
        SourceAvailability::Disabled => crate::ui::components::StatusTone::Pending,
        SourceAvailability::ScanFailed => crate::ui::components::StatusTone::Warning,
        SourceAvailability::Unavailable | SourceAvailability::PermissionDenied => {
            crate::ui::components::StatusTone::Blocked
        }
    }
}

fn show_three_ds_retail_identity(
    ui: &mut egui::Ui,
    report: Option<&archivefs_core::game_identity::GameIdentityReport>,
) {
    use archivefs_core::game_identity::{IdentityImageFormat, IdentityKind, IdentityPlatform};
    let Some(report) = report else { return };
    if report.platform != IdentityPlatform::ThreeDS
        || !matches!(
            report.format,
            IdentityImageFormat::ThreeDsCci | IdentityImageFormat::ThreeDsCia
        )
    {
        return;
    }
    ui.group(|ui| {
        ui.heading("Nintendo 3DS retail identity");
        let value = |kind| report.verified_value(kind).unwrap_or("Not available");
        ui.label(format!("Title ID: {}", value(IdentityKind::ThreeDsTitleId)));
        ui.label(format!("Product code: {}", value(IdentityKind::ThreeDsProductCode)));
        ui.label(format!("Classification: {}", value(IdentityKind::ThreeDsClassification)));
        let encryption = value(IdentityKind::ThreeDsEncryption);
        ui.label(format!("Encryption: {encryption}"));
        if encryption == "encrypted" {
            ui.label("This retail image is encrypted. EmuWiz reports its readable metadata but does not decrypt content or provide keys.");
        }
        if report.format == IdentityImageFormat::ThreeDsCia {
            ui.label("CIA is an installable package; EmuWiz does not claim direct file launch for it.");
        } else {
            ui.label("Retail NCSD identity is recognised, but the current safe Azahar launch adapter supports .3dsx homebrew only.");
        }
        ui.label("Region data is not reported unless it is available without decrypting protected content.");
    });
}

fn source_type_label(source: &SourceFolderView) -> &'static str {
    let _ = source;
    "Game folder"
}

fn source_availability_detail(source: &SourceFolderView) -> String {
    match source.availability {
        SourceAvailability::Available => "The folder is available to EmuWiz.".into(),
        SourceAvailability::Disabled => "This source is excluded until you enable it.".into(),
        SourceAvailability::Unavailable => "The configured path could not be found.".into(),
        SourceAvailability::PermissionDenied => "The path exists but cannot be read.".into(),
        SourceAvailability::ScanFailed => "The last scan failed; review the warning below.".into(),
    }
}

/// Shown instead of "Not scanned yet" when the saved scan history is simply
/// not loaded (the library snapshot is still loading or unavailable), so a
/// source with years of scan history never reads as never scanned.
const SCAN_HISTORY_NOT_LOADED: &str = "Saved scan history not loaded yet";

/// Whether the saved scan records behind the overview's folder card are there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderRecords {
    Read,
    Loading,
    Unreadable,
}

fn folder_records(read: bool, unavailable: bool) -> FolderRecords {
    if read {
        FolderRecords::Read
    } else if unavailable {
        FolderRecords::Unreadable
    } else {
        FolderRecords::Loading
    }
}

/// What the folder card says while no folder is known to be up to date. Only
/// records that were read may say a folder was never scanned.
fn not_checked_reason(records: FolderRecords, folders: usize) -> String {
    match records {
        FolderRecords::Read => format!(
            "{folders} configured folder(s) are available; at least one has not been scanned yet or needs a new scan. Open them to see which."
        ),
        FolderRecords::Loading => {
            format!(
                "Checking your {folders} configured folder(s)… Still loading their saved scan records."
            )
        }
        FolderRecords::Unreadable => format!(
            "{folders} configured folder(s) are available. Their saved scan records could not be read just now, so EmuWiz cannot say here when they were last scanned."
        ),
    }
}

/// Said when ES-DE has no game lists here. It is about ES-DE only: pictures
/// in folders beside the games are found game by game and are not counted on
/// this card, so it must not say there are none.
const NO_ES_DE_LISTS: &str = "No ES-DE game lists were found on this computer. Pictures kept in folders beside your games (covers, screenshots) are still used where they are; they are not counted here. Missing artwork can be filled from ScreenScraper or RomM when set up.";

/// What the local artwork card says about ES-DE's game lists. The figure is
/// games listed there, not pictures, and says so.
fn es_de_lists_reason(games: usize, lists: usize) -> String {
    format!(
        "ES-DE: {games} games read from {lists} game list(s), and their pictures reused. This is not a count of pictures, and pictures kept in folders beside your games are not counted here. Missing artwork can be filled from ScreenScraper or RomM when set up."
    )
}

/// The history is known when the library snapshot loaded (a configured source
/// with no row then truly has never been scanned) or when the record itself
/// carries history. Only a bare configured path with no snapshot is unknown.
fn scan_history_loaded(source: &SourceFolderView, catalogue_available: bool) -> bool {
    catalogue_available
        || source.id.is_some()
        || source.last_scan_status.is_some()
        || source.last_scan_at.is_some()
}

fn source_scan_label(status: Option<SourceScanStatus>) -> &'static str {
    match status {
        None => "Not scanned yet",
        Some(SourceScanStatus::Success) => "Completed",
        Some(SourceScanStatus::Failed) => "Failed",
    }
}

fn remote_availability_label(availability: RemoteSourceAvailability) -> &'static str {
    match availability {
        RemoteSourceAvailability::Available => "Available",
        RemoteSourceAvailability::AvailableSlow => "Slow",
        RemoteSourceAvailability::Unavailable => "Unavailable upstream",
        RemoteSourceAvailability::StaleMetadata => "Needs reacquisition",
        RemoteSourceAvailability::Timeout => "Timed out",
        RemoteSourceAvailability::Partial => "Partial",
        RemoteSourceAvailability::Unknown => "Unknown",
    }
}

fn remote_availability_tone(
    availability: RemoteSourceAvailability,
) -> crate::ui::components::StatusTone {
    match availability {
        RemoteSourceAvailability::Available => crate::ui::components::StatusTone::Success,
        RemoteSourceAvailability::AvailableSlow | RemoteSourceAvailability::Partial => {
            crate::ui::components::StatusTone::Warning
        }
        RemoteSourceAvailability::Unavailable
        | RemoteSourceAvailability::StaleMetadata
        | RemoteSourceAvailability::Timeout => crate::ui::components::StatusTone::Blocked,
        RemoteSourceAvailability::Unknown => crate::ui::components::StatusTone::Pending,
    }
}

fn remote_availability_detail(result: &RemoteSourceProbeResult) -> &'static str {
    match result.availability {
        RemoteSourceAvailability::Available => "The source responded to a bounded read.",
        RemoteSourceAvailability::AvailableSlow => {
            "The source responded, but the bounded read was slow."
        }
        RemoteSourceAvailability::StaleMetadata => {
            "The remote entry still exists, but its backing data is currently unavailable."
        }
        RemoteSourceAvailability::Unavailable => {
            "The source is unavailable right now; it may need reconnection or reacquisition."
        }
        RemoteSourceAvailability::Timeout => {
            "The source did not respond within the bounded probe time."
        }
        RemoteSourceAvailability::Partial => "Only partial source information was available.",
        RemoteSourceAvailability::Unknown => "The source health could not be determined safely.",
    }
}

fn discovery_container_label(container: &archivefs_core::ingestion::ContainerKind) -> &'static str {
    match container {
        archivefs_core::ingestion::ContainerKind::Archive(_) => "Archive",
        archivefs_core::ingestion::ContainerKind::Folder(_) => "Game folder",
        archivefs_core::ingestion::ContainerKind::DirectFile => "File",
    }
}

/// Whether the Launch page leads on to Review identity: only when launch
/// planning stopped because the game's identity is unresolved or conflicting.
pub(super) fn offers_review_identity(input: &launch_readiness_page::LaunchReadinessInput) -> bool {
    matches!(
        input,
        launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
            launch_readiness_page::IdentityUnknownReason::SystemNotChosen
                | launch_readiness_page::IdentityUnknownReason::NotConfirmed
                | launch_readiness_page::IdentityUnknownReason::FolderOnly(_)
                | launch_readiness_page::IdentityUnknownReason::FolderOnlyNoRoute(_)
                | launch_readiness_page::IdentityUnknownReason::NotLookedAt { .. }
                | launch_readiness_page::IdentityUnknownReason::SystemUnknown
                | launch_readiness_page::IdentityUnknownReason::MediaConflict { .. },
        ) | launch_readiness_page::LaunchReadinessInput::DiscFilesUnresolved(_)
            | launch_readiness_page::LaunchReadinessInput::IdentityConflicting
    )
}

pub(super) const REVIEW_IDENTITY: &str = "Review identity";
pub(super) const CHANGE_SYSTEM_PERMANENTLY: &str = "Change system permanently…";
pub(super) const TRY_ANYWAY: &str = "Try anyway (this launch only)";
pub(super) const REMEMBER_LAUNCH_CHOICE: &str = "Remember this launch choice";
pub(super) const FORGET_LAUNCH_CHOICE: &str = "Forget this launch choice";

/// Shown before a try of an archive EmuWiz cannot unpack as one cartridge.
pub(super) const ARCHIVE_TRY_NOTE: &str = "This archive is not a single cartridge EmuWiz can unpack, and EmuWiz cannot open other archives for launch from here yet. A try is likely to stop at \"No runnable game file\"; extracting the game first works today. The file itself is not the problem.";

/// Saves (`Some`) or forgets (`None`) the person's remembered launch system
/// for `path` as it is now. Never touches the library or identity.
fn save_remembered_launch_choice(path: &Path, system: Option<&'static str>) -> Result<(), String> {
    use archivefs_core::launch::remembered_launch_system as remembered;
    let store = remembered::default_remembered_launch_systems_path()?;
    match system {
        Some(system) => {
            if !crate::emulator_setup::unverified_media::remembering_allowed(path, system) {
                return Err(format!(
                    "This launch choice cannot be remembered: the folder suggests another system, so {} can only be tried once for this file.",
                    archivefs_core::platform::display_name_for(system)
                ));
            }
            let entry = remembered::RememberedLaunchSystem::for_current_file(path, system)
                .ok_or_else(|| {
                    "This launch choice cannot be remembered: the game file could not be read."
                        .to_string()
                })?;
            remembered::remember_launch_system_at(&store, &entry)
        }
        None => remembered::forget_launch_system_at(&store, path),
    }
    .map_err(|error| format!("The launch choice was not saved: {error}"))
}

/// What this file is remembered to start as, with the button that forgets it
/// and brings the question back. True when the button was pressed.
fn remembered_launch_choice_row(ui: &mut egui::Ui, path: &Path) -> bool {
    let Some(system) =
        archivefs_core::launch::remembered_launch_system::remembered_launch_system(path)
    else {
        return false;
    };
    ui.label(format!(
        "Remembered launch choice: this file starts as {} while it is unchanged. This is your choice, not game identification.",
        archivefs_core::platform::display_name_for(system)
    ));
    ui.button(FORGET_LAUNCH_CHOICE).clicked()
}

/// The Launch page's identity button and the sentence above it, per reason.
/// Unsupported archives have no identity screen to go to, so they offer only
/// the readiness retry plus the plain instruction.
pub(super) fn identity_next_step(
    input: &launch_readiness_page::LaunchReadinessInput,
) -> (&'static str, &'static str) {
    use launch_readiness_page::{IdentityUnknownReason as Reason, LaunchReadinessInput as Input};
    match input {
        Input::IdentityUnknown(Reason::SystemNotChosen) => (
            "Choose system",
            "Next step: Choose system sets the system for this game after you review its confirmation. Without a system EmuWiz cannot pick an emulator.",
        ),
        Input::IdentityUnknown(
            Reason::FolderOnly(_)
            | Reason::FolderOnlyNoRoute(_)
            | Reason::NotLookedAt { .. }
            | Reason::SystemUnknown,
        ) => (
            CHANGE_SYSTEM_PERMANENTLY,
            "Or change the system permanently: Review identity saves your choice for this game. It then outranks later automatic detection until you choose \"Use the detected system again\".",
        ),
        Input::IdentityUnknown(Reason::MediaConflict { .. }) => (
            REVIEW_IDENTITY,
            "Next step: the file's own header names another system. Review identity lets you change the system to match the file.",
        ),
        Input::IdentityUnknown(Reason::NotConfirmed) => (
            "Verify identity",
            "Next step: Verify identity shows what EmuWiz found for this game and what you can do about it.",
        ),
        _ => (REVIEW_IDENTITY, UNVERIFIED_LAUNCH_NEXT_STEP),
    }
}

/// True when identity is unknown for a reason with no identity screen
/// (no identity check for the system, unsupported file format, Amiga HDF/IPF):
/// only a readiness recheck applies.
pub(super) fn has_no_identity_route(input: &launch_readiness_page::LaunchReadinessInput) -> bool {
    matches!(
        input,
        launch_readiness_page::LaunchReadinessInput::IdentityUnknown(reason)
            if !reason.has_identity_screen()
                && *reason != launch_readiness_page::IdentityUnknownReason::UnsupportedArchive
    )
}

/// True when the identity problem is an archive format with no identity route.
pub(super) fn is_unsupported_archive(input: &launch_readiness_page::LaunchReadinessInput) -> bool {
    matches!(
        input,
        launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
            launch_readiness_page::IdentityUnknownReason::UnsupportedArchive
        )
    )
}
/// Shown with Review identity when Play cannot plan a launch yet.
pub(super) const UNVERIFIED_LAUNCH_NEXT_STEP: &str = "Next step: Review identity shows why this game is not verified yet and what you can do about it.";

/// The Launch page's scroller: the shared page-content scroller that brings a
/// control into view when keyboard focus reaches it (see `simple_shell`).
///
/// It scrolls in the height the page has left. In a small window (1100x720
/// with the "How do you play this game?" box above it) that was a one-row
/// strip (#753 acceptance), so it is never given less than
/// [`LAUNCH_LIST_MIN_HEIGHT`]: the page around it scrolls to reach the rest.
pub(super) fn launch_scroll<R>(
    ui: &mut egui::Ui,
    game_id: i64,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let scroller = |ui: &mut egui::Ui| {
        super::simple_shell::show_focus_reveal_scroll_entering(
            ui,
            ("v2_native_launch", game_id),
            [true, true],
            content,
        )
    };
    if ui.available_height() >= LAUNCH_LIST_MIN_HEIGHT {
        return scroller(ui);
    }
    ui.allocate_ui(
        egui::vec2(ui.available_width(), LAUNCH_LIST_MIN_HEIGHT),
        scroller,
    )
    .inner
}

/// The least height the Launch page's readiness list is shown in: enough for
/// a status row, its explanation and a button without scrolling inside it.
pub(super) const LAUNCH_LIST_MIN_HEIGHT: f32 = 320.0;

/// What the game page already knows about this entry before readiness runs.
#[derive(Clone, Copy, Default)]
pub(super) struct SavedFileFacts {
    pub catalogue_verified: bool,
    /// Game Details' unconfirmed DAT identity for the card's identity line
    /// (pending, not confirmed, or re-check needed); `None` otherwise.
    pub dat_identity: Option<launch_readiness_summary::IdentitySummary>,
    /// Game Details' identity wording (`detail_identity::identity_wording`),
    /// shown on the card's identity line in place of the launch projection's.
    pub identity_label: Option<&'static str>,
    pub file_missing: bool,
}

/// A held "why won't it start" answer and the launch input it came from.
struct WhyHeld {
    game: i64,
    input: std::rc::Rc<launch_readiness_page::LaunchReadinessInput>,
    answer: Option<crate::why_wont_start::WhyWontStart>,
}

/// What the shown game's launch card says about which candidate Play starts.
pub(super) enum PlaySource {
    /// The launch check has not been drawn or has not finished.
    Waiting,
    /// Only a tie between cores or copies of one kind: Play will ask.
    WillAsk,
    /// A kind of game the shared installation answer does not cover.
    NotCovered,
    /// The card says Play does not start this game now (nothing installed,
    /// everything blocked, a chosen emulator gone, a choice to make, the
    /// source unreachable...). Its own words and action, never an emulator.
    Card {
        headline: String,
        explanation: String,
        action: Option<launch_readiness_summary::ReadinessAction>,
    },
    /// The card offers Play with this candidate. `stamp` moves when the
    /// emulator environment or its choices do, so an old answer is not kept.
    Candidate {
        candidate: Box<archivefs_core::launch::LaunchCandidate>,
        stamp: Option<u64>,
    },
}

/// The pure part of [`NativeWorkflows::play_source`]: an emulator is named
/// only when the card is Ready (or Ready with warnings) and offers Play;
/// otherwise the card's own words and action are repeated.
pub(super) fn play_source_from(
    summary: &launch_readiness_summary::GameReadinessSummary,
    input: &launch_readiness_page::LaunchReadinessInput,
    stamp: Option<u64>,
) -> PlaySource {
    use launch_readiness_summary::{ReadinessAction, ReadinessPresentationState as State};
    let playable = matches!(summary.status, State::Ready | State::ReadyWithWarnings)
        && summary.primary_action == Some(ReadinessAction::Play);
    if !playable {
        return match summary.status {
            State::Checking => PlaySource::Waiting,
            _ => PlaySource::Card {
                headline: summary.headline.clone(),
                explanation: summary.explanation.clone(),
                action: summary.primary_action,
            },
        };
    }
    match input {
        launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
        | launch_readiness_page::LaunchReadinessInput::RetroArchNotScanned => PlaySource::Waiting,
        launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } => {
            let candidate = launch_readiness_summary::selected_candidate(plan)
                .or_else(|| plan.candidates.first());
            match candidate {
                Some(candidate)
                    if candidate.warnings.iter().any(|w| {
                        w.kind == archivefs_core::launch::LaunchWarningKind::MultipleEligibleProfiles
                    }) =>
                {
                    PlaySource::WillAsk
                }
                Some(candidate) => PlaySource::Candidate {
                    candidate: Box::new(candidate.clone()),
                    stamp,
                },
                None => PlaySource::NotCovered,
            }
        }
        _ => PlaySource::NotCovered,
    }
}

/// The catalogues the status asks a system for, with the systems they name.
/// `None` before catalogues and games are counted.
fn needs_system(
    status: &archivefs_core::dat::workflow_status::WorkflowStatus,
) -> Option<BTreeMap<String, Vec<String>>> {
    (status.catalogues.is_some() && status.games.is_some()).then(|| {
        let choices = status.systems_to_choose();
        let ids = choices.iter();
        ids.map(|one| (one.id.clone(), one.systems.clone()))
            .collect()
    })
}

impl NativeWorkflows {
    /// For half a minute after Cancel at the save question, the line the
    /// status bar shows on whatever page the person is on.
    pub(super) fn cancelled_note(&self) -> Option<&'static str> {
        self.choice_cancelled
            .filter(|(_, at)| at.elapsed() < CANCELLED_NOTE_FOR)
            .map(|_| "Nothing was started: you cancelled at the save question. Your saves are unchanged.")
    }

    /// After [`Self::note_catalogue_row`]: what this game's current verified
    /// catalogue match says its system is, when `verified` (the caller's own
    /// current answer) holds. Read for launch only; nothing is saved.
    pub(super) fn note_verified_system(&mut self, game: &super::library::Game, verified: bool) {
        self.app.catalogued_verified_system = game
            .verified_system
            .clone()
            .filter(|_| verified && game.dat_exact.is_some() && !game.dat_proof_invalidated)
            .map(|system| (game.archive.absolute_path.clone(), system));
        self.app.catalogued_proof_pending = false;
    }

    /// Game Details' own answer about `game`'s saved match. While the page is
    /// still confirming it, whether the system is verified is not known yet,
    /// which is not the same as "no". One it confirmed before, for the same
    /// saved match of the same unchanged file, is not awaited again.
    pub(super) fn note_detail_identity(
        &mut self,
        game: &super::library::Game,
        identity: Option<&super::detail_identity::DetailIdentity>,
    ) {
        let id = game.archive.id;
        let checking = matches!(
            identity,
            Some(super::detail_identity::DetailIdentity::Checking)
        );
        let verified = identity.is_some_and(|identity| identity.is_verified());
        self.note_verified_system(game, checking || verified);
        if checking {
            self.app.catalogued_proof_pending =
                self.confirmed_matches.get(&id) != game.verified_system.as_ref();
        } else if let Some(system) = game.verified_system.as_ref().filter(|_| verified) {
            if self.confirmed_matches.get(&id) != Some(system) {
                self.confirmed_matches.insert(id, system.clone());
            }
        } else {
            self.confirmed_matches.remove(&id);
        }
    }

    /// Whether the PS3 package box is about this file: a package listed
    /// under the PS3 (or nothing yet) that is not one of the PSP or Vita.
    fn is_ps3_package(&self, path: &Path) -> bool {
        use crate::emulator_setup::media_checks::{self, Checked};
        use launch_readiness_summary::known_unplayable::KnownUnplayable;
        crate::launch_readiness_page::ps3_package::is_package(path)
            && self
                .filed_system(path)
                .is_none_or(|system| system.eq_ignore_ascii_case("PS3"))
            && match media_checks::unplayable(path) {
                Checked::Known(kind) => kind != Some(KnownUnplayable::PspVitaPackage),
                // Not shown before the file has answered; a box already
                // open for it stays (it may be following an install).
                Checked::Checking => self.app.emulator_readiness.ps3_package.is_about(path),
                Checked::Failed(_) => true,
            }
    }

    /// The system the library lists `path` under, as last handed over.
    fn filed_system(&self, path: &Path) -> Option<&str> {
        self.app
            .catalogued_platform_hint
            .as_ref()
            .filter(|(filed, _)| filed == path)
            .map(|(_, system)| system.as_str())
    }

    /// Hand the page's own catalogue row to the launch planner (see
    /// `ArchiveFsApp::catalogued_scummvm_folder`).
    pub(super) fn note_catalogue_row(&mut self, archive: &archivefs_core::PersistedArchive) {
        let scummvm = archive.archive_kind == "scummvm_directory";
        self.app.catalogued_scummvm_folder = scummvm.then(|| archive.clone());
        let platform_hint = archive.platform.as_deref().map(|platform| {
            let path = &archive.absolute_path;
            let starts = archivefs_core::amiga_game_readiness::system_that_starts(platform, path);
            (path.clone(), starts.to_owned())
        });
        let platform_source = archive
            .platform_source
            .clone()
            .map(|source| (archive.absolute_path.clone(), source));
        // A cached identity was gathered under the earlier catalogue hint.
        // A changed or withdrawn choice must revoke that authority before
        // this same path can supply a launch key again.
        if self.selected.as_deref() == Some(archive.absolute_path.as_path())
            && (self.app.catalogued_platform_hint != platform_hint
                || self.app.catalogued_platform_source != platform_source)
        {
            self.app.cancel_selected_evidence_work();
            self.app.selected_evidence_ui.selected_evidence_generation += 1;
            self.app.selected_evidence_ui.selected_evidence =
                selected_evidence_page::SelectedEvidenceState::Idle;
            self.app.selected_evidence_ui.selected_evidence_enrichment =
                crate::SelectedEvidenceEnrichmentState::Idle;
            self.app.launch_standalone.clear_cue_review();
        }
        self.app.catalogued_platform_hint = platform_hint;
        self.app.catalogued_platform_source = platform_source;
        // Only [`Self::note_verified_system`] states one, for this row alone.
        self.app.catalogued_verified_system = None;
        self.app.catalogued_proof_pending = false;
        self.app.catalogued_row_health = Some((
            archive.absolute_path.clone(),
            archive.last_known_health.clone(),
        ));
        // ScummVM folders have their own branch above; only rows that are
        // never mounted and not missing qualify.
        self.app.catalogued_loose_content =
            archivefs_core::ArchiveKind::from_storage(&archive.archive_kind)
                .filter(|kind| {
                    !kind.is_mount_input()
                        && *kind != archivefs_core::ArchiveKind::ScummVmDirectory
                        && archive.last_verified_missing_at.is_none()
                })
                .map(|kind| (archive.absolute_path.clone(), kind));
    }

    pub(super) fn retroarch_bezel_scope(&self) -> Option<(PathBuf, PathBuf, Option<String>)> {
        let RetroArchProfilesState::Ready(discovery) =
            &self.app.emulator_readiness.retroarch_profiles
        else {
            return None;
        };
        let mut profiles = discovery.environment.profiles.iter().filter(|profile| {
            profile.config_file.path.display.starts_with('/')
                && !profile.config_file.path.lossy
                && profile.config_file.probe
                    == archivefs_core::emulator_environment::FsProbe::PresentFile
        });
        let profile = profiles.next()?;
        if profiles.next().is_some() {
            return None;
        }
        let overlay = profile
            .paths
            .iter()
            .find(|path| path.purpose == PathPurpose::Overlays)?
            .resolved_path
            .as_ref()?;
        if overlay.lossy {
            return None;
        }
        let core = (profile.cores.len() == 1).then(|| profile.cores[0].core_stem.clone());
        Some((
            PathBuf::from(profile.config_file.path.display.clone()),
            PathBuf::from(overlay.display.clone()),
            core,
        ))
    }

    pub(super) fn new(context: egui::Context) -> Self {
        crate::emulator_setup::zx_snapshot::poll(&context);
        crate::emulator_setup::archive_member::poll(&context);
        crate::emulator_setup::dosbox_folder::poll(&context);
        crate::emulator_setup::media_checks::poll(&context);
        #[cfg(not(test))]
        let mut app = ArchiveFsApp::new_without_initial_load(context.clone());
        #[cfg(test)]
        let mut app = crate::tests::app_for_operation_tests();
        // These are full v2 task pages, not the old shell's simplified
        // navigation mode. Keep the shared workflow widgets and all of their
        // safe actions visible without rendering the legacy chrome.
        app.ui_mode = crate::GuiMode::AdvancedView;
        // The embedded coordinator applies the legacy shell theme while it is
        // constructed. Restore v2's typography immediately; the shared page
        // widgets themselves remain theme-independent.
        super::readable_style(&context);
        Self {
            app,
            lookup_online_requested: false,
            library_reload_requested: false,
            scan_run_seen: None,
            folder_confirm_requested: None,
            folder_review_requested: false,
            folder_question_off: Default::default(),
            mixed_folders: Default::default(),
            romm_title_setting: None,
            romm_title_setting_error: None,
            romm_title_token_draft: None,
            interrupted_installs: Default::default(),
            native_romm: native_romm::State::default(),
            steamgriddb_panel: Default::default(),
            igdb_panel: Default::default(),
            catch_up_panel: Default::default(),
            thegamesdb_panel: Default::default(),
            provider_order: Default::default(),
            selected: None,
            catalogue_identity_report: None,
            selected_game: None,
            readiness_job: None,
            setup_job: None,
            launch_job: None,
            launch_tracking_reported: false,
            launch_game_at_start: None,
            launch_played: None,
            launches_finished: 0,
            launch_was_active: false,
            #[cfg(test)]
            offer_play_for_test: None,
            #[cfg(test)]
            launch_panel_enabled: None,
            #[cfg(test)]
            launch_test_button: false,
            #[cfg(test)]
            test_launches: 0,
            #[cfg(test)]
            test_launch_id: None,
            #[cfg(test)]
            shown_input_for_test: None,
            launch_kind: None,
            session_tracking: Default::default(),
            launch_sequence_mark: archivefs_core::launch::process_log::next_sequence(),
            launch_attempts: Default::default(),
            launch_refusal_new: false,
            shown_readiness: None,
            pending_play: None,
            zip_play: None,
            setup_for_game: None,
            recover_game: None,
            pending_on_card: false,
            play_asked: None,
            play_shown_firmware: None,
            waiting_for_bios: false,
            save_check: None,
            save_choice: None,
            disc_check: None,
            disc_choice: None,
            play_check_failed: None,
            disc_play_refused: None,
            disc_play_once: None,
            choice_cancelled: None,
            copies_changed: None,
            plain_next: false,
            installed: None,
            play_once_for: None,
            card_play_refused: None,
            saved_source_history: SavedSourceHistory::default(),
            route_truth: Default::default(),
            source_check: Default::default(),
            confirmed_matches: Default::default(),
            reload_when_open: None,
            waiting_for_source: false,
            waiting_for_arcade_check: false,
            rechecking_arcade: false,
            source_refused: false,
            launch_input_memo: Default::default(),
            why_held: Default::default(),
            context: context.clone(),
            environment_heavy: Default::default(),
            source_job: None,
            cheat_catalogues: Default::default(),
            provider_job: None,
            metadata_job: None,
            dat_job: None,
            dat_identity_seen: 0,
            dat_identity_reload: false,
            dat_verification_seen: 0,
            disc_recheck_job: None,
            status_ui: Default::default(),
            disc_recheck_message: None,
            platform_check_applied: None,
            cheat_job: None,
            source_library_reload: false,
            artwork_reload: false,
            sources_discovery: false,
            collection: native_collection::State::default(),
            dat_name_review: Default::default(),
            tosec_inventory: Default::default(),
            firmware_guidance: Default::default(),
            scummvm_trainer: Default::default(),
            remote_probe_results: BTreeMap::new(),
            remote_probe_jobs: BTreeMap::new(),
        }
    }

    /// Whether a new Sources-page action may start: the native app's one-writer
    /// rule, which includes the Blue writer flag (S06-04), so the rebind dialog
    /// and every other caller are gated by the same answer.
    pub(super) fn source_action_available(&self) -> bool {
        self.app.source_action_available()
    }

    /// A game or library work is running: scheduled maintenance waits.
    pub(super) fn maintenance_hold_off(&self) -> bool {
        self.launch_active() || !self.app.database_writers_idle()
    }

    pub(super) fn poll(&mut self, context: &egui::Context, activity: &mut Activity) {
        self.show_save_choice(context);
        self.show_disc_choice(context);
        crate::ratarmount_install::show(context);
        if crate::ratarmount_install::take_installed() {
            self.recheck_readiness_in_place(context);
        }
        self.scummvm_trainer.poll();
        self.poll_texture_jobs(context);
        self.poll_cheat_catalogues(context);
        if self.native_romm.is_open()
            && self.app.romm_ui.config_draft.is_some()
            && context.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowLeft))
        {
            self.app.close_romm_configuration();
        }
        self.native_romm.poll(context, activity);
        app_polling::poll_and_reconcile(&mut self.app, context);
        self.poll_discovery_import_undo(context);
        crate::pcsx2_page::poll_save_vault(context);
        self.poll_native_repairs(context);
        let emulator_running = self.app.launch_dolphin.is_active()
            || self.app.launch_pcsx2.is_active()
            || self.app.launch_standalone.is_active();
        self.app
            .emulator_readiness
            .emulator_inventory_page
            .sync_blue(emulator_running);

        self.app.launch_standalone.show_disc_progress(context);
        if self.a_game_is_starting() {
            show_wait_for_archive(context);
        }
        // A launch pressed on a card since the last frame is noted before its
        // answer is taken: a refusal is often there already, and one never
        // seen running would be lost, as if Play had done nothing.
        if self.launch_active() && !self.launch_was_active {
            self.observe_launch_activity(activity);
        }
        let changed = self.app.launch_retroarch.poll()
            | self.app.launch_dolphin.poll()
            | self.app.launch_pcsx2.poll()
            | self.app.launch_standalone.poll()
            | self.app.launch_amiga_whdload.poll();
        let active = self.launch_active();
        if changed {
            context.request_repaint();
        } else if active {
            // Active covers the whole time a game is played: drawing at full
            // speed for that long takes processor time from the emulator.
            context.request_repaint_after(std::time::Duration::from_millis(100));
        } else if self.app.launch_retroarch.waiting_for_close().is_some() {
            // An ended launch still waiting for its RetroArch to close, or
            // still saving and putting its files away, is polled about once
            // a second, whatever page is open.
            context.request_repaint_after(std::time::Duration::from_secs(1));
        }
        self.observe_launch_activity(activity);
        self.observe_readiness_activity_now(activity);
        self.observe_source_activity(activity);
        self.observe_catalogue_activity(activity);
        self.poll_remote_source_probes(context);
        self.observe_provider_activity(activity);
        self.observe_metadata_activity(activity);
        self.poll_dat_activity(context, activity);
        self.poll_disc_recheck(context);
        self.observe_cheat_activity(activity);

        let checking_setup = self.app.doctor_repair.doctor_scan.is_running();
        if checking_setup && self.setup_job.is_none() {
            let job = activity.queue(
                "Checking emulator readiness",
                Route::Section(super::routes::Section::Emulators),
                false,
            );
            activity.not_library_work(job);
            activity.start(job);
            self.setup_job = Some(job);
        } else if !checking_setup && let Some(job) = self.setup_job.take() {
            activity.finish(job, "Emulator and firmware checks are ready.".into(), None);
        }
    }

    fn observe_launch_activity(&mut self, activity: &mut Activity) {
        let active = self.launch_active();
        if !active && !self.launch_was_active {
            // Noted while no launch is active: a launch can start its
            // process before this first sees it as active, and that process
            // must still be recognised as the launch's own.
            self.launch_sequence_mark = archivefs_core::launch::process_log::next_sequence();
        }
        if active && !self.launch_was_active {
            self.launch_kind = self.active_launch_kind();
            self.launch_game_at_start = self.selected_game;
            self.launch_played = self.selected.clone();
            self.launch_attempts.started();
            self.session_tracking.launch_began(
                self.launch_sequence_mark,
                self.launch_kind_emulator(),
                self.launch_session_game(),
            );
            let job = activity.queue("Launching game", self.selected_route(), false);
            activity.start(job);
            self.launch_job = Some(job);
            self.launch_tracking_reported = false;
        } else if !active
            && self.launch_was_active
            && let Some(job) = self.launch_job.take()
        {
            let error = self.launch_failure();
            let failure = error
                .clone()
                .map(|error| self.launch_failure_in_words(error));
            let marks = match self.launch_kind {
                Some(LaunchKind::RetroArch) => self.app.launch_retroarch.session_marks(),
                _ => None,
            };
            self.session_tracking.launch_finished(error.clone(), marks);
            super::kept_copies::session_ended(self.launch_played.take());
            self.launches_finished = self.launches_finished.wrapping_add(1);
            self.launch_refusal_new = failure.is_some();
            self.launch_attempts
                .finished(self.launch_game_at_start.take(), failure);
            activity.finish(
                job,
                if matches!(self.launch_kind, Some(LaunchKind::Standalone))
                    && let Some(words) = self.app.launch_standalone.failure_message()
                {
                    words.into()
                } else if matches!(self.launch_kind, Some(LaunchKind::Standalone))
                    && self.app.launch_standalone.was_cancelled()
                {
                    "Cancelled before the game started. Your ZIP was not changed.".into()
                } else if matches!(self.launch_kind, Some(LaunchKind::RetroArch))
                    && self.app.launch_retroarch.crash_words().is_some()
                {
                    // Not "finished": the emulator crashed (RetroArch's own
                    // output and how it ended are on the game's page).
                    "The emulator stopped unexpectedly. See the game's page for what happened."
                        .into()
                } else if matches!(self.launch_kind, Some(LaunchKind::Standalone))
                    && self.app.launch_standalone.stopped_early()
                {
                    "The emulator started, then stopped with an error. See the game's page for what happened."
                        .into()
                } else if error.is_some() {
                    "The game could not be launched safely.".into()
                } else {
                    "The emulator launch process finished.".into()
                },
                error,
            );
            self.launch_kind = None;
        }
        self.launch_was_active = active;
        self.observe_cheat_tracking(activity);
    }

    /// Owner 2026-12-03: Play with cheats tracking that applies but could not
    /// be verified needs attention in Activity, as soon as it is known (the
    /// game keeps running). Unsupported tracking is information only and is
    /// shown on Game Details, never as needing attention.
    fn observe_cheat_tracking(&mut self, activity: &mut Activity) {
        if self.launch_tracking_reported || !matches!(self.launch_kind, Some(LaunchKind::RetroArch))
        {
            return;
        }
        if let Some(note) = self.app.launch_retroarch.tracked_cheat_tracking_warning() {
            self.launch_tracking_reported = true;
            if note.attention {
                let job = activity.queue("Cheat tracking", self.selected_route(), false);
                activity.start(job);
                activity.finish(
                    job,
                    "Saves from this session are not recorded as made with cheats.".into(),
                    Some(note.text),
                );
            }
        }
    }

    /// How many launches have finished since EmuWiz started.
    pub(super) fn launches_finished(&self) -> u64 {
        self.launches_finished
    }

    /// Finishes the "Preparing launch" job from the input its caller is
    /// working with, so the page that queued the job and the check that ends
    /// it never disagree about whether the evidence has loaded.
    /// Settles a "Preparing launch" job from an input built now, never from
    /// the remembered one. The Launch page queues that job from a fresh
    /// build; settling it from an older answer lets the two disagree, and
    /// the job is then finished and queued again on every frame. Builds
    /// nothing unless such a job exists.
    fn observe_readiness_activity_now(&mut self, activity: &mut Activity) {
        if self.readiness_job.is_some() {
            let input = self.launch_input_to_show();
            self.observe_readiness_activity(activity, &input);
        }
    }

    fn observe_readiness_activity(
        &mut self,
        activity: &mut Activity,
        input: &launch_readiness_page::LaunchReadinessInput,
    ) {
        let Some(job) = self.readiness_job else {
            return;
        };
        if let Some(error) = self.readiness_error() {
            activity.finish(
                job,
                "EmuWiz couldn't finish checking this game for launch.".into(),
                Some(error),
            );
            self.readiness_job = None;
        } else if !matches!(
            input,
            launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
        ) {
            activity.finish(job, "Launch readiness is ready to review.".into(), None);
            self.readiness_job = None;
        }
    }

    pub(super) fn show_launch(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
        path: &Path,
        catalogue_identity_report: Option<&archivefs_core::game_identity::GameIdentityReport>,
        activity: &mut Activity,
    ) -> Option<Route> {
        self.selected_game = Some(game_id);
        let mut refusal_route = None;
        self.catalogue_identity_report = catalogue_identity_report.cloned();
        if self.selected.as_deref() != Some(path)
            && let Some(job) = self.readiness_job.take()
        {
            activity.finish(
                job,
                "Selection changed; the previous readiness result was discarded.".into(),
                None,
            );
        }
        self.select(path);
        // A "Try anyway" belongs to one file and one launch attempt: leaving
        // the game or starting a launch consumes it. Nothing was ever saved.
        if self
            .app
            .launch_system_trial
            .as_ref()
            .is_some_and(|(tried, _)| tried != path)
            || (self.launch_active() && self.app.launch_system_trial.is_some())
        {
            self.app.launch_system_trial = None;
        }
        if self
            .app
            .launch_remember_choice
            .as_deref()
            .is_some_and(|p| p != path)
        {
            self.app.launch_remember_choice = None;
        }
        if self
            .app
            .launch_remember_error
            .as_ref()
            .is_some_and(|(p, _)| p != path)
        {
            self.app.launch_remember_error = None;
        }
        self.app.launch_standalone.focus_dosbox_game(Some(path));
        self.app.emulator_readiness.flycast_gdi.show(ui, Some(path));
        self.app.emulator_readiness.vice.show(ui, Some(path));
        let ps3_package = self.is_ps3_package(path).then_some(path);
        self.app
            .emulator_readiness
            .ps3_package
            .show(ui, ps3_package);
        self.app
            .emulator_readiness
            .xroar_cassette
            .show(ui, Some(path));
        self.app
            .emulator_readiness
            .azahar_homebrew
            .show(ui, Some(path));
        self.app
            .emulator_readiness
            .vita3k_library
            .show(ui, Some(path));
        self.start_launch_readiness(ui.ctx());

        let input = self.launch_input_to_show();
        // A folder guess or no system at all: the person picks the system for
        // one try (or remembers it); see `unverified_media`.
        let folder_only = matches!(
            input,
            launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
                launch_readiness_page::IdentityUnknownReason::FolderOnly(_)
                    | launch_readiness_page::IdentityUnknownReason::NotLookedAt { .. }
                    | launch_readiness_page::IdentityUnknownReason::SystemUnknown
            )
        );
        let not_looked_at = matches!(
            input,
            launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
                launch_readiness_page::IdentityUnknownReason::NotLookedAt { .. }
            )
        );
        let trial_systems = if folder_only {
            let recorded = self
                .app
                .catalogued_platform_hint
                .as_ref()
                .filter(|(hinted, _)| hinted == path)
                .map(|(_, platform)| platform.as_str());
            let environment = match &self.app.emulator_readiness.retroarch_profiles {
                RetroArchProfilesState::Ready(discovery) => Some(&discovery.environment),
                _ => None,
            };
            let has_route = |system: &str| {
                crate::emulator_setup::beebjit::has_route(path, system)
                    || crate::emulator_setup::amiga_adf::has_route(path, system)
                    || environment.is_some_and(|environment| {
                        archivefs_core::launch::planning::retroarch_core_installed_for(
                            system,
                            environment,
                        )
                    })
            };
            // A disc started from its verified prepared copy is offered for
            // the one system it was prepared for, never for every system
            // that reads cue sheets.
            match crate::emulator_setup::prepared_media::for_game(path, recorded) {
                Some(copy) => crate::emulator_setup::unverified_media::trial_systems(
                    &copy.launch_path,
                    recorded,
                    &has_route,
                )
                .into_iter()
                .filter(|system| *system == copy.platform_id)
                .collect(),
                None => crate::emulator_setup::unverified_media::trial_systems(
                    path, recorded, &has_route,
                ),
            }
        } else {
            Vec::new()
        };
        let active_trial = self
            .app
            .launch_system_trial
            .as_ref()
            .filter(|(tried, _)| tried == path)
            .map(|(_, system)| *system);
        let mut trial_pick: Option<Option<&'static str>> = None;
        let mut remember_pick: Option<Option<&'static str>> = None;
        let readiness_error = self.readiness_error();
        if readiness_error.is_none()
            && matches!(
                input,
                launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
            )
            && self.readiness_job.is_none()
        {
            let job = activity.queue(
                "Preparing launch",
                Route::Task {
                    section: super::routes::Section::Launch,
                    game: game_id,
                },
                false,
            );
            activity.start(job);
            self.readiness_job = Some(job);
        }
        self.observe_readiness_activity(activity, &input);
        // A Play pressed while the plan was still loading waits, however long
        // the checks take, only while this game's Launch page stays on screen;
        // it can never fire on a later visit or for another game.
        self.pending_on_card = false;
        self.continue_pending_play(ui.ctx(), game_id);
        let play_waiting = self.play_pending() == Some(game_id);
        // The panel's launch buttons stay on with the last answer that the
        // storage was delivering: a press launches at once, and the launch's
        // own worker asks the storage first (bounded, off this thread) and
        // refuses with the reason if it has gone. Nothing is asked from an
        // open page.
        let source = self.launch_page_source(path);
        let mut recheck_source = false;

        let (recovery_route, retry_readiness) = launch_scroll(ui, game_id, |ui| {
            ui.label("Choose an emulator, review its readiness, then launch. EmuWiz will refuse unsafe or incomplete media.");
            show_three_ds_retail_identity(ui, self.catalogue_identity_report.as_ref());
            if play_waiting && self.play_waits_for_bios() {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(CHECKING_BIOS);
                });
            }
            if self.copies_changed == Some(game_id) {
                crate::ui::components::banner(
                    ui,
                    crate::emulator_setup::chosen_copy::COPIES_CHANGED,
                    "Nothing was saved. The card now shows the copies EmuWiz finds.",
                    crate::ui::components::StatusTone::Warning,
                );
            }
            if self.app.launch_retroarch.waiting_for_close().is_some() {
                crate::ui::components::banner(
                    ui,
                    "No other RetroArch game can be started yet",
                    &self.app.launch_retroarch.busy_hint(),
                    crate::ui::components::StatusTone::Warning,
                );
            }
            if self
                .choice_cancelled
                .is_some_and(|(game, _)| game == game_id)
            {
                crate::ui::components::banner(
                    ui,
                    "Nothing was started",
                    "You cancelled at the save question. Your saves are unchanged. Press Play to be asked again.",
                    crate::ui::components::StatusTone::Info,
                );
            }
            if let Some(selected) = self.selected.clone() {
                refusal_route = self.show_disc_play_refusal(ui, game_id, &selected);
            }
            if self.play_check_failed == Some(game_id) {
                crate::ui::components::banner(
                    ui,
                    "The BIOS check did not finish",
                    "The game was not started. Press Play to check again.",
                    crate::ui::components::StatusTone::Warning,
                );
            }
            if readiness_error.is_some() {
                crate::ui::components::banner(
                    ui,
                    "Launch readiness could not be checked",
                    "Your game was not changed. Retry when the file is available.",
                    crate::ui::components::StatusTone::Warning,
                );
            }
            let launch_active = self.launch_active();
            if launch_active {
                self.app.launch_standalone.show_cemu_lifecycle(ui);
                self.app.launch_standalone.show_mesen_lifecycle(ui);
                self.app.launch_retroarch.show_stop_control(ui);
            }
            match &source {
                LaunchPageSource::Open => {}
                LaunchPageSource::Checking => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        ui.label(CHECKING_SOURCE);
                    });
                }
                LaunchPageSource::Refused(result) => {
                    let (headline, explanation) =
                        launch_readiness_summary::source_availability::refusal(result.availability);
                    crate::ui::components::banner(
                        ui,
                        headline,
                        explanation,
                        crate::ui::components::StatusTone::Warning,
                    );
                    ui.label(result.detail.as_str());
                    recheck_source = ui
                        .add_enabled(!launch_active, egui::Button::new(CHECK_SOURCE_AGAIN))
                        .clicked();
                }
            }
            if matches!(
                input,
                launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
            ) && let Some(waiting) = crate::storage_gate::waiting_text(path)
            {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(waiting);
                });
            }
            let panel_enabled = !launch_active && source == LaunchPageSource::Open;
            #[cfg(test)]
            {
                self.launch_panel_enabled = Some(panel_enabled);
            }
            // A readable but invalid file produces unresolved evidence, not
            // a worker error. Let a repaired file use the same bounded retry.
            let retry_readiness = (readiness_error.is_some()
                || offers_review_identity(&input)
                || is_unsupported_archive(&input)
                || has_no_identity_route(&input))
                && ui
                    .add_enabled(!launch_active, egui::Button::new("Retry readiness check"))
                    .clicked();
            let panel = ui.add_enabled_ui(panel_enabled, |ui| {
                let action = launch_readiness_page::show_launch_readiness_panel(
                    ui,
                    &input,
                    &mut self.app.launch_retroarch,
                    &mut self.app.launch_dolphin,
                    &mut self.app.launch_pcsx2,
                    &mut self.app.launch_standalone,
                    &mut self.app.launch_amiga_whdload,
                    &self.app.emulator_readiness.launch_choices,
                );
                #[cfg(test)]
                if self.launch_test_button {
                    let button = ui.button(TEST_LAUNCH);
                    self.test_launch_id = Some(button.id);
                    if button.clicked() {
                        self.test_launches += 1;
                    }
                }
                action
            });
            let action = panel.inner;
            // An explicit emulator choice is saved (or held for once); the
            // next frame's readiness input is rebuilt from it.
            if let Some(launch_readiness_page::LaunchReadinessPageAction::LaunchChoice(choice)) =
                &action
            {
                self.app
                    .emulator_readiness
                    .launch_choices
                    .handle(choice.clone());
            }
            if launch_active {
                ui.label("A launch is already in progress. Wait for it to finish before starting another.");
            }
            // The controls note follows the emulator the page has selected
            // (an explicit choice first, then the reviewed PicoDrive card).
            if let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input
                && let Some(note) =
                    crate::emulator_setup::unverified_media::sega_pico_controls_note(plan)
            {
                ui.label(note);
            }
            // A game whose system needs no try still hears why its archive has
            // nothing to start.
            if let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input
                && let Some(note) =
                    crate::emulator_setup::unverified_media::archive_play_note(plan, path)
            {
                ui.label(note);
            }
            // Unverified identity is not a dead end: the one place a game's
            // identity is explained and finished is Review identity.
            if is_unsupported_archive(&input) {
                ui.label(
                    "Next step: this archive format is not supported for launch identity. Extract the game or use a supported format, then press Retry readiness check.",
                );
            }
            // A folder named for the recorded system: confirm it once for
            // every game in it instead of trying each game.
            if folder_only
                && !not_looked_at
                && let Some((_, recorded)) = self
                    .app
                    .catalogued_platform_hint
                    .as_ref()
                    .filter(|(hinted, _)| hinted == path)
                && let Some(system) = archivefs_core::canonical_platform_for_alias(recorded)
                && trial_systems.contains(&system)
                && let Some(folder) =
                    archivefs_core::confirmed_folders::suggested_folder(path, system)
                && !self.folder_question_off.contains(&folder)
                && !self.mixed_folders.contains(&folder)
            {
                let name = archivefs_core::platform::display_name_for(system);
                let folder_name = folder.file_name().map_or_else(
                    || folder.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                // The quickest way to plain Play for the whole folder, so it is
                // asked first, in plain words, before the one-game options.
                ui.separator();
                ui.strong(format!(
                    "Are all the games in \"{folder_name}\" for the {name}?"
                ));
                ui.label(
                    "Say yes once and the games in this folder that fit, and any added to it later, play with one click. Games that already have their own system from their content or your choice keep it. It is your choice, not identification, and you can change it any time under Detect Systems.",
                );
                if ui
                    .add(egui::Button::new(format!(
                        "Yes, they are all {name} games…"
                    )).fill(ui.visuals().selection.bg_fill))
                    .on_hover_text("Shows what confirming this folder would do before anything changes. Its games, and games added to it later, then play without asking. Your choice, not identification; you can undo it.")
                    .clicked()
                {
                    self.folder_confirm_requested = Some((folder.clone(), system.to_string()));
                }
                if ui
                    .button("Not now")
                    .on_hover_text("Stops asking about this folder. You can still confirm it any time under Detect Systems.")
                    .clicked()
                {
                    self.folder_question_off.insert(folder);
                }
                if ui
                    .button("Review several folders at once…")
                    .on_hover_text("Opens Detect Systems: every folder of games that is only guessed from its name, with how many games each holds and how many keep a different system. Tick the ones you want and confirm them together. Undo is there too.")
                    .clicked()
                {
                    self.folder_review_requested = true;
                }
                ui.separator();
            }
            if folder_only && !trial_systems.is_empty() {
                let why = if not_looked_at {
                    "EmuWiz does not know yet whether this game is still verified, so it will not start it by itself"
                } else {
                    "EmuWiz will not start this game on a folder guess alone"
                };
                ui.label(format!(
                    "{TRY_ANYWAY}: {why}. Pick a system to try it once; you will see a warning, nothing is saved, and later scans are unaffected."
                ));
                // A ZIP or 7z that is not one cartridge EmuWiz unpacks cannot
                // be opened for launch from here yet (archive mounting is the
                // separate ArchiveFS follow-up): say so before the try, so a
                // try that stops at "No runnable game file" is not a surprise.
                let archive = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("7z"));
                if archive
                    && !trial_systems.iter().any(|system| {
                        crate::emulator_setup::unverified_media::archive_member_fits(path, system)
                            == Some(true)
                            || crate::emulator_setup::media_checks::cartridge_may_fit(path, system)
                                != crate::emulator_setup::media_checks::Checked::Known(false)
                            || crate::emulator_setup::archive_member::is_bbc_disc(path, system)
                            || crate::emulator_setup::prepared_media::for_game(path, Some(system))
                                .is_some()
                    })
                {
                    ui.label(ARCHIVE_TRY_NOTE);
                }
                if trial_systems.len() > 1 {
                    ui.label(format!(
                        "EmuWiz cannot tell which system this file is for: {} systems with an installed emulator use this format and nothing in the file rules them out. A try may not start correctly.",
                        trial_systems.len()
                    ));
                }
                let folder_hint = crate::emulator_setup::unverified_media::folder_hint(path);
                if let Some(hint) = folder_hint {
                    let header_agrees = media_checks::system(path, hint)
                        == media_checks::Checked::Known(
                            archivefs_core::launch::unverified_media::MediaSystemEvidence::Agrees,
                        );
                    if trial_systems.contains(&hint) && header_agrees {
                        ui.label(format!(
                            "The file's own header says this is {a_hint} game, and the folder name agrees. EmuWiz has no system recorded for it yet, so try it as {hint}; only {hint} can be remembered for this file.", a_hint = archivefs_core::platform::with_article(hint)));
                    } else if trial_systems.contains(&hint) {
                        ui.label(format!(
                            "The folder name suggests {hint} (a hint only, not identification). Nothing in the file confirms it; try it as {hint} first. Another system may not run it, and only {hint} can be remembered for this file."
                        ));
                    } else {
                        ui.label(format!(
                            "The folder name suggests {hint} (a hint only, not identification). No installed emulator starts {hint} games, and the systems below may not run them. A try is one launch only; it cannot be remembered for this file."
                        ));
                    }
                    if self
                        .app
                        .launch_remember_choice
                        .as_deref()
                        .is_some_and(|_| !trial_systems.contains(&hint))
                    {
                        self.app.launch_remember_choice = None;
                    }
                }
                let mut remember = self.app.launch_remember_choice.as_deref() == Some(path);
                if folder_hint.is_none_or(|hint| trial_systems.contains(&hint))
                    && ui
                    .checkbox(&mut remember, REMEMBER_LAUNCH_CHOICE)
                    .on_hover_text("Saves the system you press next for this file only, so you are not asked again. It applies only while the file is unchanged, is not game identification, never changes the library's recorded system, and anything the file itself shows still wins. Launch safety checks still apply. You can forget it here or in Game Details later.")
                    .changed()
                {
                    self.app.launch_remember_choice = remember.then(|| path.to_path_buf());
                }
                ui.horizontal_wrapped(|ui| {
                    for system in &trial_systems {
                        // With remembering ticked, only systems that may be
                        // remembered for this file are offered.
                        if remember
                            && !crate::emulator_setup::unverified_media::remembering_allowed(
                                path, system,
                            )
                        {
                            continue;
                        }
                        let name = archivefs_core::platform::display_name_for(system);
                        let (label, hover) = if remember {
                            (
                                format!("Remember as {name}"),
                                "Saves this launch choice for this unchanged file. Your library, the game's recorded system and catalogue evidence do not change. Launch safety checks still apply.",
                            )
                        } else {
                            (
                                format!("Try once as {name}"),
                                "One launch attempt only. Your library, the game's recorded system and catalogue evidence do not change. Launch safety checks still apply.",
                            )
                        };
                        if ui.button(label).on_hover_text(hover).clicked() {
                            if remember {
                                remember_pick = Some(Some(*system));
                            } else {
                                trial_pick = Some(Some(*system));
                            }
                        }
                    }
                });
            }
            if remembered_launch_choice_row(ui, path) {
                remember_pick = Some(None);
            }
            if let Some((_, error)) = self
                .app
                .launch_remember_error
                .as_ref()
                .filter(|(p, _)| p == path)
            {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
            }
            if let Some(system) = active_trial {
                ui.label(format!(
                    "One-time try as {} is set for this game. It is used for the next launch only and is never saved.",
                    archivefs_core::platform::display_name_for(system)
                ));
                if ui.button("Cancel this try").clicked() {
                    trial_pick = Some(None);
                }
            }
            let review_identity = offers_review_identity(&input) && {
                let (button, note) = identity_next_step(&input);
                ui.label(note);
                ui.button(button).clicked()
            };
            (
                if review_identity {
                    Some(Route::ReviewIdentity(game_id))
                } else {
                    action.and_then(|action| Self::recovery_route(self.selected_game, action))
                },
                retry_readiness,
            )
        });
        if let Some(pick) = trial_pick {
            self.app.launch_system_trial = pick.map(|system| (path.to_path_buf(), system));
            self.recheck_readiness_in_place(ui.ctx());
        }
        if let Some(pick) = remember_pick {
            self.apply_remembered_launch_choice(ui.ctx(), path, pick);
        }
        if retry_readiness {
            self.recheck_readiness_in_place(ui.ctx());
        }
        if recheck_source {
            self.source_check.borrow_mut().forget();
        }
        self.observe_launch_activity(activity);
        refusal_route.or(recovery_route)
    }

    fn apply_remembered_launch_choice(
        &mut self,
        context: &egui::Context,
        path: &Path,
        pick: Option<&'static str>,
    ) {
        let result = save_remembered_launch_choice(path, pick);
        self.app.launch_remember_error = result.err().map(|error| (path.to_path_buf(), error));
        self.app.launch_remember_choice = None;
        self.recheck_readiness_in_place(context);
    }

    /// Render the compact Game Details projection over the same launch input
    /// used by the full Launch page. This owns no readiness facts and never
    /// launches directly; the primary action routes to the existing workflow.
    pub(super) fn show_readiness_summary(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
        path: &Path,
        catalogue_identity_report: Option<&archivefs_core::game_identity::GameIdentityReport>,
        saved: SavedFileFacts,
        activity: &mut Activity,
    ) -> Option<Route> {
        self.app.emulator_readiness.flycast_gdi.show(ui, Some(path));
        self.app.emulator_readiness.vice.show(ui, Some(path));
        let ps3_package = self.is_ps3_package(path).then_some(path);
        self.app
            .emulator_readiness
            .ps3_package
            .show(ui, ps3_package);
        self.app
            .emulator_readiness
            .xroar_cassette
            .show(ui, Some(path));
        self.app
            .emulator_readiness
            .azahar_homebrew
            .show(ui, Some(path));
        self.app
            .emulator_readiness
            .vita3k_library
            .show(ui, Some(path));
        let (mut summary, input) = self.readiness_projection(
            ui.ctx(),
            game_id,
            path,
            catalogue_identity_report,
            saved.catalogue_verified,
            true,
            activity,
        );
        if let Some(identity) = saved.dat_identity {
            launch_readiness_summary::note_dat_identity(&mut summary, identity);
        }
        if let Some(context) = self
            .app
            .emulator_readiness
            .vita3k_library
            .context(Some(path))
            && catalogue_identity_report.is_none_or(|r| {
                matches!(
                    r.platform,
                    archivefs_core::game_identity::IdentityPlatform::Other
                )
            })
        {
            launch_readiness_summary::note_vita3k_package(&mut summary, &context);
        }
        if saved.file_missing {
            launch_readiness_summary::note_file_missing(&mut summary);
        }
        // A disc Play refused before anything was unpacked says why on the
        // card it was pressed on, not only on the Launch page.
        let refusal_route = self.show_disc_play_refusal(ui, game_id, path);
        let action = launch_readiness_summary::show(ui, &summary, saved.identity_label);
        // A ready game's Play never opens the Launch page, so the remembered
        // choice can be taken back here too. Not while a game is starting.
        let launch_active = self.launch_active();
        let remembered =
            archivefs_core::launch::remembered_launch_system::remembered_launch_system(path)
                .is_some();
        if remembered
            && ui
                .add_enabled_ui(!launch_active, |ui| remembered_launch_choice_row(ui, path))
                .inner
        {
            self.apply_remembered_launch_choice(ui.ctx(), path, None);
        }
        if let Some((_, error)) = self
            .app
            .launch_remember_error
            .as_ref()
            .filter(|(p, _)| p == path)
        {
            ui.colored_label(ui.visuals().error_fg_color, error.as_str());
        }
        let unchanged = self
            .shown_readiness
            .as_ref()
            .is_some_and(|(id, shown, last)| *id == game_id && shown == path && *last == summary);
        if !unchanged {
            // The Game Doctor may already have drawn this frame from the old answer.
            ui.ctx().request_repaint();
            self.shown_readiness = Some((game_id, path.to_path_buf(), summary));
        }
        launch_readiness_page::show_dolphin_profile_guidance(ui, &input);
        self.show_game_firmware_guidance(ui, game_id, path, &input);
        if refusal_route.is_some() {
            return refusal_route;
        }
        self.readiness_action_route(ui.ctx(), action?, game_id)
    }

    /// What the launch card says Play does for the shown game, for Mr Wizzy's
    /// "Which emulator?" answer. Reads only held data (the card's own answer
    /// and the held launch input); the shared installation answer is worked
    /// out later on a worker. An emulator is named only when the card is
    /// Ready (or Ready with warnings) and offers Play.
    pub(super) fn play_source(&self, game_id: i64, path: &Path) -> PlaySource {
        if self.selected_game != Some(game_id) || self.selected.as_deref() != Some(path) {
            return PlaySource::Waiting;
        }
        // The current answer, not the last card drawn: the Library panel does
        // not record one, and a drive may have gone offline since.
        let Some(summary) = self.readiness_summary(game_id, path) else {
            return PlaySource::Waiting;
        };
        let input = self.shown_launch_input().input;
        play_source_from(
            &summary,
            &input,
            self.environment_signature(self.launch_input_memo.now()),
        )
    }

    /// "Why won't this game start?" for the selected game, as the card and
    /// Play see it. `None` when another game is selected, and also when Play
    /// can start the game. Worked out once per launch input: the answer is
    /// held against that input itself, so a change of identity evidence, choice
    /// or library is a new look, never an old answer.
    pub(super) fn why_wont_start_answer(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<crate::why_wont_start::WhyWontStart> {
        if self.selected_game != Some(game_id) || self.selected.as_deref() != Some(path) {
            return None;
        }
        let input = self.shown_launch_input().input;
        if let Some(held) = self.why_held.borrow().as_ref()
            && held.game == game_id
            && std::rc::Rc::ptr_eq(&held.input, &input)
        {
            return held.answer.clone();
        }
        let answer = super::ask_wizzy::why_wont_start_for(
            &crate::launch_readiness_page::gamer_play_action(&input),
        );
        *self.why_held.borrow_mut() = Some(WhyHeld {
            game: game_id,
            input,
            answer: answer.clone(),
        });
        answer
    }

    /// The Library's selected-game panel: the same projection as Game
    /// Details, reduced to what the compact card shows. Play stays the
    /// existing Launch route, so the launch preflight still decides; nothing
    /// here launches.
    ///
    /// Only the bounded fast pass runs from here: the whole-file checksum is
    /// left to Game Details and Launch, so a slow drive is never hashed just
    /// because a cover was clicked. An identity answer that still waits on
    /// that checksum is shown as not fully checked, never as a refusal.
    pub(super) fn compact_readiness(
        &mut self,
        context: &egui::Context,
        game_id: i64,
        path: &Path,
        catalogue_identity_report: Option<&archivefs_core::game_identity::GameIdentityReport>,
        catalogue_verified: bool,
        activity: &mut Activity,
    ) -> launch_readiness_summary::CompactReadiness {
        let (mut summary, _) = self.readiness_projection(
            context,
            game_id,
            path,
            catalogue_identity_report,
            catalogue_verified,
            false,
            activity,
        );
        if let Some(vita) = self
            .app
            .emulator_readiness
            .vita3k_library
            .context(Some(path))
            && catalogue_identity_report.is_none_or(|r| {
                matches!(
                    r.platform,
                    archivefs_core::game_identity::IdentityPlatform::Other
                )
            })
        {
            launch_readiness_summary::note_vita3k_package(&mut summary, &vita);
        }
        self.compact_of(&summary)
    }

    /// True when the current selected-evidence state (loading, ready or
    /// failed) already belongs to `path`, so it can be reused at once.
    /// Read-only view of the emulator readiness state, for background checks.
    pub(super) fn emulator_readiness(&self) -> &crate::EmulatorReadinessState {
        &self.app.emulator_readiness
    }

    /// Starts whichever of the scans a launch decision needs have not run yet.
    /// Whether the player's emulators are still being looked for.
    pub(super) fn look_for_emulators(&mut self, context: &egui::Context) -> bool {
        let ready = &self.app.emulator_readiness;
        let retroarch = matches!(ready.retroarch_profiles, RetroArchProfilesState::NotScanned);
        let dolphin = matches!(
            ready.dolphin_local_profiles,
            DolphinLocalProfilesState::NotScanned
        );
        let pcsx2 = matches!(
            ready.pcsx2_launch_profiles,
            Pcsx2LaunchProfilesState::NotScanned
        );
        let firmware = matches!(
            ready.pcsx2_firmware_evidence,
            Pcsx2FirmwareEvidenceState::NotLoaded
        );
        if retroarch {
            self.app.start_retroarch_profile_scan(context.clone());
        }
        if dolphin {
            self.app.start_dolphin_local_profile_scan(context.clone());
        }
        if pcsx2 {
            self.app.start_pcsx2_launch_profile_scan(context.clone());
        }
        if firmware {
            self.app.start_pcsx2_firmware_evidence_load(context.clone());
        }
        // A failed RetroArch search will not get better by waiting.
        !matches!(
            self.app.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::Error(_)
        )
    }

    pub(super) fn database_generation(&self) -> u64 {
        self.app.database_generation.0
    }

    /// Whether the foreground checker would plan this game with multi-disc
    /// set context (the same lookup it uses). Background checks have no such
    /// context, so they must not answer for these games.
    pub(super) fn has_multidisc_context(&self, path: &Path) -> bool {
        // No library snapshot: the set context cannot be known, so fail closed.
        self.app.database_state.snapshot().is_none_or(|snapshot| {
            let sets = crate::multidisc_launch_view::library_sets(
                snapshot,
                self.app.database_generation.0,
            );
            super::bg_readiness::in_disc_set(&sets, path, &snapshot.archives)
        })
    }

    pub(super) fn has_evidence_for(&self, path: &Path) -> bool {
        match &self.app.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Loading { path: current, .. }
            | selected_evidence_page::SelectedEvidenceState::Error { path: current, .. } => {
                current == path
            }
            selected_evidence_page::SelectedEvidenceState::Ready { report, .. } => {
                report.path == path
            }
            selected_evidence_page::SelectedEvidenceState::Idle => false,
        }
    }

    /// A new Library selection is still settling: stop a check that is still
    /// reading another game's file, so quick browsing never leaves work
    /// queued behind it. A finished result is kept; it is simply not shown.
    pub(super) fn release_other_selection(&mut self, path: &Path) {
        if let selected_evidence_page::SelectedEvidenceState::Loading { path: current, .. } =
            &self.app.selected_evidence_ui.selected_evidence
            && current != path
        {
            self.app.cancel_selected_evidence_work();
            self.app.selected_evidence_ui.selected_evidence =
                selected_evidence_page::SelectedEvidenceState::Idle;
        }
    }

    /// The selected file's whole-file checksum has not been computed yet and
    /// its identity could still depend on it.
    fn selected_checksum_pending(&self) -> bool {
        match &self.app.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Ready { report, .. } => {
                self.selected.as_deref() == Some(report.path.as_path())
                    && selected_evidence_page::needs_selected_evidence_enrichment(report)
            }
            _ => false,
        }
    }

    fn selected_checksum_running(&self) -> bool {
        matches!(
            &self.app.selected_evidence_ui.selected_evidence_enrichment,
            crate::selected_evidence_pipeline::SelectedEvidenceEnrichmentState::Loading { path, .. }
                if self.selected.as_ref() == Some(path)
        )
    }

    /// Select the game, start (or keep) its read-only readiness check, and
    /// project the current launch input. Owns no readiness facts. `checksum`
    /// also starts the deferred whole-file checksum pass.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn readiness_projection(
        &mut self,
        context: &egui::Context,
        game_id: i64,
        path: &Path,
        catalogue_identity_report: Option<&archivefs_core::game_identity::GameIdentityReport>,
        catalogue_verified: bool,
        checksum: bool,
        activity: &mut Activity,
    ) -> (
        launch_readiness_summary::GameReadinessSummary,
        std::rc::Rc<launch_readiness_page::LaunchReadinessInput>,
    ) {
        self.selected_game = Some(game_id);
        self.catalogue_identity_report = catalogue_identity_report.cloned();
        self.select(path);
        // The storage is asked first, off this thread. Until it has
        // answered that it is delivering the file, nothing of the game is
        // read, no input is built and no checker is started.
        if !self.source_check.borrow_mut().open(path, Some(context)) {
            let mut summary = launch_readiness_summary::not_started_summary();
            self.note_source_availability(&mut summary, path, Some(context));
            return (
                summary,
                std::rc::Rc::new(launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded),
            );
        }
        self.start_launch_readiness_with(context, checksum);
        let input = self.shown_launch_input().input;
        self.continue_card_play(context, game_id);
        let error = self.readiness_error();
        let freshness = if error.is_some() {
            ReadinessFreshness::Stale
        } else {
            ReadinessFreshness::Current
        };
        self.observe_readiness_activity_now(activity);
        let mut summary = launch_readiness_summary::project(&input, freshness);
        if let Some(error) = &error {
            launch_readiness_summary::describe_check_error(&mut summary, error);
            launch_readiness_summary::name_the_drive(
                &mut summary,
                path,
                crate::storage_gate::watch().unavailable(path).is_some(),
            );
        }
        note_retroarch_refusal(&mut summary, &input);
        self.note_launch_route(&mut summary, game_id, path, &input, Some(context));
        launch_readiness_summary::note_flatpak_graphics(
            &mut summary,
            &input,
            &launch_readiness_summary::host_flatpak_graphics(),
        );
        launch_readiness_summary::note_known_unplayable(
            &mut summary,
            path,
            self.filed_system(path),
        );
        launch_readiness_summary::file_was_found::note(
            &mut summary,
            path,
            self.filed_system(path),
            &input,
        );
        launch_readiness_summary::text_damage::note(
            &mut summary,
            path,
            self.app.catalogued_scummvm_folder.as_ref(),
        );
        if summary.status == launch_readiness_summary::ReadinessPresentationState::Checking
            && let Some(waiting) = crate::storage_gate::waiting_text(path)
        {
            summary.explanation = waiting;
        }
        self.note_source_availability(&mut summary, path, Some(context));
        if catalogue_verified {
            launch_readiness_summary::note_catalogue_verified(&mut summary);
        }
        if self.play_pending() == Some(game_id) && self.play_waits_for_bios() {
            summary.warnings.insert(0, CHECKING_BIOS.into());
        }
        summary.attempt = self.launch_attempts.for_game(game_id).cloned();
        summary.cheat_notes = self.app.launch_retroarch.cheat_notes_for_content(path);
        summary.cheats_line = self.cheats_line(context, path, &input);
        if self.play_pending() == Some(game_id)
            && self
                .installed
                .as_ref()
                .is_some_and(|entry| entry.content == path && entry.pending.is_some())
        {
            summary
                .warnings
                .insert(0, "Checking the cheats that are on for this game…".into());
        }
        (summary, input)
    }

    /// The line under Play: the cheats that are on in the file Cheats & Mods
    /// keeps for this game, from the file as it is now.
    fn cheats_line(
        &mut self,
        context: &egui::Context,
        path: &Path,
        input: &launch_readiness_page::LaunchReadinessInput,
    ) -> Option<(String, Option<ReadinessAction>)> {
        use launch_readiness_page::installed_cheats::{CardButton, card_words};
        let state = self
            .installed_for(
                context,
                path,
                std::time::Duration::from_secs(5),
                true,
                Some(input),
            )?
            .clone();
        let (words, button) = card_words(&state)?;
        let action = match button {
            CardButton::PlayWithoutCheats => Some(ReadinessAction::PlayWithoutCheats),
            CardButton::UseForThisGame => Some(ReadinessAction::UseSavedCheats),
            CardButton::None => None,
        };
        Some((words, action))
    }

    /// The switches of the game at `path`, while it runs with cheats.
    pub(super) fn live_cheats(
        &self,
        path: &Path,
    ) -> Option<&archivefs_core::launch::cheat_runtime_retroarch::live::LiveControls> {
        self.app.launch_retroarch.live_cheats_for_content(path)
    }

    /// Why a disc Play from a ZIP or a 7z or RAR was refused before anything
    /// was unpacked, on the card or page it was pressed on. When the reason is
    /// that several installed copies of the emulator could start it and none
    /// is chosen, the existing emulator choice for this game opens from here
    /// (it remembers the choice when asked to); no copy is picked silently.
    fn show_disc_play_refusal(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
        path: &Path,
    ) -> Option<Route> {
        let (file, why) = self.disc_play_refused.clone()?;
        if file.as_path() != path {
            return None;
        }
        crate::ui::components::banner(
            ui,
            "The disc was not started",
            &why,
            crate::ui::components::StatusTone::Warning,
        );
        let mut choose = false;
        let mut once = false;
        ui.horizontal_wrapped(|ui| {
            if self.disc_play_once.is_some() {
                once = ui
                    .button("Play once with Dolphin")
                    .on_hover_text(launch_readiness_summary::PLAY_ONCE_HINT)
                    .clicked();
            }
            if refusal_offers_the_emulator_page(&why) {
                choose = ui.button("Choose the emulator").clicked();
            }
        });
        if once {
            self.play_archive_once(&ui.ctx().clone(), game_id);
        } else if choose {
            return self.readiness_action_route(ui.ctx(), ReadinessAction::SetUpEmulator, game_id);
        }
        None
    }

    /// [`Self::show_disc_play_refusal`] for the compact card of `game_id`.
    pub(super) fn show_card_disc_refusal(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
    ) -> Option<Route> {
        let selected = self.selected.clone()?;
        if self.selected_game != Some(game_id) {
            return None;
        }
        self.show_disc_play_refusal(ui, game_id, &selected)
    }

    /// Recheck runs in place; every other action routes to its workflow.
    pub(super) fn readiness_action_route(
        &mut self,
        context: &egui::Context,
        action: ReadinessAction,
        game_id: i64,
    ) -> Option<Route> {
        if matches!(
            action,
            ReadinessAction::SetUpEmulator
                | ReadinessAction::CheckFirmware
                | ReadinessAction::AddArcadeFolder
        ) {
            self.setup_for_game = Some(game_id);
            // The refusal that sent the player here is answered by whatever
            // they choose; it must not outlive the choice.
            self.disc_play_refused = None;
        }
        if action == ReadinessAction::PrepareCopy {
            self.recover_game = Some(game_id);
        }
        if action == ReadinessAction::PlayWithoutCheats {
            return self.play_without_cheats(context, game_id);
        }
        if action == ReadinessAction::UseSavedCheats {
            let path = self
                .selected
                .clone()
                .filter(|_| self.selected_game == Some(game_id));
            if let Some(path) = path {
                self.use_earlier_cheats(context, &path);
            }
            return None;
        }
        if action == ReadinessAction::PlayFromZip {
            self.press_play_from_zip(context, game_id);
            return None;
        }
        if action == ReadinessAction::PlayOnceAnyway {
            let path = self
                .selected
                .clone()
                .filter(|_| self.selected_game == Some(game_id))?;
            archivefs_core::archive_mount_stage::play_once_although_faulty(&path);
            self.recheck_readiness_in_place(context);
            self.pending_play = Some((game_id, context.cumulative_pass_nr()));
            self.pending_on_card = true;
            self.play_asked = Some((game_id, std::time::Instant::now()));
            context.request_repaint_after(PLAY_WAIT_REPAINT);
            return None;
        }
        if action == ReadinessAction::InstallRatarmount {
            // Asks first; nothing is downloaded until the person says yes.
            crate::ratarmount_install::start(context);
            return None;
        }
        if action == ReadinessAction::RecheckReadiness {
            self.recheck_readiness_in_place(context);
        }
        if action == ReadinessAction::CancelCheck {
            // Stop waiting: nothing launches. MAME's check may still finish in
            // the background, as it does when a game is only selected.
            self.pending_play = None;
            self.zip_play = None;
            self.pending_on_card = false;
            self.waiting_for_arcade_check = false;
            self.rechecking_arcade = false;
            self.play_asked = None;
            self.play_shown_firmware = None;
            // A "Play once using …" that was waiting leaves nothing behind.
            self.end_play_once();
            return None;
        }
        if let ReadinessAction::UseOtherCopy(emulator_id) = action {
            // Saved only now, when the player pressed it, through Emulator
            // Setup's own choice, and only the very copy the button named;
            // then the game is checked again.
            let shown = shown_other_copy(&self.shown_launch_input().input, emulator_id);
            let confirmed = crate::emulator_setup::chosen_copy::confirm_other_copy(
                shown.as_deref(),
                crate::emulator_setup::chosen_copy::other_copy(emulator_id),
            );
            self.copies_changed = None;
            match confirmed {
                Some(path) => choose_binding(
                    &mut self.app,
                    context.clone(),
                    emulator_id,
                    &archivefs_core::emulator_lifecycle::ExactBinding::NativeExecutable { path },
                ),
                None => self.copies_changed = Some(game_id),
            }
            self.recheck_readiness_in_place(context);
        }
        if let ReadinessAction::UseProgram { emulator, side } = action {
            self.keep_program(emulator, side);
            self.recheck_readiness_in_place(context);
        }
        if action == ReadinessAction::LookUpOnline {
            self.lookup_online_requested = true;
        }
        if action == ReadinessAction::SetUpEmulator
            && let Some(card) =
                launch_readiness_summary::setup_card_for(&self.shown_launch_input().input)
        {
            // Emulator Setup opens at that emulator's card, once.
            self.app.emulator_readiness.emulator_setup_focus =
                Some(crate::EmulatorSetupFocus::Emulator(card.to_owned()));
        } else if action == ReadinessAction::SetUpEmulator
            && let Some(emulator) = super::setup_target::for_game(&self.shown_launch_input().input)
        {
            super::setup_target::request(context, emulator);
        }
        // An ordinary Play never inherits an earlier "Play once": that
        // one-time choice is dropped before it runs (and before the card is
        // asked whether Play is offered).
        if matches!(
            action,
            ReadinessAction::Play | ReadinessAction::PlayOnceInstead
        ) {
            self.zip_play = None;
        }
        if action == ReadinessAction::Play {
            self.end_play_once();
        }
        // Only a Play pressed on a game whose MAME check gave no answer waits
        // on its card for the new answer; every other Play is as before.
        // Decided before anything is cleared: clearing the failed answer turns
        // the card into "Checking" with Play off, and Play must not read that.
        // What the card showed about the BIOS, taken once here, before anything
        // is asked or rebuilt, and kept for every attempt of this press.
        if matches!(
            action,
            ReadinessAction::Play | ReadinessAction::PlayOnceInstead
        ) {
            self.take_shown_firmware(game_id);
        }
        let play_was_offered = action == ReadinessAction::Play && self.play_offered(game_id);
        self.rechecking_arcade =
            action == ReadinessAction::Play && self.arcade_check_unfinished(game_id);
        if self.rechecking_arcade {
            // No answer from MAME yet: ask again now (never trusting the
            // failed answer). The launch builder still refuses without an
            // accepted answer.
            if let Some(path) = self.selected.clone() {
                crate::arcade_mame_probe::invalidate_path(&path);
            }
            self.launch_input_memo.forget();
        }
        // "Play once using …" on a held game: the other route for this one
        // launch, as the Launch page's "Use once" does (kept in memory,
        // never saved), then the ordinary Play with all its checks.
        let play_once = action == ReadinessAction::PlayOnceInstead && self.start_play_once(game_id);
        if action == ReadinessAction::Play || play_once {
            // A new Play, for this or any game: "Nothing was started" no longer stands.
            self.choice_cancelled = None;
        }
        if action == ReadinessAction::Play && !play_was_offered {
            // Nothing is queued: the Launch page shows the checks, and Play
            // is pressed again once they pass.
            self.pending_play = None;
            self.play_asked = None;
            self.play_shown_firmware = None;
        } else if action == ReadinessAction::Play || play_once {
            // Play launches. The Launch page is only the fallback for a plan
            // that needs an emulator choice, is blocked, or changed since.
            self.pending_play = Some((game_id, context.cumulative_pass_nr()));
            self.pending_on_card = false;
            self.play_asked = Some((game_id, std::time::Instant::now()));
            self.play_check_failed = None;
            self.choice_cancelled = None;
            self.source_refused = false;
            // "Play once" is not ended here: only a start that has started
            // ends the one-time choice, in the application's frame; a refused
            // or blocked Play leaves it standing.
            let outcome = self.try_play(game_id);
            match outcome {
                PlayOutcome::Started => {
                    self.pending_play = None;
                    return None;
                }
                // Only the storage check, the BIOS check or the save question
                // is unfinished: wait where it was pressed.
                PlayOutcome::Waiting
                    if self.play_waits_for_source()
                        || self.play_waits_for_arcade_check()
                        || self.play_waits_for_bios()
                        || self.play_waits_for_save()
                        || self.play_waits_for_disc_saves() =>
                {
                    self.pending_on_card = true;
                    context.request_repaint_after(PLAY_WAIT_REPAINT);
                    return None;
                }
                // The storage is not delivering the file: the card it was
                // pressed on says so and offers the retry.
                PlayOutcome::Blocked if std::mem::take(&mut self.source_refused) => {
                    self.pending_play = None;
                    return None;
                }
                PlayOutcome::Waiting | PlayOutcome::Blocked => {}
            }
        }
        if action == ReadinessAction::SetUpArcadeVerification {
            self.app.sources_ui.arcade_setup_requested = true;
        }
        if action == ReadinessAction::AddArcadeFolder {
            crate::mame_folders::request_focus(context);
        }
        route_for_action(action, game_id)
    }

    /// Sets the in-memory one-time choice of the route "Play once using …"
    /// names, worked out from the plan on screen (`play_once_choice`).
    /// Writes nothing: no default, no installation choice, no remembered
    /// profile. `false` (nothing set) when no other route can start it.
    fn start_play_once(&mut self, game_id: i64) -> bool {
        if self.selected_game != Some(game_id) {
            return false;
        }
        let shown = self.shown_launch_input();
        let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &*shown.input else {
            return false;
        };
        // Only a route that really builds a launch request once chosen
        // (the Launch page's "Use once" gate): the first one that does.
        let launchable = |route: &archivefs_core::launch::LaunchCandidate| {
            launch_readiness_page::launchable_once(&shown.input, route)
        };
        // A held xemu card: "Play once using <the xemu found>". The program is
        // passed explicitly (never saved); the next plan and the start use it.
        if let Some((once, _)) = launch_readiness_summary::xemu_once_offer(plan) {
            self.app.emulator_readiness.xemu_once = Some(once);
            // Plan and start are built again with the one-time program.
            self.launch_input_memo.forget();
            self.play_once_for = Some(game_id);
            return true;
        }
        let Some(once) = launch_readiness_summary::play_once_choice(plan, &launchable) else {
            return false;
        };
        self.app
            .emulator_readiness
            .launch_choices
            .handle(launch_readiness_page::launch_choice::LaunchChoiceAction::UseOnce(once));
        self.play_once_for = Some(game_id);
        true
    }

    /// "Play once with Dolphin" beside a refused archive: the same in-memory
    /// one-time choice as "Play once using …", then the archive's own Play.
    /// Nothing saved is read anew or written.
    fn play_archive_once(&mut self, context: &egui::Context, game_id: i64) {
        if self.selected_game != Some(game_id) {
            return;
        }
        let Some(once) = self.disc_play_once.take() else {
            return;
        };
        self.app
            .emulator_readiness
            .launch_choices
            .handle(launch_readiness_page::launch_choice::LaunchChoiceAction::UseOnce(once));
        self.play_once_for = Some(game_id);
        self.press_play_from_zip(context, game_id);
    }

    /// Drops the one-time choice "Play once using …" set, once its Play has
    /// started, was refused or stopped waiting: the next Play asks again.
    fn end_play_once(&mut self) {
        if self.play_once_for.take().is_some() {
            self.app.emulator_readiness.launch_choices.once = None;
            self.app.emulator_readiness.xemu_once = None;
        }
    }

    /// Play pressed on a disc game kept in a ZIP (PlayStation, PlayStation 2,
    /// Xbox, Xbox 360): the same storage check, BIOS check and "already running"
    /// answer as an ordinary Play, then the unpacked disc takes the place of the
    /// file. A one-time Xbox choice is never used up here: only a start that
    /// succeeded ends it (the application's frame does that).
    fn press_play_from_zip(&mut self, context: &egui::Context, game_id: i64) {
        if self.selected_game != Some(game_id) {
            return;
        }
        // No claim, no use: a ZIP start only uses up the one-time choice it
        // makes a claim with, once it has started. Any other choice stands.
        self.zip_play = Some(game_id);
        self.play_shown_firmware = self
            .launch_input_memo
            .last()
            .and_then(|shown| launch_readiness_page::zip_pcsx2_firmware(&shown).ok())
            .map(|shown| (game_id, shown));
        self.pending_play = Some((game_id, context.cumulative_pass_nr()));
        self.pending_on_card = false;
        self.play_asked = Some((game_id, std::time::Instant::now()));
        self.play_check_failed = None;
        self.choice_cancelled = None;
        self.source_refused = false;
        match self.try_play(game_id) {
            PlayOutcome::Waiting => {
                self.pending_on_card = true;
                context.request_repaint_after(PLAY_WAIT_REPAINT);
            }
            PlayOutcome::Started | PlayOutcome::Blocked => {
                self.pending_play = None;
                self.zip_play = None;
                self.source_refused = false;
            }
        }
    }

    /// The last step of a ZIP Play, after the questions: the emulator that
    /// plays the disc, the BIOS answer the card showed, then the disc.
    fn try_play_zip(
        &mut self,
        input: &launch_readiness_page::LaunchReadinessInput,
        shown: Option<archivefs_core::launch::Pcsx2ExpectedFirmware>,
    ) -> PlayOutcome {
        self.play_asked = None;
        self.play_shown_firmware = None;
        self.disc_play_refused = None;
        self.disc_play_once = None;
        let Some(zip) = self.selected.clone() else {
            return PlayOutcome::Blocked;
        };
        let Some(system) = self.filed_system(&zip).map(str::to_owned) else {
            return PlayOutcome::Blocked;
        };
        let ps2 = system.eq_ignore_ascii_case("PS2");
        let playstation = ps2 || system.eq_ignore_ascii_case("PSX");
        let (emulator, adapter) = if ps2 {
            ("PCSX2", "pcsx2")
        } else if system.eq_ignore_ascii_case("PSP") {
            ("PPSSPP", "ppsspp")
        } else if playstation {
            ("DuckStation", "duckstation")
        } else if system.eq_ignore_ascii_case("GameCube") || system.eq_ignore_ascii_case("Wii") {
            ("Dolphin", "dolphin")
        } else if system.eq_ignore_ascii_case("Xbox360") {
            ("Xenia", "xenia")
        } else {
            ("xemu", "xemu")
        };
        // The game's own saved choice counts where the card knows its key. A
        // game not identified yet goes by its file, for a one-time choice.
        let game_key = match input {
            launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } => plan.game_key.clone(),
            _ => None,
        }
        .unwrap_or_else(|| format!("archive:{}", zip.display()));
        let found = if adapter == "dolphin" {
            crate::emulator_setup::readiness_input::dolphin_archive_setup(
                &self.app.emulator_readiness,
                &system,
                Some(&game_key),
            )
            .map_err(|refused| {
                self.disc_play_once = refused.play_once.map(|option_id| {
                    archivefs_core::launch::launch_choice::LaunchOnceChoice {
                        platform_id: if system.eq_ignore_ascii_case("Wii") {
                            "Wii".into()
                        } else {
                            archivefs_core::launch::DOLPHIN_SUPPORTED_PLATFORM_ID.into()
                        },
                        game_key: game_key.clone(),
                        option_id,
                    }
                });
                refused.why
            })
            .map(|setup| launch_readiness_page::disc_zip::DiscZipRoots::Dolphin(Box::new(setup)))
        } else {
            crate::emulator_setup::readiness_input::disc_zip_roots(
                &self.app.emulator_readiness,
                &system,
            )
            .ok_or_else(|| if adapter == "pcsx2"
                && matches!(
                    self.app.emulator_readiness.pcsx2_launch_profiles,
                    Pcsx2LaunchProfilesState::NotScanned
                        | Pcsx2LaunchProfilesState::Scanning { .. }
                )
            {
                "EmuWiz is still looking for your PCSX2. Press Play again in a moment. Nothing was unpacked.".to_owned()
            } else { format!(
                "EmuWiz cannot tell which {emulator} to start this disc with: none is ready, or more than one could start. Choose one in Emulator Setup, then press Play again. Nothing was unpacked."
            )})
        };
        let mut roots = match found {
            Ok(roots) => roots,
            Err(why) => {
                self.disc_play_refused = Some((zip.clone(), why.clone()));
                self.app
                    .launch_standalone
                    .refuse_disc_zip(zip, adapter, why);
                return PlayOutcome::Blocked;
            }
        };
        if ps2 {
            match launch_readiness_page::zip_pcsx2_firmware(input) {
                Ok(now) => roots = roots.with_pcsx2_firmware(shown.unwrap_or(now)),
                Err(why) => {
                    self.disc_play_refused = Some((zip.clone(), why.clone()));
                    self.app
                        .launch_standalone
                        .refuse_disc_zip(zip, adapter, why);
                    return PlayOutcome::Blocked;
                }
            }
        }
        let roots = if playstation || system.eq_ignore_ascii_case("PSP") {
            roots.with_known_serial(launch_readiness_page::known_zip_serial(input, &system))
        } else {
            roots
        };
        let claim = zip_once_claim(
            self.app
                .emulator_readiness
                .launch_choices
                .once
                .as_ref()
                // Dolphin's one-time choice counts for its own game only.
                .filter(|once| adapter != "dolphin" || once.game_key == game_key),
            &system,
        );
        self.app.launch_standalone.start_disc_zip(
            launch_readiness_page::disc_zip::DiscZipRequest::new(zip, roots),
            claim,
        );
        self.app.launch_system_trial = None;
        PlayOutcome::Started
    }

    /// What the cheat file EmuWiz keeps for this game has switched on. Read on
    /// a worker (the game file is fingerprinted there, never on the window's
    /// thread). An answer no older than `fresh` is returned; an older one is
    /// read again, and is still returned meanwhile when `stale_ok` (the game's
    /// page keeps showing the last answer; Play never uses a stale one).
    /// With `input`, also what Play does with them as the game is set up now;
    /// an answer for another route is never shown.
    pub(super) fn installed_for(
        &mut self,
        context: &egui::Context,
        content: &Path,
        fresh: std::time::Duration,
        stale_ok: bool,
        input: Option<&launch_readiness_page::LaunchReadinessInput>,
    ) -> Option<&launch_readiness_page::installed_cheats::InstalledState> {
        // A drive that does not answer must not hold Play for ever.
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);
        if self.installed.as_ref().is_some_and(|entry| {
            entry.content != content || (input.is_some() && entry.route != route_of(input))
        }) {
            self.installed = None;
        }
        if let Some(entry) = self.installed.as_mut() {
            let polled = entry.pending.as_ref().map(|(_, rx)| rx.try_recv());
            match polled {
                Some(Ok(state)) => {
                    entry.state = Some(state);
                    entry.took = entry
                        .pending
                        .as_ref()
                        .map_or(std::time::Duration::ZERO, |(began, _)| began.elapsed());
                    entry.at = std::time::Instant::now();
                    entry.pending = None;
                }
                Some(Err(TryRecvError::Empty)) => {
                    // Another game of the archive is being read: that wait
                    // has its own end, and a box that says so. Only the
                    // reading after it is counted here.
                    if archivefs_core::source_availability::waiting_for_a_turn().is_some()
                        && let Some((began, _)) = entry.pending.as_mut()
                    {
                        *began = std::time::Instant::now();
                    }
                    if entry
                        .pending
                        .as_ref()
                        .is_some_and(|(at, _)| at.elapsed() > PATIENCE)
                    {
                        entry.pending = None;
                        entry.at = std::time::Instant::now();
                        entry.state = Some(storage_did_not_answer());
                    }
                }
                Some(Err(TryRecvError::Disconnected)) => entry.pending = None,
                None => {}
            }
        }
        let written_now = launch_readiness_page::installed_cheats::CHEAT_FILE_WRITES
            .load(std::sync::atomic::Ordering::SeqCst);
        // The page looks again seldom when a look is slow (a large game on
        // slow storage), so that an open page does not keep a drive busy.
        let fresh = match &self.installed {
            Some(entry) if stale_ok => fresh.max(entry.took * 50),
            _ => fresh,
        };
        let needs = match &self.installed {
            None => true,
            Some(entry) => {
                entry.pending.is_none()
                    && (entry.at.elapsed() > fresh || entry.writes != written_now)
            }
        };
        if needs {
            self.spawn_installed(context, content, false, input);
        }
        let entry = self.installed.as_ref()?;
        let current =
            entry.pending.is_none() && entry.at.elapsed() <= fresh && entry.writes == written_now;
        if current || stale_ok {
            entry.state.as_ref()
        } else {
            None
        }
    }

    /// The storage does not answer, so nobody can tell: Play is told so.
    fn cheats_not_checked(&mut self, content: &Path, writes: u64, for_play: bool) {
        if for_play {
            self.installed = Some(InstalledEntry {
                content: content.to_path_buf(),
                route: None,
                at: std::time::Instant::now(),
                writes,
                state: Some(storage_did_not_answer()),
                took: std::time::Duration::ZERO,
                pending: None,
            });
        }
    }

    fn spawn_installed(
        &mut self,
        context: &egui::Context,
        content: &Path,
        tie: bool,
        input: Option<&launch_readiness_page::LaunchReadinessInput>,
    ) {
        let Ok(data_dir) = archivefs_core::app_dirs::data_dir() else {
            return;
        };
        let writes = launch_readiness_page::installed_cheats::CHEAT_FILE_WRITES
            .load(std::sync::atomic::Ordering::SeqCst);
        // Counted against the storage's reader budget. None is free while the
        // storage does not answer: the page asks again at a later look, and
        // Play (which waits for this) is told so.
        let permit = match crate::storage_gate::permit_for(content, 0) {
            Ok(permit) => Some(permit),
            // Play waits for the answer: the worker waits for its turn in the
            // archive, and for storage that is only being asked.
            Err(archivefs_core::source_availability::Refused::Checking) if input.is_none() => None,
            Err(_) => {
                self.cheats_not_checked(content, writes, input.is_none());
                return;
            }
        };
        let watch = crate::storage_gate::watch();
        let (sender, receiver) = mpsc::channel();
        let game = content.to_path_buf();
        let repaint = context.clone();
        let route = route_of(input);
        let input = input.cloned();
        std::thread::spawn(move || {
            let Some(_permit) =
                permit.or_else(|| crate::storage_gate::permit_to_play(watch, &game).ok())
            else {
                let _ = sender.send(storage_did_not_answer());
                repaint.request_repaint();
                return;
            };
            if tie {
                // The person said these cheats are for this game: tie them to
                // the contents as they are now. A refusal shows in the state.
                let _ = archivefs_core::patch_manager::tie_to_current_contents(&game, &data_dir);
            }
            let mut state = launch_readiness_page::installed_cheats::state(&game, &data_dir);
            if let Some(input) = input.filter(|_| !state.on.is_empty()) {
                state.play =
                    launch_readiness_page::installed_cheats::play_use(&input, &state.written);
            }
            let _ = sender.send(state);
            repaint.request_repaint();
        });
        let old = self.installed.take().and_then(|entry| entry.state);
        self.installed = Some(InstalledEntry {
            content: content.to_path_buf(),
            route,
            at: std::time::Instant::now(),
            writes,
            state: old,
            took: std::time::Duration::ZERO,
            pending: Some((std::time::Instant::now(), receiver)),
        });
    }

    /// "Use them for this game": ties the cheat file to the game's contents as
    /// they are now, after which Play uses it.
    pub(super) fn use_earlier_cheats(&mut self, context: &egui::Context, content: &Path) {
        self.app.launch_retroarch.forget_not_used(content);
        self.spawn_installed(context, content, true, None);
    }

    /// Stage B: Play once without the cheats turned on in Game Details
    /// (offered when the saves cannot be protected or the cheats not used).
    pub(super) fn play_without_cheats(
        &mut self,
        context: &egui::Context,
        game_id: i64,
    ) -> Option<Route> {
        self.plain_next = true;
        let route = self.readiness_action_route(context, ReadinessAction::Play, game_id);
        if self.pending_play.is_none() {
            // Started, or nothing will start: never a plain Play by surprise.
            self.plain_next = false;
        }
        route
    }

    /// MAME gave no answer for the selected arcade game (so Play asks again).
    fn arcade_check_unfinished(&self, game_id: i64) -> bool {
        self.selected_game == Some(game_id)
            && self
                .selected
                .as_deref()
                .and_then(|path| self.summary_of(game_id, path, None))
                .is_some_and(|summary| {
                    summary.findings.first().is_some_and(|finding| {
                        finding.cause == launch_readiness_summary::Cause::ArcadeCheckDidNotFinish
                    })
                })
    }

    /// A pressed Play is waiting for MAME's answer.
    pub(super) fn play_waits_for_arcade_check(&self) -> bool {
        self.pending_play.is_some() && self.waiting_for_arcade_check
    }

    /// Whether the checks for exactly this game, the one selected, have passed,
    /// so that Play may be pressed. Another game's answer never counts.
    pub(super) fn play_offered(&self, game_id: i64) -> bool {
        #[cfg(test)]
        if self.offer_play_for_test == Some(game_id) {
            return true;
        }
        // Asks for the launch-route answer as the card does (off this
        // thread), so a page without the card still gets its answer.
        self.selected_game == Some(game_id)
            && self
                .selected
                .as_deref()
                .and_then(|path| self.summary_of(game_id, path, Some(&self.context)))
                .is_some_and(|summary| self.compact_of(&summary).play_enabled)
    }

    /// Starts the game through the planner's single safe request, exactly as
    /// Gamer View's Play does. Never picks between equally valid emulators.
    /// What the card showed about PCSX2's BIOS, taken once at a press.
    fn take_shown_firmware(&mut self, game_id: i64) {
        self.play_shown_firmware = self
            .launch_input_memo
            .last()
            .and_then(|shown| launch_readiness_page::pcsx2_firmware_shown(&shown))
            .map(|shown| (game_id, shown));
    }

    pub(super) fn try_play(&mut self, game_id: i64) -> PlayOutcome {
        use launch_readiness_page::GamerPlayAction;
        if self.selected_game != Some(game_id) {
            return PlayOutcome::Waiting;
        }
        if self.launch_active() {
            // Never swallow Play: the Launch page says a launch is running.
            return PlayOutcome::Blocked;
        }
        let asked = match self.play_asked {
            Some((game, asked)) if game == game_id => asked,
            _ => std::time::Instant::now(),
        };
        self.play_asked = Some((game_id, asked));
        // Before anything of the game is read: a file its storage lists but
        // no longer delivers would hang every later step.
        if let Some(outcome) = self.source_gate(asked) {
            return outcome;
        }
        // What the card showed about the BIOS at the press, before the fresh answer.
        let shown_firmware = self
            .play_shown_firmware
            .filter(|(game, _)| *game == game_id)
            .map(|(_, shown)| shown);
        let (input, firmware) = self.play_input(asked);
        self.waiting_for_bios = false;
        self.waiting_for_arcade_check = false;
        match firmware {
            LaunchAnswer::Current => {}
            LaunchAnswer::Pending => {
                self.waiting_for_bios = true;
                return PlayOutcome::Waiting;
            }
            LaunchAnswer::Failed => {
                self.play_asked = None;
                self.play_shown_firmware = None;
                self.play_check_failed = Some(game_id);
                return PlayOutcome::Blocked;
            }
        }
        if self.zip_play == Some(game_id)
            && self.pending_play.is_some_and(|(game, _)| game == game_id)
        {
            return self.try_play_zip(&input, shown_firmware);
        }
        match launch_readiness_page::gamer_play_action(&input) {
            GamerPlayAction::Launch(request)
                if matches!(
                    &*request,
                    launch_readiness_page::TypedLaunchRequest::RetroArch(..)
                ) && self.app.launch_retroarch.waiting_for_close().is_some() =>
            {
                // An earlier launch still waits for its RetroArch to close:
                // the Launch page says which and what helps.
                self.play_asked = None;
                self.play_shown_firmware = None;
                PlayOutcome::Blocked
            }
            GamerPlayAction::Launch(mut request) => {
                launch_readiness_page::keep_shown_firmware(&mut request, shown_firmware);
                // The save beside the game moved on: the person chooses first.
                let context = self.context.clone();
                if !self.save_choice_clear(&context, game_id, asked, &request) {
                    return PlayOutcome::Waiting;
                }
                // A multi-disc game's saves under other names: the person
                // chooses before its playlist starts.
                if !self.disc_saves_clear(&context, game_id, asked, &request) {
                    return PlayOutcome::Waiting;
                }
                // The cheats switched on in the file EmuWiz wrote for this game
                // are read on a worker (the game file is fingerprinted there):
                // Play waits for its answer, and "Play without cheats" does not.
                let installed = match &*request {
                    launch_readiness_page::TypedLaunchRequest::RetroArch(r, None)
                        if !self.plain_next
                            && !archivefs_core::archive_mount_stage::is_staged_request(
                                &r.selected_content_path,
                                &r.expected_platform_id,
                            ) =>
                    {
                        // Never an old answer: a cheat may just have been written.
                        let fresh = std::time::Duration::from_secs(2);
                        match self
                            .installed_for(&context, &r.selected_content_path, fresh, false, None)
                            .cloned()
                        {
                            Some(found) => Some(found),
                            None => return PlayOutcome::Waiting,
                        }
                    }
                    _ => None,
                };
                self.play_asked = None;
                self.play_shown_firmware = None;
                // Stage B: cheats saved for this game in Game Details (those
                // turned on start on, the others can be switched on later):
                // the canonical cheat launch with the person's own RetroArch
                // settings; never after "Play without cheats".
                let plain = std::mem::take(&mut self.plain_next);
                if !plain
                    && let launch_readiness_page::TypedLaunchRequest::RetroArch(r, None) = &*request
                    && launch_readiness_page::library_cheats::has_cheats(r)
                {
                    let claim = launch_readiness_page::use_claim(
                        &input,
                        self.app.emulator_readiness.launch_choices.once.as_ref(),
                    );
                    launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                        &mut self.app.launch_retroarch,
                        claim,
                    );
                    self.app.launch_retroarch.start_library_cheats(r.clone());
                    launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                        &mut self.app.launch_retroarch,
                        None,
                    );
                    self.app.launch_system_trial = None;
                    return PlayOutcome::Started;
                }
                // A cheat switched on in Cheats & Mods (RetroArch's own cheat
                // file, written by EmuWiz for this game's exact contents and
                // unchanged): RetroArch does not use it at a plain Play, so it
                // goes through the same checked cheat launch, only with those
                // cheats. Never after "Play without cheats"; a refusal says
                // why and the plain Play stays.
                let mut not_used = None;
                // "Play without cheats" while RetroArch's own settings switch
                // them on at every start: said, never passed over in silence.
                if plain
                    && let launch_readiness_page::TypedLaunchRequest::RetroArch(r, _) = &*request
                    && self.installed.as_ref().is_some_and(|entry| {
                        entry.content == r.selected_content_path
                            && entry.state.as_ref().is_some_and(|state| {
                                !state.on.is_empty()
                                    && state.play
                                        == launch_readiness_page::installed_cheats::PlayUse::ByItself
                            })
                    })
                {
                    not_used = Some((
                        r.clone(),
                        launch_readiness_page::installed_cheats::MAY_START_ANYWAY.into(),
                    ));
                }
                if !plain
                    && let launch_readiness_page::TypedLaunchRequest::RetroArch(r, None) = &*request
                    && let Some(found) =
                        installed.filter(|found| found.note.is_some() || !found.on.is_empty())
                {
                    if let Some(note) = found.note.clone() {
                        not_used = Some((r.clone(), note));
                    } else {
                        match launch_readiness_page::installed_cheats::offer_from(r, found.written)
                        {
                            launch_readiness_page::installed_cheats::Offer::Use {
                                choice,
                                note,
                            } => {
                                let claim = launch_readiness_page::use_claim(
                                    &input,
                                    self.app.emulator_readiness.launch_choices.once.as_ref(),
                                );
                                launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                                    &mut self.app.launch_retroarch,
                                    claim,
                                );
                                self.app.launch_retroarch.start_installed_cheats(
                                    r.clone(),
                                    *choice,
                                    note,
                                );
                                launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                                    &mut self.app.launch_retroarch,
                                    None,
                                );
                                self.app.launch_system_trial = None;
                                return PlayOutcome::Started;
                            }
                            launch_readiness_page::installed_cheats::Offer::Ordinary(why) => {
                                not_used = Some((r.clone(), why));
                            }
                            launch_readiness_page::installed_cheats::Offer::Nothing => {}
                        }
                    }
                }
                // The same for a PlayStation 2 disc: its turned-on cheats as
                // this game's PNACH, through the checked PCSX2 cheat launch.
                if !plain
                    && let launch_readiness_page::TypedLaunchRequest::Pcsx2(r, evidence) = &*request
                    && launch_readiness_page::library_cheats::has_ps2_cheats_on(r)
                {
                    let claim = launch_readiness_page::use_claim(
                        &input,
                        self.app.emulator_readiness.launch_choices.once.as_ref(),
                    );
                    launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                        &mut self.app.launch_pcsx2,
                        claim,
                    );
                    self.app.launch_pcsx2.start_library_cheats(r, evidence);
                    launch_readiness_page::launch_choice::ClaimedStart::offer_claim(
                        &mut self.app.launch_pcsx2,
                        None,
                    );
                    self.app.launch_system_trial = None;
                    return PlayOutcome::Started;
                }
                // The one-time choice this start is made with, from the same
                // plan the request was built from; only a success uses it up.
                let claim = launch_readiness_page::use_claim(
                    &input,
                    self.app.emulator_readiness.launch_choices.once.as_ref(),
                );
                request.start(
                    &mut self.app.launch_retroarch,
                    &mut self.app.launch_dolphin,
                    &mut self.app.launch_pcsx2,
                    &mut self.app.launch_standalone,
                    &mut self.app.launch_amiga_whdload,
                    claim,
                );
                if let Some((r, why)) = not_used {
                    self.app.launch_retroarch.note_not_used(&r, why);
                }
                // A one-time "Try anyway" is consumed by this attempt.
                self.app.launch_system_trial = None;
                PlayOutcome::Started
            }
            GamerPlayAction::BlockedTyped(blocker) if still_checking(blocker.kind) => {
                // MAME's own answer is what is awaited: the card shows it.
                self.waiting_for_arcade_check = self.rechecking_arcade;
                PlayOutcome::Waiting
            }
            // The whole-file check this press asked for has not answered yet.
            GamerPlayAction::BlockedTyped(blocker)
                if blocker.kind == launch_readiness_page::GamerBlockerKind::UnknownSystem
                    && self.selected_checksum_pending() =>
            {
                PlayOutcome::Waiting
            }
            GamerPlayAction::BlockedTyped(_) => {
                self.play_asked = None;
                self.play_shown_firmware = None;
                PlayOutcome::Blocked
            }
        }
    }

    /// Only a running BIOS check keeps the pending Play waiting.
    pub(super) fn play_waits_for_bios(&self) -> bool {
        self.pending_play.is_some() && self.waiting_for_bios
    }

    /// Answers a pending Play again while the page it waits on is drawn, and
    /// drops it otherwise (see [`pending_play_is_live`]).
    fn continue_pending_play(
        &mut self,
        context: &egui::Context,
        game_id: i64,
    ) -> Option<PlayOutcome> {
        let pass = context.cumulative_pass_nr();
        if !pending_play_is_live(self.pending_play, game_id, pass) {
            self.pending_play = None;
            self.end_play_once();
            return None;
        }
        let outcome = self.try_play(game_id);
        match outcome {
            PlayOutcome::Started | PlayOutcome::Blocked => self.pending_play = None,
            PlayOutcome::Waiting => {
                self.pending_play = Some((game_id, pass));
                context.request_repaint_after(PLAY_WAIT_REPAINT);
            }
        }
        Some(outcome)
    }

    /// The same for a Play that waits on its own card. A refusal opens the
    /// Launch page, as a refusal at the press does.
    fn continue_card_play(&mut self, context: &egui::Context, game_id: i64) {
        if !self.pending_on_card || self.play_pending() != Some(game_id) {
            return;
        }
        if self.continue_pending_play(context, game_id) == Some(PlayOutcome::Blocked)
            && !std::mem::take(&mut self.source_refused)
        {
            self.card_play_refused = Some((game_id, context.cumulative_pass_nr()));
        }
        if self.pending_play.is_none() {
            self.pending_on_card = false;
        }
    }

    /// Where a Play that waited on its card and was refused goes, once.
    pub(super) fn take_card_play_route(
        &mut self,
        context: &egui::Context,
        game_id: i64,
    ) -> Option<Route> {
        let (game, pass) = self.card_play_refused.take()?;
        (game == game_id && context.cumulative_pass_nr() <= pass + 2)
            .then(|| route_for_action(ReadinessAction::Play, game))
            .flatten()
    }

    /// Once after the Launch page's "Confirm for this folder…" shortcut.
    pub(super) fn take_folder_confirm(&mut self) -> Option<(PathBuf, String)> {
        self.folder_confirm_requested.take()
    }

    /// Once after the Launch page's "Review several folders at once…" shortcut.
    pub(super) fn take_folder_review(&mut self) -> bool {
        std::mem::take(&mut self.folder_review_requested)
    }

    /// True once after an explicit "Check again" asked for the library to be
    /// read again.
    pub(super) fn take_library_reload(&mut self) -> bool {
        std::mem::take(&mut self.library_reload_requested)
    }

    /// True once after a scan finished here (its run id changed): the pages
    /// that keep their own read of the library must read it again. The first
    /// look only records the current run.
    /// Folders that hold games of several systems (from the Detect Systems
    /// preview): the one-answer question is not asked for them.
    pub(super) fn set_mixed_folders(&mut self, folders: std::collections::BTreeSet<PathBuf>) {
        self.mixed_folders = folders;
    }

    pub(super) fn take_scan_finished(&mut self) -> bool {
        let now = match &self.app.database_state {
            crate::DatabaseState::Ready {
                last_scan_summary: Some(summary),
                ..
            } => Some(summary.scan_run_id),
            _ => None,
        };
        match self.scan_run_seen.replace(now) {
            None => false,
            Some(before) => before != now && now.is_some(),
        }
    }

    /// True once after the card's "Check Hasheous…" shortcut was pressed.
    pub(super) fn take_lookup_online(&mut self) -> bool {
        std::mem::take(&mut self.lookup_online_requested)
    }

    /// Reuse the same current plan and candidate policy as Launch. Never
    /// substitute an inventory installation or select a different candidate.
    /// The game a Play is waiting on the Launch page for, if any.
    pub(super) fn play_pending(&self) -> Option<i64> {
        self.pending_play.map(|(game, _)| game)
    }

    #[cfg(test)]
    pub(super) fn launch_was_requested(&self, game_id: i64) -> bool {
        self.launch_active() || self.launch_attempts.for_game(game_id).is_some()
    }

    /// The game the readiness checks currently belong to, if any.
    pub(super) fn selected_game_on_screen(&self) -> Option<(i64, PathBuf)> {
        Some((self.selected_game?, self.selected.clone()?))
    }

    /// Exactly what the readiness card last displayed for this game and path.
    pub(super) fn shown_readiness(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<&launch_readiness_summary::GameReadinessSummary> {
        self.shown_readiness
            .as_ref()
            .filter(|(id, shown, _)| *id == game_id && shown == path)
            .map(|(_, _, summary)| summary)
    }

    /// `summary` as the Library's compact card would show it for the game on
    /// screen (an identity answer still waiting on its checksum is partial).
    pub(super) fn compact_of(
        &self,
        summary: &launch_readiness_summary::GameReadinessSummary,
    ) -> launch_readiness_summary::CompactReadiness {
        let view = launch_readiness_summary::compact(summary, self.selected_checksum_pending());
        if self.pending_on_card && self.play_waits_for_arcade_check() {
            launch_readiness_summary::compact_while_play_checks(view)
        } else if let Some(reason) = self.card_play_wait_reason() {
            launch_readiness_summary::compact_while_play_waits(view, reason)
        } else if self.selected_checksum_running() {
            launch_readiness_summary::compact_while_reading_whole_file(view)
        } else {
            view
        }
    }

    /// What a Play pressed on the card is waiting for, in words, so the card
    /// shows it was pressed (storage, firmware or a save question), `None`
    /// when it waits for nothing of these.
    fn card_play_wait_reason(&self) -> Option<&'static str> {
        if !self.pending_on_card {
            return None;
        }
        if self.play_waits_for_source() {
            Some("Checking that the game's storage is available. The game starts when it is.")
        } else if self.play_waits_for_bios() {
            Some("Checking the emulator's firmware. The game starts when that is done.")
        } else if self.play_waits_for_save() || self.play_waits_for_disc_saves() {
            Some("Checking the saves for this game. You may be asked a question first.")
        } else {
            None
        }
    }

    /// The current readiness answer for the game on screen, for reading only.
    pub(super) fn readiness_summary(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<launch_readiness_summary::GameReadinessSummary> {
        self.summary_of(game_id, path, None)
    }

    /// `repaint`: also asks for the launch-route answer when it is missing.
    fn summary_of(
        &self,
        game_id: i64,
        path: &Path,
        repaint: Option<&egui::Context>,
    ) -> Option<launch_readiness_summary::GameReadinessSummary> {
        if self.selected_game != Some(game_id) || self.selected.as_deref() != Some(path) {
            return None;
        }
        if !self.source_check.borrow_mut().open(path, repaint) {
            let mut summary = launch_readiness_summary::not_started_summary();
            self.note_source_availability(&mut summary, path, repaint);
            return Some(summary);
        }
        let error = self.readiness_error();
        let freshness = if error.is_some() {
            ReadinessFreshness::Stale
        } else {
            ReadinessFreshness::Current
        };
        let input = self.shown_launch_input().input;
        let mut summary = launch_readiness_summary::project(&input, freshness);
        if let Some(error) = &error {
            launch_readiness_summary::describe_check_error(&mut summary, error);
            launch_readiness_summary::name_the_drive(
                &mut summary,
                path,
                crate::storage_gate::watch().unavailable(path).is_some(),
            );
        }
        note_retroarch_refusal(&mut summary, &input);
        self.note_launch_route(&mut summary, game_id, path, &input, repaint);
        launch_readiness_summary::note_flatpak_graphics(
            &mut summary,
            &input,
            &launch_readiness_summary::host_flatpak_graphics(),
        );
        launch_readiness_summary::note_known_unplayable(
            &mut summary,
            path,
            self.filed_system(path),
        );
        launch_readiness_summary::file_was_found::note(
            &mut summary,
            path,
            self.filed_system(path),
            &input,
        );
        launch_readiness_summary::text_damage::note(
            &mut summary,
            path,
            self.app.catalogued_scummvm_folder.as_ref(),
        );
        self.note_source_availability(&mut summary, path, repaint);
        Some(summary)
    }

    /// Play is offered only once the game's storage has answered that it is
    /// delivering the file (asked off this thread, with a deadline).
    fn note_source_availability(
        &self,
        summary: &mut launch_readiness_summary::GameReadinessSummary,
        path: &Path,
        repaint: Option<&egui::Context>,
    ) {
        use launch_readiness_summary::source_availability::{Answer, apply, apply_pending};
        match self.source_check.borrow_mut().poll(path, repaint) {
            Answer::Known(result) => {
                apply(summary, &result);
                // Says which folder, and whether its drive is away or not
                // answering, in words, with the way to the folders page.
                launch_readiness_summary::name_the_drive(
                    summary,
                    path,
                    crate::storage_gate::watch().unavailable(path).is_some(),
                );
            }
            // Nothing was built without an answer: the card says what it
            // is waiting for.
            Answer::Pending
                if summary.status
                    == launch_readiness_summary::ReadinessPresentationState::Checking =>
            {
                launch_readiness_summary::source_availability::apply_checking(summary)
            }
            Answer::Pending => apply_pending(summary),
        }
    }

    /// Whether the selected game's storage has answered that it is
    /// delivering the file. Asks nothing by itself.
    fn selected_source_open(&self) -> bool {
        self.selected
            .as_deref()
            .is_none_or(|path| self.source_check.borrow_mut().open(path, None))
    }

    /// The storage answer a Play pressed at `asked` may start on.
    fn source_gate(&mut self, asked: std::time::Instant) -> Option<PlayOutcome> {
        use launch_readiness_summary::source_availability::Answer;
        self.waiting_for_source = false;
        let path = self.selected.clone()?;
        let answer = self
            .source_check
            .borrow_mut()
            .fresh_for_play(&path, asked, &self.context);
        match answer {
            Answer::Pending => {
                self.waiting_for_source = true;
                Some(PlayOutcome::Waiting)
            }
            Answer::Known(result) if !result.availability.playable() => {
                self.play_asked = None;
                self.play_shown_firmware = None;
                self.source_refused = true;
                Some(PlayOutcome::Blocked)
            }
            Answer::Known(_) => None,
        }
    }

    /// What the Launch page's own launch buttons may do now. Their answer
    /// is asked for once per look and kept, never refreshed by the page
    /// being shown: the panel stays on the last playable answer, however
    /// old, and a known refusal keeps it off. No press is held back here:
    /// every launch worker asks the storage itself before it starts
    /// anything (`storage_gate::before_launch`).
    pub(super) fn launch_page_source(&mut self, path: &Path) -> LaunchPageSource {
        use launch_readiness_summary::source_availability::Answer;
        match self
            .source_check
            .borrow_mut()
            .poll(path, Some(&self.context))
        {
            Answer::Pending => LaunchPageSource::Checking,
            Answer::Known(result) if !result.availability.playable() => {
                LaunchPageSource::Refused(result)
            }
            Answer::Known(_) => LaunchPageSource::Open,
        }
    }

    /// Only a running storage check keeps the pending Play waiting.
    pub(super) fn play_waits_for_source(&self) -> bool {
        self.pending_play.is_some() && self.waiting_for_source
    }

    /// Ready only when a launch request can be built (cached per game).
    fn note_launch_route(
        &self,
        summary: &mut launch_readiness_summary::GameReadinessSummary,
        game_id: i64,
        path: &Path,
        input: &launch_readiness_page::LaunchReadinessInput,
        repaint: Option<&egui::Context>,
    ) {
        use launch_readiness_summary::ReadinessPresentationState::{Ready, ReadyWithWarnings};
        use launch_readiness_summary::route_truth::{Answer, apply, apply_pending};
        if matches!(summary.status, Ready | ReadyWithWarnings) {
            // The row's link answer Play's request needs is worked out off
            // this thread; until it is held here, the card says Checking.
            if let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input
                && let Some(candidate) = launch_readiness_summary::selected_candidate(plan)
                    .or_else(|| plan.candidates.first())
                && !launch_readiness_page::row_link::ready_for(candidate)
            {
                apply_pending(summary);
                if let Some(context) = repaint {
                    context.request_repaint_after(std::time::Duration::from_millis(100));
                }
                return;
            }
            let mut cache = self.route_truth.borrow_mut();
            let answer = match repaint {
                Some(context) => cache.poll(game_id, path, input, Some(context)),
                None => cache.peek(game_id, path, input),
            };
            match answer {
                Answer::Known(verdict) => apply(summary, &verdict),
                Answer::Pending => apply_pending(summary),
            }
        }
    }

    pub(super) fn save_state_target(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<(
        archivefs_core::save_state_compatibility::SaveStateCompatibilityTarget,
        Vec<archivefs_core::launch::LaunchBlocker>,
    )> {
        if self.selected_game != Some(game_id)
            || self.selected.as_deref() != Some(path)
            || self.readiness_error().is_some()
        {
            return None;
        }
        let input = self.shown_launch_input().input;
        let launch_readiness_page::LaunchReadinessInput::Plan {
            plan, duckstation, ..
        } = &*input
        else {
            return None;
        };
        let candidate = launch_readiness_summary::selected_candidate(plan)?;
        let game = self
            .catalogue_identity_report
            .as_ref()
            .map(|report| report.evidence.clone())
            .unwrap_or_default();
        super::save_state_guidance::selected_context(
            &candidate.target,
            &candidate.blockers,
            duckstation.as_ref(),
            game,
        )
    }

    /// The emulator and identity Play would use for this game, for APOLLO
    /// picture styles: the same current plan and candidate policy as
    /// Launch. Never starts a readiness check itself.
    pub(super) fn display_target(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<super::picture_style::DisplayTarget> {
        if self.selected_game != Some(game_id)
            || self.selected.as_deref() != Some(path)
            || self.readiness_error().is_some()
        {
            return None;
        }
        let input = self.shown_launch_input().input;
        let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &*input else {
            return None;
        };
        let candidate = launch_readiness_summary::selected_candidate(plan)?;
        super::picture_style::DisplayTarget::from_plan(plan, candidate)
    }

    /// The single-file RetroArch launch Play would start for this game, from
    /// the same current plan and candidate policy as Launch (as
    /// `save_state_target`). Never starts a readiness check itself.
    /// The saved RetroArch choice's problem as Setup names it: after a failed
    /// discovery only when that failure was the choice being refused.
    fn retroarch_selection_issue(
        &self,
    ) -> Option<crate::retroarch_installation_setup::SelectionIssue> {
        match &self.app.emulator_readiness.retroarch_profiles {
            RetroArchProfilesState::Error(message) => {
                crate::retroarch_installation_setup::selection_issue_after_refused_discovery(
                    message,
                )
            }
            _ => crate::retroarch_installation_setup::current_selection_issue(),
        }
    }

    /// Rechecks RetroArch when its installation changed since the last scan.
    pub(super) fn revalidate_retroarch(&mut self, context: &egui::Context) {
        self.app.revalidate_retroarch_installation(context);
    }

    pub(super) fn retroarch_bezel_request(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Result<archivefs_core::launch::RetroArchLaunchRequest, String> {
        if self.selected_game != Some(game_id)
            || self.selected.as_deref() != Some(path)
            || self.readiness_error().is_some()
        {
            return Err(
                "EmuWiz has not checked how this game launches yet. Open the game's details, let the launch check finish, then preview again.".into(),
            );
        }
        let launch_readiness_page::LaunchReadinessInput::Plan {
            plan, retroarch, ..
        } = self.launch_input_to_show()
        else {
            // RetroArch discovery itself refused (for example an unusable
            // saved installation): say so rather than "not ready".
            return Err(self.retroarch_selection_issue().map_or_else(
                || "This game's launch check is not ready.".to_string(),
                |issue| issue.message(),
            ));
        };
        let candidate = launch_readiness_summary::selected_candidate(&plan).ok_or_else(|| {
            self.retroarch_selection_issue().map_or_else(
                || "This game has no single launch choice, so EmuWiz can't tell which RetroArch core it uses.".to_string(),
                |issue| issue.message(),
            )
        })?;
        if launch_readiness_page::retroarch_playlist(candidate, retroarch.as_ref()).is_some() {
            return Err("This game launches as a multi-disc playlist, so a per-game bezel can't be named for one file.".into());
        }
        let request = launch_readiness_page::retroarch_launch_request_checked(&plan, candidate, retroarch.as_ref())
            .map_err(|refusal| {
                format!(
                    "{} A per-game bezel can only be named for the exact file and core a normal launch uses.",
                    refusal.message()
                )
            })?;
        // A Flatpak RetroArch gets bezels too: the bezel and the per-game
        // override naming it go into its own data folder, which its sandbox
        // sees (see `flatpak_overlay_root`). The Cheat Finder starts from
        // this request as well.
        Ok(request)
    }

    /// Multi-disc guidance for the focused game: its verified disc set, this
    /// entry, the start disc, next discs, problems, and the same launch
    /// decision Preview and Launch use. `None` for single-disc games.
    pub(super) fn disc_guidance(
        &self,
        path: &Path,
    ) -> Option<crate::multidisc_launch_view::DiscGuidance> {
        let context = crate::multidisc_launch_view::launch_context(
            self.app.database_state.snapshot(),
            self.app.database_generation.0,
            path,
        )?;
        let set = context.sets.first()?;
        let input = self.shown_launch_input().input;
        let decision = match &*input {
            launch_readiness_page::LaunchReadinessInput::Plan {
                plan,
                retroarch,
                duckstation,
                ..
            } => launch_readiness_summary::selected_candidate(plan).map(|candidate| {
                launch_readiness_page::multidisc_decision_with(
                    candidate,
                    retroarch.as_ref(),
                    duckstation.as_ref(),
                    Some(&context),
                )
            }),
            _ => None,
        };
        Some(crate::multidisc_launch_view::guidance(
            set,
            path,
            decision.as_ref(),
        ))
    }

    /// The same current selected-game topology used by disc guidance. Core
    /// rechecks it against live DAT and source bytes before any export.
    pub(super) fn selected_media_set(
        &self,
        path: &Path,
    ) -> Option<archivefs_core::media_set::MediaSet> {
        let Some(snapshot) = self.app.database_state.snapshot() else {
            // Until a library action loads the snapshot, Blue's own library answers.
            return crate::multidisc_launch_view::blue_library_set_of(path);
        };
        let sets =
            crate::multidisc_launch_view::library_sets(snapshot, self.app.database_generation.0);
        sets.iter()
            .find(|set| {
                set.members.iter().any(|member| {
                    member
                        .representations
                        .iter()
                        .any(|representation| representation.record.source.path == path)
                })
            })
            .cloned()
    }

    /// Native v2 presentation of the existing bounded tape-analysis result.
    /// The selected-evidence worker remains the sole reader/parser owner; this
    /// method only selects a path, waits for that result, and renders it.
    pub(super) fn show_tape(&mut self, ui: &mut egui::Ui, selected: Option<(&str, &Path, &str)>) {
        let selected_path = selected.map(|(_, path, _)| path);
        if let Some(path) = selected_path {
            self.select(path);
            let stale = match &self.app.selected_evidence_ui.selected_evidence {
                selected_evidence_page::SelectedEvidenceState::Loading {
                    path: current, ..
                } => current != path,
                selected_evidence_page::SelectedEvidenceState::Ready { report, .. } => {
                    report.path != path
                }
                selected_evidence_page::SelectedEvidenceState::Idle => true,
                selected_evidence_page::SelectedEvidenceState::Error { path: current, .. } => {
                    current != path
                }
            };
            if stale {
                self.app
                    .start_selected_evidence_load(ui.ctx().clone(), path.to_path_buf());
            }
        }

        // Clone this small bounded presentation result out of the embedded
        // coordinator before entering the egui closure. Keeping no borrow of
        // `self.app` alive lets the file-picker action update the selection.
        let (analysis, analysis_error) = match selected_path {
            Some(path) => match &self.app.selected_evidence_ui.selected_evidence {
                selected_evidence_page::SelectedEvidenceState::Ready { report, .. }
                    if report.path == path =>
                {
                    (report.tape_analysis.clone(), None)
                }
                selected_evidence_page::SelectedEvidenceState::Error {
                    path: current,
                    message,
                    ..
                } if current == path => (None, Some(message.clone())),
                _ => (None, None),
            },
            None => (None, None),
        };

        egui::ScrollArea::vertical()
            .id_salt(("v2_tape_inspector", selected_path))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some((title, _, platform)) = selected {
                    ui.heading("Tape Inspector");
                    ui.label(format!("Selected media: {title} · {}", archivefs_core::platform::display_name_for(platform)));
                    ui.label("Read-only bounded analysis. The source file is not modified.");
                    ui.add_space(8.0);
                }
                let action = crate::tape_analysis_page::show_page_with_error(
                    ui,
                    selected_path,
                    analysis.as_ref(),
                    analysis_error.as_deref(),
                    None,
                    &mut self.app.tape_inspector_filter,
                );
                if let Some(action) = action {
                    let path = match action {
                        crate::tape_analysis_page::TapeInspectorAction::ChooseFile(path)
                        | crate::tape_analysis_page::TapeInspectorAction::SelectLibraryTape(path) => path,
                    };
                    self.select(&path);
                    self.app.start_selected_evidence_load(ui.ctx().clone(), path);
                }
            });
    }

    fn recovery_route(
        game: Option<i64>,
        action: launch_readiness_page::LaunchReadinessPageAction,
    ) -> Option<Route> {
        let section = match action {
            // The launch presenter uses this action for its firmware summary;
            // keep the repair destination aligned with the evidence shown.
            launch_readiness_page::LaunchReadinessPageAction::OpenDoctor => Section::Firmware,
            launch_readiness_page::LaunchReadinessPageAction::Navigate(destination) => {
                match destination {
                    crate::navigation::NavClick::View(crate::navigation::MainView::Sources) => {
                        Section::Sources
                    }
                    crate::navigation::NavClick::View(crate::navigation::MainView::Problems) => {
                        Section::Problems
                    }
                    crate::navigation::NavClick::View(crate::navigation::MainView::DatSources) => {
                        Section::Dat
                    }
                    crate::navigation::NavClick::View(crate::navigation::MainView::Health)
                    | crate::navigation::NavClick::View(crate::navigation::MainView::ReadyToPlay) => {
                        Section::Check
                    }
                    crate::navigation::NavClick::View(crate::navigation::MainView::Selected) => {
                        Section::Launch
                    }
                    crate::navigation::NavClick::View(
                        crate::navigation::MainView::BiosProjection,
                    ) => Section::Firmware,
                    crate::navigation::NavClick::View(
                        crate::navigation::MainView::EmulatorSetup
                        | crate::navigation::MainView::Doctor,
                    ) => Section::Emulators,
                    // The cheats of the game on screen, not the general page.
                    crate::navigation::NavClick::View(crate::navigation::MainView::CheatsMods) => {
                        return Some(super::cheats_centre::game_route(game, Section::Mods));
                    }
                    _ => return None,
                }
            }
            launch_readiness_page::LaunchReadinessPageAction::ReviewDetails => return None,
            launch_readiness_page::LaunchReadinessPageAction::LaunchChoice(_) => return None,
        };
        Some(Route::Section(section))
    }

    /// True when a program was chosen since the last setup check, so the
    /// caller starts the check again (on its worker).
    #[must_use]
    pub(super) fn show_setup(
        &mut self,
        ui: &mut egui::Ui,
        environment: Option<&EnvironmentSnapshot>,
    ) -> SetupPageAnswer {
        // First, so it is seen without scrolling past every emulator.
        if !super::setup_target::hides(ui.ctx(), "xemu") {
            self.app.emulator_readiness.show_xemu_drive(ui);
        }
        let recheck = environment
            .is_some_and(|environment| lifecycle_setup_panel(ui, environment, &mut self.app));
        let context = ui.ctx().clone();
        self.app
            .navigate_to_main_view(crate::navigation::MainView::EmulatorSetup);
        self.app.show_emulator_setup_page(ui, &context);
        let open_bios = super::setup_target::is_alone(&context)
            && self
                .app
                .emulator_readiness
                .bios_projection_page
                .show_for_emulator(ui);
        // Updates sit below the page's own primary action so that action
        // stays visible without scrolling.
        ui.separator();
        let emulator_running = self.app.launch_dolphin.is_active()
            || self.app.launch_pcsx2.is_active()
            || self.app.launch_standalone.is_active();
        self.app
            .emulator_readiness
            .emulator_inventory_page
            .show_blue(ui, emulator_running);
        SetupPageAnswer { recheck, open_bios }
    }

    fn poll_native_repairs(&mut self, context: &egui::Context) {
        if let Some(page) = &mut self.app.repair_review_page {
            let changed = page.poll_input() | page.poll_apply() | page.poll_scan();
            if changed || page.input_busy() || page.is_apply_running() || page.is_scan_running() {
                context.request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
        if let Some(page) = &mut self.app.repair_history_page {
            let changed = page.poll_background() | page.poll_undo();
            if changed || page.background_busy() || page.is_undo_running() {
                context.request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
    }

    pub(super) fn show_dat_name_review(&mut self, ui: &mut egui::Ui) {
        self.dat_name_review.show(ui);
        ui.collapsing("Last loaded DAT audit snapshot", |ui| {
            self.show_dat_name_snapshot(ui);
        });
    }

    fn show_dat_name_snapshot(&self, ui: &mut egui::Ui) {
        // A snapshot must never initialize the controller that reconciles DAT
        // recovery journals. Only borrow data that the user already loaded.
        if let Some(page) = self.app.sources_ui.dat_sources_page.as_ref() {
            crate::dat_sources_page::canonical_preview::show(ui, &page.view());
        } else {
            ui.label("No DAT audit is loaded. Build a fresh preview above, or load an audit in DATs & Verification. This snapshot does not initialize recovery or change files.");
        }
    }

    pub(super) fn show_native_repair_review(&mut self, ui: &mut egui::Ui) {
        let page = self
            .app
            .repair_review_page
            .get_or_insert_with(Default::default);
        page.background_ui = true;
        crate::repair_review_page::show_repair_review_page(ui, page);
    }

    pub(super) fn reload_repair_history(&mut self) {
        if self
            .app
            .repair_history_page
            .as_ref()
            .is_some_and(|p| p.is_undo_running())
        {
            return;
        }
        if let Ok(path) = archivefs_core::dat::rename_apply::default_rename_transaction_dir() {
            self.app.repair_history_page =
                Some(crate::repair_history_page::RepairHistoryPageState::load_background(path));
        }
    }

    pub(super) fn show_native_repair_history(&mut self, ui: &mut egui::Ui) {
        if self.app.repair_history_page.is_none() {
            match archivefs_core::dat::rename_apply::journal::journal_dir_or_refusal(
                archivefs_core::dat::rename_apply::default_rename_transaction_dir(),
            ) {
                Ok(path) => {
                    self.app.repair_history_page = Some(
                        crate::repair_history_page::RepairHistoryPageState::load_background(path),
                    )
                }
                Err(refusal) => {
                    ui.label(format!("Repair History unavailable: {refusal}"));
                    return;
                }
            }
        }
        crate::repair_history_page::show_repair_history_page(
            ui,
            self.app.repair_history_page.as_mut().unwrap(),
            &mut self.app.clipboard,
        );
    }

    /// Returns whether the player asked to open Emulator Setup (to choose
    /// which PCSX2 Play uses); Blue's caller routes there.
    pub(super) fn show_save_vault(&mut self, ui: &mut egui::Ui, advanced: bool) -> bool {
        let context = ui.ctx().clone();
        let action = crate::pcsx2_page::show_save_vault_landing(
            ui,
            advanced,
            None,
            &self.app.emulator_readiness.pcsx2_status,
            &mut self.app.emulator_readiness.pcsx2_save_vault,
        );
        if matches!(
            action,
            Some(crate::pcsx2_page::Pcsx2StatusAction::OpenEmulatorSetup)
        ) {
            return true;
        }
        self.app.handle_pcsx2_action(&context, action);
        false
    }

    pub(super) fn show_firmware(&mut self, ui: &mut egui::Ui) {
        ui.label("Review the firmware each emulator requires, what EmuWiz detected, and the next safe action.");
        ui.small("EmuWiz does not provide copyrighted firmware or change emulator configuration from this page.");
        egui::ScrollArea::vertical()
            .id_salt("v2_native_firmware")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.app
                    .emulator_readiness
                    .bios_projection_page
                    .show_body(ui);
            });
        if self
            .app
            .emulator_readiness
            .bios_projection_page
            .take_doctor_refresh_request()
        {
            self.app.start_doctor_scan(ui.ctx().clone());
        }
    }

    /// Opens the shared check of one folder's drive for a page that searches
    /// the folder once the person has accepted it.
    pub(super) fn start_folder_check(&mut self, context: &egui::Context, folder: PathBuf) {
        self.app.start_rebind_review(context.clone(), folder);
        if let Some(dialog) = self.app.sources_ui.sources_rebind_dialog.as_mut() {
            dialog.searches_after = true;
        }
    }

    /// Shows that check and answers where it stands.
    pub(super) fn show_folder_check(
        &mut self,
        context: &egui::Context,
    ) -> super::library_folders_page::FolderCheck {
        use super::library_folders_page::FolderCheck;
        if self.app.show_rebind_dialog_and_apply(context) {
            return FolderCheck::Closed;
        }
        // Saving the answer closes the dialog; a refusal keeps it open.
        if let Some(dialog) = &self.app.sources_ui.sources_rebind_dialog {
            FolderCheck::Open(match &dialog.stage {
                crate::catalogue_health_ui::RebindStage::Review { review, .. } => {
                    Some(!review.most_games_absent())
                }
                _ => None,
            })
        } else if self.source_action_available() {
            FolderCheck::Accepted
        } else {
            FolderCheck::Open(None)
        }
    }

    pub(super) fn show_sources(
        &mut self,
        ui: &mut egui::Ui,
        activity: &mut Activity,
    ) -> Option<Route> {
        self.app
            .navigate_to_main_view(crate::navigation::MainView::Sources);
        app_polling::start_view_gated_work(&mut self.app, ui.ctx());
        let action = self.show_native_sources(ui, activity);
        if let Some(action) = action {
            self.review_or_start_source_action(ui.ctx().clone(), action);
        }
        self.show_source_scan_review(ui.ctx());
        // The reviewed-rebind dialog belongs to whichever Sources page is up.
        self.app.show_rebind_dialog_and_apply(ui.ctx());
        self.observe_source_activity(activity);
        self.observe_provider_activity(activity);
        self.observe_dat_activity(activity);
        self.collection.take_route()
    }

    /// While the full library snapshot is missing, loads just the sources'
    /// scan history in the background; once the snapshot is back it is used
    /// instead and the cache is dropped so the next gap reloads fresh data.
    fn poll_saved_source_history(&mut self, context: &egui::Context, snapshot_missing: bool) {
        // The snapshot supplies the history whenever it is present. The cached
        // copy is kept (not dropped) across short gaps so a flickering snapshot
        // never spawns a thread per gap, and is refreshed once it is stale.
        if !snapshot_missing {
            return;
        }
        if let SavedSourceHistory::Loaded(_, loaded_at) = &self.saved_source_history
            && loaded_at.elapsed() > std::time::Duration::from_secs(60)
        {
            self.saved_source_history = SavedSourceHistory::NotStarted;
        }
        match &self.saved_source_history {
            SavedSourceHistory::NotStarted => {
                let (sender, receiver) = mpsc::channel();
                let repaint = context.clone();
                crate::gui_v2::backend::spawn_worker(move || {
                    let _ = sender.send(load_saved_source_views());
                    repaint.request_repaint();
                });
                self.saved_source_history = SavedSourceHistory::Loading(receiver);
            }
            SavedSourceHistory::Loading(receiver) => match receiver.try_recv() {
                Ok(Some(saved)) => {
                    self.saved_source_history =
                        SavedSourceHistory::Loaded(saved, std::time::Instant::now());
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    self.saved_source_history = SavedSourceHistory::Unavailable;
                }
                // The thread also repaints when it finishes; this is the safety
                // net if that repaint lands before the next frame polls.
                Err(TryRecvError::Empty) => {
                    context.request_repaint_after(std::time::Duration::from_millis(250));
                }
            },
            SavedSourceHistory::Loaded(..) | SavedSourceHistory::Unavailable => {}
        }
    }

    fn show_native_sources(
        &mut self,
        ui: &mut egui::Ui,
        activity: &mut Activity,
    ) -> Option<crate::SourceAction> {
        let configured = self
            .app
            .gui_config
            .source_roots()
            .ok()
            .unwrap_or_default()
            .to_vec();
        let snapshot_missing = self.app.database_state.snapshot().is_none();
        self.poll_saved_source_history(ui.ctx(), snapshot_missing);
        let snapshot = self.app.database_state.snapshot();
        let source_state = crate::source_state::merge_configured_sources(
            &configured,
            snapshot
                .map(|snapshot| snapshot.source_views.as_slice())
                .or_else(|| self.saved_source_history.views()),
        );
        let archives = snapshot
            .map(|snapshot| snapshot.archives.clone())
            .unwrap_or_default();
        // The backend's source-level catalogue health, projected for display. A
        // source it has not answered for reads as unknown, never as healthy.
        let health_rows = crate::catalogue_health_ui::project_rows(
            &source_state.sources,
            snapshot
                .map(|snapshot| snapshot.source_health.as_slice())
                .or_else(|| self.saved_source_history.health())
                .unwrap_or(&[]),
        );
        let mut health_action = None;
        let busy = !self.source_action_available() || self.collection.preparing();
        let mut action = None;

        self.poll_remote_source_probes(ui.ctx());

        ui.label("Choose a games folder, then use the read-only preview to prepare safe import batches. You approve every import.");
        self.show_scope_loading(ui);
        if let Some(running) = &self.app.sources_ui.source_action {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(
                    crate::platform_source_actions::source_action_started_message(&running.action),
                );
            });
            if matches!(
                running.action,
                crate::platform_source_actions::SourceAction::BoundedImport(_)
            ) {
                ui.small("Bounded Apply is running without a root scan. Cancellation is available in Sources › Discovery until commit; it rolls back the batch. Counts and per-path reasons appear when it finishes. Leaving this page does not stop it.");
            } else {
                ui.small("The source worker is running. No incremental counts or cancellation are available. Results appear when it finishes; leaving this page does not stop it.");
            }
            if let Some((source, elapsed)) =
                archivefs_core::scummvm_detection::discovery_in_progress()
            {
                ui.label(format!(
                    "Looking for ScummVM game folders in {} ({} s). The first check of a large library can take about a minute; later scans reuse the result while nothing changes.",
                    source.display(),
                    elapsed.as_secs()
                ));
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        if let Some(feedback) = &self.app.feedback {
            ui.label(format!("Latest action: {}", feedback.message));
            if crate::library_busy::is_plain(&feedback.message)
                && let Some(details) = &feedback.more_information
            {
                ui.weak(format!("Details: {details}"));
            }
            if let Some(warning) = &feedback.warning {
                ui.label(warning);
            }
        }
        if let Some(message) = &self.collection.refusal {
            ui.label(message);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Add game folder");
            if ui
                .add_enabled(!busy, egui::Button::new("Add source"))
                .clicked()
            {
                crate::ui::picker::request(
                    ui.ctx(),
                    egui::Id::new("blue_add_source"),
                    crate::ui::picker::PickRequest::folder("Choose a games folder to add"),
                );
            }
            if let Some(path) = crate::ui::picker::take(ui.ctx(), egui::Id::new("blue_add_source"))
            {
                action = Some(crate::SourceAction::Add(path));
            }
            if ui
                .add_enabled(
                    !busy && !source_state.sources.is_empty(),
                    egui::Button::new("Scan all enabled"),
                )
                .clicked()
            {
                action = Some(crate::SourceAction::ScanAll);
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Reload saved status"))
                .clicked()
            {
                self.app.start_database_action(ui.ctx().clone(), false);
            }
            if ui
                .selectable_label(!self.sources_discovery, "Configured folders")
                .clicked()
            {
                self.sources_discovery = false;
            }
            if ui
                .selectable_label(self.sources_discovery, "Discovery")
                .clicked()
            {
                self.sources_discovery = true;
            }
        });

        // A folder that needs review blocks scanning and every Missing report,
        // so say so right here, in one line, without pushing provider setup down.
        // Nothing is drawn unless a folder actually needs review.
        if !self.sources_discovery {
            health_action = crate::catalogue_health_ui::show_review_banner(
                ui,
                &health_rows,
                busy || self.app.database_state.is_loading(),
            );
        }

        // Provider setup lives on this page, directly below the primary
        // "Add source" row so that action stays visible.
        ui.separator();
        if !self.sources_discovery {
            self.show_artwork_provider_setup(ui, activity);
        }
        ui.separator();

        if self.sources_discovery {
            self.show_collection_report(ui);
            self.show_native_discovery_candidates(ui, busy, &mut action);
        } else if source_state.sources.is_empty() {
            crate::ui::components::card(ui, |ui| {
                ui.heading("No game folders configured");
                ui.label("Choose an existing folder to add it. EmuWiz will not move, rename or scan anything until you request it.");
            });
        } else {
            // The full health section sits in the page flow, above the folder
            // list, not inside the list's own (short) scroll area where it would
            // collapse to a sliver once provider setup takes the page.
            // The answer to "Check this folder" shows here too, by its button.
            if let Some(feedback) = &self.app.feedback
                && feedback.message.starts_with("Folder confirmed: ")
            {
                ui.label(&feedback.message);
            }
            {
                let row_view = self
                    .app
                    .sources_ui
                    .catalogue_row_check
                    .view(self.app.database_generation.0);
                let full = crate::catalogue_health_ui::show_health_section(
                    ui,
                    &health_rows,
                    &row_view,
                    busy || self.app.database_state.is_loading(),
                );
                health_action = full.or(health_action.take());
            }
            ui.add_space(8.0);
            // The page itself scrolls. A nested scroll area here collapsed to a
            // sliver once provider setup and the health section took the page.
            ui.vertical(|ui| {
                for source in &source_state.sources {
                    ui.push_id(&source.path, |ui| {
                        self.show_native_source_card(
                            ui,
                            source,
                            &archives,
                            busy,
                            source_state.catalogue_available,
                            &mut action,
                        );
                    });
                }
            });
        }
        self.app.apply_health_action(ui.ctx(), health_action);
        action
    }

    fn show_native_source_card(
        &mut self,
        ui: &mut egui::Ui,
        source: &SourceFolderView,
        archives: &[archivefs_core::PersistedArchive],
        busy: bool,
        catalogue_available: bool,
        action: &mut Option<crate::SourceAction>,
    ) {
        crate::ui::components::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(source.path.display().to_string());
                crate::ui::components::status_badge(
                    ui,
                    source_availability_label(source.availability),
                    source_availability_tone(source.availability),
                );
                crate::ui::components::status_badge(
                    ui,
                    if source.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    if source.enabled {
                        crate::ui::components::StatusTone::Info
                    } else {
                        crate::ui::components::StatusTone::Pending
                    },
                );
            });
            ui.label(format!(
                "Source type: {} · Role: {}",
                source_type_label(source),
                source.role.label()
            ));
            egui::Grid::new(("v2_source_facts", &source.path))
                .num_columns(2)
                .spacing([14.0, 5.0])
                .show(ui, |ui| {
                    ui.weak("Availability");
                    ui.label(source_availability_detail(source));
                    ui.end_row();
                    ui.weak("Last scan");
                    let history_loaded = scan_history_loaded(source, catalogue_available);
                    ui.label(source.last_scan_at.as_deref().unwrap_or(if history_loaded {
                        "Not scanned yet"
                    } else {
                        SCAN_HISTORY_NOT_LOADED
                    }));
                    ui.end_row();
                    ui.weak("Scan status");
                    ui.label(if history_loaded {
                        source_scan_label(source.last_scan_status)
                    } else {
                        SCAN_HISTORY_NOT_LOADED
                    });
                    ui.end_row();
                    ui.weak("Game/media count");
                    ui.label(source.last_archive_count.map_or_else(
                        || {
                            if history_loaded {
                                "Not available".into()
                            } else {
                                SCAN_HISTORY_NOT_LOADED.into()
                            }
                        },
                        |count| count.to_string(),
                    ));
                    ui.end_row();
                    ui.weak("Remote health");
                    if let Some(result) = self.remote_probe_results.get(&source.path) {
                        ui.label(remote_availability_detail(result));
                    } else if self.remote_probe_jobs.contains_key(&source.path) {
                        ui.label("Checking backing availability…");
                    } else {
                        ui.label("Not checked");
                    }
                    ui.end_row();
                    ui.weak("Platform hint");
                    ui.label(crate::source_state::source_platform_value_label(
                        &crate::source_state::source_platform_state(source, archives),
                    ));
                    ui.end_row();
                });
            if let Some(error) = &source.last_scan_error {
                crate::ui::components::technical_details(
                    ui,
                    ("v2_source_error", &source.path),
                    |ui| {
                        ui.label(error);
                    },
                );
            }
            if let Some(result) = self.remote_probe_results.get(&source.path) {
                ui.horizontal_wrapped(|ui| {
                    crate::ui::components::status_badge(
                        ui,
                        remote_availability_label(result.availability),
                        remote_availability_tone(result.availability),
                    );
                    ui.label(remote_availability_detail(result));
                });
                crate::ui::components::technical_details(
                    ui,
                    ("v2_remote_source_probe", &source.path),
                    |ui| {
                        ui.label(format!("Probe latency: {} ms", result.latency_ms));
                        ui.label(format!("Bounded bytes read: {}", result.bytes_probed));
                        ui.label(format!("Timestamp: {}", result.timestamp_unix_seconds));
                        ui.label(format!("Provenance: {}", result.provenance));
                        ui.label(format!("Failure class: {:?}", result.error_category));
                        if let Some(error) = &result.error {
                            ui.label(format!("Detail: {error}"));
                        }
                    },
                );
            }
            ui.horizontal_wrapped(|ui| {
                let probing = self.remote_probe_jobs.contains_key(&source.path);
                if ui
                    .add_enabled(
                        !probing,
                        egui::Button::new(if probing {
                            "Checking backing…"
                        } else {
                            "Check backing availability"
                        }),
                    )
                    .clicked()
                {
                    self.start_remote_source_probe(source.path.clone(), ui.ctx().clone());
                }
                let label = if source.availability == SourceAvailability::Available {
                    "Scan this folder"
                } else {
                    "Reconnect and scan"
                };
                if ui
                    .add_enabled(!busy && source.enabled, egui::Button::new(label))
                    .clicked()
                {
                    *action = Some(crate::SourceAction::ScanOne(source.path.clone()));
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(if source.enabled { "Disable" } else { "Enable" }),
                    )
                    .clicked()
                {
                    *action = Some(crate::SourceAction::SetEnabled {
                        path: source.path.clone(),
                        enabled: !source.enabled,
                    });
                }
            });
        });
    }

    fn start_remote_source_probe(&mut self, path: PathBuf, context: egui::Context) {
        if self.remote_probe_jobs.contains_key(&path) {
            return;
        }
        let request =
            RemoteSourceProbeRequest::new(&path).with_provenance("configured EmuWiz source path");
        let (sender, receiver) = mpsc::channel();
        self.remote_probe_jobs.insert(path, receiver);
        crate::gui_v2::backend::spawn_worker(move || {
            let result = archivefs_core::remote_source_health::probe_remote_source(&request);
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn poll_remote_source_probes(&mut self, context: &egui::Context) {
        let paths: Vec<PathBuf> = self.remote_probe_jobs.keys().cloned().collect();
        for path in paths {
            let Some(receiver) = self.remote_probe_jobs.get(&path) else {
                continue;
            };
            match receiver.try_recv() {
                Ok(result) => {
                    self.remote_probe_jobs.remove(&path);
                    self.remote_probe_results.insert(path, result);
                    context.request_repaint();
                }
                Err(TryRecvError::Disconnected) => {
                    self.remote_probe_jobs.remove(&path);
                    context.request_repaint();
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    fn show_native_discovery_candidates(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        action: &mut Option<crate::SourceAction>,
    ) {
        let crate::DatabaseState::Ready {
            snapshot,
            last_scan_summary: Some(summary),
        } = &self.app.database_state
        else {
            return;
        };
        if !native_collection::latest_saved_scan(snapshot)
            .is_some_and(|scan| scan.scan_run_id == summary.scan_run_id)
        {
            return;
        }
        egui::CollapsingHeader::new("Add a folder from the retained discovery sample").show(ui, |ui| {
        ui.label("A bounded sample, not a total. Adding a source saves its location; it does not scan it or manually classify its contents.");
        let mut candidates = summary
            .ingestion_recognised_sample
            .iter()
            .chain(summary.ingestion_skipped.iter())
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.path.cmp(&right.path));
        candidates.dedup_by(|left, right| left.path == right.path);
        egui::ScrollArea::vertical()
            .id_salt("v2_source_discovery")
            .show(ui, |ui| {
                for candidate in candidates.into_iter().take(200) {
                    ui.push_id(&candidate.path, |ui| {
                        crate::ui::components::card(ui, |ui| {
                            ui.strong(candidate.path.display().to_string());
                            ui.label(format!(
                                "{} · {}",
                                discovery_container_label(&candidate.container),
                                candidate
                                    .platform_hint
                                    .as_deref()
                                    .unwrap_or("Platform not identified")
                            ));
                            ui.label(&candidate.explanation);
                            let root = candidate.path.parent().map(Path::to_path_buf);
                            if let Some(root) = root
                                && ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new("Add this folder as a source"),
                                    )
                                    .clicked()
                            {
                                *action = Some(crate::SourceAction::Add(root));
                            }
                        });
                    });
                }
            });
        });
    }

    /// The person has no catalogue at all, as far as that is known.
    pub(super) fn has_no_catalogue(&self) -> bool {
        let page = self.app.sources_ui.dat_sources_page.as_ref();
        page.is_some_and(crate::dat_sources_page::DatSourcesPageState::has_no_catalogue)
    }

    /// See [`crate::dat_sources_page::DatSourcesPageState::lists_without_system`].
    pub(super) fn lists_without_system(&self) -> Option<u64> {
        let page = self.app.sources_ui.dat_sources_page.as_ref()?;
        page.lists_without_system()
    }

    /// The one status, on the catalogue page and in Activity. Returns what
    /// is not done here: a step of identification, or a page to open.
    pub(super) fn show_workflow_status(
        &mut self,
        ui: &mut egui::Ui,
        identification: crate::workflow_status_view::Identification,
        part: crate::workflow_status_view::StatusPart,
    ) -> Option<crate::workflow_status_view::Ask> {
        use crate::workflow_status_view::{Ask, StatusPart};
        use archivefs_core::dat::workflow_status::Step;
        // Without a settings folder the page below says so.
        self.app.ensure_dat_sources_page_loaded().ok()?;
        let page = self.app.sources_ui.dat_sources_page.as_mut()?;
        let counting_again = identification.updating || page.counting_catalogues();
        let library = identification.library;
        if part == StatusPart::Top {
            page.note_outcome_of_suggested(identification.by_system.as_ref());
            page.note_system_tallies(identification.tallies.as_ref());
        }
        let status = page.workflow_status(identification);
        let list = &mut self.app.sources_ui.dat_sources_ui;
        if list.local_source_status == crate::dat_sources_page::LocalDatStatusFilter::NeedsSystem {
            // While it counts anew, the list stays.
            list.counting_again = counting_again;
            list.needs_system = needs_system(&status).or(list.needs_system.take());
        }
        let ui_state = &mut self.status_ui;
        ui_state.updates_on_page = part == StatusPart::Details;
        ui_state.unsaved = page.is_dirty();
        ui_state.counting = page.counting_catalogues();
        let ask = if matches!(part, StatusPart::Details | StatusPart::ActivityDetails) {
            crate::workflow_status_view::show_details(ui, &status, ui_state)
        } else if part == StatusPart::Offers {
            crate::workflow_status_view::show_offers(ui, &status, ui_state, part)
        } else {
            let ask = crate::workflow_status_view::show(ui, &status, ui_state, part, library);
            let (said, removed) = (page.status_said(), page.just_removed());
            let outcome = page.outcome_of_suggested();
            let way_back = crate::workflow_status_view::show_way_back(
                ui,
                said,
                removed,
                if page.pack_just_used() {
                    Some(Ask::UndoPack)
                } else {
                    page.named_systems_just_used()
                        .then_some(Ask::UndoNamedSystems)
                },
                outcome.filter(|_| page.named_systems_just_used()),
            );
            crate::workflow_status_view::show_not_added(ui, page.not_added());
            ask.or(way_back)
        }?;
        match &ask {
            Ask::Cancel => {
                page.apply(crate::dat_sources_page::DatSourcesPageAction::CancelJob);
                None
            }
            Ask::Step(step) => {
                let done = page.take_status_step(step);
                if *step == Step::ChooseSystems {
                    let list = &mut self.app.sources_ui.dat_sources_ui;
                    list.needs_system = needs_system(&status);
                    list.show_needs_system();
                }
                if *step == Step::ShowUnused {
                    let list = &mut self.app.sources_ui.dat_sources_ui;
                    list.local_source_query.clear();
                    list.local_source_status =
                        crate::dat_sources_page::LocalDatStatusFilter::Unassigned;
                    list.show_unassigned_local_dat_sources = true;
                    list.go_to_local_source = true;
                }
                // Reading again also counts the library again.
                (!done || *step == Step::ReadAgain).then_some(ask)
            }
            Ask::FindCatalogue(id) => {
                self.app.sources_ui.dat_sources_ui.show_entry(id);
                Some(ask)
            }
            Ask::Pause => Some(ask),
            Ask::UseSystem { id, system } => {
                page.use_system_named_in_header(id, system);
                None
            }
            Ask::FileChosen { id, path } => {
                page.use_file(id.clone(), path.clone());
                None
            }
            Ask::FolderChosen { gone, chosen } => {
                page.use_folder(gone.clone(), chosen.clone());
                None
            }
            Ask::UndoPack => {
                page.apply(crate::dat_sources_page::DatSourcesPageAction::UndoTosecPackUpdate);
                None
            }
            Ask::UndoNamedSystems => {
                page.undo_named_systems();
                None
            }
            Ask::UndoRemoval(batch) => {
                page.undo_removal(batch);
                None
            }
        }
    }

    /// The catalogue page, for History's Undo of removed entries.
    pub(super) fn dat_page(&mut self) -> Option<&mut crate::dat_sources_page::DatSourcesPageState> {
        self.app.ensure_dat_sources_page_loaded().ok()?;
        self.app.sources_ui.dat_sources_page.as_mut()
    }

    /// Whether the catalogue page goes to its list when it is drawn next.
    #[cfg(test)]
    pub(super) fn jump_to_catalogues(&mut self) -> &mut bool {
        &mut self.app.sources_ui.dat_sources_ui.go_to_local_source
    }

    /// The system the catalogue page is opened for.
    pub(super) fn dat_page_system(&mut self, platform: Option<String>) {
        self.app.sources_ui.dat_sources_ui.for_system = platform;
    }

    pub(super) fn show_dat_sources(
        &mut self,
        ui: &mut egui::Ui,
        activity: &mut Activity,
        part: crate::dat_sources_page::front::DatPagePart,
    ) -> Option<Route> {
        use crate::dat_sources_page::front::DatPagePart;
        self.app
            .navigate_to_sources_tab(crate::navigation::SourcesTab::Dats);
        app_polling::start_view_gated_work(&mut self.app, ui.ctx());
        self.app.show_dat_sources_page_mode(ui, false, part);
        if part == DatPagePart::Details {
            self.app.sources_ui.dat_duel.show_section(ui);
        }
        self.observe_dat_activity(activity);
        (self.app.view == crate::navigation::MainView::CheckGames).then(|| {
            self.app
                .sources_ui
                .dat_sources_ui
                .simple
                .platform()
                .map(|p| Route::PlatformCheck(p.to_string()))
                .unwrap_or(Route::Section(Section::Check))
        })
    }

    pub(super) fn show_cheats(
        &mut self,
        ui: &mut egui::Ui,
        selected: Option<&crate::gui_v2::library::Game>,
        activity: &mut Activity,
    ) -> Option<Route> {
        let Some(game) = selected else {
            crate::ui::components::card(ui, |ui| {
                ui.heading("Select a game first");
                ui.label("Open a game from Games, then choose Mods & Patches to review its gameplay codes.");
                ui.label("No cheat is changed by browsing; original game files stay untouched.");
            });
            return None;
        };
        if game.platform.eq_ignore_ascii_case("ScummVM") {
            return self
                .scummvm_trainer
                .show(ui, &game.archive.absolute_path, &game.title)
                .then_some(Route::Section(Section::History));
        }
        // Read-only DCP review keeps existing emulator cheat controls below.
        if super::dreamcast_ipbin::applies(game) {
            ui.collapsing("Dreamcast IP.BIN & DCP inspection", |ui| {
                super::dreamcast_ipbin::show(ui, game);
            });
        }
        if let Some(finished) = self
            .app
            .poll_retained_cheat_adapters(&game.archive.absolute_path)
        {
            let job = activity.queue(
                &format!("Cheat task: {finished}"),
                Route::Section(Section::History),
                false,
            );
            activity.start(job);
            activity.finish(
                job,
                "The task ended. History shows what it recorded.".into(),
                None,
            );
        }
        // The game on this page is the game the readiness checks belong to
        // (also when it was reached from the Cheats centre, not Game
        // details), and Play's pick is read from the one launch input the
        // window already remembers: no plan is built here every frame.
        // Its catalogue results are still being read: no plan without them.
        if game.checks_pending {
            super::browse_play::pending_answer(ui);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
            return None;
        }
        let shown = self.readiness_for_cheats(ui.ctx(), game);
        self.app
            .take_play_pick(&game.archive.absolute_path, Some(&*shown));
        if let Some(why) = self.readiness_error() {
            self.app
                .note_play_check_failed(&game.archive.absolute_path, &why);
        }
        self.app
            .open_catalogued_cheats_workspace(ui.ctx(), &game.archive);
        // Same stale-target refresh as Classic's reconcile step.
        self.app
            .refresh_cheat_workflow_after_target_change(ui.ctx(), Some(&*shown));
        if let Some(retained) = self
            .app
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.archive_path != game.archive.absolute_path)
        {
            // A task for another game is still running: its controls must
            // never appear under this game's title.
            ui.label(format!(
                "{} is still being worked on. Its cheat controls return when you reopen that game; this game's appear when the work finishes.",
                retained.display_name
            ));
            return None;
        }
        let Some(workflow) = self.app.cheat_workflow.as_ref() else {
            if game.archive.last_verified_missing_at.is_some() {
                crate::ui::components::banner(
                    ui,
                    "This game's file is missing",
                    "The last scan could not find this game's file, so cheats cannot be matched to it. Reconnect its folder and scan it again; no files were changed.",
                    crate::ui::components::StatusTone::Warning,
                );
                return None;
            }
            if !game.identified {
                crate::ui::components::banner(
                    ui,
                    "This game needs identifying first",
                    "We need to identify this game before cheats or mods can be matched safely. No files were changed.",
                    crate::ui::components::StatusTone::Warning,
                );
                if ui.button("Review identity").clicked() {
                    return Some(Route::ReviewIdentity(game.archive.id));
                }
                ui.collapsing("Details", |ui| {
                    ui.label(
                        "The cheat workspace could not be bound to the loaded library record.",
                    );
                });
                return None;
            }
            crate::ui::components::banner(
                ui,
                "Cheats are not ready for this game",
                "EmuWiz could not bind this selection to the loaded library record. Refresh the library and try again; no files were changed.",
                crate::ui::components::StatusTone::Warning,
            );
            return None;
        };
        // Loose ADF trainers are exact-image previews, never WHDLoad CUSTOM
        // options or a generic RetroArch install. Keep the current launch choice.
        let library_says_amiga =
            archivefs_core::canonical_platform_for_alias(game.system_name()) == Some("Amiga");
        if crate::cheats_mods::adf_trainer::is_candidate(&game.archive.absolute_path)
            || crate::cheats_mods::adf_trainer::is_ipf_candidate(
                &game.archive.absolute_path,
                library_says_amiga,
            )
        {
            if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                crate::cheats_mods::adf_trainer::show(
                    ui,
                    &game.archive.absolute_path,
                    &workflow.display_name,
                    library_says_amiga,
                    &mut workflow.adf_trainer,
                );
            }
            return None;
        }
        ui.label(format!(
            "On the bench: {} · {}",
            game.title,
            game.system_name()
        ));
        ui.label(match workflow.adapter.display_name() {
            Some(adapter) => format!("Cheat controls ready for {adapter}"),
            None => "This game has no automatic cheat location yet".to_string(),
        });
        let live = match &self.app.state {
            LoadState::Ready(data) => Some(data.as_ref()),
            LoadState::Loading { previous, .. } => previous.as_deref(),
            LoadState::Error(_) => None,
        };
        // The shared controller rejects overlapping requests as a second line
        // of defence. Also disable its submit controls while any cheat worker
        // is active so a double click is visibly refused at the v2 surface.
        let busy = cheat_activity_state(self.app.cheat_workflow.as_ref()).is_some();
        let flycast_launch = self.app.flycast_cheat_launch_view(live);
        let rpcs3_selection = self.app.rpcs3_cheat_selection(live);
        if let Some(workflow) = self.app.cheat_workflow.as_mut() {
            workflow.flycast.launch = Some(flycast_launch);
            workflow.rpcs3.selection = Some(rpcs3_selection);
        }
        let action = crate::cheats_mods_preview::show_cheats_mods_page(
            ui,
            self.app.cheat_workflow.as_mut(),
            &self.app.emulator_readiness.retroarch_profiles,
            &self.app.emulator_readiness.pcsx2_profiles,
            &self.app.emulator_readiness.dolphin_profiles,
            &self.app.emulator_readiness.xenia_profiles,
            live,
            self.app.database_state.snapshot(),
            &self.app.history,
            busy,
            &mut self.app.clipboard,
            &mut self.app.dolphin_texture_mod,
            &mut self.app.local_mod_package,
        );
        let mut library = live
            .map(|data| {
                data.records
                    .iter()
                    .map(
                        |record| archivefs_core::patch_manager::UserCheatLibraryGame {
                            game_id: record.mount_plan.archive.path.display().to_string(),
                            title: record
                                .metadata
                                .title
                                .clone()
                                .unwrap_or_else(|| record.identity.display_name.clone()),
                            platform: record
                                .metadata
                                .platform
                                .clone()
                                .or_else(|| record.identity.platform.clone()),
                            region: record
                                .metadata
                                .region
                                .clone()
                                .or_else(|| record.identity.region.clone()),
                            serial: None,
                            title_id: None,
                            crc: None,
                            content_hash: record.identity.content_hash.clone(),
                        },
                    )
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // No loaded snapshot (a fresh session): the open game is still a game
        // an imported cheat file can match.
        let selected_id = game.archive.absolute_path.display().to_string();
        if !library.iter().any(|entry| entry.game_id == selected_id) {
            library.push(archivefs_core::patch_manager::UserCheatLibraryGame {
                game_id: selected_id,
                title: game.title.clone(),
                platform: game.archive.platform.clone(),
                region: None,
                serial: None,
                title_id: None,
                crc: None,
                content_hash: None,
            });
        }
        let selected_game = self.app.cheat_workflow.as_ref().map(|workflow| {
            (
                workflow.archive_path.display().to_string(),
                workflow.display_name.clone(),
            )
        });
        // A pending "Your cheat files" confirmation is validated with fresh,
        // non-blocking emulator discovery before the page can install.
        self.app.validate_pending_local_install_confirm(ui.ctx());
        let local_retroarch = self
            .app
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == crate::CheatEmulatorAdapter::RetroArch)
            // A stale emulator/core target withholds the context, which
            // cancels any local-file preview built for it.
            .filter(|workflow| {
                self.app
                    .cheat_route_target_is_current_cached(workflow, ui.ctx())
                    != Some(false)
            })
            .map(|workflow| {
                crate::local_cheat_install_context(
                    workflow,
                    &self.app.emulator_readiness.retroarch_profiles,
                )
            });
        let local_pcsx2 = self
            .app
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == crate::CheatEmulatorAdapter::Pcsx2)
            .and_then(|workflow| {
                crate::local_pcsx2_install_context(
                    workflow,
                    &self.app.emulator_readiness.pcsx2_profiles,
                )
            });
        let local_dolphin = self
            .app
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == crate::CheatEmulatorAdapter::Dolphin)
            .and_then(|workflow| {
                crate::local_dolphin_install_context(
                    workflow,
                    &self.app.emulator_readiness.dolphin_profiles,
                )
            });
        let local_xenia = self
            .app
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == crate::CheatEmulatorAdapter::Xenia)
            .map(|workflow| {
                crate::local_xenia_install_context(
                    workflow,
                    &self.app.emulator_readiness.xenia_profiles,
                )
            });
        ui.add_space(12.0);
        let context = ui.ctx().clone();
        self.app.user_cheat_import_page.show(
            ui,
            &context,
            &library,
            selected_game
                .as_ref()
                .map(|(id, title)| (id.as_str(), title.as_str())),
            self.app
                .cheat_workflow
                .as_ref()
                .and_then(|workflow| workflow.platform.as_deref()),
            local_retroarch.as_ref(),
            local_pcsx2.as_ref(),
            local_dolphin.as_ref(),
            local_xenia.as_ref(),
        );
        // A Dolphin install refused for another copy offers Emulator Setup.
        let action = if self.app.user_cheat_import_page.take_open_emulator_setup() {
            Some(crate::CheatWorkflowAction::OpenEmulatorSetup)
        } else {
            action
        };
        let destination = action.and_then(|action| self.handle_cheat_action(&context, action));
        self.observe_cheat_activity(activity);
        destination
    }

    pub(super) fn take_source_library_reload(&mut self) -> bool {
        std::mem::take(&mut self.source_library_reload)
    }

    /// Why the focused CUE disc's verification needs a re-check, whether one
    /// is running, and the last re-check's result for it.
    pub(super) fn disc_recheck_view(&self, path: &Path) -> Option<(String, bool, Option<String>)> {
        let snapshot = self.app.database_state.snapshot()?;
        let message = self
            .disc_recheck_message
            .as_ref()
            .filter(|(seen, _)| seen == path)
            .map(|(_, message)| message.clone());
        let running = self
            .disc_recheck_job
            .as_ref()
            .is_some_and(|(seen, _)| seen == path);
        match snapshot.disc_recheck.get(path) {
            Some(recheck) => Some((recheck.reason.clone(), running, message)),
            None => message.map(|message| (String::new(), running, Some(message))),
        }
    }

    /// Starts the explicit re-check of one CUE disc on a worker thread. Only
    /// that disc's sheet and files are re-hashed.
    pub(super) fn start_disc_recheck(&mut self, path: &Path) {
        if self.disc_recheck_job.is_some() {
            return;
        }
        let Some(snapshot) = self.app.database_state.snapshot() else {
            return;
        };
        let Some(recheck) = snapshot.disc_recheck.get(path).cloned() else {
            return;
        };
        let Ok(config) = archivefs_core::dat::sources::default_dat_sources_config_path() else {
            self.disc_recheck_message = Some((
                path.to_path_buf(),
                "The DAT sources list could not be found, so the disc cannot be re-checked.".into(),
            ));
            return;
        };
        let database = snapshot.database_path.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::gui_v2::backend::spawn_worker(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let message = crate::multidisc_launch_view::run_disc_recheck(
                &database, &config, &recheck, &cancel,
            );
            let _ = sender.send(message);
        });
        self.disc_recheck_message = None;
        self.disc_recheck_job = Some((path.to_path_buf(), receiver));
    }

    fn poll_disc_recheck(&mut self, context: &egui::Context) {
        let Some((path, receiver)) = self.disc_recheck_job.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok(message) => {
                self.disc_recheck_message = Some((path.clone(), message));
                self.disc_recheck_job = None;
                // Reload saved identities so Game Details, disc order and
                // Launch see the renewed (or unchanged) evidence.
                self.dat_identity_reload = true;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                context.request_repaint_after(std::time::Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.disc_recheck_message = Some((
                    path.clone(),
                    "The disc re-check stopped unexpectedly.".into(),
                ));
                self.disc_recheck_job = None;
            }
        }
    }

    pub(super) fn take_dat_identity_reload(&mut self) -> bool {
        std::mem::take(&mut self.dat_identity_reload)
    }

    /// Forget which platform the check page was aimed at, so the next arrival
    /// from a route applies its platform afresh.
    pub(super) fn leave_platform_check(&mut self) {
        self.platform_check_applied = None;
    }

    /// The existing platform-first Check My Games flow, opened on `platform`.
    /// Returns a route when the flow asks to leave (Advanced, View games).
    pub(super) fn show_platform_check(
        &mut self,
        ui: &mut egui::Ui,
        activity: &mut Activity,
        platform: &str,
    ) -> Option<Route> {
        if self.platform_check_applied.as_deref() != Some(platform) {
            self.app.open_platform_check(platform);
            self.platform_check_applied = Some(platform.to_string());
        }
        self.app.view = crate::navigation::MainView::CheckGames;
        app_polling::start_view_gated_work(&mut self.app, ui.ctx());
        self.app.show_dat_sources_page(ui);
        self.observe_dat_activity(activity);
        match self.app.view {
            crate::navigation::MainView::DatSources => Some(Route::Section(Section::Dat)),
            crate::navigation::MainView::Library => Some(Route::Section(Section::Games)),
            _ => None,
        }
    }

    pub(super) fn take_artwork_reload(&mut self) -> bool {
        std::mem::take(&mut self.artwork_reload)
    }

    pub(super) fn has_cheat_history(&self) -> bool {
        self.app.history.entries().any(|entry| {
            matches!(
                entry.action,
                crate::activity_history::ActivityAction::CheatSourceRetrieval
                    | crate::activity_history::ActivityAction::CheatPreview
                    | crate::activity_history::ActivityAction::CheatInstall
            )
        })
    }

    pub(super) fn prepare_blue_history(&mut self, active: bool) {
        super::bezel_history::prepare(&mut self.app, active);
    }

    pub(super) fn prepare_bezel_history(&mut self, ctx: &egui::Context, global: bool) -> bool {
        super::bezel_history::prepare_source(&mut self.app, ctx, global)
    }

    pub(super) fn show_bezel_history(&mut self, ui: &mut egui::Ui, global: bool) -> bool {
        super::bezel_history::show(ui, &mut self.app, global)
    }

    /// Gold's shared Undo records that are not cheats: bezel Undo and Undo
    /// whose record type could not be established. Labels come from Gold.
    fn undo_activity(&self) -> Vec<&crate::activity_history::HistoryEntry> {
        self.app
            .history
            .entries()
            .filter(|entry| {
                matches!(
                    entry.action,
                    crate::activity_history::ActivityAction::BezelUndo
                        | crate::activity_history::ActivityAction::Undo
                )
            })
            .collect()
    }

    pub(super) fn has_undo_activity(&self) -> bool {
        !self.undo_activity().is_empty()
    }

    pub(super) fn show_undo_activity(&self, ui: &mut egui::Ui) {
        let entries = self.undo_activity();
        if entries.is_empty() {
            return;
        }
        ui.heading("Undo activity");
        activity_cards(ui, "undo-activity", entries);
    }

    pub(super) fn show_cheat_history(&self, ui: &mut egui::Ui) -> bool {
        let entries = self
            .app
            .history
            .entries()
            .filter(|entry| {
                matches!(
                    entry.action,
                    crate::activity_history::ActivityAction::CheatSourceRetrieval
                        | crate::activity_history::ActivityAction::CheatPreview
                        | crate::activity_history::ActivityAction::CheatInstall
                )
            })
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return false;
        }
        ui.heading("Cheat activity");
        if let crate::StartupSharedRecoveryState::Done(recovered) =
            &self.app.startup_shared_recovery
            && !recovered.is_empty()
        {
            ui.label(format!(
                "Startup check examined {} install(s) EmuWiz was interrupted in; see the lines below. Undo for a recovered install is in the shared history, never automatic.",
                recovered.len()
            ));
        }
        activity_cards(ui, "cheat-history", entries);
        let undo_available = self.app.cheat_workflow.as_ref().is_some_and(|workflow| {
            matches!(
                workflow.transaction,
                crate::CheatTransactionState::Result { .. }
            )
        });
        if undo_available {
            ui.label("Undo is available from the reviewed result in Mods & Patches.");
            ui.button("Open Mods & Patches to review undo").clicked()
        } else {
            ui.label("Undo is unavailable unless the selected adapter produced a recoverable transaction.");
            false
        }
    }

    pub(super) fn prepare_scummvm_trainer_history(
        &mut self,
        ctx: &egui::Context,
        folder: Option<&Path>,
    ) -> bool {
        self.scummvm_trainer.prepare_history(ctx, folder)
    }

    pub(super) fn show_scummvm_trainer_history(
        &mut self,
        ui: &mut egui::Ui,
        folder: Option<&Path>,
    ) {
        self.scummvm_trainer.show_history(ui, folder);
    }

    pub(super) fn show_metadata_tools(
        &mut self,
        ui: &mut egui::Ui,
        selected: Option<(
            i64,
            &archivefs_core::PersistedArchive,
            &str,
            Option<&archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
        )>,
        activity: &mut Activity,
    ) -> bool {
        let context = ui.ctx().clone();
        let mut changed = false;
        ui.collapsing("ScreenScraper provider setup", |ui| {
            crate::screenscraper_page::show_screen_scraper_settings(
                ui,
                &mut self.app.screenscraper_page,
                self.app.screenscraper_enrichment.is_running(),
            );
        });
        if let Some((game_id, archive, title, existing)) = selected {
            let path = archive.absolute_path.as_path();
            self.select(path);
            let record = match &self.app.state {
                LoadState::Ready(data) => data
                    .records
                    .iter()
                    .find(|record| record.mount_plan.archive.path == path),
                LoadState::Loading { previous, .. } => previous.as_ref().and_then(|data| {
                    data.records
                        .iter()
                        .find(|record| record.mount_plan.archive.path == path)
                }),
                LoadState::Error(_) => None,
            }
            .cloned();
            {
                // What the row on screen says was accepted, not another copy.
                let existing = existing.cloned();
                // The Blue window holds no live records: the library row is
                // the game, as it is for the cheat library above.
                let subject = record.as_ref().map_or_else(
                    || {
                        crate::screenscraper_enrichment_page::EnrichmentSubject::from_library_row(
                            path.to_path_buf(),
                            title,
                            existing.as_ref(),
                        )
                    },
                    crate::screenscraper_enrichment_page::EnrichmentSubject::from_record,
                );
                let action = crate::screenscraper_enrichment_page::show(
                    ui,
                    &mut self.app.screenscraper_enrichment,
                    &self.app.screenscraper_page,
                    &subject,
                    game_id,
                    Some(archive),
                    existing.as_ref(),
                );
                if let Some(action) = action {
                    use crate::screenscraper_enrichment_page::ScreenScraperEnrichmentAction as Act;
                    let what = match &action {
                        Act::Apply { .. } => "Applying metadata",
                        Act::Undo { .. } | Act::UndoBatch { .. } => "Undoing metadata",
                    };
                    let job = activity.queue(what, self.selected_route(), false);
                    activity.start(job);
                    match action {
                        Act::Apply {
                            values, receipt, ..
                        } => {
                            // By id, and only if the game and its earlier
                            // accepted metadata are still what the person
                            // saw when the look-up started.
                            let looked_up = self.app.screenscraper_enrichment.looked_up.clone();
                            let (expected, prior) = looked_up
                                .as_ref()
                                .map_or((archive, existing.as_ref()), |seen| {
                                    (&seen.archive, seen.prior.as_ref())
                                });
                            self.app.apply_screenscraper_enrichment_if_current(
                                context, expected, prior, values, receipt,
                            );
                        }
                        Act::Undo {
                            archive_id,
                            receipt,
                        } => {
                            self.app
                                .undo_screenscraper_enrichment(context, archive_id, &receipt);
                        }
                        Act::UndoBatch { applied } => {
                            self.app.undo_screenscraper_batch(context, &applied);
                        }
                    }
                    let feedback = self.app.feedback.as_ref();
                    let error = feedback
                        .filter(|feedback| !feedback.succeeded)
                        .map(|feedback| feedback.message.clone());
                    activity.finish(
                        job,
                        feedback.map_or_else(String::new, |feedback| feedback.message.clone()),
                        error,
                    );
                    changed = feedback.is_some_and(|feedback| feedback.succeeded);
                }
            }
        }
        self.observe_metadata_activity(activity);
        changed
    }

    /// Native Artwork & Metadata provider setup. Provider workers and
    /// configuration state remain owned by their existing backends; this page
    /// only projects their status and dispatches their typed actions.
    pub(super) fn show_artwork_provider_setup(
        &mut self,
        ui: &mut egui::Ui,
        activity: &mut Activity,
    ) {
        let context = ui.ctx().clone();
        ui.heading("Artwork and metadata providers");
        ui.label("Provider status is read from the existing cache and provider snapshots. EmuWiz does not guess matches or show credentials.");
        crate::ui::components::card(ui, |ui| {
            ui.strong("Provider status");
            ui.horizontal_wrapped(|ui| {
                ui.label("Local artwork");
                ui.label("RomM");
                ui.label("ES-DE");
                ui.label("ScreenScraper");
            });
            ui.label("Credentials: RomM token file when configured · ScreenScraper credentials for online lookup");
            ui.weak("Open Provider setup below for configuration, health details, errors, and provenance.");
        });

        ui.collapsing("Provider setup", |ui| {

        crate::ui::components::card(ui, |ui| {
            ui.strong("Local artwork");
            ui.label("Configured locally · no credentials required · cached platform artwork is loaded on demand.");
            self.app.artwork_media.platform_artwork.prepare_settings(&context);
            ui.collapsing("Configure local artwork", |ui| {
                if let Some(action) = self.app.artwork_media.platform_artwork.show(ui) {
                    self.app
                        .artwork_media
                        .platform_artwork
                        .dispatch(context.clone(), action);
                }
            });
        });

        self.app.artwork_media.es_de_media.start(context.clone());
        self.app.artwork_media.es_de_media.poll();
        crate::ui::components::card(ui, |ui| {
            ui.strong("ES-DE");
            ui.label("Local provider · no credentials required · discovered only when this page is opened.");
            match self.app.artwork_media.es_de_media.state() {
                crate::es_de_media_state::EsDeProviderState::NotStarted => {
                    ui.label("Not configured");
                }
                crate::es_de_media_state::EsDeProviderState::Loading => {
                    ui.label("Checking ES-DE…");
                }
                crate::es_de_media_state::EsDeProviderState::Ready(snapshot) => {
                    let entries: usize = snapshot.indexes.iter().map(|index| index.entries.len()).sum();
                    ui.label(format!("Ready · {entries} indexed artwork/media entries"));
                    ui.label(format!("Generation: {} · provenance: {}", snapshot.generation, snapshot.root.display()));
                }
                crate::es_de_media_state::EsDeProviderState::Error(error) => {
                    ui.label("Unavailable");
                    ui.weak(error);
                }
            }
            if ui.button("Refresh ES-DE status").clicked() {
                self.app.artwork_media.es_de_media.refresh(context.clone());
            }
        });

        if self.app.romm_ui.snapshot.is_none() && self.app.romm_ui.operation.is_none() {
            self.app.start_romm_status_load(context.clone());
        }
        self.show_native_romm_provider(ui, &context);

        crate::ui::components::card(ui, |ui| {
            let state = &self.app.screenscraper_page;
            ui.strong("ScreenScraper");
            ui.label("Optional metadata provider · credentials required for lookup · identity remains independent.");
            ui.label(format!("Status: {} · configured: {}", state.status_text(), if state.is_configured() { "yes" } else { "no" }));
            if let Some(error) = state.last_error() {
                ui.weak(error);
            }
            ui.collapsing("Set up ScreenScraper", |ui| {
                crate::screenscraper_page::show_screen_scraper_settings(
                    ui,
                    &mut self.app.screenscraper_page,
                    self.app.screenscraper_enrichment.is_running(),
                );
            });
        });
        });

        self.observe_provider_activity(activity);
        self.observe_metadata_activity(activity);
    }

    /// One status overview over existing source/provider owners. It does not
    /// configure anything itself; every action opens the canonical setup page.
    pub(super) fn show_sources_providers_overview(&mut self, ui: &mut egui::Ui) -> Option<Route> {
        use super::sources_providers::{
            HubAction, ProviderCard, SourceGroup, SourceNature, SourceStatus,
        };

        crate::ui::components::card(ui, |ui| {
            ui.strong("Your RomM library");
            ui.label("Browse games on your RomM server. Read only — no downloads or changes.");
            if ui.button("Browse RomM library").clicked() {
                self.open_native_romm();
            }
        });
        ui.add_space(8.0);

        // The provider rows show real state, not "not checked": the same
        // background readers the Artwork page uses start here, and only when
        // they have not run yet (both are no-ops otherwise).
        let provider_context = ui.ctx().clone();
        self.app
            .artwork_media
            .es_de_media
            .start(provider_context.clone());
        self.app.artwork_media.es_de_media.poll();
        if self.app.romm_ui.snapshot.is_none() && self.app.romm_ui.operation.is_none() {
            self.app.start_romm_status_load(provider_context);
        }

        let mut cards = Vec::new();
        if let Some(page) = self.app.sources_ui.dat_sources_page.as_mut() {
            page.take_up_background_check();
        }
        let dat = self
            .app
            .sources_ui
            .dat_sources_page
            .as_ref()
            .map(|page| page.view());
        let mut dat_advanced = Vec::new();
        let (dat_status, dat_reason) = if let Some(view) = dat.as_ref() {
            dat_advanced.push(format!("validated_sources={}", view.rows.len()));
            dat_advanced.push("provider_id=dat-sources".into());
            dat_advanced.extend(view.rows.iter().map(|row| {
                format!(
                    "{} · {} · {:?}{}",
                    row.display_name,
                    row.path,
                    row.health_state,
                    if row.health_stale {
                        " · stale validation"
                    } else {
                        ""
                    }
                )
            }));
            dat_advanced.extend(view.managed_rows.iter().map(|row| {
                format!(
                    "{} · configured={} · installed={} · status={:?}",
                    row.source_label, row.configured, row.installed, row.status
                )
            }));
            super::sources_providers::dat_sources_status(
                &view.rows,
                view.managed_rows.iter().any(|row| row.installed),
            )
        } else {
            dat_advanced.push("The DAT registry has not been opened in this session.".into());
            (
                SourceStatus::NotChecked,
                "DAT status has not been checked here. Open DAT Sources to review the registry."
                    .into(),
            )
        };
        cards.push(ProviderCard {
            id: "dat-sources",
            group: SourceGroup::Identity,
            name: "DAT sources".into(),
            purpose: "Game identity and verification against trusted release data.".into(),
            status: dat_status,
            reason: dat_reason,
            nature: SourceNature::Local,
            action: Some("Manage DAT sources"),
            target: Some(HubAction::DatSources),
            advanced: dat_advanced,
        });

        let configured_roots = self
            .app
            .gui_config
            .source_roots()
            .ok()
            .unwrap_or_default()
            .to_vec();
        // The saved scan records are read here too (off the GUI thread), so a
        // folder with years of history is never called "not scanned yet" only
        // because this page opened before the library was loaded.
        let snapshot_missing = self.app.database_state.snapshot().is_none();
        self.poll_saved_source_history(ui.ctx(), snapshot_missing);
        let snapshot = self.app.database_state.snapshot();
        let folder_records = folder_records(
            snapshot.is_some() || self.saved_source_history.views().is_some(),
            matches!(self.saved_source_history, SavedSourceHistory::Unavailable),
        );
        let source_state = crate::source_state::merge_configured_sources(
            &configured_roots,
            snapshot
                .map(|snapshot| snapshot.source_views.as_slice())
                .or_else(|| self.saved_source_history.views()),
        );
        let roots = source_state
            .sources
            .iter()
            .map(|source| source.path.display().to_string())
            .collect::<Vec<_>>();
        let enabled_sources = source_state
            .sources
            .iter()
            .filter(|source| source.enabled)
            .collect::<Vec<_>>();
        // Folder availability alone is not catalogue health: a folder that is
        // reachable can still need a reviewed rebind, a scan, or a complete scan
        // before EmuWiz can trust what it knows about it. Read the backend's own
        // source health so this card never says Ready while any of that is open.
        let health_overall = crate::catalogue_health_ui::Overall::from_rows(
            &crate::catalogue_health_ui::project_rows(
                &source_state.sources,
                snapshot
                    .map(|snapshot| snapshot.source_health.as_slice())
                    .or_else(|| self.saved_source_history.health())
                    .unwrap_or(&[]),
            ),
        );
        let health_attention = crate::catalogue_health_ui::attention_summary(&health_overall);
        let local_status = if source_state.sources.is_empty() {
            SourceStatus::NeedsSetup
        } else if enabled_sources.is_empty() {
            SourceStatus::Disabled
        } else if enabled_sources
            .iter()
            .all(|source| source.availability == SourceAvailability::Available)
        {
            if health_attention.is_some() {
                SourceStatus::NeedsAttention
            } else if health_overall.unknown > 0 {
                SourceStatus::NotChecked
            } else {
                SourceStatus::Ready
            }
        } else if enabled_sources
            .iter()
            .any(|source| source.availability == SourceAvailability::ScanFailed)
        {
            SourceStatus::NeedsAttention
        } else {
            SourceStatus::Unavailable
        };
        cards.push(ProviderCard {
            id: "local-game-folders", group: SourceGroup::Local, name: "Game folders".into(),
            purpose: "Find games stored in folders you choose.".into(), status: local_status,
            reason: match local_status {
                SourceStatus::NeedsSetup => "No game folders are configured. Browsing remains available, but no local games are indexed yet.".into(),
                SourceStatus::Disabled => "Configured game folders are disabled.".into(),
                SourceStatus::Ready => format!("{} configured folder(s) are available and up to date.", enabled_sources.len()),
                SourceStatus::NotChecked => not_checked_reason(folder_records, enabled_sources.len()),
                SourceStatus::NeedsAttention => health_attention.clone().unwrap_or_else(|| "A recent scan needs review.".into()),
                _ => "At least one configured path is missing or cannot be read.".into(),
            }, nature: SourceNature::Local, action: Some(if local_status == SourceStatus::NotChecked && folder_records == FolderRecords::Read { "Scan folders" } else { "Manage local folders" }), target: Some(HubAction::LocalSources), advanced: roots,
        });

        let (local_art_status, local_art_reason) = match self.app.artwork_media.es_de_media.state()
        {
            crate::es_de_media_state::EsDeProviderState::Ready(snapshot)
                if snapshot
                    .indexes
                    .iter()
                    .any(|index| !index.entries.is_empty()) =>
            {
                let count: usize = snapshot
                    .indexes
                    .iter()
                    .map(|index| index.entries.len())
                    .sum();
                (
                    SourceStatus::Ready,
                    es_de_lists_reason(count, snapshot.indexes.len()),
                )
            }
            crate::es_de_media_state::EsDeProviderState::NotStarted
            | crate::es_de_media_state::EsDeProviderState::Loading => (
                SourceStatus::NotChecked,
                "Looking for artwork already in your collection.".into(),
            ),
            _ => (SourceStatus::Ready, NO_ES_DE_LISTS.into()),
        };
        cards.push(ProviderCard {
            id: "local-artwork",
            group: SourceGroup::Artwork,
            name: "Local artwork & metadata".into(),
            purpose: "Reuse media and metadata already present in your local collection.".into(),
            status: local_art_status,
            reason: local_art_reason,
            nature: SourceNature::Local,
            action: Some("Open Artwork"),
            target: Some(HubAction::ArtworkProviders),
            advanced: vec!["Local/project identity evidence remains authoritative.".into()],
        });
        cards.push(ProviderCard {
            id: "bundled-assets", group: SourceGroup::Local, name: "Bundled interface assets".into(),
            purpose: "Built-in EmuWiz icons and interface artwork; not a game identity or metadata provider.".into(),
            status: SourceStatus::Ready, reason: "Available offline.".into(), nature: SourceNature::Bundled,
            action: None, target: None, advanced: vec!["Bundled with the application.".into()],
        });

        let es_de_state = self.app.artwork_media.es_de_media.state();
        let (es_de_status, es_de_reason, es_de_advanced) = match es_de_state {
            crate::es_de_media_state::EsDeProviderState::NotStarted => (
                SourceStatus::NotChecked,
                "ES-DE has not been checked yet. Open Artwork to inspect the local ES-DE folder."
                    .into(),
                vec!["Expected local folder: ~/ES-DE".into()],
            ),
            crate::es_de_media_state::EsDeProviderState::Loading => (
                SourceStatus::NotChecked,
                "Checking local ES-DE metadata and media references.".into(),
                Vec::new(),
            ),
            crate::es_de_media_state::EsDeProviderState::Ready(snapshot) => {
                let count: usize = snapshot
                    .indexes
                    .iter()
                    .map(|index| index.entries.len())
                    .sum();
                (
                    if snapshot.warnings.is_empty() {
                        SourceStatus::Ready
                    } else {
                        SourceStatus::NeedsAttention
                    },
                    format!("Local ES-DE data contains {count} indexed artwork/media entries."),
                    vec![
                        format!("root={}", snapshot.root.display()),
                        format!("generation={}", snapshot.generation),
                        format!("warnings={:?}", snapshot.warnings),
                    ],
                )
            }
            crate::es_de_media_state::EsDeProviderState::Error(error) => {
                let status = if error.starts_with("ES-DE root is not configured") {
                    SourceStatus::NeedsSetup
                } else {
                    SourceStatus::Unavailable
                };
                let reason = if status == SourceStatus::NeedsSetup {
                    "The local ES-DE folder was not found. Check the path in your ES-DE setup."
                        .into()
                } else {
                    "ES-DE data could not be read. Review the reason under Advanced details.".into()
                };
                (status, reason, vec![format!("error={error}")])
            }
        };
        cards.push(ProviderCard {
            id: "es-de",
            group: SourceGroup::External,
            name: "ES-DE".into(),
            purpose: "Reuse local ES-DE metadata and artwork references where supported.".into(),
            status: es_de_status,
            reason: es_de_reason,
            nature: SourceNature::Local,
            action: Some("Check ES-DE in Artwork"),
            target: Some(HubAction::ArtworkProviders),
            advanced: es_de_advanced,
        });

        let scraper = &self.app.screenscraper_page;
        let scraper_status = match scraper.status() {
            crate::screenscraper_page::ScreenScraperUiStatus::Ready => SourceStatus::Ready,
            crate::screenscraper_page::ScreenScraperUiStatus::Testing
            | crate::screenscraper_page::ScreenScraperUiStatus::ConfiguredNotVerified => {
                SourceStatus::NotChecked
            }
            crate::screenscraper_page::ScreenScraperUiStatus::NotConfigured => {
                SourceStatus::NeedsSetup
            }
            crate::screenscraper_page::ScreenScraperUiStatus::AuthenticationError
            | crate::screenscraper_page::ScreenScraperUiStatus::QuotaExhausted
            | crate::screenscraper_page::ScreenScraperUiStatus::TemporarilyUnavailable
            | crate::screenscraper_page::ScreenScraperUiStatus::UnreadableAnswer
            | crate::screenscraper_page::ScreenScraperUiStatus::Offline => {
                SourceStatus::NeedsAttention
            }
        };
        let scraper_reason = if scraper_status == SourceStatus::NeedsSetup {
            super::sources_providers::screenscraper_missing_credentials_reason(
                !scraper.developer_id.trim().is_empty(),
                !scraper.developer_password.trim().is_empty(),
            )
        } else {
            match scraper.status() {
                crate::screenscraper_page::ScreenScraperUiStatus::Ready => match scraper.last_success_text() {
                    Some(when) => format!("Optional metadata lookup is ready when you choose to use it. Last successful connection: {when}."),
                    None => "Optional metadata lookup is ready when you choose to use it.".into(),
                },
                crate::screenscraper_page::ScreenScraperUiStatus::Testing => "Testing the ScreenScraper connection.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::AuthenticationError => "ScreenScraper rejected the configured credentials. Review the developer and optional user details.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::QuotaExhausted => "ScreenScraper has reached its request limit. Try again after the quota resets.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::TemporarilyUnavailable => "ScreenScraper is closed or could not be reached for now. Try again later.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::Offline => "ScreenScraper could not be reached. EmuWiz remains usable offline.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::ConfiguredNotVerified => "Credentials are saved; the connection has not been verified yet. Use Test connection in Settings.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::UnreadableAnswer => "EmuWiz could not read ScreenScraper's answer. Nothing was changed.".into(),
                crate::screenscraper_page::ScreenScraperUiStatus::NotConfigured => unreachable!(),
            }
        };
        cards.push(ProviderCard {
            id: "screenscraper",
            group: SourceGroup::Artwork,
            name: "ScreenScraper".into(),
            purpose: "Optional online metadata candidates; EmuWiz identity remains authoritative."
                .into(),
            status: scraper_status,
            reason: scraper_reason,
            nature: SourceNature::Remote,
            // Set-up is on this page, straight below (it used to send people
            // to the Artwork page, which sent them back here).
            action: None,
            target: None,
            advanced: vec![
                "provider_id=screenscraper".into(),
                "endpoint=https://www.screenscraper.fr/api2".into(),
                format!("configured={}", scraper.is_configured()),
                format!(
                    "last_success={}",
                    scraper.last_success_text().unwrap_or_else(|| "none".into())
                ),
                format!("raw_error={:?}", scraper.last_error()),
            ],
        });

        let romm = crate::romm_source::build_card_view(
            self.app.romm_ui.snapshot.as_deref(),
            self.app
                .romm_ui
                .operation
                .as_ref()
                .map(|running| &running.operation),
            self.app
                .romm_ui
                .operation
                .as_ref()
                .is_some_and(|running| running.cancellation_requested),
        );
        let romm_status = match romm.state_label.as_str() {
            "Ready" | "Ready (offline)" => SourceStatus::Ready,
            "Stale" => SourceStatus::Stale,
            "Disabled" => SourceStatus::Disabled,
            "Not configured" => SourceStatus::NeedsSetup,
            "Error" => SourceStatus::Problem,
            "Enabled, nothing imported yet" => SourceStatus::NeedsAttention,
            _ => SourceStatus::NotChecked,
        };
        let romm_reason = match romm.state_label.as_str() {
            "Stale" if romm.offline_browsing => "Using cached data. Refresh recommended.".into(),
            "Stale" => "RomM data is stale and may not be usable. Review the provider status.".into(),
            "Ready (offline)" => "Using the imported snapshot. RomM is currently unavailable; cached browsing still works.".into(),
            "Not configured" => "RomM address and read-only token are not configured. Configure them in Artwork.".into(),
            "Disabled" => "The RomM source is disabled. Enable it in RomM setup to refresh data.".into(),
            "Enabled, nothing imported yet" => "RomM is configured. Connect in the browser to see its games; no import is needed.".into(),
            "Error" => "RomM reported a problem. Review the provider details under Advanced.".into(),
            _ => "Connect in the RomM browser to see your server's games. Cached snapshots remain available separately.".into(),
        };
        // Saved, unvalidated URLs and arbitrary legacy diagnostics are not display evidence.
        let romm_advanced = vec![
            "provider_id=romm".into(),
            "Live browsing uses the existing RomM connection settings.".into(),
        ];
        cards.push(ProviderCard {
            id: "romm",
            group: SourceGroup::External,
            name: "RomM".into(),
            purpose: super::sources_providers::romm_purpose().into(),
            status: romm_status,
            reason: romm_reason,
            nature: SourceNature::Remote,
            action: Some("Browse RomM library"),
            target: Some(HubAction::RommLibrary),
            advanced: romm_advanced,
        });

        let route = match super::sources_providers::show(ui, &cards) {
            Some(HubAction::LocalSources) => Some(Route::Section(Section::Sources)),
            Some(HubAction::DatSources) => Some(Route::Section(Section::Dat)),
            Some(HubAction::ArtworkProviders) => Some(Route::Section(Section::Artwork)),
            Some(HubAction::RommLibrary) => {
                self.open_native_romm();
                None
            }
            None => None,
        };
        crate::ui::components::card(ui, |ui| {
            egui::CollapsingHeader::new(
                "ScreenScraper: enter your credentials, test them and see the status",
            )
            // Closed: open, its long form hid the providers below it.
            .default_open(false)
            .show(ui, |ui| {
                crate::screenscraper_page::show_screen_scraper_settings(
                    ui,
                    &mut self.app.screenscraper_page,
                    self.app.screenscraper_enrichment.is_running(),
                );
            });
        });
        ui.add_space(8.0);
        self.steamgriddb_panel.show(ui);
        self.igdb_panel.show(ui);
        self.thegamesdb_panel.show(ui);
        self.provider_order.show(ui);
        self.catch_up_panel.show(ui);
        if self.native_romm.is_open() && self.app.romm_ui.config_draft.is_some() {
            if let Some(request) = self.app.show_romm_configuration_window(ui.ctx()) {
                self.app.handle_romm_config_request(ui.ctx(), request);
            }
        } else if self.native_romm.show(ui.ctx()) {
            let draft = self.native_romm.settings_draft();
            self.native_romm.settings_opened();
            self.app.open_romm_configuration();
            self.app.romm_ui.config_draft = Some(Box::new(draft));
        }
        if self.native_romm.take_local_handoff() {
            return Some(Route::BrowsePlay);
        }
        route
    }

    fn open_native_romm(&mut self) {
        self.native_romm.open(
            self.app
                .gui_config
                .source_roots()
                .map_or_else(|_| Vec::new(), |roots| roots.to_vec()),
        );
    }

    fn show_native_romm_provider(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        let view = crate::romm_source::build_card_view(
            self.app.romm_ui.snapshot.as_deref(),
            self.app
                .romm_ui
                .operation
                .as_ref()
                .map(|running| &running.operation),
            self.app
                .romm_ui
                .operation
                .as_ref()
                .is_some_and(|running| running.cancellation_requested),
        );
        crate::ui::components::card(ui, |ui| {
            ui.strong("RomM");
            ui.label("Optional metadata/artwork provider · token file required when configured · read-only towards RomM, except the optional Rename title update below.");
            ui.label(format!("Status: {}", view.state_label));
            if let Some(detail) = &view.state_detail {
                ui.weak(detail);
            }
            for row in &view.summary_rows {
                ui.label(format!("{}: {}", row.label, row.value));
            }
            if let Some(error) = &view.last_error {
                ui.weak(error);
            }
            if ui.button("Configure RomM").clicked() {
                self.app.open_romm_configuration();
            }
            if ui.button("Refresh RomM status").clicked() {
                self.app.start_romm_status_load(context.clone());
            }
            // Hidden while the setup form is open, so the two never save over
            // each other.
            if self.app.romm_ui.config_draft.is_none() {
                ui.separator();
                let mut on = *self
                    .romm_title_setting
                    .get_or_insert_with(super::romm_title::title_updates_enabled);
                if ui
                    .checkbox(&mut on, super::romm_title::SETTING_LABEL)
                    .changed()
                {
                    self.romm_title_setting_error = super::romm_title::set_title_updates(on).err();
                    self.romm_title_setting = Some(super::romm_title::title_updates_enabled());
                }
                ui.weak(super::romm_title::SETTING_EXPLANATION);
                if on {
                    let draft = self
                        .romm_title_token_draft
                        .get_or_insert_with(super::romm_title::title_token_path);
                    ui.horizontal(|ui| {
                        ui.label(super::romm_title::TOKEN_LABEL);
                        ui.add(
                            egui::TextEdit::singleline(draft)
                                .hint_text("~/.config/emuwiz/romm-title-token"),
                        );
                    });
                    if ui.button("Save title-update token").clicked() {
                        let path = self.romm_title_token_draft.clone().unwrap_or_default();
                        self.romm_title_setting_error =
                            super::romm_title::set_title_token_path(&path).err();
                        if self.romm_title_setting_error.is_none() {
                            // Read back what was saved.
                            self.romm_title_token_draft = None;
                        }
                    }
                }
                if let Some(error) = &self.romm_title_setting_error {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("The setting was not saved: {error}"),
                    );
                }
            }
            if self.app.romm_ui.config_draft.is_some() {
                // Read again once the form closes.
                self.romm_title_setting = None;
                self.romm_title_token_draft = None;
                ui.separator();
                ui.strong("RomM setup");
                let mut request = self.app.show_romm_configuration(ui);
                request = self.app.show_romm_configuration_footer(ui).or(request);
                if let Some(request) = request {
                    self.app.handle_romm_config_request(context, request);
                }
            }
        });
    }

    fn observe_metadata_activity(&mut self, activity: &mut Activity) {
        let running = self.app.screenscraper_enrichment.is_running();
        if running && self.metadata_job.is_none() {
            let job = activity.queue("Refreshing metadata", self.selected_route(), false);
            activity.start(job);
            self.metadata_job = Some(job);
        } else if !running && let Some(job) = self.metadata_job.take() {
            let feedback = self.app.feedback.as_ref();
            let error = feedback
                .filter(|feedback| !feedback.succeeded)
                .map(|feedback| feedback.message.clone());
            activity.finish(
                job,
                feedback.map_or_else(
                    || "Metadata candidates are ready to review.".into(),
                    |feedback| feedback.message.clone(),
                ),
                error,
            );
        }
    }

    pub(super) fn observe_source_activity(&mut self, activity: &mut Activity) {
        let running = self
            .app
            .sources_ui
            .source_action
            .as_ref()
            .map(|running| running.action.clone());
        if self.source_job.is_none()
            && let Some(action) = running.clone()
        {
            let title = match action {
                crate::platform_source_actions::SourceAction::ScanOne(_)
                | crate::platform_source_actions::SourceAction::ScanAll => "Scanning source",
                crate::platform_source_actions::SourceAction::Add(_) => "Adding source",
                crate::platform_source_actions::SourceAction::Remove { .. } => "Removing source",
                _ => "Updating source",
            };
            let job = activity.queue(
                title,
                Route::Section(super::routes::Section::Sources),
                false,
            );
            activity.start(job);
            self.source_job = Some(job);
        } else if running.is_none()
            && let Some(job) = self.source_job.take()
        {
            let feedback = self.app.feedback.as_ref();
            let error = feedback
                .filter(|feedback| !feedback.succeeded)
                .map(|feedback| feedback.message.clone());
            let summary = feedback.map_or_else(
                || "The source operation finished safely.".into(),
                |feedback| feedback.message.clone(),
            );
            if error.is_none() {
                self.source_library_reload = true;
            }
            activity.finish(job, summary, error);
        }
    }

    fn observe_provider_activity(&mut self, activity: &mut Activity) {
        let loading = matches!(
            self.app.artwork_media.es_de_media.state(),
            crate::es_de_media_state::EsDeProviderState::Loading
        ) || matches!(
            self.app.artwork_media.launchbox_local_media.state(),
            crate::launchbox_local_state::LaunchBoxLocalState::Loading
        );
        if loading && self.provider_job.is_none() {
            let job = activity.queue(
                "Refreshing artwork providers",
                Route::Section(super::routes::Section::Artwork),
                false,
            );
            activity.start(job);
            self.provider_job = Some(job);
        } else if !loading && let Some(job) = self.provider_job.take() {
            let errors = [
                self.app.artwork_media.es_de_media.error(),
                self.app.artwork_media.launchbox_local_media.error(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            activity.finish(
                job,
                if errors.is_empty() {
                    "Local artwork providers are ready.".into()
                } else {
                    "Provider refresh finished with items needing attention.".into()
                },
                (!errors.is_empty()).then(|| errors.join("\n")),
            );
            self.artwork_reload = true;
        }
    }

    fn poll_dat_activity(&mut self, context: &egui::Context, activity: &mut Activity) {
        if let Some(page) = self.app.sources_ui.dat_sources_page.as_mut() {
            let changed = page.poll();
            page.look_again(context, changed);
            let generation = page.identity_enrichment_generation();
            if generation != self.dat_identity_seen {
                self.dat_identity_seen = generation;
                self.dat_identity_reload = true;
            }
        }
        // A confirmed Check My Games verification saved new DAT evidence:
        // Browse & Play and Game Details must not keep showing "Not checked".
        let completions = self
            .app
            .sources_ui
            .dat_sources_ui
            .simple
            .verification_completions();
        if completions != self.dat_verification_seen {
            self.dat_verification_seen = completions;
            self.dat_identity_reload = true;
        }
        self.observe_dat_activity(activity);
    }

    /// Saves a person-confirmed catalogue system through the existing DAT
    /// setup ("Use for this system" in Check My Games), with all its refusals.
    pub(super) fn assign_catalogue_platform(
        &mut self,
        source_id: &str,
        platform: &str,
    ) -> Result<String, String> {
        self.app
            .ensure_dat_sources_page_loaded()
            .map_err(|error| format!("Not saved: {error}. Nothing was changed."))?;
        let state = self
            .app
            .sources_ui
            .dat_sources_page
            .as_mut()
            .ok_or_else(|| "Not saved: catalogue setup is unavailable.".to_string())?;
        if state.is_busy() {
            return Err("Not saved: catalogue setup is busy. Try again in a moment.".into());
        }
        state.apply(
            crate::dat_sources_page::DatSourcesPageAction::AssignPlatformNow {
                id: source_id.to_string(),
                platform: platform.to_string(),
            },
        );
        state
            .take_platform_assignment()
            .unwrap_or_else(|| Err("Not saved. Nothing was changed.".into()))
    }

    fn observe_dat_activity(&mut self, activity: &mut Activity) {
        let state = self
            .app
            .sources_ui
            .dat_sources_page
            .as_ref()
            .and_then(crate::dat_sources_page::DatSourcesPageState::background_activity);
        let error = self
            .app
            .sources_ui
            .dat_sources_page
            .as_ref()
            .and_then(crate::dat_sources_page::DatSourcesPageState::background_error);
        observe_dat_activity_state(activity, &mut self.dat_job, state, error);
    }

    fn handle_cheat_action(
        &mut self,
        context: &egui::Context,
        action: crate::CheatWorkflowAction,
    ) -> Option<Route> {
        use crate::CheatWorkflowAction as A;
        match action {
            A::ChooseArchive | A::OpenLibrary => {
                return Some(Route::Section(super::routes::Section::Games));
            }
            A::ChooseCheatEmulator(target) => self.app.choose_cheat_emulator(context, Some(target)),
            A::ClearCheatEmulatorChoice => self.app.choose_cheat_emulator(context, None),
            A::RescanProfiles => self.app.start_retroarch_profile_scan(context.clone()),
            A::RescanDuckStation => self.app.refresh_duckstation_resolution(),
            A::PreviewDuckStationUndo(path) => self.app.start_duckstation_undo_preview(path),
            A::ConfirmDuckStationUndo => self.app.confirm_duckstation_undo(context.clone()),
            A::CancelDuckStationUndo => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.duckstation.undo = crate::NativeUndoState::Idle;
                }
            }
            A::RefreshDuckStationHistory => self.app.refresh_duckstation_history(),
            A::RescanPcsx2Profiles => self.app.start_pcsx2_profile_scan(context.clone()),
            A::InspectPcsx2Profile => self.app.start_pcsx2_inventory(context.clone()),
            A::FetchPcsx2GameHacking { force_refresh } => self
                .app
                .start_pcsx2_gamehacking_fetch(context.clone(), force_refresh),
            A::ConfirmPcsx2GameHackingMatch { game_id } => self
                .app
                .confirm_pcsx2_gamehacking_match(context.clone(), game_id),
            A::TogglePcsx2CheatSelected { id, selected } => {
                self.app.update_pcsx2_cheat_selection(&id, selected);
            }
            A::InstallSelectedPcsx2 => self.app.start_pcsx2_install_preview(),
            A::RescanDolphinProfiles => self.app.start_dolphin_profile_scan(context.clone()),
            A::InspectDolphinProfile => self.app.start_dolphin_inventory(context.clone()),
            A::InspectExistingLibrary => self
                .app
                .start_existing_retroarch_library_inspection(context.clone()),
            A::RefreshSources => self.app.start_cheat_source_list(context.clone()),
            A::ManageCatalogue => {
                self.app
                    .navigate_to_sources_tab(crate::navigation::SourcesTab::Cheats);
                return Some(Route::Section(super::routes::Section::Sources));
            }
            A::UseCachedSnapshot => self.app.start_cheat_source_fetch(context.clone(), true),
            A::ReviewApply => self.app.review_cheat_apply(),
            A::ConfirmApply => self.app.start_cheat_apply(context.clone()),
            A::CancelApply => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.transaction = crate::CheatTransactionState::Idle;
                    workflow.transaction_notice = Some(
                        "Installation cancelled before apply; no live emulator file was changed."
                            .to_string(),
                    );
                }
                self.app
                    .history
                    .record(crate::activity_history::HistoryEntry::new(
                        crate::activity_history::ActivityAction::CheatInstall,
                        self.app
                            .cheat_workflow
                            .as_ref()
                            .map(|workflow| workflow.archive_path.clone()),
                        crate::activity_history::ActivityOutcome::Cancelled,
                        "Install cancelled before the write phase; nothing was changed.",
                    ));
            }
            A::OpenApplyHistory => {
                return Some(Route::Section(super::routes::Section::History));
            }
            A::OpenEmulatorSetup => {
                let emulator = super::setup_target::for_cheats(
                    self.app
                        .cheat_workflow
                        .as_ref()
                        .and_then(|workflow| workflow.platform.as_deref()),
                );
                if let Some(emulator) = emulator {
                    super::setup_target::request(context, emulator);
                }
                return Some(Route::Section(super::routes::Section::Emulators));
            }
            A::MatchCandidates => self.app.start_cheat_candidate_match(context.clone()),
            A::SelectCandidate(path) => self.app.apply_cheat_candidate_choice(&path),
            A::ClearCandidateChoice => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.candidate_selection = None;
                    workflow.candidate_load_error = None;
                    workflow.preview = crate::CheatStepResource::NotLoaded;
                    workflow.preview_request = None;
                    workflow.transaction = crate::CheatTransactionState::Idle;
                }
            }
            A::ToggleCheatSelected { index, selected } => {
                self.app.update_cheat_selection(|selection| {
                    selection.set_selected(index, selected);
                })
            }
            A::ToggleCheatEnabled { index, enabled } => {
                self.app.update_cheat_selection(|selection| {
                    selection.set_enabled(index, enabled);
                })
            }
            A::SelectAllCheats => self
                .app
                .update_cheat_selection(archivefs_core::patch_manager::CheatSelection::select_all),
            A::ClearAllCheats => self
                .app
                .update_cheat_selection(archivefs_core::patch_manager::CheatSelection::clear_all),
            A::BuildInstallPreview => self.app.start_generated_cheat_preview(context.clone()),
            A::RollbackInstall => self.app.start_cheat_install_rollback(context.clone()),
            A::FetchDolphinProvider { force_refresh } => self
                .app
                .start_dolphin_provider_fetch(context.clone(), force_refresh),
            A::ToggleDolphinCodeSelected { index, selected } => {
                self.app.update_dolphin_code_selection(|selection| {
                    selection.set_selected(index, selected);
                })
            }
            A::SelectAllDolphinCodes => self.app.update_dolphin_code_selection(
                archivefs_core::patch_manager::DolphinProviderCodeSelection::select_all,
            ),
            A::ClearAllDolphinCodes => self.app.update_dolphin_code_selection(
                archivefs_core::patch_manager::DolphinProviderCodeSelection::clear_all,
            ),
            A::BuildDolphinInstallPreview => self.app.start_dolphin_install_preview(),
            A::RescanXeniaProfiles => self.app.start_xenia_profile_scan(),
            A::FetchXeniaProvider { force_refresh } => self
                .app
                .start_xenia_provider_fetch(context.clone(), force_refresh),
            A::SelectXeniaCandidate(index) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.xenia_selected_candidate_index = Some(index);
                    workflow.xenia_selection = None;
                    workflow.xenia_destination_error = None;
                    workflow.preview = crate::CheatStepResource::NotLoaded;
                    workflow.preview_request = None;
                    workflow.transaction = crate::CheatTransactionState::Idle;
                }
            }
            A::ClearXeniaCandidateChoice => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.xenia_selected_candidate_index = None;
                    workflow.xenia_selection = None;
                    workflow.xenia_destination_error = None;
                    workflow.preview = crate::CheatStepResource::NotLoaded;
                    workflow.preview_request = None;
                    workflow.transaction = crate::CheatTransactionState::Idle;
                }
            }
            A::AcknowledgeXeniaPartialVerification(acknowledged) => {
                if let Some(selection) = self
                    .app
                    .cheat_workflow
                    .as_mut()
                    .and_then(|workflow| workflow.xenia_selection.as_mut())
                {
                    selection.selection.partial_verification_acknowledged = acknowledged;
                }
            }
            A::ToggleXeniaPatchSelected { index, selected } => {
                self.app.update_xenia_patch_selection(|selection| {
                    selection.set_selected(index, selected);
                })
            }
            A::SelectAllXeniaPatches => self.app.update_xenia_patch_selection(
                archivefs_core::patch_manager::XeniaPatchSelection::select_all,
            ),
            A::ClearAllXeniaPatches => self.app.update_xenia_patch_selection(
                archivefs_core::patch_manager::XeniaPatchSelection::clear_all,
            ),
            A::BuildXeniaInstallPreview => self.app.start_xenia_install_preview(),
            A::ChooseDolphinProfile(profile) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.dolphin_profile_choice = Some(profile);
                }
                self.app.confirm_dolphin_profile_choice();
            }
            A::ChooseXeniaProfile(profile) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.xenia_profile_choice = Some(profile);
                }
                self.app.confirm_xenia_profile_choice();
            }
            A::InstallSelectedDolphin => self.app.start_beginner_install_dolphin(),
            A::InstallSelectedXenia => self.app.start_beginner_install_xenia(),
            A::ToggleDolphinShowExactChanges(show) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.dolphin_show_exact_changes = show;
                }
            }
            A::ToggleXeniaShowExactChanges(show) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.xenia_show_exact_changes = show;
                }
            }
            A::ToggleDolphinDetailsOpen(open) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.dolphin_details_open = open;
                }
            }
            A::ToggleXeniaDetailsOpen(open) => {
                if let Some(workflow) = self.app.cheat_workflow.as_mut() {
                    workflow.xenia_details_open = open;
                }
            }
            A::FetchGameCubeGameHacking { force_refresh } => self
                .app
                .start_gamecube_gamehacking_fetch(context.clone(), force_refresh),
            A::ConfirmGameCubeGameHackingMatch { game_id } => self
                .app
                .confirm_gamecube_gamehacking_match(context.clone(), game_id),
            A::ToggleGameCubeGameHackingCheatSelected { index, selected } => self
                .app
                .update_gamecube_gamehacking_cheat_selection(index, selected),
            A::InstallSelectedGameCubeGameHacking => {
                self.app.start_gamecube_gamehacking_install_preview();
            }
            A::RemoveSelectedGameCubeGameHacking => {
                self.app.start_gamecube_gamehacking_removal_preview();
            }
            A::OpenBrowserImport(platform) => self.app.open_browser_import(platform),
            A::CloseBrowserImport => self.app.close_browser_import(),
            A::OpenGameHackingPageInBrowser => self.app.open_gamehacking_page_in_browser(),
            A::CopyGameHackingPageUrl => self.app.copy_gamehacking_page_url(),
            A::ImportBrowserSavedFile(path) => {
                self.app.import_browser_saved_file(context.clone(), path)
            }
            A::ToggleBrowserImportPaste(open) => {
                if let Some(state) = self
                    .app
                    .cheat_workflow
                    .as_mut()
                    .and_then(|workflow| workflow.browser_import.as_mut())
                {
                    state.paste_open = open;
                }
            }
            A::ImportBrowserPastedText => self.app.import_browser_pasted_text(context.clone()),
            A::ImportBrowserClipboard => self.app.import_browser_clipboard(context.clone()),
            A::ChooseBrowserImportKind(kind) => {
                if let Some(state) = self
                    .app
                    .cheat_workflow
                    .as_mut()
                    .and_then(|workflow| workflow.browser_import.as_mut())
                {
                    state.kind = kind;
                }
            }
            A::FetchBsFreeGameCube { search_title } => self
                .app
                .start_bsfree_gamecube_search(context.clone(), search_title),
            A::ConfirmBsFreeGameCubeMatch { upstream_uid } => self
                .app
                .start_bsfree_gamecube_confirm(context.clone(), upstream_uid),
            A::ToggleBsFreeGameCubeCheatSelected { index, selected } => self
                .app
                .update_bsfree_gamecube_cheat_selection(index, selected),
            A::SelectAllBsFreeGameCubeCheats => {
                self.app.update_bsfree_gamecube_cheat_selection_all(true)
            }
            A::ClearAllBsFreeGameCubeCheats => {
                self.app.update_bsfree_gamecube_cheat_selection_all(false)
            }
            A::InstallSelectedBsFreeGameCube => {
                self.app.start_bsfree_gamecube_install_preview();
            }
            A::FetchBsFreeWii { search_title } => self
                .app
                .start_bsfree_wii_search(context.clone(), search_title),
            A::ConfirmBsFreeWiiMatch { upstream_uid } => self
                .app
                .start_bsfree_wii_confirm(context.clone(), upstream_uid),
            A::ToggleBsFreeWiiCheatSelected { index, selected } => {
                self.app.update_bsfree_wii_cheat_selection(index, selected)
            }
            A::SelectAllBsFreeWiiCheats => {
                self.app.update_bsfree_wii_cheat_selection_all(true);
            }
            A::ClearAllBsFreeWiiCheats => {
                self.app.update_bsfree_wii_cheat_selection_all(false);
            }
            A::InstallSelectedBsFreeWii => self.app.start_bsfree_wii_install_preview(),
        }
        None
    }

    fn observe_cheat_activity(&mut self, activity: &mut Activity) {
        let state = cheat_activity_state(self.app.cheat_workflow.as_ref());
        let error = self
            .app
            .cheat_workflow
            .as_ref()
            .and_then(|workflow| workflow.transaction_notice.clone())
            .filter(|notice| notice.to_ascii_lowercase().contains("failed"));
        observe_cheat_activity_state(activity, &mut self.cheat_job, state, error);
    }

    /// Makes `game` the game the readiness checks belong to and starts them,
    /// as Game details does, and returns the launch input to read Play's pick
    /// from (remembered across frames, never built for each one). Without the
    /// source answering, or before the evidence is in, that input says
    /// nothing yet, and nothing is written for it.
    fn readiness_for_cheats(
        &mut self,
        context: &egui::Context,
        game: &crate::gui_v2::library::Game,
    ) -> std::rc::Rc<launch_readiness_page::LaunchReadinessInput> {
        let path = game.archive.absolute_path.as_path();
        // The planner gets this game's own library row and identity, as every
        // other page that reads the readiness does: never the previous game's.
        self.note_catalogue_row(&game.archive);
        self.note_verified_system(game, game.dat_exact.is_some());
        self.catalogue_identity_report = game.archive.identity_report.clone();
        self.selected_game = Some(game.archive.id);
        self.select(path);
        if self.source_check.borrow_mut().open(path, Some(context)) {
            self.start_launch_readiness_with(context, false);
        }
        self.shown_launch_input().input
    }

    fn select(&mut self, path: &Path) {
        self.app
            .launch_standalone
            .focus_vice_trainer_game(Some(path));
        if self.selected.as_deref() != Some(path) {
            self.app.launch_standalone.focus_dosbox_game(Some(path));
            self.selected = Some(path.to_path_buf());
            self.app.archive_context.select_only(path.to_path_buf());
        }
    }

    /// Recheck from the compact card without leaving the page. A check that is
    /// already running is never duplicated; a new one gets a new generation, so
    /// a late result for an older check or another game is dropped by the
    /// selected-evidence pipeline.
    /// The player pressed which of two different programs to keep: saved in
    /// both places (the path they set and the installation choice), only now
    /// and only when the two are still different; otherwise nothing changes.
    /// Never reads the disk here (the real-file comparison runs in the
    /// background; until it answers, the press does nothing and the card asks
    /// again).
    fn keep_program(&mut self, emulator: &str, side: launch_readiness_summary::ProgramSide) {
        use crate::emulator_setup_overrides::{OverridableEmulator, ProgramState};
        let Some(which) = OverridableEmulator::from_adapter_id(emulator) else {
            return;
        };
        let mut overrides = self.app.emulator_readiness.emulator_setup_overrides.clone();
        if let ProgramState::Conflict { by_hand, saved } = overrides.program(which) {
            let keep = match side {
                launch_readiness_summary::ProgramSide::Set => by_hand,
                launch_readiness_summary::ProgramSide::Chosen => saved,
            };
            overrides.settle_program(which, &keep);
            self.app.emulator_readiness.emulator_setup_overrides = overrides;
        }
    }

    /// Reads the open game's own evidence again, and nothing else.
    pub(super) fn read_game_again(&mut self, context: &egui::Context) {
        if let Some(path) = self.selected.clone() {
            self.launch_input_memo.forget();
            self.app.start_selected_evidence_load(context.clone(), path);
        }
    }

    pub(super) fn recheck_readiness_in_place(&mut self, context: &egui::Context) {
        // The library is read again too, so a game that was renamed or moved
        // is looked for at its path in the database, not the one shown. Asked
        // for before anything else: an explicit Check again always does it.
        self.library_reload_requested = true;
        let Some(path) = self.selected.clone() else {
            return;
        };
        let running = matches!(
            &self.app.selected_evidence_ui.selected_evidence,
            selected_evidence_page::SelectedEvidenceState::Loading { path: current, .. }
                if current == &path
        );
        // An explicit recheck also forgets any cached MAME answer for this game,
        // and the launch input the pages were drawing.
        crate::arcade_mame_probe::invalidate_path(&path);
        crate::emulator_setup::media_checks::retry(&path);
        crate::launch_readiness_page::amiga_boot::look_again();
        self.launch_input_memo.forget();
        // ... and asks the game's storage again. Its file is read again
        // only once the storage has answered.
        self.source_check.borrow_mut().forget();
        // The library is read again too, so a game that was renamed or moved
        // is looked for at its path in the database, not the one shown.
        self.reload_when_open = Some(path.clone());
        // ... and has the BIOS answers the card shows verified again.
        self.app.emulator_readiness.pcsx2_bios_cache.verify_again();
        self.app
            .emulator_readiness
            .flycast_bios_cache
            .verify_again();
        // RetroArch facts (save folders, the zipped-game save check) come from
        // its background scan, so an explicit recheck refreshes that too.
        if !matches!(
            self.app.emulator_readiness.retroarch_profiles,
            crate::emulator_setup::RetroArchProfilesState::Scanning { .. }
        ) {
            self.app.start_retroarch_profile_scan(context.clone());
        }
        self.look_for_play_setups_again(context);
        if !running && self.selected_source_open() {
            self.reload_when_open = None;
            self.app.launch_standalone.clear_cue_review();
            self.app.start_selected_evidence_load(context.clone(), path);
        }
    }

    /// "Check again": Dolphin's and PCSX2's own setups are looked for once
    /// more. They were kept from the first look, so a Dolphin set up while
    /// EmuWiz was open stayed "not ready" until the next start. A look that
    /// is still running is left alone.
    pub(super) fn look_for_play_setups_again(&mut self, context: &egui::Context) {
        if !matches!(
            self.app.emulator_readiness.dolphin_local_profiles,
            DolphinLocalProfilesState::Scanning { .. }
        ) {
            self.app.start_dolphin_local_profile_scan(context.clone());
        }
        if !matches!(
            self.app.emulator_readiness.pcsx2_launch_profiles,
            Pcsx2LaunchProfilesState::Scanning { .. }
        ) {
            self.app.start_pcsx2_launch_profile_scan(context.clone());
        }
    }

    fn start_launch_readiness(&mut self, context: &egui::Context) {
        self.start_launch_readiness_with(context, true);
    }

    /// `checksum` also starts the deferred whole-file checksum pass.
    fn start_launch_readiness_with(&mut self, context: &egui::Context, checksum: bool) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if !self.selected_source_open() {
            return;
        }
        let reload = self.reload_when_open.take_if(|wanted| *wanted == path);
        let stale = reload.is_some()
            || match &self.app.selected_evidence_ui.selected_evidence {
                selected_evidence_page::SelectedEvidenceState::Loading {
                    path: current, ..
                } => current != &path,
                selected_evidence_page::SelectedEvidenceState::Ready { report, .. } => {
                    report.path != path
                }
                selected_evidence_page::SelectedEvidenceState::Idle => true,
                selected_evidence_page::SelectedEvidenceState::Error { path: current, .. } => {
                    current != &path
                }
            };
        if stale {
            if reload.is_some() {
                self.app.launch_standalone.clear_cue_review();
            }
            self.app.start_selected_evidence_load(context.clone(), path);
        }
        if checksum {
            self.app.maybe_start_selected_evidence_enrichment(context);
        }
        if matches!(
            self.app.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::NotScanned
        ) {
            self.app.start_retroarch_profile_scan(context.clone());
        }
        self.app.revalidate_retroarch_installation(context);
        if matches!(
            self.app.emulator_readiness.dolphin_local_profiles,
            DolphinLocalProfilesState::NotScanned
        ) {
            self.app.start_dolphin_local_profile_scan(context.clone());
        }
        if matches!(
            self.app.emulator_readiness.pcsx2_launch_profiles,
            Pcsx2LaunchProfilesState::NotScanned
        ) {
            self.app.start_pcsx2_launch_profile_scan(context.clone());
        }
        if matches!(
            self.app.emulator_readiness.pcsx2_firmware_evidence,
            Pcsx2FirmwareEvidenceState::NotLoaded
        ) {
            self.app.start_pcsx2_firmware_evidence_load(context.clone());
        }
        if matches!(
            self.app.emulator_readiness.flycast_profiles,
            FlycastProfilesState::NotScanned
        ) {
            self.app.start_flycast_profile_scan(context.clone());
        }
        if matches!(
            self.app.selected_evidence_ui.scummvm_readiness,
            identity_sources_page::ScummVmReadinessState::NotChecked
        ) {
            self.app.start_scummvm_readiness_check(context.clone());
        }
    }

    /// Test seam: the launch plan the page is showing, as text, so a
    /// headless journey can say which readiness gate it stopped at.
    #[cfg(test)]
    pub(super) fn launch_plan_for_diagnosis(&self) -> String {
        match self.launch_input() {
            launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } => {
                format!("{plan:#?}")
            }
            launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded => {
                "EvidenceNotLoaded".into()
            }
            launch_readiness_page::LaunchReadinessInput::RetroArchNotScanned => {
                "RetroArchNotScanned".into()
            }
            launch_readiness_page::LaunchReadinessInput::IdentityUnknown(_) => {
                "IdentityUnknown".into()
            }
            launch_readiness_page::LaunchReadinessInput::DiscFilesUnresolved(_) => {
                "DiscFilesUnresolved".into()
            }
            launch_readiness_page::LaunchReadinessInput::InspectionIncomplete => {
                "InspectionIncomplete".into()
            }
            launch_readiness_page::LaunchReadinessInput::IdentityConflicting => {
                "IdentityConflicting".into()
            }
            launch_readiness_page::LaunchReadinessInput::AtariSt(_) => "AtariSt".into(),
            launch_readiness_page::LaunchReadinessInput::Bbc(_) => "Bbc".into(),
            launch_readiness_page::LaunchReadinessInput::Pocket(_) => "Pocket".into(),
            launch_readiness_page::LaunchReadinessInput::Switch(_) => "Switch".into(),
            launch_readiness_page::LaunchReadinessInput::DosBoxReview => "DosBoxReview".into(),
        }
    }

    /// A launch input built now, with BIOS answers computed here if they are
    /// not fresh. For tests: the interface never asks for this one.
    #[cfg(test)]
    fn launch_input(&self) -> launch_readiness_page::LaunchReadinessInput {
        self.launch_input_memo.fresh(|| self.build_launch_input())
    }

    /// What Play decides on, built now and never remembered: its BIOS answers
    /// are verified since `asked`, off this thread, or still pending.
    fn play_input(
        &self,
        asked: std::time::Instant,
    ) -> (launch_readiness_page::LaunchReadinessInput, LaunchAnswer) {
        let live = match &self.app.state {
            LoadState::Ready(data) => Some(data.as_ref()),
            LoadState::Loading { previous, .. } => previous.as_deref(),
            LoadState::Error(_) => None,
        };
        let mut firmware = LaunchAnswer::Current;
        if !self.selected_source_open() {
            return (
                launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded,
                firmware,
            );
        }
        let input = self.launch_input_memo.fresh(|| {
            let (input, answer) = self.app.build_play_readiness_input(live, asked);
            firmware = answer;
            input
        });
        (input, firmware)
    }

    /// A launch input built now for the Launch page and the bezel preview.
    /// Its BIOS answers may be held ones being verified again off this
    /// thread. A launch button pressed there hands its request to the
    /// launch's own worker, whose core preflight verifies the BIOS again
    /// before anything is started.
    fn launch_input_to_show(&self) -> launch_readiness_page::LaunchReadinessInput {
        self.launch_input_memo
            .fresh(|| self.build_shown_launch_input())
    }

    #[cfg(test)]
    fn build_launch_input(&self) -> launch_readiness_page::LaunchReadinessInput {
        let live = match &self.app.state {
            LoadState::Ready(data) => Some(data.as_ref()),
            LoadState::Loading { previous, .. } => previous.as_deref(),
            LoadState::Error(_) => None,
        };
        self.app.build_launch_readiness_input(live)
    }

    /// The input the drawing memo remembers. It differs from
    /// [`Self::build_launch_input`] in one way only: its BIOS answers may be
    /// ones already held while they are verified again off this thread.
    fn build_shown_launch_input(&self) -> launch_readiness_page::LaunchReadinessInput {
        #[cfg(test)]
        if let Some(input) = &self.shown_input_for_test {
            return input.clone();
        }
        if !self.selected_source_open() {
            return launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded;
        }
        let live = match &self.app.state {
            LoadState::Ready(data) => Some(data.as_ref()),
            LoadState::Loading { previous, .. } => previous.as_deref(),
            LoadState::Error(_) => None,
        };
        self.app.build_shown_launch_readiness_input(live)
    }

    /// The launch input for drawing. Reused across frames while nothing it
    /// was built from has changed; see [`launch_input_memo`]. Only read by
    /// code that shows readiness, never by code that launches.
    fn shown_launch_input(&self) -> launch_input_memo::Shown {
        let key = self.launch_input_key(self.launch_input_memo.now());
        let shown = self
            .launch_input_memo
            .shown(key, || self.build_shown_launch_input());
        if let Some(recheck_in) = shown.recheck_in {
            // Whoever draws from a remembered input gets one more frame at
            // the moment it may be rebuilt, so no page depends on some other
            // timer to show a change the key does not cover.
            self.context.request_repaint_after(recheck_in);
        }
        shown
    }

    /// "The copies changed; look again." for `game_id`, when its "Use …
    /// instead" saved nothing because the copies changed.
    pub(super) fn copies_changed_note(&self, game_id: i64) -> Option<&'static str> {
        (self.copies_changed == Some(game_id))
            .then_some(crate::emulator_setup::chosen_copy::COPIES_CHANGED)
    }

    /// How many launch inputs have been built, for drawing or for an action.
    #[cfg(test)]
    pub(super) fn launch_input_builds(&self) -> u64 {
        self.launch_input_memo.builds()
    }

    /// Stops the drawn input's clock now, so a test can show that Play does
    /// not depend on the remembered answer expiring.
    #[cfg(test)]
    pub(super) fn freeze_drawn_launch_input(&self) {
        self.launch_input_memo.freeze(self.launch_input_memo.now());
    }

    /// The emulator-environment signature the background readiness checks
    /// use: `None` while a scan it covers is unfinished.
    pub(super) fn environment_signature(&self, now: std::time::Instant) -> Option<u64> {
        super::bg_readiness::EnvSnapshot::cached_signature(
            &self.app.emulator_readiness,
            &mut self.environment_heavy.borrow_mut(),
            now,
        )
    }

    /// Everything a drawn launch input is known to depend on, or `None` when
    /// nothing may be reused: the evidence is not ready or an emulator scan
    /// is still running, and the input is then built on every call.
    fn launch_input_key(&self, now: std::time::Instant) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let selected_evidence_page::SelectedEvidenceState::Ready {
            generation,
            report,
            hasheous,
        } = &self.app.selected_evidence_ui.selected_evidence
        else {
            return None;
        };
        if !self.selected_source_open() {
            return None;
        }
        let environment = self.environment_signature(now)?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        // The game.
        self.selected_game.hash(&mut hasher);
        self.selected.hash(&mut hasher);
        self.app.archive_context.focused.hash(&mut hasher);
        // Its identity evidence: a new check has a new generation, and the
        // deferred checksum pass and an online lookup change the report in place.
        generation.hash(&mut hasher);
        report.path.hash(&mut hasher);
        std::mem::discriminant(&report.enrichment).hash(&mut hasher);
        report.hashes.is_some().hash(&mut hasher);
        report.dat_identity.is_some().hash(&mut hasher);
        std::mem::discriminant(hasheous).hash(&mut hasher);
        // Emulator scans, firmware evidence, emulator choices and settings.
        environment.hash(&mut hasher);
        // A MAME answer that was dropped (the set changed): ask MAME again.
        // Only what the probe takes for a set can have had one (a ZIP, or a
        // folder named like a set: no extension), so no other game is rebuilt
        // (and no test sees another test's drop) when some set's answer is
        // dropped. Decided from the name alone: nothing is read while drawing.
        if self.selected.as_deref().is_some_and(|path| {
            path.extension()
                .is_none_or(|extension| extension.eq_ignore_ascii_case("zip"))
        }) {
            crate::arcade_mame_probe::answers_dropped().hash(&mut hasher);
        }
        // The library: generation, and which loaded snapshots are in use.
        self.app.database_generation.0.hash(&mut hasher);
        self.app
            .database_state
            .snapshot()
            .map(std::ptr::from_ref)
            .hash(&mut hasher);
        // Blue's own library, which answers multi-disc sets until then.
        crate::multidisc_launch_view::blue_library_revision().hash(&mut hasher);
        match &self.app.state {
            LoadState::Ready(data) => Some(std::ptr::from_ref(data.as_ref())),
            LoadState::Loading { previous, .. } => previous.as_deref().map(std::ptr::from_ref),
            LoadState::Error(_) => None,
        }
        .hash(&mut hasher);
        // What the catalogue says about this file, and a one-launch choice.
        self.app.catalogued_platform_hint.hash(&mut hasher);
        self.app.catalogued_platform_source.hash(&mut hasher);
        self.app.catalogued_verified_system.hash(&mut hasher);
        self.selected
            .as_deref()
            .map(|path| self.app.verified_system_now(path))
            .hash(&mut hasher);
        self.app.catalogued_row_health.hash(&mut hasher);
        self.app.catalogued_loose_content.hash(&mut hasher);
        self.app
            .catalogued_scummvm_folder
            .as_ref()
            .map(|folder| (folder.id, &folder.absolute_path))
            .hash(&mut hasher);
        self.app.launch_system_trial.hash(&mut hasher);
        // Scans the environment signature does not cover, by state only, and
        // whether a cheat workflow is open (it can supply a fallback identity).
        std::mem::discriminant(&self.app.emulator_readiness.flycast_profiles).hash(&mut hasher);
        self.app.cheat_workflow.is_some().hash(&mut hasher);
        // Answers from the per-game background checks (Mesen, shadPS4, Hatari,
        // the MAME probe, the content inspections). They are only collected
        // by a build, so the frame a worker wakes must build again.
        crate::emulator_setup::answers::count(&self.context).hash(&mut hasher);
        Some(hasher.finish())
    }

    /// An emulator is starting or running, whichever page started it.
    pub(super) fn launch_in_progress(&self) -> bool {
        self.launch_active()
    }

    /// What stopped this game's last launch. The Launch page shows it above
    /// its buttons and its scroll area, so it is seen where Play or Try once
    /// was pressed.
    pub(super) fn show_launch_refusal(&mut self, ui: &mut egui::Ui, game: i64) -> Option<Route> {
        if self.launch_active() {
            return None;
        }
        let attempt = self.launch_attempts.for_game(game)?.clone();
        if !matches!(
            attempt,
            launch_readiness_summary::Attempt::CouldNotStart { .. }
        ) {
            return None;
        }
        let shown = ui.scope(|ui| launch_readiness_summary::show_attempt(ui, &attempt));
        if std::mem::take(&mut self.launch_refusal_new) {
            // The button may be far down the page.
            shown.response.scroll_to_me(Some(egui::Align::Center));
        }
        self.readiness_action_route(ui.ctx(), shown.inner?, game)
    }

    #[cfg(test)]
    pub(super) fn launch_failed_for_test(&mut self, game: i64, message: &str, technical: &str) {
        self.launch_refusal_new = true;
        self.launch_attempts.started();
        self.launch_attempts.finished(
            Some(game),
            Some(launch_readiness_summary::LaunchFailure::new(
                Some(message),
                technical.into(),
            )),
        );
    }

    /// A launch pressed on a card whose refusal is there before the next frame.
    #[cfg(test)]
    pub(super) fn refused_at_once_for_test(&mut self, path: &Path, why: &str) {
        self.app
            .launch_standalone
            .refused_at_once_for_test(path, why);
    }

    /// How the last launch of this game went, if it went wrong.
    pub(super) fn launch_attempt(&self, game: i64) -> Option<&launch_readiness_summary::Attempt> {
        self.launch_attempts.for_game(game)
    }

    /// The RetroArch settings and core Play would start the game shown with,
    /// where the launch planner has settled on one.
    pub(super) fn selected_retroarch_core(
        &self,
        game_id: i64,
        path: &Path,
    ) -> Option<(
        archivefs_core::emulator_environment::retroarch::ProfileRef,
        String,
    )> {
        if self.selected_game != Some(game_id)
            || self.selected.as_deref() != Some(path)
            || self.readiness_error().is_some()
        {
            return None;
        }
        let input = self.shown_launch_input().input;
        let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &*input else {
            return None;
        };
        match &launch_readiness_summary::selected_candidate(plan)?.target {
            archivefs_core::launch::LaunchTarget::RetroArchCore {
                profile, core_stem, ..
            } => Some((*profile, core_stem.clone())),
            _ => None,
        }
    }

    /// The Activity job of the launch in progress, until the game ends.
    pub(super) fn launch_job(&self) -> Option<u64> {
        self.launch_job
    }

    fn a_game_is_starting(&self) -> bool {
        use crate::launch_readiness_page::launch_choice::{ClaimedStart as _, StartPhase};
        [
            self.app.launch_retroarch.start_phase(),
            self.app.launch_dolphin.start_phase(),
            self.app.launch_pcsx2.start_phase(),
            self.app.launch_standalone.start_phase(),
            self.app.launch_amiga_whdload.start_phase(),
        ]
        .contains(&StartPhase::Starting)
            || self.play_asked.is_some()
    }

    pub(super) fn launch_active(&self) -> bool {
        self.app.launch_retroarch.is_active()
            || self.app.launch_dolphin.is_active()
            || self.app.launch_pcsx2.is_active()
            || self.app.launch_standalone.is_active()
            || self.app.launch_amiga_whdload.is_active()
    }

    /// The emulator this kind of launch is expected to start. Only a hint:
    /// the session journal goes by the process that really starts.
    fn launch_kind_emulator(&self) -> &'static str {
        match self.launch_kind {
            Some(LaunchKind::RetroArch) => "RetroArch",
            Some(LaunchKind::Dolphin) => "Dolphin",
            Some(LaunchKind::Pcsx2) => "PCSX2",
            Some(LaunchKind::Standalone | LaunchKind::AmigaWhdLoad) | None => "",
        }
    }

    /// The game being launched, as the session journal records it. What
    /// was asked for, not proof that it ran.
    fn launch_session_game(&self) -> archivefs_core::save_continuity::session::SessionGame {
        archivefs_core::save_continuity::session::SessionGame {
            library_id: self.selected_game,
            title: self
                .selected
                .as_deref()
                .and_then(|path| path.file_stem())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            product_code: None,
            content_path: self.selected.clone(),
        }
    }

    fn launch_failure(&self) -> Option<String> {
        match self.launch_kind {
            Some(LaunchKind::RetroArch) => {
                self.app.launch_retroarch.failure_detail().or_else(|| {
                    self.app
                        .launch_retroarch
                        .crash_words()
                        .map(|what| format!("RetroArch stopped unexpectedly: {what}."))
                })
            }
            Some(LaunchKind::Dolphin) => self.app.launch_dolphin.failure_detail(),
            Some(LaunchKind::Pcsx2) => self.app.launch_pcsx2.failure_detail(),
            Some(LaunchKind::Standalone) => self.app.launch_standalone.failure_detail(),
            Some(LaunchKind::AmigaWhdLoad) => self.app.launch_amiga_whdload.failure_detail(),
            None => None,
        }
    }

    fn launch_failure_in_words(
        &self,
        technical: String,
    ) -> launch_readiness_summary::LaunchFailure {
        let message = match self.launch_kind {
            Some(LaunchKind::RetroArch) => {
                self.app.launch_retroarch.failure_message().or_else(|| {
                    self.app
                        .launch_retroarch
                        .crash_words()
                        .map(|_| "The emulator stopped unexpectedly.")
                })
            }
            Some(LaunchKind::Dolphin) => self.app.launch_dolphin.failure_message(),
            Some(LaunchKind::Pcsx2) => self.app.launch_pcsx2.failure_message(),
            Some(LaunchKind::Standalone) => self.app.launch_standalone.failure_message(),
            _ => None,
        };
        launch_readiness_summary::LaunchFailure::new(message, technical)
    }

    fn active_launch_kind(&self) -> Option<LaunchKind> {
        if self.app.launch_retroarch.is_active() {
            Some(LaunchKind::RetroArch)
        } else if self.app.launch_dolphin.is_active() {
            Some(LaunchKind::Dolphin)
        } else if self.app.launch_pcsx2.is_active() {
            Some(LaunchKind::Pcsx2)
        } else if self.app.launch_standalone.is_active() {
            Some(LaunchKind::Standalone)
        } else if self.app.launch_amiga_whdload.is_active() {
            Some(LaunchKind::AmigaWhdLoad)
        } else {
            None
        }
    }

    fn readiness_error(&self) -> Option<String> {
        match &self.app.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Error { path, message, .. }
                if self.selected.as_deref() == Some(path.as_path()) =>
            {
                Some(message.clone())
            }
            _ => None,
        }
    }

    fn selected_route(&self) -> Route {
        self.selected_game
            .map_or(Route::Section(super::routes::Section::Launch), |game| {
                Route::Task {
                    section: super::routes::Section::Launch,
                    game,
                }
            })
    }

    #[cfg(test)]
    pub(super) fn selected_path(&self) -> Option<&Path> {
        self.selected.as_deref()
    }
}

#[cfg(test)]
mod source_presentation_tests {
    use super::*;

    #[test]
    fn source_states_have_plain_language_labels() {
        assert_eq!(
            source_availability_label(SourceAvailability::Available),
            "Available"
        );
        assert_eq!(
            source_availability_label(SourceAvailability::Unavailable),
            "Unavailable"
        );
        assert_eq!(
            source_availability_label(SourceAvailability::PermissionDenied),
            "Permission denied"
        );
        assert_eq!(source_scan_label(None), "Not scanned yet");
        // A bare configured path (library snapshot not loaded) is not "never
        // scanned"; a real record, even with no scan yet, is.
        let bare = crate::source_state::merge_configured_sources(
            &[std::path::PathBuf::from("/games")],
            None,
        )
        .sources
        .remove(0);
        // The overview never calls a folder unscanned before its records are read.
        assert_eq!(folder_records(false, false), FolderRecords::Loading);
        assert_eq!(folder_records(false, true), FolderRecords::Unreadable);
        assert_eq!(folder_records(true, true), FolderRecords::Read);
        assert!(!not_checked_reason(FolderRecords::Loading, 7).contains("not been scanned"));
        assert!(!not_checked_reason(FolderRecords::Unreadable, 7).contains("not been scanned"));
        assert!(not_checked_reason(FolderRecords::Loading, 7).contains("Still loading"));
        assert!(es_de_lists_reason(2401, 20).contains("not a count of pictures"));
        assert!(!NO_ES_DE_LISTS.contains("No local artwork"));
        assert!(!scan_history_loaded(&bare, false));
        // Once the snapshot has loaded, a source with no row is truly unscanned.
        assert!(scan_history_loaded(&bare, true));
        let mut recorded = bare.clone();
        recorded.id = Some(22);
        assert!(scan_history_loaded(&recorded, false));
        let mut scanned = bare;
        scanned.last_scan_at = Some("2026-10-04T23:34:54Z".into());
        assert!(scan_history_loaded(&scanned, false));
        assert_eq!(
            source_scan_label(Some(SourceScanStatus::Success)),
            "Completed"
        );
    }

    #[test]
    fn discovery_container_labels_preserve_backend_shape() {
        use archivefs_core::ingestion::ContainerKind;
        assert_eq!(
            discovery_container_label(&ContainerKind::DirectFile),
            "File"
        );
    }
}

#[cfg(test)]
#[path = "native_workflows/arcade_cancel_tests.rs"]
mod arcade_cancel_tests;
#[cfg(test)]
#[path = "native_workflows/launch_input_memo_tests.rs"]
mod launch_input_memo_tests;
#[cfg(test)]
#[path = "native_workflows/launch_recovery_tests.rs"]
mod launch_recovery_tests;
#[cfg(test)]
#[path = "native_workflows/saved_sources_tests.rs"]
mod saved_sources_tests;
#[cfg(test)]
#[path = "native_workflows/shown_firmware_tests.rs"]
mod shown_firmware_tests;
#[cfg(test)]
#[path = "native_workflows/source_availability_tests.rs"]
mod source_availability_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_completion_stays_with_game_selected_at_start() {
        let mut workflows = NativeWorkflows::new(egui::Context::default());
        let mut activity = Activity::default();
        let job = activity.queue("Launching game", Route::Section(Section::Launch), false);
        activity.start(job);
        workflows.launch_attempts.started();
        workflows.launch_job = Some(job);
        workflows.launch_was_active = true;
        workflows.launch_game_at_start = Some(1);
        workflows.selected_game = Some(2);
        workflows.observe_launch_activity(&mut activity);
        assert!(workflows.launch_attempts.for_game(1).is_some());
        assert!(workflows.launch_attempts.for_game(2).is_none());
    }

    #[test]
    fn play_before_the_checks_pass_queues_nothing_and_opens_the_launch_page() {
        let mut workflows = NativeWorkflows::new(egui::Context::default());
        // No selected game / no loaded evidence: Play must not start or queue
        // anything, and must route to the Launch page, which shows the checks.
        let route =
            workflows.readiness_action_route(&egui::Context::default(), ReadinessAction::Play, 5);
        assert!(!workflows.play_offered(5));
        assert_eq!(workflows.pending_play, None);
        assert!(matches!(route, Some(Route::Task { game: 5, .. })));
        assert!(!workflows.launch_active());
        // Nor does another game's answer ever offer Play.
        workflows.selected_game = Some(5);
        assert!(!workflows.play_offered(6));
        assert_eq!(workflows.try_play(6), PlayOutcome::Waiting);
    }

    #[test]
    fn a_pending_play_never_waits_past_a_needed_confirmation_or_a_refusal() {
        use launch_readiness_page::GamerBlockerKind as K;
        for kind in [
            K::UnknownSystem,
            K::ConflictingIdentity,
            K::ContentNeedsPreparation,
            K::EmulatorNotInstalled,
            K::EmulatorSetupIncomplete,
            K::NoSafeEmulator,
            K::MultipleChoices,
            K::LaunchPlanInvalid,
            K::InspectionIncomplete,
        ] {
            assert!(!still_checking(kind), "{kind:?} must end the pending Play");
        }
        assert!(still_checking(K::CheckingGame));
        assert!(still_checking(K::EmulatorNotChecked));
    }

    #[test]
    fn a_pending_play_waits_out_slow_checks_but_never_outlives_its_page_or_game() {
        // Slow readiness: drawn every pass, it stays live with no clock.
        let mut pending = Some((5, 10));
        for pass in 11..10_000 {
            assert!(pending_play_is_live(pending, 5, pass));
            pending = Some((5, pass));
        }
        // Another game never inherits it.
        assert!(!pending_play_is_live(pending, 6, 10_000));
        assert!(!pending_play_is_live(None, 5, 1));
        // Cancelled or left (Back, another page): the page was not drawn, so
        // coming back later is not permission to launch.
        assert!(!pending_play_is_live(Some((5, 10)), 5, 13));
        assert!(!pending_play_is_live(Some((5, 10)), 5, 500));
    }

    #[test]
    fn dat_name_snapshot_does_not_initialize_recovery_controller() {
        let ctx = egui::Context::default();
        let workflows = NativeWorkflows::new(ctx.clone());
        assert!(workflows.app.sources_ui.dat_sources_page.is_none());
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| workflows.show_dat_name_snapshot(ui));
        });
        assert!(workflows.app.sources_ui.dat_sources_page.is_none());
    }

    fn blue_cheat_game(path: &str, platform: &str) -> crate::gui_v2::library::Game {
        crate::gui_v2::library::Game::from_archive(archivefs_core::PersistedArchive {
            id: 1,
            source_folder_id: 1,
            relative_path: path.trim_start_matches('/').into(),
            absolute_path: PathBuf::from(path),
            archive_kind: "direct_file".into(),
            display_name: "Synthetic".into(),
            normalized_name: "synthetic".into(),
            size_bytes: None,
            modified_time_unix_seconds: None,
            platform: Some(platform.into()),
            platform_source: None,
            last_known_health: "unknown".into(),
            last_seen_at: String::new(),
            last_verified_missing_at: None,
            identity_report: None,
        })
    }

    /// The cheat game's app with RetroArch's look already answered (nothing
    /// found): the Cheats page starts the game's readiness, which would
    /// otherwise start a scan of this machine's own RetroArch in a test.
    fn cheat_app_without_scan(path: &str, platform: &str) -> crate::ArchiveFsApp {
        let mut app = crate::tests::app_with_cheat_game(path, platform);
        app.emulator_readiness.retroarch_profiles =
            RetroArchProfilesState::Error("not looked at in this test".into());
        app
    }

    /// Renders one Blue Mods & Patches frame for `game` through the real page.
    fn blue_frame(
        ctx: &egui::Context,
        workflows: &mut NativeWorkflows,
        game: &crate::gui_v2::library::Game,
    ) {
        let mut activity = Activity::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = workflows.show_cheats(ui, Some(game), &mut activity);
            });
        });
    }

    fn blue_target(
        workflows: &NativeWorkflows,
    ) -> Option<archivefs_core::patch_manager::CheatRouteTarget> {
        workflows
            .app
            .cheat_workflow
            .as_ref()
            .and_then(|workflow| workflow.routing.decision.applicable_target().cloned())
    }

    #[test]
    fn blue_rebuilds_for_a_changed_emulator_core_or_cleared_choice_and_allows_a_fresh_preview() {
        use archivefs_core::patch_manager::CheatRouteTarget as T;
        let path = "/roms/ff7.chd";
        let changes: [(Option<T>, Option<T>); 3] = [
            // Emulator change: RetroArch -> DuckStation.
            (
                Some(T::standalone("duckstation")),
                Some(T::standalone("duckstation")),
            ),
            // Core change within RetroArch.
            (
                Some(T::retroarch(Some("mednafen_psx_hw"))),
                Some(T::retroarch(Some("mednafen_psx_hw"))),
            ),
            // Choice cleared (cancelled): PSX falls back to DuckStation, the
            // standalone emulator EmuWiz writes cheats for.
            (None, Some(T::standalone("duckstation"))),
        ];
        for (changed, expected) in changes {
            let ctx = egui::Context::default();
            let mut workflows = NativeWorkflows::new(ctx.clone());
            workflows.app = cheat_app_without_scan(path, "PSX");
            workflows
                .app
                .cheat_emulator_selections
                .insert(PathBuf::from(path), T::retroarch(Some("pcsx_rearmed")));
            let game = blue_cheat_game(path, "PSX");
            blue_frame(&ctx, &mut workflows, &game);
            assert_eq!(
                blue_target(&workflows),
                Some(T::retroarch(Some("pcsx_rearmed")))
            );
            // An unchanged target is left alone: nothing is cancelled.
            workflows
                .app
                .cheat_workflow
                .as_mut()
                .unwrap()
                .transaction_notice = Some("previous preview marker".into());
            blue_frame(&ctx, &mut workflows, &game);
            assert_eq!(
                workflows
                    .app
                    .cheat_workflow
                    .as_ref()
                    .unwrap()
                    .transaction_notice
                    .as_deref(),
                Some("previous preview marker")
            );

            match &changed {
                Some(target) => {
                    workflows
                        .app
                        .cheat_emulator_selections
                        .insert(PathBuf::from(path), target.clone());
                }
                None => {
                    workflows
                        .app
                        .cheat_emulator_selections
                        .remove(&PathBuf::from(path));
                }
            }
            // A stale confirmation before the page re-renders never applies.
            workflows.app.start_cheat_apply(ctx.clone());
            assert!(matches!(
                workflows.app.cheat_workflow.as_ref().unwrap().transaction,
                crate::CheatTransactionState::Idle
            ));
            // The next Blue frame rebuilds the page for the new target.
            blue_frame(&ctx, &mut workflows, &game);
            let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
            assert_eq!(blue_target(&workflows), expected, "{changed:?}");
            assert_eq!(
                workflow.transaction_notice.as_deref(),
                Some(crate::cheats_mods::CHEAT_TARGET_REFRESHED)
            );
            assert!(matches!(
                workflow.transaction,
                crate::CheatTransactionState::Idle
            ));
            // The rebuilt page is current: a fresh preview can be reviewed
            // and confirmed without reselecting the emulator.
            assert!(workflows.app.revalidate_cheat_target(), "{changed:?}");
            // And it stays stable on later frames.
            blue_frame(&ctx, &mut workflows, &game);
            assert_eq!(blue_target(&workflows), expected);
        }
    }

    /// Discovery double: counts calls, reports `installed` and optionally
    /// sleeps (a slow or unavailable folder).
    #[derive(Clone, Default)]
    struct FakeDiscovery {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        installed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        delay_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl FakeDiscovery {
        fn install(&self, app: &mut crate::ArchiveFsApp, interval: std::time::Duration) {
            let this = self.clone();
            app.standalone_emulator_discovery =
                crate::cheats_mods::StandaloneEmulatorDiscovery::with_discover(
                    std::sync::Arc::new(move |_platform: &str| {
                        this.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let delay = this.delay_ms.load(std::sync::atomic::Ordering::SeqCst);
                        if delay > 0 {
                            std::thread::sleep(std::time::Duration::from_millis(delay));
                        }
                        this.installed.lock().unwrap().clone()
                    }),
                    interval,
                );
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn psx_blue_with_fake_discovery(
        interval: std::time::Duration,
    ) -> (
        egui::Context,
        NativeWorkflows,
        crate::gui_v2::library::Game,
        FakeDiscovery,
    ) {
        let path = "/roms/ff7.chd";
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.app = cheat_app_without_scan(path, "PSX");
        workflows.app.cheat_emulator_selections.insert(
            PathBuf::from(path),
            archivefs_core::patch_manager::CheatRouteTarget::retroarch(Some("pcsx_rearmed")),
        );
        let fake = FakeDiscovery::default();
        fake.install(&mut workflows.app, interval);
        let game = blue_cheat_game(path, "PSX");
        (ctx, workflows, game, fake)
    }

    #[test]
    fn repeated_unchanged_blue_redraws_do_no_repeated_emulator_discovery() {
        let (ctx, mut workflows, game, fake) =
            psx_blue_with_fake_discovery(std::time::Duration::from_secs(3600));
        blue_frame(&ctx, &mut workflows, &game);
        let after_build = fake.calls();
        assert!(after_build >= 1, "building the page discovers once");
        for _ in 0..30 {
            blue_frame(&ctx, &mut workflows, &game);
        }
        assert_eq!(fake.calls(), after_build, "redraws must not rediscover");

        // A selection change needs no discovery to be noticed: the next
        // frame rebuilds for the new core immediately.
        workflows.app.cheat_emulator_selections.insert(
            PathBuf::from("/roms/ff7.chd"),
            archivefs_core::patch_manager::CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
        );
        blue_frame(&ctx, &mut workflows, &game);
        assert_eq!(
            blue_target(&workflows),
            Some(archivefs_core::patch_manager::CheatRouteTarget::retroarch(
                Some("mednafen_psx_hw")
            ))
        );
        let after_rebuild = fake.calls();
        for _ in 0..30 {
            blue_frame(&ctx, &mut workflows, &game);
        }
        assert_eq!(fake.calls(), after_rebuild);
    }

    #[test]
    fn stale_apply_is_refused_even_when_the_cached_discovery_has_not_caught_up() {
        use archivefs_core::patch_manager::CheatRouteTarget as T;
        let path = "/roms/psp.iso";
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.app = cheat_app_without_scan(path, "PSP");
        let fake = FakeDiscovery::default();
        fake.install(&mut workflows.app, std::time::Duration::from_secs(3600));
        let game = blue_cheat_game(path, "PSP");
        blue_frame(&ctx, &mut workflows, &game);
        // Nothing standalone detected: PSP routes to RetroArch.
        assert_eq!(blue_target(&workflows), Some(T::retroarch(None)));
        // PPSSPP appears on disk; the per-frame cache has not refreshed yet.
        *fake.installed.lock().unwrap() = vec!["ppsspp".into()];
        blue_frame(&ctx, &mut workflows, &game);
        assert_eq!(blue_target(&workflows), Some(T::retroarch(None)));
        // Review/Apply rediscover synchronously and refuse the stale target.
        workflows.app.review_cheat_apply();
        workflows.app.start_cheat_apply(ctx.clone());
        let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
        assert!(matches!(
            workflow.transaction,
            crate::CheatTransactionState::Idle
        ));
        assert_eq!(
            workflow.transaction_notice.as_deref(),
            Some(crate::cheats_mods::CHEAT_TARGET_CHANGED)
        );
    }

    #[test]
    fn a_slow_emulator_folder_never_blocks_a_blue_frame() {
        let (ctx, mut workflows, game, fake) =
            psx_blue_with_fake_discovery(std::time::Duration::ZERO);
        blue_frame(&ctx, &mut workflows, &game);
        fake.delay_ms
            .store(600, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..5 {
            let started = std::time::Instant::now();
            blue_frame(&ctx, &mut workflows, &game);
            assert!(
                started.elapsed() < std::time::Duration::from_millis(400),
                "a frame waited for discovery: {:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn confirmation_revalidation_never_blocks_on_a_slow_emulator_folder() {
        let (ctx, mut workflows, game, fake) =
            psx_blue_with_fake_discovery(std::time::Duration::from_secs(3600));
        blue_frame(&ctx, &mut workflows, &game);
        fake.delay_ms
            .store(500, std::sync::atomic::Ordering::SeqCst);
        // Discovery that completed before the click does not count.
        let clicked_at = std::time::Instant::now();
        let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            workflows
                .app
                .cheat_route_target_validated_since(workflow, clicked_at, &ctx),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        // The background re-check finishes later and validates the target.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
            let polled = std::time::Instant::now();
            let validation = workflows
                .app
                .cheat_route_target_validated_since(workflow, clicked_at, &ctx);
            assert!(polled.elapsed() < std::time::Duration::from_millis(200));
            if let Some(current) = validation {
                assert!(current);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "re-check never finished"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn blue_shows_the_target_change_notice() {
        let (ctx, mut workflows, game, _fake) =
            psx_blue_with_fake_discovery(std::time::Duration::from_secs(3600));
        blue_frame(&ctx, &mut workflows, &game);
        workflows.app.cheat_emulator_selections.insert(
            PathBuf::from("/roms/ff7.chd"),
            archivefs_core::patch_manager::CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
        );
        blue_frame(&ctx, &mut workflows, &game);
        let mut activity = Activity::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = workflows.show_cheats(ui, Some(&game), &mut activity);
            });
        });
        let text = format!("{:?}", output.shapes);
        assert!(text.contains("Cheat target changed"), "notice not rendered");
    }

    #[test]
    fn blue_explains_an_unsupported_target_after_a_change() {
        use archivefs_core::patch_manager::CheatRouteTarget as T;
        let path = "/roms/sf2.zip";
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.app = cheat_app_without_scan(path, "Arcade");
        workflows
            .app
            .cheat_emulator_selections
            .insert(PathBuf::from(path), T::retroarch(Some("fbneo")));
        let game = blue_cheat_game(path, "Arcade");
        blue_frame(&ctx, &mut workflows, &game);
        assert_eq!(blue_target(&workflows), Some(T::retroarch(Some("fbneo"))));
        workflows
            .app
            .cheat_emulator_selections
            .insert(PathBuf::from(path), T::standalone("mame"));
        blue_frame(&ctx, &mut workflows, &game);
        let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
        assert_eq!(blue_target(&workflows), None);
        assert_eq!(
            workflow.routing.decision.headline(),
            archivefs_core::patch_manager::MAME_CHEAT_ROUTE_HEADLINE
        );
        assert!(!workflows.app.revalidate_cheat_target());
    }

    #[test]
    fn adf_trainer_native_dispatch_is_reachable_without_promoting_identity_or_changing_launch_target()
     {
        for platform in [Some("Amiga"), None] {
            let ctx = egui::Context::default();
            let mut workflows = NativeWorkflows::new(ctx.clone());
            workflows.app = crate::tests::app_with_cheats_mods_context();
            let path = PathBuf::from("/synthetic/floppy.adf");
            let workflow = workflows.app.cheat_workflow.as_mut().unwrap();
            workflow.archive_path = path.clone();
            workflow.platform = platform.map(str::to_owned);
            let previous_route = workflow.routing.clone();
            let previous_identity = workflow.identity_request.clone();
            let game =
                crate::gui_v2::library::Game::from_archive(archivefs_core::PersistedArchive {
                    id: 1,
                    source_folder_id: 1,
                    relative_path: "floppy.adf".into(),
                    absolute_path: path,
                    archive_kind: "direct_file".into(),
                    display_name: "Synthetic floppy".into(),
                    normalized_name: "synthetic".into(),
                    size_bytes: None,
                    modified_time_unix_seconds: None,
                    platform: platform.map(str::to_owned),
                    platform_source: None,
                    last_known_health: "unknown".into(),
                    last_seen_at: String::new(),
                    last_verified_missing_at: None,
                    identity_report: None,
                });
            assert!(!game.identified);
            let mut activity = Activity::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(
                        workflows
                            .show_cheats(ui, Some(&game), &mut activity)
                            .is_none()
                    );
                });
            });
            let text = format!("{:?}", output.shapes);
            assert!(text.contains("Amiga ADF trainers"));
            assert!(text.contains("Preview only"));
            assert!(!text.contains("CUSTOM1"));
            let workflow = workflows.app.cheat_workflow.as_ref().unwrap();
            assert_eq!(workflow.routing, previous_route);
            assert_eq!(workflow.identity_request, previous_identity);
        }
    }

    #[test]
    fn recheck_never_starts_a_second_check_for_the_same_game() {
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.select(Path::new("/synthetic/a.iso"));
        workflows.recheck_readiness_in_place(&ctx);
        let first = workflows
            .app
            .selected_evidence_ui
            .selected_evidence_generation;
        workflows.recheck_readiness_in_place(&ctx);
        assert_eq!(
            workflows
                .app
                .selected_evidence_ui
                .selected_evidence_generation,
            first,
            "a running check must not be duplicated"
        );
    }

    /// Seen in the window on 29c6c91c: the refusal said "press Choose the
    /// emulator", and the button was not there.
    #[test]
    fn a_refusal_that_names_the_emulator_button_shows_it() {
        use crate::emulator_setup::readiness_input::{NO_DOLPHIN_READY, SEVERAL_DOLPHINS};
        for why in [NO_DOLPHIN_READY, SEVERAL_DOLPHINS] {
            assert!(refusal_offers_the_emulator_page(why), "{why}");
        }
        let mut readiness = crate::EmulatorReadinessState::default();
        let refusal = |readiness: &crate::EmulatorReadinessState| {
            crate::emulator_setup::readiness_input::dolphin_archive_setup(
                readiness, "GameCube", None,
            )
            .err()
            .map(|refused| refused.why)
            .unwrap()
        };
        readiness.dolphin_local_profiles = DolphinLocalProfilesState::Error("none".into());
        assert!(refusal_offers_the_emulator_page(&refusal(&readiness)));
        // Nothing to choose while the search is still running.
        readiness.dolphin_local_profiles = DolphinLocalProfilesState::NotScanned;
        assert!(!refusal_offers_the_emulator_page(&refusal(&readiness)));
    }

    #[test]
    fn check_again_looks_for_dolphin_and_pcsx2_once_more() {
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.select(Path::new("/synthetic/a.iso"));
        let earlier = "the look before Dolphin was set up";
        workflows.app.emulator_readiness.dolphin_local_profiles =
            DolphinLocalProfilesState::Error(earlier.into());
        workflows.app.emulator_readiness.pcsx2_launch_profiles =
            Pcsx2LaunchProfilesState::Error(earlier.into());
        workflows.recheck_readiness_in_place(&ctx);
        assert!(matches!(
            workflows.app.emulator_readiness.dolphin_local_profiles,
            DolphinLocalProfilesState::Scanning { .. }
        ));
        assert!(matches!(
            workflows.app.emulator_readiness.pcsx2_launch_profiles,
            Pcsx2LaunchProfilesState::Scanning { .. }
        ));
    }

    #[test]
    fn recheck_after_a_game_change_supersedes_the_older_result() {
        let ctx = egui::Context::default();
        let mut workflows = NativeWorkflows::new(ctx.clone());
        workflows.select(Path::new("/synthetic/a.iso"));
        workflows.recheck_readiness_in_place(&ctx);
        let first = workflows
            .app
            .selected_evidence_ui
            .selected_evidence_generation;
        workflows.select(Path::new("/synthetic/b.iso"));
        workflows.recheck_readiness_in_place(&ctx);
        // A late result for game A carries the old generation and is dropped by
        // the pipeline's generation check; the state now belongs to game B.
        assert!(
            workflows
                .app
                .selected_evidence_ui
                .selected_evidence_generation
                > first
        );
        assert!(matches!(
            &workflows.app.selected_evidence_ui.selected_evidence,
            selected_evidence_page::SelectedEvidenceState::Loading { path, .. }
                if path == Path::new("/synthetic/b.iso")
        ));
    }

    #[test]
    fn recovery_routes_use_existing_gui_v2_sections() {
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::CheatsMods),
                )
            ),
            Some(Route::Task {
                section: Section::Mods,
                game: 42,
            })
        );
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::Sources),
                )
            ),
            Some(Route::Section(Section::Sources))
        );
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::Problems),
                )
            ),
            Some(Route::Section(Section::Problems))
        );
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::EmulatorSetup),
                )
            ),
            Some(Route::Section(Section::Emulators))
        );
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::BiosProjection),
                )
            ),
            Some(Route::Section(Section::Firmware))
        );
    }

    #[test]
    fn details_fallback_does_not_navigate_or_mutate() {
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::ReviewDetails
            ),
            None
        );
    }

    #[test]
    fn only_launchable_or_unassessed_installations_can_be_chosen() {
        use archivefs_core::launch::installation_support::LaunchSupport;
        assert!(!super::lifecycle_choice_is_launchable(
            &LaunchSupport::NotLaunchableYet {
                reason: "no binding".into()
            }
        ));
        assert!(super::lifecycle_choice_is_launchable(
            &LaunchSupport::NotAssessed
        ));
    }

    #[test]
    fn lifecycle_status_never_calls_detected_installations_not_installed() {
        use archivefs_core::emulator_lifecycle::LifecycleState;

        assert_eq!(
            lifecycle_primary_state_label(LifecycleState::Missing, 0, false, false),
            "Not installed"
        );
        assert_eq!(
            lifecycle_primary_state_label(LifecycleState::Missing, 1, false, false),
            "Detected"
        );
        assert_eq!(
            lifecycle_primary_state_label(LifecycleState::MultipleInstallations, 2, false, false),
            "Multiple installs · choose one"
        );
        assert_eq!(
            lifecycle_primary_state_label(LifecycleState::Broken, 1, false, true),
            "Needs setup"
        );
    }

    #[test]
    fn firmware_recovery_uses_the_existing_firmware_route() {
        assert_eq!(
            NativeWorkflows::recovery_route(
                Some(42),
                launch_readiness_page::LaunchReadinessPageAction::OpenDoctor,
            ),
            Some(Route::Section(Section::Firmware))
        );
    }
}

/// Emulator Setup journey: change my emulator copy, then change it back.
///
/// The setup check assesses every copy it finds, whatever the saved choice,
/// so each copy that is not in use must keep an enabled "Use this
/// installation" button. Choices are supplied in memory only: these tests
/// never read or write the saved choices file.
#[cfg(test)]
mod lifecycle_setup_journey_tests {
    use super::{
        LIFECYCLE_AFTER_FORGET, LIFECYCLE_FORGET_BUTTON, LifecycleChoiceAction,
        lifecycle_choice_is_launchable, lifecycle_flatpak_note, lifecycle_forget_action,
        lifecycle_forget_clears_program, lifecycle_forget_offered, lifecycle_program_after_choice,
        lifecycle_program_setting_emulator, lifecycle_setup_installations, lifecycle_setup_view,
        lifecycle_stale_sentence, lifecycle_use_button,
    };

    /// A choice that is saved never reads as "EmuWiz picks another now":
    /// the forget line says what forgetting does, and a missing copy says
    /// Play does not start another instead (an unavailable drive by name).
    #[test]
    fn a_saved_choice_is_never_described_as_picking_automatically() {
        assert!(LIFECYCLE_AFTER_FORGET.starts_with("If you forget this choice"));
        let gone = lifecycle_stale_sentence(None);
        assert!(gone.contains("can no longer be found"), "{gone}");
        assert!(gone.contains("does not start another copy"), "{gone}");
        assert!(!gone.contains("picking automatically"), "{gone}");
        let away = lifecycle_stale_sentence(Some(
            &crate::emulator_install_choice::ChosenNote::Unavailable(std::path::PathBuf::from(
                "/media/usb/emulators",
            )),
        ));
        assert!(
            away.contains("/media/usb/emulators, which isn't available"),
            "{away}"
        );
        assert!(away.contains("does not start another copy"), "{away}");
        let link =
            lifecycle_stale_sentence(Some(&crate::emulator_install_choice::ChosenNote::Link));
        assert!(link.contains("is a link"), "{link}");
        assert!(link.contains("does not start another copy"), "{link}");
    }
    use crate::emulator_install_choice::Choice;
    use archivefs_core::emulator_inventory::{InstallationType, VersionConfidence, VersionSource};
    use archivefs_core::emulator_lifecycle::{
        EmulatorLifecycleInstallation, EmulatorLifecycleProjection, ExactBinding, LifecycleChannel,
        LifecycleProvenance, LifecycleState, LocalHealth, OwnershipCategory, UpdateAuthority,
        VersionEvidence,
    };
    use archivefs_core::launch::installation::InstallationKind;
    use archivefs_core::launch::installation_support::LaunchSupport;
    use eframe::egui;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// The six assessed emulators: lifecycle id and the Flatpak app id
    /// `launch::installation_known` knows for it.
    const ASSESSED: [(&str, &str); 6] = [
        ("PCSX2", "net.pcsx2.PCSX2"),
        ("DuckStation", "org.duckstation.DuckStation"),
        ("PPSSPP", "org.ppsspp.PPSSPP"),
        ("melonDS", "net.kuribo64.melonDS"),
        ("Dolphin", "org.DolphinEmu.dolphin-emu"),
        ("RPCS3", "net.rpcs3.RPCS3"),
    ];

    const GONE_NOTICE: &str = "Your selected installation can no longer be found.";
    const USE_BUTTON: &str = "Use this installation";
    const SELECTED: &str = "Currently selected";

    fn native_path(emulator_id: &str) -> PathBuf {
        let name = emulator_id.to_ascii_lowercase();
        PathBuf::from(format!("/opt/emuwiz-journey-fixture/{name}/bin/{name}"))
    }

    fn installation(
        emulator_id: &str,
        exact_binding: ExactBinding,
        installation_type: InstallationType,
        kind: InstallationKind,
    ) -> EmulatorLifecycleInstallation {
        EmulatorLifecycleInstallation {
            emulator_id: emulator_id.into(),
            exact_binding,
            installation_type,
            ownership_category: OwnershipCategory::Unknown,
            version: VersionEvidence {
                version: None,
                raw_output: None,
                source: VersionSource::Unknown,
                confidence: VersionConfidence::Unknown,
            },
            channel: LifecycleChannel::Unknown,
            local_health: LocalHealth::Unknown,
            launch_readiness: None,
            launch_support: LaunchSupport::Launchable { kind },
            package: None,
            update_authority: UpdateAuthority::Unknown,
            update_status: None,
            selected: false,
            provenance: LifecycleProvenance {
                discovered_by: vec!["fixture".into()],
                selected_by: Vec::new(),
                package_manager: None,
                flatpak_scope: None,
                metadata_timestamp_unix: None,
            },
        }
    }

    /// A native program and its Flatpak, both assessed as launchable, as the
    /// setup check reports them before any choice is applied.
    fn native_and_flatpak(emulator_id: &str, app_id: &str) -> EmulatorLifecycleProjection {
        EmulatorLifecycleProjection {
            schema_version: 1,
            emulator_id: emulator_id.into(),
            state: LifecycleState::MultipleInstallations,
            selected: None,
            stale_selected: false,
            installations: vec![
                installation(
                    emulator_id,
                    ExactBinding::NativeExecutable {
                        path: native_path(emulator_id),
                    },
                    InstallationType::SystemPackage,
                    InstallationKind::Native,
                ),
                installation(
                    emulator_id,
                    ExactBinding::FlatpakApp {
                        app_id: app_id.into(),
                    },
                    InstallationType::Flatpak,
                    InstallationKind::Flatpak,
                ),
            ],
        }
    }

    /// Choices as the saved file keys them: by lower-case emulator id.
    fn choices(emulator_id: &str, choice: Choice) -> BTreeMap<String, Choice> {
        BTreeMap::from([(emulator_id.to_ascii_lowercase(), choice)])
    }

    /// Per installation (native first, then Flatpak): whether it is the
    /// selected copy, and the "Use this installation" button decision.
    fn decisions(view: &[EmulatorLifecycleProjection]) -> Vec<(bool, Option<bool>)> {
        assert_eq!(view.len(), 1);
        view[0]
            .installations
            .iter()
            .map(|installation| (installation.selected, lifecycle_use_button(installation)))
            .collect()
    }

    fn render(
        projections: &[EmulatorLifecycleProjection],
        choices: &BTreeMap<String, Choice>,
    ) -> String {
        render_with(
            projections,
            choices,
            crate::tests::app_for_operation_tests(),
        )
    }

    /// [`render`] with the given app (its in-memory program settings).
    fn render_with(
        projections: &[EmulatorLifecycleProjection],
        choices: &BTreeMap<String, Choice>,
        mut app: crate::ArchiveFsApp,
    ) -> String {
        super::TEST_OPEN_ALL_CARDS.with(|open| open.set(true));
        let context = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 4000.0),
            )),
            ..Default::default()
        };
        let output = context.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                lifecycle_setup_installations(
                    ui,
                    projections,
                    choices,
                    choices,
                    &BTreeMap::new(),
                    &BTreeMap::new(),
                    &mut app,
                );
            });
        });
        crate::transaction_outcome::test_support::rendered_text(&output)
    }

    /// Before anything is chosen, Emulator Setup says beside each Flatpak
    /// EmuWiz can't start yet what Play can do with it, from the same core
    /// table Play's refusal reads; its button stays enabled. A Flatpak Play
    /// starts, and every native copy, get no note.
    #[test]
    fn a_flatpak_emuwiz_cannot_start_yet_is_named_before_it_is_chosen() {
        const NOT_YET: &str = "EmuWiz can't start this version yet";
        const FLOPPY: &str =
            "EmuWiz can start this version for floppy games, not yet for WHDLoad games";
        for (emulator_id, app_id, start) in
            archivefs_core::emulator_install_choice::FLATPAK_NOT_STARTABLE
        {
            let expected = match start {
                archivefs_core::emulator_install_choice::FlatpakStart::NotYet => NOT_YET,
                archivefs_core::emulator_install_choice::FlatpakStart::FloppyGamesOnly => FLOPPY,
            };
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let unchosen = BTreeMap::new();
            let view = lifecycle_setup_view(&projections, &unchosen);
            let notes: Vec<_> = view[0]
                .installations
                .iter()
                .map(|installation| {
                    lifecycle_flatpak_note(emulator_id, &installation.exact_binding)
                })
                .collect();
            assert_eq!(notes, vec![None, Some(expected)], "{emulator_id}");
            // Both stay choosable: the player may still choose the Flatpak.
            assert_eq!(
                decisions(&view),
                vec![(false, Some(true)), (false, Some(true))],
                "{emulator_id}"
            );
            let text = render(&projections, &unchosen);
            assert_eq!(text.matches(expected).count(), 1, "{emulator_id}\n{text}");
            assert_eq!(text.matches(USE_BUTTON).count(), 2, "{emulator_id}\n{text}");
        }
        assert_eq!(
            ["Flycast", "mGBA", "RMG"]
                .iter()
                .filter(|id| {
                    archivefs_core::emulator_install_choice::FLATPAK_NOT_STARTABLE
                        .iter()
                        .any(|(listed, _, start)| {
                            listed == *id
                                && *start
                                    == archivefs_core::emulator_install_choice::FlatpakStart::NotYet
                        })
                })
                .count(),
            3
        );
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let text = render(&projections, &BTreeMap::new());
            assert!(!text.contains(NOT_YET), "{emulator_id}\n{text}");
        }
    }

    #[test]
    fn flatpak_chosen_offers_the_native_copy() {
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let chosen = choices(
                emulator_id,
                Choice::Flatpak {
                    app_id: app_id.into(),
                },
            );
            let view = lifecycle_setup_view(&projections, &chosen);
            assert!(!view[0].stale_selected, "{emulator_id}");
            assert_eq!(
                decisions(&view),
                vec![(false, Some(true)), (true, None)],
                "{emulator_id}: native offered and enabled, Flatpak selected"
            );

            let text = render(&projections, &chosen);
            assert_eq!(text.matches(USE_BUTTON).count(), 1, "{emulator_id}\n{text}");
            assert_eq!(text.matches(SELECTED).count(), 1, "{emulator_id}\n{text}");
            assert!(!text.contains(GONE_NOTICE), "{emulator_id}\n{text}");
        }
    }

    #[test]
    fn native_chosen_again_offers_the_flatpak_copy() {
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let chosen = choices(
                emulator_id,
                Choice::Path {
                    path: native_path(emulator_id),
                },
            );
            let view = lifecycle_setup_view(&projections, &chosen);
            assert!(!view[0].stale_selected, "{emulator_id}");
            assert_eq!(
                decisions(&view),
                vec![(true, None), (false, Some(true))],
                "{emulator_id}: native selected, Flatpak offered and enabled"
            );

            let text = render(&projections, &chosen);
            assert_eq!(text.matches(USE_BUTTON).count(), 1, "{emulator_id}\n{text}");
            assert_eq!(text.matches(SELECTED).count(), 1, "{emulator_id}\n{text}");
            assert!(!text.contains(GONE_NOTICE), "{emulator_id}\n{text}");
        }
    }

    /// After a restart the saved program setting names the chosen copy under
    /// another kind than the scan does, so the scan calls it broken. The
    /// choice itself is found, so the card must not say "Needs attention".
    #[test]
    fn a_chosen_copy_that_is_found_never_needs_attention_after_a_restart() {
        for (emulator_id, app_id) in ASSESSED {
            let mut scanned = native_and_flatpak(emulator_id, app_id);
            scanned.state = LifecycleState::Broken;
            scanned.stale_selected = true;
            let chosen = choices(
                emulator_id,
                Choice::Path {
                    path: native_path(emulator_id),
                },
            );
            let view = lifecycle_setup_view(&[scanned.clone()], &chosen);
            assert!(!view[0].stale_selected, "{emulator_id}");
            assert_eq!(view[0].state, LifecycleState::MultipleInstallations);
            let text = render(&[scanned], &chosen);
            assert!(!text.contains("Needs attention"), "{emulator_id}\n{text}");
            assert_eq!(text.matches(SELECTED).count(), 1, "{emulator_id}\n{text}");
        }
    }

    #[test]
    fn a_chosen_copy_that_is_gone_offers_both_copies() {
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let chosen = choices(
                emulator_id,
                Choice::Path {
                    path: PathBuf::from(format!(
                        "/nonexistent/emuwiz-journey-fixture/{}/removed",
                        emulator_id.to_ascii_lowercase()
                    )),
                },
            );
            let view = lifecycle_setup_view(&projections, &chosen);
            assert!(view[0].stale_selected, "{emulator_id}");
            assert_eq!(
                decisions(&view),
                vec![(false, Some(true)), (false, Some(true))],
                "{emulator_id}: both copies offered and enabled"
            );

            let text = render(&projections, &chosen);
            assert!(text.contains(GONE_NOTICE), "{emulator_id}\n{text}");
            assert_eq!(text.matches(USE_BUTTON).count(), 2, "{emulator_id}\n{text}");
            assert!(!text.contains(SELECTED), "{emulator_id}\n{text}");
        }
    }

    /// "Forget this choice" is offered only when a choice is saved (a copy
    /// that is there, or one that has gone); pressing it asks for Forget.
    /// Nothing is pressed here, so no choice is written.
    #[test]
    fn forget_is_offered_only_when_a_choice_is_saved() {
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let unchosen = BTreeMap::new();
            let native = choices(
                emulator_id,
                Choice::Path {
                    path: native_path(emulator_id),
                },
            );
            let gone = choices(
                emulator_id,
                Choice::Path {
                    path: PathBuf::from("/nonexistent/emuwiz-journey-fixture/removed"),
                },
            );
            assert!(!lifecycle_forget_offered(&unchosen, emulator_id));
            assert!(lifecycle_forget_offered(&native, emulator_id));
            assert!(lifecycle_forget_offered(&gone, emulator_id));
            assert_eq!(
                lifecycle_forget_action(&native, emulator_id, true),
                Some(LifecycleChoiceAction::Forget)
            );
            assert_eq!(lifecycle_forget_action(&native, emulator_id, false), None);
            assert_eq!(lifecycle_forget_action(&unchosen, emulator_id, true), None);

            let text = render(&projections, &unchosen);
            assert!(
                !text.contains(LIFECYCLE_FORGET_BUTTON),
                "{emulator_id}\n{text}"
            );
            let text = render(&projections, &native);
            assert_eq!(
                text.matches(LIFECYCLE_FORGET_BUTTON).count(),
                1,
                "{emulator_id}\n{text}"
            );
            let text = render(&projections, &gone);
            assert!(text.contains(GONE_NOTICE), "{emulator_id}\n{text}");
            assert_eq!(
                text.matches(LIFECYCLE_FORGET_BUTTON).count(),
                1,
                "{emulator_id}\n{text}"
            );
        }
    }

    /// Switching between two copies and resetting: native chosen leaves the
    /// Flatpak choosable and the other way round; with the choice forgotten
    /// (the in-memory choices without that key) nothing is selected and both
    /// copies are choosable.
    #[test]
    fn switching_copies_and_forgetting_the_choice_leaves_both_choosable() {
        for (emulator_id, app_id) in ASSESSED {
            let projections = [native_and_flatpak(emulator_id, app_id)];
            let native = choices(
                emulator_id,
                Choice::Path {
                    path: native_path(emulator_id),
                },
            );
            let flatpak = choices(
                emulator_id,
                Choice::Flatpak {
                    app_id: app_id.into(),
                },
            );
            assert_eq!(
                decisions(&lifecycle_setup_view(&projections, &native)),
                vec![(true, None), (false, Some(true))],
                "{emulator_id}"
            );
            assert_eq!(
                decisions(&lifecycle_setup_view(&projections, &flatpak)),
                vec![(false, Some(true)), (true, None)],
                "{emulator_id}"
            );
            let mut forgotten = native.clone();
            forgotten.remove(&emulator_id.to_ascii_lowercase());
            let view = lifecycle_setup_view(&projections, &forgotten);
            assert!(view[0].selected.is_none(), "{emulator_id}");
            assert!(!view[0].stale_selected, "{emulator_id}");
            assert_eq!(
                decisions(&view),
                vec![(false, Some(true)), (false, Some(true))],
                "{emulator_id}"
            );
            let text = render(&projections, &forgotten);
            assert!(
                !text.contains(LIFECYCLE_FORGET_BUTTON),
                "{emulator_id}\n{text}"
            );
            assert_eq!(text.matches(USE_BUTTON).count(), 2, "{emulator_id}\n{text}");
        }
    }

    /// Before Forget, the card says only what is certain: forgetting the
    /// choice lets EmuWiz pick automatically again (while it is saved, Play
    /// starts only the chosen copy). It never counts copies (which copy Play then
    /// starts is the finders' answer: mGBA or Azahar off `PATH`, opt-in
    /// Mesen, two copies of one kind), so whatever is installed, chosen or
    /// gone, the line is the same.
    #[test]
    fn forget_says_emuwiz_goes_back_to_picking_automatically() {
        let (emulator_id, app_id) = ASSESSED[0];
        let native = choices(
            emulator_id,
            Choice::Path {
                path: native_path(emulator_id),
            },
        );
        let gone = choices(
            emulator_id,
            Choice::Path {
                path: PathBuf::from("/nonexistent/emuwiz-journey-fixture/removed"),
            },
        );
        let both = native_and_flatpak(emulator_id, app_id);
        let mut one = native_and_flatpak(emulator_id, app_id);
        one.installations.truncate(1);
        let mut none = native_and_flatpak(emulator_id, app_id);
        none.installations.clear();
        for (projection, chosen) in [(&both, &native), (&one, &gone), (&none, &gone)] {
            let text = render(std::slice::from_ref(projection), chosen);
            assert!(text.contains(LIFECYCLE_AFTER_FORGET), "{text}");
            assert!(
                LIFECYCLE_AFTER_FORGET.starts_with("If you forget this choice"),
                "{text}"
            );
            assert!(!text.contains("Play will then use"), "{text}");
            assert!(!text.contains("Play will ask you"), "{text}");
        }
    }

    /// Forget for xemu clears its program setting as for every program
    /// emulator, so Play picks automatically, as Setup then says, and never
    /// falls back to the old program. Applied to in-memory settings, as
    /// `lifecycle_forget` applies it; nothing is pressed or written.
    #[test]
    fn forget_for_xemu_clears_its_program_so_play_picks_automatically() {
        use crate::emulator_setup::readiness_input::xemu_play_program;
        use crate::emulator_setup_overrides::{EmulatorPathOverrides, OverridableEmulator};
        use archivefs_core::emulator_install_choice::set_in_memory_for_test;
        let old = PathBuf::from("/opt/emuwiz-journey-fixture/xemu-kvm");
        let mut overrides = EmulatorPathOverrides::default();
        overrides.set_executable_in_memory(OverridableEmulator::Xemu, Some(old.clone()));
        set_in_memory_for_test("xemu", Some(Choice::Path { path: old.clone() }));
        let before = xemu_play_program(overrides.executable(OverridableEmulator::Xemu));
        assert_eq!(before.as_deref(), Some(old.as_path()));

        // Forget: the choice goes, and the program setting it names.
        set_in_memory_for_test("xemu", None);
        let cleared = lifecycle_program_setting_emulator("xemu");
        assert_eq!(cleared, Some(OverridableEmulator::Xemu));
        overrides.set_executable_in_memory(OverridableEmulator::Xemu, None);
        assert_eq!(overrides.executable(OverridableEmulator::Xemu), None);
        // Play's copy is the automatic one: no program is forced on it.
        let after = xemu_play_program(overrides.executable(OverridableEmulator::Xemu));
        assert_eq!(after, None);
        assert_eq!(
            LIFECYCLE_AFTER_FORGET,
            "If you forget this choice, EmuWiz goes back to picking automatically."
        );
    }

    /// Before Forget the card says it also clears the program set in EmuWiz,
    /// only while such a setting exists; choosing a program copy again sets
    /// it again (the decision "Use this installation" and Browse act on,
    /// applied to in-memory settings; nothing is pressed or written).
    #[test]
    fn forget_names_the_program_setting_and_choosing_again_restores_it() {
        use crate::emulator_setup_overrides::{EmulatorPathOverrides, OverridableEmulator};
        let (emulator_id, app_id) = ASSESSED[0];
        let projections = [native_and_flatpak(emulator_id, app_id)];
        let native = choices(
            emulator_id,
            Choice::Path {
                path: native_path(emulator_id),
            },
        );
        let line = format!("This also clears the program set for {emulator_id} in EmuWiz.");
        let mut overrides = EmulatorPathOverrides::default();
        assert_eq!(
            lifecycle_forget_clears_program(emulator_id, &overrides),
            None
        );

        // Choosing the program copy sets the program setting.
        let (emulator, path) = lifecycle_program_after_choice(
            emulator_id,
            &ExactBinding::NativeExecutable {
                path: native_path(emulator_id),
            },
        )
        .expect("PCSX2 keeps a program setting");
        assert_eq!(emulator, OverridableEmulator::Pcsx2);
        assert_eq!(path.as_deref(), Some(native_path(emulator_id).as_path()));
        overrides.set_executable_in_memory(emulator, path);
        assert_eq!(
            overrides.executable(emulator),
            Some(native_path(emulator_id).as_path())
        );
        assert_eq!(
            lifecycle_forget_clears_program(emulator_id, &overrides),
            Some(line.clone())
        );
        // A Flatpak copy leaves no program set.
        assert_eq!(
            lifecycle_program_after_choice(
                emulator_id,
                &ExactBinding::FlatpakApp {
                    app_id: app_id.into(),
                },
            ),
            Some((OverridableEmulator::Pcsx2, None))
        );
        // No program setting kept (melonDS): no line.
        assert_eq!(
            lifecycle_program_after_choice(
                "melonDS",
                &ExactBinding::NativeExecutable {
                    path: native_path("melonDS")
                }
            ),
            None
        );
        let mut xemu = EmulatorPathOverrides::default();
        xemu.set_executable_in_memory(
            OverridableEmulator::Xemu,
            Some(PathBuf::from("/opt/emuwiz-journey-fixture/xemu")),
        );
        assert_eq!(
            lifecycle_forget_clears_program("xemu", &xemu),
            Some("This also clears the program set for xemu in EmuWiz.".into())
        );

        // On the card: only with the setting, and only beside Forget.
        let text = render(&projections, &native);
        assert!(!text.contains(&line), "{text}");
        let mut app = crate::tests::app_for_operation_tests();
        app.emulator_readiness.emulator_setup_overrides = overrides.clone();
        let text = render_with(&projections, &native, app);
        assert_eq!(text.matches(line.as_str()).count(), 1, "{text}");
        let mut app = crate::tests::app_for_operation_tests();
        app.emulator_readiness.emulator_setup_overrides = overrides;
        let text = render_with(&projections, &BTreeMap::new(), app);
        assert!(!text.contains(&line), "{text}");
    }

    /// mGBA chosen as a Flatpak that is there: its card says Play uses
    /// RetroArch for these games; not before anything is chosen, not for a
    /// gone choice, and not for PCSX2.
    const OPEN_CONTROL: &str = "Copies found and settings";

    fn find_text(shape: &egui::Shape, wanted: &str, found: &mut Option<egui::Pos2>) {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == wanted => {
                found.get_or_insert(text.pos + egui::vec2(12.0, 6.0));
            }
            egui::Shape::Vec(nested) => nested.iter().for_each(|s| find_text(s, wanted, found)),
            _ => {}
        }
    }

    /// Draws the page the way a person meets it: every card as it starts
    /// (no test switch), then, when `press` is set, a real click on the
    /// first card's "Copies found and settings" control. Returns the text
    /// of the first frame and of the last.
    fn frames_as_a_person(
        projections: &[EmulatorLifecycleProjection],
        choices: &BTreeMap<String, Choice>,
        play: &BTreeMap<String, super::super::environment::PlayState>,
        press: bool,
    ) -> (String, String) {
        super::TEST_OPEN_ALL_CARDS.with(|open| open.set(false));
        let context = egui::Context::default();
        let mut app = crate::tests::app_for_operation_tests();
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 4000.0),
                )),
                events,
                ..Default::default()
            };
            context.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    lifecycle_setup_installations(
                        ui,
                        projections,
                        choices,
                        choices,
                        &BTreeMap::new(),
                        play,
                        &mut app,
                    );
                });
            })
        };
        let first = frame(Vec::new());
        let before = crate::transaction_outcome::test_support::rendered_text(&first);
        if !press {
            return (before.clone(), before);
        }
        let mut at = None;
        for clipped in &first.shapes {
            find_text(&clipped.shape, OPEN_CONTROL, &mut at);
        }
        let at = at.expect("the shut card shows its open control");
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![button(true)]);
        frame(vec![button(false)]);
        let last = frame(Vec::new());
        (
            before,
            crate::transaction_outcome::test_support::rendered_text(&last),
        )
    }

    /// A shut card says what Play will do and shows the control that opens
    /// it; pressing that control opens the card (the person's own step,
    /// without the test switch).
    #[test]
    fn a_shut_card_shows_what_play_does_and_opens_when_its_control_is_pressed() {
        let (emulator_id, app_id) = ASSESSED[0];
        let projections = [native_and_flatpak(emulator_id, app_id)];
        // One copy chosen and found: nothing needs the person, so it starts shut.
        let chosen = choices(
            emulator_id,
            Choice::Path {
                path: native_path(emulator_id),
            },
        );
        let play = BTreeMap::from([(
            emulator_id.to_ascii_lowercase(),
            super::super::environment::PlayState {
                kind: super::super::environment::PlayStateKind::Ready,
                sentence: String::new(),
                starts: Some("the installed copy".into()),
            },
        )]);
        let (shut, opened) = frames_as_a_person(&projections, &chosen, &play, true);
        assert!(shut.contains("Starts: the installed copy"), "{shut}");
        assert!(shut.contains(OPEN_CONTROL), "{shut}");
        assert!(!shut.contains(USE_BUTTON), "starts shut:\n{shut}");
        assert!(opened.contains(USE_BUTTON), "pressing opens it:\n{opened}");
    }

    /// Seen in the window: the path of a version EmuWiz installed is long,
    /// and from its card on the page was moved off its left edge.
    #[test]
    fn a_long_program_path_does_not_move_the_page_off_its_left_edge() {
        super::TEST_OPEN_ALL_CARDS.with(|open| open.set(false));
        let (emulator_id, app_id) = ASSESSED[0];
        let projections = [native_and_flatpak(emulator_id, app_id)];
        let chosen = choices(
            emulator_id,
            Choice::Path {
                path: native_path(emulator_id),
            },
        );
        let left_edge = |starts: &str| {
            let play = BTreeMap::from([(
                emulator_id.to_ascii_lowercase(),
                super::super::environment::PlayState {
                    kind: super::super::environment::PlayStateKind::Ready,
                    sentence: String::new(),
                    starts: Some(starts.into()),
                },
            )]);
            let context = egui::Context::default();
            let mut app = crate::tests::app_for_operation_tests();
            let mut at = None;
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 4000.0),
                    )),
                    ..Default::default()
                };
                let output = context.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        lifecycle_setup_installations(
                            ui,
                            &projections,
                            &chosen,
                            &chosen,
                            &BTreeMap::new(),
                            &play,
                            &mut app,
                        );
                    });
                });
                at = None;
                for clipped in &output.shapes {
                    find_text(&clipped.shape, OPEN_CONTROL, &mut at);
                }
            }
            at.expect("the card's own control is drawn").x
        };
        let long = format!("/home/user/{}/second.AppImage", "installs-".repeat(14));
        assert_eq!(left_edge(&long), left_edge("/a.AppImage"));
    }

    /// A card that needs the person never hides that behind a shut face: a
    /// chosen copy that has gone starts open, and one Play cannot start says
    /// so in words on its shut face.
    /// A card never says "Not installed" when something was found: Play's
    /// "nothing it can start" becomes "found, cannot be used" with Play's reason.
    #[test]
    fn a_found_copy_play_refuses_is_never_called_not_installed() {
        let (emulator_id, app_id) = ASSESSED[0];
        let play = BTreeMap::from([(
            emulator_id.to_ascii_lowercase(),
            super::super::environment::PlayState {
                kind: super::super::environment::PlayStateKind::NotInstalled,
                sentence: "No PCSX2 that Play can start was found. Set one up in Emulator Setup."
                    .into(),
                starts: None,
            },
        )]);
        let found = [native_and_flatpak(emulator_id, app_id)];
        let (face, _) = frames_as_a_person(&found, &BTreeMap::new(), &play, false);
        assert!(!face.contains("Not installed"), "{face}");
        assert!(
            face.contains(
                "EmuWiz found copies of this emulator on this computer, but Play cannot start them."
            ),
            "{face}"
        );
        assert!(
            face.contains("No PCSX2 that Play can start was found"),
            "{face}"
        );
        // Nothing found at all is not a card: one line in the shut section
        // at the bottom, counted in its title.
        let mut none = native_and_flatpak(emulator_id, app_id);
        none.installations.clear();
        let (face, _) = frames_as_a_person(&[none], &BTreeMap::new(), &play, false);
        assert!(face.contains("Emulators you can add (1)"), "{face}");
        assert!(!face.contains("EmuWiz found"), "{face}");
        assert!(
            !face.contains("Install\n"),
            "its row is hidden while shut:\n{face}"
        );
    }

    /// The card offers "Install another version" when the engine says yes for
    /// a kind, and otherwise shows the engine's own reason as one sentence;
    /// the page keeps no list of its own.
    #[test]
    fn the_card_shows_the_install_button_or_the_engines_reason() {
        use archivefs_core::managed_emulator_install::beside::{BesideProfile, beside_offer};
        let (emulator_id, app_id) = ASSESSED[0];
        let projections = [native_and_flatpak(emulator_id, app_id)];
        let text = render(&projections, &BTreeMap::new());
        let id = emulator_id.to_ascii_lowercase();
        let shared = beside_offer(&id, BesideProfile::Shared);
        let separate = beside_offer(&id, BesideProfile::Separate);
        assert!(text.contains("Another version"), "{text}");
        // The shared kind is held back by the page until it makes the backup
        // first, so only the separate kind decides the button today.
        let _ = &shared;
        match (&Err::<(), String>(String::new()), &separate) {
            (Err(_), Err(reason)) => {
                assert!(!text.contains("Install another version"), "{text}");
                assert!(text.contains(reason.as_str()), "{text}");
            }
            _ => assert!(text.contains("Install another version"), "{text}"),
        }
    }

    /// A program in EmuWiz's own folder for versions installed beside is
    /// recognised, so the card never lets the general choice take it.
    #[test]
    fn a_late_cancel_never_turns_a_later_failure_into_a_cancellation() {
        let context = egui::Context::default();
        let mark = egui::Id::new("beside-cancel-pressed");
        // Cancel pressed too late: the install succeeds, and the mark is gone.
        context.data_mut(|data| data.insert_temp(mark, true));
        assert!(!super::take_cancel_mark(&context, false, true));
        // The next, real failure is a failure.
        assert!(!super::take_cancel_mark(&context, false, false));
        // A Cancel that did stop an install is a cancellation, once.
        context.data_mut(|data| data.insert_temp(mark, true));
        assert!(super::take_cancel_mark(&context, false, false));
        assert!(!super::take_cancel_mark(&context, false, false));
        // An Undo never reads or clears an install's mark.
        context.data_mut(|data| data.insert_temp(mark, true));
        assert!(!super::take_cancel_mark(&context, true, false));
    }

    #[test]
    fn a_freshly_installed_profile_is_first_time_until_something_is_inside() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        std::fs::create_dir_all(dir.path().join(".local/share")).unwrap();
        assert!(!super::profile_has_settings(dir.path()));
        std::fs::create_dir_all(dir.path().join(".config/ppsspp")).unwrap();
        assert!(super::profile_has_settings(dir.path()));
        let other = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(other.path().join(".local/share/cemu")).unwrap();
        assert!(super::profile_has_settings(other.path()));
        assert!(!super::profile_has_settings(&other.path().join("missing")));
    }

    #[test]
    fn a_version_installed_beside_is_chosen_by_its_own_button_when_it_may_be() {
        use std::path::Path;
        let copy = Path::new("/data/emulators/ppsspp/installs/2/PPSSPP.AppImage");
        let other = Path::new("/home/user/Applications/PPSSPP.AppImage");
        // Set up (or shared): the button is there.
        assert_eq!(
            super::beside_choose_state(Some(other), copy, true, true),
            super::BesideChoose::CanChoose
        );
        assert_eq!(
            super::beside_choose_state(None, copy, false, false),
            super::BesideChoose::CanChoose
        );
        // Chosen: the card says Play uses it, no button.
        assert_eq!(
            super::beside_choose_state(Some(copy), copy, true, true),
            super::BesideChoose::PlayUsesThis
        );
        // Going back: the other program chosen again, the button is back.
        assert_eq!(
            super::beside_choose_state(Some(other), copy, true, true),
            super::BesideChoose::CanChoose
        );
        // A separate copy with no settings yet is never offered.
        assert_eq!(
            super::beside_choose_state(Some(other), copy, true, false),
            super::BesideChoose::OpenItOnceFirst
        );
    }

    #[test]
    fn a_program_in_the_installs_folder_is_never_chosen_without_the_list() {
        let root = std::path::Path::new("/home/user/.local/share/emuwiz");
        let beside = root.join("emulators/cemu/installs/abc123/Cemu.AppImage");
        assert!(super::is_in_emuwiz_installs(root, &beside));
        for other in [
            root.join("emulators/cemu/current/Cemu.AppImage"),
            std::path::PathBuf::from("/usr/bin/cemu"),
            root.join("installs/abc123/Cemu.AppImage"),
        ] {
            assert!(!super::is_in_emuwiz_installs(root, &other), "{other:?}");
        }
    }

    #[test]
    fn a_card_that_needs_the_person_is_never_shut_on_a_silent_face() {
        let (emulator_id, app_id) = ASSESSED[0];
        let mut gone = native_and_flatpak(emulator_id, app_id);
        gone.stale_selected = true;
        let stale = choices(
            emulator_id,
            Choice::Path {
                path: PathBuf::from("/nonexistent/emuwiz-journey-fixture/removed"),
            },
        );
        let (face, _) = frames_as_a_person(&[gone], &stale, &BTreeMap::new(), false);
        assert!(face.contains(GONE_NOTICE), "starts open:\n{face}");

        let several = native_and_flatpak(emulator_id, app_id);
        let (face, _) = frames_as_a_person(&[several], &BTreeMap::new(), &BTreeMap::new(), false);
        assert!(
            face.contains(USE_BUTTON),
            "several copies and none chosen start open:\n{face}"
        );

        let chosen = choices(
            emulator_id,
            Choice::Path {
                path: native_path(emulator_id),
            },
        );
        let play = BTreeMap::from([(
            emulator_id.to_ascii_lowercase(),
            super::super::environment::PlayState {
                kind: super::super::environment::PlayStateKind::NeedsAttention,
                sentence: "Play cannot start this copy: its program file is missing.".into(),
                starts: None,
            },
        )]);
        let projections = [native_and_flatpak(emulator_id, app_id)];
        let (face, _) = frames_as_a_person(&projections, &chosen, &play, false);
        assert!(
            face.contains("Play cannot start this copy: its program file is missing."),
            "a problem is stated in words on the shut face:\n{face}"
        );
    }

    #[test]
    fn a_chosen_mgba_card_says_play_uses_retroarch() {
        const SAID: &str =
            "Play uses RetroArch for these games; your chosen mGBA isn't used for them yet.";
        let projections = [native_and_flatpak("mGBA", "io.mgba.mGBA")];
        let flatpak = choices(
            "mGBA",
            Choice::Flatpak {
                app_id: "io.mgba.mGBA".into(),
            },
        );
        let text = render(&projections, &flatpak);
        assert_eq!(text.matches(SAID).count(), 1, "{text}");
        let text = render(&projections, &BTreeMap::new());
        assert!(!text.contains(SAID), "{text}");
        let gone = choices(
            "mGBA",
            Choice::Path {
                path: PathBuf::from("/nonexistent/emuwiz-journey-fixture/removed"),
            },
        );
        let text = render(&projections, &gone);
        assert!(!text.contains(SAID), "{text}");
        let (emulator_id, app_id) = ASSESSED[0];
        let pcsx2 = choices(
            emulator_id,
            Choice::Flatpak {
                app_id: app_id.into(),
            },
        );
        let text = render(&[native_and_flatpak(emulator_id, app_id)], &pcsx2);
        assert!(!text.contains("isn't used for them yet"), "{text}");
    }

    #[test]
    fn only_a_not_launchable_yet_copy_cannot_be_chosen() {
        for kind in [
            InstallationKind::Native,
            InstallationKind::AppImage,
            InstallationKind::Flatpak,
        ] {
            assert!(lifecycle_choice_is_launchable(&LaunchSupport::Launchable {
                kind
            }));
        }
        assert!(lifecycle_choice_is_launchable(
            &LaunchSupport::AwaitingConfirmation {
                path: PathBuf::from("/opt/emuwiz-journey-fixture/found.AppImage"),
            }
        ));
        assert!(lifecycle_choice_is_launchable(&LaunchSupport::NotAssessed));
        assert!(!lifecycle_choice_is_launchable(
            &LaunchSupport::NotLaunchableYet {
                reason: "no launch binding".into(),
            }
        ));
    }

    #[test]
    fn the_setup_page_never_sends_people_to_itself() {
        for (said, here) in [
            (
                "No PCSX2 that Play can start was found. Set one up in Emulator Setup.",
                "No PCSX2 that Play can start was found. Set one up below.",
            ),
            (
                "The Cemu you chose can't be used: it is gone. Open Emulator Setup to choose again.",
                "The Cemu you chose can't be used: it is gone. Choose again.",
            ),
        ] {
            assert_eq!(super::on_this_page(said), here);
        }
    }
}

/// What Emulator Setup asks of the window after a draw.
pub(super) struct SetupPageAnswer {
    /// A program was chosen since the last setup check.
    pub recheck: bool,
    pub open_bios: bool,
}

/// A sentence written for the Play page, on the page it sends people to.
fn on_this_page(sentence: &str) -> String {
    sentence
        .replace("Open Emulator Setup to choose", "Choose")
        .replace(" in Emulator Setup", " below")
}

fn lifecycle_setup_panel(
    ui: &mut egui::Ui,
    environment: &EnvironmentSnapshot,
    app: &mut ArchiveFsApp,
) -> bool {
    let alone = super::setup_target::is_alone(ui.ctx());
    ui.heading(if alone {
        "Installed copies"
    } else {
        "Your emulators"
    });
    ui.label(if alone { "Every copy EmuWiz found, and which one starts your games. Press Use this installation to change it. Nothing is installed or updated until you confirm it, or by itself where you switched on automatic updates." } else { "Each emulator shows every copy EmuWiz found and which one starts your games. Press Use this installation to change it. EmuWiz installs or updates an emulator only after you confirm it, or by itself where you switched on automatic updates." });
    if let Some(copy) = crate::emulator_install_choice::unreadable_choices_file() {
        ui.colored_label(
            egui::Color32::from_rgb(235, 120, 100),
            format!(
                "EmuWiz could not read your saved installation choices, so Play will not guess which installation to use for an emulator that has more than one. A copy of that file is kept at {}. Choose again below, then Start fresh to save your choices.",
                copy.display()
            ),
        );
        let failed_id = egui::Id::new("emulator_choices_start_fresh_failed");
        if ui
            .button("Start fresh")
            .on_hover_text("Saves the choices you make from now on. The copy of the old file stays where it is.")
            .clicked()
        {
            let failed = crate::emulator_install_choice::start_fresh_choices().err();
            app.emulator_readiness.installation_choice_changed("dolphin");
            ui.data_mut(|data| {
                if let Some(reason) = failed {
                    data.insert_temp(failed_id, reason);
                } else {
                    data.remove::<String>(failed_id);
                }
            });
        }
        if let Some(reason) = ui.data(|data| data.get_temp::<String>(failed_id)) {
            ui.label(reason);
        }
    }
    // Your own choice shows at once, before the next setup check.
    let choices = crate::emulator_install_choice::all();
    lifecycle_setup_installations(
        ui,
        &environment.lifecycle,
        &choices,
        &environment.lifecycle_checked_choices,
        &environment.lifecycle_chosen_notes,
        &environment.play_states,
        app,
    )
}

/// The projections as Emulator Setup shows them: the player's choices
/// (keyed by lower-case emulator id) applied over the last setup check.
#[cfg(test)]
fn lifecycle_setup_view(
    projections: &[archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection],
    choices: &BTreeMap<String, crate::emulator_install_choice::Choice>,
) -> Vec<archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection> {
    lifecycle_setup_view_checked(projections, choices, choices).0
}

/// [`lifecycle_setup_view`] when the setup check looked at `checked`: a
/// program chosen since is returned as still being checked (never "gone").
/// Reads no disk, so it is safe on every draw.
fn lifecycle_setup_view_checked(
    projections: &[archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection],
    choices: &BTreeMap<String, crate::emulator_install_choice::Choice>,
    checked: &BTreeMap<String, crate::emulator_install_choice::Choice>,
) -> (
    Vec<archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection>,
    std::collections::BTreeSet<String>,
) {
    let mut view = projections.to_vec();
    let pending = crate::emulator_install_choice::apply(&mut view, choices, checked);
    (view, pending)
}

/// Beside a Flatpak EmuWiz can't start yet (core's one table, which Play's
/// refusal also reads): what Play can and cannot do with it.
fn lifecycle_flatpak_note(
    emulator_id: &str,
    binding: &archivefs_core::emulator_lifecycle::ExactBinding,
) -> Option<&'static str> {
    use archivefs_core::emulator_install_choice::{FlatpakStart, flatpak_start};
    let archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp { app_id } = binding else {
        return None;
    };
    Some(match flatpak_start(emulator_id, app_id)? {
        FlatpakStart::NotYet => "EmuWiz can't start this version yet",
        FlatpakStart::FloppyGamesOnly => {
            "EmuWiz can start this version for floppy games, not yet for WHDLoad games"
        }
    })
}

const LIFECYCLE_FORGET_BUTTON: &str = "Forget this choice";
const LIFECYCLE_FORGET_HOVER: &str = "EmuWiz forgets which copy you chose. Nothing is uninstalled, and your settings, saves and BIOS files stay where they are. Choices you made for single games or systems stay.";

/// What a button in an emulator's Emulator Setup card asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LifecycleChoiceAction {
    /// Forget which copy was chosen (back to automatic).
    Forget,
}

/// Whether "Forget this choice" is offered for `emulator_id`: only when a
/// choice is saved for it, whether or not its copy is still there.
fn lifecycle_forget_offered(
    choices: &BTreeMap<String, crate::emulator_install_choice::Choice>,
    emulator_id: &str,
) -> bool {
    choices.contains_key(&emulator_id.to_ascii_lowercase())
}

/// The action "Forget this choice" gives when pressed.
fn lifecycle_forget_action(
    choices: &BTreeMap<String, crate::emulator_install_choice::Choice>,
    emulator_id: &str,
    pressed: bool,
) -> Option<LifecycleChoiceAction> {
    (pressed && lifecycle_forget_offered(choices, emulator_id))
        .then_some(LifecycleChoiceAction::Forget)
}

/// What Play will do once the choice is forgotten, said beside the Forget
/// button as what forgetting does, never as what happens now: while the
/// choice is saved Play starts only that copy (and refuses when it is not
/// there). Which copy Play starts afterwards is the finders' answer, which
/// is not known here, so the card says only what is certain.
const LIFECYCLE_AFTER_FORGET: &str =
    "If you forget this choice, EmuWiz goes back to picking automatically.";

/// Said for a program chosen since the last setup check, while it is
/// checked again.
const LIFECYCLE_CHECKING_CHOICE: &str = "Checking the installation you chose…";

/// A saved choice whose program is not there (or that Play would not start).
/// Play does not start another copy instead: it asks, until the drive is
/// back or another is chosen.
fn lifecycle_stale_sentence(note: Option<&crate::emulator_install_choice::ChosenNote>) -> String {
    use crate::emulator_install_choice::ChosenNote;
    match note {
        Some(ChosenNote::Link) => "The installation you chose is a link. Play starts only the \
             program itself, never through a link: choose the program the link points to below. \
             Until then Play does not start another copy instead."
            .into(),
        Some(ChosenNote::Unavailable(folder)) => format!(
            "Your selected installation is in {}, which isn't available. Connect that drive \
             and press Look again, or choose another installation below. Until then Play \
             does not start another copy instead.",
            folder.display()
        ),
        None => "Your selected installation can no longer be found. Play does not start \
                 another copy instead: choose another installation below, or forget this \
                 choice."
            .into(),
    }
}

/// "Forget this choice": the saved choice goes (only the choices file is
/// written), and for an emulator that keeps its own program setting that
/// setting is cleared too, as "Use this installation" sets it (xemu too:
/// only its program path, never its drive, EEPROM or settings). The
/// reason, when the choice could not be forgotten.
fn lifecycle_forget(app: &mut ArchiveFsApp, emulator_id: &str) -> Option<String> {
    app.emulator_readiness
        .note_xemu_drive_before_choice(emulator_id);
    if let Err(reason) = crate::emulator_install_choice::forget(emulator_id) {
        return Some(reason);
    }
    app.emulator_readiness
        .installation_choice_changed(emulator_id);
    if let Some(emulator) = lifecycle_program_setting_emulator(emulator_id) {
        app.emulator_readiness.choose_program(emulator, None);
    }
    None
}

/// The emulator whose own EmuWiz program setting "Forget this choice" also
/// clears: one that keeps such a setting. Play would otherwise fall back to
/// that program while Emulator Setup shows nothing chosen.
fn lifecycle_program_setting_emulator(
    emulator_id: &str,
) -> Option<crate::emulator_setup_overrides::OverridableEmulator> {
    overridable_emulator(emulator_id).filter(|emulator| emulator.supports_executable_override())
}

/// Said before "Forget this choice" is pressed, when a program is set for
/// that emulator in EmuWiz: Forget clears it too.
fn lifecycle_forget_clears_program(
    emulator_id: &str,
    overrides: &crate::emulator_setup_overrides::EmulatorPathOverrides,
) -> Option<String> {
    let emulator = lifecycle_program_setting_emulator(emulator_id)?;
    overrides
        .executable(emulator)
        .is_some()
        .then(|| format!("This also clears the program set for {emulator_id} in EmuWiz."))
}

/// What "Use this installation" (and Browse) sets as the emulator's own
/// program setting: the chosen program, or none for a Flatpak. `None` when
/// the emulator keeps no program setting (RetroArch has its own picker).
fn lifecycle_program_after_choice(
    emulator_id: &str,
    binding: &archivefs_core::emulator_lifecycle::ExactBinding,
) -> Option<(
    crate::emulator_setup_overrides::OverridableEmulator,
    Option<PathBuf>,
)> {
    let emulator = overridable_emulator(emulator_id)?;
    Some((
        emulator,
        lifecycle_executable_path(binding).map(std::path::Path::to_path_buf),
    ))
}

/// Whether a program's folder is on `PATH` (reads the environment only).
fn lifecycle_on_path(path: &std::path::Path) -> bool {
    let (Some(folder), Some(search)) = (path.parent(), std::env::var_os("PATH")) else {
        return false;
    };
    std::env::split_paths(&search).any(|dir| dir == folder)
}

/// The "Use this installation" button for one installation: `None` for the
/// selected installation (no button), otherwise whether it is enabled.
fn lifecycle_use_button(
    installation: &archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation,
) -> Option<bool> {
    (!installation.selected).then(|| lifecycle_choice_is_launchable(&installation.launch_support))
}

const BESIDE_SHARED_TEXT: &str = "Use my existing settings and saves. Your games continue in either version. EmuWiz makes a backup before the new version starts for the first time. A different version can change settings or saves so that the other one can no longer read them.";
/// What happens to the saves of a second version. No Restore is mentioned:
/// PSP saves have none, for either version.
fn beside_saves_sentence(name: &str) -> String {
    format!(
        "Saves this version keeps in its own folder are not listed in Save Centre. EmuWiz does not keep copies of {name} saves before play, for this version or the usual one."
    )
}

const BESIDE_SEPARATE_TEXT: &str = "Keep this version separate. It starts with its own empty settings and saves, so controllers and BIOS files may need setting up again. Your existing version is not affected. This works only when you start it from EmuWiz. Opened another way, such as from your file manager or a shortcut of your own, it uses your normal settings and saves instead, and a newer version could change them.";

fn beside_kind_text(
    profile: archivefs_core::managed_emulator_install::beside::BesideProfile,
) -> &'static str {
    use archivefs_core::managed_emulator_install::beside::BesideProfile;
    match profile {
        BesideProfile::Shared => "uses your existing settings and saves",
        BesideProfile::Separate => "has its own settings and saves",
    }
}

/// What the engine did at start with an installation that was interrupted
/// (finished or removed) is said at the top of the page until it is closed,
/// one line per copy, and recorded in History once.
pub(super) fn lifecycle_beside_recovery_notice(ui: &mut egui::Ui, app: &mut ArchiveFsApp) {
    use crate::activity_history::{ActivityAction, ActivityOutcome, HistoryEntry};
    use crate::emulator_download_page::BesideRecoveryKind;
    let view = app.emulator_download_page.beside_view();
    if view.recovered.is_empty() {
        return;
    }
    let recorded_key = egui::Id::new("beside-recovery-recorded");
    if !ui
        .data(|data| data.get_temp::<bool>(recorded_key))
        .unwrap_or(false)
    {
        ui.data_mut(|data| data.insert_temp(recorded_key, true));
        note_installations_changed(ui.ctx());
        for note in &view.recovered {
            app.history.record(HistoryEntry::new(
                ActivityAction::Setup,
                None,
                match note.outcome {
                    BesideRecoveryKind::LeftAsItWas => ActivityOutcome::Failed,
                    _ => ActivityOutcome::Completed,
                },
                format!(
                    "Checked an earlier installation of another version at start ({}): {}",
                    super::emulator_centre::display_name(&note.emulator_id),
                    note.sentence
                ),
            ));
        }
    }
    let mut close = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("An installation was interrupted earlier.");
        for note in &view.recovered {
            ui.label(format!(
                "{}: {}",
                super::emulator_centre::display_name(&note.emulator_id),
                note.sentence
            ));
        }
        close = ui.button("Close").clicked();
    });
    if close {
        app.emulator_download_page.dismiss_beside_recovered();
    }
}

/// An install beside or its Undo finished: History records it, the card says
/// it (the page state keeps the sentence), and the installations are read again.
/// Whether this end of an install is a cancellation. The mark Cancel leaves is
/// removed at every end of an install, so a Cancel that came too late (the
/// install succeeded) never turns a later, real failure into "cancelled".
fn take_cancel_mark(context: &egui::Context, undo: bool, ok: bool) -> bool {
    if undo {
        return false;
    }
    let pressed = context
        .data_mut(|data| data.remove_temp::<bool>(egui::Id::new("beside-cancel-pressed")))
        .is_some();
    pressed && !ok
}

fn lifecycle_beside_finished(app: &mut ArchiveFsApp, context: &egui::Context) {
    use crate::activity_history::{ActivityAction, ActivityOutcome, HistoryEntry};
    let Some(finished) = app.emulator_download_page.take_beside_finished() else {
        return;
    };
    context.data_mut(|data| data.remove_temp::<bool>(egui::Id::new("beside-undo-running")));
    let message = finished.sentence.clone();
    // Cancel was pressed in this run: a failure after it is a cancellation.
    // The mark is removed at every end of an install (success too), so a late
    // Cancel never turns a later, real failure into "cancelled".
    // ... and only a failure that says it was cancelled is one.
    let cancelled = take_cancel_mark(context, finished.undo, finished.ok)
        && message.to_lowercase().contains("cancel");
    let line = match (finished.undo, finished.ok, cancelled) {
        (false, true, _) => format!("Another version installed: {message}"),
        (false, false, true) => format!("Installing another version was cancelled: {message}"),
        (false, false, false) => format!("Another version not installed: {message}"),
        (true, true, _) => format!("Another version removed with Undo: {message}"),
        (true, false, _) => format!("Undo of another version did not happen: {message}"),
    };
    app.history.record(HistoryEntry::new(
        ActivityAction::Setup,
        None,
        if finished.ok {
            ActivityOutcome::Completed
        } else if cancelled {
            ActivityOutcome::Cancelled
        } else {
            ActivityOutcome::Failed
        },
        line,
    ));
    app.emulator_readiness
        .installation_choice_changed(&finished.emulator_id);
    note_installations_changed(context);
}

/// One copy being opened once to set it up: held here until it is closed
/// (EmuWiz neither waits for it nor stops it).
enum OpenOnce {
    Opening,
    Open(archivefs_core::launch::process_spawn::WatchedProcess),
    Closed,
    Failed(String),
}

static OPEN_ONCE: std::sync::Mutex<BTreeMap<String, OpenOnce>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Whether a copy's own profile folder holds anything the emulator wrote:
/// something inside `.config` or `.local/share` (installing makes both, empty).
fn profile_has_settings(profile: &std::path::Path) -> bool {
    [".config", ".local/share"].iter().any(|sub| {
        std::fs::read_dir(profile.join(sub)).is_ok_and(|mut entries| entries.next().is_some())
    })
}

fn own_settings_id(key: &str) -> egui::Id {
    egui::Id::new(("beside-own-settings", key))
}

/// Whether a copy's own profile folder holds settings, looked at once per copy
/// (not on every redraw; dropped again after the copy was closed).
fn copy_has_own_settings(ui: &egui::Ui, copy: &crate::emulator_download_page::BesideCopy) -> bool {
    let key = format!("{}/{}", copy.emulator_id, copy.install_id);
    ui.data_mut(|data| {
        *data.get_temp_mut_or_insert_with(own_settings_id(&key), || {
            archivefs_core::app_dirs::data_dir().is_ok_and(|root| {
                profile_has_settings(
                    &archivefs_core::managed_emulator_install::beside::profile_dir(
                        &root,
                        &copy.emulator_id,
                        &copy.install_id,
                    ),
                )
            })
        })
    })
}

/// "Open this version once to set it up" for a copy with its own settings: the
/// start goes through the one common start (never a plain command), on a worker.
fn lifecycle_open_once(ui: &mut egui::Ui, copy: &crate::emulator_download_page::BesideCopy) {
    let key = format!("{}/{}", copy.emulator_id, copy.install_id);
    // The "empty settings" sentence is for a copy that has none yet: not after
    // it was opened once or already holds its own settings. Looked at once per
    // copy (then again after it was opened), never on every redraw.
    let own_settings_key = own_settings_id(&key);
    let has_own_settings = copy_has_own_settings(ui, copy);
    let first_time = !has_own_settings;
    if first_time {
        ui.label("This version starts with its own empty settings. Open it once, then Play works.");
    }
    let label = if !first_time {
        "Open this version"
    } else {
        "Open this version once to set it up"
    };
    let (emulator_id, install_id) = (copy.emulator_id.clone(), copy.install_id.clone());
    let closed = open_once_button(ui, &key, label, move || {
        archivefs_core::app_dirs::data_dir()
            .map_err(|error| error.to_string())
            .and_then(|root| {
                archivefs_core::managed_emulator_install::beside::open_beside_once(
                    &root,
                    &emulator_id,
                    &install_id,
                )
            })
    });
    if closed {
        // Look at the folders again after it was closed.
        ui.data_mut(|data| data.remove_temp::<bool>(own_settings_key));
    }
}

/// The player's own copy that Play can't use only because it was never
/// opened: the button that does what the sentence above it asks for.
fn lifecycle_open_own_once(
    ui: &mut egui::Ui,
    installation: &archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation,
) {
    let Some(program) = lifecycle_needs_first_start(installation) else {
        return;
    };
    let program = program.to_path_buf();
    open_once_button(
        ui,
        &format!("own/{}", program.display()),
        "Open it once to make its settings",
        move || archivefs_core::managed_emulator_install::first_start::open_own_copy_once(&program),
    );
}

/// The program of a copy whose one missing step is its first start.
fn lifecycle_needs_first_start(
    installation: &archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation,
) -> Option<&std::path::Path> {
    use archivefs_core::launch::installation_support::{LaunchSupport, NEEDS_FIRST_START};
    match &installation.launch_support {
        LaunchSupport::NotLaunchableYet { reason } if reason == NEEDS_FIRST_START => {
            lifecycle_executable_path(&installation.exact_binding)
        }
        _ => None,
    }
}

/// One copy opened by itself: its button, and what is happening with it. The
/// start runs on a worker. Returns whether the copy was closed just now.
fn open_once_button(
    ui: &mut egui::Ui,
    key: &str,
    label: &str,
    open: impl FnOnce() -> Result<archivefs_core::launch::process_spawn::WatchedProcess, String>
    + Send
    + 'static,
) -> bool {
    let mut start = false;
    let mut closed_now = false;
    {
        let Ok(mut map) = OPEN_ONCE.lock() else {
            return false;
        };
        match map.get_mut(key) {
            None => start = ui.button(label).clicked(),
            Some(OpenOnce::Opening) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Opening it…");
                });
            }
            Some(OpenOnce::Open(process)) => {
                if process.poll().is_some() {
                    closed_now = true;
                } else {
                    ui.label(
                        "It is open. Close it when you have set it up; EmuWiz does not wait for it or stop it.",
                    );
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(500));
                }
            }
            Some(OpenOnce::Closed) => {
                ui.label("It was closed. EmuWiz has read the installed versions again.");
                start = ui.button("Open it once more").clicked();
            }
            Some(OpenOnce::Failed(reason)) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("It did not open: {reason}"),
                );
                start = ui.button("Try again").clicked();
            }
        }
        if closed_now {
            map.insert(key.to_owned(), OpenOnce::Closed);
            note_installations_changed(ui.ctx());
        }
        if start {
            map.insert(key.to_owned(), OpenOnce::Opening);
        }
    }
    if start {
        let (key, context) = (key.to_owned(), ui.ctx().clone());
        std::thread::spawn(move || {
            let result = open();
            if let Ok(mut map) = OPEN_ONCE.lock() {
                map.insert(
                    key,
                    match result {
                        Ok(process) => OpenOnce::Open(process),
                        Err(reason) => OpenOnce::Failed(reason),
                    },
                );
            }
            context.request_repaint();
        });
    }
    closed_now
}

/// "Another version" on one emulator's card: the copies EmuWiz installed beside
/// the player's own with their Undo, progress and Cancel while it works, and
/// the button that opens the window with the two kinds.
/// The shared kind's backup summary: read once on a worker when the window
/// needs it (it reads files), kept, and shown in the engine's own words.
/// What the engine said about one emulator's backup: `None` while it is read.
type SharedSummaryAnswer = Option<Result<(String, String), String>>;

static SHARED_SUMMARY: std::sync::Mutex<BTreeMap<String, SharedSummaryAnswer>> =
    std::sync::Mutex::new(BTreeMap::new());

fn lifecycle_shared_summary(ui: &mut egui::Ui, emulator_id: &str) {
    let Ok(mut map) = SHARED_SUMMARY.lock() else {
        return;
    };
    match map.get(emulator_id) {
        None => {
            map.insert(emulator_id.to_owned(), None);
            let (id, context) = (emulator_id.to_owned(), ui.ctx().clone());
            std::thread::spawn(move || {
                let answer = archivefs_core::managed_emulator_install::beside::shared_summary(&id)
                    .map(|s| (s.taken.to_owned(), s.not_taken.to_owned()));
                if let Ok(mut map) = SHARED_SUMMARY.lock() {
                    map.insert(id, Some(answer));
                }
                context.request_repaint();
            });
            ui.label("Reading what would be backed up…");
        }
        Some(None) => {
            ui.label("Reading what would be backed up…");
        }
        Some(Some(Ok((taken, not_taken)))) => {
            ui.label(taken);
            ui.label(not_taken);
        }
        Some(Some(Err(reason))) => {
            ui.label(reason);
        }
    }
}

/// The width the installation cards may use.
fn installation_cards_width(available: f32, visible: f32) -> f32 {
    available.min(visible).max(1.0)
}

/// The program chosen for an emulator, looked up on disk only when the saved
/// choices changed (their generation number), not on every frame.
pub(super) fn chosen_program_cached(ui: &egui::Ui, emulator_id: &str) -> Option<PathBuf> {
    let generation = archivefs_core::emulator_install_choice::generation();
    let key = egui::Id::new(("chosen-program-cache", emulator_id.to_ascii_lowercase()));
    if let Some((seen, answer)) = ui.data(|d| d.get_temp::<(u64, Option<PathBuf>)>(key))
        && seen == generation
    {
        return answer;
    }
    let answer = archivefs_core::emulator_install_choice::chosen_program(emulator_id);
    ui.data_mut(|d| d.insert_temp(key, (generation, answer.clone())));
    answer
}

/// One key for the "this version was not chosen" sentence, whatever case the
/// caller spells the emulator in (writers used the lower-case id, the reader
/// the page's: a refused press showed nothing).
fn beside_choose_error_key(emulator_id: &str) -> egui::Id {
    egui::Id::new(("beside-choose-error", emulator_id.to_ascii_lowercase()))
}

const PROGRAM_GONE: &str = "Its program can't be found, so Play can't start it. Choose your own copy above, or undo this installation.";

fn lifecycle_beside_section(ui: &mut egui::Ui, app: &mut ArchiveFsApp, emulator_id: &str) {
    use archivefs_core::managed_emulator_install::beside::BesideProfile;
    let id = emulator_id.to_ascii_lowercase();
    let name = super::emulator_centre::display_name(emulator_id);
    let view = app.emulator_download_page.beside_view();
    for note in view
        .recovered
        .iter()
        .filter(|note| note.emulator_id.eq_ignore_ascii_case(&id))
    {
        ui.label(&note.sentence);
    }
    let last_key = egui::Id::new("beside-last-emulator");
    let last: Option<String> = ui.data(|data| data.get_temp(last_key));
    let mine_last = last.as_deref() == Some(id.as_str());
    ui.separator();
    ui.strong("Another version");
    for copy in view
        .copies
        .iter()
        .filter(|copy| copy.emulator_id.eq_ignore_ascii_case(&id))
    {
        ui.label(format!(
            "Version {} installed by EmuWiz: {}.",
            copy.version,
            beside_kind_text(copy.profile)
        ));
        let separate = copy.profile
            == archivefs_core::managed_emulator_install::beside::BesideProfile::Separate;
        if separate {
            lifecycle_open_once(ui, copy);
        }
        let chosen = chosen_program_cached(ui, &id);
        let has_settings = !separate || copy_has_own_settings(ui, copy);
        match beside_choose_state(chosen.as_deref(), &copy.program, separate, has_settings) {
            _ if copy.program_missing => {
                ui.label(PROGRAM_GONE);
            }
            BesideChoose::PlayUsesThis => {
                ui.label("Play uses this version.");
            }
            BesideChoose::OpenItOnceFirst => {
                ui.add_enabled(false, egui::Button::new("Use this version"));
                ui.label("Open it once first, then you can choose it.");
            }
            BesideChoose::CanChoose => {
                if ui
                    .add_enabled(!view.busy, egui::Button::new("Use this version"))
                    .clicked()
                {
                    choose_beside_copy(app, ui.ctx(), &id, &copy.emulator_id, &copy.install_id);
                }
            }
        }
        if !copy.undo_note.is_empty() {
            let kept = if separate {
                " Its own settings and saves are kept in EmuWiz's folder, but a version you install later starts with new, empty ones."
            } else {
                ""
            };
            ui.label(format!(
                "If you undo this installation: {}{kept}",
                copy.undo_note
            ));
        }
        // Undo is not offered while the copy is open (the engine refuses it too).
        let is_open = OPEN_ONCE.lock().is_ok_and(|map| {
            matches!(
                map.get(&format!("{}/{}", copy.emulator_id, copy.install_id)),
                Some(OpenOnce::Opening | OpenOnce::Open(_))
            )
        });
        if ui
            .add_enabled(
                !view.busy && !is_open,
                egui::Button::new("Undo this installation"),
            )
            .clicked()
        {
            ui.data_mut(|data| data.insert_temp(last_key, id.clone()));
            ui.data_mut(|data| data.insert_temp(egui::Id::new("beside-undo-running"), true));
            app.emulator_download_page
                .begin_undo_beside(&id, &copy.install_id, ui.ctx().clone());
        }
    }
    if let Some(error) =
        ui.data(|data| data.get_temp::<String>(beside_choose_error_key(emulator_id)))
    {
        ui.colored_label(ui.visuals().error_fg_color, &error);
        if error == BESIDE_NOT_READ && ui.button("Look again").clicked() {
            app.emulator_download_page.refresh_beside_copies();
            ui.data_mut(|data| {
                data.remove::<String>(beside_choose_error_key(emulator_id));
            });
            note_installations_changed(ui.ctx());
        }
    }
    if view.busy && mine_last {
        ui.horizontal(|ui| {
            ui.spinner();
            match view.total {
                Some(total) if total > 0 => ui.label(format!(
                    "Working on {name}: {} of {} MB",
                    view.received / 1_000_000,
                    total / 1_000_000
                )),
                _ if view.received >= 1_000_000 => ui.label(format!(
                    "Working on {name}: {} MB so far",
                    view.received / 1_000_000
                )),
                _ => ui.label(format!("Working on {name}…")),
            };
            // Cancel stops an installation only; an Undo cannot be cancelled.
            let undoing =
                ui.data(|d| d.get_temp::<bool>(egui::Id::new("beside-undo-running"))) == Some(true);
            if !undoing && ui.button("Cancel").clicked() {
                ui.data_mut(|data| data.insert_temp(egui::Id::new("beside-cancel-pressed"), true));
                app.emulator_download_page.cancel_beside();
            }
        });
    } else if let Some(message) = view.message.as_ref().filter(|_| mine_last) {
        ui.label(message);
    }
    // This card's own task is running: the progress line above is the answer,
    // not "busy with another task".
    if view.busy && mine_last {
        return;
    }
    let offers = [
        (
            BesideProfile::Shared,
            // Not offered until the page makes the backup before the first start
            // (one press with it): a copy installed now would refuse to start.
            app.emulator_download_page
                .beside_offer(&id, BesideProfile::Shared)
                .and(Err::<(), String>(SHARED_NOT_YET.to_owned())),
        ),
        (
            BesideProfile::Separate,
            app.emulator_download_page
                .beside_offer(&id, BesideProfile::Separate),
        ),
    ];
    if offers.iter().all(|(_, offer)| offer.is_err()) {
        // No button: one sentence, the engine's own reason.
        if let Some((_, Err(reason))) = offers
            .iter()
            .find(|(kind, _)| *kind == BesideProfile::Separate)
        {
            ui.label(reason);
        }
        return;
    }
    let window_key = egui::Id::new(("beside-window-open", id.clone()));
    if ui
        .add_enabled(!view.busy, egui::Button::new("Install another version"))
        .clicked()
    {
        ui.data_mut(|data| data.insert_temp(window_key, true));
    }
    let mut open = ui
        .data(|data| data.get_temp::<bool>(window_key))
        .unwrap_or(false);
    if open {
        let mut chosen = None;
        egui::Window::new(format!("Install another version of {name}"))
            .id(egui::Id::new(("beside-window", id.clone())))
            .collapsible(false)
            .open(&mut open)
            .show(ui.ctx(), |ui| {
                ui.label(format!(
                    "EmuWiz installs the newest official release of {name} next to the one you have. \
                     Your existing version, its settings and its saves are not changed. \
                     Which version Play uses stays as it is until you choose."
                ));
                for (kind, offer, text) in [
                    (BesideProfile::Shared, &offers[0].1, BESIDE_SHARED_TEXT),
                    (BesideProfile::Separate, &offers[1].1, BESIDE_SEPARATE_TEXT),
                ] {
                    ui.separator();
                    ui.label(text);
                    if kind == BesideProfile::Separate {
                        ui.label(beside_saves_sentence(&name));
                    }
                    match offer {
                        Ok(()) => {
                            // What the backup before the first start takes and
                            // leaves out, in the engine's own words.
                            if kind == BesideProfile::Shared {
                                lifecycle_shared_summary(ui, &id);
                            }
                            if ui
                                .button(match kind {
                                    BesideProfile::Shared => "Install, using my existing settings and saves",
                                    BesideProfile::Separate => "Install, keeping it separate",
                                })
                                .clicked()
                            {
                                chosen = Some(kind);
                            }
                        }
                        Err(reason) => {
                            ui.label(format!("Not available: {reason}"));
                        }
                    }
                }
            });
        if let Some(kind) = chosen {
            ui.data_mut(|data| data.insert_temp(last_key, id.clone()));
            ui.data_mut(|data| data.remove_temp::<bool>(egui::Id::new("beside-cancel-pressed")));
            ui.data_mut(|data| data.remove_temp::<bool>(egui::Id::new("beside-undo-running")));
            app.emulator_download_page
                .begin_install_beside(&id, kind, ui.ctx().clone());
            open = false;
        }
        ui.data_mut(|data| data.insert_temp(window_key, open));
    }
}

#[cfg(test)]
thread_local! {
    // Journey tests read what is inside each card, so they open every card.
    static TEST_OPEN_ALL_CARDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn test_opens_all_cards() -> bool {
    TEST_OPEN_ALL_CARDS.with(std::cell::Cell::get)
}

#[cfg(not(test))]
const fn test_opens_all_cards() -> bool {
    false
}

/// Every emulator's installations, with the given choices applied. Split from
/// [`lifecycle_setup_panel`] so tests supply choices in memory and never read
/// the saved choices file.
fn lifecycle_setup_installations(
    ui: &mut egui::Ui,
    projections: &[archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection],
    choices: &BTreeMap<String, crate::emulator_install_choice::Choice>,
    checked: &BTreeMap<String, crate::emulator_install_choice::Choice>,
    notes: &BTreeMap<String, crate::emulator_install_choice::ChosenNote>,
    play_states: &BTreeMap<String, super::environment::PlayState>,
    app: &mut ArchiveFsApp,
) -> bool {
    let (mut view, pending) = lifecycle_setup_view_checked(projections, choices, checked);
    let alone = super::setup_target::is_alone(ui.ctx());
    view.retain(|projection| !super::setup_target::hides(ui.ctx(), &projection.emulator_id));
    if let Some(emulator) = super::setup_target::take_not_installed(ui, |wanted| {
        view.iter()
            .find(|projection| wanted(&projection.emulator_id))
            .map(|projection| !projection.installations.is_empty())
    }) {
        // The card below, where its program is chosen, whatever was filtered.
        let readiness = &mut app.emulator_readiness;
        readiness.emulator_setup_page.platform_filter.clear();
        readiness.emulator_setup_page.search.clear();
        readiness.emulator_setup_focus =
            Some(crate::EmulatorSetupFocus::Emulator(emulator.to_owned()));
    }
    lifecycle_beside_finished(app, ui.ctx());
    lifecycle_beside_recovery_notice(ui, app);
    // Installed emulators first, then the ones not found here.
    let mut view_order: Vec<&archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection> =
        view.iter().collect();
    // A card stays for a found copy, a selected one, or a saved choice (also
    // one whose program is gone: the reason and "Forget" live on the card).
    let has_card =
        |projection: &archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection| {
            !projection.installations.is_empty()
                || projection.selected.is_some()
                || projection.stale_selected
                || choices.contains_key(&projection.emulator_id.to_ascii_lowercase())
        };
    view_order.sort_by_key(|projection| !has_card(projection));
    // Emulators nothing was found for are one line each in one shut section at
    // the bottom, so the page stays as long as what the person actually has.
    let split = view_order.partition_point(|projection| has_card(projection));
    let (found, addable) = view_order.split_at(split);
    for projection in found.iter().copied() {
        ui.push_id(("emulator", &projection.emulator_id), |ui| {
            let card = egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(&projection.emulator_id);
                let play = play_states.get(&projection.emulator_id.to_lowercase());
                ui.label(super::emulator_centre::projection_status(projection, play).label());
                if play.and_then(|play| play.starts.as_deref()).is_some() {
                    // Said on its own line below.
                } else if let Some(chosen) = projection.installations.iter().find(|i| i.selected) {
                    ui.label(format!(
                        "Starts the {} copy · version {}",
                        installation_type_label(chosen.installation_type).to_lowercase(),
                        chosen.version.version.as_deref().unwrap_or("not known"),
                    ));
                }
            });
            // On its own line: a long path that wraps inside the row above
            // moved the rest of the page off its left edge.
            if let Some(starts) = play_states
                .get(&projection.emulator_id.to_lowercase())
                .and_then(|play| play.starts.as_deref())
            {
                ui.label(format!("Starts: {starts}"));
            }
            // What Play really finds wrong, in plain words, even when shut.
            if let Some(play) = play_states.get(&projection.emulator_id.to_lowercase())
                && !play.sentence.is_empty()
            {
                if play.kind == super::environment::PlayStateKind::NotInstalled
                    && !projection.installations.is_empty()
                {
                    ui.label(format!(
                        "EmuWiz found {} on this computer, but Play cannot start {}.",
                        if projection.installations.len() == 1 {
                            "a copy of this emulator"
                        } else {
                            "copies of this emulator"
                        },
                        if projection.installations.len() == 1 {
                            "it"
                        } else {
                            "them"
                        },
                    ));
                }
                ui.label(on_this_page(&play.sentence));
            }
            // One card per emulator, shut to its name and one state word; it
            // opens on its own for the emulator a button asked for, one that
            // needs a choice, and one whose chosen copy has gone.
            // With a button's request only that emulator opens (the others stay
            // one line each); without one, those that need a choice open.
            let open_at_first = if alone || test_opens_all_cards() {
                true
            } else if super::setup_target::any_requested(ui) {
                super::setup_target::is_requested(ui, &projection.emulator_id)
            } else {
                projection.stale_selected
                    || (projection.installations.len() > 1 && projection.selected.is_none())
            };
            egui::CollapsingHeader::new("Copies found and settings")
                // Its own page opens it whatever was shut in the full list.
                .id_salt(("emulator-card-open", &projection.emulator_id, alone))
                .default_open(open_at_first)
                .show(ui, |ui| {
            if pending.contains(&projection.emulator_id) {
                ui.label(LIFECYCLE_CHECKING_CHOICE);
            }
            if projection.stale_selected {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 120, 100),
                    lifecycle_stale_sentence(notes.get(&projection.emulator_id)),
                );
            }
            // A chosen copy that is there but that Play doesn't use for this
            // emulator's systems (mGBA: RetroArch plays them).
            if projection.selected.is_some()
                && !projection.stale_selected
                && let Some(choice) = choices.get(&projection.emulator_id.to_ascii_lowercase())
                && let Some(line) = crate::emulator_setup::chosen_copy::chosen_not_used_in_setup(
                    &projection.emulator_id,
                    choice,
                    lifecycle_on_path,
                )
            {
                ui.colored_label(egui::Color32::from_rgb(235, 178, 76), line);
            }
            // Change, forget or reset: "Use this installation" below switches
            // copies; this resets to automatic. Shown whenever a choice is
            // saved, including one whose copy has gone.
            if lifecycle_forget_offered(choices, &projection.emulator_id) {
                ui.label(LIFECYCLE_AFTER_FORGET);
                if let Some(line) = lifecycle_forget_clears_program(
                    &projection.emulator_id,
                    &app.emulator_readiness.emulator_setup_overrides,
                ) {
                    ui.label(line);
                }
                let clicked = ui
                    .button(LIFECYCLE_FORGET_BUTTON)
                    .on_hover_text(LIFECYCLE_FORGET_HOVER)
                    .clicked();
                let failed_id = egui::Id::new(("emulator_choice_forget_failed", &projection.emulator_id));
                if lifecycle_forget_action(choices, &projection.emulator_id, clicked)
                    == Some(LifecycleChoiceAction::Forget)
                {
                    let failed = lifecycle_forget(app, &projection.emulator_id);
                    ui.data_mut(|data| {
                        if let Some(reason) = failed {
                            data.insert_temp(failed_id, reason);
                        } else {
                            data.remove::<String>(failed_id);
                        }
                    });
                }
                if let Some(reason) = ui.data(|data| data.get_temp::<String>(failed_id)) {
                    ui.label(reason);
                }
            }
            if let Some(notice) =
                lifecycle_selection_notice(projection.state, projection.selected.is_some())
            {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 178, 76),
                    notice,
                );
            }
            if ui.data(|d| {
                d.get_temp::<bool>(egui::Id::new((
                    "choice-not-saved",
                    projection.emulator_id.to_ascii_lowercase(),
                )))
            }) == Some(true)
            {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 178, 76),
                    archivefs_core::emulator_install_choice::CHOICE_NOT_SAVED_SENTENCE,
                );
            }
            if projection.installations.is_empty() {
                ui.label("Not installed");
            }
            let installations = &projection.installations;
            // Dolphin AppImages that fit one settings folder, none chosen:
            // EmuWiz used to start the first by name. Said once, here, where
            // one click chooses it (nothing is saved before that click).
            let started_so_far: Vec<std::path::PathBuf> = match (
                projection.emulator_id.as_str(),
                &app.emulator_readiness.dolphin_local_profiles,
            ) {
                ("Dolphin", crate::DolphinLocalProfilesState::Ready(ready))
                    if !choices.contains_key("dolphin") =>
                {
                    archivefs_core::patch_manager::dolphin_appimages_started_so_far(
                        &ready.discovery.profiles,
                    )
                }
                _ => Vec::new(),
            };
            // Never wider than what the window shows: a long path elsewhere on
            // the page must not push two cards past the edge (one then goes
            // below the other).
            let cards_width = installation_cards_width(ui.available_width(), ui.clip_rect().width());
            ui.set_max_width(cards_width);
            crate::ui::page_kit::card_grid_within(
                ui,
                ("installations", &projection.emulator_id),
                340.0,
                cards_width,
                installations.len(),
                |ui, index| {
                    let installation = &installations[index];
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(installation_type_label(installation.installation_type));
                        if installation.selected {
                            ui.colored_label(
                                egui::Color32::from_rgb(110, 200, 140),
                                "Currently selected",
                            );
                        }
                    });
                    ui.label(format!(
                        "Version: {} · Updates: {}",
                        installation.version.version.as_deref().unwrap_or("not known"),
                        update_authority_label(installation.update_authority)
                    ));
                    if let Some(path) = lifecycle_executable_path(&installation.exact_binding) {
                        ui.label(format!("Executable: {}", path.display()));
                    } else if let archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp {
                        app_id,
                    } = &installation.exact_binding
                    {
                        ui.label(format!("Flatpak app: {app_id}"));
                    }
                    ui.label(installation.launch_support.label());
                    lifecycle_open_own_once(ui, installation);
                    // Said before the choice is saved; the button stays, so
                    // the player may still choose it.
                    if let Some(note) =
                        lifecycle_flatpak_note(&projection.emulator_id, &installation.exact_binding)
                    {
                        ui.colored_label(egui::Color32::from_rgb(235, 178, 76), note);
                    }
                    if projection.emulator_id == "xemu" {
                        ui.label(xemu_drive_note(&installation.exact_binding));
                    }
                    if lifecycle_executable_path(&installation.exact_binding)
                        .is_some_and(|path| started_so_far.iter().any(|known| known == path))
                    {
                        ui.colored_label(
                            egui::Color32::from_rgb(235, 178, 76),
                            STARTED_SO_FAR,
                        );
                    }
                    if let Some(launchable) = lifecycle_use_button(installation)
                        && ui
                            .add_enabled(launchable, egui::Button::new("Use this installation"))
                            .on_disabled_hover_text(
                                "EmuWiz cannot launch this installation, so it cannot be chosen.",
                            )
                            .clicked()
                    {
                        choose_installation(app, ui.ctx().clone(), &projection.emulator_id, installation);
                    }
                    // An update EmuWiz can show the review for: only when this
                    // copy's own version is known (an unknown one is never "an
                    // update"). The review opens as a window on this page.
                    if installation.update_status
                        == Some(archivefs_core::emulator_update::UpdateStatus::UpdateAvailable)
                        && installation.version.version.is_some()
                        && let Some(program) = lifecycle_executable_path(&installation.exact_binding)
                    {
                        let error_id = egui::Id::new(("emulator_update_review_error", program));
                        if ui
                            .button("Review update")
                            .on_hover_text("Shows what would change before anything is installed.")
                            .clicked()
                        {
                            let outcome = app
                                .emulator_readiness
                                .emulator_inventory_page
                                .request_update_review(ui.ctx(), program);
                            ui.data_mut(|data| match outcome {
                                Ok(()) => {
                                    data.remove::<String>(error_id);
                                }
                                Err(sentence) => {
                                    data.insert_temp(error_id, sentence);
                                }
                            });
                        }
                        if let Some(sentence) = ui.data(|data| data.get_temp::<String>(error_id)) {
                            ui.label(sentence);
                        }
                    }
                    ui.collapsing("Advanced details", |ui| {
                        ui.label(format!(
                            "Condition: {} · Start check: {}",
                            local_health_label(installation.local_health),
                            installation
                                .launch_readiness
                                .map(launch_readiness_label)
                                .unwrap_or("Not checked")
                        ));
                        ui.label(format!(
                            "Newest version: {}",
                            installation
                                .update_status
                                .map(update_status_label)
                                .unwrap_or("not known")
                        ));
                        ui.label(format!("Ownership: {}", ownership_label(installation.ownership_category)));
                        ui.label(format!("Channel: {:?} · Version source: {:?}", installation.channel, installation.version.source));
                        match &installation.exact_binding {
                            archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp { .. } => {
                                ui.label("A Flatpak: when a newer version is available, Emulator updates on this page offers \"Update this Flatpak\", or shows the command if it is installed for the whole system.");
                            }
                            archivefs_core::emulator_lifecycle::ExactBinding::ManagedInstall { manifest_path, .. } => {
                                ui.label(format!("Manifest: {}", manifest_path.display()));
                            }
                            _ => {}
                        }
                    });
                },
            );
                    lifecycle_beside_section(ui, app, &projection.emulator_id);
                });
            });
            super::setup_target::reveal(ui, &projection.emulator_id, card.response.rect);
        });
    }
    if !addable.is_empty() {
        // Open when a button asked for one of them, so it is never hidden.
        let asked = addable
            .iter()
            .any(|projection| super::setup_target::is_requested(ui, &projection.emulator_id));
        egui::CollapsingHeader::new(format!("Emulators you can add ({})", addable.len()))
            .id_salt("emulators-you-can-add")
            .default_open(asked || test_opens_all_cards())
            .show(ui, |ui| {
                for projection in addable {
                    ui.push_id(("addable", &projection.emulator_id), |ui| {
                        ui.horizontal(|ui| {
                            ui.strong(super::emulator_centre::display_name(
                                &projection.emulator_id,
                            ));
                            if let Some(systems) = super::emulator_centre::systems_text(
                                &super::emulator_centre::systems_for(&projection.emulator_id),
                            ) {
                                ui.label(systems);
                            }
                            if ui.button("Install").clicked() {
                                super::setup_target::request(ui.ctx(), &projection.emulator_id);
                            }
                        });
                    });
                }
            });
    }
    ui.separator();
    // A program chosen since the last setup check: checked again on its
    // worker, never read here.
    !pending.is_empty()
}

#[cfg(test)]
fn lifecycle_state_label(
    state: archivefs_core::emulator_lifecycle::LifecycleState,
) -> &'static str {
    use archivefs_core::emulator_lifecycle::LifecycleState::*;
    match state {
        InstalledCurrent => "Installed",
        InstalledUpdateAvailable => "Update available",
        InstalledUnknownVersion => "Installed · version unknown",
        InstalledUnsupportedVersion => "Installed · unsupported version",
        Missing => "Not installed",
        Broken => "Needs attention",
        MultipleInstallations => "Multiple installations found",
        ManagedExternally => "Managed by another installer",
    }
}

#[cfg(test)]
fn lifecycle_primary_state_label(
    state: archivefs_core::emulator_lifecycle::LifecycleState,
    installation_count: usize,
    has_selection: bool,
    stale_selected: bool,
) -> &'static str {
    if installation_count == 0 {
        return lifecycle_state_label(state);
    }
    if stale_selected {
        return "Needs setup";
    }
    if installation_count > 1 && !has_selection {
        return "Multiple installs · choose one";
    }
    if installation_count > 1 && has_selection {
        return "Multiple installs · one selected";
    }
    match state {
        archivefs_core::emulator_lifecycle::LifecycleState::Missing => "Detected",
        _ => lifecycle_state_label(state),
    }
}

/// "Use this installation" is offered only for an installation Launch can
/// start. Emulators whose launch adapter does not assess installations keep
/// the existing behaviour.
fn lifecycle_choice_is_launchable(
    support: &archivefs_core::launch::installation_support::LaunchSupport,
) -> bool {
    !matches!(
        support,
        archivefs_core::launch::installation_support::LaunchSupport::NotLaunchableYet { .. }
    )
}

fn lifecycle_selection_notice(
    state: archivefs_core::emulator_lifecycle::LifecycleState,
    has_selection: bool,
) -> Option<&'static str> {
    (matches!(
        state,
        archivefs_core::emulator_lifecycle::LifecycleState::MultipleInstallations
    ) && !has_selection)
        .then_some("No installation selected. Choose one explicitly.")
}

fn installation_type_label(
    kind: archivefs_core::emulator_inventory::InstallationType,
) -> &'static str {
    use archivefs_core::emulator_inventory::InstallationType::*;
    match kind {
        Flatpak => "Flatpak",
        SystemPackage => "System package",
        AppImage => "AppImage",
        Portable => "Portable installation",
        Managed => "EmuWiz-managed installation",
        Manual => "Installed manually",
        Unknown => "Installation type unknown",
    }
}

fn ownership_label(
    ownership: archivefs_core::emulator_lifecycle::OwnershipCategory,
) -> &'static str {
    use archivefs_core::emulator_lifecycle::OwnershipCategory::*;
    match ownership {
        OfficialManaged => "Managed by EmuWiz",
        OfficialBrowserHandoff => "Official download handoff",
        FlatpakManaged => "Managed by Flatpak",
        SystemPackageManaged => "Managed by your system",
        PortableUserManaged => "Installed manually",
        Unknown => "Installation source unknown",
        DoNotAutomate => "Manual updates only",
    }
}

fn update_authority_label(
    authority: archivefs_core::emulator_lifecycle::UpdateAuthority,
) -> &'static str {
    use archivefs_core::emulator_lifecycle::UpdateAuthority::*;
    match authority {
        EmuWizManaged => "EmuWiz",
        Flatpak => "Flatpak",
        SystemPackageManager => "your system package manager",
        OfficialBrowser => "official download page",
        UserManaged => "manual updates",
        None => "no automatic updater",
        Unknown => "unknown",
    }
}

fn local_health_label(health: archivefs_core::emulator_lifecycle::LocalHealth) -> &'static str {
    use archivefs_core::emulator_lifecycle::LocalHealth::*;
    match health {
        Healthy => "Healthy",
        MissingExecutable => "Selected executable missing",
        ChangedExecutable => "Executable changed",
        ManifestMismatch => "Managed manifest mismatch",
        PermissionsProblem => "Permissions need attention",
        UnknownVersion => "Version unknown",
        StaleConfiguredPath => "Selected path is stale",
        MultipleCandidates => "Multiple candidates",
        BrokenProfile => "Profile needs attention",
        Unknown => "Unknown",
    }
}

fn launch_readiness_label(
    readiness: archivefs_core::launch::readiness::LaunchReadiness,
) -> &'static str {
    use archivefs_core::launch::readiness::LaunchReadiness::*;
    match readiness {
        Ready => "Ready",
        ReadyWithWarnings => "Ready with warnings",
        Blocked => "Blocked",
    }
}

fn update_status_label(status: archivefs_core::emulator_update::UpdateStatus) -> &'static str {
    use archivefs_core::emulator_update::UpdateStatus::*;
    match status {
        UpToDate => "Up to date",
        UpdateAvailable => "Update available",
        InstalledNewer => "Installed version is newer",
        VersionUnknown => "Version unknown",
        LatestUnknown => "Latest version unknown",
        ChannelMismatch => "Channel mismatch",
        ComparisonUnsupported => "Cannot compare versions",
        Offline => "Offline",
    }
}

/// Beside the Dolphin AppImage EmuWiz has started so far, when several fit
/// one settings folder and none is chosen yet.
const STARTED_SO_FAR: &str = "EmuWiz has started this one so far. More than one Dolphin fits this settings folder, so choose which one to use: Use this installation.";

/// Each xemu setup has its own virtual hard drive, and Xbox saves are inside
/// it, so the card says which drive this installation uses.
fn xemu_drive_note(binding: &archivefs_core::emulator_lifecycle::ExactBinding) -> &'static str {
    match binding {
        archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp { .. } => {
            "Xbox drive and saves: the Flatpak's own (~/.var/app/app.xemu.xemu)"
        }
        _ => {
            "Xbox drive and saves: the program's own (~/.local/share/xemu/xemu), or the Flatpak's if this is a wrapper for it"
        }
    }
}

/// Records the player's choice of installation. One click: the choice is saved
/// in the shared installation file every page reads, and for emulators that
/// already had their own program setting that setting follows it.
/// Chooses one copy installed beside as the program Play uses, the one way for
/// both places that offer it (the list of found installations and the copy's
/// own "Use this version"): its own function, then the list read again, then
/// the readiness code and the page told. A refusal is shown as a line.
fn choose_beside_copy(
    app: &mut ArchiveFsApp,
    context: &egui::Context,
    emulator_id: &str,
    copy_emulator_id: &str,
    install_id: &str,
) {
    let Ok(root) = archivefs_core::app_dirs::data_dir() else {
        return;
    };
    let key = beside_choose_error_key(emulator_id);
    match archivefs_core::managed_emulator_install::beside::choose_beside(
        &root,
        copy_emulator_id,
        install_id,
    ) {
        Ok(chosen) => {
            use archivefs_core::managed_emulator_install::beside::BesideChosen;
            context.data_mut(|data| match chosen {
                BesideChosen::Saved => {
                    data.remove::<String>(key);
                }
                BesideChosen::OnlyThisRun => {
                    data.insert_temp(
                        key,
                        archivefs_core::emulator_install_choice::CHOICE_NOT_SAVED_SENTENCE
                            .to_owned(),
                    );
                }
            });
            app.emulator_download_page.clear_beside_message();
            // The earlier choice is now in the record on disk: read the list
            // again so the Undo sentence is not out of date.
            app.emulator_download_page.refresh_beside_copies();
            app.emulator_readiness
                .installation_choice_changed(emulator_id);
            note_installations_changed(context);
        }
        Err(error) => {
            context.data_mut(|data| {
                data.insert_temp(key, format!("This version was not chosen ({error})."));
            });
        }
    }
}

/// What a copy installed beside shows for choosing it.
#[derive(Debug, PartialEq, Eq)]
enum BesideChoose {
    /// It is the program Play uses now.
    PlayUsesThis,
    /// A copy with its own settings that has none yet: not offered, or Play
    /// would refuse it.
    OpenItOnceFirst,
    CanChoose,
}

fn beside_choose_state(
    chosen: Option<&std::path::Path>,
    copy_program: &std::path::Path,
    separate: bool,
    has_settings: bool,
) -> BesideChoose {
    if chosen
        .is_some_and(|c| archivefs_core::emulator_install_choice::same_program(c, copy_program))
    {
        BesideChoose::PlayUsesThis
    } else if separate && !has_settings {
        BesideChoose::OpenItOnceFirst
    } else {
        BesideChoose::CanChoose
    }
}

fn choose_installation(
    app: &mut ArchiveFsApp,
    context: egui::Context,
    emulator_id: &str,
    installation: &archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation,
) {
    // A copy EmuWiz installed beside remembers the earlier choice for Undo, so
    // it is chosen through its own function, never the general choice alone.
    if let Some(program) = lifecycle_executable_path(&installation.exact_binding)
        && let Some(copy) = app
            .emulator_download_page
            .beside_view()
            .copies
            .into_iter()
            .find(|copy| copy.program == program)
    {
        choose_beside_copy(
            app,
            &context,
            emulator_id,
            &copy.emulator_id,
            &copy.install_id,
        );
        return;
    }
    // A program in EmuWiz's own folder for installed versions that the list of
    // copies does not know (not read yet, or unreadable) is never chosen
    // through the general choice: it could be a copy with its own settings.
    if let Some(program) = lifecycle_executable_path(&installation.exact_binding)
        && let Ok(root) = archivefs_core::app_dirs::data_dir()
        && is_in_emuwiz_installs(&root, program)
    {
        context.data_mut(|data| {
            data.insert_temp(
                beside_choose_error_key(emulator_id),
                BESIDE_NOT_READ.to_owned(),
            );
        });
        return;
    }
    choose_binding(app, context, emulator_id, &installation.exact_binding);
}

const SHARED_NOT_YET: &str = "EmuWiz cannot offer this yet: it must first back up your settings and saves before this version starts, and that step is not on this page yet.";

const BESIDE_NOT_READ: &str = "EmuWiz is still reading its installed versions, or could not read them, so this version was not chosen. Press Look again.";

/// Whether `program` lies under `<data>/emulators/<id>/installs/`, where
/// EmuWiz keeps the versions it installed beside the player's own.
fn is_in_emuwiz_installs(root: &std::path::Path, program: &std::path::Path) -> bool {
    let Ok(rest) = program.strip_prefix(root.join("emulators")) else {
        return false;
    };
    rest.components()
        .nth(1)
        .is_some_and(|part| part.as_os_str() == "installs")
}

fn installations_changed_id() -> egui::Id {
    egui::Id::new("emulator-installations-changed")
}

/// Asks the page to read the installed emulators again.
pub(super) fn note_installations_changed(context: &egui::Context) {
    context.data_mut(|data| data.insert_temp(installations_changed_id(), true));
}

/// Whether a card asked for the installations to be read again (consumed).
pub(super) fn take_installations_changed(context: &egui::Context) -> bool {
    context
        .data_mut(|data| data.remove_temp::<bool>(installations_changed_id()))
        .is_some()
}

/// Emulator Setup's "Use this installation" for one exact installation:
/// saves the choice and tells the pages that keep their own program.
fn choose_binding(
    app: &mut ArchiveFsApp,
    context: egui::Context,
    emulator_id: &str,
    binding: &archivefs_core::emulator_lifecycle::ExactBinding,
) {
    let Some(choice) = crate::emulator_install_choice::Choice::for_binding(binding) else {
        return;
    };
    app.emulator_readiness
        .note_xemu_drive_before_choice(emulator_id);
    let saved = archivefs_core::emulator_install_choice::set_checked(emulator_id, Some(choice));
    let not_saved_key = egui::Id::new(("choice-not-saved", emulator_id.to_ascii_lowercase()));
    context.data_mut(|data| match saved {
        Ok(()) => {
            data.remove::<bool>(not_saved_key);
        }
        Err(_) => {
            data.insert_temp(not_saved_key, true);
        }
    });
    app.emulator_readiness
        .installation_choice_changed(emulator_id);
    // The Undo sentences and the tile depend on what is chosen.
    app.emulator_download_page.clear_beside_message();
    app.emulator_download_page.refresh_beside_copies();
    note_installations_changed(&context);
    let path = lifecycle_executable_path(binding).map(|path| path.to_path_buf());
    if emulator_id == "RetroArch" {
        if let Some(path) = path {
            app.emulator_readiness
                .retroarch_installation_picker
                .start(Some(path), context);
        }
    } else if let Some((emulator, path)) = lifecycle_program_after_choice(emulator_id, binding) {
        app.emulator_readiness.choose_program(emulator, path);
    }
}

/// The other copy the shown game's "Use … instead" button names for
/// `emulator_id`, read from the refusal it was drawn from.
fn shown_other_copy(
    input: &launch_readiness_page::LaunchReadinessInput,
    emulator_id: &str,
) -> Option<PathBuf> {
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    plan.candidates
        .iter()
        .flat_map(|candidate| &candidate.blockers)
        .filter_map(|blocker| crate::emulator_setup::chosen_copy::offered_copy(&blocker.detail))
        .find(|(choice_id, _)| *choice_id == emulator_id)
        .map(|(_, path)| path)
}

pub(super) fn lifecycle_executable_path(
    binding: &archivefs_core::emulator_lifecycle::ExactBinding,
) -> Option<&std::path::Path> {
    match binding {
        archivefs_core::emulator_lifecycle::ExactBinding::NativeExecutable { path }
        | archivefs_core::emulator_lifecycle::ExactBinding::PortableExecutable { path }
        | archivefs_core::emulator_lifecycle::ExactBinding::UnknownExternal { path } => Some(path),
        archivefs_core::emulator_lifecycle::ExactBinding::ManagedInstall {
            executable_path,
            ..
        } => Some(executable_path),
        archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp { .. } => None,
    }
}

fn overridable_emulator(
    emulator_id: &str,
) -> Option<crate::emulator_setup_overrides::OverridableEmulator> {
    crate::emulator_setup_overrides::OverridableEmulator::from_adapter_id(
        &emulator_id.to_ascii_lowercase(),
    )
}

pub(super) fn observe_dat_activity_state(
    activity: &mut Activity,
    job: &mut Option<u64>,
    state: Option<crate::dat_sources_page::DatBackgroundActivity>,
    error: Option<String>,
) {
    if let Some(state) = state {
        if job.is_none() {
            let id = activity.queue(
                state.title,
                Route::Section(super::routes::Section::Dat),
                false,
            );
            activity.start(id);
            *job = Some(id);
        }
        if let Some(active) = job.and_then(|id| activity.jobs.get_mut(&id)) {
            active.item = Some(state.detail);
            // One entry covers the steps of an import; only some can stop.
            active.cancel_policy = if state.cancel.is_some() {
                super::activity::CancelPolicy::SafeNow
            } else {
                super::activity::CancelPolicy::NotCancellable
            };
            active.cancel = state.cancel;
        }
    } else if let Some(id) = job.take() {
        activity.finish(
            id,
            if error.is_some() {
                "The verification-data operation stopped safely.".into()
            } else {
                "Verification data is ready to review.".into()
            },
            error,
        );
    }
}

pub(super) fn observe_cheat_activity_state(
    activity: &mut Activity,
    job: &mut Option<u64>,
    state: Option<(&'static str, &'static str)>,
    error: Option<String>,
) {
    if let Some((title, detail)) = state {
        if job.is_none() {
            let id = activity.queue(title, Route::Section(super::routes::Section::Mods), false);
            activity.start(id);
            *job = Some(id);
        }
        if let Some(active) = job.and_then(|id| activity.jobs.get_mut(&id)) {
            active.item = Some(detail.to_string());
        }
    } else if let Some(id) = job.take() {
        activity.finish(
            id,
            if error.is_some() {
                "The cheat operation stopped safely; nothing unapproved was applied.".into()
            } else {
                "Cheat information is ready to review.".into()
            },
            error,
        );
    }
}

fn cheat_activity_state(
    workflow: Option<&crate::CheatWorkflowState>,
) -> Option<(&'static str, &'static str)> {
    let workflow = workflow?;
    use crate::{CheatStepResource as R, CheatTransactionState as T};
    if matches!(workflow.transaction, T::Applying { .. }) {
        return Some(("Applying cheats", "Updating the selected emulator profile."));
    }
    if matches!(workflow.preview, R::Loading { .. }) {
        return Some((
            "Checking cheat compatibility",
            "Building the safe apply preview.",
        ));
    }
    if matches!(workflow.identity, R::Loading { .. })
        || matches!(workflow.source_list, R::Loading { .. })
        || matches!(workflow.source_fetch, R::Loading { .. })
        || matches!(workflow.candidates, R::Loading { .. })
        || matches!(workflow.existing_library, R::Loading { .. })
        || matches!(workflow.pcsx2_inventory, R::Loading { .. })
        || matches!(workflow.dolphin_inventory, R::Loading { .. })
        || matches!(workflow.pcsx2_gamehacking, R::Loading { .. })
        || matches!(workflow.gamecube_gamehacking, R::Loading { .. })
        || matches!(workflow.dolphin_provider, R::Loading { .. })
        || matches!(workflow.xenia_provider, R::Loading { .. })
        || matches!(workflow.bsfree_gamecube, R::Loading { .. })
        || matches!(workflow.bsfree_wii, R::Loading { .. })
    {
        return Some((
            "Reading cheats",
            "Checking identity, sources and compatibility.",
        ));
    }
    None
}

#[cfg(test)]
mod lifecycle_selection_tests {
    #[test]
    fn a_refused_choice_is_stored_and_read_under_one_key_whatever_the_case() {
        assert_eq!(
            super::beside_choose_error_key("PPSSPP"),
            super::beside_choose_error_key("ppsspp")
        );
    }

    #[test]
    fn two_installation_cards_never_use_more_than_the_window_shows() {
        assert_eq!(super::installation_cards_width(1400.0, 1000.0), 1000.0);
        assert_eq!(super::installation_cards_width(900.0, 1000.0), 900.0);
        // Two 340 px cards fit 1000 px side by side; at 600 px they stack.
        assert!(crate::ui::page_kit::columns_for(1000.0, 340.0) <= 2);
        assert_eq!(crate::ui::page_kit::columns_for(600.0, 340.0), 1);
    }

    #[test]
    fn the_saves_sentence_promises_no_copy_and_no_restore() {
        let sentence = super::beside_saves_sentence("PPSSPP");
        assert!(sentence.contains("does not keep copies of PPSSPP saves before play"));
        assert!(sentence.contains("for this version or the usual one"));
        assert!(!sentence.contains("Restore"));
    }

    #[test]
    fn a_version_whose_program_is_gone_says_so_and_undo_says_what_is_kept() {
        assert!(super::PROGRAM_GONE.contains("Play can't start it"));
        assert!(super::PROGRAM_GONE.contains("undo this installation"));
        // Before the installation: what happens when it is opened another way.
        assert!(super::BESIDE_SEPARATE_TEXT.contains("only when you start it from EmuWiz"));
        assert!(super::BESIDE_SEPARATE_TEXT.contains("it uses your normal settings and saves"));
    }

    use super::*;
    use archivefs_core::emulator_lifecycle::{ExactBinding, LifecycleState};
    use std::path::{Path, PathBuf};

    #[test]
    fn multiple_installations_without_a_binding_require_explicit_selection() {
        assert_eq!(
            lifecycle_selection_notice(LifecycleState::MultipleInstallations, false),
            Some("No installation selected. Choose one explicitly.")
        );
        assert_eq!(
            lifecycle_selection_notice(LifecycleState::MultipleInstallations, true),
            None
        );
        assert_eq!(
            lifecycle_selection_notice(LifecycleState::InstalledCurrent, false),
            None
        );
    }

    #[test]
    fn native_binding_exposes_the_exact_executable_path() {
        let binding = ExactBinding::NativeExecutable {
            path: PathBuf::from("/home/test/.local/bin/mame"),
        };
        assert_eq!(
            lifecycle_executable_path(&binding),
            Some(Path::new("/home/test/.local/bin/mame"))
        );
    }
}

/// Saved scan history for the Sources page, loaded off the UI thread.
#[derive(Default)]
enum SavedSourceHistory {
    #[default]
    NotStarted,
    Loading(Receiver<Option<SavedSources>>),
    Loaded(SavedSources, std::time::Instant),
    Unavailable,
}

/// The saved per-source state the Sources page needs while the full library
/// snapshot is absent: scan history and the backend's catalogue health.
#[derive(Debug, Default)]
struct SavedSources {
    views: Vec<SourceFolderView>,
    health: Vec<archivefs_core::catalogue_health::SourceHealth>,
}

impl SavedSourceHistory {
    fn views(&self) -> Option<&[SourceFolderView]> {
        match self {
            Self::Loaded(saved, _) => Some(saved.views.as_slice()),
            _ => None,
        }
    }

    fn health(&self) -> Option<&[archivefs_core::catalogue_health::SourceHealth]> {
        match self {
            Self::Loaded(saved, _) => Some(saved.health.as_slice()),
            _ => None,
        }
    }
}

/// Reads configured sources joined with their saved scan history, plus the
/// backend's catalogue health for them. Read-only; `None` when the config or
/// database cannot be read. Without the health, Blue's Sources page would
/// show "Checking" forever whenever the full snapshot was never loaded.
fn load_saved_source_views() -> Option<SavedSources> {
    let config = archivefs_core::default_config_path().ok()?;
    let sources = archivefs_core::load_source_folder_configs_from(config).ok()?;
    let database =
        archivefs_core::Database::open_read_only(archivefs_core::default_database_path().ok()?)
            .ok()?;
    saved_sources_from(&database, &sources)
}

fn saved_sources_from(
    database: &archivefs_core::Database,
    sources: &[archivefs_core::SourceFolderConfig],
) -> Option<SavedSources> {
    let records = database.list_source_folders().ok()?;
    let roots: Vec<PathBuf> = sources.iter().map(|source| source.path.clone()).collect();
    Some(SavedSources {
        views: archivefs_core::build_source_folder_views(sources, &records),
        // Same call and same fallback as the full snapshot load.
        health: database.source_health(&roots).unwrap_or_default(),
    })
}

/// The stand-in launch button tests press.
#[cfg(test)]
pub(super) const TEST_LAUNCH: &str = "Stand-in launch";

/// The Launch page's buttons and the game's storage answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LaunchPageSource {
    /// The storage's last answer was that it delivers: the buttons are
    /// enabled, and a launch's own worker asks again before it starts.
    Open,
    /// Asked, no answer yet: the buttons wait.
    Checking,
    /// Not delivering, or not checked: the buttons stay off.
    Refused(archivefs_core::source_availability::ProbeResult),
}

/// Shown while the Launch page waits for the game's storage to answer.
const CHECKING_SOURCE: &str = "Checking that this game's storage is delivering the file. Launching is off until it answers, a few seconds at most.";

/// Asks the game's storage again from the Launch page.
const CHECK_SOURCE_AGAIN: &str = "Check the storage again";

/// Shown while only the BIOS check keeps Play waiting.
const CHECKING_BIOS: &str =
    "Checking the BIOS file. The game starts by itself when the check passes.";

/// How soon a waiting Play is looked at again.
const PLAY_WAIT_REPAINT: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a refused disc shows "Choose the emulator": every refusal the
/// emulator page can put right, and always one whose words name the button.
fn refusal_offers_the_emulator_page(why: &str) -> bool {
    why.contains("cannot tell which")
        || why.starts_with("You chose ")
        || why.contains("Choose the emulator")
        || why.contains("in Emulator Setup")
}

/// Only checks still running keep a pending Play waiting. Anything that needs
/// the player (a choice, "Try anyway", setup) or refuses is a definite answer:
/// the pending Play ends and the Launch page shows what is needed.
fn still_checking(kind: launch_readiness_page::GamerBlockerKind) -> bool {
    use launch_readiness_page::GamerBlockerKind::{CheckingGame, EmulatorNotChecked};
    matches!(kind, CheckingGame | EmulatorNotChecked)
}

/// The claim a ZIP start makes with a one-time choice: only a choice for the
/// emulator that system's ZIP start uses, which the start uses up when it has
/// started (a refusal leaves it).
fn zip_once_claim(
    once: Option<&archivefs_core::launch::launch_choice::LaunchOnceChoice>,
    system: &str,
) -> Option<launch_readiness_page::launch_choice::UseClaim> {
    let once = once?;
    let adapter = if system.eq_ignore_ascii_case("Xbox") {
        "xemu"
    } else if system.eq_ignore_ascii_case("PS2") {
        "pcsx2"
    } else if system.eq_ignore_ascii_case("PSX") {
        "duckstation"
    } else if system.eq_ignore_ascii_case("PSP") {
        "ppsspp"
    } else if system.eq_ignore_ascii_case("GameCube") || system.eq_ignore_ascii_case("Wii") {
        "dolphin"
    } else {
        return None;
    };
    (once.platform_id.eq_ignore_ascii_case(system)
        && once
            .option_id
            .starts_with(&format!("standalone/{adapter}/")))
    .then(|| launch_readiness_page::launch_choice::UseClaim {
        game_key: once.game_key.clone(),
        option_id: once.option_id.clone(),
    })
}

/// A pending Play is live for its own game while its Launch page is drawn
/// without a break: `seen` is the last pass it was drawn in (or Play was
/// pressed in; the page follows within a pass). There is no clock, so slow
/// readiness never expires it, and only a definite answer (started or
/// blocked), another game, or leaving the page (Back, another page, the
/// controller leaving Launch) ends it. A page left and opened again later
/// therefore never starts a game by itself.
fn pending_play_is_live(pending: Option<(i64, u64)>, game: i64, pass: u64) -> bool {
    pending.is_some_and(|(pending_game, seen)| pending_game == game && pass <= seen + 2)
}

/// The route Play takes as the game is set up now.
fn route_of(
    input: Option<&launch_readiness_page::LaunchReadinessInput>,
) -> Option<archivefs_core::launch::planning::LaunchTarget> {
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input? else {
        return None;
    };
    launch_readiness_summary::selected_candidate(plan).map(|candidate| candidate.target.clone())
}

fn storage_did_not_answer() -> launch_readiness_page::installed_cheats::InstalledState {
    launch_readiness_page::installed_cheats::InstalledState {
        written: archivefs_core::patch_manager::WrittenCht::None,
        on: Vec::new(),
        play: Default::default(),
        note: Some(
            "The game's storage did not answer in time, so its cheats were not checked.".into(),
        ),
    }
}

/// The record of one game's cheat file and when it was read.
struct InstalledEntry {
    content: PathBuf,
    /// The launch route the answer's `play` is about.
    route: Option<archivefs_core::launch::planning::LaunchTarget>,
    at: std::time::Instant,
    /// The write count when the read started; a later write makes it old.
    writes: u64,
    state: Option<launch_readiness_page::installed_cheats::InstalledState>,
    /// How long the last look took.
    took: std::time::Duration,
    pending: Option<PendingRead>,
}

/// A read of the cheat file in progress: when it began, and its answer.
type PendingRead = (
    std::time::Instant,
    mpsc::Receiver<launch_readiness_page::installed_cheats::InstalledState>,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlayOutcome {
    Started,
    Waiting,
    Blocked,
}

/// Where each readiness action goes. Identity problems always go to the one
/// Review Identity screen.
pub(super) fn route_for_action(action: ReadinessAction, game_id: i64) -> Option<Route> {
    match action {
        ReadinessAction::RecheckReadiness
        | ReadinessAction::CancelCheck
        | ReadinessAction::LookUpOnline
        | ReadinessAction::UseSavedCheats
        | ReadinessAction::PlayFromZip
        | ReadinessAction::PlayOnceAnyway
        | ReadinessAction::InstallRatarmount
        | ReadinessAction::UseOtherCopy(_)
        | ReadinessAction::UseProgram { .. } => None,
        ReadinessAction::PrepareCopy => Some(Route::Tool(super::routes::ToolPage::GameRecovery)),
        ReadinessAction::ReviewDiscSet => Some(Route::Section(Section::MultiDisc)),
        ReadinessAction::OpenActivity => Some(Route::Section(Section::Activity)),
        ReadinessAction::Play
        | ReadinessAction::PlayWithoutCheats
        | ReadinessAction::PlayOnceInstead
        | ReadinessAction::ChooseEmulator
        | ReadinessAction::TryAnyway
        | ReadinessAction::SetUpEmulatorOnLaunchPage => Some(Route::Task {
            section: Section::Launch,
            game: game_id,
        }),
        ReadinessAction::SetUpEmulator => Some(Route::Section(Section::Emulators)),
        // The Emulators overview, where the folder list is.
        ReadinessAction::AddArcadeFolder => Some(Route::Section(Section::EmulatorsFamily)),
        ReadinessAction::CheckFirmware => Some(Route::Section(Section::Firmware)),
        ReadinessAction::ReviewIdentity
        | ReadinessAction::VerifyIdentity
        | ReadinessAction::ChooseSystem => Some(Route::ReviewIdentity(game_id)),
        ReadinessAction::SetUpArcadeVerification => Some(Route::PlatformCheck("Arcade".into())),
        ReadinessAction::CheckGamesFolder => Some(Route::Section(Section::Sources)),
        ReadinessAction::OpenGameFolders => Some(Route::LibraryFolders),
        ReadinessAction::ReviewProblem => Some(Route::Section(Section::Problems)),
    }
}

fn activity_cards(
    ui: &mut egui::Ui,
    section: &'static str,
    entries: Vec<&crate::activity_history::HistoryEntry>,
) {
    for entry in entries {
        let entry_id = format!(
            "{:?}|{:?}|{:?}|{}",
            entry.timestamp, entry.action, entry.archive_path, entry.message
        );
        ui.push_id((section, entry_id), |ui| {
            crate::ui::components::card(ui, |ui| {
                ui.strong(entry.action.to_string());
                ui.label(entry.outcome.to_string());
                ui.label(&entry.message);
                if let Some(path) = &entry.archive_path {
                    ui.collapsing("Advanced Details", |ui| {
                        ui.monospace(path.display().to_string());
                    });
                }
            });
        });
    }
}

//! Tests for the Launch Readiness panel renderer and its "Launch RetroArch"
//! state machine.
//!
//! Every [`LaunchCandidate`]/[`LaunchPlan`] fixture is built by hand (all
//! fields are public) - this module is testing the renderer's own text and
//! honesty, not re-deriving [`archivefs_core::launch::build_launch_plan`]'s
//! own logic, which already has its own dedicated test suite in
//! `archivefs-core`. Tests that exercise [`RetroArchLaunchState`] itself
//! reach into its private fields directly (this `tests` module is a
//! descendant of `launch_readiness_page`, so that is ordinary Rust
//! visibility, not a workaround) rather than simulating real egui pointer
//! clicks, which the rest of this app's test suites also never do.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use archivefs_core::dat::firmware_evidence::{FirmwareIdentityRecord, FirmwareSystem};
use archivefs_core::dat::model::DatEcosystem;
use archivefs_core::emulator_environment::retroarch::{
    ProfileKind, ProfileRef, ProfileScope, RetroArchEnvironmentReport,
};
use archivefs_core::identity_source::hashing::Crc32;
use archivefs_core::launch::{
    DolphinCommand, DolphinCommandSelection, LaunchBlocker, LaunchBlockerKind, LaunchContainerKind,
    LaunchContentKind, LaunchContentRef, LaunchPlanSummary, LaunchWarning, LaunchWarningKind,
    Pcsx2Command, Pcsx2CommandSelection, RetroArchCommand, RetroArchCommandSelection,
    spawn_dolphin, spawn_pcsx2, spawn_retroarch,
};
use archivefs_core::patch_manager::{
    DolphinLocalProfileDiscovery, DolphinNativeLaunchBinding, DolphinUserDirectoryMode,
    Pcsx2ProfileDiscoveryRoots, Pcsx2UserDirectoryMode, discover_dolphin_local_profiles,
    discover_pcsx2_profiles,
};

use super::*;

static NEXT_DOLPHIN_FIXTURE_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_PCSX2_FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

fn plan_input(plan: LaunchPlan) -> LaunchReadinessInput {
    LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    }
}

fn dolphin_plan_input(plan: LaunchPlan, context: DolphinLaunchContext) -> LaunchReadinessInput {
    LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: Some(context),
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    }
}

fn pcsx2_plan_input(plan: LaunchPlan, context: Pcsx2LaunchContext) -> LaunchReadinessInput {
    LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: Some(context),
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    }
}

fn retroarch_profile() -> ProfileRef {
    ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    }
}

fn retroarch_target() -> LaunchTarget {
    LaunchTarget::RetroArchCore {
        profile: retroarch_profile(),
        core_stem: "mednafen_psx_hw".to_string(),
        platform_id: "PSX",
    }
}

fn resolved_content(path: &str) -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::OpticalDisc),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(PathBuf::from(path)),
        requires_mount: false,
        provenance: "loose/direct content: the archive record's own path is the runnable file"
            .to_string(),
    }
}

fn unresolved_archive_content() -> LaunchContentRef {
    LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::Archive),
        resolved_path: None,
        requires_mount: true,
        provenance: "archive is mounted, but no specific inner member has been resolved yet"
            .to_string(),
    }
}

fn ready_candidate() -> LaunchCandidate {
    LaunchCandidate {
        target: retroarch_target(),
        content: resolved_content("/library/Game.bin"),
        firmware: FirmwareReadiness::NotRequired,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

#[test]
fn planned_openmsx_mx1_candidate_hands_core_machine_to_shared_launcher() {
    let directory = tempfile::tempdir().unwrap();
    let content = directory.path().join("verified.mx1");
    std::fs::write(&content, vec![0x41; 0x8000]).unwrap();
    let executable = directory.path().join("openmsx");
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    let candidate = LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "openmsx",
            profile_id: format!("openmsx:{}", executable.display()),
            profile_path: Some(executable),
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::Cartridge),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(content.clone()),
            requires_mount: false,
            provenance: "planned MSX cartridge fixture".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    };
    let mut plan = plan_with(vec![candidate.clone()]);
    plan.platform_id = Some("MSX".into());
    plan.game_key = Some("verified-msx-fixture".into());

    let request =
        standalone_launch_request_now(&plan, &candidate, None, None, None, None, None, None)
            .expect("the planned MX1 candidate should produce the typed openMSX request");
    let StandaloneLaunchRequest::OpenMsx(request, roots) = request else {
        panic!("openMSX candidate did not enter the shared standalone lifecycle");
    };
    assert_eq!(request.expected_machine, "C-BIOS_MSX1");
    assert_eq!(request.selected_content_path, content);
    assert_eq!(
        roots.explicit_executables,
        [request.expected_executable.clone()]
    );
    let command = archivefs_core::launch::openmsx_command::build_openmsx_command_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "MSX".into(),
            game_key: "verified-msx-fixture".into(),
        }),
        &candidate,
    );
    let command = command
        .command
        .expect("Core should authorize the exact cartridge");
    assert_eq!(command.machine, "C-BIOS_MSX1");
    assert_eq!(command.arguments[0], "-machine");
    assert_eq!(command.arguments[1], "C-BIOS_MSX1");
    assert_eq!(command.arguments[2], "-carta");
    assert_eq!(
        command.arguments[3],
        request.selected_content_path.as_os_str()
    );
}

#[test]
fn openmsx_request_refuses_an_unsupported_cartridge_extension() {
    let directory = tempfile::tempdir().unwrap();
    let content = directory.path().join("unknown.xyz");
    std::fs::write(&content, vec![0x41; 0x8000]).unwrap();
    let executable = directory.path().join("openmsx");
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    let candidate = LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "openmsx",
            profile_id: format!("openmsx:{}", executable.display()),
            profile_path: Some(executable),
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::Cartridge),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(content),
            requires_mount: false,
            provenance: "unrecognized cartridge fixture".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    };
    let mut plan = plan_with(vec![candidate.clone()]);
    plan.platform_id = Some("MSX".into());
    plan.game_key = Some("fixture".into());
    assert!(
        standalone_launch_request_now(&plan, &candidate, None, None, None, None, None, None)
            .is_none()
    );
}

#[test]
fn verified_pbp_candidate_reaches_the_existing_ppsspp_launch_request() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let xdg_config_home = home.join(".config");
    let xdg_data_home = home.join(".local/share");
    let configuration_path = temp.path().join("ppsspp-config");
    let settings = configuration_path.join("PSP/SYSTEM/ppsspp.ini");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "").unwrap();

    let executable = temp.path().join("PPSSPP");
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"test executable fixture",
    );
    let roots = archivefs_core::patch_manager::PpssppProfileDiscoveryRoots {
        home,
        xdg_config_home,
        xdg_data_home,
        explicit_configuration_roots: vec![configuration_path.clone()],
        portable_configuration_roots: Vec::new(),
        explicit_executables: vec![executable],
        known_version_outputs: BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let discovery = archivefs_core::patch_manager::discover_ppsspp_profiles(&roots);
    let profile = discovery
        .profiles
        .iter()
        .find(|profile| profile.eligible)
        .expect("fixture PPSSPP profile should be eligible");

    let pbp = temp.path().join("EBOOT.PBP");
    std::fs::write(
        &pbp,
        b"validated fixture is represented by the identity facts below",
    )
    .unwrap();
    let candidate = LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "ppsspp",
            profile_id: profile.profile_id.clone(),
            profile_path: Some(profile.configuration_path.clone()),
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::OpticalDisc),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(pbp.clone()),
            requires_mount: false,
            provenance: "fixture with positively verified PSP PBP evidence".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    };
    let mut plan = plan_with(vec![candidate.clone()]);
    plan.platform_id = Some("PSP".into());
    plan.game_key = Some("UCES00302".into());
    let identity = LaunchReadinessInput::Plan {
        plan: plan.clone(),
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: Some(PpssppLaunchContext {
            discovery,
            roots,
            verified_psp_disc_id: Some("UCES00302".into()),
            verified_standalone_pbp_sha256: Some("a".repeat(64)),
        }),
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    };
    let LaunchReadinessInput::Plan {
        ppsspp: Some(context),
        ..
    } = identity
    else {
        unreachable!();
    };

    let request = standalone_launch_request_now(
        &plan,
        &candidate,
        None,
        Some(&context),
        None,
        None,
        None,
        None,
    )
    .expect("verified standalone PBP should reach Blue's PPSSPP launch request");
    let StandaloneLaunchRequest::Ppsspp(request, _) = request else {
        panic!("PBP candidate did not use the existing PPSSPP lifecycle");
    };
    assert_eq!(request.selected_content_path, pbp);
    assert_eq!(request.expected_psp_disc_id, "UCES00302");
    assert_eq!(request.expected_standalone_pbp_sha256, Some("a".repeat(64)));
}

#[test]
fn planned_openmsx_msx2_cartridge_handoff_keeps_the_msx2_cbios_binding() {
    let directory = tempfile::tempdir().unwrap();
    let content = directory.path().join("verified.mx2");
    std::fs::write(&content, vec![0x42; 0x10000]).unwrap();
    let executable = directory.path().join("openmsx");
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    let candidate = LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "openmsx",
            profile_id: format!("openmsx:{}", executable.display()),
            profile_path: Some(executable),
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::Cartridge),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(content),
            requires_mount: false,
            provenance: "planned MSX2 cartridge fixture".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    };
    let mut plan = plan_with(vec![candidate.clone()]);
    plan.platform_id = Some("MSX2".into());
    plan.game_key = Some("verified-msx2-fixture".into());
    let request =
        standalone_launch_request_now(&plan, &candidate, None, None, None, None, None, None)
            .expect("the planned MX2 candidate should produce the typed openMSX request");
    let StandaloneLaunchRequest::OpenMsx(request, _) = request else {
        panic!("openMSX candidate did not enter the shared standalone lifecycle");
    };
    assert_eq!(request.expected_machine, "C-BIOS_MSX2");
    assert_eq!(request.expected_platform_id, "MSX2");
}

#[test]
fn openmsx_process_uses_the_shared_running_and_exit_lifecycle() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("openmsx-fixture");
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    let process = archivefs_core::launch::process_spawn::spawn_watched_process(
        &archivefs_core::launch::process_spawn::PreparedProcessCommand {
            executable,
            arguments: vec![],
            working_directory: None,
        },
    )
    .unwrap();
    let mut state = StandaloneLaunchState::default();
    state.tracked = Some((
        directory.path().join("fixture.mx1"),
        "openmsx".into(),
        StandaloneLaunchStage::Running(StandaloneProcess::OpenMsx(process)),
    ));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !matches!(
        state.tracked.as_ref().map(|(_, _, stage)| stage),
        Some(StandaloneLaunchStage::Exited(_))
    ) {
        state.poll();
        assert!(
            Instant::now() < deadline,
            "openMSX process did not reach its exit state"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::OpenMsx(process)))) =
        &mut state.tracked
    else {
        panic!("openMSX exit was not retained by the shared standalone lifecycle");
    };
    let report = process
        .poll()
        .expect("the watcher should retain the process exit result");
    assert!(report.status.as_ref().unwrap().success());
}

fn plan_with(candidates: Vec<LaunchCandidate>) -> LaunchPlan {
    let ready = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
        .count();
    let ready_with_warnings = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    let blocked = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
        .count();
    LaunchPlan {
        platform_id: Some("PSX".to_string()),
        game_key: Some("SLUS-00001".to_string()),
        summary: LaunchPlanSummary {
            candidates: candidates.len(),
            ready,
            ready_with_warnings,
            blocked,
        },
        candidates,
        media_topology: None,
    }
}

fn rendered_text_contains(output: &egui::FullOutput, needle: &str) -> bool {
    fn shape_contains(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text_shape) => text_shape.galley.text().contains(needle),
            egui::Shape::Vec(nested) => nested.iter().any(|s| shape_contains(s, needle)),
            _ => false,
        }
    }
    output
        .shapes
        .iter()
        .any(|clipped| shape_contains(&clipped.shape, needle))
}

#[test]
fn firmware_summary_uses_plain_language_and_only_offers_doctor_for_attention_states() {
    let not_required = firmware_summary(FirmwareReadiness::NotRequired, &[]);
    assert_eq!(not_required.status, "Firmware not required");
    assert!(!not_required.show_doctor_action);

    let verified = firmware_summary(FirmwareReadiness::Verified, &[]);
    assert_eq!(verified.status, "Firmware ready");
    assert!(verified.description.contains("by hash"));
    assert!(!verified.show_doctor_action);

    let found_unverified = firmware_summary(FirmwareReadiness::PresentUnverified, &[]);
    assert_eq!(found_unverified.status, "Firmware unverified");
    assert!(found_unverified.show_doctor_action);

    let missing = firmware_summary(
        FirmwareReadiness::Missing,
        &[LaunchBlocker::new(
            LaunchBlockerKind::RequiredFirmwareMissing,
            "fixture only",
        )],
    );
    assert_eq!(missing.status, "Firmware missing");
    assert_eq!(
        missing.description,
        "This emulator needs firmware before it can launch."
    );
    assert!(missing.show_doctor_action);

    let unknown = firmware_summary(FirmwareReadiness::Unknown, &[]);
    assert_eq!(unknown.status, "Firmware state unknown");
    assert!(unknown.show_doctor_action);

    for summary in [not_required, verified, found_unverified, missing, unknown] {
        assert!(!summary.status.contains("FirmwareReadiness"));
        assert!(!summary.description.contains("FirmwareReadiness"));
    }
}

#[test]
fn missing_firmware_only_claims_launch_is_blocked_when_the_existing_blocker_says_so() {
    let summary = firmware_summary(FirmwareReadiness::Missing, &[]);
    assert_eq!(summary.status, "Firmware missing");
    assert!(!summary.description.contains("before it can launch"));
    assert!(summary.show_doctor_action);
}

fn render(input: &LaunchReadinessInput) -> egui::FullOutput {
    render_with_states(
        input,
        &mut RetroArchLaunchState::default(),
        &mut DolphinLaunchState::default(),
        &mut Pcsx2LaunchState::default(),
        &mut StandaloneLaunchState::default(),
    )
}

fn render_with_state(
    input: &LaunchReadinessInput,
    state: &mut RetroArchLaunchState,
) -> egui::FullOutput {
    render_with_states(
        input,
        state,
        &mut DolphinLaunchState::default(),
        &mut Pcsx2LaunchState::default(),
        &mut StandaloneLaunchState::default(),
    )
}

fn render_with_dolphin_state(
    input: &LaunchReadinessInput,
    state: &mut DolphinLaunchState,
) -> egui::FullOutput {
    render_with_states(
        input,
        &mut RetroArchLaunchState::default(),
        state,
        &mut Pcsx2LaunchState::default(),
        &mut StandaloneLaunchState::default(),
    )
}

fn render_with_pcsx2_state(
    input: &LaunchReadinessInput,
    state: &mut Pcsx2LaunchState,
) -> egui::FullOutput {
    render_with_states(
        input,
        &mut RetroArchLaunchState::default(),
        &mut DolphinLaunchState::default(),
        state,
        &mut StandaloneLaunchState::default(),
    )
}

fn render_with_states(
    input: &LaunchReadinessInput,
    retroarch_state: &mut RetroArchLaunchState,
    dolphin_state: &mut DolphinLaunchState,
    pcsx2_state: &mut Pcsx2LaunchState,
    standalone_state: &mut StandaloneLaunchState,
) -> egui::FullOutput {
    let ctx = egui::Context::default();
    ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_launch_readiness_panel(
                ui,
                input,
                retroarch_state,
                dolphin_state,
                pcsx2_state,
                standalone_state,
                &mut AmigaWHDLoadLaunchState::default(),
                &Default::default(),
            );
        });
    })
}

/// Spawns a real, short-lived process via the same [`spawn_retroarch`] core
/// entry point production code uses - never a shell string, an explicit
/// executable plus argv, exactly like [`RetroArchCommand`] requires.
pub(super) fn spawn_test_process(executable: &str, arguments: &[&str]) -> LaunchedRetroArchProcess {
    let command = RetroArchCommand {
        saturn_core_selection: None,
        unverified_game_key: None,
        snapshot_evidence: None,
        executable: PathBuf::from(executable),
        arguments: arguments
            .iter()
            .map(|argument| (*argument).into())
            .collect(),
        working_directory: None,
        selection: RetroArchCommandSelection {
            profile: retroarch_profile(),
            core_stem: "mednafen_psx_hw".to_string(),
            platform_id: "PSX".to_string(),
            core_library: PathBuf::from("/does/not/matter/core.so"),
            content_path: PathBuf::from("/library/Game.bin"),
            staged_from: None,
        },
    };
    // Executing a just-written fixture can race other test threads' forks
    // (ETXTBSY, issue #479); the process never started then, so it is tried
    // again, as in identity_source/providers/mame/tests.rs.
    for attempt in 0..8 {
        match spawn_retroarch(command.clone()) {
            Err(archivefs_core::launch::execution::LaunchSpawnError::Spawn(error))
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 7 =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other.expect("spawning the fixture test process must succeed"),
        }
    }
    unreachable!()
}

pub(super) fn wait_until_exited(process: &mut LaunchedRetroArchProcess) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.poll().is_none() {
        assert!(Instant::now() < deadline, "fixture process never exited");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until_not_starting(state: &mut RetroArchLaunchState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        state.poll();
        if !matches!(
            state.tracked,
            Some((_, RetroArchLaunchStage::Starting { .. }))
        ) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "launch worker never reported a result"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// --- evidence-not-loaded prerequisite ---------------------------------------

#[test]
fn evidence_not_loaded_shows_the_exact_prerequisite_message_and_no_plan() {
    let output = render(&LaunchReadinessInput::EvidenceNotLoaded);
    assert!(rendered_text_contains(
        &output,
        "Load ROM Identity & Evidence first."
    ));
    assert!(!rendered_text_contains(&output, "No launch options found"));
}

// --- RetroArch-not-scanned prerequisite -------------------------------------

#[test]
fn retroarch_not_scanned_shows_the_exact_prerequisite_message() {
    let output = render(&LaunchReadinessInput::RetroArchNotScanned);
    assert!(rendered_text_contains(
        &output,
        "Scan RetroArch profiles to check installed cores."
    ));
    assert!(rendered_text_contains(&output, "Open Emulator Setup"));
}

// --- unknown identity --------------------------------------------------------

#[test]
fn unknown_identity_shows_an_honest_unresolved_message_never_no_emulator_found() {
    let output = render(&LaunchReadinessInput::IdentityUnknown(
        crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed,
    ));
    assert!(rendered_text_contains(&output, "Identity unresolved"));
    assert!(rendered_text_contains(&output, "could not be verified"));
    assert!(!rendered_text_contains(&output, "No emulator found"));
}

#[test]
fn each_unknown_identity_reason_renders_its_own_banner() {
    use crate::launch_readiness_page::IdentityUnknownReason as R;
    let system = render(&LaunchReadinessInput::IdentityUnknown(R::SystemNotChosen));
    assert!(rendered_text_contains(&system, "System not chosen"));
    assert!(!rendered_text_contains(&system, "Identity unresolved"));
    let archive = render(&LaunchReadinessInput::IdentityUnknown(
        R::UnsupportedArchive,
    ));
    assert!(rendered_text_contains(
        &archive,
        "Archive format not supported"
    ));
    assert!(!rendered_text_contains(&archive, "Identity unresolved"));
}

// --- conflicting identity ----------------------------------------------------

#[test]
fn conflicting_identity_shows_a_conflict_message() {
    let output = render(&LaunchReadinessInput::IdentityConflicting);
    assert!(rendered_text_contains(&output, "Identity conflicts"));
    assert!(rendered_text_contains(&output, "conflicts"));
}

// --- no candidate / NoInstallationCandidate blocker -------------------------

#[test]
fn no_candidates_shows_the_empty_state_not_a_blocked_candidate_card() {
    let plan = plan_with(Vec::new());
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "No launch options found"));
}

#[test]
fn no_installation_candidate_blocker_kind_exists_and_is_distinct_from_unresolved_identity() {
    // Not itself rendered by a literal string match (the renderer shows
    // `blocker.detail`, not the `LaunchBlockerKind` variant name) - this
    // proves the kind used elsewhere in this suite really is the
    // "no candidate" reason, not accidentally `IdentityUnresolved`/
    // `ContentNotResolved`.
    let blocker = LaunchBlocker::new(
        LaunchBlockerKind::NoInstallationCandidate,
        "no installed RetroArch core supports this platform",
    );
    assert_eq!(blocker.kind, LaunchBlockerKind::NoInstallationCandidate);
    assert_ne!(blocker.kind, LaunchBlockerKind::IdentityUnresolved);
}

// --- ready RetroArch candidate -----------------------------------------------

#[test]
fn ready_retroarch_candidate_shows_ready_badge() {
    let plan = plan_with(vec![ready_candidate()]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Ready"));
    assert!(rendered_text_contains(&output, "mednafen_psx_hw"));
}

#[test]
fn strict_mame_blocker_replaces_the_false_ready_card_state() {
    let mut candidate = standalone_candidate_for("mame", LaunchReadiness::Ready);
    candidate.content = resolved_content("/library/arcade/blackbdb");
    let mut plan = plan_with(vec![candidate]);
    let strict = MameCommandPlan {
        command: None,
        blockers: vec![LaunchBlocker::new(
            LaunchBlockerKind::MameSearchPathUnconfigured,
            "the selected logical set is outside the configured MAME rompath",
        )],
    };

    project_mame_strict_readiness(&mut plan, &strict);

    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert_eq!(plan.summary.ready, 0);
    assert_eq!(plan.summary.blocked, 1);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Blocked"));
    assert!(rendered_text_contains(&output, "Needs attention"));
    assert!(rendered_text_contains(
        &output,
        "MAME cannot launch this set yet."
    ));
    assert!(rendered_text_contains(
        &output,
        "outside the configured MAME rompath"
    ));
}

#[test]
fn gamer_action_launches_the_exact_ready_retroarch_request() {
    let action = gamer_play_action(&plan_input(plan_with(vec![ready_candidate()])));
    assert!(matches!(
        action,
        GamerPlayAction::Launch(request)
            if matches!(
                request.as_ref(),
                TypedLaunchRequest::RetroArch(request, _)
                    if request.expected_platform_id == "PSX"
                        && request.selected_content_path == Path::new("/library/Game.bin")
            )
    ));
}

fn psx_chd_candidate(core: &str, preference: CandidatePreference, warned: bool) -> LaunchCandidate {
    let mut candidate = ready_candidate();
    candidate.target = LaunchTarget::RetroArchCore {
        profile: retroarch_profile(),
        core_stem: core.to_string(),
        platform_id: "PSX",
    };
    candidate.content = resolved_content("/library/Game.chd");
    candidate.preference = preference;
    if warned {
        candidate.readiness = LaunchReadiness::ReadyWithWarnings;
        candidate
            .warnings
            .push(archivefs_core::launch::LaunchWarning::new(
                archivefs_core::launch::LaunchWarningKind::RetroArchChdSupportUnconfirmed,
                "CHD unconfirmed",
            ));
    }
    candidate
}

#[test]
fn gamer_action_launches_swanstation_for_psx_chd() {
    let plan = plan_with(vec![
        psx_chd_candidate("mednafen_psx", CandidatePreference::Undetermined, true),
        psx_chd_candidate("swanstation", CandidatePreference::SoleEligible, false),
    ]);
    let action = gamer_play_action(&plan_input(plan));
    assert!(matches!(
        action,
        GamerPlayAction::Launch(request)
            if matches!(
                request.as_ref(),
                TypedLaunchRequest::RetroArch(request, _) if request.core_stem == "swanstation"
            )
    ));
}

#[test]
fn explicit_launch_of_an_unpreferred_swanstation_still_yields_a_request() {
    let plan = plan_with(vec![psx_chd_candidate(
        "swanstation",
        CandidatePreference::Undetermined,
        false,
    )]);
    assert!(retroarch_launch_request(&plan, &plan.candidates[0], None).is_some());
}

#[test]
fn only_an_unconfirmed_beetle_core_explains_why_play_is_missing() {
    let plan = plan_with(vec![psx_chd_candidate(
        "mednafen_psx",
        CandidatePreference::SoleEligible,
        true,
    )]);
    let GamerPlayAction::BlockedTyped(blocker) = gamer_play_action(&plan_input(plan)) else {
        panic!("a CHD-unconfirmed core must not be offered as Play");
    };
    assert_eq!(blocker.kind, GamerBlockerKind::NoSafeEmulator);
    assert!(blocker.detail.contains("SwanStation") && blocker.detail.contains("DuckStation"));
}

#[test]
fn gamer_action_can_launch_pcsx2_without_retroarch_discovery() {
    let ready = build_ready_pcsx2_fixture("gamer-pcsx2");
    let plan = pcsx2_plan_with(vec![pcsx2_candidate(
        &ready.profile_id,
        &ready.content_path,
    )]);
    let input = LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: false,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: Some(ready.context),
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    };
    assert!(matches!(
        gamer_play_action(&input),
        GamerPlayAction::Launch(request)
            if matches!(request.as_ref(), TypedLaunchRequest::Pcsx2(_, _))
    ));
}

#[test]
fn gamer_action_can_launch_dolphin_without_retroarch_discovery() {
    let ready = build_ready_dolphin_fixture("gamer-dolphin");
    let plan = dolphin_plan_with(
        vec![dolphin_candidate(&ready.profile_id, &ready.content_path)],
        "GALE01",
    );
    let input = LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: false,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: Some(ready.context),
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    };
    assert!(matches!(
        gamer_play_action(&input),
        GamerPlayAction::Launch(request)
            if matches!(request.as_ref(), TypedLaunchRequest::Dolphin(_))
    ));
}

#[test]
fn gamer_blockers_are_typed_and_name_the_actual_standalone_emulator() {
    let mut candidate = pcsx2_candidate("missing", Path::new("/library/game.iso"));
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::NoInstallationCandidate,
        "no PCSX2 installation was discovered",
    ));
    let plan = pcsx2_plan_with(vec![candidate]);
    let action = gamer_play_action(&LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: false,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    });
    assert!(matches!(
        action,
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::EmulatorNotInstalled,
            emulator: Some(emulator),
            ..
        }) if emulator == "PCSX2"
    ));

    let mut candidate = pcsx2_candidate("broken", Path::new("/library/game.iso"));
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::Pcsx2BindingUnavailable,
        "PCSX2 executable binding is incomplete",
    ));
    let action = gamer_play_action(&LaunchReadinessInput::Plan {
        plan: pcsx2_plan_with(vec![candidate]),
        retroarch: None,
        retroarch_scanned: false,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    });
    assert!(matches!(
        action,
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::EmulatorSetupIncomplete,
            emulator: Some(emulator),
            ..
        }) if emulator == "PCSX2"
    ));
}

#[test]
fn gamer_blockers_route_identity_content_choice_and_no_safe_states() {
    assert!(matches!(
        gamer_play_action(&LaunchReadinessInput::IdentityUnknown(
            crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed
        )),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::UnknownSystem,
            ..
        })
    ));
    assert!(matches!(
        gamer_play_action(&LaunchReadinessInput::IdentityConflicting),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::ConflictingIdentity,
            ..
        })
    ));
    assert!(matches!(
        gamer_play_action(&LaunchReadinessInput::EvidenceNotLoaded),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::CheckingGame,
            ..
        })
    ));

    let mut content_candidate = ready_candidate();
    content_candidate.readiness = LaunchReadiness::Blocked;
    content_candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::ContentNotResolved,
        "content needs preparation",
    ));
    assert!(matches!(
        gamer_play_action(&plan_input(plan_with(vec![content_candidate]))),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::ContentNeedsPreparation,
            ..
        })
    ));

    let mut second = ready_candidate();
    second.target = LaunchTarget::RetroArchCore {
        profile: retroarch_profile(),
        core_stem: "another_core".to_string(),
        platform_id: "PSX",
    };
    second.preference = CandidatePreference::Undetermined;
    let mut first = ready_candidate();
    first.preference = CandidatePreference::Undetermined;
    assert!(matches!(
        gamer_play_action(&plan_input(plan_with(vec![first, second]))),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::MultipleChoices,
            ..
        })
    ));

    assert!(matches!(
        gamer_play_action(&plan_input(plan_with(Vec::new()))),
        GamerPlayAction::BlockedTyped(GamerBlocker {
            kind: GamerBlockerKind::NoSafeEmulator,
            ..
        })
    ));
}

// --- mixed standalone + RetroArch plan: the GUI's plan->action projection ---
//
// `archivefs_core::launch::build_launch_plan` already has its own dedicated
// tests for *when* a standalone candidate and a matching RetroArch core
// resolve to a tie, a remembered pick, or a blocked-standalone fallback
// (see `launch::tests` in archivefs-core). These two only check that
// `gamer_play_action` - the GUI's projection of that plan onto the single
// Play button - consumes such a mixed-target plan honestly: it never
// silently launches one target when the plan left the choice open, and it
// does launch the RetroArch core when the standalone is the blocked one.

fn standalone_candidate_for(
    adapter_id: &'static str,
    readiness: LaunchReadiness,
) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id,
            profile_id: format!("{adapter_id}-native"),
            profile_path: Some(PathBuf::from(format!("/home/user/.config/{adapter_id}"))),
        },
        content: resolved_content("/library/Game.bin"),
        firmware: FirmwareReadiness::NotRequired,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness,
        preference: CandidatePreference::Undetermined,
    }
}

#[test]
fn strict_mame_blocker_replaces_false_ready_with_plain_attention_state() {
    let candidate = standalone_candidate_for("mame", LaunchReadiness::Ready);
    let mut plan = plan_with(vec![candidate]);
    plan.platform_id = Some("Arcade".into());
    plan.game_key = Some("blackbdb".into());
    block_mame_candidate(
        &mut plan,
        0,
        vec![LaunchBlocker::new(
            LaunchBlockerKind::MameDependencyBlocked,
            "MAME dependencies need attention: device i486 (Missing)",
        )],
    );

    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert_eq!(plan.summary.ready, 0);
    assert_eq!(plan.summary.blocked, 1);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Needs attention"));
    assert!(rendered_text_contains(
        &output,
        "MAME cannot launch this set yet."
    ));
    assert!(rendered_text_contains(&output, "device i486 (Missing)"));
}

#[test]
fn a_ready_standalone_beside_a_ready_retroarch_core_never_silently_picks_either() {
    // Both eligible, nothing distinguishes them: the planner left both
    // `Undetermined` with a multiple-eligible warning. The Play button must
    // ask the user to choose, not guess.
    let mut standalone = standalone_candidate_for("pcsx2", LaunchReadiness::ReadyWithWarnings);
    standalone.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "more than one eligible profile exists for this platform and none is remembered",
    ));
    let mut core = ready_candidate();
    core.readiness = LaunchReadiness::ReadyWithWarnings;
    core.preference = CandidatePreference::Undetermined;
    core.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "more than one eligible profile exists for this platform and none is remembered",
    ));

    let action = gamer_play_action(&plan_input(plan_with(vec![standalone, core])));
    assert!(
        matches!(
            action,
            GamerPlayAction::BlockedTyped(GamerBlocker {
                kind: GamerBlockerKind::MultipleChoices,
                ..
            })
        ),
        "a standalone/core tie must surface a choice, never an implicit launch"
    );
}

/// CALIBURN's finding on b59925da: "Check again" takes Dolphin out of the plan
/// until its search has ended, and the RetroArch core left over was started.
#[test]
fn retroarch_is_not_started_while_the_systems_own_emulator_is_looked_for() {
    let act = |candidates: Vec<LaunchCandidate>, running: bool, complete: bool| {
        let mut input = plan_input(plan_with(candidates));
        if let LaunchReadinessInput::Plan {
            own_search_running,
            standalone_scans_complete,
            ..
        } = &mut input
        {
            *own_search_running = running;
            *standalone_scans_complete = complete;
        }
        gamer_play_action(&input)
    };
    let blocked_as = |action: GamerPlayAction| match action {
        GamerPlayAction::BlockedTyped(blocker) => Some(blocker.kind),
        _ => None,
    };
    // Dolphin is being looked for; only the RetroArch core is in the plan.
    assert_eq!(
        blocked_as(act(vec![ready_candidate()], true, false)),
        Some(GamerBlockerKind::EmulatorNotChecked)
    );
    // Dolphin was found: the question, as before.
    let mut core = ready_candidate();
    core.preference = CandidatePreference::Undetermined;
    let mut other = ready_candidate();
    other.target = LaunchTarget::RetroArchCore {
        profile: retroarch_profile(),
        core_stem: "another_core".to_string(),
        platform_id: "PSX",
    };
    other.preference = CandidatePreference::Undetermined;
    assert_eq!(
        blocked_as(act(vec![core, other], false, true)),
        Some(GamerBlockerKind::MultipleChoices)
    );
    // The search failed: it is over, and RetroArch starts as before.
    assert!(matches!(
        act(vec![ready_candidate()], false, false),
        GamerPlayAction::Launch(_)
    ));
}

#[test]
fn a_blocked_standalone_beside_a_ready_retroarch_core_launches_the_retroarch_core() {
    // The standalone is the blocked one; the RetroArch core is the sole
    // clean, recommended candidate. This is exactly when falling back to
    // RetroArch is correct - and it must actually happen.
    let mut standalone = standalone_candidate_for("pcsx2", LaunchReadiness::Blocked);
    standalone.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "required firmware/BIOS is missing",
    ));
    let core = ready_candidate(); // Ready, SoleEligible, clean

    let action = gamer_play_action(&plan_input(plan_with(vec![standalone, core])));
    let GamerPlayAction::Launch(request) = action else {
        panic!("a blocked standalone must not stop the ready RetroArch core from launching");
    };
    assert!(matches!(
        request.as_ref(),
        TypedLaunchRequest::RetroArch(request, _)
            if request.expected_platform_id == "PSX"
                && request.selected_content_path == Path::new("/library/Game.bin")
    ));
}

#[test]
fn typed_launch_request_keeps_adapter_dispatch_typed_without_shell_text() {
    let action = gamer_play_action(&plan_input(plan_with(vec![ready_candidate()])));
    let GamerPlayAction::Launch(request) = action else {
        panic!("ready candidate must produce a typed launch request");
    };
    assert_eq!(request.adapter_name(), "RetroArch");
    let TypedLaunchRequest::RetroArch(request, _) = *request else {
        panic!("the request must remain a RetroArch typed request");
    };
    assert_eq!(
        request.selected_content_path,
        PathBuf::from("/library/Game.bin")
    );
}

// --- firmware-blocked candidate ----------------------------------------------

#[test]
fn firmware_blocked_candidate_shows_required_firmware_missing_and_blocked_status() {
    let mut candidate = ready_candidate();
    candidate.firmware = FirmwareReadiness::Missing;
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "required firmware is missing",
    ));

    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Blocked"));
    assert!(rendered_text_contains(&output, "Firmware missing"));
    assert!(rendered_text_contains(
        &output,
        "This emulator needs firmware before it can launch."
    ));
    assert!(rendered_text_contains(
        &output,
        "required firmware is missing"
    ));
}

// --- warnings render ----------------------------------------------------------

#[test]
fn warnings_render_their_detail_text() {
    let mut candidate = ready_candidate();
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "more than one eligible core exists",
    ));

    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Ready with warnings"));
    assert!(rendered_text_contains(
        &output,
        "more than one eligible core exists"
    ));
}

// --- profile/core name renders ------------------------------------------------

#[test]
fn profile_and_core_name_render() {
    let plan = plan_with(vec![ready_candidate()]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "mednafen_psx_hw"));
    assert!(rendered_text_contains(&output, "RetroArch"));
}

// --- preference label renders -------------------------------------------------

#[test]
fn every_preference_variant_has_its_own_label() {
    for (preference, label) in [
        (CandidatePreference::Remembered, "Remembered"),
        (CandidatePreference::SoleEligible, "Sole eligible"),
        (CandidatePreference::Undetermined, "Choice needed"),
    ] {
        let mut candidate = ready_candidate();
        candidate.preference = preference;
        let plan = plan_with(vec![candidate]);
        let output = render(&plan_input(plan));
        assert!(
            rendered_text_contains(&output, label),
            "expected label {label:?} for {preference:?}"
        );
    }
}

// --- archive outer path is never treated as runnable content ----------------

#[test]
fn unresolved_archive_content_never_shows_the_outer_archive_path_as_resolved() {
    let mut candidate = ready_candidate();
    candidate.content = unresolved_archive_content();
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::ContentNotResolved,
        "content is inside a container that has not been mounted, so no runnable path exists \
         yet",
    ));

    assert!(!candidate.content.has_runnable_path());
    assert_eq!(candidate.content.resolved_path, None);

    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Blocked"));
    assert!(rendered_text_contains(
        &output,
        "content is inside a container that has not been mounted"
    ));
}

// --- section heading -----------------------------------------------------------

#[test]
fn section_heading_and_subtitle_render() {
    let output = render(&LaunchReadinessInput::EvidenceNotLoaded);
    assert!(rendered_text_contains(&output, "Launch readiness"));
    assert!(rendered_text_contains(
        &output,
        "Ways this game can be played."
    ));
}

#[test]
fn launch_recipe_uses_the_shared_candidate_and_plain_language() {
    let output = render(&plan_input(plan_with(vec![ready_candidate()])));
    assert!(rendered_text_contains(&output, "Launch recipe"));
    assert!(rendered_text_contains(&output, "System"));
    assert!(rendered_text_contains(&output, "PSX"));
    assert!(rendered_text_contains(&output, "Game file"));
    assert!(rendered_text_contains(&output, "/library/Game.bin"));
    assert!(rendered_text_contains(
        &output,
        "Final command resolved at launch"
    ));
    assert!(rendered_text_contains(
        &output,
        "Preview only. EmuWiz rechecks this command immediately before launch."
    ));
}

#[test]
fn launch_recipe_keeps_unresolved_content_blocked_and_explains_why() {
    let mut candidate = ready_candidate();
    candidate.content = unresolved_archive_content();
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::ContentNotResolved,
        "content is inside a container that has not been mounted, so no runnable path exists yet",
    ));
    let output = render(&plan_input(plan_with(vec![candidate])));
    assert!(rendered_text_contains(
        &output,
        "No runnable game file has been resolved"
    ));
    assert!(rendered_text_contains(&output, "Why"));
    assert!(rendered_text_contains(&output, "Blocked"));
}

// --- Launch RetroArch button eligibility ------------------------------------

#[test]
fn strict_native_ready_candidate_shows_launch_retroarch_button() {
    let plan = plan_with(vec![ready_candidate()]);
    let output = render(&plan_input(plan));
    assert!(rendered_text_contains(&output, "Launch RetroArch"));
    assert!(rendered_text_contains(&output, "Play"));
}

#[test]
fn ready_with_warnings_candidate_has_no_launch_button() {
    let mut candidate = ready_candidate();
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "more than one eligible core exists",
    ));
    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

#[test]
fn blocked_candidate_has_no_launch_button() {
    let mut candidate = ready_candidate();
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "required firmware is missing",
    ));
    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

#[test]
fn flatpak_profile_candidate_has_no_launch_button() {
    let mut candidate = ready_candidate();
    candidate.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        },
        core_stem: "mednafen_psx_hw".to_string(),
        platform_id: "PSX",
    };
    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

#[test]
fn appimage_profile_candidate_needs_an_exact_executable_binding() {
    let mut candidate = ready_candidate();
    candidate.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::AppImage,
            scope: ProfileScope::User,
        },
        core_stem: "mednafen_psx_hw".to_string(),
        platform_id: "PSX",
    };
    let plan = plan_with(vec![candidate]);
    let candidate = &plan.candidates[0];
    assert!(retroarch_launch_request(&plan, candidate, None).is_none());
    let context = RetroArchLaunchContext {
        appimage_executables: vec![(
            ProfileRef {
                profile_kind: ProfileKind::AppImage,
                scope: ProfileScope::User,
            },
            PathBuf::from("/Applications/RetroArch.AppImage"),
        )],
        environment: {
            let mut environment = multidisc::environment(&[]);
            environment.profiles[0].profile_kind = ProfileKind::AppImage;
            environment
        },
        multidisc: None,
        flatpak_save_grants: Default::default(),
    };
    let request = retroarch_launch_request(&plan, candidate, Some(&context))
        .expect("one exact verified AppImage binding enables this RetroArch request");
    assert_eq!(
        request.expected_appimage_executable,
        Some(PathBuf::from("/Applications/RetroArch.AppImage"))
    );
}

/// A genuine-Nestopia launch plan for each of a headered and a headerless
/// copy of one NES game, in `dir`, and the RetroArch context that finds the
/// genuine core.
fn nestopia_fixture(dir: &Path) -> (RetroArchLaunchContext, LaunchPlan, LaunchPlan) {
    use archivefs_core::emulator_environment::EncodedPath;
    let core = dir.join("nestopia_libretro.so");
    std::fs::write(&core, b"stub").unwrap();
    let mut header = b"NES\x1a\x02\x01\x02\x08".to_vec();
    header.resize(16, 0);
    header.extend_from_slice(&[0xa5; 64]);
    let headered = dir.join("Game (headered).nes");
    std::fs::write(&headered, &header).unwrap();
    let headerless = dir.join("Game (headerless).unh");
    std::fs::write(&headerless, [0x78u8; 80]).unwrap();
    let context = RetroArchLaunchContext {
        appimage_executables: Vec::new(),
        environment: {
            let mut environment = multidisc::environment(&[]);
            environment.profiles[0].cores[0].core_stem = "nestopia".to_string();
            environment.profiles[0].cores[0].full_path = EncodedPath::from_path(&core);
            environment
        },
        multidisc: None,
        flatpak_save_grants: Default::default(),
    };
    let plan_for = |content: &Path| {
        let mut candidate = ready_candidate();
        candidate.target = LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "nestopia".to_string(),
            platform_id: "NES",
        };
        candidate.content = resolved_content(content.to_str().unwrap());
        let mut plan = plan_with(vec![candidate]);
        plan.platform_id = Some("NES".to_string());
        plan.game_key = Some("NES-fixture".to_string());
        plan
    };
    (context, plan_for(&headered), plan_for(&headerless))
}

/// The genuine Nestopia opens a game and closes it again without showing it
/// when the NES dump has no cartridge header, yet the card read Ready to play
/// (owner decision 2026-12-06). On a background thread (the only kind that
/// opens a game file) the request is refused with the reason, Mesen is named,
/// and a headered copy of the same game stays Ready.
#[test]
fn a_headerless_nes_dump_with_the_genuine_nestopia_is_not_ready_and_mesen_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let (context, headered, headerless) = nestopia_fixture(dir.path());
    allow_file_reads_on_this_thread();
    assert!(
        retroarch_launch_request_checked(&headered, &headered.candidates[0], Some(&context))
            .is_ok(),
        "a headered NES game is still Ready with the genuine Nestopia"
    );
    let refusal =
        retroarch_launch_request_checked(&headerless, &headerless.candidates[0], Some(&context))
            .expect_err("a headerless dump cannot start in the genuine Nestopia");
    assert_eq!(refusal, RetroArchRequestRefusal::NesHeaderRequired);
    assert!(!refusal.installation_problem());
    let message = refusal.message();
    assert!(message.contains("no cartridge header"), "{message}");
    assert!(message.contains("Mesen"), "{message}");
}

/// The UI thread builds launch requests every frame and must never open a
/// game file or archive (it may sit on a remote mount): there the answer is
/// only what the background check found, and a game nobody has checked is
/// not refused. The background answer then reaches the UI thread's builds.
#[test]
fn the_ui_thread_builds_the_nes_request_without_opening_the_game() {
    let dir = tempfile::tempdir().unwrap();
    let (context, _headered, headerless) = nestopia_fixture(dir.path());
    let ask = |plan: &LaunchPlan, context: &RetroArchLaunchContext| {
        retroarch_launch_request_checked(plan, &plan.candidates[0], Some(context))
    };
    // This (test) thread is not a worker: the headerless file is not opened,
    // so nothing is known and nothing is refused.
    assert!(ask(&headerless, &context).is_ok());
    // A background worker opens it and refuses it...
    let worker = {
        let (plan, context) = (headerless.clone(), context.clone());
        crate::gui_v2::backend::spawn_worker(move || ask(&plan, &context))
    };
    assert_eq!(
        worker
            .join()
            .unwrap()
            .expect_err("the worker reads the game"),
        RetroArchRequestRefusal::NesHeaderRequired
    );
    // ...and from then on the UI thread sees that answer, still without
    // opening anything: the file can be gone and the answer stands.
    std::fs::remove_file(dir.path().join("Game (headerless).unh")).unwrap();
    assert_eq!(
        ask(&headerless, &context).expect_err("the worker's answer is read"),
        RetroArchRequestRefusal::NesHeaderRequired
    );
}

#[test]
fn standalone_candidate_has_no_launch_button() {
    let mut candidate = ready_candidate();
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "default".to_string(),
        profile_path: None,
    };
    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

#[test]
fn mounted_archive_content_candidate_has_no_launch_button() {
    let mut candidate = ready_candidate();
    candidate.content = unresolved_archive_content();
    let plan = plan_with(vec![candidate]);
    let output = render(&plan_input(plan));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

// --- request facts sent to core ----------------------------------------------

#[test]
fn eligible_candidate_yields_the_exact_expected_retroarch_launch_request_facts() {
    let plan = plan_with(vec![ready_candidate()]);
    let candidate = &plan.candidates[0];
    let request = retroarch_launch_request(&plan, candidate, None)
        .expect("this candidate is Phase-1 eligible");

    assert_eq!(
        request.selected_content_path,
        PathBuf::from("/library/Game.bin")
    );
    assert_eq!(request.expected_platform_id, "PSX");
    assert_eq!(request.expected_game_key, "SLUS-00001");
    assert_eq!(request.profile, retroarch_profile());
    assert_eq!(request.core_stem, "mednafen_psx_hw");
}

fn warned_retroarch_candidate(
    firmware: FirmwareReadiness,
    kinds: &[archivefs_core::launch::LaunchWarningKind],
    blocked: bool,
) -> LaunchCandidate {
    let mut candidate = ready_candidate();
    candidate.firmware = firmware;
    candidate.warnings = kinds
        .iter()
        .map(|kind| archivefs_core::launch::LaunchWarning::new(*kind, "fixture warning"))
        .collect();
    candidate.readiness = if blocked {
        candidate.blockers = vec![archivefs_core::launch::LaunchBlocker::new(
            archivefs_core::launch::LaunchBlockerKind::RequiredFirmwareMissing,
            "required firmware/BIOS is missing",
        )];
        LaunchReadiness::Blocked
    } else if kinds.is_empty() {
        LaunchReadiness::Ready
    } else {
        LaunchReadiness::ReadyWithWarnings
    };
    candidate
}

/// Policy B (owner-approved): only the unverified-firmware warning keeps
/// RetroArch Play; the gate is equivalent across firmware outcomes x warnings.
#[test]
fn only_the_allow_listed_unverified_firmware_warning_keeps_retroarch_play() {
    use archivefs_core::launch::LaunchWarningKind as K;
    let plan = plan_with(vec![ready_candidate()]);
    let unverified = [K::FirmwarePresentUnverified];
    // (firmware, warnings, blocked, Play expected)
    let cases: Vec<(FirmwareReadiness, Vec<K>, bool, bool)> = vec![
        (FirmwareReadiness::Verified, vec![], false, true),
        (FirmwareReadiness::NotRequired, vec![], false, true),
        (FirmwareReadiness::Unknown, vec![], false, true), // unchanged legacy behaviour
        (
            FirmwareReadiness::PresentUnverified,
            unverified.to_vec(),
            false,
            true,
        ),
        (FirmwareReadiness::Missing, vec![], true, false),
        // Missing can never launch, even if a stray allow-listed warning rides along.
        (FirmwareReadiness::Missing, unverified.to_vec(), true, false),
        // A warning from an unverified state with a different firmware state is not trusted.
        (
            FirmwareReadiness::Unknown,
            unverified.to_vec(),
            false,
            false,
        ),
        (
            FirmwareReadiness::Verified,
            unverified.to_vec(),
            false,
            false,
        ),
        (
            FirmwareReadiness::NotRequired,
            unverified.to_vec(),
            false,
            false,
        ),
        // Any additional warning kind withdraws Play.
        (
            FirmwareReadiness::PresentUnverified,
            vec![K::FirmwarePresentUnverified, K::MultipleEligibleProfiles],
            false,
            false,
        ),
        (
            FirmwareReadiness::PresentUnverified,
            vec![
                K::FirmwarePresentUnverified,
                K::PreferredLaunchChoiceUnavailable,
            ],
            false,
            false,
        ),
        (
            FirmwareReadiness::PresentUnverified,
            vec![K::FirmwarePresentUnverified, K::OptionalFirmwareMissing],
            false,
            false,
        ),
        (
            FirmwareReadiness::NotRequired,
            vec![K::OptionalFirmwareMissing],
            false,
            false,
        ),
        (
            FirmwareReadiness::NotRequired,
            vec![K::MultipleEligibleProfiles],
            false,
            false,
        ),
    ];
    for (firmware, kinds, blocked, expected) in cases {
        let candidate = warned_retroarch_candidate(firmware, &kinds, blocked);
        assert_eq!(
            retroarch_launch_request(&plan, &candidate, None).is_some(),
            expected,
            "{firmware:?} {kinds:?} blocked={blocked}"
        );
        assert_eq!(candidate.retroarch_play_eligible(), expected);
    }
    // A blocker on an otherwise allow-listed candidate still refuses, and a
    // Ready-labelled candidate that carries the warning is not trusted either.
    let mut with_blocker =
        warned_retroarch_candidate(FirmwareReadiness::PresentUnverified, &unverified, false);
    with_blocker.blockers = vec![archivefs_core::launch::LaunchBlocker::new(
        archivefs_core::launch::LaunchBlockerKind::AmbiguousCore,
        "ambiguous",
    )];
    assert!(retroarch_launch_request(&plan, &with_blocker, None).is_none());
    let mut ready_labelled =
        warned_retroarch_candidate(FirmwareReadiness::PresentUnverified, &unverified, false);
    ready_labelled.readiness = LaunchReadiness::Ready;
    assert!(retroarch_launch_request(&plan, &ready_labelled, None).is_none());
}

#[test]
fn unverified_firmware_candidate_gets_gamer_play_and_shows_the_warning() {
    use archivefs_core::launch::LaunchWarningKind as K;
    let mut candidate = warned_retroarch_candidate(
        FirmwareReadiness::PresentUnverified,
        &[K::FirmwarePresentUnverified],
        false,
    );
    candidate.warnings[0].detail =
        "Nothing needs doing: the system files are there. EmuWiz has not checked their contents, so if a game does not start, one of them may be the wrong version: kick34005.A500.".into();
    let plan = plan_with(vec![candidate]);
    let input = plan_input(plan);
    assert!(matches!(
        gamer_play_action(&input),
        GamerPlayAction::Launch(_)
    ));
    let output = render(&input);
    assert!(rendered_text_contains(
        &output,
        "Nothing needs doing: the system files are there."
    ));
    assert!(rendered_text_contains(&output, "kick34005.A500"));
}

#[test]
fn unverified_firmware_with_another_warning_kind_has_no_gamer_play() {
    use archivefs_core::launch::LaunchWarningKind as K;
    let candidate = warned_retroarch_candidate(
        FirmwareReadiness::PresentUnverified,
        &[K::FirmwarePresentUnverified, K::MultipleEligibleProfiles],
        false,
    );
    let input = plan_input(plan_with(vec![candidate]));
    assert!(matches!(
        gamer_play_action(&input),
        GamerPlayAction::BlockedTyped(_)
    ));
}

#[test]
fn ineligible_candidates_never_yield_a_launch_request() {
    let plan = plan_with(vec![ready_candidate()]);

    let mut ready_with_warnings = ready_candidate();
    ready_with_warnings.readiness = LaunchReadiness::ReadyWithWarnings;
    assert!(retroarch_launch_request(&plan, &ready_with_warnings, None).is_none());

    let mut mounted = ready_candidate();
    mounted.content = unresolved_archive_content();
    assert!(retroarch_launch_request(&plan, &mounted, None).is_none());

    let mut flatpak = ready_candidate();
    flatpak.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        },
        core_stem: "mednafen_psx_hw".to_string(),
        platform_id: "PSX",
    };
    assert!(retroarch_launch_request(&plan, &flatpak, None).is_none());
}

// --- Flatpak RetroArch: plain Play is offered, every refusal is named ---------

const FLATPAK_DATA: &str = "/home/player/.var/app/org.libretro.RetroArch";

/// An installed user-scope Flatpak RetroArch as discovery reports one. The
/// `flatpak` program is this test binary: a real file, so its identity can be
/// bound, and never this machine's own `flatpak`.
fn flatpak_environment() -> RetroArchEnvironmentReport {
    use archivefs_core::emulator_environment::EncodedPath;
    let mut environment = multidisc::environment(&["bin"]);
    let profile = &mut environment.profiles[0];
    profile.profile_kind = ProfileKind::Flatpak;
    profile.evidence.executables.clear();
    profile.evidence.flatpak_metadata_found = true;
    profile.evidence.flatpak_program =
        Some(EncodedPath::from_path(&std::env::current_exe().unwrap()));
    profile.config_directory.path =
        EncodedPath::from_path(&PathBuf::from(format!("{FLATPAK_DATA}/config/retroarch")));
    profile.config_file.path = EncodedPath::from_path(&PathBuf::from(format!(
        "{FLATPAK_DATA}/config/retroarch/retroarch.cfg"
    )));
    profile.cores[0].full_path = EncodedPath::from_path(&PathBuf::from(format!(
        "{FLATPAK_DATA}/config/retroarch/cores/mednafen_psx_hw_libretro.so"
    )));
    environment
}

fn flatpak_candidate(content: &str) -> LaunchCandidate {
    let mut candidate = ready_candidate();
    candidate.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        },
        core_stem: "mednafen_psx_hw".to_string(),
        platform_id: "PSX",
    };
    candidate.content = resolved_content(content);
    candidate
}

#[test]
fn flatpak_candidate_gets_a_plain_play_request_bound_to_the_flatpak_program() {
    let flatpak = std::env::current_exe().unwrap();
    let candidate = flatpak_candidate("/library/PlayStation/Game.bin");
    let plan = plan_with(vec![candidate.clone()]);
    let context = retroarch_launch_context(&flatpak_environment());

    let request = retroarch_launch_request_unexplained(&plan, &candidate, Some(&context))
        .unwrap_or_else(|refusal| panic!("{}", refusal.message()));
    assert_eq!(request.profile.profile_kind, ProfileKind::Flatpak);
    assert_eq!(request.expected_appimage_executable, None);
    assert_eq!(
        request.expected_executable_binding.as_ref().unwrap().path,
        flatpak
    );
    assert_eq!(
        request.expected_configuration_file,
        Some(PathBuf::from(format!(
            "{FLATPAK_DATA}/config/retroarch/retroarch.cfg"
        )))
    );
    // No cheat is saved for this game, so it is a plain Play.
    assert!(!library_cheats::has_cheats(&request));

    // Until where this RetroArch keeps saves is known (found off the GUI
    // thread), no command is shown as fact, and the preview says why.
    assert!(
        launch_command_preview(
            &plan,
            &candidate,
            Some(&context),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .is_none()
    );
    assert!(
        flatpak_preview_note(&candidate, Some(&context))
            .is_some_and(|note| note.starts_with("Checking where this RetroArch keeps saves"))
    );
    // Once known (saves are not kept beside the game), preview shows the
    // command Play starts: `flatpak run`, the game's own folder read-only,
    // and RetroArch's arguments.
    let context = context.with_flatpak_save_grants(
        crate::emulator_setup::flatpak_save_grants::Snapshot::known(
            [("mednafen_psx_hw".to_string(), Ok(Vec::new()))].into(),
        ),
    );
    assert_eq!(flatpak_preview_note(&candidate, Some(&context)), None);
    let spec = launch_command_preview(
        &plan,
        &candidate,
        Some(&context),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect("a Flatpak RetroArch candidate previews a command");
    assert_eq!(spec.executable, flatpak);
    let arguments: Vec<_> = spec
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        arguments,
        [
            "run".to_string(),
            "--filesystem=/library/PlayStation:ro".to_string(),
            "org.libretro.RetroArch".to_string(),
            "-L".to_string(),
            format!("{FLATPAK_DATA}/config/retroarch/cores/mednafen_psx_hw_libretro.so"),
            "/library/PlayStation/Game.bin".to_string(),
        ]
    );
}

/// The preview shows exactly what Play grants a Flatpak RetroArch whose
/// settings keep saves beside the game: the game's folder read-write, found
/// by the same core function Play's preflight uses (never on the GUI thread
/// in Blue; here the answer is handed over as the worker would).
#[test]
fn flatpak_preview_and_play_agree_when_saves_are_kept_beside_the_game() {
    use archivefs_core::emulator_environment::EncodedPath;
    use archivefs_core::launch::installation::Access;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("home/.var/app/org.libretro.RetroArch");
    let config = data.join("config/retroarch");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("retroarch.cfg"),
        "savefiles_in_content_dir = \"true\"\n",
    )
    .unwrap();
    let games = root.path().join("games");
    std::fs::create_dir_all(&games).unwrap();
    let game = games.join("Game.bin");
    std::fs::write(&game, b"game").unwrap();
    let mut environment = flatpak_environment();
    let profile = &mut environment.profiles[0];
    profile.config_directory.path = EncodedPath::from_path(&config);
    profile.config_file.path = EncodedPath::from_path(&config.join("retroarch.cfg"));
    profile.cores[0].full_path =
        EncodedPath::from_path(&config.join("cores/mednafen_psx_hw_libretro.so"));
    let candidate = flatpak_candidate(game.to_str().unwrap());
    let plan = plan_with(vec![candidate.clone()]);
    // What Play's preflight computes for this launch.
    let play = archivefs_core::launch::execution::flatpak_play_save_grants(
        &environment.profiles[0],
        "mednafen_psx_hw",
        "PSX",
        &game,
    )
    .unwrap();
    assert_eq!(play.len(), 1);
    assert_eq!(play[0].path, games);
    assert_eq!(play[0].access, Access::ReadWrite);
    let context = retroarch_launch_context(&environment).with_flatpak_save_grants(
        crate::emulator_setup::flatpak_save_grants::Snapshot::known(
            [("mednafen_psx_hw".to_string(), Ok(play.clone()))].into(),
        ),
    );
    let spec = launch_command_preview(
        &plan,
        &candidate,
        Some(&context),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect("a known answer previews the command");
    let arguments: Vec<_> = spec
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let folder = format!("--filesystem={}", games.display());
    assert!(arguments.contains(&folder), "{arguments:?}");
    assert!(
        !arguments.contains(&format!("{folder}:ro")),
        "the folder is not also shown read-only: {arguments:?}"
    );
    // The command Play builds from the same grants is the one previewed.
    let identity = preview_identity(&plan);
    let planned = archivefs_core::launch::build_retroarch_command_plan_with_grants(
        &identity,
        &candidate,
        &environment,
        &play,
    )
    .command
    .unwrap();
    assert_eq!(planned.arguments, spec.arguments);
    // A refusal Play would give is said, and no command is shown as fact.
    let refused = retroarch_launch_context(&environment).with_flatpak_save_grants(
        crate::emulator_setup::flatpak_save_grants::Snapshot::known(
            [(
                "mednafen_psx_hw".to_string(),
                Err("they would be lost".to_string()),
            )]
            .into(),
        ),
    );
    assert!(
        launch_command_preview(
            &plan,
            &candidate,
            Some(&refused),
            None,
            None,
            None,
            None,
            None,
            None,
            None
        )
        .is_none()
    );
    assert_eq!(
        flatpak_preview_note(&candidate, Some(&refused)).as_deref(),
        Some("Play would refuse: they would be lost")
    );
}

#[test]
fn flatpak_candidate_that_cannot_start_is_refused_with_its_reason() {
    let candidate = flatpak_candidate("/library/PlayStation/Game.bin");
    let plan = plan_with(vec![candidate.clone()]);
    let refusal = |environment: &RetroArchEnvironmentReport, candidate: &LaunchCandidate| {
        let context = retroarch_launch_context(environment);
        let Err(refusal) = retroarch_launch_request_unexplained(&plan, candidate, Some(&context))
        else {
            panic!("Play must be withheld");
        };
        // An installation problem: the card says Needs attention, not Ready.
        assert!(refusal.installation_problem());
        let message = refusal.message();
        assert!(
            message.starts_with("The Flatpak RetroArch can't start this game: "),
            "{message}"
        );
        assert!(
            message.ends_with("Nothing was started or changed.")
                && message.contains("does not switch to another RetroArch")
                && message.contains("choose it in Emulator Setup"),
            "{message}"
        );
        message
    };

    // Installed, but no `flatpak` program on PATH. A launcher script listed
    // as evidence is never what gets started.
    let mut no_program = flatpak_environment();
    no_program.profiles[0].evidence.flatpak_program = None;
    no_program.profiles[0].evidence.executables = vec![
        archivefs_core::emulator_environment::EncodedPath::from_path(
            &std::env::current_exe().unwrap(),
        ),
    ];
    assert!(refusal(&no_program, &candidate).contains("no `flatpak` program was found on PATH"));

    // A game sitting directly in a broad location would expose all of it.
    let broad = flatpak_candidate("/mnt/Game.bin");
    assert!(refusal(&flatpak_environment(), &broad).contains("broad host location"));

    // Without a RetroArch scan there is nothing to decide from: no request.
    assert!(retroarch_launch_request(&plan, &candidate, None).is_none());
}

// --- Starting disables a duplicate click -------------------------------------

#[test]
fn starting_stage_shows_a_starting_label_and_no_active_launch_button() {
    let plan = plan_with(vec![ready_candidate()]);
    let candidate = &plan.candidates[0];
    let request = retroarch_launch_request(&plan, candidate, None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let (_sender, receiver) = mpsc::channel();
    let mut state = RetroArchLaunchState {
        tracked: Some((key, RetroArchLaunchStage::Starting { receiver })),
        ..Default::default()
    };

    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(&output, "Starting RetroArch…"));
    assert!(!rendered_text_contains(&output, "Launch RetroArch"));
}

// --- Running shows PID --------------------------------------------------------

#[test]
fn running_stage_shows_running_status_and_pid() {
    let plan = plan_with(vec![ready_candidate()]);
    let candidate = &plan.candidates[0];
    let request = retroarch_launch_request(&plan, candidate, None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let process = spawn_test_process("/bin/sleep", &["1"]);
    let pid = process.pid;
    let mut state = RetroArchLaunchState {
        tracked: Some((key, RetroArchLaunchStage::running(process))),
        ..Default::default()
    };

    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(&output, "RetroArch running"));
    assert!(rendered_text_contains(&output, &pid.to_string()));
    assert!(rendered_text_contains(&output, "Stop RetroArch"));
    assert!(!rendered_text_contains(&output, "Kill"));
}

// --- process exit ---------------------------------------------------------

#[test]
fn clean_process_exit_enters_exited_and_shows_a_clean_exit_message() {
    let plan = plan_with(vec![ready_candidate()]);
    let candidate = &plan.candidates[0];
    let request = retroarch_launch_request(&plan, candidate, None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let mut process = spawn_test_process("/bin/true", &[]);
    wait_until_exited(&mut process);
    let mut state = RetroArchLaunchState {
        tracked: Some((
            key,
            RetroArchLaunchStage::exited(process, Default::default()),
        )),
        ..Default::default()
    };

    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(&output, "RetroArch exited"));
    assert!(rendered_text_contains(&output, "closed normally"));
    assert!(!rendered_text_contains(&output, "Launch failed"));
    // A relaunch is a fresh explicit click, never automatic - the button
    // must still be present (and enabled) after a clean exit.
    assert!(rendered_text_contains(&output, "Launch RetroArch"));
}

#[test]
fn non_zero_exit_shows_bounded_stderr_behind_technical_details() {
    let plan = plan_with(vec![ready_candidate()]);
    let candidate = &plan.candidates[0];
    let request = retroarch_launch_request(&plan, candidate, None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let mut process = spawn_test_process(
        "/bin/sh",
        &["-c", "echo launch-failure-marker-9f31 >&2; exit 3"],
    );
    wait_until_exited(&mut process);
    let mut state = RetroArchLaunchState {
        tracked: Some((
            key,
            RetroArchLaunchStage::exited(process, Default::default()),
        )),
        ..Default::default()
    };

    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(
        &output,
        "RetroArch exited unexpectedly"
    ));
    assert!(rendered_text_contains(&output, "Technical details"));
    // Collapsed by default - the raw stderr must not be visible until the
    // user expands the disclosure (matches
    // `ui::components::technical_details_hides_its_body_until_expanded`).
    assert!(!rendered_text_contains(
        &output,
        "launch-failure-marker-9f31"
    ));
}

// --- preflight/spawn error --------------------------------------------------

#[test]
fn preflight_failure_enters_failed_with_a_gamer_facing_message_never_no_emulator_installed() {
    // A content path that cannot possibly exist forces preflight to reject
    // the request (`ContentNotFound`) - this exercises the real
    // `RetroArchLaunchState::start` worker end-to-end, not a hand-built
    // `Failed` stage. The candidate (not just the request afterwards) must
    // carry this path, so the key the render call re-derives from `plan`
    // matches the key `state.start` tracked it under.
    let mut candidate = ready_candidate();
    candidate.content = resolved_content("/nonexistent/launch-readiness-test-fixture-9f31.bin");
    let plan = plan_with(vec![candidate]);
    let request = retroarch_launch_request(&plan, &plan.candidates[0], None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);

    let mut state = RetroArchLaunchState::default();
    state.start(request, None);
    wait_until_not_starting(&mut state);
    assert!(matches!(
        state.tracked,
        Some((ref tracked_key, RetroArchLaunchStage::Failed { .. })) if *tracked_key == key
    ));

    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(&output, "Launch failed"));
    assert!(rendered_text_contains(
        &output,
        "This game's file is no longer available where it was last seen."
    ));
    assert!(!rendered_text_contains(&output, "no emulator installed"));
    assert!(!rendered_text_contains(&output, "No emulator installed"));
    assert!(rendered_text_contains(&output, "Technical details"));
}

// --- stale selection handling -------------------------------------------------

#[test]
fn changing_selected_candidate_never_shows_another_selections_running_process_as_its_own() {
    let mut other_candidate = ready_candidate();
    other_candidate.content = resolved_content("/library/OtherGame.bin");
    let other_plan = plan_with(vec![other_candidate]);
    let other_request =
        retroarch_launch_request(&other_plan, &other_plan.candidates[0], None).unwrap();
    let other_key = RetroArchLaunchKey::from_request(&other_request);
    let process = spawn_test_process("/bin/sleep", &["1"]);
    let mut state = RetroArchLaunchState {
        tracked: Some((other_key, RetroArchLaunchStage::running(process))),
        ..Default::default()
    };

    // A different candidate (a different game's content path) is rendered
    // while that other tracker is still Running.
    let plan = plan_with(vec![ready_candidate()]);
    let output = render_with_state(&plan_input(plan), &mut state);

    assert!(
        !rendered_text_contains(&output, "RetroArch running"),
        "a different selection must never display another selection's running process"
    );
    assert!(
        rendered_text_contains(&output, "Launch RetroArch"),
        "the newly displayed, untracked candidate must show its own idle Launch button"
    );
    // The other selection's process is still tracked, not dropped/killed -
    // it keeps getting reaped safely in the background.
    assert!(state.tracked.is_some());
}

// --- repeat launch / one launch at a time --------------------------------------

pub(super) fn request_for(path: &str) -> RetroArchLaunchRequest {
    let mut candidate = ready_candidate();
    candidate.content = resolved_content(path);
    let plan = plan_with(vec![candidate]);
    retroarch_launch_request(&plan, &plan.candidates[0], None).unwrap()
}

#[test]
fn a_second_game_cannot_start_while_another_retroarch_is_running() {
    let running_request = request_for("/library/RunningGame.bin");
    let running_key = RetroArchLaunchKey::from_request(&running_request);
    let process = spawn_test_process("/bin/sleep", &["2"]);
    let pid = process.pid;
    let mut state = RetroArchLaunchState {
        tracked: Some((running_key.clone(), RetroArchLaunchStage::running(process))),
        ..Default::default()
    };

    state.start(request_for("/nonexistent/second-game-9f31.bin"), None);
    std::thread::sleep(Duration::from_millis(50));
    state.poll();

    match &state.tracked {
        Some((key, RetroArchLaunchStage::Running { process, .. })) => {
            assert_eq!(*key, running_key, "the running launch must stay tracked");
            assert_eq!(process.pid, pid, "the tracked handle must not be replaced");
        }
        _ => panic!("a second launch replaced the running launch's tracking"),
    }
}

#[test]
fn a_second_game_cannot_start_while_another_launch_is_starting() {
    let first = request_for("/library/First.bin");
    let first_key = RetroArchLaunchKey::from_request(&first);
    let (sender, receiver) = mpsc::channel();
    let mut state = RetroArchLaunchState {
        tracked: Some((
            first_key.clone(),
            RetroArchLaunchStage::Starting { receiver },
        )),
        ..Default::default()
    };

    state.start(request_for("/nonexistent/second-game-9f31.bin"), None);
    state.start_with_cheats(request_for("/nonexistent/third-game-9f31.bin"));

    assert!(
        matches!(
            &state.tracked,
            Some((key, RetroArchLaunchStage::Starting { .. })) if *key == first_key
        ),
        "the in-flight launch must stay tracked"
    );
    drop(sender);
}

#[test]
fn another_games_running_launch_disables_play_and_explains_why() {
    let running_request = request_for("/library/RunningGame.bin");
    let running_key = RetroArchLaunchKey::from_request(&running_request);
    let process = spawn_test_process("/bin/sleep", &["1"]);
    let mut state = RetroArchLaunchState {
        tracked: Some((running_key, RetroArchLaunchStage::running(process))),
        ..Default::default()
    };
    assert!(state.blocked_by_other_launch(&request_for("/library/OtherGame.bin")));
    assert!(!state.blocked_by_other_launch(&running_request));

    let plan = plan_with(vec![ready_candidate()]);
    let output = render_with_state(&plan_input(plan), &mut state);
    assert!(rendered_text_contains(
        &output,
        "RetroArch is already running for another game"
    ));
}

#[test]
fn relaunch_is_allowed_after_clean_exit_non_zero_exit_and_failure() {
    let request = request_for("/nonexistent/relaunch-fixture-9f31.bin");
    let key = RetroArchLaunchKey::from_request(&request);

    for (name, executable, arguments) in [
        ("clean exit", "/bin/true", vec![]),
        ("non-zero exit", "/bin/sh", vec!["-c", "exit 3"]),
    ] {
        let mut process = spawn_test_process(executable, &arguments);
        wait_until_exited(&mut process);
        let mut state = RetroArchLaunchState {
            tracked: Some((
                key.clone(),
                RetroArchLaunchStage::exited(process, Default::default()),
            )),
            ..Default::default()
        };
        assert!(!state.is_active(), "{name}: an exited launch is not active");
        assert!(!state.blocked_by_other_launch(&request), "{name}");
        state.start(request.clone(), None);
        assert!(
            matches!(
                &state.tracked,
                Some((k, RetroArchLaunchStage::Starting { .. })) if *k == key
            ),
            "{name}: relaunch must replace the exited launch"
        );
        wait_until_not_starting(&mut state);
        assert!(
            matches!(
                &state.tracked,
                Some((_, RetroArchLaunchStage::Failed { .. }))
            ),
            "{name}: the fresh preflight must run again (missing content fails it)"
        );
        // And a Failed launch can be relaunched again.
        assert!(!state.is_active() && !state.blocked_by_other_launch(&request));
        state.start(request.clone(), None);
        assert!(matches!(
            &state.tracked,
            Some((_, RetroArchLaunchStage::Starting { .. }))
        ));
        wait_until_not_starting(&mut state);
        assert!(matches!(
            &state.tracked,
            Some((_, RetroArchLaunchStage::Failed { .. }))
        ));
    }
}

// --- no shell command construction, no kill/stop action ----------------------

#[test]
fn show_launch_readiness_panel_takes_no_command_or_process_handle_parameter() {
    // Locks the exact signature: the only inputs are the already-built
    // plan/prerequisite `LaunchReadinessInput` and this module's own launch
    // tracker - never a command string, argv, or `std::process` type. If a
    // future change widened this signature to accept one, this line would
    // fail to compile.
    #[allow(clippy::type_complexity)]
    fn assert_signature(
        _: fn(
            &mut egui::Ui,
            &LaunchReadinessInput,
            &mut RetroArchLaunchState,
            &mut DolphinLaunchState,
            &mut Pcsx2LaunchState,
            &mut StandaloneLaunchState,
            &mut AmigaWHDLoadLaunchState,
            &launch_choice::LaunchChoiceState,
        ) -> Option<LaunchReadinessPageAction>,
    ) {
    }
    assert_signature(show_launch_readiness_panel);
}

// ---------------------------------------------------------------------------
// Launch Dolphin fixtures
// ---------------------------------------------------------------------------

struct DolphinFixture {
    root: PathBuf,
}

impl DolphinFixture {
    fn new(label: &str) -> Self {
        let sequence = NEXT_DOLPHIN_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "archivefs-gui-dolphin-launch-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for DolphinFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A structurally valid, minimal Dolphin disc header - the only bytes
/// `inspect_catalogued_game_identity` ever reads for a direct ISO.
fn gamecube_iso_bytes(game_id: &[u8; 6]) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x20];
    bytes[..6].copy_from_slice(game_id);
    bytes[6] = 1;
    bytes[0x1c..0x20].copy_from_slice(&[0xc2, 0x33, 0x9f, 0x3d]);
    bytes
}

fn base_dolphin_roots(fixture: &DolphinFixture) -> DolphinLocalDiscoveryRoots {
    DolphinLocalDiscoveryRoots {
        home: fixture.path("home"),
        xdg_config_home: fixture.path("config"),
        xdg_data_home: fixture.path("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: BTreeMap::new(),
        appimage_directory: None,
        dolphin_emu_userpath_override: None,
        path_override: Some(Vec::new()),
        follow_choice: false,
    }
}

fn empty_dolphin_roots() -> DolphinLocalDiscoveryRoots {
    DolphinLocalDiscoveryRoots {
        home: PathBuf::from("/nonexistent-dolphin-launch-readiness-home"),
        xdg_config_home: PathBuf::from("/nonexistent-dolphin-launch-readiness-config"),
        xdg_data_home: PathBuf::from("/nonexistent-dolphin-launch-readiness-data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: BTreeMap::new(),
        appimage_directory: None,
        dolphin_emu_userpath_override: None,
        path_override: Some(Vec::new()),
        follow_choice: false,
    }
}

/// No discovered profile at all - used by negative eligibility tests that
/// are rejected before `dolphin_launch_request` ever needs to look one up
/// (readiness/target/content checks all run first), so no filesystem
/// fixture is needed for them.
fn empty_dolphin_context() -> DolphinLaunchContext {
    DolphinLaunchContext {
        discovery: DolphinLocalProfileDiscovery {
            profiles: Vec::new(),
            complete: true,
        },
        roots: empty_dolphin_roots(),
    }
}

/// A real, on-disk, genuinely-eligible `Explicit`/`ExplicitRoot` Dolphin
/// profile - `Explicit`, not `Native`, for exactly the reason
/// `dolphin_execution`'s own core test suite documents: only
/// `explicit_configuration_roots`/`explicit_executables` let a test
/// deterministically control installation type without ever touching a
/// real `PATH` scan (which would leak the real host environment into a
/// test).
struct ReadyDolphinFixture {
    fixture: DolphinFixture,
    context: DolphinLaunchContext,
    profile_id: String,
    profile_root: PathBuf,
    executable: PathBuf,
    content_path: PathBuf,
}

fn build_ready_dolphin_fixture(label: &str) -> ReadyDolphinFixture {
    let fixture = DolphinFixture::new(label);
    let profile_root = fixture.path("dolphin-portable");
    std::fs::create_dir_all(profile_root.join("Config")).unwrap();
    std::fs::write(profile_root.join("Dolphin.ini"), b"[Core]\n").unwrap();
    std::fs::write(profile_root.join("Config/Dolphin.ini"), b"[Core]\n").unwrap();
    let executable = fixture.path("bin/dolphin-emu");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    let content_path = fixture.path("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, gamecube_iso_bytes(b"GALE01")).unwrap();

    let mut roots = base_dolphin_roots(&fixture);
    roots
        .explicit_configuration_roots
        .push(profile_root.clone());
    roots.explicit_executables.push(executable.clone());
    let discovery = discover_dolphin_local_profiles(&roots);
    let profile_id = format!("dolphin:{}", profile_root.display());
    assert!(
        discovery
            .profiles
            .iter()
            .any(|profile| profile.profile_id == profile_id && profile.eligible),
        "fixture profile must be discovered and eligible"
    );
    ReadyDolphinFixture {
        fixture,
        context: DolphinLaunchContext { discovery, roots },
        profile_id,
        profile_root,
        executable,
        content_path,
    }
}

/// The same shape as [`build_ready_dolphin_fixture`], but a `Portable`
/// (AppImage-shaped) install: genuinely eligible at the plan/readiness
/// level, but never a native launch binding - see
/// `resolve_dolphin_native_launch_binding`'s own `UnsupportedInstallationType`
/// refusal.
fn build_ready_dolphin_portable_fixture(label: &str) -> ReadyDolphinFixture {
    let fixture = DolphinFixture::new(label);
    let profile_root = fixture.path("dolphin-appimage/User");
    std::fs::create_dir_all(&profile_root).unwrap();
    std::fs::write(profile_root.join("Dolphin.ini"), b"[Core]\n").unwrap();
    let content_path = fixture.path("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, gamecube_iso_bytes(b"GALE01")).unwrap();

    let mut roots = base_dolphin_roots(&fixture);
    roots
        .portable_configuration_roots
        .push(profile_root.clone());
    let discovery = discover_dolphin_local_profiles(&roots);
    let profile_id = format!("dolphin:{}", profile_root.display());
    assert!(
        discovery
            .profiles
            .iter()
            .any(|profile| profile.profile_id == profile_id && profile.eligible),
        "fixture portable profile must be discovered and eligible"
    );
    ReadyDolphinFixture {
        fixture,
        context: DolphinLaunchContext { discovery, roots },
        profile_id,
        profile_root,
        executable: PathBuf::new(),
        content_path,
    }
}

fn dolphin_candidate(profile_id: &str, content_path: &Path) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "dolphin",
            profile_id: profile_id.to_string(),
            profile_path: None,
        },
        content: resolved_content(content_path.to_str().unwrap()),
        firmware: FirmwareReadiness::NotRequired,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

fn dolphin_plan_with(candidates: Vec<LaunchCandidate>, game_id: &str) -> LaunchPlan {
    let ready = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
        .count();
    let ready_with_warnings = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    let blocked = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
        .count();
    LaunchPlan {
        platform_id: Some(DOLPHIN_SUPPORTED_PLATFORM_ID.to_string()),
        game_key: Some(game_id.to_string()),
        summary: LaunchPlanSummary {
            candidates: candidates.len(),
            ready,
            ready_with_warnings,
            blocked,
        },
        candidates,
        media_topology: None,
    }
}

pub(super) fn spawn_test_dolphin_process(
    executable: &str,
    arguments: &[&str],
    content_path: &Path,
    profile_id: &str,
) -> LaunchedDolphinProcess {
    let command = DolphinCommand {
        executable: PathBuf::from(executable),
        arguments: arguments
            .iter()
            .map(|argument| (*argument).into())
            .collect(),
        working_directory: None,
        selection: DolphinCommandSelection {
            profile_id: profile_id.to_string(),
            installation: archivefs_core::launch::installation::LaunchInstallation::Native,
            user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
            platform_id: DOLPHIN_SUPPORTED_PLATFORM_ID.to_string(),
            game_id: "GALE01".to_string(),
            content_path: content_path.to_path_buf(),
        },
    };
    spawn_dolphin(command).expect("spawning the fixture test process must succeed")
}

fn wait_until_dolphin_exited(process: &mut LaunchedDolphinProcess) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.poll().is_none() {
        assert!(Instant::now() < deadline, "fixture process never exited");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until_dolphin_not_starting(state: &mut DolphinLaunchState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        state.poll();
        if !matches!(
            state.tracked,
            Some((_, DolphinLaunchStage::Starting { .. }))
        ) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "launch worker never reported a result"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// --- Launch Dolphin button eligibility --------------------------------------

#[test]
fn eligible_native_gamecube_candidate_shows_launch_dolphin_button() {
    let ready = build_ready_dolphin_fixture("eligible");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    let output = render(&dolphin_plan_input(plan, ready.context));
    assert!(rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn dolphin_ready_with_warnings_candidate_has_no_launch_button() {
    let mut candidate = dolphin_candidate("dolphin:/whatever", Path::new("/library/game.iso"));
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "more than one eligible profile exists",
    ));
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    let output = render(&dolphin_plan_input(plan, empty_dolphin_context()));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn dolphin_blocked_candidate_has_no_launch_button() {
    let mut candidate = dolphin_candidate("dolphin:/whatever", Path::new("/library/game.iso"));
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        "the discovered profile is not eligible",
    ));
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    let output = render(&dolphin_plan_input(plan, empty_dolphin_context()));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn portable_appimage_profile_has_no_launch_dolphin_button() {
    let ready = build_ready_dolphin_portable_fixture("portable-appimage");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    // Genuinely `Ready` at the plan level (the profile is eligible) - only
    // `resolve_dolphin_native_launch_binding`'s own refusal to treat a
    // portable/AppImage-shaped install as native-equivalent keeps the
    // button from showing.
    let output = render(&dolphin_plan_input(plan, ready.context));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn wrong_standalone_emulator_has_no_launch_dolphin_button() {
    let mut candidate = dolphin_candidate("dolphin:/whatever", Path::new("/library/game.iso"));
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "native".to_string(),
        profile_path: None,
    };
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    let output = render(&dolphin_plan_input(plan, empty_dolphin_context()));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn eligible_native_wii_candidate_shows_launch_dolphin_button() {
    let ready = build_ready_dolphin_fixture("wii");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let mut plan = dolphin_plan_with(vec![candidate], "RALE01");
    plan.platform_id = Some("Wii".to_string());
    let output = render(&dolphin_plan_input(plan, ready.context));
    assert!(rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn direct_dolphin_containers_are_visible_only_with_matching_verified_platform() {
    for extension in ["rvz", "ciso"] {
        let ready = build_ready_dolphin_fixture(extension);
        let candidate = dolphin_candidate(
            &ready.profile_id,
            Path::new(&format!("/library/game.{extension}")),
        );
        let plan = dolphin_plan_with(vec![candidate], "GALE01");
        let output = render(&dolphin_plan_input(plan, ready.context));
        assert!(
            rendered_text_contains(&output, "Launch Dolphin"),
            "{extension}"
        );
    }

    let ready = build_ready_dolphin_fixture("wbfs-gamecube");
    let wbfs = dolphin_candidate(&ready.profile_id, Path::new("/library/game.wbfs"));
    let mut gamecube_plan = dolphin_plan_with(vec![wbfs], "GALE01");
    gamecube_plan.platform_id = Some("GameCube".to_string());
    let output = render(&dolphin_plan_input(gamecube_plan, ready.context));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));

    let ready = build_ready_dolphin_fixture("wbfs-wii");
    let wbfs = dolphin_candidate(&ready.profile_id, Path::new("/library/game.wbfs"));
    let mut wii_plan = dolphin_plan_with(vec![wbfs], "RALE01");
    wii_plan.platform_id = Some("Wii".to_string());
    let output = render(&dolphin_plan_input(wii_plan, ready.context));
    assert!(rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn archive_or_mounted_content_has_no_launch_dolphin_button() {
    let mut candidate = dolphin_candidate("dolphin:/whatever", Path::new("/library/game.iso"));
    candidate.content = unresolved_archive_content();
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    let output = render(&dolphin_plan_input(plan, empty_dolphin_context()));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

// --- request facts sent to core ----------------------------------------------

#[test]
fn clicking_emits_exact_dolphin_launch_request_facts() {
    let ready = build_ready_dolphin_fixture("request-facts");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context)
        .expect("this candidate is Dolphin-eligible");

    assert_eq!(request.selected_content_path, ready.content_path);
    assert_eq!(request.expected_game_id, "GALE01");
    assert_eq!(request.profile_id, ready.profile_id);
    assert_eq!(request.expected_executable, ready.executable);
    assert_eq!(
        request.expected_user_directory_mode,
        DolphinUserDirectoryMode::ExplicitRoot(ready.profile_root.clone())
    );
}

#[test]
fn gui_never_emits_argv_or_command_strings() {
    // Exhaustive destructure: if a future change ever added an
    // `arguments`/`-u`/`-e` field to `DolphinLaunchRequest`, this would
    // fail to compile, forcing a review rather than silently letting the
    // GUI start building argv.
    let request = DolphinLaunchRequest {
        selected_content_path: PathBuf::from("/library/game.iso"),
        expected_game_id: "GALE01".to_string(),
        profile_id: "dolphin:/profile".to_string(),
        expected_executable: PathBuf::from("/usr/bin/dolphin-emu"),
        expected_user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
    };
    let DolphinLaunchRequest {
        selected_content_path: _,
        expected_game_id: _,
        profile_id: _,
        expected_executable: _,
        expected_user_directory_mode: _,
    } = request;
}

#[test]
fn default_native_binding_produces_request_without_gui_inventing_u() {
    let binding = DolphinNativeLaunchBinding {
        executable: PathBuf::from("/usr/bin/dolphin-emu"),
        installation: archivefs_core::launch::installation::LaunchInstallation::Native,
        user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
    };
    let request = dolphin_launch_request_from_binding(
        "dolphin:/config/dolphin-emu".to_string(),
        "GALE01".to_string(),
        PathBuf::from("/library/game.iso"),
        binding,
    );
    assert_eq!(
        request.expected_executable,
        PathBuf::from("/usr/bin/dolphin-emu")
    );
    assert_eq!(
        request.expected_user_directory_mode,
        DolphinUserDirectoryMode::DefaultNative
    );
}

#[test]
fn explicit_root_binding_preserves_the_verified_mode_and_path_as_facts_only() {
    let root = PathBuf::from("/profiles/dolphin-portable");
    let binding = DolphinNativeLaunchBinding {
        executable: PathBuf::from("/opt/dolphin/dolphin-emu"),
        installation: archivefs_core::launch::installation::LaunchInstallation::Native,
        user_directory_mode: DolphinUserDirectoryMode::ExplicitRoot(root.clone()),
    };
    let request = dolphin_launch_request_from_binding(
        "dolphin:/profiles/dolphin-portable".to_string(),
        "GALE01".to_string(),
        PathBuf::from("/library/game.iso"),
        binding,
    );
    assert_eq!(
        request.expected_user_directory_mode,
        DolphinUserDirectoryMode::ExplicitRoot(root)
    );
    assert_eq!(
        request.expected_executable,
        PathBuf::from("/opt/dolphin/dolphin-emu")
    );
}

// --- Starting disables a duplicate click -------------------------------------

#[test]
fn dolphin_starting_stage_shows_a_starting_label_and_no_active_launch_button() {
    let ready = build_ready_dolphin_fixture("starting");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let (_sender, receiver) = mpsc::channel();
    let mut state = DolphinLaunchState {
        claim: None,
        offer: None,
        tracked: Some((key, DolphinLaunchStage::Starting { receiver })),
    };

    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "Starting Dolphin…"));
    assert!(!rendered_text_contains(&output, "Launch Dolphin"));
}

// --- Running shows PID --------------------------------------------------------

#[test]
fn dolphin_running_stage_shows_running_status_and_pid() {
    let ready = build_ready_dolphin_fixture("running");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let process =
        spawn_test_dolphin_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    let pid = process.pid;
    let mut state = DolphinLaunchState {
        claim: None,
        offer: None,
        tracked: Some((
            key,
            DolphinLaunchStage::Running {
                process,
                stop: Default::default(),
            },
        )),
    };

    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "Dolphin running"));
    assert!(rendered_text_contains(&output, &pid.to_string()));
    assert!(rendered_text_contains(&output, "Request normal stop"));
    assert!(rendered_text_contains(&output, "owned launcher"));
    assert!(!rendered_text_contains(&output, "Kill"));
}

// --- process exit -------------------------------------------------------------

#[test]
fn dolphin_clean_process_exit_enters_exited_and_shows_a_clean_exit_message() {
    let ready = build_ready_dolphin_fixture("clean-exit");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let mut process =
        spawn_test_dolphin_process("/bin/true", &[], &ready.content_path, &ready.profile_id);
    wait_until_dolphin_exited(&mut process);
    let mut state = DolphinLaunchState {
        claim: None,
        offer: None,
        tracked: Some((
            key,
            DolphinLaunchStage::Exited {
                process,
                stop: Default::default(),
            },
        )),
    };

    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "Dolphin exited"));
    assert!(rendered_text_contains(&output, "closed normally"));
    assert!(!rendered_text_contains(&output, "Launch failed"));
    // A relaunch is a fresh explicit click, never automatic - the button
    // must still be present (and enabled) after a clean exit.
    assert!(rendered_text_contains(&output, "Launch Dolphin"));
}

#[test]
fn dolphin_non_zero_exit_shows_bounded_stderr_behind_technical_details() {
    let ready = build_ready_dolphin_fixture("non-zero-exit");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let mut process = spawn_test_dolphin_process(
        "/bin/sh",
        &["-c", "echo dolphin-failure-marker-9f31 >&2; exit 3"],
        &ready.content_path,
        &ready.profile_id,
    );
    wait_until_dolphin_exited(&mut process);
    let mut state = DolphinLaunchState {
        claim: None,
        offer: None,
        tracked: Some((
            key,
            DolphinLaunchStage::Exited {
                process,
                stop: Default::default(),
            },
        )),
    };

    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(
        &output,
        "Dolphin exited unexpectedly"
    ));
    assert!(rendered_text_contains(&output, "Technical details"));
    assert!(!rendered_text_contains(
        &output,
        "dolphin-failure-marker-9f31"
    ));
}

// --- preflight/binding failure -----------------------------------------------

#[test]
fn dolphin_preflight_failure_enters_failed_with_a_gamer_facing_message() {
    let ready = build_ready_dolphin_fixture("preflight-failure");
    // The candidate (not just the request afterwards) must carry this same
    // nonexistent path, so the key the render call re-derives from `plan`
    // matches the key `state.start` tracked it under - the same reasoning
    // `preflight_failure_enters_failed_with_a_gamer_facing_message_never_no_emulator_installed`
    // documents for RetroArch.
    let missing_content = PathBuf::from("/nonexistent/dolphin-launch-readiness-fixture-9f31.iso");
    let candidate = dolphin_candidate(&ready.profile_id, &missing_content);
    let plan = dolphin_plan_with(vec![candidate], "GALE01");
    // Content is checked before profile/binding lookups in
    // `preflight_dolphin_launch`, so this alone is enough to force
    // `Failed` through the real background worker end-to-end.
    let request = DolphinLaunchRequest {
        selected_content_path: missing_content,
        expected_game_id: "GALE01".to_string(),
        profile_id: ready.profile_id.clone(),
        expected_executable: ready.executable.clone(),
        expected_user_directory_mode: DolphinUserDirectoryMode::ExplicitRoot(
            ready.profile_root.clone(),
        ),
    };
    let key = DolphinLaunchKey::from_request(&request);

    let mut state = DolphinLaunchState::default();
    state.start(request);
    wait_until_dolphin_not_starting(&mut state);
    assert!(matches!(
        state.tracked,
        Some((ref tracked_key, DolphinLaunchStage::Failed { .. })) if *tracked_key == key
    ));

    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "Launch failed"));
    assert!(rendered_text_contains(
        &output,
        "This game's file is no longer available where it was last seen."
    ));
    assert!(rendered_text_contains(&output, "Technical details"));
}

// --- stale selection handling -------------------------------------------------

#[test]
fn dolphin_switching_selection_never_shows_stale_state_and_still_reaps_the_old_watcher() {
    let ready = build_ready_dolphin_fixture("stale-selection");
    let other_candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let other_plan = dolphin_plan_with(vec![other_candidate.clone()], "GALE01");
    let other_request =
        dolphin_launch_request(&other_plan, &other_candidate, &ready.context).unwrap();
    let other_key = DolphinLaunchKey::from_request(&other_request);
    let process =
        spawn_test_dolphin_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    let mut state = DolphinLaunchState {
        claim: None,
        offer: None,
        tracked: Some((
            other_key,
            DolphinLaunchStage::Running {
                process,
                stop: Default::default(),
            },
        )),
    };

    // A different game's content, from the same profile discovery, is
    // rendered while the other selection's tracker is still Running.
    let different_content = ready.fixture.path("games/other-game.iso");
    std::fs::write(&different_content, gamecube_iso_bytes(b"GALE01")).unwrap();
    let plan = dolphin_plan_with(
        vec![dolphin_candidate(&ready.profile_id, &different_content)],
        "GALE01",
    );
    let output = render_with_dolphin_state(&dolphin_plan_input(plan, ready.context), &mut state);

    assert!(
        !rendered_text_contains(&output, "Dolphin running"),
        "a different selection must never display another selection's running process"
    );
    assert!(
        rendered_text_contains(&output, "Launch Dolphin"),
        "the newly displayed, untracked candidate must show its own idle Launch button"
    );
    // The other selection's process is still tracked (never dropped/killed
    // just because the selection changed) - `poll()` keeps reaping it in
    // the background regardless of what is currently rendered.
    assert!(state.tracked.is_some());
    state.poll();
    assert!(state.tracked.is_some());
}

// ---------------------------------------------------------------------------
// Launch PCSX2 fixtures
// ---------------------------------------------------------------------------

struct Pcsx2Fixture {
    root: PathBuf,
}

impl Pcsx2Fixture {
    fn new(label: &str) -> Self {
        let sequence = NEXT_PCSX2_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "archivefs-gui-pcsx2-launch-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for Pcsx2Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn base_pcsx2_roots(fixture: &Pcsx2Fixture) -> Pcsx2ProfileDiscoveryRoots {
    Pcsx2ProfileDiscoveryRoots {
        home: fixture.path("home"),
        xdg_config_home: fixture.path("config"),
        xdg_data_home: fixture.path("data"),
        documents_home: fixture.path("home/Documents"),
        flatpak_system_root: fixture.path("system-flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        path_override: Some(Vec::new()),
    }
}

/// The smallest ISO9660 structure the core PS2 identity inspector needs to
/// derive `SLUS-12345` from `SYSTEM.CNF` - synthetic test bytes only.
fn ps2_iso_bytes() -> Vec<u8> {
    const SECTOR: usize = 2_048;
    fn directory_record(name: &[u8], extent: u32, size: u32, directory: bool) -> Vec<u8> {
        let length = 33 + name.len() + usize::from(name.len().is_multiple_of(2));
        let mut record = vec![0_u8; length];
        record[0] = length as u8;
        record[2..6].copy_from_slice(&extent.to_le_bytes());
        record[6..10].copy_from_slice(&extent.to_be_bytes());
        record[10..14].copy_from_slice(&size.to_le_bytes());
        record[14..18].copy_from_slice(&size.to_be_bytes());
        record[25] = if directory { 2 } else { 0 };
        record[28..30].copy_from_slice(&1_u16.to_le_bytes());
        record[30..32].copy_from_slice(&1_u16.to_be_bytes());
        record[32] = name.len() as u8;
        record[33..33 + name.len()].copy_from_slice(name);
        record
    }

    let mut iso = vec![0_u8; 24 * SECTOR];
    let pvd = 16 * SECTOR;
    iso[pvd] = 1;
    iso[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
    iso[pvd + 6] = 1;
    let root = directory_record(&[0], 20, SECTOR as u32, true);
    iso[pvd + 156..pvd + 156 + root.len()].copy_from_slice(&root);
    let terminator = 17 * SECTOR;
    iso[terminator] = 255;
    iso[terminator + 1..terminator + 6].copy_from_slice(b"CD001");
    iso[terminator + 6] = 1;

    let cnf = b"VER = 1.00\r\nBOOT2 = cdrom0:\\SLUS_123.45;1\r\n";
    let root_offset = 20 * SECTOR;
    let cnf_record = directory_record(b"SYSTEM.CNF;1", 21, cnf.len() as u32, false);
    iso[root_offset..root_offset + cnf_record.len()].copy_from_slice(&cnf_record);
    let cnf_offset = 21 * SECTOR;
    iso[cnf_offset..cnf_offset + cnf.len()].copy_from_slice(cnf);
    iso
}

const PS2_SERIAL: &str = "SLUS-12345";
/// The standard `abc` hash vector. It is synthetic fixture data, never a
/// real BIOS dump or a Redump-published BIOS hash.
const SYNTHETIC_BIOS_BYTES: &[u8] = b"abc";

fn matching_ps2_firmware_record() -> FirmwareIdentityRecord {
    FirmwareIdentityRecord {
        system: FirmwareSystem::PlayStation2,
        provider: DatEcosystem::Redump,
        name: "synthetic PS2 BIOS fixture".to_string(),
        description: Some("synthetic test record; not a real Redump hash".to_string()),
        size_bytes: SYNTHETIC_BIOS_BYTES.len() as u64,
        crc32: Crc32::of(SYNTHETIC_BIOS_BYTES),
        md5: "900150983cd24fb0d6963f7d28e17f72".to_string(),
        sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_string(),
        dat_version: Some("test-revision".to_string()),
    }
}

struct ReadyPcsx2Fixture {
    fixture: Pcsx2Fixture,
    context: Pcsx2LaunchContext,
    profile_id: String,
    executable: PathBuf,
    content_path: PathBuf,
}

fn build_ready_pcsx2_fixture(label: &str) -> ReadyPcsx2Fixture {
    let fixture = Pcsx2Fixture::new(label);
    let mut roots = base_pcsx2_roots(&fixture);
    let profile_root = roots.xdg_config_home.join("PCSX2");
    std::fs::create_dir_all(profile_root.join("bios")).unwrap();
    std::fs::write(profile_root.join("PCSX2.ini"), b"[Filenames]\n").unwrap();
    std::fs::write(
        profile_root.join("bios/scph-test.bin"),
        SYNTHETIC_BIOS_BYTES,
    )
    .unwrap();
    let executable = fixture.path("bin/pcsx2-qt");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    crate::launch_readiness_page::script_for_tests::write_executable(
        &executable,
        b"#!/bin/sh\nexit 0\n",
    );
    roots.explicit_executables.push(executable.clone());
    let content_path = fixture.path("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps2_iso_bytes()).unwrap();

    let discovery = discover_pcsx2_profiles(&roots).unwrap();
    let profile_id = discovery
        .profiles
        .iter()
        .find(|profile| profile.configuration_path == profile_root)
        .expect("fixture profile must be discovered")
        .profile_id
        .clone();
    let context = Pcsx2LaunchContext {
        discovery,
        roots,
        firmware_evidence: vec![matching_ps2_firmware_record()],
        verified_ps2_serial: Some(PS2_SERIAL.to_string()),
        choice_notes: Default::default(),
    };
    ReadyPcsx2Fixture {
        fixture,
        context,
        profile_id,
        executable,
        content_path,
    }
}

fn empty_pcsx2_context() -> Pcsx2LaunchContext {
    Pcsx2LaunchContext {
        discovery: Pcsx2ProfileDiscovery {
            profiles: Vec::new(),
            warnings: Vec::new(),
            complete: true,
        },
        roots: Pcsx2ProfileDiscoveryRoots {
            home: PathBuf::from("/nonexistent-pcsx2-launch-home"),
            xdg_config_home: PathBuf::from("/nonexistent-pcsx2-launch-config"),
            xdg_data_home: PathBuf::from("/nonexistent-pcsx2-launch-data"),
            documents_home: PathBuf::from("/nonexistent-pcsx2-launch-home/Documents"),
            flatpak_system_root: PathBuf::from("/nonexistent-pcsx2-launch-flatpak"),
            appimage_directory: None,
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            path_override: Some(Vec::new()),
        },
        firmware_evidence: Vec::new(),
        verified_ps2_serial: Some(PS2_SERIAL.to_string()),
        choice_notes: Default::default(),
    }
}

fn pcsx2_candidate(profile_id: &str, content_path: &Path) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id: profile_id.to_string(),
            profile_path: None,
        },
        content: resolved_content(content_path.to_str().unwrap()),
        firmware: FirmwareReadiness::Verified,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

fn pcsx2_plan_with(candidates: Vec<LaunchCandidate>) -> LaunchPlan {
    let ready = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
        .count();
    let ready_with_warnings = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    let blocked = candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
        .count();
    LaunchPlan {
        platform_id: Some(PCSX2_SUPPORTED_PLATFORM_ID.to_string()),
        game_key: Some(PS2_SERIAL.to_string()),
        summary: LaunchPlanSummary {
            candidates: candidates.len(),
            ready,
            ready_with_warnings,
            blocked,
        },
        candidates,
        media_topology: None,
    }
}

fn spawn_test_pcsx2_process(
    executable: &str,
    arguments: &[&str],
    content_path: &Path,
    profile_id: &str,
) -> LaunchedPcsx2Process {
    spawn_pcsx2(Pcsx2Command {
        executable: PathBuf::from(executable),
        arguments: arguments
            .iter()
            .map(|argument| (*argument).into())
            .collect(),
        working_directory: None,
        selection: Pcsx2CommandSelection {
            profile_id: profile_id.to_string(),
            user_directory_mode: Pcsx2UserDirectoryMode::DefaultNative,
            platform_id: PCSX2_SUPPORTED_PLATFORM_ID.to_string(),
            verified_ps2_serial: PS2_SERIAL.to_string(),
            content_path: content_path.to_path_buf(),
        },
    })
    .expect("spawning the fixture test process must succeed")
}

fn wait_until_pcsx2_exited(process: &mut LaunchedPcsx2Process) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.poll().is_none() {
        assert!(Instant::now() < deadline, "fixture process never exited");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// --- Launch PCSX2 button eligibility and request facts ---------------------

#[test]
fn strict_ready_ps2_candidate_exposes_launch_pcsx2() {
    let ready = build_ready_pcsx2_fixture("eligible");
    let plan = pcsx2_plan_with(vec![pcsx2_candidate(
        &ready.profile_id,
        &ready.content_path,
    )]);
    let output = render(&pcsx2_plan_input(plan, ready.context));
    assert!(rendered_text_contains(&output, "Launch PCSX2"));
}

#[test]
fn pcsx2_ready_with_warnings_or_blocked_candidates_do_not_offer_launch() {
    for readiness in [LaunchReadiness::ReadyWithWarnings, LaunchReadiness::Blocked] {
        let mut candidate = pcsx2_candidate("pcsx2:unknown", Path::new("/library/game.iso"));
        candidate.readiness = readiness;
        if readiness == LaunchReadiness::ReadyWithWarnings {
            candidate.warnings.push(LaunchWarning::new(
                LaunchWarningKind::MultipleEligibleProfiles,
                "profile choice is not strict",
            ));
        } else {
            candidate.blockers.push(LaunchBlocker::new(
                LaunchBlockerKind::RequiredFirmwareMissing,
                "firmware is missing",
            ));
        }
        let output = render(&pcsx2_plan_input(
            pcsx2_plan_with(vec![candidate]),
            empty_pcsx2_context(),
        ));
        assert!(!rendered_text_contains(&output, "Launch PCSX2"));
    }
}

#[test]
fn pcsx2_wrong_platform_wrong_adapter_mount_or_non_iso_never_yield_request() {
    let ready = build_ready_pcsx2_fixture("ineligible-content");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    assert!(pcsx2_launch_request(&plan, &candidate, &ready.context).is_some());

    let mut wrong_platform = plan.clone();
    wrong_platform.platform_id = Some("PSX".to_string());
    assert!(pcsx2_launch_request(&wrong_platform, &candidate, &ready.context).is_none());

    let mut wrong_adapter = candidate.clone();
    wrong_adapter.target = LaunchTarget::Standalone {
        adapter_id: "dolphin",
        profile_id: ready.profile_id.clone(),
        profile_path: None,
    };
    assert!(pcsx2_launch_request(&plan, &wrong_adapter, &ready.context).is_none());

    let mut mounted = candidate.clone();
    mounted.content = unresolved_archive_content();
    assert!(pcsx2_launch_request(&plan, &mounted, &ready.context).is_none());

    let mut non_iso = candidate;
    non_iso.content.resolved_path = Some(ready.fixture.path("games/game.chd"));
    assert!(pcsx2_launch_request(&plan, &non_iso, &ready.context).is_none());
}

#[test]
fn pcsx2_choosing_a_bios_itself_offers_play_only_with_exactly_that_note() {
    let ready = build_ready_pcsx2_fixture("chooses-bios");
    let mut candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    candidate.firmware = FirmwareReadiness::EmulatorChooses;
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate.warnings = vec![LaunchWarning::new(
        LaunchWarningKind::Pcsx2ChoosesBios,
        "PCSX2 will choose a BIOS itself",
    )];
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    assert!(pcsx2_launch_request(&plan, &candidate, &ready.context).is_some());
    // Another note beside it, or a blocker, withdraws Play as before.
    let mut more = candidate.clone();
    more.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "profile choice is not strict",
    ));
    assert!(pcsx2_launch_request(&plan, &more, &ready.context).is_none());
    let mut blocked = candidate.clone();
    blocked.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "x",
    ));
    assert!(pcsx2_launch_request(&plan, &blocked, &ready.context).is_none());
    // The note without that firmware state is not enough, and a Ready
    // candidate that is not verified is still refused.
    let mut wrong = candidate.clone();
    wrong.firmware = FirmwareReadiness::PresentUnverified;
    assert!(pcsx2_launch_request(&plan, &wrong, &ready.context).is_none());
}

#[test]
fn missing_firmware_or_verified_serial_prevents_pcsx2_request() {
    let ready = build_ready_pcsx2_fixture("missing-firmware");
    let mut candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    candidate.firmware = FirmwareReadiness::Missing;
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "no verified PS2 BIOS",
    ));
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    assert!(pcsx2_launch_request(&plan, &candidate, &ready.context).is_none());

    // The real planner also makes this inconsistent state non-Ready, but
    // button eligibility independently requires verified firmware so a
    // malformed/stale UI candidate can never expose a launch action first.
    let mut unverified_but_ready = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    unverified_but_ready.firmware = FirmwareReadiness::PresentUnverified;
    let plan = pcsx2_plan_with(vec![unverified_but_ready.clone()]);
    assert!(pcsx2_launch_request(&plan, &unverified_but_ready, &ready.context).is_none());

    let mut context = ready.context;
    context.verified_ps2_serial = None;
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    assert!(pcsx2_launch_request(&plan, &candidate, &context).is_none());
}

#[test]
fn matching_synthetic_redump_evidence_is_preserved_for_core_preflight() {
    let ready = build_ready_pcsx2_fixture("firmware-evidence");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context)
        .expect("verified firmware and serial must permit a facts-only request");
    let command = archivefs_core::launch::preflight_pcsx2_launch(
        &request,
        &ready.context.roots,
        &ready.context.firmware_evidence,
    )
    .expect("the exact evidence handed from the context must verify the synthetic BIOS");
    assert_eq!(command.selection.verified_ps2_serial, PS2_SERIAL);
}

#[test]
fn clicking_pcsx2_uses_a_facts_only_request_never_argv_or_shell() {
    let ready = build_ready_pcsx2_fixture("request-facts");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let request = pcsx2_launch_request(
        &pcsx2_plan_with(vec![candidate.clone()]),
        &candidate,
        &ready.context,
    )
    .unwrap();
    assert_eq!(request.selected_content_path, ready.content_path);
    assert_eq!(request.expected_platform_id, PCSX2_SUPPORTED_PLATFORM_ID);
    assert_eq!(request.expected_game_key, PS2_SERIAL);
    assert_eq!(request.expected_ps2_serial, PS2_SERIAL);
    assert_eq!(request.profile_id, ready.profile_id);
    assert_eq!(request.expected_executable, ready.executable);
    assert_eq!(
        request.expected_user_directory_mode,
        Pcsx2UserDirectoryMode::DefaultNative
    );
    let Pcsx2LaunchRequest {
        selected_content_path: _,
        expected_platform_id: _,
        expected_game_key: _,
        expected_ps2_serial: _,
        profile_id: _,
        expected_executable: _,
        expected_user_directory_mode: _,
        expected_installation: _,
        expected_firmware: _,
    } = request;
}

// --- PCSX2 lifecycle and stale-selection handling --------------------------

#[test]
fn pcsx2_starting_and_running_states_show_status_and_pid_without_stop_controls() {
    let ready = build_ready_pcsx2_fixture("starting-running");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = Pcsx2LaunchKey::from_request(&request);
    let (_sender, receiver) = mpsc::channel();
    let mut starting = Pcsx2LaunchState {
        tracked: Some((key.clone(), Pcsx2LaunchStage::Starting { receiver })),
        ..Default::default()
    };
    let output = render_with_pcsx2_state(
        &pcsx2_plan_input(plan.clone(), ready.context),
        &mut starting,
    );
    assert!(rendered_text_contains(&output, "Starting PCSX2…"));
    assert!(!rendered_text_contains(&output, "Launch PCSX2"));

    let ready = build_ready_pcsx2_fixture("running");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = Pcsx2LaunchKey::from_request(&request);
    let process =
        spawn_test_pcsx2_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    let pid = process.pid;
    let mut running = Pcsx2LaunchState {
        tracked: Some((key, Pcsx2LaunchStage::Running { process })),
        ..Default::default()
    };
    let output = render_with_pcsx2_state(&pcsx2_plan_input(plan, ready.context), &mut running);
    assert!(rendered_text_contains(&output, "PCSX2 running"));
    assert!(rendered_text_contains(&output, &pid.to_string()));
    assert!(!rendered_text_contains(&output, "Stop"));
    assert!(!rendered_text_contains(&output, "Kill"));
}

#[test]
fn pcsx2_exit_states_show_clean_or_nonzero_status_without_exposing_stderr_inline() {
    let ready = build_ready_pcsx2_fixture("clean-exit");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = Pcsx2LaunchKey::from_request(&request);
    let mut process =
        spawn_test_pcsx2_process("/bin/true", &[], &ready.content_path, &ready.profile_id);
    wait_until_pcsx2_exited(&mut process);
    let mut state = Pcsx2LaunchState {
        tracked: Some((key, Pcsx2LaunchStage::Exited { process })),
        ..Default::default()
    };
    let output = render_with_pcsx2_state(&pcsx2_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "PCSX2 exited"));
    assert!(rendered_text_contains(&output, "closed normally"));

    let ready = build_ready_pcsx2_fixture("nonzero-exit");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = Pcsx2LaunchKey::from_request(&request);
    let mut process = spawn_test_pcsx2_process(
        "/bin/sh",
        &["-c", "echo pcsx2-failure-marker-9f31 >&2; exit 3"],
        &ready.content_path,
        &ready.profile_id,
    );
    wait_until_pcsx2_exited(&mut process);
    let mut state = Pcsx2LaunchState {
        tracked: Some((key, Pcsx2LaunchStage::Exited { process })),
        ..Default::default()
    };
    let output = render_with_pcsx2_state(&pcsx2_plan_input(plan, ready.context), &mut state);
    assert!(rendered_text_contains(&output, "PCSX2 exited unexpectedly"));
    assert!(rendered_text_contains(&output, "Technical details"));
    assert!(!rendered_text_contains(
        &output,
        "pcsx2-failure-marker-9f31"
    ));
}

#[test]
fn pcsx2_preflight_failure_and_stale_selection_are_isolated_honestly() {
    let ready = build_ready_pcsx2_fixture("stale-selection");
    let missing = PathBuf::from("/nonexistent/pcsx2-launch-readiness-fixture.iso");
    let candidate = pcsx2_candidate(&ready.profile_id, &missing);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = Pcsx2LaunchRequest {
        selected_content_path: missing,
        expected_platform_id: PCSX2_SUPPORTED_PLATFORM_ID.to_string(),
        expected_game_key: PS2_SERIAL.to_string(),
        expected_ps2_serial: PS2_SERIAL.to_string(),
        profile_id: ready.profile_id.clone(),
        expected_executable: ready.executable.clone(),
        expected_user_directory_mode: Pcsx2UserDirectoryMode::DefaultNative,
        expected_firmware: archivefs_core::launch::Pcsx2ExpectedFirmware::Verified,
        expected_installation: archivefs_core::launch::installation::LaunchInstallation::Native,
    };
    let key = Pcsx2LaunchKey::from_request(&request);
    let error =
        Pcsx2LaunchExecutionError::Preflight(archivefs_core::launch::Pcsx2LaunchPreflightError {
            kind: Pcsx2LaunchPreflightErrorKind::ContentNotFound,
            detail: "fixture content was removed".to_string(),
        });
    let mut failed = Pcsx2LaunchState {
        tracked: Some((key, Pcsx2LaunchStage::Failed { error })),
        ..Default::default()
    };
    let output = render_with_pcsx2_state(&pcsx2_plan_input(plan, ready.context), &mut failed);
    assert!(rendered_text_contains(&output, "Launch failed"));
    assert!(rendered_text_contains(
        &output,
        "Game file changed since readiness was checked."
    ));

    let ready = build_ready_pcsx2_fixture("stale-running");
    let first = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let first_plan = pcsx2_plan_with(vec![first.clone()]);
    let first_request = pcsx2_launch_request(&first_plan, &first, &ready.context).unwrap();
    let process =
        spawn_test_pcsx2_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    let mut state = Pcsx2LaunchState {
        tracked: Some((
            Pcsx2LaunchKey::from_request(&first_request),
            Pcsx2LaunchStage::Running { process },
        )),
        ..Default::default()
    };
    let other_content = ready.fixture.path("games/other.iso");
    std::fs::write(&other_content, ps2_iso_bytes()).unwrap();
    let other_plan = pcsx2_plan_with(vec![pcsx2_candidate(&ready.profile_id, &other_content)]);
    let output = render_with_pcsx2_state(&pcsx2_plan_input(other_plan, ready.context), &mut state);
    assert!(!rendered_text_contains(&output, "PCSX2 running"));
    assert!(rendered_text_contains(&output, "Launch PCSX2"));
    assert!(
        state.tracked.is_some(),
        "the old watcher must remain owned for reaping"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        state.poll();
        if matches!(state.tracked, Some((_, Pcsx2LaunchStage::Exited { .. }))) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the old selection's PCSX2 watcher was not reaped"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn pcsx2_binding_and_bios_readiness_drift_have_honest_gamer_facing_messages() {
    let binding =
        Pcsx2LaunchExecutionError::Preflight(archivefs_core::launch::Pcsx2LaunchPreflightError {
            kind: Pcsx2LaunchPreflightErrorKind::BindingDrift,
            detail: "native executable no longer matches the approved binding".to_string(),
        });
    let (message, detail) = pcsx2_launch_error_message(&binding);
    assert_eq!(message, "PCSX2 installation changed; refresh readiness.");
    assert!(detail.contains("BindingDrift"));

    // Core deliberately reports a fresh BIOS verification regression as the
    // general readiness failure below; the GUI must not claim a more specific
    // diagnosis than core supplied, while still making the required refresh
    // action clear.
    let bios =
        Pcsx2LaunchExecutionError::Preflight(archivefs_core::launch::Pcsx2LaunchPreflightError {
            kind: Pcsx2LaunchPreflightErrorKind::CandidateNotReady,
            detail: "fresh firmware verification did not remain Verified".to_string(),
        });
    let (message, detail) = pcsx2_launch_error_message(&bios);
    assert_eq!(
        message,
        "PCSX2 is no longer ready to launch - re-check readiness and try again."
    );
    assert!(detail.contains("firmware verification"));
}

// --- multi-disc: Preview and Launch use the same decision ---------------------

pub(crate) mod multidisc {
    use super::*;
    use crate::multidisc_launch_view::tests::{temp_root, verified_set};
    use archivefs_core::emulator_environment::retroarch::{
        ConfigFileFinding, ConfigReadOutcome, CoreFinding, CoreInfoFinding, DirectoryProbeFinding,
        Evidence, RetroArchPlaylistInventory, RetroArchProfile,
    };
    use archivefs_core::emulator_environment::{EncodedPath, FsProbe};

    pub(crate) fn environment(extensions: &[&str]) -> RetroArchEnvironmentReport {
        RetroArchEnvironmentReport {
            format_version: 1,
            profiles: vec![RetroArchProfile {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
                evidence: Evidence {
                    executables: vec![EncodedPath::from_path(&std::env::current_exe().unwrap())],
                    flatpak_metadata_found: false,
                    flatpak_program: None,
                    config_directory_found: true,
                    config_file_found: true,
                },
                config_directory: DirectoryProbeFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch")),
                    probe: FsProbe::PresentDirectory,
                },
                config_file: ConfigFileFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch/retroarch.cfg")),
                    probe: FsProbe::PresentFile,
                    read: ConfigReadOutcome::NotAttempted,
                },
                paths: Vec::new(),
                cores: vec![CoreFinding {
                    file_name: EncodedPath::from_path(&PathBuf::from(
                        "mednafen_psx_hw_libretro.so",
                    )),
                    full_path: EncodedPath::from_path(&PathBuf::from(
                        "/retroarch/cores/mednafen_psx_hw_libretro.so",
                    )),
                    core_stem: "mednafen_psx_hw".to_string(),
                    info: CoreInfoFinding::Found {
                        display_name: None,
                        display_version: None,
                        system_name: Some("PlayStation".to_string()),
                        supported_extensions: extensions.iter().map(|e| e.to_string()).collect(),
                        core_name: None,
                        manufacturer: None,
                        categories: None,
                        database: None,
                        firmware: Vec::new(),
                    },
                }],
                playlists: RetroArchPlaylistInventory {
                    directory: None,
                    playlists: Vec::new(),
                    diagnostics: Vec::new(),
                    complete: true,
                },
                app_images: Vec::new(),
                save_directories: Vec::new(),
                diagnostics: Vec::new(),
            }],
            diagnostics: Vec::new(),
        }
    }

    fn fixture(
        extensions: &[&str],
        playlist_root: Option<PathBuf>,
    ) -> (LaunchPlan, RetroArchLaunchContext, Vec<PathBuf>, PathBuf) {
        let root = temp_root("page");
        let (set, paths) = verified_set(&root, 3);
        let mut candidate = ready_candidate();
        candidate.content = resolved_content(paths[0].to_str().unwrap());
        let lists = playlist_root.unwrap_or_else(|| root.join("lists"));
        let context = retroarch_launch_context(&environment(extensions)).with_multidisc(Some(
            crate::multidisc_launch_view::tests::context_for(set, &paths, lists.clone()),
        ));
        (plan_with(vec![candidate]), context, paths, lists)
    }

    fn typed(plan: &LaunchPlan, context: &RetroArchLaunchContext) -> Option<TypedLaunchRequest> {
        typed_launch_request(
            plan,
            &plan.candidates[0],
            Some(context),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
    }

    fn preview(plan: &LaunchPlan, context: &RetroArchLaunchContext) -> LaunchCommandSpec {
        // A Flatpak launch needs to know where the core keeps its saves.
        let LaunchTarget::RetroArchCore { core_stem, .. } = &plan.candidates[0].target else {
            panic!("a RetroArch candidate");
        };
        let context = context.clone().with_flatpak_save_grants(
            crate::emulator_setup::flatpak_save_grants::Snapshot::known(
                [(core_stem.to_string(), Ok(Vec::new()))].into(),
            ),
        );
        launch_command_preview(
            plan,
            &plan.candidates[0],
            Some(&context),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("a ready RetroArch candidate previews a command")
    }

    #[test]
    fn verified_core_gets_the_same_playlist_in_preview_and_launch() {
        let (plan, context, paths, lists) = fixture(&["cue", "m3u"], None);
        let Some(TypedLaunchRequest::RetroArch(request, Some((_, playlist)))) =
            typed(&plan, &context)
        else {
            panic!("a verified m3u core must launch with the playlist");
        };
        assert_eq!(request.selected_content_path, paths[0]);
        assert!(playlist.playlist_path.starts_with(&lists));
        assert_eq!(playlist.discs, paths);
        let spec = preview(&plan, &context);
        assert_eq!(
            spec.arguments.last().unwrap(),
            playlist.playlist_path.as_os_str(),
            "Preview shows exactly the playlist Launch passes"
        );
        assert!(!playlist.playlist_path.exists(), "Preview writes nothing");
    }

    #[test]
    fn core_without_m3u_keeps_the_single_disc_launch_and_says_so() {
        let (plan, context, paths, _) = fixture(&["cue", "chd"], None);
        let Some(TypedLaunchRequest::RetroArch(_, None)) = typed(&plan, &context) else {
            panic!("no playlist without the core's own m3u evidence");
        };
        assert_eq!(
            preview(&plan, &context).arguments.last().unwrap(),
            paths[0].as_os_str()
        );
        let note = crate::multidisc_launch_view::launch_note(&multidisc_decision(
            &plan.candidates[0],
            Some(&context),
            None,
        ))
        .unwrap();
        assert!(note.contains("Only this disc is launched"), "{note}");
        assert!(note.contains("does not list m3u"), "{note}");
    }

    #[test]
    fn unpreparable_playlist_offers_no_single_disc_play() {
        let (plan, context, _, _) = fixture(&["cue", "m3u"], Some(PathBuf::from("relative/lists")));
        assert!(typed(&plan, &context).is_none());
        assert!(retroarch_launch_request(&plan, &plan.candidates[0], Some(&context)).is_none());
    }

    /// The same three verified discs for an installed Flatpak RetroArch
    /// whose core lists m3u.
    fn flatpak_fixture(
        playlist_root: Option<PathBuf>,
    ) -> (LaunchPlan, RetroArchLaunchContext, Vec<PathBuf>, PathBuf) {
        let root = temp_root("flatpak-page");
        let (set, paths) = verified_set(&root, 3);
        let mut environment = super::flatpak_environment();
        if let CoreInfoFinding::Found {
            supported_extensions,
            ..
        } = &mut environment.profiles[0].cores[0].info
        {
            *supported_extensions = vec!["cue".into(), "m3u".into()];
        }
        let candidate = super::flatpak_candidate(paths[0].to_str().unwrap());
        let lists = playlist_root.unwrap_or_else(|| root.join("lists"));
        let context = retroarch_launch_context(&environment).with_multidisc(Some(
            crate::multidisc_launch_view::tests::context_for(set, &paths, lists.clone()),
        ));
        (plan_with(vec![candidate]), context, paths, lists)
    }

    fn read_only(path: &Path) -> std::ffi::OsString {
        let mut grant = std::ffi::OsString::from("--filesystem=");
        grant.push(path);
        grant.push(":ro");
        grant
    }

    #[test]
    fn a_flatpak_retroarch_previews_and_plays_the_playlist_shown_with_only_the_discs() {
        let (plan, context, paths, lists) = flatpak_fixture(None);
        let Some(TypedLaunchRequest::RetroArch(request, Some((_, playlist)))) =
            typed(&plan, &context)
        else {
            panic!("a Flatpak RetroArch whose core lists m3u launches with the playlist");
        };
        assert_eq!(request.profile.profile_kind, ProfileKind::Flatpak);
        assert_eq!(playlist.discs, paths);
        assert!(playlist.playlist_path.starts_with(&lists));
        // Preview shows the command Play starts: the discs' folder and the
        // playlist, both read-only, and nothing else of the host.
        let spec = preview(&plan, &context);
        assert_eq!(spec.executable, std::env::current_exe().unwrap());
        assert_eq!(
            spec.arguments,
            vec![
                "run".into(),
                read_only(paths[0].parent().unwrap()),
                read_only(&playlist.playlist_path),
                "org.libretro.RetroArch".into(),
                "-L".into(),
                format!(
                    "{}/config/retroarch/cores/mednafen_psx_hw_libretro.so",
                    super::FLATPAK_DATA
                )
                .into(),
                playlist.playlist_path.clone().into_os_string(),
            ]
        );
        assert!(!playlist.playlist_path.exists(), "Preview writes nothing");
        let note = crate::multidisc_launch_view::launch_note(&multidisc_decision(
            &plan.candidates[0],
            Some(&context),
            None,
        ))
        .unwrap();
        assert!(note.contains("all 3 discs"), "{note}");
    }

    #[test]
    fn a_flatpak_retroarch_that_cannot_be_shown_the_playlist_plays_one_disc_and_says_what_works() {
        // A folder name the sandbox's own option syntax cannot carry.
        let root = temp_root("flatpak-colon");
        let (plan, context, paths, _) = flatpak_fixture(Some(root.join("lists:odd")));
        let Some(TypedLaunchRequest::RetroArch(_, None)) = typed(&plan, &context) else {
            panic!("the first disc still plays, without a playlist");
        };
        assert_eq!(
            preview(&plan, &context).arguments.last().unwrap(),
            paths[0].as_os_str()
        );
        let note = crate::multidisc_launch_view::launch_note(&multidisc_decision(
            &plan.candidates[0],
            Some(&context),
            None,
        ))
        .unwrap();
        assert!(
            note.contains("Only this disc is launched")
                && note.contains("Flatpak")
                && note.contains("native RetroArch"),
            "{note}"
        );
    }

    #[test]
    fn gamer_blocks_a_refused_multidisc_launch_instead_of_choosing_another_emulator() {
        let (plan, context, _, _) = fixture(&["cue", "m3u"], Some(PathBuf::from("relative/lists")));
        assert!(matches!(
            multidisc_decision(&plan.candidates[0], Some(&context), None),
            archivefs_core::launch::MultiDiscLaunch::Refused { .. }
        ));
        let input = LaunchReadinessInput::Plan {
            plan,
            retroarch: Some(context),
            retroarch_scanned: true,
            standalone_scans_complete: true,
            own_search_running: false,
            dolphin: None,
            pcsx2: None,
            duckstation: None,
            ppsspp: None,
            rpcs3: None,
            xemu: None,
            xenia: None,
            melonds: None,
            cemu: None,
            flycast: None,
            xroar: None,
            azahar: None,
            vita3k: None,
            vice: None,
            amiga_whdload: None,
            #[cfg(target_os = "linux")]
            shadps4: None,
        };
        let GamerPlayAction::BlockedTyped(blocker) = gamer_play_action(&input) else {
            panic!("a refused multi-disc launch must block Gamer with its reason");
        };
        assert!(blocker.detail.contains("multi-disc"), "{}", blocker.detail);
        assert!(blocker.detail.contains("unsafe"), "{}", blocker.detail);
    }

    /// Owner 2026-12-31: with several different native RetroArch copies and
    /// no saved choice, Play says which copy it starts and the line carries a
    /// "Choose…" button to Emulator Setup. One copy (what a saved choice
    /// leaves), or one program under two names, says nothing.
    #[test]
    fn two_different_native_copies_are_named_with_a_choose_button_and_one_copy_is_silent() {
        use crate::gui_v2::launch_readiness_summary::{
            ReadinessAction, ReadinessFreshness, UNCHOSEN_COPY_BUTTON, project,
        };
        use archivefs_core::emulator_environment::EncodedPath;
        let (plan, mut context, _, _) = fixture(&["m3u"], None);
        let mut aside_for = |paths: &[&str]| {
            context.environment.profiles[0].evidence.executables = paths
                .iter()
                .map(|path| EncodedPath::from_path(&PathBuf::from(path)))
                .collect();
            let input = LaunchReadinessInput::Plan {
                plan: plan.clone(),
                retroarch: Some(context.clone()),
                retroarch_scanned: true,
                standalone_scans_complete: true,
                own_search_running: false,
                dolphin: None,
                pcsx2: None,
                duckstation: None,
                ppsspp: None,
                rpcs3: None,
                xemu: None,
                xenia: None,
                melonds: None,
                cemu: None,
                flycast: None,
                xroar: None,
                azahar: None,
                vita3k: None,
                vice: None,
                amiga_whdload: None,
                #[cfg(target_os = "linux")]
                shadps4: None,
            };
            project(&input, ReadinessFreshness::Current).chosen_copy_aside
        };
        let aside = aside_for(&["/usr/bin/retroarch", "/opt/retroarch/retroarch"])
            .expect("two different copies are named");
        assert!(aside.line.contains("/usr/bin/retroarch"), "{}", aside.line);
        assert_eq!(
            aside.fixes,
            vec![(
                ReadinessAction::SetUpEmulator,
                UNCHOSEN_COPY_BUTTON.to_string()
            )]
        );
        assert!(aside_for(&["/usr/bin/retroarch"]).is_none());
        assert!(aside_for(&["/usr/bin/retroarch", "/usr/bin/retroarch"]).is_none());
    }

    /// "Play once using …" is offered only where choosing that route once
    /// really builds a launch request, the gate "Use once" uses: with the
    /// RetroArch it would start, yes; with no RetroArch to start, no.
    #[test]
    fn play_once_needs_a_launch_request_the_route_can_really_build() {
        let (plan, context, _, _) = fixture(&["m3u"], None);
        let mut other = plan.candidates[0].clone();
        other.content = resolved_content("/library/Unrelated.bin");
        let plan = plan_with(vec![other]);
        assert!(typed(&plan, &context).is_some());
        let input = |retroarch: Option<RetroArchLaunchContext>| LaunchReadinessInput::Plan {
            plan: plan.clone(),
            retroarch,
            retroarch_scanned: true,
            standalone_scans_complete: true,
            own_search_running: false,
            dolphin: None,
            pcsx2: None,
            duckstation: None,
            ppsspp: None,
            rpcs3: None,
            xemu: None,
            xenia: None,
            melonds: None,
            cemu: None,
            flycast: None,
            xroar: None,
            azahar: None,
            vita3k: None,
            vice: None,
            amiga_whdload: None,
            #[cfg(target_os = "linux")]
            shadps4: None,
        };
        assert!(launchable_once(&input(Some(context)), &plan.candidates[0]));
        assert!(!launchable_once(&input(None), &plan.candidates[0]));
    }

    #[test]
    fn games_outside_any_set_are_unchanged() {
        let (plan, context, _, _) = fixture(&["m3u"], None);
        let mut other = plan.candidates[0].clone();
        other.content = resolved_content("/library/Unrelated.bin");
        let plan = plan_with(vec![other]);
        let Some(TypedLaunchRequest::RetroArch(request, None)) = typed(&plan, &context) else {
            panic!("a single-disc game keeps its ordinary request");
        };
        assert_eq!(
            request.selected_content_path,
            PathBuf::from("/library/Unrelated.bin")
        );
    }
}

#[test]
fn dolphin_profile_guidance_is_reachable_from_game_details_without_changing_launch_readiness() {
    let ready = build_ready_dolphin_fixture("profile-guidance-details");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let before = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let input = dolphin_plan_input(plan, ready.context);
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show_dolphin_profile_guidance(ui, &input));
    });
    assert!(rendered_text_contains(&output, "Dolphin per-game guidance"));
    if let LaunchReadinessInput::Plan {
        plan,
        dolphin: Some(context),
        ..
    } = &input
    {
        let after = dolphin_launch_request(plan, &plan.candidates[0], context).unwrap();
        assert_eq!(before.selected_content_path, after.selected_content_path);
        assert_eq!(before.expected_game_id, after.expected_game_id);
        assert_eq!(before.profile_id, after.profile_id);
        assert_eq!(
            before.expected_user_directory_mode,
            after.expected_user_directory_mode
        );
        assert_eq!(before.expected_executable, after.expected_executable);
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
    } else {
        panic!("fixture plan disappeared");
    }
    let output = render(&input);
    assert!(rendered_text_contains(&output, "Launch Dolphin"));
    assert!(rendered_text_contains(&output, "Dolphin per-game guidance"));
}

#[test]
fn dolphin_profile_guidance_render_retains_unknown_version_and_disables_apply() {
    use archivefs_core::launch::dolphin_profile_composition::inspect_dolphin_profile_guidance;
    let ready = build_ready_dolphin_fixture("profile-guidance-unknown");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let path = ready.fixture.path("guidance.json");
    std::fs::write(&path, b"[]").unwrap();
    let profile = ready
        .context
        .discovery
        .profiles
        .iter()
        .find(|p| p.profile_id == ready.profile_id)
        .unwrap();
    let report = inspect_dolphin_profile_guidance(
        &preview_identity(&plan),
        &candidate,
        profile,
        &ready.context.roots,
        &path,
    )
    .unwrap();
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default()
            .show(ctx, |ui| dolphin_profile_guidance::show_report(ui, &report));
    });
    assert!(rendered_text_contains(
        &output,
        "installed version: Unknown"
    ));
    assert!(rendered_text_contains(
        &output,
        "Apply profile (unsupported)"
    ));
    assert!(rendered_text_contains(
        &output,
        "User-supplied profile provenance is not authenticated"
    ));
    assert!(rendered_text_contains(
        &output,
        "Controller/accessory requirements are unverified"
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"[]");
    assert_eq!(report.plan.status,archivefs_core::launch::dolphin_profile_composition::DolphinProfileLaunchStatus::NeedsReview);
}

// --- PlayStation through RetroArch (owner 2026-12-05) -----------------------

#[test]
fn a_validated_psx_cue_bin_release_gets_a_retroarch_request() {
    use archivefs_core::launch::LaunchContainerKind;
    let mut candidate = ready_candidate();
    candidate.content = resolved_content("/library/PlayStation/Game.cue");
    candidate.content.container = Some(LaunchContainerKind::CueBin);
    let plan = plan_with(vec![candidate.clone()]);
    let request = retroarch_launch_request_unexplained(&plan, &candidate, None)
        .unwrap_or_else(|refusal| panic!("{}", refusal.message()));
    assert_eq!(
        request.selected_content_path,
        PathBuf::from("/library/PlayStation/Game.cue")
    );
    // Content that is not handed over as one file is still refused.
    candidate.content.container = Some(LaunchContainerKind::Archive);
    assert_eq!(
        retroarch_launch_request_unexplained(&plan, &candidate, None).err(),
        Some(RetroArchRequestRefusal::NotPlainFile)
    );
}

#[test]
fn a_refused_ready_retroarch_route_shows_its_own_reason_not_a_missing_duckstation() {
    // The Flatpak RetroArch is ready for this game but cannot be shown a game
    // lying in a broad location; DuckStation is not installed.
    let retroarch = flatpak_candidate("/mnt/Game.bin");
    let mut duckstation = ready_candidate();
    duckstation.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "missing".to_string(),
        profile_path: None,
    };
    duckstation.readiness = LaunchReadiness::Blocked;
    duckstation.preference = CandidatePreference::Undetermined;
    duckstation.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::NoInstallationCandidate,
        "No DuckStation installation was found",
    ));
    let mut input = plan_input(plan_with(vec![retroarch, duckstation]));
    let LaunchReadinessInput::Plan { retroarch, .. } = &mut input else {
        unreachable!()
    };
    *retroarch = Some(retroarch_launch_context(&flatpak_environment()));
    let GamerPlayAction::BlockedTyped(blocker) = gamer_play_action(&input) else {
        panic!("Play must be withheld");
    };
    assert_eq!(blocker.emulator.as_deref(), Some("RetroArch"));
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorSetupIncomplete);
    assert!(
        blocker
            .detail
            .starts_with("The Flatpak RetroArch can't start this game: ")
            && blocker.detail.contains("broad host location"),
        "{}",
        blocker.detail
    );
    assert!(
        !blocker.detail.contains("DuckStation"),
        "{}",
        blocker.detail
    );
}

#[test]
fn cue_bin_content_goes_only_to_duckstation() {
    use archivefs_core::launch::LaunchContainerKind;
    assert!(standalone_container_allowed(
        "duckstation",
        Some(LaunchContainerKind::CueBin)
    ));
    assert!(standalone_container_allowed(
        "duckstation",
        Some(LaunchContainerKind::PlainFile)
    ));
    for adapter in ["ppsspp", "pcsx2", "rpcs3", "xemu", "xenia", "mame"] {
        assert!(!standalone_container_allowed(
            adapter,
            Some(LaunchContainerKind::CueBin)
        ));
    }
    assert!(!standalone_container_allowed("duckstation", None));
}

#[test]
fn an_ambiguous_retroarch_launch_explains_the_choice_instead_of_saying_it_vanished() {
    use archivefs_core::launch::{
        LaunchExecutionError, LaunchPreflightError, LaunchPreflightErrorKind,
    };
    let error = LaunchExecutionError::Preflight(LaunchPreflightError {
        kind: LaunchPreflightErrorKind::ExecutableAmbiguous,
        detail: "more than one RetroArch program serves the selected profile: /home/u/.local/bin/retroarch, /usr/games/retroarch".into(),
    });
    let (message, technical) = super::launch_error_message(&error);
    assert!(
        message.contains("More than one RetroArch program"),
        "{message}"
    );
    assert!(message.contains("Emulator Setup"), "{message}");
    assert!(!message.contains("remove or rename"), "{message}");
    assert!(!message.contains("no longer available"), "{message}");
    assert!(
        technical.contains("/home/u/.local/bin/retroarch"),
        "{technical}"
    );
    assert!(technical.contains("/usr/games/retroarch"), "{technical}");
}

// -- controller setup (read-only, reuses core inspection) ----------------

fn pcsx2_ini(ready: &ReadyPcsx2Fixture) -> PathBuf {
    ready
        .context
        .discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == ready.profile_id)
        .unwrap()
        .configuration_path
        .join("PCSX2.ini")
}

fn pcsx2_controller_report(
    label: &str,
    ini: Option<&[u8]>,
) -> controller_readiness::ControllerReport {
    let ready = build_ready_pcsx2_fixture(label);
    let path = pcsx2_ini(&ready);
    match ini {
        Some(contents) => std::fs::write(&path, contents).unwrap(),
        None => std::fs::remove_file(&path).unwrap(),
    }
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let (_, job) = controller_readiness::pcsx2_job(&candidate, Some(&ready.context))
        .expect("PCSX2 candidate has controller evidence");
    let report = job();
    if let Some(contents) = ini {
        assert_eq!(
            std::fs::read(&path).unwrap(),
            contents,
            "settings must not be written"
        );
    }
    report
}

#[test]
fn controller_settings_pcsx2_default_sections_are_found_not_configured() {
    use controller_readiness::ControllerState;
    let report = pcsx2_controller_report(
        "controller-defaults",
        Some(b"[Pad]\nMultitapPort1 = false\n[Pad1]\nType = DualShock2\n[Pad2]\nType = None\n[USB1]\nType = None\n"),
    );
    assert_eq!(report.state, ControllerState::SettingsFound);
    assert_eq!(
        report.state.label(),
        "Controller settings found · bindings not verified"
    );
    assert!(
        report
            .detail
            .starts_with("Pad1: DualShock2 · Pad2: disabled · USB1: disabled."),
        "{}",
        report.detail
    );
    assert!(
        !report.detail.contains("Pad:"),
        "global [Pad] is not a port"
    );
    assert!(
        report
            .detail
            .contains("does not mean a controller was set up")
    );
    assert!(!report.state.label().to_lowercase().contains("configured"));
}

#[test]
fn controller_settings_pcsx2_disabled_usb_alone_is_not_active() {
    let report = pcsx2_controller_report(
        "controller-usb-none",
        Some(b"[USB1]\nType = None\n[USB2]\nType = none\n"),
    );
    assert_eq!(
        report.state,
        controller_readiness::ControllerState::NoActiveSettings
    );
    assert!(
        report.detail.contains("USB1: disabled · USB2: disabled"),
        "{}",
        report.detail
    );
}

#[test]
fn controller_settings_pcsx2_empty_or_untyped_sections_never_claim_bindings() {
    use controller_readiness::ControllerState;
    let empty = pcsx2_controller_report("controller-empty", Some(b"[Filenames]\n"));
    assert_eq!(empty.state, ControllerState::NoActiveSettings);
    let untyped = pcsx2_controller_report("controller-untyped", Some(b"[Pad1]\n"));
    assert_eq!(untyped.state, ControllerState::SettingsFound);
    assert!(
        untyped.detail.starts_with("Pad1: type not read"),
        "{}",
        untyped.detail
    );
    let missing = pcsx2_controller_report("controller-unreadable", None);
    assert_eq!(missing.state, ControllerState::Unknown);
}

#[test]
fn controller_settings_pcsx2_large_file_drops_type_and_says_so() {
    // Core retains a bounded number of unrecognised settings; on a real-size
    // PCSX2.ini the port Type is dropped and must read as unknown, never as
    // disabled or active.
    let mut ini = String::from("[Misc]\n");
    for n in 0..400 {
        ini.push_str(&format!("Filler{n} = 1\n"));
    }
    ini.push_str("[USB1]\nType = None\n");
    let report = pcsx2_controller_report("controller-large", Some(ini.as_bytes()));
    assert_eq!(
        report.state,
        controller_readiness::ControllerState::SettingsFound
    );
    assert!(
        report.detail.starts_with("USB1: type not read"),
        "{}",
        report.detail
    );
}

#[test]
fn controller_settings_unverified_formats_are_unknown() {
    let ready = build_ready_pcsx2_fixture("controller-unverified");
    let mut duckstation = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    duckstation.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "any".into(),
        profile_path: None,
    };
    assert_eq!(
        controller_readiness::unread_emulator(&duckstation),
        Some("DuckStation")
    );
    for emulator in ["DuckStation", "PPSSPP"] {
        let report = controller_readiness::unread_report(emulator);
        assert_eq!(report.state, controller_readiness::ControllerState::Unknown);
        assert!(report.detail.contains("does not read"));
    }
    // Other adapters show nothing; an unknown PCSX2 profile borrows nothing.
    let mut dolphin = duckstation.clone();
    dolphin.target = LaunchTarget::Standalone {
        adapter_id: "dolphin",
        profile_id: ready.profile_id.clone(),
        profile_path: None,
    };
    assert!(controller_readiness::unread_emulator(&dolphin).is_none());
    assert!(controller_readiness::pcsx2_job(&dolphin, Some(&ready.context)).is_none());
    let stranger = pcsx2_candidate("not-a-discovered-profile", &ready.content_path);
    assert!(controller_readiness::pcsx2_job(&stranger, Some(&ready.context)).is_none());
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    assert!(controller_readiness::pcsx2_job(&candidate, None).is_none());
}

#[test]
fn controller_setup_panel_renders_honest_scope_on_pcsx2_candidate() {
    let ready = build_ready_pcsx2_fixture("controller-setup-render");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let output = render(&pcsx2_plan_input(plan_with(vec![candidate]), ready.context));
    assert!(rendered_text_contains(&output, "Controller setup"));
}

#[test]
fn zipped_cartridge_play_is_ready_plain_and_blocked_with_cheats_or_playlist() {
    let mut zipped = request_for("/roms/Game.zip");
    zipped.expected_platform_id = "SNES".into();
    assert_eq!(zipped_play_block_reason(&zipped, false, false), None);
    let cheats = zipped_play_block_reason(&zipped, true, false).expect("blocked with cheats");
    assert!(cheats.contains("cheats and pokes aren't supported for zipped games"));
    let playlist = zipped_play_block_reason(&zipped, false, true).expect("blocked multi-disc");
    assert!(playlist.contains("multi-disc"));
    // A loose ROM keeps every workflow.
    let loose = request_for("/roms/Game.sfc");
    assert_eq!(zipped_play_block_reason(&loose, true, true), None);
    let mut upper = request_for("/roms/GAME.ZIP");
    upper.expected_platform_id = "SNES".into();
    assert!(is_zipped_cartridge_request(&upper));
    // Arcade/other platforms' ZIPs are native content: nothing changes.
    // An Amiga ZIP is a zipped floppy game: staged like a cartridge.
    let mut amiga = request_for("/roms/game.zip");
    amiga.expected_platform_id = "Amiga".into();
    assert!(is_zipped_cartridge_request(&amiga));
    for platform in ["Arcade", "MAME", "PlayStation"] {
        let mut native = request_for("/roms/game.zip");
        native.expected_platform_id = platform.into();
        assert!(!is_zipped_cartridge_request(&native), "{platform}");
        assert_eq!(
            zipped_play_block_reason(&native, true, true),
            None,
            "{platform}"
        );
    }
}

fn gba_candidate(
    target: LaunchTarget,
    readiness: LaunchReadiness,
    pref: CandidatePreference,
) -> LaunchCandidate {
    LaunchCandidate {
        target,
        readiness,
        preference: pref,
        blockers: Vec::new(),
        ..ready_candidate()
    }
}

fn standalone(adapter_id: &'static str) -> LaunchTarget {
    LaunchTarget::Standalone {
        adapter_id,
        profile_id: adapter_id.into(),
        profile_path: None,
    }
}

fn gba_plan(candidates: Vec<LaunchCandidate>) -> LaunchPlan {
    let mut plan = plan_with(candidates);
    plan.platform_id = Some("Game Boy Advance".into());
    plan
}

#[test]
fn gba_retroarch_moves_first_and_is_recommended_when_launchable() {
    use CandidatePreference::Undetermined;
    let plan = gba_plan(vec![
        gba_candidate(standalone("mgba"), LaunchReadiness::Ready, Undetermined),
        gba_candidate(standalone("other"), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
    ]);
    assert_eq!(super::recommended_gba_candidate(&plan, |_| true), Some(2));
    assert_eq!(
        super::candidate_display_order(&plan, |_| true),
        vec![2, 0, 1]
    );
}

#[test]
fn gba_order_is_unchanged_without_a_launchable_retroarch() {
    use CandidatePreference::Undetermined;
    let plan = gba_plan(vec![
        gba_candidate(standalone("mgba"), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
    ]);
    // RetroArch present but not launchable (not scanned/refused).
    assert_eq!(super::candidate_display_order(&plan, |_| false), vec![0, 1]);
    // RetroArch blocked.
    let blocked = gba_plan(vec![
        gba_candidate(standalone("mgba"), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Blocked, Undetermined),
    ]);
    assert_eq!(
        super::candidate_display_order(&blocked, |_| true),
        vec![0, 1]
    );
    // No RetroArch candidate at all.
    let none = gba_plan(vec![gba_candidate(
        standalone("mgba"),
        LaunchReadiness::Ready,
        Undetermined,
    )]);
    assert_eq!(super::candidate_display_order(&none, |_| true), vec![0]);
}

#[test]
fn explicit_or_remembered_choice_is_never_reordered_or_overridden() {
    use CandidatePreference::{Remembered, Undetermined};
    let plan = gba_plan(vec![
        gba_candidate(standalone("mgba"), LaunchReadiness::Ready, Remembered),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
    ]);
    assert_eq!(super::recommended_gba_candidate(&plan, |_| true), None);
    assert_eq!(super::candidate_display_order(&plan, |_| true), vec![0, 1]);
}

#[test]
fn other_platforms_keep_core_plan_order() {
    use CandidatePreference::Undetermined;
    let plan = plan_with(vec![
        gba_candidate(
            standalone("duckstation"),
            LaunchReadiness::Ready,
            Undetermined,
        ),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
    ]);
    assert_eq!(super::candidate_display_order(&plan, |_| true), vec![0, 1]);
}

#[test]
fn blocked_standalone_cards_follow_the_card_play_uses() {
    use CandidatePreference::{SoleEligible, Undetermined};
    // NES ZIP: a blocked native Mesen first in the plan, then RetroArch cores.
    let mut plan = plan_with(vec![
        gba_candidate(standalone("mesen"), LaunchReadiness::Blocked, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, SoleEligible),
    ]);
    plan.platform_id = Some("NES".into());
    assert_eq!(
        super::candidate_display_order(&plan, |_| true),
        vec![2, 1, 0]
    );
}

#[test]
fn a_remembered_choice_stays_first_even_when_blocked() {
    use CandidatePreference::{Remembered, Undetermined};
    let plan = plan_with(vec![
        gba_candidate(standalone("other"), LaunchReadiness::Blocked, Undetermined),
        gba_candidate(standalone("mesen"), LaunchReadiness::Blocked, Remembered),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
    ]);
    // Nothing usable stands out, so plan order, with the blocked
    // Remembered card kept ahead of the other blocked one.
    assert_eq!(
        super::candidate_display_order(&plan, |_| true),
        vec![1, 2, 0]
    );
}

#[test]
fn gba_recommendation_follows_the_sole_eligible_core_play_uses() {
    use CandidatePreference::{SoleEligible, Undetermined};
    let plan = gba_plan(vec![
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, SoleEligible),
    ]);
    assert_eq!(super::recommended_gba_candidate(&plan, |_| true), Some(1));
    assert_eq!(super::candidate_display_order(&plan, |_| true), vec![1, 0]);
}

#[test]
fn gba_sole_eligible_not_launchable_recommends_nothing() {
    use CandidatePreference::{SoleEligible, Undetermined};
    let plan = gba_plan(vec![
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, SoleEligible),
    ]);
    let sole_not_launchable = |c: &LaunchCandidate| c.preference != SoleEligible;
    assert_eq!(
        super::recommended_gba_candidate(&plan, sole_not_launchable),
        None
    );
    assert_eq!(
        super::candidate_display_order(&plan, sole_not_launchable),
        vec![0, 1]
    );
}

#[test]
fn gba_remembered_anywhere_recommends_nothing_even_with_sole_eligible() {
    use CandidatePreference::{Remembered, SoleEligible, Undetermined};
    let plan = gba_plan(vec![
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, Undetermined),
        gba_candidate(retroarch_target(), LaunchReadiness::Ready, SoleEligible),
        gba_candidate(standalone("mgba"), LaunchReadiness::Ready, Remembered),
    ]);
    assert_eq!(super::recommended_gba_candidate(&plan, |_| true), None);
}

#[test]
fn mame_driver_flags_do_not_withdraw_play_but_other_warnings_still_do() {
    let mame = |warnings: Vec<LaunchWarning>, readiness| LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "mame",
            profile_id: "mame:/x/mame".into(),
            profile_path: Some("/x/mame".into()),
        },
        content: LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some("/x/set".into()),
            requires_mount: false,
            provenance: "fixture".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings,
        readiness,
        preference: CandidatePreference::SoleEligible,
    };
    let flag = LaunchWarning::new(LaunchWarningKind::MameMachineFlagged, "sound imperfect");
    assert!(standalone_status_allows_request(&mame(
        vec![flag.clone()],
        LaunchReadiness::ReadyWithWarnings
    )));
    // The same flag on a candidate the planner labelled plain Ready.
    assert!(standalone_status_allows_request(&mame(
        vec![flag.clone()],
        LaunchReadiness::Ready
    )));
    // Clean Ready still works.
    assert!(standalone_status_allows_request(&mame(
        vec![],
        LaunchReadiness::Ready
    )));
    // Any other warning kind still withdraws Play.
    let other = LaunchWarning::new(LaunchWarningKind::FirmwarePresentUnverified, "bios");
    assert!(!standalone_status_allows_request(&mame(
        vec![flag.clone(), other.clone()],
        LaunchReadiness::ReadyWithWarnings
    )));
    // A blocker always wins.
    let mut blocked = mame(vec![flag.clone()], LaunchReadiness::ReadyWithWarnings);
    blocked.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::MameSetVerdictUnavailable,
        "x",
    ));
    assert!(!standalone_status_allows_request(&blocked));
    // Another adapter's MAME-style flag is not tolerated.
    let mut dolphin = mame(vec![flag], LaunchReadiness::ReadyWithWarnings);
    dolphin.target = LaunchTarget::Standalone {
        adapter_id: "dolphin",
        profile_id: "d".into(),
        profile_path: Some("/x/d".into()),
    };
    assert!(!standalone_status_allows_request(&dolphin));
}

// ---- Sega Pico: PicoDrive first, explicit defaults kept, controls follow the core ----

fn pico_core(core_stem: &str) -> LaunchTarget {
    LaunchTarget::RetroArchCore {
        profile: retroarch_profile(),
        core_stem: core_stem.to_string(),
        platform_id: "Sega Pico",
    }
}

/// The three cores the 2026-11-10 smoke test listed, in planner order
/// (alphabetical), with PicoDrive as the reviewed-preferred core.
fn smoke_test_pico_plan() -> LaunchPlan {
    use CandidatePreference::{SoleEligible, Undetermined};
    let mut plan = plan_with(vec![
        gba_candidate(
            pico_core("genesis_plus_gx"),
            LaunchReadiness::ReadyWithWarnings,
            Undetermined,
        ),
        gba_candidate(
            pico_core("genesis_plus_gx_wide"),
            LaunchReadiness::ReadyWithWarnings,
            Undetermined,
        ),
        gba_candidate(
            pico_core("picodrive"),
            LaunchReadiness::ReadyWithWarnings,
            SoleEligible,
        ),
    ]);
    plan.platform_id = Some("Sega Pico".into());
    plan.game_key = Some("unverified:sega-pico-test".into());
    plan
}

fn core_at(plan: &LaunchPlan, index: usize) -> &str {
    match &plan.candidates[index].target {
        LaunchTarget::RetroArchCore { core_stem, .. } => core_stem,
        LaunchTarget::Standalone { adapter_id, .. } => adapter_id,
    }
}

#[test]
fn sega_pico_picodrive_card_is_listed_first_and_alternatives_stay() {
    let plan = smoke_test_pico_plan();
    let order = super::candidate_display_order(&plan, |_| true);
    assert_eq!(order, vec![2, 0, 1]);
    assert_eq!(core_at(&plan, order[0]), "picodrive");
    // Genesis Plus GX cores remain listed as choices; nothing is removed or
    // re-ranked in the plan itself.
    assert_eq!(order.len(), 3);
    assert_eq!(
        plan.candidates[0].preference,
        CandidatePreference::Undetermined
    );
}

#[test]
fn sega_pico_order_leaves_a_blocked_picodrive_and_other_platforms_alone() {
    let mut plan = smoke_test_pico_plan();
    plan.candidates[2].readiness = LaunchReadiness::Blocked;
    assert_eq!(
        super::candidate_display_order(&plan, |_| true),
        vec![0, 1, 2]
    );
    // Other systems do not get the Pico rule; they get the general one, which
    // puts the card Play uses (here the Sole eligible core) first.
    let mut md = smoke_test_pico_plan();
    md.platform_id = Some("MegaDrive".into());
    assert_eq!(super::candidate_display_order(&md, |_| true), vec![2, 0, 1]);
}

/// Saves "Default for Sega Pico" on `core` through the real choice state and
/// preferences file, reloads it, and applies it to a fresh smoke-test plan.
fn plan_with_saved_pico_default(
    label: &str,
    core: &str,
) -> (
    LaunchPlan,
    Vec<archivefs_core::launch::launch_choice::LaunchPreference>,
) {
    use archivefs_core::launch::launch_choice as core_choice;
    let dir = std::env::temp_dir().join(format!(
        "emuwiz-pico-default-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("launch_preferences.json");
    let mut state = launch_choice::LaunchChoiceState::load_at(path.clone());
    let option_id = core_choice::launch_option_id(&pico_core(core));
    state.handle(launch_choice::LaunchChoiceAction::SetDefault(
        core_choice::LaunchPreference::system("Sega Pico", &option_id),
    ));
    let reloaded = launch_choice::LaunchChoiceState::load_at(path);
    let saved = reloaded.preferences.clone().expect("preferences readable");
    let mut plan = smoke_test_pico_plan();
    core_choice::apply(&mut plan, reloaded.inputs());
    let _ = std::fs::remove_dir_all(&dir);
    (plan, saved)
}

#[test]
fn sega_pico_default_saves_the_explicitly_selected_core() {
    use archivefs_core::launch::launch_choice as core_choice;
    for core in ["picodrive", "genesis_plus_gx"] {
        let (plan, saved) = plan_with_saved_pico_default(core, core);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].platform_id, "Sega Pico");
        assert_eq!(
            saved[0].option_id,
            core_choice::launch_option_id(&pico_core(core))
        );
        let remembered: Vec<&str> = (0..plan.candidates.len())
            .filter(|&i| plan.candidates[i].preference == CandidatePreference::Remembered)
            .map(|i| core_at(&plan, i))
            .collect();
        assert_eq!(
            remembered,
            vec![core],
            "only the selected core is the default"
        );
    }
}

#[test]
fn sega_pico_existing_user_default_stays_first_and_keeps_its_controls_note() {
    // A user who chose Genesis Plus GX keeps it: it is listed first, PicoDrive
    // stays available, and the controls note no longer claims PicoDrive's pen.
    let (plan, _) = plan_with_saved_pico_default("gpgx-kept", "genesis_plus_gx");
    let order = super::candidate_display_order(&plan, |_| true);
    assert_eq!(core_at(&plan, order[0]), "genesis_plus_gx");
    assert!(order.iter().any(|&i| core_at(&plan, i) == "picodrive"));
    let note = crate::emulator_setup::unverified_media::sega_pico_controls_note(&plan).unwrap();
    assert!(note.starts_with("Sega Pico with genesis_plus_gx"), "{note}");
    assert!(note.contains("choose the picodrive card"), "{note}");
    assert_ne!(
        note,
        crate::emulator_setup::unverified_media::SEGA_PICO_CONTROLS
    );
}

#[test]
fn sega_pico_controls_note_describes_picodrive_only_when_picodrive_is_selected() {
    use crate::emulator_setup::unverified_media::{SEGA_PICO_CONTROLS, sega_pico_controls_note};
    let plan = smoke_test_pico_plan();
    assert_eq!(
        sega_pico_controls_note(&plan).as_deref(),
        Some(SEGA_PICO_CONTROLS)
    );
    let (picked, _) = plan_with_saved_pico_default("pd-kept", "picodrive");
    assert_eq!(
        sega_pico_controls_note(&picked).as_deref(),
        Some(SEGA_PICO_CONTROLS)
    );
    // No PicoDrive installed: the first usable core is named, not PicoDrive's pen.
    let mut no_pd = smoke_test_pico_plan();
    no_pd.candidates.pop();
    let note = sega_pico_controls_note(&no_pd).unwrap();
    assert!(
        note.starts_with("Sega Pico with genesis_plus_gx:"),
        "{note}"
    );
    // Not a Pico plan: no note.
    no_pd.platform_id = Some("MegaDrive".into());
    assert_eq!(sega_pico_controls_note(&no_pd), None);
}

/// An emulator that can't start this game says why on its Launch card
/// ("Can't be chosen for this game" and its own reason), through the card
/// the page really draws, and offers no choice.
#[test]
fn an_emulator_that_cannot_start_the_game_says_why_on_its_launch_card() {
    const REASON: &str = "The copy of DuckStation you chose can't be found.";
    let mut blocked = ready_candidate();
    blocked.readiness = LaunchReadiness::Blocked;
    blocked.preference = CandidatePreference::Undetermined;
    blocked.blockers = vec![LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        REASON,
    )];
    blocked.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "duckstation:chosen-copy-unusable".into(),
        profile_path: None,
    };
    let plan = plan_with(vec![blocked]);
    assert!(!archivefs_core::launch::launch_choice::is_choosable(
        &plan,
        &plan.candidates[0]
    ));
    let mut retroarch_state = RetroArchLaunchState::default();
    let mut dolphin_state = DolphinLaunchState::default();
    let mut pcsx2_state = Pcsx2LaunchState::default();
    let mut standalone_state = StandaloneLaunchState::default();
    let mut whdload_state = AmigaWHDLoadLaunchState::default();
    let choices = launch_choice::LaunchChoiceState::default();
    let mut choice_action = None;
    let input = LaunchReadinessInput::Plan {
        plan: plan.clone(),
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    };
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_candidate(
                ui,
                &input,
                &plan,
                &plan.candidates[0],
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                &mut retroarch_state,
                &mut dolphin_state,
                &mut pcsx2_state,
                &mut standalone_state,
                None,
                &mut whdload_state,
                &choices,
                &mut choice_action,
            );
        });
    });
    assert!(rendered_text_contains(&output, launch_choice::CANT_CHOOSE));
    assert!(rendered_text_contains(
        &output,
        &format!("Can't start this game: {REASON}")
    ));
    assert!(choice_action.is_none());
}

#[test]
fn a_verified_bios_the_card_showed_stays_verified_in_a_request_built_after_the_press() {
    use archivefs_core::launch::Pcsx2ExpectedFirmware as Expected;
    let ready = build_ready_pcsx2_fixture("shown-firmware");
    let make = |expected_firmware| Pcsx2LaunchRequest {
        selected_content_path: PathBuf::from("/nonexistent/shown.iso"),
        expected_platform_id: PCSX2_SUPPORTED_PLATFORM_ID.to_string(),
        expected_game_key: PS2_SERIAL.to_string(),
        expected_ps2_serial: PS2_SERIAL.to_string(),
        profile_id: ready.profile_id.clone(),
        expected_executable: ready.executable.clone(),
        expected_user_directory_mode: Pcsx2UserDirectoryMode::DefaultNative,
        expected_firmware,
        expected_installation: archivefs_core::launch::installation::LaunchInstallation::Native,
    };
    // The fresh plan after the press says "PCSX2 chooses"; the card said verified.
    let mut fresh = TypedLaunchRequest::Pcsx2(make(Expected::EmulatorChooses), Vec::new());
    keep_shown_firmware(&mut fresh, Some(Expected::Verified));
    let TypedLaunchRequest::Pcsx2(request, _) = &fresh else {
        panic!("not a PCSX2 request");
    };
    assert_eq!(request.expected_firmware, Expected::Verified);
    // A card that showed "chooses", or nothing, changes nothing.
    let mut same = TypedLaunchRequest::Pcsx2(make(Expected::EmulatorChooses), Vec::new());
    keep_shown_firmware(&mut same, Some(Expected::EmulatorChooses));
    keep_shown_firmware(&mut same, None);
    let TypedLaunchRequest::Pcsx2(request, _) = &same else {
        panic!("not a PCSX2 request");
    };
    assert_eq!(request.expected_firmware, Expected::EmulatorChooses);
}

/// The card as a PS2 game shows it with a verified BIOS, and the same card
/// after the BIOS is gone and PCSX2 would choose one itself.
pub(crate) fn verified_and_choosing_inputs(
    label: &str,
) -> (
    LaunchReadinessInput,
    LaunchReadinessInput,
    Box<dyn std::any::Any>,
) {
    let ready = build_ready_pcsx2_fixture(label);
    let verified = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let mut chooses = verified.clone();
    chooses.firmware = FirmwareReadiness::EmulatorChooses;
    chooses.readiness = LaunchReadiness::ReadyWithWarnings;
    chooses.warnings = vec![LaunchWarning::new(
        LaunchWarningKind::Pcsx2ChoosesBios,
        "PCSX2 will choose a BIOS itself",
    )];
    // The folder with the program, the profile and the game must outlive the
    // cards: a card built from a deleted folder offers no Play.
    (
        pcsx2_plan_input(pcsx2_plan_with(vec![verified]), ready.context.clone()),
        pcsx2_plan_input(pcsx2_plan_with(vec![chooses]), ready.context.clone()),
        Box::new(ready),
    )
}

/// A PlayStation 2 game played from its ZIP carries the very BIOS answer a
/// normal Play of the same game does, and a BIOS nobody checked starts nothing.
#[test]
fn a_zip_start_asks_the_same_bios_question_as_a_normal_play() {
    let (verified, chooses, _kept) = verified_and_choosing_inputs("zip-same-bios");
    for input in [&verified, &chooses] {
        assert_eq!(
            zip_pcsx2_firmware(input).ok(),
            pcsx2_firmware_shown(input),
            "the ZIP start and the normal Play must read the same card"
        );
    }
    assert_eq!(
        zip_pcsx2_firmware(&verified),
        Ok(Pcsx2ExpectedFirmware::Verified)
    );
    assert_eq!(
        zip_pcsx2_firmware(&chooses),
        Ok(Pcsx2ExpectedFirmware::EmulatorChooses)
    );
    // A BIOS that is missing: refused in words, and Emulator Setup is named.
    let ready = build_ready_pcsx2_fixture("zip-no-bios");
    let mut missing = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    missing.firmware = FirmwareReadiness::Missing;
    let input = pcsx2_plan_input(pcsx2_plan_with(vec![missing]), ready.context.clone());
    let refused = zip_pcsx2_firmware(&input).unwrap_err();
    assert!(refused.contains("Emulator Setup"), "{refused}");
    assert!(refused.contains("Nothing was unpacked"), "{refused}");
}

/// The plan the real planner builds for a PS2 game kept in a ZIP carries its
/// PCSX2 candidate with the BIOS state, so a ZIP start can read it; the ordinary
/// Play is not offered from the same plan.
#[test]
fn the_plan_for_a_ps2_zip_carries_the_pcsx2_candidate_with_its_bios_state() {
    use archivefs_core::launch::{
        CanonicalIdentityStatus, ResolvedIdentity, StandaloneProfileInput, build_launch_plan,
    };
    let ready = build_ready_pcsx2_fixture("zip-plan");
    let content = LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::Archive),
        resolved_path: Some(PathBuf::from("/made-up/Made Up.zip")),
        requires_mount: true,
        provenance: "a ZIP".into(),
    };
    let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: PCSX2_SUPPORTED_PLATFORM_ID.to_string(),
        game_key: PS2_SERIAL.to_string(),
    });
    let environment = RetroArchEnvironmentReport {
        format_version: 1,
        profiles: Vec::new(),
        diagnostics: Vec::new(),
    };
    for (bios, expected) in [
        (FirmwareReadiness::Verified, Pcsx2ExpectedFirmware::Verified),
        (
            FirmwareReadiness::EmulatorChooses,
            Pcsx2ExpectedFirmware::EmulatorChooses,
        ),
    ] {
        let plan = build_launch_plan(
            &identity,
            &content,
            &[StandaloneProfileInput {
                adapter_id: "pcsx2",
                profile_id: ready.profile_id.clone(),
                profile_path: None,
                eligible: true,
                firmware: bios,
            }],
            &environment,
            &[],
        );
        let input = pcsx2_plan_input(plan, ready.context.clone());
        assert_eq!(zip_pcsx2_firmware(&input), Ok(expected));
        assert_eq!(
            pcsx2_firmware_shown(&input),
            None,
            "an ordinary Play is not offered for a ZIP"
        );
    }
}

/// The claim of a Play comes only from the plan the start is built from:
/// the same game and a candidate of the chosen program. A plan for another
/// game, another program, or no plan at all takes no claim, so such a start
/// never uses the one-time choice up.
#[test]
fn a_play_takes_the_one_time_choice_only_from_its_own_plan() {
    use archivefs_core::launch::launch_choice::{LaunchOnceChoice, launch_option_id};
    let candidate = ready_candidate();
    let option = launch_option_id(&candidate.target);
    let input = plan_input(plan_with(vec![candidate]));
    let once = |game: &str, option: &str| LaunchOnceChoice {
        platform_id: "PSX".into(),
        game_key: game.into(),
        option_id: option.into(),
    };
    assert_eq!(
        use_claim(&input, Some(&once("SLUS-00001", &option))),
        Some(launch_choice::UseClaim {
            game_key: "SLUS-00001".into(),
            option_id: option.clone(),
        })
    );
    assert_eq!(use_claim(&input, Some(&once("OTHER", &option))), None);
    assert_eq!(
        use_claim(&input, Some(&once("SLUS-00001", "standalone/other/1"))),
        None
    );
    assert_eq!(use_claim(&input, None), None);
    assert_eq!(
        use_claim(
            &LaunchReadinessInput::EvidenceNotLoaded,
            Some(&once("SLUS-00001", &option))
        ),
        None,
        "a route without a plan"
    );
}

fn dolphin_request_for_claims(label: &str) -> (DolphinLaunchRequest, ReadyDolphinFixture) {
    let ready = build_ready_dolphin_fixture(label);
    let missing = PathBuf::from("/nonexistent/dolphin-claim-fixture-9f31.iso");
    let request = DolphinLaunchRequest {
        selected_content_path: missing,
        expected_game_id: "GALE01".to_string(),
        profile_id: ready.profile_id.clone(),
        expected_executable: ready.executable.clone(),
        expected_user_directory_mode: DolphinUserDirectoryMode::ExplicitRoot(
            ready.profile_root.clone(),
        ),
    };
    (request, ready)
}

/// Dolphin replaces a start in preparation: the second start, made by a
/// button with nothing on offer, is never credited with the first's claim.
/// A start that has started hands its claim over exactly once; a failed one
/// (here: the real worker refusing a missing file) drops it.
#[test]
fn a_direct_dolphin_start_neither_inherits_nor_keeps_an_older_claim() {
    use launch_choice::ClaimedStart;
    let claim = |game: &str| launch_choice::UseClaim {
        game_key: game.into(),
        option_id: "standalone/dolphin/p".into(),
    };
    let (request, _ready) = dolphin_request_for_claims("claim-direct");
    let mut state = DolphinLaunchState::default();
    state.offer_claim(Some(claim("A")));
    state.start(request.clone());
    state.offer_claim(None);
    assert_eq!(state.claim, Some(claim("A")));
    // A direct start: nothing on offer, so the first start's claim is gone.
    state.start(request);
    assert_eq!(state.claim, None);
    wait_until_dolphin_not_starting(&mut state);
    assert!(
        state.take_success().is_none(),
        "a refused start uses nothing up"
    );
}

#[test]
fn a_dolphin_that_started_and_closed_hands_its_claim_over_once() {
    use launch_choice::ClaimedStart;
    let ready = build_ready_dolphin_fixture("claim-exited");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let mut process = spawn_test_dolphin_process(
        "/bin/sh",
        &["-c", "exit 0"],
        &ready.content_path,
        &ready.profile_id,
    );
    wait_until_dolphin_exited(&mut process);
    let claim = launch_choice::UseClaim {
        game_key: "A".into(),
        option_id: "standalone/dolphin/p".into(),
    };
    let mut state = DolphinLaunchState {
        claim: Some(claim.clone()),
        offer: None,
        tracked: Some((
            key,
            DolphinLaunchStage::Exited {
                process,
                stop: Default::default(),
            },
        )),
    };
    assert_eq!(state.take_success(), Some(claim));
    assert_eq!(state.take_success(), None);
}

/// The claim comes from the candidate the Play really starts, not from some
/// candidate of the plan: with A and B and the one-time choice naming B, a
/// Play that starts A takes no claim (the choice stays); a Play that starts
/// B does.
#[test]
fn a_play_claims_the_choice_only_for_the_candidate_it_starts() {
    use archivefs_core::launch::launch_choice::{LaunchOnceChoice, launch_option_id};
    let mut a = ready_candidate();
    let mut b = ready_candidate();
    b.target = LaunchTarget::Standalone {
        adapter_id: "dolphin",
        profile_id: "b".into(),
        profile_path: Some("/profiles/b".into()),
    };
    a.preference = CandidatePreference::Undetermined;
    b.preference = CandidatePreference::Undetermined;
    let option_b = launch_option_id(&b.target);
    let once_b = LaunchOnceChoice {
        platform_id: "PSX".into(),
        game_key: "SLUS-00001".into(),
        option_id: option_b.clone(),
    };
    let plan = plan_with(vec![a.clone(), b.clone()]);
    let mut starts_a = std::collections::BTreeSet::new();
    starts_a.insert(launch_option_id(&a.target));
    // Only A gives a request: that Play starts A, B's choice is not claimed.
    let started = the_started_candidate(&plan, |c| starts_a.contains(&launch_option_id(&c.target)))
        .expect("one candidate starts");
    assert_eq!(
        launch_option_id(&started.target),
        launch_option_id(&a.target)
    );
    assert_eq!(card_claim(&plan, started, Some(&once_b)), None);
    // Both give a request: no single candidate, so no claim at all.
    assert!(the_started_candidate(&plan, |_| true).is_none());
    // Only B: claimed.
    let started = the_started_candidate(&plan, |c| launch_option_id(&c.target) == option_b)
        .expect("one candidate starts");
    assert_eq!(
        card_claim(&plan, started, Some(&once_b)),
        Some(launch_choice::UseClaim {
            game_key: "SLUS-00001".into(),
            option_id: option_b,
        })
    );
    // The same for a card: the claim is the card's own candidate or nothing.
    assert_eq!(card_claim(&plan, &a, Some(&once_b)), None);
}

fn claim_a() -> launch_choice::UseClaim {
    launch_choice::UseClaim {
        game_key: "A".into(),
        option_id: "standalone/x/a".into(),
    }
}

/// Slow starts (owner point, ORACLE 2026-12-24): while the worker is still
/// preparing, polls keep the claim of the start; when it succeeds the claim is
/// handed over once. RetroArch: the worker is held back through a channel.
#[test]
fn a_slow_retroarch_start_keeps_its_claim_until_it_succeeds() {
    use launch_choice::ClaimedStart;
    let plan = plan_with(vec![ready_candidate()]);
    let request = retroarch_launch_request(&plan, &plan.candidates[0], None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let (sender, receiver) = mpsc::channel();
    let mut state = RetroArchLaunchState {
        tracked: Some((key, RetroArchLaunchStage::Starting { receiver })),
        claim: Some(claim_a()),
        ..Default::default()
    };
    for _ in 0..4 {
        state.poll();
        assert_eq!(state.claim, Some(claim_a()), "still preparing");
        assert!(state.take_success().is_none());
    }
    sender
        .send(Ok(spawn_test_process("/bin/sleep", &["1"])))
        .unwrap();
    state.poll();
    assert_eq!(state.take_success(), Some(claim_a()));
    assert_eq!(state.take_success(), None);
}

#[test]
fn a_slow_retroarch_cheat_start_keeps_its_claim_while_preparing() {
    use launch_choice::ClaimedStart;
    let plan = plan_with(vec![ready_candidate()]);
    let request = retroarch_launch_request(&plan, &plan.candidates[0], None).unwrap();
    let key = RetroArchLaunchKey::from_request(&request);
    let (_sender, receiver) = mpsc::channel();
    let mut state = RetroArchLaunchState {
        tracked: Some((key, RetroArchLaunchStage::StartingCheats { receiver })),
        claim: Some(claim_a()),
        ..Default::default()
    };
    for _ in 0..4 {
        state.poll();
    }
    assert_eq!(state.claim, Some(claim_a()));
    assert!(state.take_success().is_none());
}

#[test]
fn a_slow_dolphin_start_keeps_its_claim_until_it_succeeds() {
    use launch_choice::ClaimedStart;
    let ready = build_ready_dolphin_fixture("claim-slow");
    let candidate = dolphin_candidate(&ready.profile_id, &ready.content_path);
    let plan = dolphin_plan_with(vec![candidate.clone()], "GALE01");
    let request = dolphin_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = DolphinLaunchKey::from_request(&request);
    let (sender, receiver) = mpsc::channel();
    let mut state = DolphinLaunchState {
        tracked: Some((key, DolphinLaunchStage::Starting { receiver })),
        claim: Some(claim_a()),
        ..Default::default()
    };
    for _ in 0..4 {
        state.poll();
        assert_eq!(state.claim, Some(claim_a()), "still preparing");
        assert!(state.take_success().is_none());
    }
    let process =
        spawn_test_dolphin_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    sender.send(Ok(process)).unwrap();
    state.poll();
    assert_eq!(state.take_success(), Some(claim_a()));
    assert_eq!(state.take_success(), None);
}

#[test]
fn a_slow_pcsx2_start_keeps_its_claim_until_it_succeeds() {
    use launch_choice::ClaimedStart;
    let ready = build_ready_pcsx2_fixture("claim-slow");
    let candidate = pcsx2_candidate(&ready.profile_id, &ready.content_path);
    let plan = pcsx2_plan_with(vec![candidate.clone()]);
    let request = pcsx2_launch_request(&plan, &candidate, &ready.context).unwrap();
    let key = Pcsx2LaunchKey::from_request(&request);
    let (sender, receiver) = mpsc::channel();
    let mut state = Pcsx2LaunchState {
        tracked: Some((key, Pcsx2LaunchStage::Starting { receiver })),
        claim: Some(claim_a()),
        ..Default::default()
    };
    for _ in 0..4 {
        state.poll();
        assert_eq!(state.claim, Some(claim_a()), "still preparing");
        assert!(state.take_success().is_none());
    }
    let process =
        spawn_test_pcsx2_process("/bin/sleep", &["1"], &ready.content_path, &ready.profile_id);
    sender.send(Ok(process)).unwrap();
    state.poll();
    assert_eq!(state.take_success(), Some(claim_a()));
    assert_eq!(state.take_success(), None);
}

/// RetroArch's Play waits while a kept disk is being moved, for a game that is
/// played from one, and the refusal from any other page is said in words.
#[test]
fn retroarch_play_waits_while_a_kept_disk_is_being_moved() {
    let ctx = egui::Context::default();
    let texts = |state: &mut RetroArchLaunchState, request: &RetroArchLaunchRequest| {
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_launch_action(ui, state, request.clone(), None);
            });
        });
        format!("{:?}", output.shapes)
    };
    let mut disk = request_for("/made-up/Game.d64");
    disk.expected_platform_id = "Commodore 64".into();
    let other = request_for("/made-up/Game.bin");
    let mut state = RetroArchLaunchState {
        kept_disk_moving: true,
        ..Default::default()
    };
    let shown = texts(&mut state, &disk);
    assert!(shown.contains(kept_disk::PLAY_WAITS), "{shown}");
    assert!(!shown.contains("Launch RetroArch"), "{shown}");
    assert!(texts(&mut state, &other).contains("Launch RetroArch"));
    state.kept_disk_moving = false;
    assert!(texts(&mut state, &disk).contains("Launch RetroArch"));

    let refused = archivefs_core::launch::kept_disk_turns::START_WAITS;
    let error =
        LaunchExecutionError::Spawn(LaunchSpawnError::Spawn(std::io::Error::other(refused)));
    assert_eq!(launch_error_message(&error).0, refused);
}

/// The page that shows both tells each about the other, every frame.
#[test]
fn the_page_tells_retroarch_and_the_kept_disk_about_each_other() {
    let key = RetroArchLaunchKey::from_request(&request_for("/made-up/Game.bin"));
    let (_starting, receiver) = std::sync::mpsc::channel();
    let mut retroarch = RetroArchLaunchState {
        tracked: Some((key, RetroArchLaunchStage::Starting { receiver })),
        ..Default::default()
    };
    let mut standalone = StandaloneLaunchState::default();
    let input = LaunchReadinessInput::DosBoxReview;
    let frame = |retroarch: &mut RetroArchLaunchState, standalone: &mut StandaloneLaunchState| {
        render_with_states(
            &input,
            retroarch,
            &mut DolphinLaunchState::default(),
            &mut Pcsx2LaunchState::default(),
            standalone,
        );
    };
    frame(&mut retroarch, &mut standalone);
    assert!(standalone.retroarch_busy && !retroarch.kept_disk_moving);

    retroarch.tracked = None;
    let (_moving, wait) = std::sync::mpsc::channel::<()>();
    standalone.kept_disk.begin(
        &egui::Context::default(),
        PathBuf::from("/made-up/Game.adf"),
        "Moving…",
        move || {
            let _ = wait.recv();
            (None, kept_disk::Shown::unavailable("made up"))
        },
    );
    frame(&mut retroarch, &mut standalone);
    assert!(!standalone.retroarch_busy && retroarch.kept_disk_moving);
}

/// Every route that turns a Play into a claim, against every way a start
/// can end: the choice is used up only by a start that really started with
/// this game and this program; a refused or failed start, another game and
/// another program leave it standing.
///
/// Routes that share one claim rule are listed once: the Play of the Library
/// card, Game Details, Big Picture and Gamer View all go through `use_claim`
/// on the plan they were built from; the Launch page's own buttons go through
/// `card_claim` on their candidate. Not reachable here (named, not left out):
/// a disc ZIP (its process names its own game and program, tested with the
/// xemu start) and a prepared copy / "RetroArch is still open" (a refused
/// start of the real state, tested by the kept-disk tests).
#[test]
fn the_choice_is_used_up_only_by_a_started_play_on_every_route() {
    use archivefs_core::launch::launch_choice::{LaunchOnceChoice, launch_option_id};
    #[derive(Clone, Copy, Debug)]
    enum Ends {
        Started,
        Refused,
        Failed,
    }
    #[derive(Clone, Copy, Debug)]
    enum Which {
        SameGameSameProgram,
        OtherGame,
        OtherProgram,
    }
    let candidate = ready_candidate();
    let option = launch_option_id(&candidate.target);
    let other_option = "standalone/other/1".to_owned();
    let plan = plan_with(vec![candidate.clone()]);
    let input = plan_input(plan.clone());
    let by_play = |once: Option<&LaunchOnceChoice>| use_claim(&input, once);
    let by_button = |once: Option<&LaunchOnceChoice>| card_claim(&plan, &candidate, once);
    type ClaimOf<'a> = &'a dyn Fn(Option<&LaunchOnceChoice>) -> Option<launch_choice::UseClaim>;
    // The cheat starts offer the same claim to their real launch state,
    // which adopts it at the start entry; what it then holds is the claim.
    let by_retroarch_cheats = |once: Option<&LaunchOnceChoice>| {
        use launch_choice::ClaimedStart;
        let mut state = RetroArchLaunchState::default();
        state.offer_claim(use_claim(&input, once));
        state.adopt_offer();
        state.claim.take()
    };
    let by_pcsx2_cheats = |once: Option<&LaunchOnceChoice>| {
        use launch_choice::ClaimedStart;
        let mut state = Pcsx2LaunchState::default();
        state.offer_claim(use_claim(&input, once));
        state.adopt_offer();
        state.claim.take()
    };
    let routes: [(&str, ClaimOf); 4] = [
        (
            "Play (Library, Game Details, Big Picture, Gamer View)",
            &by_play,
        ),
        ("Launch page button", &by_button),
        ("RetroArch start with cheats", &by_retroarch_cheats),
        ("PCSX2 start with cheats", &by_pcsx2_cheats),
    ];
    for (route, claim_of) in routes {
        for which in [
            Which::SameGameSameProgram,
            Which::OtherGame,
            Which::OtherProgram,
        ] {
            for ends in [Ends::Started, Ends::Refused, Ends::Failed] {
                let once = LaunchOnceChoice {
                    platform_id: "PSX".into(),
                    game_key: match which {
                        Which::OtherGame => "OTHER".into(),
                        _ => "SLUS-00001".into(),
                    },
                    option_id: match which {
                        Which::OtherProgram => other_option.clone(),
                        _ => option.clone(),
                    },
                };
                let mut choices = launch_choice::LaunchChoiceState::default();
                choices.handle(launch_choice::LaunchChoiceAction::UseOnce(once));
                let claim = claim_of(choices.once.as_ref());
                if let Some(claim) = claim
                    && matches!(ends, Ends::Started)
                {
                    choices.used_by_success(&claim);
                }
                let used_up = choices.once.is_none();
                let expected =
                    matches!(which, Which::SameGameSameProgram) && matches!(ends, Ends::Started);
                assert_eq!(
                    used_up, expected,
                    "{route}: {which:?}, start {ends:?}: used up {used_up}"
                );
            }
        }
    }
}

/// A card names the emulator the way a person knows it, and two copies of
/// one emulator say which is which (never an internal id as the name).
#[test]
fn a_card_names_the_emulator_and_tells_two_copies_apart() {
    let standalone =
        |adapter: &'static str, id: &str, path: Option<&str>| LaunchTarget::Standalone {
            adapter_id: adapter,
            profile_id: id.into(),
            profile_path: path.map(PathBuf::from),
        };
    let name = |target: &LaunchTarget| target_labels(target).0;
    assert_eq!(
        name(&standalone("duckstation", "duckstation-native", None)),
        "DuckStation"
    );
    assert_eq!(
        name(&standalone(
            "pcsx2",
            "pcsx2-flatpak-1",
            Some("/home/user/.var/app/x")
        )),
        "PCSX2 (Flatpak, settings in /home/user/.var/app/x)"
    );
    assert_eq!(
        name(&standalone("vice", "vice:native:/opt/vice/x64sc", None)),
        "VICE (program at /opt/vice/x64sc)"
    );
    // Two AppImages are two different names.
    assert_ne!(
        name(&standalone(
            "dolphin",
            "dolphin-appimage:/a/Dolphin.AppImage",
            None
        )),
        name(&standalone(
            "dolphin",
            "dolphin-appimage:/b/Dolphin.AppImage",
            None
        ))
    );
    // An unknown adapter is shown as it is, never hidden.
    assert_eq!(name(&standalone("brandnew", "x", None)), "brandnew");
}

/// A PCSX2 start with cheats runs through its own state: it reports its phase
/// (preparing, then refused) and its claim goes with it; a refused one never
/// uses the one-time choice up, and the plain start's old stage does not count.
#[cfg(target_os = "linux")]
#[test]
fn a_pcsx2_cheat_start_takes_the_offered_claim_and_a_refusal_drops_it() {
    use launch_choice::{ClaimedStart, StartPhase};
    let ready = build_ready_pcsx2_fixture("cheat-claim");
    let request = Pcsx2LaunchRequest {
        selected_content_path: PathBuf::from("/nonexistent/cheat.iso"),
        expected_platform_id: PCSX2_SUPPORTED_PLATFORM_ID.to_string(),
        expected_game_key: PS2_SERIAL.to_string(),
        expected_ps2_serial: PS2_SERIAL.to_string(),
        profile_id: ready.profile_id.clone(),
        expected_executable: ready.executable.clone(),
        expected_user_directory_mode: Pcsx2UserDirectoryMode::DefaultNative,
        expected_firmware: archivefs_core::launch::Pcsx2ExpectedFirmware::EmulatorChooses,
        expected_installation: archivefs_core::launch::installation::LaunchInstallation::Native,
    };
    let mut state = Pcsx2LaunchState::default();
    assert_eq!(state.start_phase(), StartPhase::Idle);
    // The offer is taken at the start of the cheat start, as a plain start does.
    state.offer_claim(Some(claim_a()));
    state.adopt_offer();
    state.offer_claim(None);
    let (_keep, receiver) = mpsc::channel();
    state.cheats.set_for_test(request.clone(), Some(receiver));
    assert_eq!(state.start_phase(), StartPhase::Starting);
    assert!(state.take_success().is_none(), "still preparing");
    assert_eq!(state.claim, Some(claim_a()), "kept while preparing");
    // Refused: no success, and the claim goes; the choice stays.
    state.cheats.set_for_test(request, None);
    assert_eq!(state.start_phase(), StartPhase::Failed);
    assert!(state.take_success().is_none());
    assert!(state.claim.is_none());
}

/// The Playing Library's MAME start takes the claim its page offered (and a
/// start with nothing on offer clears an older one); a refusal drops it and
/// the choice stands.
#[test]
fn a_mame_library_start_takes_the_offered_claim_and_a_refusal_drops_it() {
    use launch_choice::{ClaimedStart, StartPhase};
    let mut state = StandaloneLaunchState::default();
    state.offer_claim(Some(claim_a()));
    state.start_mame_revalidated(PathBuf::from("/nonexistent/mame-claim.zip"), || {
        Err("refused".into())
    });
    assert_eq!(state.claim, Some(claim_a()), "adopted at the start");
    let mut frames = 0;
    while state.start_phase() == StartPhase::Starting && frames < 600 {
        state.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
        frames += 1;
    }
    assert_eq!(state.start_phase(), StartPhase::Failed);
    assert!(state.take_success().is_none());
    assert!(state.claim.is_none(), "a refused start drops its claim");
    // Nothing on offer: the next start inherits nothing.
    let mut second = StandaloneLaunchState {
        claim: Some(claim_a()),
        ..Default::default()
    };
    second.start_mame_revalidated(PathBuf::from("/nonexistent/mame-claim2.zip"), || {
        Err("refused".into())
    });
    assert!(second.claim.is_none());
}

/// A start refused because one is already running drops what was offered for
/// it: a later start can never use up another game's one-time choice.
#[test]
fn a_refused_start_drops_its_offered_claim() {
    use launch_choice::{ClaimedStart, StartPhase};
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let mut state = StandaloneLaunchState::default();
    state.offer_claim(Some(claim_a()));
    state.start_mame_revalidated(PathBuf::from("/nonexistent/mame-first.zip"), move || {
        let _ = wait.recv();
        Err("refused".into())
    });
    assert!(state.is_active());
    let other = launch_choice::UseClaim {
        game_key: "another".into(),
        option_id: "standalone/mame/mame:/x/mame".into(),
    };
    state.offer_claim(Some(other));
    state.start_mame_revalidated(PathBuf::from("/nonexistent/mame-second.zip"), || {
        Err("refused".into())
    });
    assert_eq!(
        state.claim,
        Some(claim_a()),
        "the running start keeps its own"
    );
    assert!(
        state.offer_slot().is_none(),
        "the refused start left its offer behind"
    );
    drop(release);
    let mut frames = 0;
    while state.start_phase() == StartPhase::Starting && frames < 600 {
        state.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
        frames += 1;
    }
}

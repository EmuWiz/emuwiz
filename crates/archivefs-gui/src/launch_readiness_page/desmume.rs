//! Selected Nintendo DS launch through Core's native DeSmuME preflight.
use super::*;
use archivefs_core::launch::process_spawn::{CapturedFileIdentity, WatchedProcess};
use archivefs_core::launch::{
    DesmumeLaunchRequest, DesmumeProfileDiscoveryRoots, discover_desmume_profiles,
    preflight_desmume_launch, resolve_desmume_native_launch_binding, spawn_desmume,
};
use archivefs_core::platform_evidence_fusion::FusionOutcome;
use std::io::Read;

/// Shown wherever DeSmuME Play is offered: the identity is the cartridge's own
/// header game code, not a catalogue or DAT proof.
pub(crate) const LIMITATION: &str = "Local cartridge identity (the game code in the .nds header), not DAT-verified. DeSmuME is only started; EmuWiz cannot confirm the game runs.";

#[derive(Clone)]
pub(crate) struct Request {
    plan: LaunchPlan,
    candidate: LaunchCandidate,
    content_identity: CapturedFileIdentity,
}

impl Request {
    fn offer(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Result<Self, String> {
        if !matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "desmume",
                ..
            }
        ) {
            return Err("The selected candidate is not native DeSmuME.".into());
        }
        if candidate.readiness != LaunchReadiness::Ready
            || !candidate.blockers.is_empty()
            || !candidate.warnings.is_empty()
            || candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
        {
            return Err("Only a ready, direct Nintendo DS cartridge can launch in DeSmuME. Resolve the listed blockers first.".into());
        }
        if plan.platform_id.as_deref() != Some("Nintendo DS") || plan.game_key.is_none() {
            return Err("A verified Nintendo DS identity is required. Recheck this game.".into());
        }
        let path = candidate
            .content
            .resolved_path
            .as_deref()
            .ok_or("No direct Nintendo DS cartridge path is available.")?;
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("nds"))
        {
            return Err(
                "DeSmuME accepts only a direct .nds file; archives are unsupported.".into(),
            );
        }
        Ok(Self {
            plan: plan.clone(),
            candidate: candidate.clone(),
            content_identity: super::row_link::offered(path, capture)?,
        })
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (
            self.candidate
                .content
                .resolved_path
                .clone()
                .unwrap_or_default(),
            "desmume".into(),
        )
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        self.execute_with_roots(DesmumeProfileDiscoveryRoots::from_environment())
    }

    fn execute_with_roots(
        self,
        roots: DesmumeProfileDiscoveryRoots,
    ) -> Result<WatchedProcess, String> {
        let LaunchTarget::Standalone { profile_id, .. } = &self.candidate.target else {
            return Err("DeSmuME profile binding is no longer available.".into());
        };
        let path = self
            .candidate
            .content
            .resolved_path
            .as_ref()
            .ok_or("Nintendo DS cartridge path is unavailable.")?;
        let profile = discover_desmume_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| &profile.profile_id == profile_id)
            .ok_or_else(|| {
                archivefs_core::launch::stop_cause::refused(
                    archivefs_core::launch::stop_cause::StopCause::EmulatorMissing,
                    "The selected DeSmuME profile was not rediscovered. Recheck emulator setup.",
                )
            })?;
        let binding =
            resolve_desmume_native_launch_binding(&profile).map_err(|error| error.detail)?;
        let request = DesmumeLaunchRequest {
            selected_content_path: path.clone(),
            expected_platform_id: "Nintendo DS".into(),
            expected_game_key: self.plan.game_key.ok_or_else(|| {
                archivefs_core::launch::stop_cause::refused(
                    archivefs_core::launch::stop_cause::StopCause::IdentityUnknown,
                    "Game identity is unresolved.",
                )
            })?,
            profile_id: profile_id.clone(),
            expected_executable: binding.executable.clone(),
            content_identity: self.content_identity,
            executable_identity: capture(&binding.executable)?,
        };
        let identity = fresh_identity(path, &request.expected_game_key, &request.content_identity)?;
        let command = preflight_desmume_launch(&request, &roots, &identity).map_err(|error| {
            let text = format!(
                "DeSmuME was not started: {}. Recheck this game and emulator profile.",
                error.detail
            );
            archivefs_core::launch::stop_cause::said(&error, text)
        })?;
        spawn_desmume(&command).map_err(|error| format!("DeSmuME could not start: {error}"))
    }
}

/// The game file's identity: through the shared link gate when the row
/// involves a library link, otherwise a regular file that is not a link.
fn content_capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    match archivefs_core::launch::linked_content::linked_file_identity(path) {
        Some(linked) => linked,
        None => capture(path),
    }
}

fn capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("DeSmuME content or executable is not a regular non-symlink file.".into());
    }
    Ok(CapturedFileIdentity::capture(&metadata))
}

fn cartridge_code(path: &Path, authorized_file: &CapturedFileIdentity) -> Result<String, String> {
    let (mut file, opened) = archivefs_core::launch::linked_content::open_content_file(path)
        .map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameFileMissing,
                format!("Nintendo DS cartridge could not be opened: {error}"),
            )
        })?;
    if opened != *authorized_file {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "Nintendo DS cartridge changed during identity inspection.",
        ));
    }
    let mut header = [0_u8; 0x200];
    file.read_exact(&mut header)
        .map_err(|_| "Nintendo DS cartridge header is incomplete.")?;
    let code = &header[0x0c..0x10];
    if !code
        .iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        || content_capture(path)? != *authorized_file
    {
        return Err("Nintendo DS cartridge identity is invalid or changed.".into());
    }
    Ok(format!("NTR-{}", String::from_utf8_lossy(code)))
}

pub(crate) fn selected_identity(
    path: &Path,
    report: &crate::selected_evidence_page::SelectedEvidenceReport,
    freshness: archivefs_core::launch::EvidenceFreshness,
) -> Option<CanonicalIdentityStatus> {
    if freshness.is_incomplete()
        || report.path != path
        || report.game_identity_report.platform
            != archivefs_core::game_identity::IdentityPlatform::Other
        || !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("nds"))
        || matches!(
            report.identity_result.content.outcome,
            FusionOutcome::Conflict | FusionOutcome::Ambiguous
        )
        || report
            .identity_result
            .content
            .resolved_platform
            .is_some_and(|platform| platform != "Nintendo DS")
    {
        return None;
    }
    let code = cartridge_code(path, &content_capture(path).ok()?).ok()?;
    Some(CanonicalIdentityStatus::Resolved(
        archivefs_core::launch::ResolvedIdentity {
            platform_id: "Nintendo DS".into(),
            game_key: code,
        },
    ))
}

fn fresh_identity(
    path: &Path,
    expected_key: &str,
    authorized_file: &CapturedFileIdentity,
) -> Result<CanonicalIdentityStatus, String> {
    let report =
        crate::selected_evidence_page::gather_selected_evidence_fast(path, Some("Nintendo DS"))
            .map_err(|error| {
                archivefs_core::launch::stop_cause::note(
                    archivefs_core::launch::stop_cause::StopCause::GameNotRead,
                );
                format!("Nintendo DS identity could not be rechecked: {error}")
            })?;
    let content = &report.identity_result.content;
    if matches!(
        content.outcome,
        FusionOutcome::Conflict | FusionOutcome::Ambiguous
    ) || content
        .resolved_platform
        .is_some_and(|platform| platform != "Nintendo DS")
    {
        archivefs_core::launch::stop_cause::note(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
        );
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
            "Content platform evidence conflicts with Nintendo DS. Rescan before launching.",
        ));
    }
    // The general game identity inspector does not yet parse Nintendo DS.
    // Its verified launch key is the NTR-prefixed cartridge game code, which
    // we re-read from the exact authorized file before Core's preflight.
    if cartridge_code(path, authorized_file)? != expected_key {
        archivefs_core::launch::stop_cause::note(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
        );
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
            "Nintendo DS game code no longer matches the selected game.",
        ));
    }
    Ok(CanonicalIdentityStatus::Resolved(
        archivefs_core::launch::ResolvedIdentity {
            platform_id: "Nintendo DS".into(),
            game_key: expected_key.into(),
        },
    ))
}

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "desmume",
            ..
        }
    )
    .then(|| Request::offer(plan, candidate))
}

pub(super) fn show_offer(
    ui: &mut egui::Ui,
    state: &mut StandaloneLaunchState,
    offer: Result<Request, String>,
) {
    ui.add_space(6.0);
    match offer {
        Ok(request) => {
            ui.small(LIMITATION);
            super::show_standalone_launch_action(
                ui,
                state,
                StandaloneLaunchRequest::Desmume(request),
            )
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
        }
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("DeSmuME running · PID {}", process.pid));
    ui.small("Starting the process does not prove the game ran.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("DeSmuME", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("DeSmuME", report),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use archivefs_core::launch::{CandidatePreference, FirmwareReadiness, LaunchContentRef};
    use std::collections::BTreeMap;

    fn fixture(
        code: i32,
    ) -> (
        tempfile::TempDir,
        DesmumeProfileDiscoveryRoots,
        LaunchPlan,
        LaunchCandidate,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("homebrew.nds");
        let mut homebrew = vec![0_u8; 0x200];
        homebrew[0x0c..0x10].copy_from_slice(b"EWZP");
        std::fs::write(&game, homebrew).unwrap();
        let executable = dir.path().join("desmume");
        crate::launch_readiness_page::script_for_tests::write_executable(
            &executable,
            format!("#!/bin/sh\nexit {code}\n"),
        );
        let roots = DesmumeProfileDiscoveryRoots {
            explicit_executables: vec![executable.clone()],
            path_env: None,
            known_version_outputs: BTreeMap::new(),
        };
        let profile = discover_desmume_profiles(&roots)
            .profiles
            .into_iter()
            .next()
            .unwrap();
        let candidate = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "desmume",
                profile_id: profile.profile_id,
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some(game),
                requires_mount: false,
                provenance: "test".into(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let plan = LaunchPlan {
            platform_id: Some("Nintendo DS".into()),
            game_key: Some("NTR-EWZP".into()),
            candidates: vec![candidate.clone()],
            summary: Default::default(),
            media_topology: None,
        };
        (dir, roots, plan, candidate)
    }

    #[test]
    fn selected_nds_starts_and_reports_exit_without_touching_the_game() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        for code in [0, 7] {
            let (_dir, roots, plan, candidate) = fixture(code);
            let game = candidate.content.resolved_path.as_ref().unwrap();
            let before = std::fs::read(game).unwrap();
            let mut process = Request::offer(&plan, &candidate)
                .unwrap()
                .execute_with_roots(roots)
                .unwrap();
            let report = loop {
                if let Some(report) = process.poll() {
                    break report;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            assert_eq!(report.status.as_ref().unwrap().code(), Some(code));
            assert_eq!(exit_failure(report).is_some(), code != 0);
            assert_eq!(std::fs::read(game).unwrap(), before);
        }
    }

    fn blue_play_action(plan: &LaunchPlan) -> GamerPlayAction {
        gamer_play_action(&LaunchReadinessInput::Plan {
            plan: plan.clone(),
            retroarch: None,
            retroarch_scanned: true,
            standalone_scans_complete: true,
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
        })
    }

    #[test]
    fn a_ready_ds_cartridge_reaches_the_blue_play_action_as_local_identity() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let GamerPlayAction::Launch(request) = blue_play_action(&plan) else {
            panic!("Blue Play must offer the DeSmuME launch");
        };
        assert!(matches!(
            *request,
            TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Desmume(_))
        ));
        assert_eq!(request.adapter_name(), "DeSmuME");
        assert_eq!(
            request.unverified_status_label(),
            "Ready, identity not DAT-verified"
        );
        // The identity is the cartridge's own game code, never a DAT match, and
        // Blue must say so wherever Play is offered.
        assert!(
            request
                .unverified_warnings()
                .iter()
                .any(|line| line.contains("not DAT-verified"))
        );
    }

    #[test]
    fn blue_play_refuses_archives_unready_candidates_and_missing_identity() {
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let mut archive = plan.clone();
        archive.candidates[0].content.container = Some(LaunchContainerKind::Archive);
        let mut blocked = plan.clone();
        blocked.candidates[0].readiness = LaunchReadiness::Blocked;
        let mut keyless = plan.clone();
        keyless.game_key = None;
        let mut wrong_platform = plan.clone();
        wrong_platform.platform_id = Some("Game Boy Advance".into());
        for refused in [archive, blocked, keyless, wrong_platform] {
            assert!(
                !matches!(blue_play_action(&refused), GamerPlayAction::Launch(_)),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn changed_content_and_archive_are_refused() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        std::fs::write(
            candidate.content.resolved_path.as_ref().unwrap(),
            b"changed",
        )
        .unwrap();
        assert!(request.execute_with_roots(roots).is_err());
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        let path = candidate.content.resolved_path.as_ref().unwrap();
        let mut changed_code = std::fs::read(path).unwrap();
        changed_code[0x0c..0x10].copy_from_slice(b"NOPE");
        std::fs::write(path, changed_code).unwrap();
        assert!(request.execute_with_roots(roots).is_err());
        let (_dir, _roots, plan, mut candidate) = fixture(0);
        candidate.content.container = Some(LaunchContainerKind::Archive);
        assert!(Request::offer(&plan, &candidate).is_err());
    }

    #[test]
    fn selected_game_reaches_blue_planning_with_header_identity() {
        let (_dir, _roots, plan, candidate) = fixture(0);
        let game = candidate.content.resolved_path.as_ref().unwrap();
        let report =
            crate::selected_evidence_page::gather_selected_evidence_fast(game, Some("Nintendo DS"))
                .unwrap();
        assert!(matches!(
            selected_identity(game, &report, archivefs_core::launch::EvidenceFreshness::Current),
            Some(CanonicalIdentityStatus::Resolved(identity)) if identity.game_key == "NTR-EWZP"
        ));
        let mut app = crate::tests::app_for_operation_tests();
        app.archive_context.focused = Some(game.clone());
        app.selected_evidence_ui.selected_evidence =
            crate::selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 0,
                hasheous: crate::selected_evidence_page::HasheousState::Idle,
                report: Box::new(report),
            };
        let input = app.build_launch_readiness_input(None);
        assert!(matches!(
            input,
            crate::launch_readiness_page::LaunchReadinessInput::Plan { plan: actual, .. }
                if actual.platform_id == plan.platform_id && actual.game_key == plan.game_key
        ));
    }
}

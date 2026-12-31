//! Selected Atari2600 launch through Core's native Stella preflight.
use super::*;
use archivefs_core::launch::process_spawn::{CapturedFileIdentity, WatchedProcess};
use archivefs_core::launch::{StellaLaunchRequest, preflight_stella_launch, spawn_stella};
use archivefs_core::patch_manager::{
    StellaProfileDiscoveryRoots, discover_stella_profiles, resolve_stella_native_launch_binding,
};
use sha2::{Digest, Sha256};
use std::io::Read;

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
                adapter_id: "stella",
                ..
            }
        ) {
            return Err("The selected candidate is not native Stella.".into());
        }
        if candidate.readiness != LaunchReadiness::Ready
            || !candidate.blockers.is_empty()
            || !candidate.warnings.is_empty()
            || candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
        {
            return Err("Only a ready, direct Atari 2600 cartridge can launch in Stella. Resolve the listed blockers first.".into());
        }
        if plan.platform_id.as_deref() != Some("Atari2600") || plan.game_key.is_none() {
            return Err("A verified Atari 2600 identity is required. Recheck this game.".into());
        }
        let path = candidate
            .content
            .resolved_path
            .as_deref()
            .ok_or("No direct Atari 2600 cartridge path is available.")?;
        // Name only: this runs while the card is drawn, so a ZIP is not opened here.
        // Readiness already holds the worker-backed answer that its one member
        // fits, and the launch worker checks the ZIP afresh before starting.
        if !path.is_absolute() || !archivefs_core::launch::stella_accepts_extension(path) {
            return Err(
                "Stella is given an Atari 2600 cartridge file (.a26, .bin, .rom) or a ZIP of one."
                    .into(),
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
            "stella".into(),
        )
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        let mut roots = StellaProfileDiscoveryRoots::from_environment();
        // The installation the player confirmed with "Use this installation".
        // A hand-set path is the player's choice; two different programs named
        // (by hand and in Emulator Setup) start neither.
        match crate::emulator_setup_overrides::EmulatorPathOverrides::load()
            .program_blocking(crate::emulator_setup_overrides::OverridableEmulator::Stella)
        {
            crate::emulator_setup_overrides::ProgramState::Use(Some(executable)) => {
                roots.explicit_executables.push(executable);
            }
            crate::emulator_setup_overrides::ProgramState::Use(None) => {}
            held => return Err(held.hold_words("Stella").unwrap_or_default()),
        }
        self.execute_with_roots(roots)
    }

    fn execute_with_roots(
        self,
        roots: StellaProfileDiscoveryRoots,
    ) -> Result<WatchedProcess, String> {
        let LaunchTarget::Standalone { profile_id, .. } = &self.candidate.target else {
            return Err("Stella profile binding is no longer available.".into());
        };
        let path = self
            .candidate
            .content
            .resolved_path
            .as_ref()
            .ok_or("Atari 2600 cartridge path is unavailable.")?;
        let profile = discover_stella_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| &profile.profile_id == profile_id)
            .ok_or_else(|| {
                archivefs_core::launch::stop_cause::refused(
                    archivefs_core::launch::stop_cause::StopCause::EmulatorMissing,
                    "The selected Stella profile was not rediscovered. Recheck emulator setup.",
                )
            })?;
        let binding =
            resolve_stella_native_launch_binding(&profile).map_err(|error| error.detail)?;
        let request = StellaLaunchRequest {
            selected_content_path: path.clone(),
            expected_platform_id: "Atari2600".into(),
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
        let command = preflight_stella_launch(&request, &roots, &identity).map_err(|error| {
            let text = format!(
                "Stella was not started: {}. Recheck this game and emulator profile.",
                error.detail
            );
            archivefs_core::launch::stop_cause::said(&error, text)
        })?;
        spawn_stella(&command).map_err(|error| format!("Stella could not start: {error}"))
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
        return Err("Stella content or executable is not a regular non-symlink file.".into());
    }
    Ok(CapturedFileIdentity::capture(&metadata))
}

fn fresh_identity(
    path: &Path,
    expected_key: &str,
    authorized_file: &CapturedFileIdentity,
) -> Result<CanonicalIdentityStatus, String> {
    // A path-based evidence read may block if this ROM is replaced by a FIFO.
    // Read and hash one validated, nonblocking regular-file handle instead.
    let (file, opened) =
        archivefs_core::launch::linked_content::open_content_file(path).map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameFileMissing,
                format!("Atari 2600 cartridge could not be opened safely: {error}"),
            )
        })?;
    if opened != *authorized_file || content_capture(path)? != opened {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "Atari 2600 cartridge changed since launch was selected.",
        ));
    }
    if archivefs_core::zip_cartridge_stage::is_zipped_cartridge_request(path, "Atari2600") {
        // A ZIP: the one ROM inside is extracted into a private temporary
        // folder (the ZIP is never changed), held to the selected game's key,
        // and removed again. Stella is then given the ZIP itself.
        drop(file);
        let staged =
            archivefs_core::zip_cartridge_stage::stage_zip_cartridge_for_launch(path, "Atari2600")
                .map_err(|error| {
                    format!("The game inside this ZIP could not be checked: {error:?}")
                })?;
        if content_capture(path)? != opened {
            return Err(archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
                "Atari 2600 ZIP changed during identity inspection.",
            ));
        }
        let bytes = std::fs::read(staged.path()).map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameNotRead,
                format!("The game inside this ZIP could not be read: {error}"),
            )
        })?;
        return resolve_if_key_matches(&bytes, expected_key);
    }
    let mut bytes = Vec::new();
    file.take(archivefs_core::game_identity::MAX_LOOSE_ROM_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameNotRead,
                format!("Atari 2600 cartridge could not be read: {error}"),
            )
        })?;
    if bytes.len() as u64 > archivefs_core::game_identity::MAX_LOOSE_ROM_BYTES {
        return Err("Atari 2600 cartridge exceeds the supported identity size.".into());
    }
    if content_capture(path)? != opened {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "Atari 2600 cartridge changed during identity inspection.",
        ));
    }
    resolve_if_key_matches(&bytes, expected_key)
}

fn resolve_if_key_matches(
    bytes: &[u8],
    expected_key: &str,
) -> Result<CanonicalIdentityStatus, String> {
    let actual_key = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual_key != expected_key {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
            "Fresh Atari 2600 cartridge identity no longer matches the selected game.",
        ));
    }
    Ok(CanonicalIdentityStatus::Resolved(
        archivefs_core::launch::ResolvedIdentity {
            platform_id: "Atari2600".into(),
            game_key: actual_key,
        },
    ))
}

/// Shown wherever Stella Play is offered: the launch identity is the SHA-256 of
/// the cartridge file, which is not a DAT check.
pub(crate) const LIMITATION: &str = "Local launch identity (this cartridge file's own SHA-256), not a DAT check. Stella is only started; EmuWiz cannot confirm the game runs. Stella keeps its saves and states in its own folder and its own settings; EmuWiz changes neither. If you turned on Stella's \"save states with ROM\" option, its states go beside the game file.";

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "stella",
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
                StandaloneLaunchRequest::Stella(request),
            )
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
        }
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("Stella running · PID {}", process.pid));
    ui.small("Starting the process does not prove the game ran.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("Stella", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("Stella", report),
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
        StellaProfileDiscoveryRoots,
        LaunchPlan,
        LaunchCandidate,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("homebrew.a26");
        let homebrew = vec![0x5a_u8; 4096];
        std::fs::write(&game, homebrew).unwrap();
        let executable = dir.path().join("stella");
        crate::launch_readiness_page::script_for_tests::write_executable(
            &executable,
            format!("#!/bin/sh\nexit {code}\n"),
        );
        let roots = StellaProfileDiscoveryRoots {
            explicit_executables: vec![executable.clone()],
            path_env: None,
            known_version_outputs: BTreeMap::new(),
        };
        let report =
            crate::selected_evidence_page::gather_selected_evidence_fast(&game, Some("Atari2600"))
                .unwrap();
        let CanonicalIdentityStatus::Resolved(identity) =
            archivefs_core::launch::canonical_identity_from_game_report(
                &report.game_identity_report,
            )
            .0
        else {
            panic!("disposable Atari2600 fixture has unresolved identity")
        };
        let profile = discover_stella_profiles(&roots)
            .profiles
            .into_iter()
            .next()
            .unwrap();
        let candidate = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "stella",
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
            platform_id: Some(identity.platform_id),
            game_key: Some(identity.game_key),
            candidates: vec![candidate.clone()],
            summary: Default::default(),
            media_topology: None,
        };
        (dir, roots, plan, candidate)
    }

    /// The card says the builder's own reason (not a guess) for Hatari, RMG,
    /// Stella, Snes9x and Mesen alike: all five go through `builder_verdict`.
    #[test]
    fn the_play_card_gives_the_builders_own_reason_for_a_declined_stella_game() {
        let _worker = crate::storage_gate::as_worker();
        let (dir, _roots, plan, mut candidate) = fixture(0);
        let odd = dir.path().join("homebrew.zzz");
        std::fs::write(&odd, vec![0x5a_u8; 4096]).unwrap();
        candidate.content.resolved_path = Some(odd);
        let reason = offer_for(&plan, &candidate)
            .expect("a Stella candidate")
            .err()
            .expect("an unsupported file is declined");
        assert_eq!(
            super::super::builder_verdict(&plan, &candidate),
            Some(Err(reason))
        );
    }

    /// A game the builder accepts is "accepted": the card then builds the
    /// request once more instead of reading "no safe emulator".
    #[test]
    fn a_game_the_builder_accepts_is_reported_as_accepted() {
        let _worker = crate::storage_gate::as_worker();
        let (_dir, _roots, plan, candidate) = fixture(0);
        assert_eq!(
            super::super::builder_verdict(&plan, &candidate),
            Some(Ok(()))
        );
    }

    #[test]
    fn selected_atari2600_starts_and_reports_exit_without_touching_the_game() {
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
        changed_code[4] = 0xff;
        std::fs::write(path, changed_code).unwrap();
        assert!(request.execute_with_roots(roots).is_err());
        let (_dir, _roots, plan, mut candidate) = fixture(0);
        candidate.content.container = Some(LaunchContainerKind::Archive);
        assert!(Request::offer(&plan, &candidate).is_err());
    }

    #[test]
    fn fifo_replacing_selected_cartridge_is_refused_without_blocking() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        let path = candidate.content.resolved_path.as_ref().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(request.execute_with_roots(roots).is_err());
    }

    #[test]
    fn selected_atari2600_game_reaches_blue_planning() {
        let (_dir, _roots, plan, candidate) = fixture(0);
        let game = candidate.content.resolved_path.as_ref().unwrap();
        let report =
            crate::selected_evidence_page::gather_selected_evidence_fast(game, Some("Atari2600"))
                .unwrap();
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

    fn blue_input(plan: &LaunchPlan) -> LaunchReadinessInput {
        LaunchReadinessInput::Plan {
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
        }
    }

    /// Blue Play for `plan`; waits out any one-time asynchronous check.
    fn blue_play(plan: &LaunchPlan) -> GamerPlayAction {
        for _ in 0..200 {
            let action = gamer_play_action(&blue_input(plan));
            let checking = matches!(
                &action,
                GamerPlayAction::BlockedTyped(blocker)
                    if blocker.kind == GamerBlockerKind::CheckingGame
            );
            if !checking {
                return action;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the check never completed")
    }

    fn blue_request(plan: &LaunchPlan) -> Request {
        let GamerPlayAction::Launch(request) = blue_play(plan) else {
            panic!("Blue Play must offer the Stella launch")
        };
        let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Stella(request)) = *request
        else {
            panic!("not a Stella request")
        };
        request
    }

    #[test]
    fn a_ready_cartridge_reaches_blue_play_with_the_local_identity_caveat() {
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let GamerPlayAction::Launch(request) = blue_play(&plan) else {
            panic!("Blue Play must offer the Stella launch")
        };
        assert!(matches!(
            *request,
            TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Stella(_))
        ));
        assert_eq!(request.adapter_name(), "Stella");
        assert_eq!(
            request.unverified_status_label(),
            "Ready, local launch identity"
        );
        assert!(
            request
                .unverified_warnings()
                .iter()
                .any(|line| line.contains("not a DAT check"))
        );
    }

    #[test]
    fn blue_play_refuses_archives_unready_candidates_and_missing_or_wrong_identity() {
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let mut archive = plan.clone();
        archive.candidates[0].content.container = Some(LaunchContainerKind::Archive);
        let mut blocked = plan.clone();
        blocked.candidates[0].readiness = LaunchReadiness::Blocked;
        let mut warned = plan.clone();
        warned.candidates[0].warnings = vec![archivefs_core::launch::LaunchWarning::new(
            archivefs_core::launch::LaunchWarningKind::FirmwarePresentUnverified,
            "test warning",
        )];
        let mut keyless = plan.clone();
        keyless.game_key = None;
        let mut wrong_platform = plan.clone();
        wrong_platform.platform_id = Some("N64".into());
        let mut wrong_adapter = plan.clone();
        wrong_adapter.candidates[0].target = LaunchTarget::Standalone {
            adapter_id: "desmume",
            profile_id: "x".into(),
            profile_path: None,
        };
        for refused in [
            archive,
            blocked,
            warned,
            keyless,
            wrong_platform,
            wrong_adapter,
        ] {
            let action = blue_play(&refused);
            assert!(
                !matches!(
                    &action,
                    GamerPlayAction::Launch(request)
                        if matches!(**request, TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Stella(_)))
                ),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_blue_built_request_runs_exits_relaunches_and_refuses_changed_files() {
        for code in [0, 7] {
            let (_dir, roots, plan, candidate) = fixture(code);
            let request = blue_request(&plan);
            let path = candidate.content.resolved_path.clone().unwrap();
            let before = std::fs::read(&path).unwrap();
            // Play, then relaunch from a clone of the same request: each start
            // rediscovers the emulator and rechecks the file.
            for _ in 0..2 {
                let mut process = request.clone().execute_with_roots(roots.clone()).unwrap();
                let report = loop {
                    if let Some(report) = process.poll() {
                        break report;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                };
                assert_eq!(report.status.as_ref().unwrap().code(), Some(code));
                assert_eq!(exit_failure(report).is_some(), code != 0);
            }
            assert_eq!(std::fs::read(&path).unwrap(), before, "game untouched");
            // A change after Play was offered is refused at click time.
            std::fs::write(&path, b"different bytes").unwrap();
            assert!(request.execute_with_roots(roots).is_err());
        }
    }

    #[test]
    fn a_missing_emulator_is_refused_at_click_time() {
        let (_dir, mut roots, plan, _candidate) = fixture(0);
        let request = blue_request(&plan);
        roots.explicit_executables.clear();
        assert!(request.execute_with_roots(roots).is_err());
    }

    #[test]
    fn offering_a_zip_never_reads_the_zip() {
        // A path that does not exist: any attempt to stat or open it would
        // fail with a filesystem error, or (for the synchronous ZIP fit check)
        // refuse the file. The name-only check accepts it without touching disk.
        let zip = std::path::Path::new("/nonexistent-volume/slow-remote/Adventure.zip");
        assert!(archivefs_core::launch::stella_accepts_extension(zip));
        assert!(!archivefs_core::launch::stella_accepts_content(zip));
        let (_dir, _roots, plan, mut candidate) = fixture(0);
        candidate.content.resolved_path = Some(zip.to_path_buf());
        // Not refused as the wrong kind of file; it only waits for the row's
        // own off-thread file check ("Checking this game's file.").
        let error = Request::offer(&plan, &candidate).err().unwrap();
        assert!(!error.contains("cartridge file (.a26"), "{error}");
        assert_eq!(error, super::super::row_link::CHECKING);
    }
}

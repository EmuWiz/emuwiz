//! Selected NES/FDS launch through Core's native Mesen 2 preflight.
//!
//! Mesen is opt-in: Play uses it only as the chosen route or the sole ready
//! one (see `gamer_play_action`). Everything is rechecked at click time:
//! the profile is rediscovered, the recorded version check must still name
//! the bound program and hash to its bytes, the settings contract and the
//! FDS BIOS are read again, and Core's `preflight_mesen_launch` re-verifies
//! the content and its identity immediately before spawning.
//!
//! Isolation: Mesen runs in a private, disposable session (Core's shared
//! launch sandbox, as for Amiberry, Atari800, Caprice32 and Hatari): scratch
//! `HOME`/`XDG_*`, a private copy of the game, a reviewed copy of the
//! person's settings and Firmware folder as its home, a short private
//! `TMPDIR`. The person's profile and the original game are only read. The
//! session's settings point Mesen's save and save-state folders at a
//! persistent folder per game (Core), so progress stays between launches;
//! whatever else Mesen writes is discarded when it exits.
//! Stop ends the Mesen EmuWiz started through its owned process handle.
use super::*;
use archivefs_core::launch::mesen_nes_zip::{
    MESEN_NES_NO_VERIFIED_DATA, MesenNesCatalogueEvidence, mesen_nes_catalogue_evidence,
};
use archivefs_core::launch::mesen_version::{
    apply_version_evidence, current_evidence, is_supported, read_embedded_mesen_version,
    record_version_evidence, refresh_missing_evidence, store_path_from_environment,
};
use archivefs_core::launch::process_spawn::CapturedFileIdentity;
use archivefs_core::launch::{
    LaunchedMesenProcess, MesenLaunchRequest, preflight_and_launch_mesen,
};
use archivefs_core::patch_manager::{
    MesenProfileDiscoveryRoots, discover_mesen_profiles, resolve_mesen_native_launch_binding,
};
use std::sync::mpsc::{Receiver, TryRecvError};

#[cfg(test)]
thread_local! {
    /// Tests start Mesen sessions under a private sandbox root of their own.
    pub(super) static TEST_SANDBOX: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}
use std::sync::{Mutex, OnceLock};

/// Shown wherever Mesen Play is offered.
pub(crate) const LIMITATION: &str = "Mesen 2 plays a private copy of this game in a temporary session, with a copy of your Mesen settings and Firmware folder. The game's battery saves and save states are kept by EmuWiz for this game and come back next time; screenshots and other files are discarded when Mesen closes. Your original game file and your Mesen profile are never changed. Its version is the one the program file states about itself, not proof it is genuine. EmuWiz cannot confirm the game runs.";

#[derive(Clone)]
pub(crate) struct Request {
    plan: LaunchPlan,
    candidate: LaunchCandidate,
    content_identity: CapturedFileIdentity,
}

/// A zipped cartridge on the NES readiness route: Play extracts its single
/// member and Core decides how Mesen may be given it.
fn is_zipped_nes(candidate: &LaunchCandidate, path: &Path) -> bool {
    candidate.content.provenance == archivefs_core::launch::ZIPPED_CARTRIDGE_PROVENANCE
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

fn is_fds(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("fds"))
}

impl Request {
    fn offer(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Result<Self, String> {
        if !matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "mesen",
                ..
            }
        ) {
            return Err("The selected candidate is not native Mesen.".into());
        }
        if candidate.readiness != LaunchReadiness::Ready
            || !candidate.blockers.is_empty()
            || !candidate.warnings.is_empty()
            || candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
        {
            return Err("Only a ready, direct NES cartridge or FDS disk can launch in Mesen. Resolve the listed blockers first.".into());
        }
        if plan.platform_id.as_deref() != Some("NES") || plan.game_key.is_none() {
            return Err("A resolved NES identity is required. Recheck this game.".into());
        }
        let path = candidate
            .content
            .resolved_path
            .as_deref()
            .ok_or("No direct NES file path is available.")?;
        if !path.is_absolute()
            || !(is_zipped_nes(candidate, path)
                || path.extension().is_some_and(|e| {
                    e.eq_ignore_ascii_case("nes") || e.eq_ignore_ascii_case("fds")
                }))
        {
            return Err(
                "Mesen launch accepts only a .nes or .fds file, or a zipped NES cartridge.".into(),
            );
        }
        if is_fds(path) && candidate.firmware != FirmwareReadiness::Verified {
            return Err("This FDS disk needs a verified Famicom Disk System BIOS in Mesen's Firmware folder.".into());
        }
        Ok(Self {
            plan: plan.clone(),
            candidate: candidate.clone(),
            content_identity: capture(path)?,
        })
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (
            self.candidate
                .content
                .resolved_path
                .clone()
                .unwrap_or_default(),
            "mesen".into(),
        )
    }

    pub(crate) fn execute(self) -> Result<LaunchedMesenProcess, String> {
        let roots = MesenProfileDiscoveryRoots::from_environment()
            .map_err(|error| format!("Mesen setup could not be located: {error}"))?;
        let store = crate::emulator_setup::mesen::load_store()?;
        // A zipped game's library verification and catalogues are read only
        // when its member is headerless (Core asks).
        let zip = self.key().0;
        self.execute_recording(
            roots,
            store,
            store_path_from_environment().ok().as_deref(),
            move || mesen_nes_catalogue_evidence(&zip),
        )
    }

    #[cfg(test)]
    fn execute_with(
        self,
        roots: MesenProfileDiscoveryRoots,
        store: &[archivefs_core::launch::version_probe::VersionEvidence],
    ) -> Result<LaunchedMesenProcess, String> {
        self.execute_recording(
            roots,
            store.to_vec(),
            None,
            MesenNesCatalogueEvidence::default,
        )
    }

    fn execute_recording(
        self,
        mut roots: MesenProfileDiscoveryRoots,
        store: Vec<archivefs_core::launch::version_probe::VersionEvidence>,
        store_path: Option<&Path>,
        catalogue: impl FnOnce() -> MesenNesCatalogueEvidence,
    ) -> Result<LaunchedMesenProcess, String> {
        let request = self.launch_request(&mut roots, store, store_path)?;
        let identity =
            CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
                platform_id: "NES".into(),
                game_key: request.expected_game_key.clone(),
            });
        #[cfg(test)]
        let sandbox = TEST_SANDBOX.with(|root| root.borrow().clone());
        #[cfg(not(test))]
        let sandbox: Option<PathBuf> = None;
        let launched = match sandbox {
            Some(root) => archivefs_core::launch::mesen_execution::launch_mesen_with(
                &request,
                &roots,
                &identity,
                catalogue,
                || archivefs_core::launch::safe_launch_sandbox::SandboxManager::open(&root),
                &root.join("mesen-saves"),
            ),
            None => preflight_and_launch_mesen(&request, &roots, &identity, catalogue),
        };
        launched.map_err(|error| {
            if let Some(cause) = archivefs_core::launch::stop_cause::Stops::stop_cause(&error) {
                archivefs_core::launch::stop_cause::note(cause);
            }
            if error.detail == MESEN_NES_NO_VERIFIED_DATA {
                error.detail
            } else {
                format!(
                    "Mesen was not started: {}. Recheck this game and the Mesen setup.",
                    error.detail
                )
            }
        })
    }

    /// The exact request Core preflights, built from a fresh rediscovery
    /// that is given the same recorded version checks as the readiness view.
    fn launch_request(
        &self,
        roots: &mut MesenProfileDiscoveryRoots,
        mut store: Vec<archivefs_core::launch::version_probe::VersionEvidence>,
        store_path: Option<&Path>,
    ) -> Result<MesenLaunchRequest, String> {
        let LaunchTarget::Standalone { profile_id, .. } = &self.candidate.target else {
            return Err("Mesen profile binding is no longer available.".into());
        };
        let path = self
            .candidate
            .content
            .resolved_path
            .as_ref()
            .ok_or("NES file path is unavailable.")?;
        // An upgraded or updated Mesen is read again here, automatically
        // (never run); the answer must then hold for the file being launched.
        let failures = refresh_missing_evidence(roots, &mut store, store_path, false);
        let store = store.as_slice();
        apply_version_evidence(roots, store);
        let profile = discover_mesen_profiles(roots)
            .profiles
            .into_iter()
            .find(|profile| &profile.profile_id == profile_id)
            .ok_or("The selected Mesen profile was not rediscovered. Recheck emulator setup.")?;
        let binding =
            resolve_mesen_native_launch_binding(&profile).map_err(|error| error.detail)?;
        let evidence = match current_evidence(store, &binding.executable) {
            Some(evidence) if is_supported(evidence) => evidence.clone(),
            Some(evidence) => {
                return Err(format!(
                    "{} reports Mesen {}; native launch supports Mesen 2 only. Check the Mesen version again after updating it.",
                    binding.executable.display(),
                    evidence.version
                ));
            }
            None => {
                return Err(match failures.get(&binding.executable) {
                    Some(reason) => format!(
                        "The Mesen version could not be read from {} ({reason}). Check the Mesen version again.",
                        binding.executable.display()
                    ),
                    None => "The Mesen program changed or its version was not checked. Check the Mesen version again.".into(),
                });
            }
        };
        let firmware =
            archivefs_core::launch::mesen_nes::inspect_mesen_nes_firmware(&profile, path);
        Ok(MesenLaunchRequest {
            selected_content_path: path.clone(),
            expected_platform_id: "NES".into(),
            expected_game_key: self
                .plan
                .game_key
                .clone()
                .ok_or("Game identity is unresolved.")?,
            profile_id: profile_id.clone(),
            expected_executable: binding.executable.clone(),
            content_identity: self.content_identity,
            executable_identity: capture(&binding.executable)?,
            config_identity: capture(&profile.config_path)?,
            expected_firmware_sha256: firmware.firmware_sha256,
            version_evidence: evidence,
        })
    }
}

fn capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Mesen content, settings or program is not a regular non-symlink file.".into());
    }
    Ok(CapturedFileIdentity::capture(&metadata))
}

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "mesen",
            ..
        }
    )
    .then(|| Request::offer(plan, candidate))
}

/// The explicit "Check Mesen version" action: one at a time, on a worker.
struct VersionCheck {
    running: Option<Receiver<String>>,
    message: Option<String>,
}

fn version_check() -> &'static Mutex<VersionCheck> {
    static CHECK: OnceLock<Mutex<VersionCheck>> = OnceLock::new();
    CHECK.get_or_init(|| {
        Mutex::new(VersionCheck {
            running: None,
            message: None,
        })
    })
}

/// Finds the Mesen programs discovery would bind, reads each one's embedded
/// version without running it, and records the result in EmuWiz's own
/// store. Returns one line per program for the person.
fn check_versions(roots: &MesenProfileDiscoveryRoots, store_path: &Path) -> Result<String, String> {
    let mut executables: Vec<PathBuf> = discover_mesen_profiles(roots)
        .profiles
        .iter()
        .flat_map(|profile| profile.executable_candidates.iter().map(|e| e.path.clone()))
        .collect();
    executables.sort();
    executables.dedup();
    if executables.is_empty() {
        return Err(
            "No Mesen program was found on PATH next to a Mesen profile. Nothing was checked."
                .into(),
        );
    }
    let mut lines = Vec::new();
    for executable in executables {
        match read_embedded_mesen_version(&executable) {
            Ok(evidence) => {
                let line = format!(
                    "{}: Mesen {} ({}){}",
                    executable.display(),
                    evidence.version,
                    evidence.source.label(),
                    if is_supported(&evidence) {
                        ""
                    } else {
                        "; only Mesen 2 can launch"
                    }
                );
                record_version_evidence(store_path, evidence)?;
                lines.push(line);
            }
            Err(error) => lines.push(format!("{}: {error}", executable.display())),
        }
    }
    Ok(lines.join("\n"))
}

fn start_version_check(ui: &egui::Ui) {
    let Ok(mut check) = version_check().lock() else {
        return;
    };
    if check.running.is_some() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    check.running = Some(receiver);
    check.message = None;
    let context = ui.ctx().clone();
    std::thread::spawn(move || {
        let result = MesenProfileDiscoveryRoots::from_environment()
            .map_err(|error| error.to_string())
            .and_then(|roots| check_versions(&roots, &store_path_from_environment()?));
        let _ = sender.send(result.unwrap_or_else(|error| error));
        context.request_repaint();
    });
}

/// The "Check Mesen version" button and its last answer. Pressing it is the
/// only way version evidence is created; drawing never reads the program.
fn show_version_check(ui: &mut egui::Ui) {
    let Ok(mut check) = version_check().lock() else {
        return;
    };
    if let Some(receiver) = &check.running {
        match receiver.try_recv() {
            Ok(message) => {
                check.message = Some(message);
                check.running = None;
            }
            Err(TryRecvError::Disconnected) => {
                check.message = Some(
                    "The Mesen version check stopped unexpectedly. Nothing was recorded.".into(),
                );
                check.running = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    let running = check.running.is_some();
    let message = check.message.clone();
    drop(check);
    if running {
        ui.small("Reading the Mesen program file… (Mesen is not run)");
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(200));
    } else if ui
        .button("Check Mesen version")
        .on_hover_text("Reads the version stored in the Mesen program file. Mesen is not started and nothing in its profile is changed.")
        .clicked()
    {
        start_version_check(ui);
    }
    if let Some(message) = message {
        ui.small(message);
    }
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
            show_version_check(ui);
            super::show_standalone_launch_action(ui, state, StandaloneLaunchRequest::Mesen(request))
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
            show_version_check(ui);
        }
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &mut LaunchedMesenProcess) {
    ui.small(format!("Mesen running · PID {}", process.pid));
    ui.small("Starting the process does not prove the game ran.");
    match process.stop_outcome() {
        None => {
            if ui
                .button("Stop Mesen")
                .on_hover_text("Ends Mesen at once. Saves the game has already written are kept; anything since then, like an unsaved battery save, may be lost. Closing Mesen from its own window keeps everything.")
                .clicked()
            {
                process.request_stop();
                ui.ctx().request_repaint();
            }
        }
        Some(outcome) => {
            ui.small(stop_message(outcome));
        }
    }
}

impl StandaloneLaunchState {
    /// Blue disables the launch panel while a launch is active, so a running
    /// Mesen's Stop is drawn here too, independent of readiness or the
    /// selected game (as Cemu's lifecycle is).
    pub(crate) fn show_mesen_lifecycle(&mut self, ui: &mut egui::Ui) {
        if let Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Mesen(process)))) =
            self.tracked.as_mut()
        {
            show_running(ui, process);
        }
    }

    #[cfg(test)]
    pub(crate) fn track_test_mesen(&mut self, path: PathBuf, process: LaunchedMesenProcess) {
        self.tracked = Some((
            path,
            "mesen".into(),
            StandaloneLaunchStage::Running(StandaloneProcess::Mesen(process)),
        ));
    }
}

fn stop_message(
    outcome: archivefs_core::launch::process_spawn::GracefulStopOutcome,
) -> &'static str {
    use archivefs_core::launch::process_spawn::GracefulStopOutcome as Outcome;
    match outcome {
        Outcome::AlreadyExited | Outcome::ExitedAfterRequest => "Mesen stopped.",
        Outcome::StillRunning { .. } => "Stop requested; waiting for Mesen to close.",
        Outcome::Refused(_) => {
            "Stop did not reach Mesen. Close Mesen from its own window; EmuWiz keeps watching."
        }
    }
}

/// Mesen ended because Stop was pressed (its exit is the termination
/// signal), not because it failed.
fn stopped_by_request(process: &LaunchedMesenProcess) -> bool {
    use std::os::unix::process::ExitStatusExt;
    process.stop_outcome().is_some()
        && process.exit_report().is_some_and(
            |report| matches!(&report.status, Ok(status) if status.signal() == Some(libc::SIGTERM)),
        )
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut LaunchedMesenProcess) {
    let stopped = stopped_by_request(process);
    if let Some(report) = process.poll() {
        if stopped {
            ui.label(
                "Mesen stopped (Stop was pressed). Your game and Mesen profile are unchanged.",
            );
        } else {
            ui.label(super::exit_line("Mesen", report));
        }
    }
}

pub(super) fn exit_failure(process: &LaunchedMesenProcess) -> Option<String> {
    let report = process.exit_report()?;
    match &report.status {
        Ok(status) if status.success() => None,
        _ if stopped_by_request(process) => None,
        _ => super::exit_failure_text("Mesen", report),
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests;

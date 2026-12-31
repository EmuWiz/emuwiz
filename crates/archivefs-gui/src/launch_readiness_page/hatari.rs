//! Atari ST launch through Core's isolated Hatari session with kept saves.
//!
//! Hatari runs a private per-game copy of the disk (saves kept) with a fresh `HOME`, no
//! user configuration, no drive B and no hard disks (see
//! `archivefs_core::launch::hatari_session`).
//!
//! Two routes reach it, never confused:
//! - **Catalogue-verified** ([`offer_for`]): a planner candidate for a disk an
//!   exact TOSEC match verifies. At click time the identity is re-derived from
//!   the catalogue database and must equal the planned key; the profile, TOS
//!   and disk are rediscovered and Core's preflight runs before spawning; the
//!   session refuses a disk whose bytes no longer hash to the catalogue entry.
//! - **Local media** (`emulator_setup::hatari`): a structurally valid disk
//!   the catalogue knows nothing about, keyed by its own SHA-256 and labelled
//!   unverified.

use super::*;
use archivefs_core::dat::tosec_disk_identity::TosecDiskPlatform;
use archivefs_core::launch::hatari_emutos;
use archivefs_core::launch::process_spawn::{CapturedFileIdentity, WatchedProcess};
use archivefs_core::launch::{HatariLaunchRequest, preflight_and_launch_hatari};
use archivefs_core::patch_manager::{
    HatariIdentityState, HatariProfileDiscoveryRoots, HatariSelectedGameRequest,
    discover_hatari_profiles, inspect_hatari_game,
};

pub(crate) const LIMITATION: &str = "Plays a private copy of this disk kept just for this game, so saves carry over between plays (the previous state is backed up first). Your original disk is never written, and no drive B, hard disk or storage setting is inherited; only your Hatari hardware preferences are used. Game identity is local (the disk's own content), not a DAT check.";

pub(crate) const VERIFIED_LIMITATION: &str = "Plays a private copy of this disk kept just for this game, so saves carry over between plays (the previous state is backed up first). Your original disk is never written, and no drive B, hard disk or storage setting is inherited; only your Hatari hardware preferences are used. The disk is verified by an exact TOSEC catalogue match; that says which disk it is, not that the game runs on this machine or TOS.";

#[derive(Clone)]
enum Route {
    /// The local snapshot's fully preflighted request.
    Local {
        request: HatariLaunchRequest,
        identity: CanonicalIdentityStatus,
    },
    /// A catalogue-verified planner candidate; everything else is rebuilt
    /// and re-checked at click time.
    Catalogue {
        path: PathBuf,
        profile_id: String,
        config_path: PathBuf,
        game_key: String,
        content_identity: CapturedFileIdentity,
        /// The player was told EmuTOS stands in; without that it never does.
        emutos: bool,
    },
}

#[derive(Clone)]
pub(crate) struct Request {
    route: Route,
}

impl Request {
    pub(crate) fn new(request: HatariLaunchRequest, game_key: String) -> Self {
        Self {
            route: Route::Local {
                identity: CanonicalIdentityStatus::Resolved(
                    archivefs_core::launch::ResolvedIdentity {
                        platform_id: "AtariST".into(),
                        game_key,
                    },
                ),
                request,
            },
        }
    }

    /// The catalogue-verified offer for a Hatari planner candidate.
    fn offer(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Result<Self, String> {
        let LaunchTarget::Standalone {
            adapter_id: "hatari",
            profile_id,
            profile_path: Some(config_path),
        } = &candidate.target
        else {
            return Err("The selected candidate is not a Hatari profile.".into());
        };
        let warnings_ok = match candidate.readiness {
            LaunchReadiness::Ready => candidate.warnings.is_empty(),
            // Only the TOS may warn (present but unverified, EmuTOS standing
            // in, or what to do at the desktop), as on the local route.
            LaunchReadiness::ReadyWithWarnings => {
                matches!(
                    candidate.firmware,
                    archivefs_core::launch::FirmwareReadiness::PresentUnverified
                        | archivefs_core::launch::FirmwareReadiness::Verified
                ) && !candidate.warnings.is_empty()
                    && candidate.warnings.iter().all(|warning| {
                        warning.kind
                            == archivefs_core::launch::LaunchWarningKind::FirmwarePresentUnverified
                    })
            }
            LaunchReadiness::Blocked => false,
        };
        if !candidate.blockers.is_empty()
            || !warnings_ok
            || candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
        {
            return Err("Only a ready, direct Atari ST disk can launch in Hatari. Resolve the listed blockers first.".into());
        }
        let game_key = plan
            .game_key
            .clone()
            .filter(|key| TosecDiskPlatform::AtariSt.owns_game_key(key));
        let (Some("AtariST"), Some(game_key)) = (plan.platform_id.as_deref(), game_key) else {
            return Err(
                "A catalogue-verified Atari ST identity is required. Recheck this game.".into(),
            );
        };
        let path = candidate
            .content
            .resolved_path
            .clone()
            .ok_or("No direct Atari ST disk path is available.")?;
        if !path.is_absolute() || !TosecDiskPlatform::AtariSt.accepts_path(&path) {
            return Err(
                "Hatari's verified route accepts only a direct .st, .stx or .msa disk.".into(),
            );
        }
        let content_identity = capture(&path)?;
        Ok(Self {
            route: Route::Catalogue {
                path,
                profile_id: profile_id.clone(),
                config_path: config_path.clone(),
                game_key,
                content_identity,
                emutos: candidate
                    .warnings
                    .iter()
                    .any(|warning| warning.detail.starts_with(hatari_emutos::NOTICE)),
            },
        })
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        let path = match &self.route {
            Route::Local { request, .. } => request.selected_content_path.clone(),
            Route::Catalogue { path, .. } => path.clone(),
        };
        (path, "hatari".into())
    }

    /// Whether the identity is a catalogue match (not the local media key).
    pub(crate) fn is_catalogue_verified(&self) -> bool {
        matches!(self.route, Route::Catalogue { .. })
    }

    pub(crate) fn limitation(&self) -> &'static str {
        if self.is_catalogue_verified() {
            VERIFIED_LIMITATION
        } else {
            LIMITATION
        }
    }

    /// Every caveat of this request: the limitation, after the line that
    /// says EmuTOS stands in when it does.
    pub(crate) fn caveats(&self) -> Vec<&'static str> {
        let emutos = match &self.route {
            Route::Local { request, .. } => request.emutos.is_some(),
            Route::Catalogue { emutos, .. } => *emutos,
        };
        emutos
            .then_some(hatari_emutos::NOTICE)
            .into_iter()
            .chain([self.limitation()])
            .collect()
    }

    pub(crate) fn status_label(&self) -> &'static str {
        if self.is_catalogue_verified() {
            "Ready, DAT-verified disk, compatibility unverified"
        } else {
            "Ready, identity not DAT-verified"
        }
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        let roots = hatari_emutos::launch_roots()
            .map_err(|error| format!("Hatari setup could not be located: {error}"))?;
        let (request, identity) = match self.route {
            Route::Local { request, identity } => (request, identity),
            Route::Catalogue {
                path,
                profile_id,
                config_path,
                game_key,
                content_identity,
                emutos,
            } => {
                let (database, config) = archivefs_core::launch::default_tosec_identity_paths()
                    .ok_or("The library catalogue location is unknown.")?;
                let (mut request, identity) = catalogue_request(
                    &roots,
                    &database,
                    &config,
                    &path,
                    &profile_id,
                    &config_path,
                    &game_key,
                    content_identity,
                    &crate::emulator_setup::hatari_dat::tos_references,
                )?;
                if emutos {
                    request.emutos = hatari_emutos::find(request.expected_machine_model, &roots)
                        .map(|image| image.path);
                }
                (request, identity)
            }
        };
        preflight_and_launch_hatari(&request, &roots, &identity).map_err(|error| match error {
            archivefs_core::launch::HatariLaunchExecutionError::Preflight(error) => {
                let text = format!(
                    "Hatari was not started: {}. Recheck this game and the Hatari setup.",
                    error.detail
                );
                archivefs_core::launch::stop_cause::said(&error, text)
            }
            archivefs_core::launch::HatariLaunchExecutionError::Spawn(error) => {
                format!("Hatari could not start: {error}")
            }
        })
    }
}

/// Click time for the catalogue route: re-derive the identity (it must still
/// be exactly `game_key`), rediscover the profile with the same configuration,
/// re-read TOS evidence, and build the request Core then preflights.
#[allow(clippy::too_many_arguments)]
pub(crate) fn catalogue_request(
    roots: &HatariProfileDiscoveryRoots,
    database: &Path,
    dat_config: &Path,
    path: &Path,
    profile_id: &str,
    config_path: &Path,
    game_key: &str,
    content_identity: CapturedFileIdentity,
    tos_refs: &dyn Fn(Option<&Path>) -> Vec<archivefs_core::patch_manager::HatariTosReference>,
) -> Result<(HatariLaunchRequest, CanonicalIdentityStatus), String> {
    if capture(path)? != content_identity {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "The Atari ST disk changed since Play was offered; recheck it.",
        ));
    }
    let identity = archivefs_core::launch::recheck_tosec_disk_identity(
        database,
        dat_config,
        path,
        TosecDiskPlatform::AtariSt,
        game_key,
    )?;
    request_for_identity(
        roots,
        path,
        profile_id,
        config_path,
        &identity,
        content_identity,
        tos_refs,
    )
}

/// The Hatari request for a freshly re-derived catalogue identity.
pub(crate) fn request_for_identity(
    roots: &HatariProfileDiscoveryRoots,
    path: &Path,
    profile_id: &str,
    config_path: &Path,
    identity: &archivefs_core::dat::tosec_disk_identity::TosecDiskLaunchIdentity,
    content_identity: CapturedFileIdentity,
    tos_refs: &dyn Fn(Option<&Path>) -> Vec<archivefs_core::patch_manager::HatariTosReference>,
) -> Result<(HatariLaunchRequest, CanonicalIdentityStatus), String> {
    let (status, facts) = archivefs_core::launch::tosec_disk_canonical_identity(path, identity);
    let projection = archivefs_core::launch::input_projection::project_hatari_launch_input(&facts);
    let archivefs_core::launch::input_projection::LaunchInputProjection::Authorized(game) =
        projection
    else {
        return Err("The verified identity does not authorise Hatari; recheck this game.".into());
    };
    let profile = discover_hatari_profiles(roots)
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id == profile_id && profile.config_path == config_path)
        .ok_or_else(|| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::EmulatorMissing,
                "The selected Hatari profile was not rediscovered. Recheck emulator setup.",
            )
        })?;
    let executable = profile
        .executable_candidates
        .first()
        .map(|candidate| candidate.path.clone())
        .ok_or("No Hatari executable was discovered.")?;
    let request = HatariSelectedGameRequest {
        canonical_platform: Some("AtariST".into()),
        identity_state: HatariIdentityState::Verified,
        verified_title: game.verified_title.clone(),
    };
    let tos_path = inspect_hatari_game(&profile, &request, &[]).health.tos.path;
    let tos_references = tos_refs(tos_path.as_deref());
    let inspection = inspect_hatari_game(&profile, &request, &tos_references);
    let launch = HatariLaunchRequest {
        selected_content_path: path.to_path_buf(),
        expected_platform_id: "AtariST".into(),
        profile_id: profile.profile_id.clone(),
        expected_executable: executable,
        expected_config_path: profile.config_path.clone(),
        expected_machine_model: inspection.config.machine.model,
        disk_drive: 'A',
        ipf_backend_available: false,
        expected_content_identity: Some(content_identity),
        expected_config_identity: std::fs::symlink_metadata(&profile.config_path)
            .ok()
            .map(|metadata| CapturedFileIdentity::capture(&metadata)),
        tos_references,
        emutos: None,
    };
    Ok((launch, status))
}

fn capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("The Atari ST disk is not a regular non-symlink file.".into());
    }
    Ok(CapturedFileIdentity::capture(&metadata))
}

/// The catalogue-verified Hatari offer for one planner candidate, or `None`
/// when the candidate is not Hatari.
pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "hatari",
            ..
        }
    )
    .then(|| Request::offer(plan, candidate))
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("Hatari running · PID {}", process.pid));
    ui.small("Your game disk is never written. Saves go to a private copy for this game that EmuWiz keeps between plays, with the previous state backed up.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("Hatari", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("Hatari", report),
    }
}

#[cfg(all(test, unix))]
#[path = "hatari_tests.rs"]
mod tests;

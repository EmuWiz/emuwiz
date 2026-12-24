//! Project the existing FS-UAE boot planner's refusal into both Blue entry points.
use super::held_look::{Held, Looker};
use super::*;
use crate::emulator_setup::media_checks::Checked;
use archivefs_core::identity_source::whdload::SlaveArtifact;
use archivefs_core::launch::SelectedWHDLoadSlave;
use archivefs_core::launch::WHDLoadProfileInput;
use archivefs_core::launch::amiberry_whdload_helpers::{
    HelperCheck, KickstartPlaces, check_amiberry_helpers,
};
#[cfg(target_os = "linux")]
use archivefs_core::launch::fsuae_whdload_boot::{BootApproval, inspect_boot};
use archivefs_core::patch_manager::{
    AmigaGameRequest, AmigaProfileDiscoveryRoots, discover_amiga_profiles,
    inspect_amiga_whdload_game,
};
use std::path::Path;
use std::sync::LazyLock;

pub(crate) fn apply(plan: &mut LaunchPlan, context: &AmigaWHDLoadLaunchContext) {
    for candidate in &mut plan.candidates {
        if let LaunchTarget::Standalone {
            adapter_id: "amiberry",
            profile_id,
            ..
        } = &candidate.target
            && let Some((_, _, request)) = context
                .requests
                .iter()
                .find(|(adapter, profile, _)| adapter == "amiberry" && profile == profile_id)
        {
            if !chosen_program_is_out(&request.profile) {
                apply_amiberry(candidate, request);
            }
            continue;
        }
        let LaunchTarget::Standalone {
            adapter_id: "fsuae",
            profile_id,
            ..
        } = &candidate.target
        else {
            continue;
        };
        // FS-UAE for a zipped IPF set needs its own CAPSImg plugin; a
        // missing one is the existing "set up the emulator" step.
        if let Some((_, _, request)) = context
            .ipf_zip
            .iter()
            .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
        {
            // The planner has no runnable path for a ZIP; this route takes
            // the disks out itself at Play, after re-checking the content
            // key from the opened file.
            candidate.blockers.retain(|b| {
                b.kind != archivefs_core::launch::LaunchBlockerKind::ContentNotResolved
            });
            if candidate.blockers.is_empty() {
                candidate.readiness = if candidate.warnings.is_empty() {
                    LaunchReadiness::Ready
                } else {
                    LaunchReadiness::ReadyWithWarnings
                };
            }
            if let Err(detail) =
                archivefs_core::launch::amiga_caps_plugin::require_fsuae_caps_plugin(
                    &request.plugins_dir,
                )
            {
                candidate
                    .blockers
                    .push(archivefs_core::launch::LaunchBlocker::new(
                        archivefs_core::launch::LaunchBlockerKind::FsUaeIpfBackendUnavailable,
                        detail,
                    ));
                candidate.readiness = LaunchReadiness::Blocked;
            }
            continue;
        }
        let Some((_, _, request)) = context
            .requests
            .iter()
            .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
        else {
            continue;
        };
        if chosen_program_is_out(&request.profile) {
            continue;
        }
        let boot = saved_plan(request);
        if !boot.blockers.is_empty() {
            candidate.blockers.extend(boot.blockers);
            candidate.readiness = LaunchReadiness::Blocked;
        }
    }
    plan.summary.ready = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::Ready)
        .count();
    plan.summary.ready_with_warnings = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    plan.summary.blocked = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == LaunchReadiness::Blocked)
        .count();
}

/// The player chose a program for this emulator, and it has gone or cannot be
/// used. That is then all the page says of it (`chosen_copy`): never that
/// nothing was chosen, nor what else the emulator lacks. Asked while drawing:
/// it looks at no file, only at the choices held in memory.
pub(crate) fn chosen_program_is_out(profile: &WHDLoadProfileInput) -> bool {
    use archivefs_core::emulator_install_choice as choices;
    use archivefs_core::patch_manager::AmigaEmulatorKind;
    let saved_under = match profile.emulator {
        AmigaEmulatorKind::Amiberry => "Amiberry",
        AmigaEmulatorKind::FsUae => "FS-UAE",
    };
    profile.executable.is_none()
        && (choices::get(saved_under).is_some() || choices::choices_unreadable().is_some())
}

/// Amiberry's and the player's own folders.
static HELPERS: LazyLock<Looker<HelperCheck>> = LazyLock::new(Looker::new);
/// The Amiberry and FS-UAE set-ups on this computer. Their settings may name
/// files on any drive.
static SETUPS: LazyLock<Looker<Vec<WHDLoadProfileInput>>> = LazyLock::new(Looker::new);
/// FS-UAE's start-up set: its files are read whole, the game's package too.
#[cfg(target_os = "linux")]
static BOOT_SETS: LazyLock<Looker<Result<BootApproval, String>>> = LazyLock::new(Looker::new);

/// "Check again": every answer is looked at anew, and stands until then.
pub(crate) fn look_again() {
    HELPERS.look_again();
    SETUPS.look_again();
    #[cfg(target_os = "linux")]
    BOOT_SETS.look_again();
}

fn roots() -> Option<AmigaProfileDiscoveryRoots> {
    #[cfg(test)]
    if let Some(roots) = TEST_ROOTS.with_borrow(Clone::clone) {
        return Some(roots);
    }
    AmigaProfileDiscoveryRoots::from_environment()
}

#[cfg(test)]
thread_local! {
    static TEST_ROOTS: std::cell::RefCell<Option<AmigaProfileDiscoveryRoots>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's own made-up computer, for the thread of that test.
#[cfg(test)]
pub(crate) fn use_roots(roots: AmigaProfileDiscoveryRoots) {
    TEST_ROOTS.with_borrow_mut(|held| *held = Some(roots));
}

/// Every set-up this WHDLoad game could be started with.
pub(crate) fn setups(game_key: &str, slave: &SlaveArtifact) -> Checked<Vec<WHDLoadProfileInput>> {
    let Some(roots) = roots() else {
        return Checked::Known(Vec::new());
    };
    // Another chosen program is another question, answered at once.
    let key = crate::storage_gate::also(&(format!("{roots:?}"), &slave.hashes.sha256, game_key));
    let (game_key, slave) = (game_key.to_string(), slave.clone());
    let look = move || {
        let discovery = discover_amiga_profiles(&roots);
        discovery
            .profiles
            .iter()
            .filter_map(|profile| {
                let setups = discovery.setups(profile.emulator);
                if !setups.iter().any(|setup| std::ptr::eq(*setup, profile)) {
                    return None;
                }
                let inspection = inspect_amiga_whdload_game(
                    profile,
                    &AmigaGameRequest {
                        verified_amiga_identity: Some(game_key.clone()),
                        bare_slaves: vec![slave.clone()],
                        ..Default::default()
                    },
                );
                Some(WHDLoadProfileInput {
                    emulator: profile.emulator,
                    profile_id: profile.profile_id.clone(),
                    executable: match profile.executable_candidates.as_slice() {
                        [executable] => Some(executable.path.clone()),
                        _ => None,
                    },
                    configuration: profile.global_config_path.clone(),
                    candidate_count: setups.len(),
                    eligible: profile.eligible,
                    kickstart: inspection.health.kickstart.state,
                    verified_identity: game_key.clone(),
                })
            })
            .collect()
    };
    let found = if crate::storage_gate::may_wait() {
        SETUPS.anew(key, look)
    } else {
        SETUPS.held(key, look)
    };
    match found {
        Held::Known(setups) => Checked::Known(setups),
        Held::Looking => Checked::Checking,
        Held::NotAnswering => Checked::Failed("the disk has not answered yet"),
        Held::BrokeOff => Checked::Failed("the check stopped unexpectedly"),
    }
}

fn helpers(
    settings: &Path,
    package: &Path,
    slave: &SelectedWHDLoadSlave,
    program: Option<&Path>,
) -> HelperCheck {
    let key = crate::storage_gate::also(&(settings, package, &slave.sha256, program));
    let look = {
        let (settings, package) = (settings.to_path_buf(), package.to_path_buf());
        let program = program.map(Path::to_path_buf);
        let slave = slave.parsed.clone();
        let places = KickstartPlaces::reader();
        move || {
            check_amiberry_helpers(&settings, &package, &slave, program.as_deref(), &places()).check
        }
    };
    let found = if crate::storage_gate::may_wait() {
        HELPERS.anew(key, look)
    } else {
        HELPERS.held(key, look)
    };
    HelperCheck::NotChecked(
        match found {
            Held::Known(answer) => return answer,
            Held::NotAnswering => {
                "Not checked: the drive with your BIOS folder or Amiberry's files is not answering."
            }
            Held::BrokeOff => {
                "Not checked: EmuWiz could not finish looking at Amiberry's files. Press Check \
                 again."
            }
            Held::Looking => {
                "Not checked: EmuWiz is still looking whether Amiberry has WHDLoad and its \
                 Kickstart files."
            }
        }
        .into(),
    )
}

/// What [`inspect_boot`] says, without the window waiting for it. The start
/// itself inspects everything again.
#[cfg(target_os = "linux")]
pub(crate) fn boot_set(request: &WHDLoadLaunchInput) -> Result<BootApproval, String> {
    let key = crate::storage_gate::also(&(
        request.target.as_ref().map(|target| &target.package_path),
        request.slave.as_ref().map(|slave| &slave.sha256),
        &request.profile.profile_id,
        &request.profile.configuration,
        &request.profile.executable,
    ));
    let look = {
        let request = request.clone();
        move || inspect_boot(&request)
    };
    let found = if crate::storage_gate::may_wait() {
        BOOT_SETS.anew(key, look)
    } else {
        BOOT_SETS.held(key, look)
    };
    Err(match found {
        Held::Known(answer) => return answer,
        Held::NotAnswering => {
            "The drive with FS-UAE's start-up set for WHDLoad games is not answering."
        }
        Held::BrokeOff => {
            "EmuWiz could not finish checking FS-UAE's start-up set for WHDLoad games. Press Check \
             again."
        }
        Held::Looking => "EmuWiz is still checking FS-UAE's start-up set for WHDLoad games.",
    }
    .into())
}

/// What would stop an Amiberry start at Play is said before Play: first the
/// Amiga helper files, then the start's own conditions.
fn apply_amiberry(candidate: &mut LaunchCandidate, request: &WHDLoadLaunchInput) {
    if let (Some(settings), Some(target), Some(slave)) = (
        &request.profile.configuration,
        &request.target,
        &request.slave,
    ) {
        let found = helpers(
            settings,
            &target.package_path,
            slave,
            request.profile.executable.as_deref(),
        );
        match found {
            HelperCheck::Present => {}
            HelperCheck::NotChecked(detail) => {
                candidate
                    .warnings
                    .push(archivefs_core::launch::LaunchWarning::new(
                        LaunchWarningKind::WhdloadHelperNotChecked,
                        detail,
                    ));
                if candidate.readiness == LaunchReadiness::Ready {
                    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
                }
            }
            HelperCheck::Missing(detail) => {
                candidate
                    .blockers
                    .push(archivefs_core::launch::LaunchBlocker::new(
                        archivefs_core::launch::LaunchBlockerKind::WhdloadHelperMissing,
                        detail,
                    ));
            }
        }
    }
    candidate
        .blockers
        .extend(build_amiberry_whdload_command_plan(request).blockers);
    if !candidate.blockers.is_empty() {
        candidate.readiness = LaunchReadiness::Blocked;
    }
}

/// Play stays available when the only open point is that the helper files
/// could not be checked.
pub(super) fn whdload_status_allows_request(candidate: &LaunchCandidate) -> bool {
    candidate.blockers.is_empty()
        && candidate.readiness != LaunchReadiness::Blocked
        && candidate
            .warnings
            .iter()
            .all(|warning| warning.kind == LaunchWarningKind::WhdloadHelperNotChecked)
}

pub(super) fn saved_plan(
    request: &WHDLoadLaunchInput,
) -> archivefs_core::launch::AmigaWHDLoadCommandPlan {
    #[cfg(target_os = "linux")]
    {
        archivefs_core::launch::plan_fsuae_boot_with_saved_trainers(request)
    }
    #[cfg(not(target_os = "linux"))]
    {
        archivefs_core::launch::build_fsuae_whdload_command_plan(request)
    }
}

pub(super) fn show_configuration(
    ui: &mut egui::Ui,
    candidate: &LaunchCandidate,
    context: &AmigaWHDLoadLaunchContext,
) {
    let LaunchTarget::Standalone {
        adapter_id: "fsuae",
        profile_id,
        ..
    } = &candidate.target
    else {
        return;
    };
    let Some((_, _, request)) = context
        .requests
        .iter()
        .find(|(adapter, profile, _)| adapter == "fsuae" && profile == profile_id)
    else {
        return;
    };
    ui.collapsing("WHDLoad saved options and effective launch", |ui| {
        let plan = saved_plan(request);
        if let Some(command) = plan.command {
            ui.label(format!("Selected CUSTOM values: {}", command.trainer.as_ref().map(|t| t.arguments.join(" ")).unwrap_or_else(|| "none".into())));
            ui.label(format!("Verified package: {} · slave: {}", command.target.display(), command.selected_slave));
            ui.label(command.preview);
            ui.small("Generated isolated configuration: template firmware; System read-only; disposable Games writable; no live profile mounts. Source package and emulator settings are preserved. New session saves are discarded.");
        } else {
            for blocker in plan.blockers { ui.label(blocker.detail); }
            ui.label("Saved options have not been handed to a game. Gameplay NOT CONFIRMED.");
        }
    });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchContentRef, LaunchPlanSummary,
    };

    #[test]
    fn missing_boot_template_blocks_panel_and_game_details_without_changing_adf() {
        let request = super::super::amiga_retry_tests::request();
        let context = AmigaWHDLoadLaunchContext {
            requests: vec![("fsuae".into(), request.profile.profile_id.clone(), request)],
            adf: vec![],
            ipf_zip: vec![],
            #[cfg(target_os = "linux")]
            amiberry_adf: Vec::new(),
        };
        let candidate = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "fsuae",
                profile_id: "synthetic".into(),
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: Some("/disposable/game.lha".into()),
                requires_mount: false,
                provenance: "synthetic".into(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let mut adf = candidate.clone();
        if let LaunchTarget::Standalone { profile_id, .. } = &mut adf.target {
            *profile_id = "adf-only".into();
        }
        let mut plan = LaunchPlan {
            platform_id: Some("Amiga".into()),
            game_key: Some("synthetic".into()),
            candidates: vec![candidate, adf.clone()],
            summary: LaunchPlanSummary::default(),
            media_topology: None,
        };
        apply(&mut plan, &context);
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert!(
            plan.candidates[0]
                .blockers
                .iter()
                .any(|b| b.detail.contains("synthetic missing boot template"))
        );
        // Both Game Details and the Launch panel select through this shared
        // typed request gate; a missing template cannot expose a Play request.
        assert!(
            typed_launch_request(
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
                Some(&context),
            )
            .is_none()
        );
        assert_eq!(plan.candidates[1], adf);
        assert_eq!(plan.summary.ready, 1);
        assert_eq!(plan.summary.blocked, 1);
    }

    /// Gives 512 KiB of 0x4E bytes the CRC32 of the A1200's Kickstart 3.1.
    const A1200_CHECKSUM_END: [u8; 4] = [0xc5, 0x3f, 0xbf, 0x66];

    /// Missing: no Play. Not checked: Play, but not "ready". There: ready.
    #[test]
    fn amiberry_is_only_ready_once_whdload_is_where_it_expects_it() {
        let _worker = crate::storage_gate::as_worker();
        let root = tempfile::tempdir().unwrap();
        let boot = root.path().join("WHDBoot");
        std::fs::create_dir(&boot).unwrap();
        let settings = root.path().join("amiberry.conf");
        let roms = root.path().join("ROMs");
        std::fs::create_dir(&roms).unwrap();
        // As Amiberry writes it: no line names a Kickstart.
        std::fs::write(
            &settings,
            format!(
                "whdboot_path={}/\nrom_path={}/\n",
                boot.display(),
                roms.display()
            ),
        )
        .unwrap();
        let mut request = super::super::amiga_retry_tests::request();
        request.identity = archivefs_core::launch::CanonicalIdentityStatus::Resolved(
            archivefs_core::launch::ResolvedIdentity {
                platform_id: "Amiga".into(),
                game_key: "game".into(),
            },
        );
        request.slave = Some(archivefs_core::launch::SelectedWHDLoadSlave {
            sha256: "ab".repeat(32),
            artifact_path: "/disposable/game.lha".into(),
            name: "Game.slave".into(),
            parsed: archivefs_core::identity_source::whdload::ParsedWHDLoadSlave {
                runtime_version: 18,
                struct_size: 64,
                flags: 0,
                base_mem_size: 512 * 1024,
                exec_install: 0,
                game_loader: 0,
                current_dir: None,
                dont_cache: None,
                key_debug: None,
                key_exit: None,
                exp_mem: None,
                name: None,
                copyright: None,
                info: None,
                kick_name: None,
                kick_size: None,
                kick_crc: None,
                kick_hints: Vec::new(),
                config: None,
                extension_bytes: vec![],
            },
        });
        request.profile.emulator = archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry;
        request.profile.executable = Some("/disposable/Amiberry-8.5.0-x86_64.AppImage".into());
        request.profile.configuration = Some(settings.clone());
        request.profile.eligible = true;
        request.profile.kickstart =
            archivefs_core::patch_manager::AmigaKickstartState::NotConfigured;
        request.profile.verified_identity = "game".into();
        let seen = |request: &WHDLoadLaunchInput| {
            let context = AmigaWHDLoadLaunchContext {
                requests: vec![(
                    "amiberry".into(),
                    request.profile.profile_id.clone(),
                    request.clone(),
                )],
                adf: vec![],
                ipf_zip: vec![],
                amiberry_adf: Vec::new(),
            };
            let mut plan = LaunchPlan {
                platform_id: Some("Amiga".into()),
                game_key: Some("game".into()),
                candidates: vec![LaunchCandidate {
                    target: LaunchTarget::Standalone {
                        adapter_id: "amiberry",
                        profile_id: request.profile.profile_id.clone(),
                        profile_path: None,
                    },
                    content: LaunchContentRef {
                        kind: None,
                        container: None,
                        resolved_path: Some("/disposable/game.lha".into()),
                        requires_mount: false,
                        provenance: "synthetic".into(),
                    },
                    firmware: FirmwareReadiness::NotRequired,
                    blockers: vec![],
                    warnings: vec![],
                    readiness: LaunchReadiness::Ready,
                    preference: CandidatePreference::SoleEligible,
                }],
                summary: LaunchPlanSummary::default(),
                media_topology: None,
            };
            apply(&mut plan, &context);
            let candidate = plan.candidates[0].clone();
            let play = typed_launch_request(
                &plan,
                &candidate,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&context),
            )
            .is_some();
            (candidate, play)
        };

        let (candidate, play) = seen(&request);
        assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
        assert!(!play);
        assert_eq!(candidate.blockers.len(), 1, "{:?}", candidate.blockers);
        assert!(candidate.blockers[0].detail.contains("WHDLoad"));

        // "Check again" builds the same request anew and now finds it, but
        // no Kickstart in Amiberry's ROM folder.
        std::fs::write(boot.join("WHDLoad"), b"made up").unwrap();
        let (candidate, play) = seen(&request);
        assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
        assert!(!play);
        assert!(candidate.blockers[0].detail.contains("Kickstart 3.1"));

        // Made-up bytes with the checksum Amiberry knows that Kickstart by.
        let mut rom = vec![0x4e_u8; 512 * 1024 - 4];
        rom.extend(A1200_CHECKSUM_END);
        std::fs::write(roms.join("mine.rom"), rom).unwrap();
        let (candidate, play) = seen(&request);
        assert_eq!(candidate.readiness, LaunchReadiness::Ready);
        assert_eq!(readiness_label_and_tone(&candidate).0, "Ready");
        assert!(play);

        std::fs::write(&settings, "rom_path=/roms").unwrap();
        let (candidate, play) = seen(&request);
        assert_eq!(readiness_label_and_tone(&candidate).0, "Not checked");
        assert!(play);
    }
}

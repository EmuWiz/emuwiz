//! Project the existing FS-UAE boot planner's refusal into both Blue entry points.
use super::*;
use archivefs_core::launch::SelectedWHDLoadSlave;
use archivefs_core::launch::amiberry_whdload_helpers::{
    HelperCheck, KickstartPlaces, check_amiberry_helpers,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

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
            apply_amiberry(candidate, request);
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

/// How long an answer stands before it is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// After this long a drive is said not to answer.
const NOT_ANSWERING: Duration = Duration::from_secs(10);

/// Looks at Amiberry's and the player's own folders. One look at a time, on
/// its own thread: a drive that does not answer holds up only this.
#[derive(Default)]
struct Looks {
    answers: HashMap<u64, (Option<Instant>, HelperCheck)>,
    running: Option<Instant>,
}
static LOOKS: LazyLock<Mutex<Looks>> = LazyLock::new(Mutex::default);

fn looks() -> std::sync::MutexGuard<'static, Looks> {
    LOOKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// "Check again": every answer is looked at anew, and stands until then.
pub(crate) fn look_again() {
    for (at, _) in looks().answers.values_mut() {
        *at = None;
    }
}

fn helpers(settings: &Path, slave: &SelectedWHDLoadSlave, program: Option<&Path>) -> HelperCheck {
    let look = {
        let (settings, program) = (settings.to_path_buf(), program.map(Path::to_path_buf));
        let slave = slave.parsed.clone();
        move || {
            let places = KickstartPlaces::read();
            check_amiberry_helpers(&settings, &slave, program.as_deref(), &places).check
        }
    };
    if crate::storage_gate::may_wait() {
        return look();
    }
    let key = crate::storage_gate::also(&(settings, &slave.sha256, program));
    let mut held = looks();
    let answer = held.answers.get(&key).cloned();
    if let Some((Some(at), answer)) = &answer
        && at.elapsed() < LOOK_AGAIN
    {
        return answer.clone();
    }
    if held.running.is_none() {
        let started = std::thread::Builder::new()
            .name("amiberry-files".into())
            .spawn(move || {
                let answer = look();
                let mut held = looks();
                held.running = None;
                if held.answers.len() >= 64 {
                    held.answers.clear();
                }
                held.answers.insert(key, (Some(Instant::now()), answer));
                drop(held);
                super::row_link::draw_again(Duration::ZERO);
            });
        if started.is_ok() {
            held.running = Some(Instant::now());
            super::row_link::draw_again(NOT_ANSWERING);
        }
    }
    if let Some((_, answer)) = answer {
        return answer;
    }
    HelperCheck::NotChecked(
        if held
            .running
            .is_some_and(|since| since.elapsed() >= NOT_ANSWERING)
        {
            "Not checked: the drive with your BIOS folder or Amiberry's files is not answering."
        } else {
            "Not checked: EmuWiz is still looking whether Amiberry has WHDLoad and its Kickstart \
             files."
        }
        .into(),
    )
}

/// What would stop an Amiberry start at Play is said before Play: first the
/// Amiga helper files, then the start's own conditions.
fn apply_amiberry(candidate: &mut LaunchCandidate, request: &WHDLoadLaunchInput) {
    if let (Some(settings), Some(slave)) = (&request.profile.configuration, &request.slave) {
        let found = helpers(settings, slave, request.profile.executable.as_deref());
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

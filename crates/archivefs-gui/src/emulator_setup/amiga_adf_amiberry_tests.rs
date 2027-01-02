//! Native Amiberry beside FS-UAE for a verified single-disk ADF, through the
//! real planner to Blue's Play action, with stand-in programs in a private
//! directory. Core's own tests prove the profile review and sandbox.
use super::*;

/// Adds a stand-in Amiberry installation with one `.uae` profile.
fn with_amiberry(lab: &mut Lab, kickstart: bool, keep_fsuae: bool) -> PathBuf {
    let base = std::fs::canonicalize(
        lab.adf
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
    )
    .unwrap();
    let root = base.join("amiberry-config");
    fs::create_dir_all(root.join("configs")).unwrap();
    let rom = base.join("kick13.rom");
    if kickstart {
        fs::write(&rom, b"not a verified ROM").unwrap();
    } else {
        let _ = fs::remove_file(&rom);
    }
    fs::write(
        root.join("configs/A500.uae"),
        format!(
            "chipset_compatible=A500\nkickstart_rom_file={}\n",
            rom.display()
        ),
    )
    .unwrap();
    let exe = base.join("bin/amiberry");
    fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    if !keep_fsuae {
        lab.roots.explicit_configuration_roots.clear();
        lab.roots.explicit_executables.clear();
    }
    lab.roots
        .explicit_configuration_roots
        .push((AmigaEmulatorKind::Amiberry, root));
    lab.roots
        .explicit_executables
        .push((AmigaEmulatorKind::Amiberry, exe.clone()));
    exe
}

#[test]
fn amiberry_alone_offers_play_with_its_caveats_and_a_click_revalidates() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let (inputs, action) = play(&lab);
    assert!(inputs.requests.is_empty());
    assert_eq!(inputs.amiberry.len(), 1);
    let GamerPlayAction::Launch(request) = action else {
        panic!("expected Play through Amiberry");
    };
    let warnings = request.unverified_warnings();
    assert!(warnings.contains(&archivefs_core::launch::AMIBERRY_ADF_DISPOSABLE_WARNING));
    assert!(warnings.contains(&archivefs_core::launch::AMIBERRY_ADF_LIMITATION));
    let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(request)) = *request
    else {
        panic!("expected the Amiberry ADF request");
    };
    assert_eq!(request.reviewed.request.selected_content, lab.adf);
    assert_eq!(
        request.reviewed.request.identity_evidence,
        identity().game_key
    );
    // The click re-derives identity from the catalogue; with none, it refuses.
    let before = fs::read(&lab.adf).unwrap();
    let refused = StandaloneLaunchRequest::AmiberryAdf(request).execute();
    assert!(
        matches!(&refused, Err(reason) if reason.contains("catalogue")),
        "{:?}",
        refused.err()
    );
    assert_eq!(fs::read(&lab.adf).unwrap(), before);
}

#[test]
fn with_fs_uae_also_ready_fs_uae_keeps_play_and_amiberry_stays_a_choice() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, true);
    let (inputs, plan, action) = plan_and_play(&lab, &[]);
    assert_eq!(inputs.requests.len(), 1);
    assert_eq!(inputs.amiberry.len(), 1);
    // An upgrade never blocks what worked: FS-UAE keeps one-click Play.
    let GamerPlayAction::Launch(request) = action else {
        panic!("FS-UAE must keep Play when Amiberry is also ready");
    };
    assert!(matches!(
        *request,
        TypedLaunchRequest::Standalone(StandaloneLaunchRequest::FsUaeAdf(_))
    ));
    // Amiberry is still listed, ready, and can be chosen explicitly.
    let amiberry = plan
        .candidates
        .iter()
        .find(|candidate| {
            matches!(
                candidate.target,
                archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "amiberry",
                    ..
                }
            )
        })
        .expect("Amiberry stays a candidate");
    assert_ne!(
        amiberry.readiness,
        archivefs_core::launch::LaunchReadiness::Blocked
    );
    assert_eq!(
        amiberry.preference,
        archivefs_core::launch::CandidatePreference::Undetermined
    );
    let mut chosen = plan.clone();
    chosen.game_key = Some(identity().game_key);
    assert!(archivefs_core::launch::launch_choice::is_choosable(
        &chosen, amiberry
    ));
}

#[test]
fn a_remembered_amiberry_choice_is_honoured_beside_fs_uae() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, true);
    let (inputs, _) = play(&lab);
    let (_, profile_id, _) = inputs.amiberry[0].clone();
    let remembered = [archivefs_core::launch::RememberedPreference {
        adapter_id: "amiberry".into(),
        profile_id,
    }];
    let (_, _, action) = plan_and_play(&lab, &remembered);
    let GamerPlayAction::Launch(request) = action else {
        panic!("the remembered Amiberry choice must start Amiberry");
    };
    assert!(matches!(
        *request,
        TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(_))
    ));
}

#[test]
fn a_missing_kickstart_is_a_visible_firmware_blocker_not_play() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, false, false);
    let (inputs, action) = play(&lab);
    assert!(inputs.amiberry.is_empty());
    let amiberry = inputs
        .profiles
        .iter()
        .find(|p| p.adapter_id == "amiberry")
        .expect("Amiberry listed");
    assert!(amiberry.eligible);
    assert_eq!(amiberry.firmware, FirmwareReadiness::Missing);
    assert!(matches!(action, GamerPlayAction::BlockedTyped(_)));
}

/// #753 acceptance (owner): an unidentified ADF the library already records
/// as Amiga (catalogue loaded, no match) took only FS-UAE's local-media
/// route, so Amiberry was never offered. It is now offered there too, as the
/// same "Try anyway" offer: bound to the disk's own key, warned as not
/// identified, and Play starts it when it is the only Amiga emulator.
#[test]
fn the_local_media_route_offers_amiberry_as_a_try_with_the_warning() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let media = archivefs_core::launch::local_adf_media(&lab.adf).expect("plausible floppy");
    let inputs = local_inputs_for(
        &media,
        "Amiga",
        &lab.roots,
        lab.database.clone(),
        lab.database.with_extension("toml"),
    );
    assert_eq!(inputs.amiberry.len(), 1);
    assert!(inputs.amiberry[0].2.unverified);
    let mut plan = build_launch_plan(
        &inputs.identity,
        &LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(lab.adf.clone()),
            requires_mount: false,
            provenance: "test loose ADF".into(),
        },
        &inputs.profiles,
        &RetroArchEnvironmentReport {
            format_version: 2,
            profiles: Vec::new(),
            diagnostics: Vec::new(),
        },
        &[],
    );
    warn_unidentified_tries(&mut plan, &inputs.amiberry, &inputs.amiberry_refusals);
    let amiberry = plan
        .candidates
        .iter()
        .find(|c| {
            matches!(
                c.target,
                archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "amiberry",
                    ..
                }
            )
        })
        .expect("Amiberry offered");
    assert!(amiberry.warnings.iter().any(|w| w.kind
        == archivefs_core::launch::LaunchWarningKind::IdentityUnverified
        && w.detail == UNIDENTIFIED_AMIBERRY_WARNING));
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
        amiga_whdload: Some(AmigaWHDLoadLaunchContext {
            requests: Vec::new(),
            adf: inputs.requests.clone(),
            ipf_zip: Vec::new(),
            amiberry_adf: inputs.amiberry.clone(),
        }),
        shadps4: None,
    };
    let GamerPlayAction::Launch(request) = gamer_play_action(&input) else {
        panic!("expected Play through Amiberry");
    };
    assert!(matches!(
        *request,
        TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(ref r)) if r.unverified
    ));
}

/// A refused Amiberry try shows its own reason (here: a possible multi-disk
/// set) on the card, not the planner's generic "not eligible".
#[test]
fn a_refused_amiberry_try_shows_its_own_reason() {
    let mut lab = lab("amiga_model = A500", true);
    let disk = lab.adf.with_file_name("Speedball (Disk 1 of 2).adf");
    fs::rename(&lab.adf, &disk).unwrap();
    lab.adf = disk;
    with_amiberry(&mut lab, true, false);
    let key =
        archivefs_core::launch::unverified_media::platform_media_identity_fresh(&lab.adf, "Amiga")
            .expect("the unverified lane's own key");
    let (profiles, requests, refusals) =
        unverified_amiberry_offers(&lab.adf, &key.game_key, &lab.roots).expect("listed");
    assert!(requests.is_empty());
    assert_eq!(refusals.len(), 1);
    assert!(
        refusals[0].reason.contains("multi-disk"),
        "{}",
        refusals[0].reason
    );
    assert!(refusals[0].about_game_file);
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(key),
        &LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(lab.adf.clone()),
            requires_mount: false,
            provenance: "test loose ADF".into(),
        },
        &profiles,
        &RetroArchEnvironmentReport {
            format_version: 2,
            profiles: Vec::new(),
            diagnostics: Vec::new(),
        },
        &[],
    );
    warn_unidentified_tries(&mut plan, &requests, &refusals);
    // Said as a refusal of the game file, not as an emulator still to be
    // set up: Amiberry itself is installed and its profile is fine.
    let blockers = &plan.candidates[0].blockers;
    assert!(
        !blockers
            .iter()
            .any(|b| b.kind == archivefs_core::launch::LaunchBlockerKind::ProfileIneligible),
        "{blockers:?}"
    );
    let blocker = blockers
        .iter()
        .find(|b| {
            b.kind == archivefs_core::launch::LaunchBlockerKind::AmiberryContentFormatUnsupported
        })
        .expect("refused");
    assert!(blocker.detail.contains("multi-disk"), "{}", blocker.detail);
}

/// A refusal about the installation or its profile keeps the setup blocker
/// (Emulator Setup is where it is fixed), with its own reason.
#[test]
fn a_profile_refusal_stays_a_setup_problem_with_its_own_reason() {
    use archivefs_core::launch::{LaunchBlocker, LaunchBlockerKind};
    for (about_game_file, kind) in [
        (false, LaunchBlockerKind::ProfileIneligible),
        (true, LaunchBlockerKind::AmiberryContentFormatUnsupported),
    ] {
        let mut plan = archivefs_core::launch::LaunchPlan {
            platform_id: Some("Amiga".into()),
            game_key: None,
            summary: archivefs_core::launch::LaunchPlanSummary {
                candidates: 1,
                ready: 0,
                ready_with_warnings: 0,
                blocked: 1,
            },
            candidates: vec![archivefs_core::launch::LaunchCandidate {
                target: archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "amiberry",
                    profile_id: "p".into(),
                    profile_path: None,
                },
                content: LaunchContentRef {
                    kind: None,
                    container: None,
                    resolved_path: None,
                    requires_mount: false,
                    provenance: "test".into(),
                },
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                blockers: vec![LaunchBlocker::new(
                    LaunchBlockerKind::ProfileIneligible,
                    "the discovered profile is not eligible",
                )],
                warnings: vec![],
                readiness: archivefs_core::launch::LaunchReadiness::Blocked,
                preference: archivefs_core::launch::CandidatePreference::Undetermined,
            }],
            media_topology: None,
        };
        let refused = AmiberryRefused {
            profile_id: "p".into(),
            reason: "its own reason".into(),
            about_game_file,
        };
        warn_unidentified_tries(&mut plan, &[], &[refused]);
        let blockers = &plan.candidates[0].blockers;
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].kind, kind);
        assert_eq!(blockers[0].detail, "its own reason");
    }
}

/// The trial plan for an unidentified ADF the person confirmed as Amiga
/// ("Try anyway"), through the real planner, the unverified lane's warning
/// step (with or without Amiberry named as re-checking at Play) and Blue's
/// Play action.
fn trial_play(
    lab: &Lab,
    amiberry_rechecks: bool,
) -> (
    AmiberryOffers,
    archivefs_core::launch::LaunchPlan,
    GamerPlayAction,
) {
    let key =
        archivefs_core::launch::unverified_media::platform_media_identity_fresh(&lab.adf, "Amiga")
            .expect("the unverified lane's own key");
    let offers = unverified_amiberry_offers(&lab.adf, &key.game_key, &lab.roots)
        .expect("Amiberry offered for the try");
    let content = LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(lab.adf.clone()),
        requires_mount: false,
        provenance: "test loose ADF".into(),
    };
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(key),
        &content,
        &offers.0,
        &RetroArchEnvironmentReport {
            format_version: 2,
            profiles: Vec::new(),
            diagnostics: Vec::new(),
        },
        &[],
    );
    let routes: Vec<(String, String)> = offers
        .1
        .iter()
        .map(|(adapter, profile, _)| (adapter.clone(), profile.clone()))
        .collect();
    crate::emulator_setup::unverified_media::apply_warning_except(
        &mut plan,
        crate::emulator_setup::unverified_media::SystemBasis::Trial,
        Some(&lab.adf),
        &|candidate| match &candidate.target {
            archivefs_core::launch::LaunchTarget::Standalone {
                adapter_id,
                profile_id,
                ..
            } => {
                amiberry_rechecks
                    && routes
                        .iter()
                        .any(|(adapter, profile)| adapter == adapter_id && profile == profile_id)
            }
            _ => false,
        },
    );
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
        amiga_whdload: Some(AmigaWHDLoadLaunchContext {
            requests: Vec::new(),
            adf: Vec::new(),
            ipf_zip: Vec::new(),
            amiberry_adf: offers.1.clone(),
        }),
        shadps4: None,
    };
    let action = gamer_play_action(&input);
    (offers, plan, action)
}

/// #753 acceptance (owner): "Try anyway" on an unidentified ADF starts
/// Amiberry when it is the only installed Amiga emulator, with the "game not
/// identified" warning; the offer is bound to the file's own `unverified:`
/// key and its click re-derives that key from the file.
#[test]
fn try_anyway_on_an_unidentified_adf_offers_amiberry_play_with_the_warning() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let (offers, plan, action) = trial_play(&lab, true);
    assert_eq!(offers.1.len(), 1);
    let amiberry = plan
        .candidates
        .iter()
        .find(|c| {
            matches!(
                c.target,
                archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "amiberry",
                    ..
                }
            )
        })
        .expect("Amiberry is a candidate");
    assert!(
        amiberry
            .warnings
            .iter()
            .any(|w| w.kind == archivefs_core::launch::LaunchWarningKind::IdentityUnverified),
        "{:?}",
        amiberry.warnings
    );
    let GamerPlayAction::Launch(request) = action else {
        panic!("expected Play through Amiberry");
    };
    let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::AmiberryAdf(request)) = *request
    else {
        panic!("expected the Amiberry ADF request");
    };
    assert!(request.unverified);
    assert!(archivefs_core::launch::unverified_media::is_unverified_key(
        &request.reviewed.request.identity_evidence
    ));
    // A trial offer is never treated as catalogue-verified by the gate,
    // and a verified offer never plays with a warning.
    let mut verified = (*request).clone();
    verified.unverified = false;
    assert!(!crate::launch_readiness_page::amiberry_adf_status_allows_request(amiberry, &verified));
    assert!(crate::launch_readiness_page::amiberry_adf_status_allows_request(amiberry, &request));
}

#[test]
fn without_the_play_recheck_exception_try_anyway_never_reaches_amiberry() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let (_, _, action) = trial_play(&lab, false);
    assert!(matches!(action, GamerPlayAction::BlockedTyped(_)));
}

#[test]
fn try_anyway_counts_amiberry_only_for_an_adf_tried_as_the_amiga() {
    for (path, system) in [
        ("/g/a.adf", "Atari ST"),
        ("/g/a.adf", "Acorn Archimedes"),
        ("/g/a.adz", "Amiga"),
        ("/g/a.st", "Amiga"),
    ] {
        assert!(!has_route(Path::new(path), system), "{path} {system}");
    }
    assert!(unverified_amiberry_inputs(Path::new("/g/a.adf"), "adf-sha1:00").is_none());
}

/// Owner instruction 19 (2026-12-05): an Amiberry installed only as a
/// Flatpak is an installation Blue lists for a floppy game. Its settings
/// folder alone, with the Flatpak itself gone, is not listed. Core's tests
/// prove the launch itself with a stand-in `flatpak`; here the `flatpak`
/// program is whatever this machine has, so the listed installation either
/// carries an offer or says in words that the flatpak program is missing.
#[test]
fn an_amiberry_installed_only_as_a_flatpak_is_listed_for_a_floppy_game() {
    let mut lab = lab("amiga_model = A500", true);
    lab.roots.explicit_configuration_roots.clear();
    lab.roots.explicit_executables.clear();
    let base = std::fs::canonicalize(
        lab.adf
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
    )
    .unwrap();
    lab.roots.home = base.join("home");
    lab.roots.xdg_config_home = base.join("xdg-config");
    lab.roots.xdg_data_home = base.join("xdg-data");
    let app_id = "com.blitterstudio.amiberry";
    let settings = lab
        .roots
        .home
        .join(".var/app")
        .join(app_id)
        .join("config/amiberry");
    fs::create_dir_all(settings.join("configs")).unwrap();
    fs::write(
        settings.join("configs/A500.uae"),
        format!(
            "chipset_compatible=A500\nkickstart_rom_file={}\n",
            base.join("kick13.rom").display()
        ),
    )
    .unwrap();
    let key =
        archivefs_core::launch::unverified_media::platform_media_identity_fresh(&lab.adf, "Amiga")
            .expect("the unverified lane's own key");

    // The settings folder alone: no program, so nothing is listed.
    assert!(unverified_amiberry_offers(&lab.adf, &key.game_key, &lab.roots).is_none());

    // The Flatpak itself, installed for this person.
    let deployed = lab
        .roots
        .xdg_data_home
        .join("flatpak/app")
        .join(app_id)
        .join("current/active");
    fs::create_dir_all(&deployed).unwrap();
    fs::write(deployed.join("metadata"), "[Application]\n").unwrap();
    let (profiles, requests, refusals) =
        unverified_amiberry_offers(&lab.adf, &key.game_key, &lab.roots).expect("listed");
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].adapter_id, "amiberry");
    assert_eq!(
        profiles[0].profile_path.as_deref(),
        Some(settings.as_path())
    );
    assert_eq!(requests.len() + refusals.len(), 1);
    if let Some((_, _, request)) = requests.first() {
        assert!(profiles[0].eligible);
        assert_eq!(
            request.reviewed.request.profile,
            settings.join("configs/A500.uae")
        );
    } else {
        assert!(!profiles[0].eligible);
        assert!(
            refusals[0].reason.contains("flatpak program itself"),
            "{}",
            refusals[0].reason
        );
    }
}

/// #773 review B1: drawing the card reads nothing of the ADF on the
/// interface thread. While the disk's storage has not answered, the local
/// route's "Try anyway" Amiberry offer is not worked out here (it reads the
/// whole disk once per installation); on this computer's own disks it is.
#[test]
fn the_local_media_try_offer_never_reads_the_disk_on_the_drawing_thread() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let media = archivefs_core::launch::local_adf_media(&lab.adf).expect("plausible floppy");
    let inputs = || {
        local_inputs_for(
            &media,
            "Amiga",
            &lab.roots,
            lab.database.clone(),
            lab.database.with_extension("toml"),
        )
    };
    let drawn = crate::storage_gate::on_unanswered_remote_storage(inputs);
    assert!(drawn.amiberry.is_empty(), "read on the drawing thread");
    assert!(drawn.amiberry_refusals.is_empty());
    assert!(!drawn.profiles.iter().any(|p| p.adapter_id == "amiberry"));
    assert_eq!(inputs().amiberry.len(), 1, "local disks answer in place");
}

/// #773 review B2: the same for the unverified lane's "Try anyway" offer,
/// on every look (a held answer is reused, a missing one is never worked
/// out on the interface thread).
#[test]
fn the_try_anyway_offer_never_reads_the_disk_on_the_drawing_thread() {
    let mut lab = lab("amiga_model = A500", true);
    with_amiberry(&mut lab, true, false);
    let key =
        archivefs_core::launch::unverified_media::platform_media_identity_fresh(&lab.adf, "Amiga")
            .expect("the unverified lane's own key");
    let offers = || unverified_amiberry_inputs_in(&lab.adf, &key.game_key, &lab.roots);
    for _ in 0..3 {
        assert!(
            crate::storage_gate::on_unanswered_remote_storage(offers).is_none(),
            "read on the drawing thread"
        );
    }
    assert!(offers().is_some_and(|(_, requests, _)| requests.len() == 1));
}

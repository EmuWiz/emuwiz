use super::*;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
fn stx(path: &Path) {
    let mut b = vec![0u8; 80];
    b[..4].copy_from_slice(b"RSY\0");
    b[4..6].copy_from_slice(&3u16.to_le_bytes());
    b[10] = 1;
    b[16..20].copy_from_slice(&64u32.to_le_bytes());
    b[24..26].copy_from_slice(&9u16.to_le_bytes());
    b[28..30].copy_from_slice(&6250u16.to_le_bytes());
    fs::write(path, b).unwrap();
}
fn fixture() -> (tempfile::TempDir, Selection, HatariProfileDiscoveryRoots) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let disk = root.join("Orbit (Disk 1 of 2).stx");
    stx(&disk);
    let config = root.join("config/hatari/hatari.cfg");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        config.parent().unwrap().join("tos104.img"),
        b"synthetic unknown firmware",
    )
    .unwrap();
    fs::write(
        &config,
        b"[System]\nnModelType=0\n[ROM]\nszTosImageFileName=tos104.img\n",
    )
    .unwrap();
    let exe = root.join("hatari");
    fs::write(&exe, b"#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let roots = HatariProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        explicit_config_roots: vec![],
        portable_config_roots: vec![],
        explicit_executables: vec![exe],
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![]),
    };
    let selection = Selection {
        path: disk,
        source_root: root.into(),
        platform: Some("AtariST".into()),
    };
    (temp, selection, roots)
}
#[test]
fn hatari_readiness_binds_media_profile_tos_and_launches_only_through_the_isolated_session() {
    let (_temp, selection, roots) = fixture();
    let snapshot = gather(selection.clone(), roots);
    assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
    assert_eq!(snapshot.profiles.len(), 1);
    let p = &snapshot.profiles[0];
    assert_eq!(
        p.inspection.health.tos.health,
        patch_manager::HatariTosHealth::PresentUnverified,
        "tos104 filename is not trusted hash evidence"
    );
    assert!(p.inspection.selected_game.verified_title.is_none());
    let cmd = p.command.as_ref().unwrap();
    // The user's own Hatari configuration is never merged in, and drive B is
    // switched off; the real spawn swaps the disk for a private per-game copy.
    let args: Vec<_> = cmd
        .arguments
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|a| a == "--configfile"));
    assert!(
        !args
            .iter()
            .any(|a| a == &p.profile.config_path.to_string_lossy())
    );
    let disk = args.iter().position(|a| a == "--disk-a").unwrap();
    assert_eq!(args[disk + 1], selection.path.to_string_lossy());
    let drive_b = args.iter().position(|a| a == "--drive-b").unwrap();
    assert_eq!(args[drive_b + 1], "off");
    assert!(
        snapshot
            .media
            .contains("membership, order and completeness are unverified")
    );
    let plan = snapshot.plan();
    // One fully preflighted profile is launchable, with the visible
    // identity-unverified warning; nothing is blocked.
    assert!(plan.summary.ready + plan.summary.ready_with_warnings >= 1);
    assert!(plan.candidates.iter().all(|c| c.blockers.is_empty()));
    assert!(plan.candidates.iter().all(|c| {
        c.warnings
            .iter()
            .any(|w| w.kind == launch::LaunchWarningKind::IdentityUnverified)
    }));
    let input = crate::launch_readiness_page::LaunchReadinessInput::AtariSt(snapshot);
    assert!(matches!(
        crate::launch_readiness_page::gamer_play_action(&input),
        crate::launch_readiness_page::GamerPlayAction::Launch(_)
    ));
}
#[test]
fn hatari_missing_firmware_and_malformed_or_unproven_media_remain_explicit() {
    let (temp, selection, roots) = fixture();
    fs::remove_file(temp.path().join("config/hatari/tos104.img")).unwrap();
    let snapshot = gather(selection.clone(), roots.clone());
    assert!(snapshot.profiles[0].command.is_none());
    // Missing firmware must never yield a launch request.
    assert!(snapshot.launch_request().is_none());
    assert!(
        snapshot.profiles[0]
            .refusal
            .as_ref()
            .unwrap()
            .contains("Tos")
            || snapshot.profiles[0]
                .refusal
                .as_ref()
                .unwrap()
                .contains("tos")
    );
    fs::write(&selection.path, b"garbage.stx").unwrap();
    assert!(
        gather(selection.clone(), roots.clone())
            .error
            .unwrap()
            .contains("did not validate")
    );
    let mut unsupported = selection.clone();
    unsupported.path = temp.path().join("disk.ipf");
    assert!(
        gather(unsupported, roots.clone())
            .error
            .unwrap()
            .contains("ST, STX and MSA only")
    );
    let mut conflicting = selection;
    conflicting.platform = Some("Amiga".into());
    assert!(
        gather(conflicting, roots)
            .error
            .unwrap()
            .contains("conflicts")
    );
}
#[test]
fn hatari_selection_change_discards_late_worker_result() {
    let (_temp, selection, roots) = fixture();
    let old = gather(selection.clone(), roots);
    let (tx, rx) = mpsc::channel();
    tx.send(old).unwrap();
    let other = Selection {
        path: selection.path.with_file_name("other.stx"),
        ..selection.clone()
    };
    let state = Arc::new(Mutex::new(Controller {
        selection: Some(selection.clone()),
        pending: Some((selection, rx)),
        ..Default::default()
    }));
    let value = Controller::snapshot(&state, other.clone());
    assert_eq!(value.selection.as_ref(), Some(&other));
    assert!(value.key.is_none());
}

#[test]
fn hatari_actual_blue_builder_and_gamer_summary_offer_play_for_one_good_profile() {
    let (_temp, selection, roots) = fixture();
    let snapshot = gather(selection.clone(), roots);
    let mut app = crate::tests::app_for_operation_tests();
    app.archive_context.focused = Some(selection.path.clone());
    app.selected_evidence_ui.selected_evidence =
        crate::selected_evidence_page::SelectedEvidenceState::Ready {
            generation: 0,
            hasheous: crate::selected_evidence_page::HasheousState::Idle,
            report: Box::new(
                crate::selected_evidence_page::gather_selected_evidence_fast(&selection.path, None)
                    .unwrap(),
            ),
        };
    app.emulator_readiness.hatari = Arc::new(Mutex::new(Controller {
        selection: Some(Selection {
            platform: None,
            ..selection.clone()
        }),
        current: snapshot,
        checked: Some(Instant::now()),
        ..Default::default()
    }));
    let input = app.build_launch_readiness_input(None);
    assert!(matches!(
        &input,
        crate::launch_readiness_page::LaunchReadinessInput::AtariSt(_)
    ));
    let summary = crate::gui_v2::launch_readiness_summary::project(
        &input,
        crate::gui_v2::launch_readiness_summary::ReadinessFreshness::Current,
    );
    // A single preflighted profile now offers Play (isolated session); the old
    // blanket "not authorised" refusal is gone.
    assert!(summary.primary_action.is_some());
    assert!(!summary.explanation.contains("not authorised"));
    assert!(
        summary
            .details
            .iter()
            .any(|d| d.contains("PresentUnverified"))
    );
    let ctx = egui::Context::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            if let crate::launch_readiness_page::LaunchReadinessInput::AtariSt(snapshot) = &input {
                snapshot.show(ui);
            }
        });
    });
}

#[test]
fn hatari_blue_builder_preserves_conflicting_and_other_platform_identity() {
    use archivefs_core::game_identity::*;
    let (_temp, selection, _roots) = fixture();
    let mut app = crate::tests::app_for_operation_tests();
    app.archive_context.focused = Some(selection.path.clone());
    for serials in [vec!["SLUS-98765"], vec!["SLUS-98765", "SLUS-12345"]] {
        let mut report =
            crate::selected_evidence_page::gather_selected_evidence_fast(&selection.path, None)
                .unwrap();
        report.game_identity_report.platform = IdentityPlatform::PlayStation2;
        report.game_identity_report.evidence = serials
            .iter()
            .map(|serial| IdentityEvidence {
                kind: IdentityKind::Ps2Serial,
                status: IdentityStatus::Verified,
                value: Some((*serial).into()),
                confidence: IdentityConfidence::ExactBytes,
                provenance: IdentityProvenance {
                    archive_path: selection.path.clone(),
                    member_path: None,
                    member_index: None,
                    method: "synthetic conflicting/stronger fact".into(),
                },
                diagnostic: "Guard fixture; no real title verification performed".into(),
            })
            .collect();
        app.selected_evidence_ui.selected_evidence =
            crate::selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 0,
                report: Box::new(report),
                hasheous: crate::selected_evidence_page::HasheousState::Idle,
            };
        let input = app.build_launch_readiness_input(None);
        assert!(!matches!(
            &input,
            crate::launch_readiness_page::LaunchReadinessInput::AtariSt(_)
        ));
        if serials.len() > 1 {
            assert!(matches!(
                input,
                crate::launch_readiness_page::LaunchReadinessInput::IdentityConflicting
            ));
        }
    }
}
#[test]
fn hatari_controller_report_shows_joystick_modes_without_button_claims() {
    use crate::launch_readiness_page::controller_readiness::{ControllerState, hatari_report};
    let (temp, selection, roots) = fixture();
    let config = temp.path().join("config/hatari/hatari.cfg");
    let base = "[System]\nnModelType=0\n[ROM]\nszTosImageFileName=tos104.img\n";
    let report_for = |extra: &str| {
        let contents = format!("{base}{extra}");
        fs::write(&config, &contents).unwrap();
        let snapshot = gather(selection.clone(), roots.clone());
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            contents,
            "settings must not be written"
        );
        hatari_report(&snapshot.profiles[0].inspection.config)
    };

    let active = report_for("[Joystick0]\nnJoystickMode=0\n[Joystick1]\nnJoystickMode=1\n");
    assert_eq!(active.state, ControllerState::SettingsFound);
    assert!(
        active
            .detail
            .contains("Joystick 0: disabled · Joystick 1: real joystick"),
        "{}",
        active.detail
    );
    assert!(active.detail.contains("button assignments are not"));

    // Hatari's own default: every port disabled.
    let disabled = report_for("[Joystick0]\nnJoystickMode = 0\n[Joystick1]\nnJoystickMode = 0\n");
    assert_eq!(disabled.state, ControllerState::NoActiveSettings);

    assert_eq!(report_for("").state, ControllerState::Unknown);
}

#[test]
fn hatari_local_route_is_refused_only_for_verification_or_a_foreign_catalogue() {
    use crate::emulator_setup::hatari_dat::CatalogueVerdict;
    let (_temp, selection, roots) = fixture();
    // No catalogue evidence: the labelled-unverified local route works.
    let allowed = gather_checked(
        selection.clone(),
        roots.clone(),
        &CatalogueVerdict::FallbackAllowed,
        &|_| Vec::new(),
    );
    assert!(allowed.error.is_none(), "{:?}", allowed.error);
    assert!(allowed.launch_request().is_some());
    // Another system's catalogue lists these exact bytes: no local route.
    let blocked = gather_checked(
        selection.clone(),
        roots.clone(),
        &CatalogueVerdict::Blocked("Another system's catalogue lists it.".into()),
        &|_| Vec::new(),
    );
    assert!(blocked.error.as_deref().unwrap().contains("not offered"));
    assert!(blocked.profiles.is_empty() && blocked.launch_request().is_none());
    // A catalogue-verified disk never takes the unverified local key.
    let identity = archivefs_core::dat::tosec_disk_identity::TosecDiskLaunchIdentity {
        platform: archivefs_core::dat::tosec_disk_identity::TosecDiskPlatform::AtariSt,
        game_key: "tosec-st-sha1:00".into(),
        source_id: "tosec-st".into(),
        source_revision: "r".into(),
        catalogue_sha256: "0".repeat(64),
        entry_name: "Orbit".into(),
        matched_algorithm: "SHA-1".into(),
        matched_value: "00".into(),
        standalone: archivefs_core::dat::amiga_adf_identity::StandaloneEvidence::TosecSingleMedium,
    };
    let verified = gather_checked(
        selection,
        roots,
        &CatalogueVerdict::Verified(Box::new(identity)),
        &|_| Vec::new(),
    );
    assert!(
        verified
            .error
            .as_deref()
            .unwrap()
            .contains("verified catalogue route")
    );
    assert!(verified.launch_request().is_none());
}

#[test]
fn hatari_local_route_accepts_a_valid_msa_and_refuses_a_malformed_one() {
    let (temp, mut selection, roots) = fixture();
    let msa = temp.path().join("Orbit.msa");
    let mut bytes = Vec::new();
    for value in [0x0E0F_u16, 9, 1, 0, 79] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    for record in 0..160_u32 {
        bytes.extend_from_slice(&(9_u16 * 512).to_be_bytes());
        bytes.extend((0..9 * 512).map(|i| (i + record) as u8));
    }
    fs::write(&msa, &bytes).unwrap();
    selection.path = msa.clone();
    let snapshot = gather(selection.clone(), roots.clone());
    assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
    assert!(snapshot.launch_request().is_some());
    bytes.push(0);
    fs::write(&msa, &bytes).unwrap();
    assert!(
        gather(selection, roots)
            .error
            .unwrap()
            .contains("did not validate")
    );
}

#[test]
fn hatari_tos_reference_from_a_firmware_dat_verifies_and_unknown_stays_unverified() {
    let (temp, selection, roots) = fixture();
    let tos = temp.path().join("config/hatari/tos104.img");
    let bytes = fs::read(&tos).unwrap();
    let hex = |digest: &[u8]| {
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    use sha1::Digest as _;
    let dat = temp
        .path()
        .join("Atari ST - Firmware (TOSEC-v2025-01-15_CM).dat");
    fs::write(
        &dat,
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Atari ST - Firmware</name><description>Atari ST - Firmware (TOSEC-v2025-01-15)</description><category>TOSEC</category><version>2025-01-15</version><author>Tester</author><homepage>TOSEC</homepage></header><game name="TOS v1.04 (1989)(Atari)(UK)"><description>TOS v1.04 (1989)(Atari)(UK)</description><rom name="TOS v1.04 (1989)(Atari)(UK).img" size="{}" crc="{}" md5="{}" sha1="{}"/></game></datafile>"#,
            bytes.len(),
            {
                let mut crc = archivefs_core::identity_source::hashing::Crc32::new();
                crc.update(&bytes);
                crc.finish_hex()
            },
            hex(&md5::Md5::digest(&bytes)),
            hex(&sha1::Sha1::digest(&bytes)),
        ),
    )
    .unwrap();
    let references = crate::emulator_setup::hatari_dat::tos_references_from(&tos, &[dat]);
    assert_eq!(references.len(), 1, "exact firmware DAT match");
    let verified = gather_checked(
        selection.clone(),
        roots.clone(),
        &crate::emulator_setup::hatari_dat::CatalogueVerdict::FallbackAllowed,
        &|_| references.clone(),
    );
    assert_eq!(
        verified.profiles[0].inspection.health.tos.health,
        patch_manager::HatariTosHealth::Verified
    );
    // Unknown TOS (no firmware DAT entry) stays PresentUnverified.
    assert!(crate::emulator_setup::hatari_dat::tos_references_from(&tos, &[]).is_empty());
    let unknown = gather(selection, roots);
    assert_eq!(
        unknown.profiles[0].inspection.health.tos.health,
        patch_manager::HatariTosHealth::PresentUnverified
    );
}

#[test]
fn hatari_catalogue_verdict_fails_closed_on_an_unreadable_catalogue() {
    use crate::emulator_setup::hatari_dat::{CatalogueVerdict, verdict_at};
    let (temp, selection, _roots) = fixture();
    let config = temp.path().join("dat-sources.toml");
    // No library catalogue at all: nothing can be saved about the disk.
    assert_eq!(
        verdict_at(
            &temp.path().join("absent.sqlite3"),
            &config,
            &selection.path
        ),
        CatalogueVerdict::FallbackAllowed
    );
    // A catalogue that exists but cannot be read never verifies anything,
    // and never takes away the local route main offered: a caveat.
    let broken = temp.path().join("library.sqlite3");
    fs::write(&broken, b"not a database").unwrap();
    assert!(matches!(
        verdict_at(&broken, &config, &selection.path),
        CatalogueVerdict::Caveat(_)
    ));
}

/// Review B4: every catalogue refusal that is neither a verification nor a
/// foreign-catalogue match keeps the local, labelled-unverified Play that
/// main offered, with the catalogue's reason shown. Only the verified lane
/// is refused.
#[test]
fn hatari_non_verifying_catalogue_refusals_keep_local_play_with_the_reason_shown() {
    use crate::emulator_setup::hatari_dat::{CatalogueVerdict, verdict_for};
    use archivefs_core::dat::tosec_disk_identity::TosecDiskIdentityRefusal as R;
    let (_temp, selection, roots) = fixture();
    for refusal in [
        R::DiskNumbered("Orbit (Disk 1 of 2)".into()),
        R::CatalogueStale,
        R::InventoryMissing,
        R::InventoryStale,
        R::CompletenessUnknown,
        R::WeakEvidenceOnly,
        R::FileChanged,
        R::Conflicting(vec!["A".into(), "B".into()]),
    ] {
        let reason = refusal.reason();
        let verdict = verdict_for(Ok(Err(refusal.clone())));
        assert_eq!(
            verdict,
            CatalogueVerdict::Caveat(reason.clone()),
            "{refusal:?}"
        );
        let snapshot = gather_checked(selection.clone(), roots.clone(), &verdict, &|_| Vec::new());
        assert!(
            snapshot.error.is_none(),
            "{refusal:?}: {:?}",
            snapshot.error
        );
        assert!(
            snapshot.launch_request().is_some(),
            "{refusal:?}: local Play offered"
        );
        assert!(
            snapshot.details().iter().any(|d| d.contains(&reason)),
            "{refusal:?}: reason shown"
        );
        let plan = snapshot.plan();
        assert!(plan.candidates.iter().all(|c| c.blockers.is_empty()));
        assert!(
            plan.candidates
                .iter()
                .any(|c| c.warnings.iter().any(|w| w.detail.contains(&reason)))
        );
    }
    // An unreadable catalogue: the same caveat, local Play kept.
    assert!(matches!(
        verdict_for(Err("The library catalogue could not be read.".into())),
        CatalogueVerdict::Caveat(_)
    ));
    // Unchanged: no evidence allows, a foreign match blocks.
    assert_eq!(
        verdict_for(Ok(Err(R::NoCurrentMatch))),
        CatalogueVerdict::FallbackAllowed
    );
    assert_eq!(
        verdict_for(Ok(Err(R::NotInLibrary))),
        CatalogueVerdict::FallbackAllowed
    );
    assert!(matches!(
        verdict_for(Ok(Err(R::ForeignCatalogue(
            "Amstrad CPC - Games - [DSK]".into()
        )))),
        CatalogueVerdict::Blocked(_)
    ));
}

/// #753 review: only `.st`/`.stx` (the disks main's local Hatari lane took)
/// enter the verified native lane; `.msa` keeps main's unverified-media route.
#[test]
fn only_st_and_stx_take_the_native_hatari_lanes() {
    use crate::emulator_setup::hatari_dat::{is_native_lane_disk, launch_inputs};
    assert!(is_native_lane_disk(Path::new("/g/Xenon.st")));
    assert!(is_native_lane_disk(Path::new("/g/Xenon.STX")));
    assert!(!is_native_lane_disk(Path::new("/g/Xenon.msa")));
    assert!(launch_inputs(Path::new("/g/Xenon.msa"), Some("AtariST")).is_none());
}

/// #773 review B3: on storage that has not answered, drawing the card
/// neither stats the disk nor opens the catalogue on this thread (the
/// verified lane's verdict is worked out off it, or in place on local disks).
#[test]
fn the_verified_lane_verdict_never_runs_on_the_drawing_thread() {
    use crate::emulator_setup::hatari_dat::{VERDICTS_HERE, launch_inputs};
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("Never Drawn.st");
    stx(&disk);
    let before = VERDICTS_HERE.get();
    for _ in 0..3 {
        let drawn = crate::storage_gate::on_unanswered_remote_storage(|| {
            launch_inputs(&disk, Some("AtariST"))
        });
        assert!(drawn.is_none());
    }
    assert_eq!(
        VERDICTS_HERE.get(),
        before,
        "worked out on the drawing thread"
    );
}

/// No TOS and no EmuTOS: the player is told what to get, from where, and
/// where it goes, and nothing can be started.
#[test]
fn without_any_tos_the_player_is_sent_to_the_official_emutos() {
    let (temp, selection, roots) = fixture();
    fs::remove_file(temp.path().join("config/hatari/tos104.img")).unwrap();
    let snapshot = gather(selection, roots);
    assert!(snapshot.launch_request().is_none());
    let reason = snapshot.reason();
    for words in [
        launch::hatari_emutos::OFFICIAL_SOURCE,
        "etos192uk.img",
        &*temp.path().join("config/hatari").to_string_lossy(),
    ] {
        assert!(reason.contains(words), "{reason}");
    }
}

#[test]
fn without_hatari_the_player_is_told_where_to_get_it() {
    let (_temp, selection, mut roots) = fixture();
    roots.explicit_executables.clear();
    let snapshot = gather(selection, roots);
    assert!(snapshot.launch_request().is_none());
    assert_eq!(snapshot.reason(), launch::hatari_emutos::HATARI_MISSING);
}

/// An own TOS is used without a word about EmuTOS.
#[test]
fn an_own_tos_says_nothing_about_emutos() {
    let (_temp, selection, roots) = fixture();
    let snapshot = gather(selection, roots);
    assert!(snapshot.launch_request().is_some());
    assert!(!snapshot.reason().contains("EmuTOS"));
    assert!(
        snapshot.plan().candidates[0]
            .warnings
            .iter()
            .all(|w| !w.detail.contains("EmuTOS"))
    );
}

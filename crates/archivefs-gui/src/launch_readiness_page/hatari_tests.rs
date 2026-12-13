//! The catalogue-verified Hatari route: offer shape, click-time request and
//! Core preflight with fake Hatari binaries in a private temp tree. The
//! identity here is a fixture standing in for core's DAT check (covered in
//! `archivefs_core::database::tosec_disk_identity_tests`); nothing reads a
//! real library, catalogue, emulator or home directory, and nothing spawns.
use super::*;
use archivefs_core::dat::amiga_adf_identity::StandaloneEvidence;
use archivefs_core::dat::tosec_disk_identity::{TosecDiskLaunchIdentity, tosec_disk_game_key};
use archivefs_core::launch::{
    CandidatePreference, FirmwareReadiness, LaunchContentRef, LaunchWarning, LaunchWarningKind,
};
use std::os::unix::fs::PermissionsExt;

fn st_disk(path: &Path) {
    let total = 9_u32 * 2 * 80;
    let mut image = vec![0_u8; (total * 512) as usize];
    image[0x00] = 0x60;
    image[0x01] = 0x1c;
    image[0x0B..0x0D].copy_from_slice(&512_u16.to_le_bytes());
    image[0x0D] = 2;
    image[0x0E..0x10].copy_from_slice(&1_u16.to_le_bytes());
    image[0x10] = 2;
    image[0x11..0x13].copy_from_slice(&112_u16.to_le_bytes());
    image[0x13..0x15].copy_from_slice(&(total as u16).to_le_bytes());
    image[0x15] = 0xf9;
    image[0x16..0x18].copy_from_slice(&5_u16.to_le_bytes());
    image[0x18..0x1A].copy_from_slice(&9_u16.to_le_bytes());
    image[0x1A..0x1C].copy_from_slice(&2_u16.to_le_bytes());
    std::fs::write(path, image).unwrap();
}

struct Fixture {
    _dir: tempfile::TempDir,
    disk: PathBuf,
    tos: PathBuf,
    roots: HatariProfileDiscoveryRoots,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let disk = root.join("games/Xenon.st");
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    st_disk(&disk);
    let config = root.join("config/hatari/hatari.cfg");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let tos = config.parent().unwrap().join("tos.img");
    std::fs::write(&tos, b"synthetic TOS bytes").unwrap();
    std::fs::write(
        &config,
        b"[System]\nnModelType=0\n[ROM]\nszTosImageFileName=tos.img\n",
    )
    .unwrap();
    let exe = root.join("hatari");
    std::fs::write(&exe, b"#!/bin/sh\nexit 99\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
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
    Fixture {
        _dir: dir,
        disk,
        tos,
        roots,
    }
}

fn identity(disk: &Path) -> TosecDiskLaunchIdentity {
    use sha1::Digest;
    let digest: String = sha1::Sha1::digest(std::fs::read(disk).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    TosecDiskLaunchIdentity {
        platform: TosecDiskPlatform::AtariSt,
        game_key: tosec_disk_game_key(TosecDiskPlatform::AtariSt, "SHA-1", &digest),
        source_id: "tosec-st".into(),
        source_revision: "2025-01-15".into(),
        catalogue_sha256: "0".repeat(64),
        entry_name: "Xenon (1988)(Melbourne House)".into(),
        matched_algorithm: "SHA-1".into(),
        matched_value: digest,
        standalone: StandaloneEvidence::TosecSingleMedium,
    }
}

fn profile(fixture: &Fixture) -> archivefs_core::patch_manager::HatariProfile {
    discover_hatari_profiles(&fixture.roots)
        .profiles
        .into_iter()
        .next()
        .expect("one Hatari profile")
}

fn plan_for(
    fixture: &Fixture,
    key: Option<String>,
    firmware: FirmwareReadiness,
) -> (LaunchPlan, LaunchCandidate) {
    let profile = profile(fixture);
    let identity = match &key {
        Some(key) => CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
            platform_id: "AtariST".into(),
            game_key: key.clone(),
        }),
        None => CanonicalIdentityStatus::Unknown,
    };
    let content = LaunchContentRef {
        kind: Some(archivefs_core::launch::LaunchContentKind::Unknown),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(fixture.disk.clone()),
        requires_mount: false,
        provenance: "test".into(),
    };
    let inputs = [archivefs_core::launch::StandaloneProfileInput {
        adapter_id: "hatari",
        profile_id: profile.profile_id.clone(),
        profile_path: Some(profile.config_path.clone()),
        eligible: true,
        firmware,
    }];
    let env = archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
        format_version: 2,
        profiles: vec![],
        diagnostics: vec![],
    };
    let plan = archivefs_core::launch::build_launch_plan(&identity, &content, &inputs, &env, &[]);
    let candidate = plan.candidates.first().cloned().unwrap_or(LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "hatari",
            profile_id: profile.profile_id.clone(),
            profile_path: Some(profile.config_path.clone()),
        },
        content: plan
            .candidates
            .first()
            .map(|c| c.content.clone())
            .unwrap_or(LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some(fixture.disk.clone()),
                requires_mount: false,
                provenance: "test".into(),
            }),
        firmware,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    });
    (plan, candidate)
}

#[test]
fn a_catalogue_verified_hatari_candidate_gets_a_typed_play_request() {
    let fixture = fixture();
    let identity = identity(&fixture.disk);
    for firmware in [
        FirmwareReadiness::Verified,
        FirmwareReadiness::PresentUnverified,
    ] {
        let (plan, candidate) = plan_for(&fixture, Some(identity.game_key.clone()), firmware);
        assert_eq!(plan.platform_id.as_deref(), Some("AtariST"), "{plan:?}");
        let request = offer_for(&plan, &candidate)
            .expect("hatari candidate")
            .unwrap_or_else(|reason| panic!("{firmware:?}: {reason}"));
        assert!(request.is_catalogue_verified());
        assert_eq!(request.limitation(), VERIFIED_LIMITATION);
        assert_eq!(request.key(), (fixture.disk.clone(), "hatari".to_string()));
    }
}

#[test]
fn the_verified_offer_refuses_local_keys_unknown_identity_and_blockers() {
    let fixture = fixture();
    let identity = identity(&fixture.disk);
    // The local media key never reaches the catalogue route.
    let (plan, candidate) = plan_for(
        &fixture,
        Some("media-sha256:abcd".into()),
        FirmwareReadiness::Verified,
    );
    assert!(matches!(offer_for(&plan, &candidate), Some(Err(_))));
    let (plan, candidate) = plan_for(&fixture, None, FirmwareReadiness::Verified);
    assert!(matches!(offer_for(&plan, &candidate), Some(Err(_)) | None));
    // Missing TOS or any other warning withholds Play.
    let (plan, mut candidate) = plan_for(
        &fixture,
        Some(identity.game_key.clone()),
        FirmwareReadiness::Verified,
    );
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate.warnings = vec![LaunchWarning::new(
        LaunchWarningKind::IdentityUnverified,
        "not verified",
    )];
    assert!(matches!(offer_for(&plan, &candidate), Some(Err(_))));
    let (plan, mut candidate) = plan_for(
        &fixture,
        Some(identity.game_key.clone()),
        FirmwareReadiness::Missing,
    );
    candidate.readiness = LaunchReadiness::Blocked;
    assert!(matches!(offer_for(&plan, &candidate), Some(Err(_))));
}

#[test]
fn the_click_time_request_passes_core_preflight_and_binds_tos_evidence() {
    let fixture = fixture();
    let identity = identity(&fixture.disk);
    let profile = profile(&fixture);
    let content = capture(&fixture.disk).unwrap();
    let tos_sha256: String = {
        use sha2::Digest;
        sha2::Sha256::digest(std::fs::read(&fixture.tos).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let trusted = |path: Option<&Path>| {
        assert!(path.is_some());
        vec![archivefs_core::patch_manager::HatariTosReference {
            sha256: tos_sha256.clone(),
            version: Some("TOS v1.04".into()),
            region: None,
        }]
    };
    let (request, status) = request_for_identity(
        &fixture.roots,
        &fixture.disk,
        &profile.profile_id,
        &profile.config_path,
        &identity,
        content,
        &trusted,
    )
    .unwrap();
    assert!(
        matches!(&status, CanonicalIdentityStatus::Resolved(r) if r.game_key == identity.game_key)
    );
    assert_eq!(request.tos_references.len(), 1);
    let command =
        archivefs_core::launch::preflight_hatari_launch(&request, &fixture.roots, &status)
            .expect("preflight");
    assert_eq!(command.selection.content_path, fixture.disk);

    // A changed disk after the offer is refused before anything else.
    let stale = CapturedFileIdentity { size: 1, ..content };
    let refused = catalogue_request(
        &fixture.roots,
        Path::new("/nonexistent/library.sqlite3"),
        Path::new("/nonexistent/dat-sources.toml"),
        &fixture.disk,
        &profile.profile_id,
        &profile.config_path,
        &identity.game_key,
        stale,
        &trusted,
    );
    assert!(refused.unwrap_err().contains("changed"));
    // No readable catalogue at click time: refused, never launched on the plan alone.
    let refused = catalogue_request(
        &fixture.roots,
        Path::new("/nonexistent/library.sqlite3"),
        Path::new("/nonexistent/dat-sources.toml"),
        &fixture.disk,
        &profile.profile_id,
        &profile.config_path,
        &identity.game_key,
        content,
        &trusted,
    );
    assert!(refused.is_err());
    // A profile that is not rediscovered with the same configuration refuses.
    assert!(
        request_for_identity(
            &fixture.roots,
            &fixture.disk,
            "other-profile",
            &profile.config_path,
            &identity,
            content,
            &trusted,
        )
        .is_err()
    );
}

/// EmuTOS never takes a disk from something that already plays it, and
/// without one the verified disk's page says what to get.
#[test]
fn emutos_is_only_considered_when_nothing_else_can_play() {
    let fixture = fixture();
    let identity = identity(&fixture.disk);
    let (mut playable, _) = plan_for(
        &fixture,
        Some(identity.game_key.clone()),
        FirmwareReadiness::Verified,
    );
    let inputs = crate::emulator_setup::hatari_dat::inputs_for(
        &fixture.disk,
        &identity,
        &fixture.roots,
        &|_| Vec::new(),
    )
    .unwrap();
    let before = format!("{playable:?}");
    crate::emulator_setup::hatari_dat::let_emutos_stand_in(
        &fixture.disk,
        &inputs,
        &mut playable,
        |_| panic!("a plan that can play is not made again"),
    );
    assert_eq!(format!("{playable:?}"), before);

    std::fs::remove_file(&fixture.tos).unwrap();
    let key = Some(identity.game_key.clone());
    let (mut blocked, _) = plan_for(&fixture, key.clone(), FirmwareReadiness::Missing);
    crate::emulator_setup::hatari_dat::let_emutos_stand_in_at(
        &fixture.disk,
        &inputs,
        &mut blocked,
        &fixture.roots,
        |profiles| plan_for(&fixture, key, profiles[0].firmware).0,
    );
    let candidate = &blocked.candidates[0];
    assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
    assert!(
        candidate.blockers.iter().any(|blocker| blocker
            .detail
            .contains(archivefs_core::launch::hatari_emutos::OFFICIAL_SOURCE)),
        "{:?}",
        candidate.blockers
    );
}

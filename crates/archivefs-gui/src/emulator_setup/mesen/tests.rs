use super::*;
use archivefs_core::launch::version_probe::{
    ExecutableStamp, VersionEvidence, VersionSource, hash_regular_file, hex,
};
use archivefs_core::launch::*;
use std::collections::BTreeMap;
use std::path::Path;
use tempfile::tempdir;

pub(crate) const GOOD_SETTINGS: &str = r#"{"Version":"2.1.1","Preferences":{"SingleInstance":false,"OverrideSaveDataFolder":false},"Nes":{},"Video":{}}"#;

/// A disposable Mesen layout: the default XDG profile and a fake program
/// (never run) in a separate folder, so Mesen would use that profile.
pub(crate) struct Layout {
    _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) profile: PathBuf,
    pub(crate) exe: PathBuf,
}

pub(crate) fn layout(settings: &str) -> Layout {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = root.join("config/Mesen2");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(profile.join("settings.json"), settings).unwrap();
    let exe = root.join("bin/Mesen");
    std::fs::write(&exe, b"test executable - never run").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    Layout {
        _dir: dir,
        root,
        profile,
        exe,
    }
}

impl Layout {
    pub(crate) fn roots(&self) -> MesenProfileDiscoveryRoots {
        MesenProfileDiscoveryRoots {
            home: self.root.clone(),
            xdg_config_home: self.root.join("config"),
            explicit_configuration_roots: vec![self.profile.clone()],
            explicit_executables: vec![self.exe.clone()],
            known_version_outputs: BTreeMap::new(),
        }
    }
    pub(crate) fn evidence(&self, version: &str) -> Vec<VersionEvidence> {
        vec![recorded(&self.exe, version)]
    }
}

pub(crate) fn recorded(exe: &Path, version: &str) -> VersionEvidence {
    VersionEvidence {
        executable: exe.to_owned(),
        version: version.into(),
        sha256: hex(&hash_regular_file(exe).unwrap()),
        stamp: ExecutableStamp::of_path(exe).unwrap(),
        source: VersionSource::SelfReportedEmbeddedMetadata,
    }
}

pub(crate) fn nes_rom(dir: &Path) -> PathBuf {
    let rom = dir.join("game.nes");
    let mut bytes = vec![0; 16 + 16384];
    bytes[..4].copy_from_slice(b"NES\x1a");
    bytes[4] = 1;
    std::fs::write(&rom, &bytes).unwrap();
    rom
}

pub(crate) fn fds_disk(dir: &Path) -> PathBuf {
    let fds = dir.join("game.fds");
    let mut side = vec![0; 65500];
    side[0] = 1;
    side[1..15].copy_from_slice(b"*NINTENDO-HVC*");
    side[0x10..0x14].copy_from_slice(b"TST ");
    side[56] = 2;
    side[57] = 1;
    side[58] = 3;
    side[60] = 1;
    side[61..69].copy_from_slice(b"TEST    ");
    side[69..71].copy_from_slice(&0x8000_u16.to_le_bytes());
    side[71..73].copy_from_slice(&4_u16.to_le_bytes());
    side[75] = 4;
    std::fs::write(&fds, side).unwrap();
    fds
}

pub(crate) fn selection(path: &Path) -> Selection {
    Selection {
        path: path.to_owned(),
        identity: canonical_identity_from_game_report(
            &archivefs_core::game_identity::inspect_catalogued_game_identity(path, Some("NES")),
        )
        .0,
        verified: false,
    }
}

/// The readiness snapshot for `selection` (what the background worker does).
pub(crate) fn snapshot_for(
    selection: &Selection,
    roots: MesenProfileDiscoveryRoots,
    store: &[VersionEvidence],
) -> Snapshot {
    gather(selection, roots, store)
}

pub(crate) fn plan_for(selection: &Selection, snapshot: &Snapshot) -> LaunchPlan {
    let inputs = snapshot.inputs().collect::<Vec<_>>();
    let content = LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(selection.path.clone()),
        requires_mount: false,
        provenance: "synthetic".into(),
    };
    let mut plan = build_launch_plan(
        &selection.identity,
        &content,
        &inputs,
        &archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
            format_version: 1,
            profiles: vec![],
            diagnostics: vec![],
        },
        &[],
    );
    snapshot.apply(&mut plan);
    plan
}

pub(crate) fn play_input(plan: LaunchPlan) -> crate::launch_readiness_page::LaunchReadinessInput {
    crate::launch_readiness_page::LaunchReadinessInput::Plan {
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
    }
}

fn first_detail(plan: &LaunchPlan) -> String {
    plan.candidates[0].blockers[0].detail.clone()
}

#[test]
fn a_complete_contract_makes_the_nes_candidate_ready_and_play_offers_mesen() {
    let layout = layout(GOOD_SETTINGS);
    let selection = selection(&nes_rom(&layout.root));
    let snapshot = gather(&selection, layout.roots(), &layout.evidence("2.1.1"));
    assert!(snapshot.inputs().all(|p| p.eligible));
    let plan = plan_for(&selection, &snapshot);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
    let crate::launch_readiness_page::GamerPlayAction::Launch(request) =
        crate::launch_readiness_page::gamer_play_action(&play_input(plan))
    else {
        panic!("a sole ready Mesen route is offered");
    };
    assert_eq!(request.adapter_name(), "Mesen");
}

#[test]
fn missing_wrong_or_stale_version_evidence_blocks_with_its_reason() {
    let layout = layout(GOOD_SETTINGS);
    let selection = selection(&nes_rom(&layout.root));
    for (store, wanted) in [
        (vec![], "Check the Mesen version first"),
        (layout.evidence("1.9.0"), "Mesen 2 only"),
    ] {
        let snapshot = gather(&selection, layout.roots(), &store);
        assert!(snapshot.inputs().all(|p| !p.eligible));
        let plan = plan_for(&selection, &snapshot);
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert!(
            first_detail(&plan).contains(wanted),
            "{}",
            first_detail(&plan)
        );
        let crate::launch_readiness_page::GamerPlayAction::BlockedTyped(blocker) =
            crate::launch_readiness_page::gamer_play_action(&play_input(plan))
        else {
            panic!("blocked");
        };
        assert_eq!(blocker.emulator.as_deref(), Some("Mesen"));
        assert!(blocker.detail.contains(wanted));
    }
    // The program changes after its check: the record no longer applies.
    let store = layout.evidence("2.1.1");
    std::fs::write(&layout.exe, b"a different program, also never run").unwrap();
    let plan = plan_for(&selection, &gather(&selection, layout.roots(), &store));
    assert!(first_detail(&plan).contains("Check the Mesen version first"));
}

#[test]
fn settings_that_forward_or_move_firmware_block_the_candidate() {
    for (settings, wanted) in [
        ("{}", "Preferences"),
        (
            r#"{"Preferences":{"SingleInstance":true}}"#,
            "Single instance",
        ),
        (
            r#"{"Preferences":{"SingleInstance":false,"FirmwareFolder":"/x"}}"#,
            "firmware folder",
        ),
        (
            r#"{"Preferences":{"SingleInstance":false},"Nes":42}"#,
            "typed settings",
        ),
    ] {
        let layout = layout(settings);
        let selection = selection(&nes_rom(&layout.root));
        let plan = plan_for(
            &selection,
            &gather(&selection, layout.roots(), &layout.evidence("2.1.1")),
        );
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert!(
            first_detail(&plan).contains(wanted),
            "{settings}: {}",
            first_detail(&plan)
        );
    }
}

#[test]
fn an_fds_disk_stays_blocked_until_its_bios_is_verified() {
    let layout = layout(GOOD_SETTINGS);
    let fds = fds_disk(&layout.root);
    assert!(mesen_nes::validate_mesen_nes_media(&fds).is_ok());
    let selection = selection(&fds);
    let store = layout.evidence("2.1.1");
    let snapshot = gather(&selection, layout.roots(), &store);
    assert!(
        snapshot
            .inputs()
            .any(|p| p.firmware == FirmwareReadiness::Missing && !p.eligible)
    );
    let plan = plan_for(&selection, &snapshot);
    assert!(
        plan.candidates
            .iter()
            .all(|c| c.readiness == LaunchReadiness::Blocked)
    );
    assert!(first_detail(&plan).contains("FDS requires a verified"));
    // An unrecognised BIOS of the right size is present, not verified.
    std::fs::create_dir(layout.profile.join("Firmware")).unwrap();
    std::fs::write(layout.profile.join("Firmware/disksys.rom"), vec![0; 8192]).unwrap();
    let snapshot = gather(&selection, layout.roots(), &store);
    assert!(snapshot.inputs().all(|p| !p.eligible));
    assert!(
        snapshot
            .inputs()
            .any(|p| p.firmware == FirmwareReadiness::PresentUnverified)
    );
    assert!(matches!(
        crate::launch_readiness_page::gamer_play_action(&play_input(plan_for(
            &selection, &snapshot
        ))),
        crate::launch_readiness_page::GamerPlayAction::BlockedTyped(_)
    ));
}

#[test]
fn unavailable_is_honest_and_blocked() {
    let snapshot = Snapshot::unavailable("No native Mesen installation");
    let input = snapshot.inputs().next().unwrap();
    assert!(!input.eligible);
    assert_eq!(input.firmware, FirmwareReadiness::Unknown);
}

/// An ELF-headed file carrying Mesen's embedded version attributes, the way
/// the official build stores them. Never run.
fn mesen_build(exe: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;
    let mut bytes = b"\x7fELF".to_vec();
    bytes.resize(4096, 0);
    for text in [
        "(C) 2014-2025 Sour".to_owned(),
        version.to_owned(),
        format!("{version}+137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1"),
    ] {
        bytes.push((text.len() * 2) as u8);
        bytes.extend_from_slice(text.as_bytes());
    }
    std::fs::write(exe, bytes).unwrap();
    std::fs::set_permissions(exe, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn an_upgraded_or_updated_mesen_is_read_automatically_and_a_failing_read_blocks_with_its_reason() {
    let layout = layout(GOOD_SETTINGS);
    let selection = selection(&nes_rom(&layout.root));
    let store_path = layout
        .root
        .join("emuwiz-config/mesen_version_evidence.json");
    let load = || archivefs_core::launch::mesen_version::load_version_store(&store_path).unwrap();
    // Upgrade: a configured Mesen with no version record. Read without a
    // button press, recorded, and offered.
    mesen_build(&layout.exe, "2.1.1");
    let snapshot = gather_recording(&selection, layout.roots(), vec![], Some(&store_path));
    assert!(
        snapshot.inputs().all(|p| p.eligible),
        "{:?}",
        snapshot
            .profiles
            .iter()
            .map(|p| &p.blocker)
            .collect::<Vec<_>>()
    );
    assert_eq!(load()[0].version, "2.1.1");
    // Mesen updated to a valid newer build: read again, still offered.
    mesen_build(&layout.exe, "2.1.2");
    let snapshot = gather_recording(&selection, layout.roots(), load(), Some(&store_path));
    assert!(snapshot.inputs().all(|p| p.eligible));
    assert_eq!(load()[0].version, "2.1.2");
    // Replaced by a file whose version cannot be read: blocked, with why.
    std::fs::write(&layout.exe, b"not a Mesen build").unwrap();
    let snapshot = gather_recording(&selection, layout.roots(), load(), Some(&store_path));
    assert!(snapshot.inputs().all(|p| !p.eligible));
    let plan = plan_for(&selection, &snapshot);
    assert!(
        first_detail(&plan).contains("could not read it")
            && first_detail(&plan).contains("try again"),
        "{}",
        first_detail(&plan)
    );
}

/// #753 acceptance: for a game file Mesen cannot open as it is stored, the
/// card and Game Details said "Game file unavailable ... drive may be
/// disconnected" while the same page said the file was found. The generic
/// archive refusal now gives way to Mesen's own reason.
#[test]
fn a_file_mesen_cannot_open_as_stored_says_so_and_never_claims_it_is_missing() {
    use crate::gui_v2::launch_readiness_summary::{
        Cause, ReadinessFreshness, ReadinessPresentationState, project,
    };
    let layout = layout(GOOD_SETTINGS);
    // A UNIF dump: found and readable, but not something Mesen is handed.
    let unf = layout.root.join("game.unf");
    std::fs::write(&unf, b"UNIF\x07\0\0\0").unwrap();
    let selection = Selection {
        path: unf.clone(),
        identity: CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
            platform_id: "NES".into(),
            game_key: "nes-test-key".into(),
        }),
        verified: false,
    };
    let snapshot = gather(&selection, layout.roots(), &layout.evidence("2.1.1"));
    let inputs = snapshot.inputs().collect::<Vec<_>>();
    let content = LaunchContentRef {
        kind: Some(LaunchContentKind::Cartridge),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(unf.clone()),
        requires_mount: false,
        provenance: archivefs_core::launch::ZIPPED_CARTRIDGE_PROVENANCE.into(),
    };
    let mut plan = build_launch_plan(
        &selection.identity,
        &content,
        &inputs,
        &archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
            format_version: 1,
            profiles: vec![],
            diagnostics: vec![],
        },
        &[],
    );
    // What the readiness builder adds for every standalone option on content
    // Play would serve from a temporary place.
    for candidate in &mut plan.candidates {
        candidate.readiness = LaunchReadiness::Blocked;
        candidate.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::ContentNotResolved,
            crate::emulator_setup::readiness_input::ARCHIVE_NEEDS_RETROARCH,
        ));
    }
    snapshot.apply(&mut plan);
    let blockers = &plan.candidates[0].blockers;
    assert_eq!(
        blockers[0].kind,
        LaunchBlockerKind::MesenContentFormatUnsupported
    );
    assert!(
        blockers[0].detail.contains("UNIF"),
        "{}",
        blockers[0].detail
    );
    assert!(
        blockers
            .iter()
            .all(|b| b.kind != LaunchBlockerKind::ContentNotResolved)
    );
    let summary = project(&play_input(plan), ReadinessFreshness::Current);
    assert_ne!(
        summary.status,
        ReadinessPresentationState::SourceUnavailable
    );
    assert_eq!(
        summary.headline,
        "Mesen can't open this game file as it is stored"
    );
    assert!(summary.explanation.contains("found and is unchanged"));
    assert!(!summary.explanation.contains("disconnected"));
    assert!(
        summary
            .findings
            .iter()
            .all(|finding| finding.cause != Cause::GameFileUnavailable),
        "{:?}",
        summary.findings
    );
}

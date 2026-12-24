//! PCSX2's BIOS folder is looked at for a PS2 game and for no other game.
use super::*;
use std::time::{Duration, Instant};

struct Ps2Fixture {
    _directory: tempfile::TempDir,
    iso: PathBuf,
    evidence: selected_evidence_page::SelectedEvidenceState,
    readiness: EmulatorReadinessState,
}

impl Ps2Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let iso = directory.path().join("games/x/game.iso");
        std::fs::create_dir_all(iso.parent().unwrap()).unwrap();
        std::fs::write(&iso, b"direct ISO fixture bytes").unwrap();
        let roots = archivefs_core::patch_manager::Pcsx2ProfileDiscoveryRoots {
            home: directory.path().join("home"),
            xdg_config_home: directory.path().join("config"),
            xdg_data_home: directory.path().join("data"),
            documents_home: directory.path().join("home/Documents"),
            flatpak_system_root: directory.path().join("system-flatpak"),
            appimage_directory: None,
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            path_override: Some(Vec::new()),
        };
        let profile = roots.xdg_config_home.join("PCSX2");
        std::fs::create_dir_all(profile.join("bios")).unwrap();
        std::fs::write(profile.join("PCSX2.ini"), b"[Filenames]\n").unwrap();
        let discovery = archivefs_core::patch_manager::discover_pcsx2_profiles(&roots).unwrap();
        assert!(
            !discovery.profiles.is_empty(),
            "the fixture needs one profile"
        );
        let report = selected_evidence_page::gather_selected_evidence_fast(&iso, None).unwrap();
        let readiness = EmulatorReadinessState {
            pcsx2_launch_profiles: Pcsx2LaunchProfilesState::Ready(
                crate::Pcsx2LaunchProfilesReady { discovery, roots },
            ),
            ..EmulatorReadinessState::default()
        };
        Self {
            _directory: directory,
            iso,
            evidence: selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 1,
                report: Box::new(report),
                hasheous: selected_evidence_page::HasheousState::Idle,
            },
            readiness,
        }
    }

    /// The input as the card builds it, for a game whose folder says `system`
    /// and whose catalogue match verifies it as the system `id`: the card
    /// reaches the emulator checks only once the system is resolved.
    fn build(&self, system: &'static str, id: &'static str) {
        let iso = self.iso.clone();
        let hint = move |p: &Path| (p == iso).then(|| system.to_string());
        let _ = ReadinessSources {
            readiness: &self.readiness,
            evidence: &self.evidence,
            focused: Some(&self.iso),
            cheat_workflow: &None,
            database_snapshot: None,
            database_generation: 0,
            freshness_for: &|_, _| archivefs_core::launch::EvidenceFreshness::Current,
            member_path: &|_| None,
            is_scummvm_folder: &|_| false,
            loose_ref: &|_| Checked::Known(None),
            is_arcade_set_directory: &|_| false,
            platform_hint: &hint,
            platform_source: &|_| None,
            verified_system: &|_| Checked::Known(Some(id)),
            verified_then_changed: &|_| Checked::Known(None),
            system_trial: &|_| None,
            remembered_system: &|_| None,
            system_unknown: &|_| false,
            firmware_use: crate::emulator_setup::firmware_answers::FirmwareUse::Fresh,
        }
        .build(None);
    }
}

#[test]
fn a_resolved_ps2_game_gets_its_bios_answer() {
    let fixture = Ps2Fixture::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while fixture.readiness.pcsx2_bios_cache.computed() == 0 {
        fixture.build("PlayStation 2", "PS2");
        assert!(
            Instant::now() < deadline,
            "no BIOS answer for a resolved PS2 game"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_game_of_another_system_never_makes_the_page_look_at_pcsx2s_bios_folder() {
    let fixture = Ps2Fixture::new();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        fixture.build("PSP", "PSP");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(fixture.readiness.pcsx2_bios_cache.computed(), 0);
    assert!(
        fixture.readiness.pcsx2_bios_cache.is_checking(),
        "never asked at all"
    );
}

#[test]
fn the_system_check_follows_what_the_card_goes_by() {
    use archivefs_core::game_identity::IdentityPlatform;
    use archivefs_core::launch::CanonicalIdentityStatus as Status;
    let unknown = Status::Unknown;
    assert!(is_ps2_game(&unknown, None, Some("PlayStation 2"), None));
    assert!(is_ps2_game(&unknown, None, None, Some("PS2")));
    assert!(is_ps2_game(
        &unknown,
        Some(IdentityPlatform::PlayStation2),
        None,
        None
    ));
    assert!(!is_ps2_game(&unknown, None, Some("PSP"), None));
    assert!(!is_ps2_game(
        &unknown,
        Some(IdentityPlatform::Psp),
        Some("PlayStation"),
        None
    ));
    assert!(!is_ps2_game(&unknown, None, None, None));
}

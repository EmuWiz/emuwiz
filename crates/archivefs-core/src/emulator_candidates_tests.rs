use super::{
    RetroArchCores, candidates_for, core_only_in_other_retroarch, cores_of_used_retroarch,
};
use crate::emulator_inventory::{InstallationType, VersionConfidence, VersionSource};
use crate::emulator_lifecycle::{
    EmulatorLifecycleInstallation, EmulatorLifecycleProjection, ExactBinding, LifecycleChannel,
    LifecycleProvenance, LifecycleState, LocalHealth, OwnershipCategory, UpdateAuthority,
    VersionEvidence,
};
use crate::emulator_recommendation::{Action, Feature, GameIdentity, recommend};
use crate::launch::installation_support::LaunchSupport;

fn install(id: &str, binding: ExactBinding, health: LocalHealth) -> EmulatorLifecycleInstallation {
    EmulatorLifecycleInstallation {
        emulator_id: id.into(),
        exact_binding: binding,
        installation_type: InstallationType::Unknown,
        ownership_category: OwnershipCategory::Unknown,
        version: VersionEvidence {
            version: None,
            raw_output: None,
            source: VersionSource::Unknown,
            confidence: VersionConfidence::Unknown,
        },
        channel: LifecycleChannel::Unknown,
        local_health: health,
        launch_readiness: None,
        launch_support: LaunchSupport::NotAssessed,
        package: None,
        update_authority: UpdateAuthority::Unknown,
        update_status: None,
        selected: false,
        provenance: LifecycleProvenance {
            discovered_by: vec!["fixture".into()],
            selected_by: Vec::new(),
            package_manager: None,
            flatpak_scope: None,
            metadata_timestamp_unix: None,
        },
    }
}

fn native(path: &str) -> ExactBinding {
    ExactBinding::NativeExecutable { path: path.into() }
}

fn projection(
    id: &str,
    state: LifecycleState,
    installations: Vec<EmulatorLifecycleInstallation>,
) -> EmulatorLifecycleProjection {
    EmulatorLifecycleProjection {
        schema_version: 1,
        emulator_id: id.into(),
        state,
        selected: None,
        stale_selected: false,
        installations,
    }
}

/// Cores in the system RetroArch's folders only.
fn cores(names: &[&str]) -> RetroArchCores {
    RetroArchCores {
        native: names.iter().map(|n| (*n).to_string()).collect(),
        flatpak: Default::default(),
    }
}

fn flatpak_cores(names: &[&str]) -> RetroArchCores {
    RetroArchCores {
        native: Default::default(),
        flatpak: names.iter().map(|n| (*n).to_string()).collect(),
    }
}

fn retroarch() -> EmulatorLifecycleProjection {
    projection(
        "RetroArch",
        LifecycleState::InstalledUnknownVersion,
        vec![install(
            "RetroArch",
            native("/usr/games/retroarch"),
            LocalHealth::Healthy,
        )],
    )
}

#[test]
fn an_empty_machine_lists_every_option_as_not_installed_and_recommends_installing_the_best() {
    let found = candidates_for("PS2", &[], &RetroArchCores::default());
    let names: Vec<_> = found
        .iter()
        .map(|c| (c.emulator.as_str(), c.core.as_deref(), c.installed))
        .collect();
    assert_eq!(
        names,
        [
            ("PCSX2", None, false),
            ("RetroArch", Some("pcsx2"), false),
            ("RetroArch", Some("play"), false),
        ]
    );
    let game = GameIdentity {
        platform: "PS2".into(),
        ..GameIdentity::default()
    };
    let answer = recommend(&game, &Feature::Play, &found, None).unwrap();
    assert_eq!(answer.recommended.emulator, "PCSX2");
    assert!(answer.actions.contains(&Action::Install(found[0].clone())));
}

#[test]
fn an_installed_emulator_carries_its_update_centre_key_and_known_update() {
    let lifecycle = [projection(
        "PCSX2",
        LifecycleState::InstalledUpdateAvailable,
        vec![install(
            "PCSX2",
            native("/opt/pcsx2/pcsx2-qt"),
            LocalHealth::Healthy,
        )],
    )];
    let found = candidates_for("ps2", &lifecycle, &RetroArchCores::default());
    assert!(found[0].installed);
    assert!(found[0].needs_update);
    assert_eq!(found[0].install_id.as_deref(), Some("/opt/pcsx2/pcsx2-qt"));
}

#[test]
fn an_unknown_version_is_never_reported_as_needing_an_update() {
    let lifecycle = [projection(
        "PCSX2",
        LifecycleState::InstalledUnknownVersion,
        vec![install(
            "PCSX2",
            native("/opt/pcsx2/pcsx2-qt"),
            LocalHealth::UnknownVersion,
        )],
    )];
    let found = candidates_for("PS2", &lifecycle, &RetroArchCores::default());
    assert!(found[0].installed);
    assert!(!found[0].needs_update);
}

#[test]
fn a_missing_executable_does_not_count_as_installed() {
    let lifecycle = [projection(
        "DuckStation",
        LifecycleState::Broken,
        vec![install(
            "DuckStation",
            native("/gone/duckstation"),
            LocalHealth::MissingExecutable,
        )],
    )];
    let found = candidates_for("PSX", &lifecycle, &RetroArchCores::default());
    assert!(!found[0].installed);
    assert_eq!(found[0].install_id, None);
}

#[test]
fn the_selected_installation_wins_and_a_flatpak_is_keyed_by_its_app_id() {
    let mut chosen = install(
        "PPSSPP",
        ExactBinding::FlatpakApp {
            app_id: "org.ppsspp.PPSSPP".into(),
        },
        LocalHealth::Healthy,
    );
    chosen.selected = true;
    let lifecycle = [projection(
        "PPSSPP",
        LifecycleState::MultipleInstallations,
        vec![
            install("PPSSPP", native("/usr/bin/ppsspp"), LocalHealth::Healthy),
            chosen,
        ],
    )];
    let found = candidates_for("PSP", &lifecycle, &RetroArchCores::default());
    assert_eq!(found[0].install_id.as_deref(), Some("org.ppsspp.PPSSPP"));
}

#[test]
fn a_core_counts_only_when_retroarch_itself_is_installed() {
    let without = candidates_for("Game Boy", &[], &cores(&["gambatte", "mgba"]));
    assert!(without.iter().all(|c| !c.installed));

    let with = candidates_for("Game Boy", &[retroarch()], &cores(&["gambatte"]));
    let gambatte = with
        .iter()
        .find(|c| c.core.as_deref() == Some("gambatte"))
        .unwrap();
    assert!(gambatte.installed);
    assert_eq!(gambatte.install_id.as_deref(), Some("/usr/games/retroarch"));
    let mgba = with
        .iter()
        .find(|c| c.core.as_deref() == Some("mgba"))
        .unwrap();
    assert!(!mgba.installed);
}

#[test]
fn the_recommendation_uses_the_installed_core_that_accepts_the_game() {
    let lifecycle = [retroarch()];
    let found = candidates_for("Game Boy", &lifecycle, &cores(&["gambatte", "mgba"]));
    let camera = GameIdentity {
        platform: "Game Boy".into(),
        gb_cartridge_type: Some(0xFC),
        ..GameIdentity::default()
    };
    let answer = recommend(&camera, &Feature::Play, &found, None).unwrap();
    assert_eq!(answer.recommended.core.as_deref(), Some("mgba"));
    assert!(answer.recommended.installed);
}

#[test]
fn a_system_without_a_known_emulator_has_no_candidates() {
    assert!(candidates_for("Unknown Console", &[retroarch()], &cores(&["mgba"])).is_empty());
}

fn flatpak_retroarch(selected: bool) -> crate::emulator_lifecycle::EmulatorLifecycleInstallation {
    let mut flatpak = install(
        "RetroArch",
        ExactBinding::FlatpakApp {
            app_id: "org.libretro.RetroArch".into(),
        },
        LocalHealth::Healthy,
    );
    flatpak.selected = selected;
    flatpak
}

#[test]
fn a_core_only_in_the_flatpak_does_not_let_the_system_retroarch_play() {
    // Only the system RetroArch is installed; the Flatpak folder is a leftover.
    let found = candidates_for("Game Boy", &[retroarch()], &flatpak_cores(&["mgba"]));
    let mgba = found
        .iter()
        .find(|c| c.core.as_deref() == Some("mgba"))
        .unwrap();
    assert!(!mgba.installed);
    // A leftover folder of a RetroArch that is not installed is not mentioned.
    assert_eq!(
        core_only_in_other_retroarch(&[retroarch()], &flatpak_cores(&["mgba"]), "mgba"),
        None
    );
}

#[test]
fn with_both_retroarchs_the_player_is_told_which_one_has_the_core() {
    let mut system = install(
        "RetroArch",
        native("/usr/games/retroarch"),
        LocalHealth::Healthy,
    );
    system.selected = true;
    let both = [projection(
        "RetroArch",
        LifecycleState::MultipleInstallations,
        vec![system, flatpak_retroarch(false)],
    )];
    let cores = flatpak_cores(&["mgba"]);
    let found = candidates_for("Game Boy", &both, &cores);
    assert!(
        !found
            .iter()
            .find(|c| c.core.as_deref() == Some("mgba"))
            .unwrap()
            .installed
    );
    assert_eq!(
        core_only_in_other_retroarch(&both, &cores, "mgba"),
        Some("the Flatpak RetroArch")
    );
    assert_eq!(
        core_only_in_other_retroarch(&both, &cores, "gambatte"),
        None
    );
}

#[test]
fn the_selected_flatpak_retroarch_reads_only_its_own_cores() {
    let both = [projection(
        "RetroArch",
        LifecycleState::MultipleInstallations,
        vec![
            install(
                "RetroArch",
                native("/usr/games/retroarch"),
                LocalHealth::Healthy,
            ),
            flatpak_retroarch(true),
        ],
    )];
    let cores = RetroArchCores {
        native: ["gambatte".to_string()].into(),
        flatpak: ["mgba".to_string()].into(),
    };
    let found = candidates_for("Game Boy", &both, &cores);
    let installed = |core: &str| {
        found
            .iter()
            .find(|c| c.core.as_deref() == Some(core))
            .unwrap()
            .installed
    };
    assert!(installed("mgba"));
    assert!(!installed("gambatte"));
    assert_eq!(
        core_only_in_other_retroarch(&both, &cores, "gambatte"),
        Some("the system RetroArch")
    );
    assert_eq!(cores.merged().len(), 2);
}

#[test]
fn coverage_uses_only_the_cores_of_the_retroarch_emuwiz_starts() {
    let cores = RetroArchCores {
        native: ["gambatte".to_string()].into(),
        flatpak: ["mgba".to_string()].into(),
    };
    assert_eq!(
        cores_of_used_retroarch(&[retroarch()], &cores),
        ["gambatte".to_string()].into()
    );
    assert!(cores_of_used_retroarch(&[], &cores).is_empty());
}

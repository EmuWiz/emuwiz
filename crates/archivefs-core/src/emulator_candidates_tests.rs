use std::collections::BTreeSet;

use super::candidates_for;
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

fn cores(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_string()).collect()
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
    let found = candidates_for("PS2", &[], &BTreeSet::new());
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
    let found = candidates_for("ps2", &lifecycle, &BTreeSet::new());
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
    let found = candidates_for("PS2", &lifecycle, &BTreeSet::new());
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
    let found = candidates_for("PSX", &lifecycle, &BTreeSet::new());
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
    let found = candidates_for("PSP", &lifecycle, &BTreeSet::new());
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

use std::path::PathBuf;

use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
use archivefs_core::launch::installation::LaunchInstallation;
use archivefs_core::launch::play_installation::{
    InstallKind, PlayInstallationFacts, SaveFoldersState,
};
use archivefs_core::launch::{
    CandidatePreference, FirmwareReadiness, LaunchContentRef, LaunchReadiness,
};
use archivefs_core::patch_manager::CheatDestinationRequest;

use super::*;

fn pick(profile_kind: ProfileKind, core: &str) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind,
                scope: ProfileScope::User,
            },
            core_stem: core.into(),
            platform_id: "PSX",
        },
        content: LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: Some("/roms/ff7.chd".into()),
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

/// Play starts the copy whose settings are in `/{copy}`, with `core`.
fn plays(copy: &str, core: &str) -> PlayInstallation {
    PlayInstallation::Exact(Box::new(PlayInstallationFacts {
        emulator: "retroarch".into(),
        profile_id: copy.into(),
        display_name: format!("RetroArch, {copy}"),
        kind: InstallKind::Native,
        program: "/usr/bin/retroarch".into(),
        launch: LaunchInstallation::Native,
        settings_folder: format!("/{copy}").into(),
        config_file: None,
        overrides: vec![],
        save_folders: vec![],
        save_folders_state: SaveFoldersState::Known,
        core: Some(core.into()),
        core_library: Some(format!("/{copy}/cores/{core}_libretro.so").into()),
        shared_with: vec![],
    }))
}

/// Cheats chosen for the copy in `/{copy}`, with `core`.
fn cheats_for(copy: &str, core: &str) -> Target {
    Target {
        game_file: None,
        request: CheatDestinationRequest {
            profile_cheat_root: format!("/{copy}/cheats").into(),
            retroarch_core: Some(core.into()),
            retroarch_core_required: true,
            platform: None,
            content_basename: Some("ff7".into()),
            playlist_name: None,
            catalogue_name: "ff7".into(),
        },
        core_file: Some(format!("/{copy}/cores/{core}_libretro.so").into()),
        configuration: Some(format!("/{copy}/retroarch.cfg").into()),
        settings_folder: Some(format!("/{copy}").into()),
        plays: PlayPick::default(),
    }
}

#[test]
fn cheats_go_only_to_the_copy_and_core_play_uses() {
    let native = plays("native", "swanstation");
    assert_eq!(
        same_as_play(&cheats_for("native", "swanstation"), &native),
        Ok(())
    );
    // The Flatpak was picked for the cheats, but only the native copy plays.
    let why = same_as_play(&cheats_for("flatpak", "swanstation"), &native).unwrap_err();
    assert!(
        why.contains("RetroArch, native") && why.contains("Nothing was changed"),
        "{why}"
    );
    let why = same_as_play(&cheats_for("native", "pcsx_rearmed"), &native).unwrap_err();
    assert!(why.contains("core swanstation, not pcsx_rearmed"), "{why}");
    // The same name, but another file than the one Play loads.
    let mut moved = cheats_for("native", "swanstation");
    moved.core_file = Some(PathBuf::from("/elsewhere/swanstation_libretro.so"));
    assert!(same_as_play(&moved, &native).is_err());
}

#[test]
fn nothing_goes_anywhere_when_play_cannot_say_which_copy() {
    let target = cheats_for("native", "swanstation");
    let asks = PlayInstallation::Ambiguous {
        emulator: "retroarch".into(),
        reason: "two copies".into(),
    };
    let gone = PlayInstallation::Gone {
        emulator: "retroarch".into(),
        what: "the one you chose is gone".into(),
    };
    for (play, said, next) in [
        (asks, "two copies", "Open Emulators"),
        (gone, "the one you chose is gone", "Put that right first"),
    ] {
        let why = same_as_play(&target, &play).unwrap_err();
        assert!(why.contains(said) && why.contains(next), "{why}");
        assert!(why.contains("nothing was changed"), "{why}");
    }
}

/// Each answer that is not "this RetroArch and core" refuses, and says why.
#[test]
fn plays_here_waits_ties_and_other_emulators_write_nothing() {
    let mut target = cheats_for("native", "swanstation");
    // Not checked yet: no guess from the settings file, a wait.
    target.plays = PlayPick::NotChecked;
    let why = plays_here(&target).unwrap_err();
    assert!(
        why.contains("not finished checking") && why.contains("nothing was changed"),
        "{why}"
    );
    target.plays = PlayPick::Tie;
    let why = plays_here(&target).unwrap_err();
    assert!(
        why.contains("cannot tell which RetroArch and core"),
        "{why}"
    );
    target.plays = PlayPick::of(Some(&standalone()));
    assert_eq!(target.plays, PlayPick::OtherEmulator);
    let why = plays_here(&target).unwrap_err();
    assert!(why.contains("another emulator"), "{why}");
    assert_eq!(PlayPick::of(None), PlayPick::Tie);
    assert_eq!(PlayPick::default(), PlayPick::NotChecked);
    assert_eq!(PlayPick::Tie.core(), None);
}

/// The whole chain once the checks have finished: Play prefers one of two
/// cores, the pick is that core, a write for the other core is refused and the
/// one for Play's core passes.
#[test]
fn a_finished_check_lets_only_the_core_play_prefers_write() {
    let mut preferred = pick(ProfileKind::Native, "swanstation");
    preferred.preference = CandidatePreference::Remembered;
    let mut other = pick(ProfileKind::Native, "pcsx_rearmed");
    other.preference = CandidatePreference::Undetermined;
    let input = crate::gui_v2::launch_readiness_summary::tests::plan(vec![preferred, other]);
    let picked = PlayPick::from_input(&input).unwrap();
    assert_eq!(picked.core(), Some("swanstation"));
    let play = plays("native", "swanstation");
    let mut right = cheats_for("native", "swanstation");
    right.plays = picked.clone();
    assert_eq!(same_as_play(&right, &play), Ok(()));
    let mut wrong = cheats_for("native", "pcsx_rearmed");
    wrong.plays = picked;
    assert!(same_as_play(&wrong, &play).is_err());
}

/// Finished "no" answers are not a wait, and say where to go.
#[test]
fn finished_answers_that_play_cannot_start_are_not_a_wait() {
    use crate::launch_readiness_page::{IdentityUnknownReason, LaunchReadinessInput};
    for input in [
        LaunchReadinessInput::IdentityConflicting,
        LaunchReadinessInput::InspectionIncomplete,
        LaunchReadinessInput::DiscFilesUnresolved("track 2".into()),
        LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed),
    ] {
        let picked = PlayPick::from_input(&input).unwrap();
        assert!(matches!(picked, PlayPick::CannotStart(_)), "{picked:?}");
    }
    // Every candidate blocked (a missing BIOS): not a tie either.
    let mut blocked = pick(ProfileKind::Native, "swanstation");
    blocked.readiness = LaunchReadiness::Blocked;
    let picked = PlayPick::from_input(&crate::gui_v2::launch_readiness_summary::tests::plan(vec![
        blocked,
    ]))
    .unwrap();
    let mut target = cheats_for("native", "swanstation");
    target.plays = picked;
    let why = plays_here(&target).unwrap_err();
    assert!(
        why.contains("Play page") && why.contains("Nothing was changed"),
        "{why}"
    );
}

fn standalone() -> LaunchCandidate {
    let mut c = pick(ProfileKind::Native, "swanstation");
    c.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "x".into(),
        profile_path: None,
    };
    c
}

fn plan_input(
    candidate: LaunchCandidate,
    scanned: bool,
) -> crate::launch_readiness_page::LaunchReadinessInput {
    let mut input = crate::gui_v2::launch_readiness_summary::tests::plan(vec![candidate]);
    if let crate::launch_readiness_page::LaunchReadinessInput::Plan {
        retroarch_scanned, ..
    } = &mut input
    {
        *retroarch_scanned = scanned;
    }
    input
}

/// What the window's remembered launch input says becomes the pick; an input
/// that says nothing yet (evidence or RetroArch not read) changes nothing.
#[test]
fn the_pick_comes_from_the_launch_input_and_waits_for_it() {
    use crate::launch_readiness_page::LaunchReadinessInput;
    let swan = pick(ProfileKind::Native, "swanstation");
    assert_eq!(
        PlayPick::from_input(&plan_input(swan.clone(), true)),
        Some(PlayPick::of(Some(&swan)))
    );
    assert_eq!(PlayPick::from_input(&plan_input(swan.clone(), false)), None);
    assert_eq!(
        PlayPick::from_input(&LaunchReadinessInput::EvidenceNotLoaded),
        None
    );
    assert_eq!(
        PlayPick::from_input(&plan_input(standalone(), true)),
        Some(PlayPick::OtherEmulator)
    );
    // Two equally good cores: a tie, not a guess.
    let mut two = plan_input(swan.clone(), true);
    if let LaunchReadinessInput::Plan { plan, .. } = &mut two {
        plan.candidates
            .push(pick(ProfileKind::Native, "pcsx_rearmed"));
    }
    assert_eq!(PlayPick::from_input(&two), Some(PlayPick::Tie));
}

#[test]
fn the_page_starts_with_the_copy_play_uses() {
    let native = crate::tests::cheat_profile("native-user", true);
    let mut flatpak = crate::tests::cheat_profile("flatpak-user", true);
    flatpak.installation_type = ProfileKind::Flatpak;
    let discovery = crate::tests::cheat_discovery(vec![native, flatpak]);
    let plays_flatpak = PlayPick::of(Some(&pick(ProfileKind::Flatpak, "swanstation")));
    assert_eq!(
        plays_flatpak.profile_id(&discovery).as_deref(),
        Some("flatpak-user")
    );
    assert_eq!(plays_flatpak.core(), Some("swanstation"));
    assert_eq!(PlayPick::NotChecked.profile_id(&discovery), None);
    // A new warning on the plan is not another pick; another core is.
    let mut warned = pick(ProfileKind::Flatpak, "swanstation");
    warned.readiness = LaunchReadiness::ReadyWithWarnings;
    assert_eq!(PlayPick::of(Some(&warned)), plays_flatpak);
    assert_ne!(
        PlayPick::of(Some(&pick(ProfileKind::Flatpak, "pcsx_rearmed"))),
        plays_flatpak
    );
}

/// Both pages add through one component. Play changes to the other copy
/// between the preview and the yes: the file stays as it was.
#[test]
fn a_change_of_copy_after_the_preview_writes_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FLATPAK_NOW: AtomicBool = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("cheats/Core")).unwrap();
    let file = root.join("cheats/Core/ff7.cht");
    let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AA\"\n\
                cheat0_enable = true\n";
    std::fs::write(&file, mine).unwrap();
    let mut target = cheats_for("native", "swanstation");
    target.request.profile_cheat_root = root.join("cheats");
    let mut add = crate::cheats_mods::add_to_retroarch::AddToRetroArch::default();
    add.test_place = Some(crate::cheats_mods::add_to_retroarch::Place {
        data_dir: root.join("data"),
        own_name: |_| Ok("Core".into()),
        idle: |_| Ok(()),
        plays: |target| {
            let copy = if FLATPAK_NOW.load(Ordering::SeqCst) {
                "flatpak"
            } else {
                "native"
            };
            same_as_play(target, &plays(copy, "swanstation"))
        },
    });
    let ctx = egui::Context::default();
    let new = archivefs_core::patch_manager::ChtInstallEntry {
        description: "New".into(),
        code: "BB".into(),
        enabled: true,
        extra_fields: Vec::new(),
    };
    let cheats = vec![new];
    add.check(&ctx, target, move || Ok(cheats));
    add.settle();
    assert!(add.is_ready(), "{:?}", add.said());
    FLATPAK_NOW.store(true, Ordering::SeqCst);
    add.write(&ctx);
    add.settle();
    assert!(
        matches!(add.said(), Some(Err(why)) if why.contains("RetroArch, flatpak")),
        "{:?}",
        add.said()
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
}

/// The Cheats Centre's list is for the RetroArch and core Play uses, and for
/// no other emulator.
#[test]
fn the_cheats_centre_lists_the_cheats_of_the_retroarch_play_uses() {
    let found = crate::tests::cheat_discovery(vec![crate::tests::cheat_profile("native", true)]);
    let game = std::path::Path::new("/roms/gamegear/Moss Kingdom (World).gg");
    let for_play =
        |plays: &PlayPick| Target::for_play(game, Some("Game Gear".into()), "Moss", plays, &found);
    let plays = PlayPick::of(Some(&pick(ProfileKind::Native, "genesis_plus_gx")));
    let target = for_play(&plays).expect("RetroArch plays it");
    assert_eq!(
        target.request.retroarch_core.as_deref(),
        Some("genesis_plus_gx")
    );
    assert_eq!(
        target.request.content_basename.as_deref(),
        Some("Moss Kingdom (World)")
    );
    assert_eq!(
        target.request.profile_cheat_root,
        PathBuf::from("/isolated/cheats")
    );
    assert_eq!(target.game_file.as_deref(), Some(game));
    assert_eq!(target.plays, plays);
    for other in [PlayPick::NotChecked, PlayPick::Tie, PlayPick::OtherEmulator] {
        assert_eq!(for_play(&other), None, "{other:?}");
    }
    // Play uses a copy that was not found: nothing is guessed.
    let flatpak = PlayPick::of(Some(&pick(ProfileKind::Flatpak, "genesis_plus_gx")));
    assert_eq!(for_play(&flatpak), None);
}

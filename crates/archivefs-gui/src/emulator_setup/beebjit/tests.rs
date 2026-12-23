use super::*;
use crate::launch_readiness_page::{GamerPlayAction, LaunchReadinessInput, gamer_play_action};

fn disc(boot: bool) -> Vec<u8> {
    let mut bytes = vec![0u8; 256 * 3];
    bytes[..8].copy_from_slice(b"TESTDISC");
    bytes[0x105] = 8;
    bytes[0x106] = 0x33;
    bytes[0x107] = 0x20;
    bytes[8..16].copy_from_slice(if boot { b"!BOOT  $" } else { b"GAME   $" });
    bytes[256 + 10..256 + 12].copy_from_slice(&0x8023u16.to_le_bytes());
    bytes[256 + 12] = 10;
    bytes[256 + 15] = 2;
    bytes
}

fn file(bytes: &[u8]) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".ssd").tempfile().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    file
}

fn snapshot_of(
    path: &std::path::Path,
    installation: Result<beebjit::Installation, beebjit::InstallationError>,
    basis: SystemBasis,
) -> Snapshot {
    Snapshot {
        basis: Some(basis),
        ..gather(path.into(), installation)
    }
}

fn installed() -> Result<beebjit::Installation, beebjit::InstallationError> {
    Ok(beebjit::Installation {
        executable: "/x/beebjit".into(),
        working_directory: "/x".into(),
    })
}

#[test]
fn a_valid_disc_offers_play_with_a_visible_identity_warning() {
    let file = file(&disc(true));
    let snapshot = snapshot_of(file.path(), installed(), SystemBasis::Remembered);
    assert!(snapshot.launch_request().is_some());
    let plan = snapshot.plan();
    assert_eq!(plan.summary.ready_with_warnings, 1);
    assert_eq!(plan.summary.blocked, 0);
    assert!(plan.candidates[0].blockers.is_empty());
    assert!(
        plan.candidates[0]
            .warnings
            .iter()
            .any(|w| w.kind == launch::LaunchWarningKind::IdentityUnverified)
    );
    assert!(matches!(
        gamer_play_action(&LaunchReadinessInput::Bbc(snapshot)),
        GamerPlayAction::Launch(_)
    ));
}

#[test]
fn a_disc_that_does_not_start_itself_says_what_to_type() {
    let file = file(&disc(false));
    let snapshot = gather(file.path().into(), installed());
    assert!(snapshot.reason().contains("CHAIN\"GAME\""));
    // beebjit keeps the BBC's key positions, so a typed " needs saying.
    assert!(snapshot.reason().contains("Shift+2 types \""));
    assert!(snapshot.launch_request().is_some());
}

#[test]
fn a_missing_emulator_or_bad_disc_is_explained_and_never_started() {
    let good = file(&disc(true));
    let bad = file(&[0xff; 600]);
    for (path, installation, words) in [
        (
            good.path(),
            Err(beebjit::InstallationError::NotInstalled),
            "not installed",
        ),
        (bad.path(), installed(), "not a valid Acorn DFS disc"),
    ] {
        let snapshot = gather(path.into(), installation);
        assert!(snapshot.launch_request().is_none());
        assert!(snapshot.reason().contains(words), "{}", snapshot.reason());
        assert!(snapshot.plan().summary.ready_with_warnings == 0);
        assert!(matches!(
            gamer_play_action(&LaunchReadinessInput::Bbc(snapshot)),
            GamerPlayAction::BlockedTyped(_)
        ));
    }
}

#[test]
fn another_selection_never_shows_the_previous_answer() {
    let state = Arc::new(Mutex::new(Controller::default()));
    let first = file(&disc(true));
    let second = file(&disc(true));
    state.lock().unwrap().path = Some(first.path().into());
    state.lock().unwrap().current = gather(first.path().into(), installed());
    let snapshot = Controller::snapshot(&state, second.path().into(), SystemBasis::Chosen);
    assert!(snapshot.is_checking());
    assert!(snapshot.launch_request().is_none());
}

#[test]
fn a_persons_choice_is_never_shown_as_a_verified_game() {
    use crate::launch_readiness_page::{StandaloneLaunchRequest, TypedLaunchRequest};
    let file = file(&disc(true));
    for (basis, verified, words) in [
        (SystemBasis::Verified, true, "Verified by a catalogue"),
        (SystemBasis::Chosen, false, "you chose BBC Micro"),
        (SystemBasis::Remembered, false, "not identification"),
        (SystemBasis::Trial, false, "one-time try"),
    ] {
        let snapshot = snapshot_of(file.path(), installed(), basis);
        assert_eq!(snapshot.is_verified(), verified);
        let plan = snapshot.plan();
        assert!(
            plan.candidates[0]
                .warnings
                .iter()
                .any(|w| w.detail.contains(words)),
            "{:?}",
            plan.candidates[0].warnings
        );
        let request = TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Beebjit(
            snapshot.launch_request().unwrap(),
        ));
        assert_eq!(
            request.unverified_status_label(),
            if verified {
                "Ready, game verified"
            } else {
                "Ready, game not identified"
            }
        );
    }
}

#[test]
fn a_zipped_disc_follows_the_shared_confirmation_rules() {
    use crate::emulator_setup::unverified_media::{Established, Outcome, resolve, trial_systems};
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let zip_of = |name: &str, member: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(member, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
        zip.finish().unwrap();
        path
    };
    let path = zip_of("Game.zip", "Game.ssd", &disc(true));
    let ask = |source, trial, remembered, verified_system| {
        resolve(
            &path,
            "BBC Micro",
            Some(source),
            None,
            trial,
            remembered,
            Established {
                verified_system: crate::emulator_setup::media_checks::Checked::Known(
                    verified_system,
                ),
                member_shows_system: false,
            },
        )
    };
    let basis = |outcome| match outcome {
        Outcome::Allowed(_, basis) => Some(basis),
        _ => None,
    };
    let bbc = Some("BBC Micro");
    let folder = "folder_alias";
    // A folder name alone: the person is asked.
    assert_eq!(
        ask(folder, None, None, None),
        Outcome::NeedsConfirmation("BBC Micro")
    );
    // A catalogue of another system is no verification of this one.
    assert_eq!(
        ask(folder, None, None, Some("Acorn Electron")),
        Outcome::NeedsConfirmation("BBC Micro")
    );
    for (source, trial, remembered, verified, expected) in [
        (folder, None, None, bbc, SystemBasis::Verified),
        (folder, bbc, None, None, SystemBasis::Trial),
        (folder, None, bbc, None, SystemBasis::Remembered),
        (
            archivefs_core::MANUAL_PLATFORM_SOURCE,
            None,
            None,
            None,
            SystemBasis::Chosen,
        ),
    ] {
        assert_eq!(
            basis(ask(source, trial, remembered, verified)),
            Some(expected)
        );
    }
    let only_bbc = |system: &str| system == "BBC Micro";
    assert_eq!(trial_systems(&path, bbc, &only_bbc), ["BBC Micro"]);
    // A ZIP without a disc is offered nothing.
    let other = zip_of("Other.zip", "a.txt", b"text");
    assert!(trial_systems(&other, bbc, &only_bbc).is_empty());
}

/// A one-time try is used up from this panel, so the panel must be able to
/// start the game and must say what is not known about it.
#[test]
fn the_panel_can_start_a_one_time_try_and_says_what_is_not_known() {
    use crate::launch_readiness_page::{StandaloneLaunchState, show_launch_readiness_panel};
    use crate::transaction_outcome::test_support::rendered_text;
    let text = |snapshot: Snapshot| {
        rendered_text(
            &egui::Context::default().run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_launch_readiness_panel(
                        ui,
                        &LaunchReadinessInput::Bbc(snapshot.clone()),
                        &mut Default::default(),
                        &mut Default::default(),
                        &mut Default::default(),
                        &mut StandaloneLaunchState::default(),
                        &mut Default::default(),
                        &Default::default(),
                    );
                });
            }),
        )
    };
    let has_launch = |text: &str| text.lines().any(|line| line == "Launch beebjit");
    let good = file(&disc(true));
    let shown = text(snapshot_of(good.path(), installed(), SystemBasis::Trial));
    assert!(has_launch(&shown), "{shown}");
    assert!(shown.contains("one-time try"), "{shown}");

    let bad = file(b"not a disc");
    let shown = text(snapshot_of(bad.path(), installed(), SystemBasis::Trial));
    assert!(!has_launch(&shown), "{shown}");
}

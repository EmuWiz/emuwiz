use super::super::ReadinessFreshness;
use super::super::diagnosis_tests::{blocked, plan};
use super::super::project;
use super::*;
use archivefs_core::launch::{FirmwareReadiness, LaunchBlockerKind as Kind};
use std::io::Write;

/// What the page shows for `path` on `system`, whose only emulator is stopped
/// by `kinds`, once the storage has answered that the file is there.
fn shown(path: &Path, system: &str, kinds: &[Kind]) -> GameReadinessSummary {
    let mut input = plan(vec![blocked(kinds, None, FirmwareReadiness::NotRequired)]);
    let LaunchReadinessInput::Plan { plan, .. } = &mut input else {
        unreachable!()
    };
    plan.platform_id = Some(system.into());
    let mut summary = project(&input, ReadinessFreshness::Current);
    assert_eq!(summary.findings[0].title, "The game file can't be found");
    note(&mut summary, path, Some(system), &input);
    summary
}

fn says_missing(summary: &GameReadinessSummary) -> bool {
    let mut said = vec![summary.headline.clone(), summary.explanation.clone()];
    for finding in &summary.findings {
        said.extend([finding.title.to_string(), finding.why.to_string()]);
    }
    let said = said.join("\n");
    said.contains("can't be found") || said.contains("disconnected")
}

fn zip_at(path: &Path, files: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        writer.start_file(*name, stored).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

const SHEET: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";

#[test]
fn a_disc_zip_that_is_there_is_never_called_missing_on_two_systems() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Example Racer (Japan).zip");
    zip_at(&path, &[("readme.txt", b"no disc in here")]);
    let saturn = shown(&path, "Saturn", &[Kind::ContentNotResolved]);
    assert_eq!(
        saturn.headline,
        "EmuWiz can't play this game from its archive"
    );
    assert_eq!(
        saturn.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
    assert!(
        saturn.findings[0]
            .technical
            .iter()
            .any(|line| line.contains("not one complete cue/bin disc")),
        "{saturn:?}"
    );
    // A whole disc, too: no PlayStation disc plays from a ZIP, and no
    // emulator set up here would change that.
    zip_at(&path, &[("d.cue", SHEET), ("d.bin", &[0u8; 2352 * 4])]);
    let playstation = shown(&path, "PSX", &[Kind::ContentNotResolved]);
    assert_eq!(
        playstation.headline,
        "EmuWiz can't play this disc from inside a ZIP yet"
    );
    assert_eq!(
        playstation.primary_action,
        Some(ReadinessAction::CheckGamesFolder)
    );
    for summary in [saturn, playstation] {
        assert!(!says_missing(&summary), "{summary:?}");
        assert_eq!(summary.findings[0].cause, Cause::GameFileNotOpened);
        assert_eq!(summary.status, State::Blocked);
        assert_eq!(summary.source, SourceSummary::Available);
    }
}

#[test]
fn a_gamecube_archive_without_one_disc_never_sends_to_emulator_setup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Two Discs (Example).zip");
    zip_at(&path, &[("Disc 1.rvz", b"one"), ("Disc 2.rvz", b"two")]);
    for system in ["GameCube", "Wii"] {
        let summary = shown(&path, system, &[Kind::ContentNotResolved]);
        assert_eq!(
            summary.headline,
            "This ZIP doesn't hold exactly one disc EmuWiz can start"
        );
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::CheckGamesFolder)
        );
        assert!(!says_missing(&summary), "{summary:?}");
    }
}

#[test]
fn a_zip_that_went_away_is_not_called_found() {
    let dir = tempfile::tempdir().unwrap();
    let summary = shown(
        &dir.path().join("Gone.zip"),
        "PSX",
        &[Kind::ContentNotResolved],
    );
    assert!(says_missing(&summary), "{summary:?}");
}

#[test]
fn a_disc_too_big_for_its_zip_leads_to_the_prepared_copy_where_there_is_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Example Racer (Japan).zip");
    // Just over the 64 MiB limit, in whole sectors, kept uncompressed.
    let track = vec![7u8; 2352 * (64 * 1024 * 1024 / 2352 + 1)];
    zip_at(&path, &[("d.cue", SHEET), ("d.bin", &track)]);
    let unknown = LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed);
    for (system, action) in [
        ("Saturn", ReadinessAction::PrepareCopy),
        ("Dreamcast", ReadinessAction::CheckGamesFolder),
    ] {
        let mut early = project(&unknown, ReadinessFreshness::Current);
        note(&mut early, &path, Some(system), &unknown);
        for summary in [early, shown(&path, system, &[Kind::ContentNotResolved])] {
            assert!(
                summary.headline.contains("too big"),
                "{system}: {summary:?}"
            );
            assert_eq!(summary.primary_action, Some(action), "{system}");
            assert_eq!(summary.status, State::Blocked);
            assert!(!says_missing(&summary));
        }
    }
}

#[test]
fn a_game_nobody_can_confirm_keeps_its_own_message_when_the_zip_is_not_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Game.zip");
    zip_at(&path, &[("readme.txt", b"no disc in here")]);
    let unknown = LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed);
    let before = project(&unknown, ReadinessFreshness::Current);
    for system in [Some("Saturn"), None] {
        let mut summary = before.clone();
        note(&mut summary, &path, system, &unknown);
        assert_eq!(summary, before, "{system:?}");
    }
    // Confirming a PlayStation game would not make its ZIP playable.
    for system in ["PSX", "PS2"] {
        let mut summary = before.clone();
        note(&mut summary, &path, Some(system), &unknown);
        assert_eq!(
            summary.headline,
            "EmuWiz can't play this disc from inside a ZIP yet"
        );
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::CheckGamesFolder)
        );
    }
    let mut gone = before.clone();
    note(
        &mut gone,
        &dir.path().join("Gone.zip"),
        Some("PSX"),
        &unknown,
    );
    assert_eq!(gone, before);
}

#[test]
fn a_missing_program_is_said_before_the_identity_is_asked_for() {
    let unknown = LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed);
    let mut summary = project(&unknown, ReadinessFreshness::Current);
    stopped_by(
        &mut summary,
        not_opened(
            Path::new("Game.zip"),
            "Saturn",
            Checked::Known(Some(MountRefusal::ToolMissing)),
        ),
    );
    assert!(summary.headline.contains("Ratarmount"));
    assert_eq!(summary.status, State::Blocked);
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::InstallRatarmount)
    );
    assert!(!format!("{summary:?}").contains("Verify identity"));
}

/// The page of a zipped Saturn game while the look inside says `answer`.
fn while_answer_is(answer: Checked<Option<MountRefusal>>) -> GameReadinessSummary {
    let input = plan(vec![blocked(
        &[Kind::ContentNotResolved],
        None,
        FirmwareReadiness::NotRequired,
    )]);
    let mut summary = project(&input, ReadinessFreshness::Current);
    put(
        &mut summary,
        0,
        not_opened(Path::new("Game.zip"), "Saturn", answer),
    );
    summary
}

#[test]
fn while_the_archive_is_read_nothing_is_claimed_and_no_button_leads_away() {
    let summary = while_answer_is(Checked::Checking);
    assert_eq!(summary.status, State::Checking);
    assert_eq!(
        summary.headline,
        "Still checking what is inside this archive"
    );
    assert_eq!(summary.primary_action, None);
    assert!(!format!("{summary:?}").contains("None of the emulators"));
    assert!(!says_missing(&summary));
}

#[test]
fn an_archive_that_could_not_be_read_offers_another_try() {
    let summary = while_answer_is(Checked::Failed("the disk did not answer"));
    assert_eq!(summary.headline, "EmuWiz couldn't look inside this archive");
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
    assert!(
        summary.findings[0]
            .technical
            .iter()
            .any(|line| line.contains("the disk did not answer"))
    );
    assert!(!format!("{summary:?}").contains("None of the emulators"));
}

#[test]
fn the_missing_program_is_named() {
    let summary = while_answer_is(Checked::Known(Some(MountRefusal::ToolMissing)));
    assert!(summary.headline.contains("Ratarmount"));
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::InstallRatarmount)
    );
}

#[test]
fn a_sheet_with_a_missing_track_says_what_is_wrong_with_the_disc() {
    let dir = tempfile::tempdir().unwrap();
    let sheet = dir.path().join("Example Racer (Japan).cue");
    std::fs::write(
        &sheet,
        "FILE \"Track 01.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n",
    )
    .unwrap();
    let content = archivefs_core::launch::launch_content_ref_for_unmounted(
        archivefs_core::ArchiveKind::DirectGameImage,
        &sheet,
    )
    .unwrap();
    assert!(content.resolved_path.is_none());
    // Both ways the inspector says it, on the page an emulator is ready for.
    for reason in [
        content.provenance.as_str(),
        "CUE/BIN disc is incomplete, ambiguous, or unsafe; recheck its sheet",
    ] {
        let mut candidate = blocked(
            &[Kind::ContentNotResolved],
            None,
            FirmwareReadiness::NotRequired,
        );
        candidate.blockers[0].detail = reason.into();
        let input = plan(vec![candidate]);
        let mut summary = project(&input, ReadinessFreshness::Current);
        note(&mut summary, &sheet, Some("Saturn"), &input);
        assert!(!says_missing(&summary), "{summary:?}");
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness),
            "{summary:?}"
        );
        let said = summary.findings.iter().filter_map(|f| f.missing.as_deref());
        assert!(
            said.chain([summary.explanation.as_str()])
                .any(|line| line.contains(reason)),
            "{summary:?}"
        );
        // The disc comes first in the list, and Play is not offered while
        // the checksum is still to come.
        assert_eq!(summary.findings[0].cause, Cause::DiscSetProblem);
        assert!(!super::super::compact(&summary, true).play_enabled);
        assert!(!format!("{summary:?}").contains("as it is stored"));
    }
    // A named refusal: the track is named in the list, before the BIOS.
    let mut candidate = blocked(
        &[Kind::RequiredFirmwareMissing, Kind::ContentNotResolved],
        None,
        FirmwareReadiness::Missing,
    );
    candidate.blockers[1].detail = content.provenance.clone();
    let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    assert_eq!(summary.findings[0].cause, Cause::DiscSetProblem);
    let named = summary.findings[0].missing.as_deref().unwrap();
    // The name alone: the card has no room for the folder, which stays under
    // Technical details.
    assert!(named.ends_with(": Track 01.bin"), "{named}");
    let folder = dir.path().to_string_lossy();
    assert!(
        summary.findings[0]
            .technical
            .iter()
            .any(|line| line.contains(&*folder)),
        "{summary:?}"
    );
    assert!(!named.contains("Recheck its sheet"), "{named}");
    assert!(
        summary
            .findings
            .iter()
            .any(|finding| finding.cause == Cause::FirmwareMissing)
    );
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
}

#[test]
fn without_an_emulator_that_comes_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Game.zip");
    std::fs::write(&path, b"not a zip").unwrap();
    let summary = shown(
        &path,
        "Saturn",
        &[Kind::ContentNotResolved, Kind::NoInstallationCandidate],
    );
    assert_eq!(summary.findings[0].cause, Cause::EmulatorMissing);
    assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    assert!(!says_missing(&summary), "{summary:?}");
}

/// The checked copy comes first; playing anyway is a choice beside it, with
/// what can go wrong.
#[test]
fn a_ratarmount_that_misreads_offers_the_copy_first_and_playing_once_by_choice() {
    let refused = || Checked::Known(Some(MountRefusal::FaultyReader("Python 3.12.3".into())));
    for system in ["Saturn", "Sega CD", "PC Engine CD"] {
        let path = Path::new("Game.zip");
        let told = not_opened(path, system, refused());
        let fixes: Vec<_> = told.fixes().into_iter().map(|(fix, _)| fix).collect();
        let copy = archivefs_core::recovery::preparation_may_apply(path, Some(system));
        if copy {
            assert_eq!(
                fixes,
                [
                    ReadinessAction::PrepareCopy,
                    ReadinessAction::PlayOnceAnyway
                ]
            );
        } else {
            assert_eq!(fixes, [ReadinessAction::PlayOnceAnyway], "{system}");
        }
        assert!(told.why.contains("another program"), "{}", told.why);
        assert!(told.technical.iter().any(|line| line.contains("3.12.3")));
    }
}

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
    note(&mut summary, path, &input);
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

#[test]
fn a_disc_zip_that_is_there_is_never_called_missing_on_two_systems() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Example Racer (Japan).zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    writer
        .start_file("readme.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"no disc in here").unwrap();
    writer.finish().unwrap();
    for system in ["Saturn", "PSX"] {
        let summary = shown(&path, system, &[Kind::ContentNotResolved]);
        assert!(!says_missing(&summary), "{system}: {summary:?}");
        assert_eq!(summary.findings[0].cause, Cause::GameFileNotOpened);
        assert_eq!(
            summary.headline,
            "EmuWiz can't play this game from its archive"
        );
        assert_eq!(summary.status, State::Blocked);
        assert_eq!(summary.source, SourceSummary::Available);
        assert_eq!(
            summary.primary_action,
            Some(ReadinessAction::RecheckReadiness)
        );
        assert!(
            summary.findings[0]
                .technical
                .iter()
                .any(|line| line.contains("not one complete cue/bin disc")),
            "{system}: {summary:?}"
        );
    }
}

/// The page of a zipped Saturn game while the look inside says `answer`.
fn while_answer_is(answer: Checked<Option<MountRefusal>>) -> GameReadinessSummary {
    let input = plan(vec![blocked(
        &[Kind::ContentNotResolved],
        None,
        FirmwareReadiness::NotRequired,
    )]);
    let mut summary = project(&input, ReadinessFreshness::Current);
    put(&mut summary, 0, not_opened(Path::new("Game.zip"), answer));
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
        Some(ReadinessAction::RecheckReadiness)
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
        note(&mut summary, &sheet, &input);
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
        assert!(!format!("{summary:?}").contains("as it is stored"));
    }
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

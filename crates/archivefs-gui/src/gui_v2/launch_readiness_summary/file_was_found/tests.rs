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

#[test]
fn the_missing_program_is_named() {
    let told = finding(Path::new("Game.zip"), Some(MountRefusal::ToolMissing));
    assert!(told.title.contains("Ratarmount"));
    assert!(told.why.contains("found and is unchanged"));
    assert_eq!(told.fix, Some(ReadinessAction::RecheckReadiness));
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

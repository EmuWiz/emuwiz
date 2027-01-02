//! What Activity says after EmuWiz has looked for ES-DE and LaunchBox on
//! this computer.

use super::super::activity::Phase;
use super::*;

/// One look for the ES-DE folder at `root`, as the page does it.
fn look(workflows: &mut NativeWorkflows, activity: &mut Activity, root: &Path) -> (Phase, String) {
    let es_de = &mut workflows.app.artwork_media.es_de_media;
    es_de.answer_for_test(root);
    workflows.observe_provider_activity(activity);
    let job = workflows.provider_job.expect("the look is a job");
    workflows.app.artwork_media.es_de_media.poll();
    workflows.observe_provider_activity(activity);
    let job = &activity.jobs[&job];
    (
        job.phase.clone(),
        format!("{}\n{}", job.summary, job.technical),
    )
}

#[test]
fn a_computer_without_es_de_or_launchbox_asks_for_no_attention() {
    let home = tempfile::tempdir().unwrap();
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    let mut activity = Activity::default();
    let (phase, words) = look(&mut workflows, &mut activity, &home.path().join("ES-DE"));
    assert!(phase == Phase::Complete, "{words}");
    assert_eq!(activity.failed(), 0);
    assert!(words.contains("Nothing to do"), "{words}");
}

#[test]
fn a_provider_that_cannot_be_read_is_named_with_the_reason_and_no_path() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("ES-DE");
    std::fs::write(&root, b"not a folder").unwrap();
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    let mut activity = Activity::default();
    let (phase, words) = look(&mut workflows, &mut activity, &root);
    assert!(phase == Phase::Failed, "{words}");
    assert_eq!(activity.failed(), 1);
    assert!(
        words.contains("ES-DE: a file is where the ES-DE folder should be"),
        "{words}"
    );
    assert!(!words.contains("LaunchBox"), "{words}");
    assert!(!words.contains(&*home.path().to_string_lossy()), "{words}");
}

#[test]
fn an_es_de_folder_that_was_read_and_is_gone_is_told() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("ES-DE");
    std::fs::create_dir(&root).unwrap();
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    let mut activity = Activity::default();
    let (phase, words) = look(&mut workflows, &mut activity, &root);
    assert!(phase == Phase::Complete, "{words}");
    std::fs::remove_dir(&root).unwrap();
    let (phase, words) = look(&mut workflows, &mut activity, &root);
    assert!(phase == Phase::Failed, "{words}");
    assert!(words.contains("no longer there"), "{words}");
}

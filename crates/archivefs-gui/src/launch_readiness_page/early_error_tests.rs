//! Play is never silent about an emulator that ends at once with an error.
use super::*;
use archivefs_core::launch::process_spawn::{PreparedProcessCommand, spawn_watched_process};
use std::time::{Duration, Instant};

/// A started stand-in that runs `script`, followed to its end.
fn ended(script: &str, started: Option<Instant>) -> StandaloneLaunchState {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("emulator-stand-in");
    script_for_tests::write_executable(&executable, format!("#!/bin/sh\n{script}\n").as_bytes());
    let process = spawn_watched_process(&PreparedProcessCommand {
        executable,
        arguments: vec![],
        working_directory: None,
    })
    .unwrap();
    let mut state = StandaloneLaunchState {
        tracked: Some((
            directory.path().join("game.nds"),
            "melonds".into(),
            StandaloneLaunchStage::Running(StandaloneProcess::MelonDs(process)),
        )),
        running_since: started,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.is_active() {
        state.poll();
        assert!(Instant::now() < deadline, "the stand-in did not end");
        std::thread::sleep(Duration::from_millis(2));
    }
    state
}

#[test]
fn an_emulator_that_ends_at_once_with_an_error_is_said_and_never_called_finished() {
    let state = ended("echo 'refused to start' >&2; exit 1", Some(Instant::now()));
    let text = state.failure_detail().expect("Play says that it failed");
    assert_eq!(
        ended_words::sentence_of(&text),
        "melonDS started, then stopped with an error."
    );
    assert!(text.contains("refused to start"), "{text}");
    assert!(state.stopped_early());
}

#[test]
fn a_normal_end_and_a_stop_that_was_asked_for_say_nothing() {
    for script in ["exit 0", "exit 143", "exit 130", "kill -TERM $$"] {
        let state = ended(script, Some(Instant::now()));
        assert_eq!(state.failure_detail(), None, "{script}");
        assert!(!state.stopped_early(), "{script}");
    }
}

#[test]
fn a_failing_status_after_a_long_session_says_nothing() {
    let long_ago = Instant::now().checked_sub(Duration::from_secs(120));
    assert!(long_ago.is_some());
    assert_eq!(ended("exit 1", long_ago).failure_detail(), None);
}

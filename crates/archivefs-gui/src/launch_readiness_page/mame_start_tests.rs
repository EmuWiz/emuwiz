//! The Play route's own start of MAME: the answer the window held must still
//! describe the set, its parent and BIOS sets and the MAME program, as seen
//! by the worker right before MAME starts. Every MAME here is the test's own
//! stand-in script; a start would leave a marker file.
use super::*;
use crate::arcade_mame_probe::tests::{set_dir, settle, write_script};
use std::time::{Duration, Instant};

/// A stand-in MAME that answers the two checks and, started for a game,
/// leaves a marker.
fn stand_in(root: &Path, machine_attrs: &str) -> (PathBuf, PathBuf) {
    let marker = root.join("started");
    let exe = root.join("mame");
    write_script(
        &exe,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*-listxml*) cat <<'XML'\n<mame><machine name=\"gam\" {machine_attrs}><driver status=\"good\" emulation=\"good\"/></machine></mame>\nXML\n;;\n*-verifyroms*) echo 'romset gam is good';;\n*) touch '{}'; sleep 1;;\nesac\n",
            marker.display()
        ),
    );
    (exe, marker)
}

fn request(exe: &Path, set: &Path, root: &Path) -> archivefs_core::launch::MameLaunchRequest {
    archivefs_core::launch::MameLaunchRequest {
        identity: archivefs_core::launch::CanonicalIdentityStatus::Unknown,
        set_resolutions: Vec::new(),
        expected_executable: exe.to_path_buf(),
        selected_content: set.to_path_buf(),
        expected_content_identity: None,
        rom_search_path: root.join("arcade"),
        extra_rompaths: Vec::new(),
        default_bios_evidence: None,
    }
}

/// Plays through the route an ordinary Play takes (`start`), and waits for
/// the worker's answer: the refusal text, or None when it got as far as MAME.
fn play(
    state: &mut StandaloneLaunchState,
    request: archivefs_core::launch::MameLaunchRequest,
) -> Option<String> {
    state.start(StandaloneLaunchRequest::Mame(request));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        state.poll();
        if let Some(detail) = state.failure_detail() {
            return Some(detail);
        }
        if !state.is_active()
            || matches!(
                state.tracked,
                Some((_, _, StandaloneLaunchStage::Running(_)))
            )
        {
            return None;
        }
        assert!(Instant::now() < deadline, "the start never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn refused_as_changed(detail: Option<String>) {
    let detail = detail.expect("the start must be refused");
    assert!(
        detail.contains("changed since EmuWiz checked"),
        "refused for another reason: {detail}"
    );
}

#[test]
fn play_does_not_start_mame_on_an_answer_for_a_folder_that_has_changed_since() {
    let root = tempfile::tempdir().unwrap();
    let set = set_dir(root.path());
    let (exe, marker) = stand_in(root.path(), "");
    settle(&exe, &set, &[]);
    // The window shows the held answer; the folder changes before Play.
    std::fs::write(set.join("gam.rom"), b"a replaced file").unwrap();
    let mut state = StandaloneLaunchState::default();
    refused_as_changed(play(&mut state, request(&exe, &set, root.path())));
    assert!(!marker.exists(), "MAME was started on the old answer");
}

#[test]
fn play_does_not_start_mame_after_a_parent_or_bios_set_or_the_program_itself_changed() {
    for what in ["parent", "program"] {
        let root = tempfile::tempdir().unwrap();
        let set = set_dir(root.path());
        let bios = root.path().join("arcade").join("thebios.zip");
        std::fs::write(&bios, b"bios").unwrap();
        let (exe, marker) = stand_in(root.path(), "romof=\"thebios\"");
        settle(&exe, &set, &[]);
        match what {
            "parent" => std::fs::write(&bios, b"another bios, longer").unwrap(),
            _ => {
                // The program replaced by a different one.
                let (replacement, _) = stand_in(root.path(), "romof=\"thebios\"");
                let body = std::fs::read_to_string(&replacement).unwrap();
                write_script(&exe, &format!("{body}# updated MAME\n"));
            }
        }
        let mut state = StandaloneLaunchState::default();
        refused_as_changed(play(&mut state, request(&exe, &set, root.path())));
        assert!(
            !marker.exists(),
            "MAME was started after the {what} changed"
        );
    }
}

#[test]
fn the_panel_starts_a_set_that_was_repaired_after_a_refused_start() {
    let root = tempfile::tempdir().unwrap();
    let set = set_dir(root.path());
    let (exe, marker) = stand_in(root.path(), "");
    settle(&exe, &set, &[]);
    std::fs::write(set.join("gam.rom"), b"a replaced file").unwrap();
    let mut state = StandaloneLaunchState::default();
    refused_as_changed(play(&mut state, request(&exe, &set, root.path())));
    // The panel has just checked the repaired set for itself: it is not
    // refused for the answer that was dropped.
    let mut panel = StandaloneLaunchState::default();
    let prepared = request(&exe, &set, root.path());
    panel.start_mame_revalidated(set.clone(), move || Ok(prepared));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        panel.poll();
        if let Some(detail) = panel.failure_detail() {
            assert!(
                !detail.contains("changed since EmuWiz checked"),
                "the panel was refused for an old answer: {detail}"
            );
            break;
        }
        if matches!(
            panel.tracked,
            Some((_, _, StandaloneLaunchStage::Running(_)))
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "the panel start never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = marker;
}

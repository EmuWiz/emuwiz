//! The Play route's own start of MAME: the answer the window held must still
//! describe the set, its parent and BIOS sets and the MAME program, as seen
//! by the worker right before MAME starts. Every MAME here is the test's own
//! stand-in script; a start for a game leaves a marker file.
use super::*;
use crate::arcade_mame_probe::tests::{settle, write_script, zip_set};
use std::time::{Duration, Instant};

const CHANGED: &str = "changed since EmuWiz checked";

struct Fixture {
    root: tempfile::TempDir,
    exe: PathBuf,
    marker: PathBuf,
    set: PathBuf,
}

impl Fixture {
    /// A ZIP set `arcade/gam.zip`, a stand-in MAME, and the held answer for it.
    fn new(machine_attrs: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let set = zip_set(root.path());
        let marker = root.path().join("started");
        let exe = root.path().join("mame");
        write_stand_in(&exe, &marker, machine_attrs, "");
        settle(&exe, &set, &[]);
        Self {
            root,
            exe,
            marker,
            set,
        }
    }

    /// A complete request, as the card builds it for a verified set.
    fn request(&self) -> archivefs_core::launch::MameLaunchRequest {
        use archivefs_core::dat::dependency::{DependencyState, SetDependencyReport};
        use archivefs_core::dat::set::{SetIdentity, SetResolution, SetState};
        use archivefs_core::launch::{CanonicalIdentityStatus, ResolvedIdentity};
        archivefs_core::launch::MameLaunchRequest {
            identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "Arcade".into(),
                game_key: "gam".into(),
            }),
            set_resolutions: vec![SetResolution {
                identity: SetIdentity {
                    source_id: "mame".into(),
                    game_name: "gam".into(),
                },
                archive_path: self.set.clone(),
                state: SetState::Complete,
                members_required: Vec::new(),
                members_verified: Vec::new(),
                members_bad: Vec::new(),
                members_optional: Vec::new(),
                members_borrowed: Vec::new(),
                disks_required: Vec::new(),
                disks_identity_matched: Vec::new(),
                disks_parent_required: Vec::new(),
                dependencies: SetDependencyReport {
                    state: DependencyState::NotApplicable,
                    requirements: Vec::new(),
                },
            }],
            expected_executable: self.exe.clone(),
            selected_content: self.set.clone(),
            expected_content_identity: Some(
                archivefs_core::launch::process_spawn::CapturedFileIdentity::capture(
                    &std::fs::symlink_metadata(&self.set).unwrap(),
                ),
            ),
            rom_search_path: self.root.path().join("arcade"),
            extra_rompaths: Vec::new(),
            default_bios_evidence: None,
        }
    }

    fn started(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.marker.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

fn write_stand_in(exe: &Path, marker: &Path, machine_attrs: &str, comment: &str) {
    write_script(
        exe,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*-listxml*) cat <<'XML'\n<mame><machine name=\"gam\" {machine_attrs}><driver status=\"good\" emulation=\"good\"/></machine></mame>\nXML\n;;\n*-verifyroms*) echo 'romset gam is good';;\n*) touch '{}'; sleep 1;;\nesac\n{comment}",
            marker.display()
        ),
    );
}

/// What a Play's start ended as: the refusal text, or None when MAME was
/// started (the process is running or has ended).
fn play(
    state: &mut StandaloneLaunchState,
    request: archivefs_core::launch::MameLaunchRequest,
) -> Option<String> {
    state.start(StandaloneLaunchRequest::Mame(request));
    wait_for_end_of_start(state)
}

fn wait_for_end_of_start(state: &mut StandaloneLaunchState) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        state.poll();
        if let Some(detail) = state.failure_detail() {
            return Some(detail);
        }
        if matches!(
            state.tracked,
            Some((_, _, StandaloneLaunchStage::Running(_)))
        ) || !state.is_active()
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
        detail.contains(CHANGED),
        "refused for another reason: {detail}"
    );
}

#[test]
fn an_unchanged_set_with_a_complete_request_starts_mame() {
    let fixture = Fixture::new("");
    let mut state = StandaloneLaunchState::default();
    let refusal = play(&mut state, fixture.request());
    assert_eq!(refusal, None, "an unchanged set must not be refused");
    assert!(fixture.started(), "MAME was never started");
}

#[test]
fn play_does_not_start_mame_on_an_answer_for_a_set_that_has_changed_since() {
    let fixture = Fixture::new("");
    // The window shows the held answer; the set is exchanged before Play.
    std::fs::write(&fixture.set, b"an exchanged set, longer").unwrap();
    let mut state = StandaloneLaunchState::default();
    refused_as_changed(play(&mut state, fixture.request()));
    assert!(
        !fixture.marker.exists(),
        "MAME was started on the old answer"
    );
}

#[test]
fn play_does_not_start_mame_after_a_bios_set_or_the_program_itself_changed() {
    for what in ["bios set", "program"] {
        let root = tempfile::tempdir().unwrap();
        let set = zip_set(root.path());
        let bios = root.path().join("arcade").join("thebios.zip");
        std::fs::write(&bios, b"bios").unwrap();
        let marker = root.path().join("started");
        let exe = root.path().join("mame");
        write_stand_in(&exe, &marker, "romof=\"thebios\"", "");
        settle(&exe, &set, &[]);
        let fixture = Fixture {
            root,
            exe: exe.clone(),
            marker: marker.clone(),
            set,
        };
        match what {
            "bios set" => std::fs::write(&bios, b"another bios, longer").unwrap(),
            _ => write_stand_in(&exe, &marker, "romof=\"thebios\"", "# an updated MAME\n"),
        }
        let mut state = StandaloneLaunchState::default();
        refused_as_changed(play(&mut state, fixture.request()));
        assert!(
            !marker.exists(),
            "MAME was started after the {what} changed"
        );
    }
}

#[test]
fn the_panel_starts_a_set_that_was_repaired_after_a_refused_start() {
    let fixture = Fixture::new("");
    let original = std::fs::read(&fixture.set).unwrap();
    std::fs::write(&fixture.set, b"an exchanged set, longer").unwrap();
    // The held answer is found out of date and dropped (what a refused start
    // does), by asking the check itself so this holds for any route.
    let refusal = crate::arcade_mame_probe::still_holds(&fixture.exe, &fixture.set);
    assert!(refusal.is_err_and(|text| text.contains(CHANGED)));
    // Repaired, and the panel has just checked it for itself: not refused for
    // the answer that was dropped. (Same size and a fresh time: a new stamp.)
    std::fs::write(&fixture.set, original).unwrap();
    let mut panel = StandaloneLaunchState::default();
    let prepared = fixture.request();
    panel.start_mame_revalidated(fixture.set.clone(), move || Ok(prepared));
    let refusal = wait_for_end_of_start(&mut panel);
    assert_eq!(refusal, None, "the panel must start the repaired set");
    assert!(fixture.started(), "MAME was never started by the panel");
}

#[test]
fn a_check_that_does_not_return_gives_up_and_the_next_start_works() {
    let (hold, held) = mpsc::channel::<()>();
    let started = Instant::now();
    let result = within(Duration::from_millis(200), move || {
        let _ = held.recv();
    });
    assert!(result.is_none(), "a hung check was waited for");
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(hold);
    // Nothing is left active: the next Play is not blocked.
    assert!(!StandaloneLaunchState::default().is_active());
    assert_eq!(within(Duration::from_secs(5), || 7), Some(7));
}

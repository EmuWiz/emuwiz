use super::*;
use crate::launch::dosbox_command::DosBoxVariant;
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// --- fixtures --------------------------------------------------------------

struct ReadyFixture {
    game_directory: PathBuf,
    executable: PathBuf,
    config_path: PathBuf,
}

impl Drop for ReadyFixture {
    fn drop(&mut self) {
        if let Some(root) = self.game_directory.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

fn dos_identity() -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: "DOS".into(),
        game_key: "dat:some-hash".into(),
    })
}

fn write_executable(path: &Path, body: &str) {
    // Another test thread can fork while this process has a program open for
    // writing, and running it then fails with "Text file busy". So a separate
    // `cp` writes the program and this process never holds it open.
    let source = path.with_extension("source");
    std::fs::write(&source, body).expect("write exe source");
    let copied = std::process::Command::new("cp")
        .arg(&source)
        .arg(path)
        .status()
        .expect("run cp");
    assert!(copied.success(), "copy exe: {copied}");
    std::fs::remove_file(&source).expect("remove exe source");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// Builds a temp tree with an absolute game directory (name = `game_name`),
/// a verified `dosbox.conf` in it, and an executable running `script`.
fn ready_fixture(label: &str, game_name: &str, script: &str) -> ReadyFixture {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ u128::from(COUNTER.fetch_add(1, Ordering::Relaxed));
    let root = std::env::temp_dir().join(format!(
        "archivefs-dosbox-exec-{label}-{}-{unique}",
        std::process::id(),
    ));
    let game_directory = root.join(game_name);
    std::fs::create_dir_all(&game_directory).expect("game dir");
    let config_path = game_directory.join("dosbox.conf");
    std::fs::write(
        &config_path,
        b"[dosbox]\nmemsize=16\n[autoexec]\nmount c .\nc:\ngame.exe\n",
    )
    .expect("config");
    std::fs::write(game_directory.join("GAME.EXE"), b"MZ-not-run-on-host").expect("game");
    let executable = root.join("dosbox");
    write_executable(&executable, script);
    ReadyFixture {
        game_directory,
        executable,
        config_path,
    }
}

fn approval_for(fixture: &ReadyFixture) -> crate::launch::dosbox_autoexec::DosBoxStartApproval {
    crate::launch::dosbox_autoexec::review_dosbox_game_directory(&fixture.game_directory)
        .expect("review")
        .approve()
        .expect("approvable review")
}

fn dummy_approval() -> crate::launch::dosbox_autoexec::DosBoxStartApproval {
    let identity = crate::launch::process_spawn::CapturedFileIdentity {
        changed: None,
        device: 0,
        inode: 0,
        size: 0,
        modified: None,
    };
    crate::launch::dosbox_autoexec::DosBoxStartApproval {
        config_path: PathBuf::from("/x/dosbox.conf"),
        config_sha256: String::new(),
        start_command: "game.exe".into(),
        start_file: PathBuf::from("/x/GAME.EXE"),
        start_file_identity: identity,
        start_file_sha256: String::new(),
        game_directory_identity: identity,
    }
}

fn request_for(fixture: &ReadyFixture) -> DosBoxLaunchRequest {
    DosBoxLaunchRequest {
        approval: approval_for(fixture),
        host_access: DosBoxHostAccess::none(),
        linked: None,
        game_directory: fixture.game_directory.clone(),
        identity: dos_identity().into(),
        expected_executable: fixture.executable.clone(),
        expected_variant: DosBoxVariant::Classic,
        expected_config_path: fixture.config_path.clone(),
    }
}

/// How long a stand-in DOSBox script may take to end. The script itself takes
/// milliseconds, but the real sandbox chain around it (bubblewrap, a user
/// namespace and an overlay) can take far longer on a shared CI runner under
/// load; 10 s ran out there now and then, on code unchanged since r11.
const SCRIPT_EXIT_LIMIT: Duration = Duration::from_secs(60);

fn wait_for_exit(process: &mut LaunchedDosBoxProcess) -> &DosBoxLaunchExitReport {
    let started = Instant::now();
    loop {
        if process.poll().is_some() {
            break;
        }
        assert!(
            started.elapsed() < SCRIPT_EXIT_LIMIT,
            "fake DOSBox script did not exit within {SCRIPT_EXIT_LIMIT:?} (pid {})",
            process.pid
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let waited = started.elapsed();
    if waited > Duration::from_secs(5) {
        eprintln!("slow sandboxed stand-in: ended after {waited:?}");
    }
    process.poll().unwrap()
}

// --- positive ------------------------------------------------------------

#[test]
fn a_ready_plan_reaches_the_execution_adapter() {
    let fixture = ready_fixture("ready", "Keen", "#!/bin/sh\nexit 0\n");
    let command = preflight_dosbox_launch(&request_for(&fixture)).expect("preflight");
    assert_eq!(command.executable, fixture.executable);
    assert_eq!(command.arguments.len(), 2);
    assert_eq!(command.arguments[0], "-conf");
    assert_eq!(command.arguments[1], fixture.config_path.as_os_str());
    assert_eq!(
        command.working_directory.as_deref(),
        Some(fixture.game_directory.as_path())
    );
}

#[test]
fn exactly_two_argv_components_are_preserved_through_preflight() {
    let fixture = ready_fixture("argv2", "Keen", "#!/bin/sh\nexit 0\n");
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    assert_eq!(command.arguments.len(), 2);
    assert_eq!(command.arguments[0], "-conf");
    assert_eq!(command.arguments[1], fixture.config_path.as_os_str());
}

#[test]
fn a_config_path_containing_spaces_stays_one_argv_component() {
    let fixture = ready_fixture("spaces", "Some DOS Game (1993)", "#!/bin/sh\nexit 0\n");
    assert!(fixture.config_path.to_string_lossy().contains(' '));
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    assert_eq!(command.arguments.len(), 2);
    assert_eq!(command.arguments[1], fixture.config_path.as_os_str());
}

#[test]
fn the_fake_executable_receives_exactly_conf_and_the_config_path_and_the_right_cwd() {
    let fixture = ready_fixture("capture", "Keen", "placeholder");
    let capture = fixture.game_directory.join("capture.txt");
    write_executable(
        &fixture.executable,
        &format!(
            "#!/bin/sh\n{{ printf 'ARG:%s\\n' \"$@\"; printf 'CWD:%s\\n' \"$(pwd -P)\"; }} > '{}'\nexit 0\n",
            capture.display()
        ),
    );
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    let mut process = spawn_dosbox(command, &DosBoxHostAccess::none()).expect("spawn");
    wait_for_exit(&mut process);

    let recorded = std::fs::read_to_string(&capture).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        lines,
        vec![
            "ARG:-conf",
            &format!("ARG:{}", fixture.config_path.display()),
            &format!(
                "CWD:{}",
                std::fs::canonicalize(&fixture.game_directory)
                    .unwrap()
                    .display()
            ),
        ]
    );
}

#[test]
fn a_successful_spawn_returns_a_pid_but_is_not_proof_the_game_booted() {
    let fixture = ready_fixture("spawn-ok", "Keen", "#!/bin/sh\nexit 0\n");
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    let mut process = spawn_dosbox(command, &DosBoxHostAccess::none()).expect("spawn");
    assert!(process.pid > 0);
    let report = wait_for_exit(&mut process);
    // A clean exit of the fake binary; the adapter makes no "game verified"
    // claim - it only reports that a process ran and how it ended.
    assert!(report.status.as_ref().unwrap().success());
}

#[test]
fn a_non_zero_exit_and_bounded_stderr_are_reported_truthfully() {
    let fixture = ready_fixture(
        "spawn-fail",
        "Keen",
        "#!/bin/sh\necho 'synthetic dosbox failure' 1>&2\nexit 5\n",
    );
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    let mut process = spawn_dosbox(command, &DosBoxHostAccess::none()).unwrap();
    let report = wait_for_exit(&mut process);
    let status = report.status.as_ref().unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(5));
    assert!(String::from_utf8_lossy(&report.stderr).contains("synthetic dosbox failure"));
}

// --- shell safety ------------------------------------------------------

#[test]
fn shell_metacharacters_in_the_path_stay_literal_and_are_never_executed() {
    let marker = std::env::temp_dir().join(format!(
        "archivefs-dosbox-exec-shell-marker-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_file(&marker);
    let dir_name = format!("game; touch {} #", marker.display());
    let fixture = ready_fixture("shell", &dir_name, "#!/bin/sh\nexit 0\n");
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    let mut process = spawn_dosbox(command, &DosBoxHostAccess::none()).unwrap();
    wait_for_exit(&mut process);
    assert!(
        !marker.exists(),
        "shell metacharacters in a path must never be interpreted"
    );
    let _ = std::fs::remove_file(&marker);
}

// --- blocked / refused before spawn ----------------------------------

#[test]
fn a_non_dos_resolved_identity_is_blocked_before_any_spawn() {
    let fixture = ready_fixture("mismatch", "Keen", "#!/bin/sh\nexit 0\n");
    let mut request = request_for(&fixture);
    request.identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: "PC".into(),
        game_key: "k".into(),
    })
    .into();
    let error = preflight_dosbox_launch(&request).unwrap_err();
    assert_eq!(error.kind, DosBoxLaunchPreflightErrorKind::CommandBlocked);
}

#[test]
fn an_unknown_identity_cannot_reach_execution() {
    let fixture = ready_fixture("unknown", "Keen", "#!/bin/sh\nexit 0\n");
    let mut request = request_for(&fixture);
    request.identity = CanonicalIdentityStatus::Unknown.into();
    let error = preflight_dosbox_launch(&request).unwrap_err();
    assert_eq!(error.kind, DosBoxLaunchPreflightErrorKind::CommandBlocked);
}

#[test]
fn a_conflicting_identity_cannot_reach_execution() {
    let fixture = ready_fixture("conflict", "Keen", "#!/bin/sh\nexit 0\n");
    let mut request = request_for(&fixture);
    request.identity = CanonicalIdentityStatus::Conflicting.into();
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::CommandBlocked
    );
}

#[test]
fn a_relative_game_directory_is_refused_before_spawn() {
    let error = preflight_dosbox_launch(&DosBoxLaunchRequest {
        game_directory: PathBuf::from("relative/dir"),
        identity: dos_identity().into(),
        expected_executable: PathBuf::from("/usr/games/dosbox"),
        expected_variant: DosBoxVariant::Classic,
        expected_config_path: PathBuf::from("relative/dir/dosbox.conf"),
        approval: dummy_approval(),
        host_access: DosBoxHostAccess::none(),
        linked: None,
    })
    .unwrap_err();
    assert_eq!(
        error.kind,
        DosBoxLaunchPreflightErrorKind::GameDirectoryNotAbsolute
    );
}

#[test]
fn a_missing_game_directory_is_refused() {
    let error = preflight_dosbox_launch(&DosBoxLaunchRequest {
        game_directory: PathBuf::from("/archivefs/does/not/exist/here"),
        identity: dos_identity().into(),
        expected_executable: PathBuf::from("/usr/games/dosbox"),
        expected_variant: DosBoxVariant::Classic,
        expected_config_path: PathBuf::from("/archivefs/does/not/exist/here/dosbox.conf"),
        approval: dummy_approval(),
        host_access: DosBoxHostAccess::none(),
        linked: None,
    })
    .unwrap_err();
    assert_eq!(
        error.kind,
        DosBoxLaunchPreflightErrorKind::GameDirectoryNotFound
    );
}

// --- executable / config drift ------------------------------------------

#[test]
fn an_executable_that_disappeared_before_preflight_fails_safely() {
    let fixture = ready_fixture("exe-gone", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    std::fs::remove_file(&fixture.executable).unwrap();
    let error = preflight_dosbox_launch(&request).unwrap_err();
    assert_eq!(
        error.kind,
        DosBoxLaunchPreflightErrorKind::ExecutableUnavailable
    );
}

#[test]
fn a_non_executable_regular_file_at_the_expected_path_is_refused() {
    let fixture = ready_fixture("exe-noexec", "Keen", "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fixture.executable, std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert_eq!(
            preflight_dosbox_launch(&request_for(&fixture))
                .unwrap_err()
                .kind,
            DosBoxLaunchPreflightErrorKind::ExecutableUnavailable
        );
    }
}

#[test]
fn a_config_that_lost_its_autoexec_since_readiness_is_refused() {
    let fixture = ready_fixture("cfg-degraded", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    std::fs::write(
        &fixture.config_path,
        b"[dosbox]\nmemsize=16\n[cpu]\ncycles=max\n",
    )
    .unwrap();
    let error = preflight_dosbox_launch(&request).unwrap_err();
    assert_eq!(
        error.kind,
        DosBoxLaunchPreflightErrorKind::ConfigNotVerified
    );
}

#[test]
fn a_config_that_disappeared_since_readiness_is_refused() {
    let fixture = ready_fixture("cfg-gone", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    std::fs::remove_file(&fixture.config_path).unwrap();
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::ConfigNotVerified
    );
}

#[test]
fn a_config_at_a_different_path_than_authorized_is_refused_as_drift() {
    let fixture = ready_fixture("cfg-drift", "Keen", "#!/bin/sh\nexit 0\n");
    let mut request = request_for(&fixture);
    request.expected_config_path = fixture.game_directory.join("some-other-name.conf");
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::ConfigPathDrift
    );
}

// --- spawn-time failure ----------------------------------------------

#[test]
fn spawn_reports_an_os_error_when_the_executable_is_gone_at_spawn_time() {
    let fixture = ready_fixture("spawn-gone", "Keen", "#!/bin/sh\nexit 0\n");
    let mut command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    command.executable = fixture.game_directory.parent().unwrap().join("not-there");
    let result = spawn_dosbox(command, &DosBoxHostAccess::none());
    assert!(matches!(
        result,
        Err(DosBoxLaunchSpawnError::Sandbox(
            DosBoxSandboxError::InvalidGrant(_)
        ))
    ));
}

// --- unsupported variant cannot even form a request -------------------

#[test]
fn an_unsupported_dosbox_variant_never_produces_a_binding_and_so_cannot_execute() {
    use crate::launch::dosbox_command::{
        DosBoxBindingRefusal, resolve_dosbox_native_launch_binding_from_id,
    };
    // `DosBoxLaunchRequest::expected_variant` is a `DosBoxVariant` enum with
    // only Classic/Staging, so an unsupported variant can never be carried
    // into execution. It is rejected at the binding boundary instead:
    assert_eq!(
        resolve_dosbox_native_launch_binding_from_id("dosbox-x").unwrap_err(),
        DosBoxBindingRefusal::VariantUnsupported("dosbox-x".into())
    );
}

// --- approval, autoexec safety and host safety ---------------------------

fn rewrite_config(fixture: &ReadyFixture, autoexec: &str) {
    std::fs::write(
        &fixture.config_path,
        format!("[dosbox]\nmemsize=16\n[autoexec]\n{autoexec}"),
    )
    .unwrap();
}

#[test]
fn a_changed_config_after_approval_is_refused() {
    let fixture = ready_fixture("cfg-changed", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    rewrite_config(&fixture, "mount c .\nc:\ngame.exe /extra\n");
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::StartCommandNotApproved
    );
}

#[test]
fn a_swapped_start_program_after_approval_is_refused() {
    let fixture = ready_fixture("exe-swapped", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    std::fs::write(
        fixture.game_directory.join("GAME.EXE"),
        b"MZ-different-and-longer",
    )
    .unwrap();
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::StartCommandNotApproved
    );
}

#[test]
fn a_replaced_game_directory_after_approval_is_refused() {
    let fixture = ready_fixture("dir-replaced", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    let moved = fixture.game_directory.with_file_name("Keen-old");
    std::fs::rename(&fixture.game_directory, &moved).unwrap();
    std::fs::create_dir(&fixture.game_directory).unwrap();
    std::fs::copy(moved.join("dosbox.conf"), &fixture.config_path).unwrap();
    std::fs::copy(
        moved.join("GAME.EXE"),
        fixture.game_directory.join("GAME.EXE"),
    )
    .unwrap();
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::GameDirectoryChanged
    );
}

#[test]
fn an_unsafe_autoexec_after_approval_is_refused_even_with_a_matching_shape() {
    let fixture = ready_fixture("cfg-unsafe", "Keen", "#!/bin/sh\nexit 0\n");
    let request = request_for(&fixture);
    rewrite_config(&fixture, "mount c /\nc:\ngame.exe\n");
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::AutoexecUnsafe
    );
}

#[test]
fn the_dos_program_is_never_run_on_the_host() {
    let fixture = ready_fixture("no-host-exec", "Keen", "placeholder");
    let capture = fixture.game_directory.join("argv.txt");
    write_executable(
        &fixture.executable,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            capture.display()
        ),
    );
    // A host-executable script named like the start program: if anything ran
    // it directly, the marker would appear.
    let marker = fixture.game_directory.join("host-ran");
    write_executable(
        &fixture.game_directory.join("GAME.EXE"),
        &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    );
    let command = preflight_dosbox_launch(&request_for(&fixture)).unwrap();
    assert_eq!(command.executable, fixture.executable);
    assert!(
        command
            .arguments
            .iter()
            .all(|a| a.to_string_lossy() != "GAME.EXE")
    );
    let mut process = spawn_dosbox(command, &DosBoxHostAccess::none()).unwrap();
    wait_for_exit(&mut process);
    assert!(
        !marker.exists(),
        "the DOS program must never run on the host"
    );
    let argv = std::fs::read_to_string(&capture).unwrap();
    assert_eq!(argv.lines().count(), 2);
}

#[test]
fn a_user_approved_target_uses_the_same_preflight_and_detects_changes() {
    use crate::launch::{DosBoxLaunchIdentity, UserApprovedDosBoxTarget};
    let fixture = ready_fixture("approved-target", "Keen", "#!/bin/sh\nexit 0\n");
    let review = review_dosbox_game_directory(&fixture.game_directory).unwrap();
    let start = &review.start.as_ref().unwrap().program_file;
    let target =
        UserApprovedDosBoxTarget::approve(&review, &fixture.game_directory, start).unwrap();
    let mut request = request_for(&fixture);
    request.identity = DosBoxLaunchIdentity::UserApproved(target);
    assert!(preflight_dosbox_launch(&request).is_ok());
    std::fs::write(start, b"MZ-changed-after-approval").unwrap();
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::StartCommandNotApproved
    );
}

#[test]
fn a_user_approved_target_cannot_be_transplanted_to_another_folder() {
    use crate::launch::{DosBoxLaunchIdentity, UserApprovedDosBoxTarget};
    let first = ready_fixture("target-first", "Keen", "#!/bin/sh\nexit 0\n");
    let second = ready_fixture("target-second", "Keen", "#!/bin/sh\nexit 0\n");
    let review = review_dosbox_game_directory(&first.game_directory).unwrap();
    let target = UserApprovedDosBoxTarget::approve(
        &review,
        &first.game_directory,
        &review.start.as_ref().unwrap().program_file,
    )
    .unwrap();
    let mut request = request_for(&second);
    request.identity = DosBoxLaunchIdentity::UserApproved(target);
    assert_eq!(
        preflight_dosbox_launch(&request).unwrap_err().kind,
        DosBoxLaunchPreflightErrorKind::StartCommandNotApproved
    );
}

// --- a linked game folder: private writable layer -------------------------

mod linked {
    use super::*;
    use crate::launch::dosbox_overlay::OverlayStore;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    /// A game in `store/` (the original), linked into `library/`, and an
    /// empty EmuWiz data folder. The stand-in for DOSBox is a shell script
    /// run inside the real sandbox chain.
    pub(super) struct LinkedWorld {
        pub(super) fixture: ReadyFixture,
        row: PathBuf,
        pub(super) store: OverlayStore,
    }

    pub(super) fn linked_world(label: &str, script: &str) -> LinkedWorld {
        let fixture = ready_fixture(label, "Keen", script);
        let root = fixture.game_directory.parent().unwrap().to_path_buf();
        std::fs::write(
            fixture.game_directory.join("LEVELS.DAT"),
            b"original levels",
        )
        .unwrap();
        std::fs::write(
            fixture.game_directory.join("README.TXT"),
            b"original readme",
        )
        .unwrap();
        std::fs::create_dir(root.join("library")).unwrap();
        let row = root.join("library/Commander Keen");
        std::os::unix::fs::symlink(&fixture.game_directory, &row).unwrap();
        LinkedWorld {
            store: OverlayStore::at(root.join("data/dos-overlays")),
            fixture,
            row,
        }
    }

    impl LinkedWorld {
        pub(super) fn request(&self) -> DosBoxLaunchRequest {
            let linked = locate_linked_dosbox_game(&self.row)
                .expect("the link is usable")
                .expect("a linked game folder");
            assert_eq!(linked.folder.real, self.fixture.game_directory);
            let mut request = request_for(&self.fixture);
            request.linked = Some(linked);
            request
        }

        pub(super) fn launch(&self, request: &DosBoxLaunchRequest) -> Result<String, String> {
            let linked = request.linked.as_ref().unwrap();
            match launch_linked_dosbox_in(request, linked, &self.store, Path::new(BWRAP_PATH)) {
                Ok(mut process) => {
                    let report = wait_for_exit(&mut process);
                    let text = format!(
                        "{:?} {}",
                        report.status,
                        String::from_utf8_lossy(&report.stderr)
                    );
                    if report.status.as_ref().is_ok_and(|status| status.success()) {
                        Ok(text)
                    } else {
                        Err(format!("the session did not end cleanly: {text}"))
                    }
                }
                Err(DosBoxLaunchExecutionError::Linked(reason)) => Err(reason),
                Err(other) => Err(format!("{other:?}")),
            }
        }

        /// Whether this machine can run the chain at all. Skips loudly.
        fn usable(&self) -> bool {
            let bwrap = Path::new(BWRAP_PATH);
            if let Err(error) = probe_sandbox(bwrap) {
                assert!(
                    std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
                    "EMUWIZ_REQUIRE_SANDBOX is set but the sandbox is unusable: {error:?}"
                );
                eprintln!("SKIPPED (no usable bubblewrap here): {error:?}");
                return false;
            }
            let linked = self.request().linked.unwrap();
            if let Err(reason) = probe_linked_dosbox_in(&linked, &self.store, bwrap) {
                assert!(
                    std::env::var_os("EMUWIZ_REQUIRE_DOS_OVERLAY").is_none(),
                    "EMUWIZ_REQUIRE_DOS_OVERLAY is set but the overlay is unusable: {reason}"
                );
                eprintln!("SKIPPED (no unprivileged overlay here): {reason}");
                return false;
            }
            true
        }

        fn upper(&self) -> PathBuf {
            let entries: Vec<_> = std::fs::read_dir(self.store.root())
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().join("row.txt").is_file())
                .collect();
            assert_eq!(entries.len(), 1, "exactly one layer for the game");
            entries[0].path().join("upper")
        }
    }

    /// Name -> (size, modified, SHA-256) of every file in `folder`, plus the
    /// folder's own modification time under the empty name.
    pub(super) fn snapshot(
        folder: &Path,
    ) -> BTreeMap<String, (u64, std::time::SystemTime, String)> {
        let mut files = BTreeMap::new();
        let own = std::fs::symlink_metadata(folder).unwrap();
        files.insert(String::new(), (0, own.modified().unwrap(), String::new()));
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let metadata = std::fs::symlink_metadata(entry.path()).unwrap();
            // A deletion is kept in the layer as a device entry, not a file.
            let bytes = if metadata.is_file() {
                std::fs::read(entry.path()).unwrap()
            } else {
                Vec::new()
            };
            let digest = Sha256::digest(bytes);
            files.insert(
                entry.file_name().to_string_lossy().into_owned(),
                (
                    metadata.len(),
                    metadata.modified().unwrap(),
                    digest.iter().map(|b| format!("{b:02x}")).collect(),
                ),
            );
        }
        files
    }

    /// Saves, changes one of the game's own files, deletes another; on a
    /// later session finds its save again and proves it by copying it.
    pub(super) const WRITING_GAME: &str = "#!/bin/sh\n\
        if [ -f SAVE.DAT ]; then cp SAVE.DAT FOUND.DAT; fi\n\
        echo 'level 3' > SAVE.DAT\n\
        echo ' and a high score' >> LEVELS.DAT\n\
        rm -f README.TXT\n\
        cat LEVELS.DAT > SEEN.DAT\n";

    #[test]
    fn a_linked_game_keeps_its_save_for_the_next_session_and_never_changes_the_original() {
        let world = linked_world("linked-save", WRITING_GAME);
        if !world.usable() {
            return;
        }
        let original = snapshot(&world.fixture.game_directory);
        let request = world.request();

        // Session 1: the game saves, changes a file and deletes one.
        world.launch(&request).expect("session 1 starts");
        let upper = world.upper();
        assert_eq!(
            std::fs::read_to_string(upper.join("SAVE.DAT")).unwrap(),
            "level 3\n"
        );
        assert_eq!(
            std::fs::read_to_string(upper.join("SEEN.DAT")).unwrap(),
            "original levels and a high score\n"
        );
        assert!(!upper.join("FOUND.DAT").exists());
        // The original: same listing, sizes, times and bytes.
        assert_eq!(snapshot(&world.fixture.game_directory), original);

        // Session 2: the save from session 1 is there, and so are the
        // changed file and the deletion.
        world.launch(&world.request()).expect("session 2 starts");
        assert_eq!(
            std::fs::read_to_string(upper.join("FOUND.DAT")).unwrap(),
            "level 3\n"
        );
        assert_eq!(
            std::fs::read_to_string(upper.join("SEEN.DAT")).unwrap(),
            "original levels and a high score\n and a high score\n"
        );
        assert_eq!(snapshot(&world.fixture.game_directory), original);
        // Nothing is left mounted or left behind beside the one layer.
        let leftovers: Vec<_> = std::fs::read_dir(world.store.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("probe-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let merged = upper.parent().unwrap().join("merged");
        assert_eq!(std::fs::read_dir(merged).unwrap().count(), 0);
    }

    #[test]
    fn an_unavailable_link_is_refused_before_anything_is_mounted_and_the_save_survives() {
        let world = linked_world("linked-gone", WRITING_GAME);
        if !world.usable() {
            return;
        }
        let request = world.request();
        world.launch(&request).expect("session 1 starts");
        let upper = world.upper();
        let kept = snapshot(&upper);
        let layers = std::fs::read_dir(world.store.root()).unwrap().count();

        // The link now leads nowhere (the disk with the game is away).
        std::fs::remove_file(&world.row).unwrap();
        std::os::unix::fs::symlink(world.row.with_file_name("not-there"), &world.row).unwrap();
        let reason = world
            .launch(&request)
            .expect_err("a broken link is refused");
        assert!(reason.contains("cannot be used"), "{reason}");
        assert_eq!(snapshot(&upper), kept);
        assert_eq!(
            std::fs::read_dir(world.store.root()).unwrap().count(),
            layers
        );

        // The link leads to a different folder than the one offered.
        let elsewhere = world.fixture.game_directory.with_file_name("Other");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::copy(&world.fixture.config_path, elsewhere.join("dosbox.conf")).unwrap();
        std::fs::remove_file(&world.row).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &world.row).unwrap();
        let reason = world
            .launch(&request)
            .expect_err("a retargeted link is refused");
        assert!(reason.contains("leads somewhere else"), "{reason}");
        assert_eq!(snapshot(&upper), kept);
        assert!(!elsewhere.join("SAVE.DAT").exists());

        // Back where it was: the save is still used.
        std::fs::remove_file(&world.row).unwrap();
        std::os::unix::fs::symlink(&world.fixture.game_directory, &world.row).unwrap();
        world
            .launch(&world.request())
            .expect("the game starts again");
        assert_eq!(
            std::fs::read_to_string(upper.join("FOUND.DAT")).unwrap(),
            "level 3\n"
        );
    }

    #[test]
    fn a_computer_that_cannot_make_the_layer_refuses_and_starts_nothing() {
        // Deterministic everywhere: this "bubblewrap" works for the plain
        // sandbox probe and fails for both ways of layering (its own overlay,
        // --overlay-src, and the overlay chain, the only caller that passes
        // --uid). On a machine without user namespaces the
        // chain fails even earlier; the outcome must be the same refusal.
        let world = linked_world("linked-noprobe", "#!/bin/sh\necho ran > RAN.DAT\n");
        let root = world.fixture.game_directory.parent().unwrap().to_path_buf();
        let fake_bwrap = root.join("bwrap");
        write_executable(
            &fake_bwrap,
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in --uid | --overlay-src) exit 1 ;; esac\ndone\nexit 0\n",
        );
        let original = snapshot(&world.fixture.game_directory);
        let request = world.request();
        let linked = request.linked.clone().unwrap();
        let error = launch_linked_dosbox_in(&request, &linked, &world.store, &fake_bwrap)
            .err()
            .expect("refused");
        let DosBoxLaunchExecutionError::Linked(reason) = error else {
            panic!("expected the layer to be the reason: {error:?}");
        };
        assert!(reason.contains("private writable layer"), "{reason}");
        // The player is told what can be done instead.
        assert!(reason.contains("Make a copy"), "{reason}");
        // Nothing ran, nothing was written to the original, no layer was
        // made for the game and the probe's own folders are gone.
        assert_eq!(snapshot(&world.fixture.game_directory), original);
        let left: Vec<_> = std::fs::read_dir(world.store.root())
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn kept_changes_that_replace_the_start_program_are_refused_until_reset() {
        let world = linked_world("linked-shadow", WRITING_GAME);
        if !world.usable() {
            return;
        }
        let request = world.request();
        world.launch(&request).expect("session 1 starts");
        let upper = world.upper();
        // As if the game had rewritten its own start program.
        std::fs::write(upper.join("game.exe"), b"something else").unwrap();
        let reason = world.launch(&request).expect_err("not what was reviewed");
        assert!(reason.contains("Reset this game's changes"), "{reason}");
        // Reset sets the changes aside (kept), and the game starts clean.
        let linked = request.linked.as_ref().unwrap();
        let real = crate::launch::dosbox_overlay::RealFolder::inspect(&linked.folder.real).unwrap();
        let overlay = world
            .store
            .existing(&linked.folder.row, &real, &request.approval.config_sha256)
            .expect("the game's layer");
        let kept = overlay.reset().unwrap().expect("changes were set aside");
        assert_eq!(
            std::fs::read_to_string(kept.join("SAVE.DAT")).unwrap(),
            "level 3\n"
        );
        world.launch(&request).expect("starts after the reset");
        assert!(!upper.join("FOUND.DAT").exists());
    }

    #[test]
    fn a_single_linked_file_is_told_to_link_the_folder() {
        let world = linked_world("linked-file", "#!/bin/sh\nexit 0\n");
        let file_row = world.row.with_file_name("GAME.EXE");
        std::os::unix::fs::symlink(world.fixture.game_directory.join("GAME.EXE"), &file_row)
            .unwrap();
        let reason = locate_linked_dosbox_game(&file_row).unwrap_err();
        assert!(reason.contains("link the folder"), "{reason}");
        // A row inside the linked folder finds the folder.
        let inside = locate_linked_dosbox_game(&world.row.join("GAME.EXE"))
            .unwrap()
            .expect("the linked folder above the file");
        assert_eq!(inside.folder.row, world.row);
        assert_eq!(inside.folder.real, world.fixture.game_directory);
        // No link at all: not this route.
        assert_eq!(
            locate_linked_dosbox_game(&world.fixture.game_directory).unwrap(),
            None
        );
    }
}

/// A linked game on a computer that cannot layer changes: played from the
/// copy of its folder EmuWiz keeps. These tests need only the sandbox, never
/// an overlay, so they run on every machine that can run bubblewrap.
mod folder_copy {
    use super::linked::{WRITING_GAME, linked_world, snapshot};
    use super::*;
    use crate::launch::dosbox_folder_copy;
    use crate::launch::dosbox_overlay::RealFolder;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_linked_game_on_a_kept_copy_keeps_its_save_and_never_changes_the_original() {
        let world = linked_world("linked-copy", WRITING_GAME);
        if let Err(error) = probe_sandbox(Path::new(BWRAP_PATH)) {
            assert!(
                std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
                "EMUWIZ_REQUIRE_SANDBOX is set but the sandbox is unusable: {error:?}"
            );
            eprintln!("SKIPPED (no usable bubblewrap here): {error:?}");
            return;
        }
        let original = snapshot(&world.fixture.game_directory);
        let request = world.request();
        let linked = request.linked.clone().unwrap();
        let real = RealFolder::inspect(&linked.folder.real).unwrap();
        // The player confirmed once: the copy is made.
        let overlay = world
            .store
            .open(&linked.folder.row, &real, &request.approval.config_sha256)
            .unwrap();
        let copy =
            dosbox_folder_copy::keep_copy(&overlay, &|_, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(snapshot(&world.fixture.game_directory), original);

        // Session 1: the game saves, changes a file and deletes one, in the
        // copy. A game that has a copy is played from it whatever this
        // computer could otherwise do.
        world.launch(&request).expect("session 1 starts");
        assert_eq!(
            std::fs::read_to_string(copy.join("SAVE.DAT")).unwrap(),
            "level 3\n"
        );
        assert_eq!(snapshot(&world.fixture.game_directory), original);

        // Session 2: the save from session 1 is there.
        world.launch(&world.request()).expect("session 2 starts");
        assert_eq!(
            std::fs::read_to_string(copy.join("FOUND.DAT")).unwrap(),
            "level 3\n"
        );
        assert_eq!(snapshot(&world.fixture.game_directory), original);
        assert_eq!(overlay.mechanism().as_deref(), Some("folder-copy"));
        // Nothing went into a layer, and nothing is left mounted.
        assert!(!overlay.has_changes());
        assert_eq!(std::fs::read_dir(&overlay.mount.merged).unwrap().count(), 0);
    }

    #[test]
    fn a_kept_copy_is_still_used_after_the_game_is_reached_through_a_renamed_link() {
        let world = linked_world("linked-copy-renamed", WRITING_GAME);
        if let Err(error) = probe_sandbox(Path::new(BWRAP_PATH)) {
            assert!(
                std::env::var_os("EMUWIZ_REQUIRE_SANDBOX").is_none(),
                "EMUWIZ_REQUIRE_SANDBOX is set but the sandbox is unusable: {error:?}"
            );
            eprintln!("SKIPPED (no usable bubblewrap here): {error:?}");
            return;
        }
        let original = snapshot(&world.fixture.game_directory);
        let request = world.request();
        let linked = request.linked.clone().unwrap();
        let real = RealFolder::inspect(&linked.folder.real).unwrap();
        let overlay = world
            .store
            .open(&linked.folder.row, &real, &request.approval.config_sha256)
            .unwrap();
        dosbox_folder_copy::keep_copy(&overlay, &|_, _| {}, &AtomicBool::new(false)).unwrap();

        // The player renames the library link: the same game folder is now
        // reached through another path, and the store brings the kept folder
        // over to it when the game is opened there.
        let renamed = linked.folder.row.with_file_name("Commander Keen (renamed)");
        std::fs::rename(&linked.folder.row, &renamed).unwrap();
        let linked_again = locate_linked_dosbox_game(&renamed)
            .expect("the renamed link is usable")
            .expect("a linked game folder");
        let mut request = request_for(&world.fixture);
        request.linked = Some(linked_again);
        world
            .launch(&request)
            .expect("the game starts on its kept copy at the new path");

        let now = world
            .store
            .open(&renamed, &real, &request.approval.config_sha256)
            .unwrap();
        let copy = dosbox_folder_copy::kept_copy(&now).expect("the copy came over");
        assert_eq!(
            std::fs::read_to_string(copy.join("SAVE.DAT")).unwrap(),
            "level 3\n",
            "the save went into the kept copy, not into a stale path"
        );
        assert_eq!(snapshot(&world.fixture.game_directory), original);
    }
}

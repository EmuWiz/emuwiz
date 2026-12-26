use super::*;
use archivefs_core::launch::planning::ResolvedIdentity;
use archivefs_core::launch::{DosBoxLaunchPreflightError, DosBoxVariant};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    game: PathBuf,
    executable: PathBuf,
    bwrap_ok: PathBuf,
}

/// Written through a short-lived `sh`, so this process never holds the file
/// open for writing: a child another test forks while a descriptor is open
/// keeps a copy until it execs, and starting the script meanwhile fails with
/// "Text file busy".
fn executable(path: &Path, body: &str) {
    use std::io::Write;
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

fn fixture(autoexec: &str) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("games").join("Game One");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("GAME.EXE"), b"MZ").unwrap();
    std::fs::write(
        game.join("dosbox.conf"),
        format!("[dosbox]\nmemsize=16\n[autoexec]\n{autoexec}"),
    )
    .unwrap();
    let tools = root.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let dosbox = tools.join("dosbox");
    executable(&dosbox, "#!/bin/sh\nexit 0\n");
    let bwrap_ok = tools.join("bwrap");
    executable(&bwrap_ok, "#!/bin/sh\nexit 0\n");
    Fixture {
        _root: root,
        game,
        executable: dosbox,
        bwrap_ok,
    }
}

fn dos() -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: DOS_PLATFORM_ID.into(),
        game_key: "dos:game-one".into(),
    })
}

fn binding(f: &Fixture) -> Result<DosBoxNativeLaunchBinding, DosBoxBindingRefusal> {
    Ok(DosBoxNativeLaunchBinding {
        executable: f.executable.clone(),
        variant: DosBoxVariant::Staging,
    })
}

fn reasons(check: DosBoxCheck) -> Vec<String> {
    match check {
        DosBoxCheck::Refused(reasons) => {
            assert!(!reasons.is_empty());
            reasons
        }
        DosBoxCheck::Ready(_) => panic!("expected a refusal"),
    }
}

const CLEAN: &str = "mount c .\nc:\ngame.exe\nexit\n";

#[test]
fn a_clean_folder_with_a_working_sandbox_is_offered_for_approval_only() {
    let f = fixture(CLEAN);
    let check = check_dosbox_game(
        &f.game.join("GAME.EXE"),
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    );
    let DosBoxCheck::Ready(ready) = &check else {
        panic!("expected ready, got {check:?}");
    };
    assert_eq!(ready.review.game_directory, f.game);
    assert_eq!(
        ready.review.start.as_ref().unwrap().program_file,
        f.game.join("GAME.EXE")
    );

    // Nothing can be launched until the user approves the review on screen.
    let mut panel = Panel {
        key: Some((f.game.clone(), dos())),
        result: Some(check),
        ..Panel::default()
    };
    assert!(panel.request().is_none());
    assert!(panel.approve());
    let Some(StandaloneLaunchRequest::DosBox(request)) = panel.request() else {
        panic!("expected a DOSBox request after approval");
    };
    assert_eq!(request.game_directory, f.game);
    assert_eq!(request.expected_executable, f.executable);
    assert_eq!(request.expected_config_path, f.game.join("dosbox.conf"));
    assert_eq!(request.approval.start_command, "game.exe");
    assert!(matches!(
        request.identity,
        archivefs_core::launch::DosBoxLaunchIdentity::UserApproved(_)
    ));
}

#[test]
fn an_approval_is_never_minted_from_a_refused_check() {
    let mut panel = Panel {
        key: Some((PathBuf::from("/x"), dos())),
        result: Some(refused("no")),
        ..Panel::default()
    };
    assert!(!panel.approve());
    assert!(panel.request().is_none());
}

#[test]
fn an_unverified_or_non_dos_identity_is_refused_before_anything_is_read() {
    let f = fixture(CLEAN);
    for identity in [
        CanonicalIdentityStatus::Conflicting,
        CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "ScummVM".into(),
            game_key: "x".into(),
        }),
    ] {
        let text = reasons(check_dosbox_game(
            &f.game,
            &identity,
            binding(&f),
            DosBoxHostAccess::none(),
            &f.bwrap_ok,
        ));
        assert!(
            text[0].contains("not verified this game as a DOS game"),
            "{text:?}"
        );
    }
}

#[test]
fn a_folder_without_dosbox_conf_is_refused_in_words() {
    let f = fixture(CLEAN);
    std::fs::remove_file(f.game.join("dosbox.conf")).unwrap();
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    ));
    assert!(
        text[0].contains("No folder with a usable dosbox.conf"),
        "{text:?}"
    );
}

#[test]
fn an_unsafe_autoexec_mount_is_refused_with_the_review_explanation() {
    let f = fixture("mount c /\nc:\ngame.exe\n");
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    ));
    assert!(
        text.iter()
            .any(|reason| reason.contains("mounts something unsafe")),
        "{text:?}"
    );
}

#[test]
fn a_missing_sandbox_refuses_and_never_falls_back() {
    let f = fixture(CLEAN);
    let missing = f.game.parent().unwrap().join("no-bwrap");
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &missing,
    ));
    assert!(
        text.iter()
            .any(|reason| reason.contains("only runs inside the bubblewrap sandbox")),
        "{text:?}"
    );
}

#[test]
fn a_failing_sandbox_probe_is_refused() {
    let f = fixture(CLEAN);
    let failing = f.game.parent().unwrap().join("bwrap-denied");
    executable(
        &failing,
        "#!/bin/sh\necho 'setting up uid map: Permission denied' >&2\nexit 1\n",
    );
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &failing,
    ));
    assert!(
        text.iter()
            .any(|reason| reason.contains("Permission denied")
                && reason.contains("never runs DOSBox without the sandbox")),
        "{text:?}"
    );
}

#[test]
fn missing_dosbox_is_explained_once_and_says_what_to_install() {
    let f = fixture(CLEAN);
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        Err(DosBoxBindingRefusal::ExecutableUnavailable(
            "no DOSBox or DOSBox Staging executable was found".into(),
        )),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    ));
    assert_eq!(text.len(), 1, "{text:?}");
    assert!(text[0].contains("Install DOSBox Staging"), "{text:?}");
}

#[test]
fn a_dosbox_inside_the_game_folder_is_refused_by_the_sandbox_grant_check() {
    let f = fixture(CLEAN);
    let inside = f.game.join("dosbox");
    executable(&inside, "#!/bin/sh\nexit 0\n");
    let text = reasons(check_dosbox_game(
        &f.game,
        &dos(),
        Ok(DosBoxNativeLaunchBinding {
            executable: inside,
            variant: DosBoxVariant::Staging,
        }),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    ));
    assert!(
        text.iter()
            .any(|reason| reason.starts_with("The sandbox refused")),
        "{text:?}"
    );
}

#[test]
fn launch_refusals_read_as_sentences_without_debug_syntax() {
    let text = dosbox_refusal_text(&DosBoxLaunchExecutionError::Preflight(
        DosBoxLaunchPreflightError {
            kind: DosBoxLaunchPreflightErrorKind::StartCommandNotApproved,
            detail: "dosbox.conf changed since it was approved".into(),
        },
    ));
    assert_eq!(
        text,
        "DOSBox was not started: dosbox.conf changed since it was approved. Something you \
         approved has changed. Check again and review the folder before approving it again."
    );
    let sandbox = dosbox_refusal_text(&DosBoxLaunchExecutionError::Spawn(
        DosBoxLaunchSpawnError::Sandbox(DosBoxSandboxError::Unavailable(
            "/usr/bin/bwrap: bubblewrap is not installed".into(),
        )),
    ));
    assert!(sandbox.starts_with("DOSBox was not started. DOSBox only runs inside"));
    for text in [text, sandbox] {
        assert!(
            !text.contains("{") && !text.contains("Preflight("),
            "{text}"
        );
    }
}

#[test]
fn shared_access_is_described_and_sound_is_never_claimed() {
    assert!(shared_with_dosbox(&DosBoxHostAccess::none()).contains("No display"));
    let access = DosBoxHostAccess {
        read_only_paths: vec![PathBuf::from("/run/user/1000/wayland-0")],
        environment: vec![("WAYLAND_DISPLAY".into(), "wayland-0".into())],
    };
    let text = shared_with_dosbox(&access);
    assert!(text.contains("Wayland display"));
    assert!(text.contains("Not shared: sound, network"));
}

/// Real end-to-end run on a host with `/usr/bin/bwrap` and an installed
/// DOSBox: check, approve, launch through the shared standalone executor and
/// observe the sandboxed process exit. No display is granted, so DOSBox may
/// exit with an error; only the process result is asserted to be observed.
#[test]
#[ignore = "needs bubblewrap and DOSBox installed on the host"]
fn host_end_to_end_check_approve_launch_and_exit() {
    let f = fixture(CLEAN);
    let check = check_dosbox_game(
        &f.game,
        &dos(),
        resolve_dosbox_native_launch_binding(),
        DosBoxHostAccess::none(),
        Path::new(BWRAP_PATH),
    );
    assert!(matches!(check, DosBoxCheck::Ready(_)), "{check:?}");
    let mut panel = Panel {
        key: Some((f.game.clone(), dos())),
        result: Some(check),
        ..Panel::default()
    };
    assert!(panel.approve());
    let request = panel.request().unwrap();
    let mut process = match request.execute() {
        Ok(super::super::StandaloneProcess::DosBox(process)) => process,
        Ok(_) => panic!("not a DOSBox process"),
        Err(error) => panic!("refused: {error}"),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while process.poll().is_none() {
        assert!(std::time::Instant::now() < deadline, "DOSBox did not exit");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let line = super::super::exit_line("DOSBox", process.poll().unwrap());
    eprintln!("{line}");
    assert!(line.starts_with("DOSBox "));
    // The game folder is untouched apart from what the game itself may write.
    assert!(f.game.join("GAME.EXE").is_file());
}

#[test]
fn an_unknown_release_can_be_reviewed_but_needs_explicit_target_approval() {
    let f = fixture(CLEAN);
    let check = check_dosbox_game(
        &f.game,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    );
    assert!(matches!(check, DosBoxCheck::Ready(_)), "{check:?}");
    let mut panel = Panel {
        focus: Some(f.game.clone()),
        key: Some((f.game.clone(), CanonicalIdentityStatus::Unknown)),
        result: Some(check),
        ..Panel::default()
    };
    assert!(panel.request().is_none());
    assert!(panel.approve());
    let Some(StandaloneLaunchRequest::DosBox(request)) = panel.request() else {
        panic!()
    };
    assert!(matches!(
        request.identity,
        archivefs_core::launch::DosBoxLaunchIdentity::UserApproved(_)
    ));
    panel.focus(Some(&f.game.join("different.exe")));
    assert!(panel.request().is_none());
    panel.focus(Some(&f.game));
    assert!(
        panel.request().is_none(),
        "returning to the game must not revive approval"
    );
}

#[test]
fn a_missing_start_executable_has_a_named_refusal() {
    let f = fixture(CLEAN);
    std::fs::remove_file(f.game.join("GAME.EXE")).unwrap();
    let text = reasons(check_dosbox_game(
        &f.game,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
    ));
    assert!(
        text.iter()
            .any(|r| r.contains("start program that cannot be used")),
        "{text:?}"
    );
}

/// Name, size and modification time of everything in `folder`.
fn listing(folder: &Path) -> Vec<(std::ffi::OsString, u64, std::time::SystemTime)> {
    let mut entries: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|entry| {
            let metadata = std::fs::symlink_metadata(entry.path()).unwrap();
            (
                entry.file_name(),
                metadata.len(),
                metadata.modified().unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

fn overlays(f: &Fixture) -> archivefs_core::launch::dosbox_overlay::OverlayStore {
    archivefs_core::launch::dosbox_overlay::OverlayStore::at(
        f._root
            .path()
            .canonicalize()
            .unwrap()
            .join("data/dos-overlays"),
    )
}

#[test]
fn a_linked_game_folder_is_reviewed_in_the_real_folder_and_never_offered_writable() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    // A linked parent folder, and a link to the game folder itself.
    let parent = aliases.path().join("linked-parent");
    std::os::unix::fs::symlink(real.parent().unwrap(), &parent).unwrap();
    let direct = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &direct).unwrap();
    let before = listing(&real);
    for row in [
        parent.join(real.file_name().unwrap()),
        direct.clone(),
        direct.join("GAME.EXE"),
    ] {
        let check = check_dosbox_game_in(
            &row,
            &CanonicalIdentityStatus::Unknown,
            binding(&f),
            DosBoxHostAccess::none(),
            &f.bwrap_ok,
            Ok(overlays(&f)),
        );
        match &check {
            // Where this computer can make the private layer, the game is
            // offered for approval, reviewed in the real folder.
            DosBoxCheck::Ready(ready) => {
                let linked = ready.linked.as_ref().expect("a linked game");
                assert_eq!(ready.review.game_directory, real);
                assert_eq!(linked.game.folder.real, real);
                assert!(!linked.has_changes());
                let mut panel = Panel {
                    key: Some((row.clone(), CanonicalIdentityStatus::Unknown)),
                    result: Some(check.clone()),
                    ..Panel::default()
                };
                assert!(panel.approve());
                let Some(StandaloneLaunchRequest::DosBox(request)) = panel.request() else {
                    panic!("expected a DOSBox request after approval");
                };
                assert_eq!(request.game_directory, real);
                assert_eq!(request.linked.as_ref(), Some(&linked.game));
            }
            // Where it cannot, the game is refused in words: never the old
            // "select the real folder" answer, never a writable original.
            DosBoxCheck::Refused(text) => {
                assert!(
                    text.iter()
                        .any(|r| r.contains("folder is linked")
                            && r.contains("private writable layer")),
                    "{text:?}"
                );
                eprintln!("NOTE: no unprivileged overlay here; the linked game was refused");
            }
        }
    }
    // Checking wrote nothing to the original and left no probe folder.
    assert_eq!(listing(&real), before);
    let left: Vec<_> = std::fs::read_dir(overlays(&f).root())
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
}

/// Refused in words, nothing changed: a link that leads nowhere, an unknown
/// data folder, and a game that already has layered changes on a computer
/// that can no longer layer them (a copy made then would leave that progress
/// behind, so it is not offered).
#[test]
fn a_linked_game_whose_link_is_broken_or_whose_changes_cannot_be_kept_is_refused_in_words() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let link = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let before = listing(&real);
    // The data folder is unknown: no layer can be kept, so no start.
    let text = reasons(check_dosbox_game_in(
        &link,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
        Err("EmuWiz's data folder is unknown".into()),
    ));
    assert!(
        text.iter()
            .any(|r| r.contains("folder is linked") && r.contains("data folder is unknown")),
        "{text:?}"
    );
    // The game has changes kept in a layer, and neither way of layering
    // works now: refused, with the changes exactly where they were.
    let check = check_dosbox_game_in(
        &link,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
        Ok(overlays(&f)),
    );
    let DosBoxCheck::Ready(ready) = &check else {
        panic!("expected ready, got {check:?}");
    };
    let folder = archivefs_core::launch::dosbox_overlay::RealFolder::inspect(&real).unwrap();
    let overlay = overlays(&f)
        .open(&link, &folder, &ready.review.config_sha256)
        .unwrap();
    let save = overlay.mount.upper.join("SAVE.DAT");
    std::fs::write(&save, "level 3").unwrap();
    let text = reasons(check_without_layering(&f, &link));
    assert!(
        text.iter().any(|r| r.contains("folder is linked")
            && r.contains("That is not possible here")
            && r.contains("private writable layer")),
        "{text:?}"
    );
    assert_eq!(std::fs::read_to_string(&save).unwrap(), "level 3");
    assert!(archivefs_core::launch::dosbox_folder_copy::kept_copy(&overlay).is_none());
    // The link leads nowhere.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(aliases.path().join("gone"), &link).unwrap();
    let text = reasons(check_dosbox_game_in(
        &link,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
        Ok(overlays(&f)),
    ));
    assert!(
        text.iter()
            .any(|r| r.contains("linked game cannot be used") && r.contains("Nothing was changed")),
        "{text:?}"
    );
    assert_eq!(listing(&real), before);
}

/// A linked game with no kept changes that cannot get its layer is not
/// refused: one working way of layering is enough, and where neither works
/// its own copy is offered in GAME ID's words, with nothing copied yet.
#[test]
fn a_linked_game_that_cannot_get_its_layer_is_offered_its_own_copy_not_refused() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let link = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let before = listing(&real);
    // Only the mount step in front of the sandbox fails: the sandbox's own
    // overlay still layers the changes, so the game is played layered.
    let failing = f.executable.with_file_name("bwrap-no-mount-step");
    executable(
        &failing,
        "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --uid ] && exit 1; done\nexit 0\n",
    );
    let check = check_dosbox_game_in(
        &link,
        &CanonicalIdentityStatus::Unknown,
        binding(&f),
        DosBoxHostAccess::none(),
        &failing,
        Ok(overlays(&f)),
    );
    assert!(
        matches!(linked_of(&check).kept_by, KeptBy::Layer),
        "{:?}",
        linked_of(&check).kept_by
    );
    // Neither way works: the copy is offered, in GAME ID's words (wording 3).
    let check = check_without_layering(&f, &link);
    let linked = linked_of(&check);
    let KeptBy::CopyOffered(offer) = &linked.kept_by else {
        panic!("expected the copy to be offered: {:?}", linked.kept_by);
    };
    assert_eq!(
        offer.sentence(),
        format!(
            "On this computer EmuWiz cannot keep your changes separate from a linked folder, so \
             it needs its own copy of this game to play it ({}, in {}). The original folder is \
             never changed.",
            archivefs_core::launch::dosbox_folder_copy::size_words(offer.size.bytes),
            offer.destination.display()
        )
    );
    // The button only copies, so it does not say "and play".
    assert_eq!(copy::KEEP_LABEL, "Make a copy");
    // Nothing is copied or started until the player presses it.
    assert!(!offer.destination.exists());
    assert!(!linked.has_changes());
    assert_eq!(listing(&real), before);
}

#[test]
fn reset_moves_a_linked_games_changes_aside_and_says_where() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let store = overlays(&f);
    let row = f
        ._root
        .path()
        .canonicalize()
        .unwrap()
        .join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let game = archivefs_core::launch::locate_linked_dosbox_game(&row)
        .unwrap()
        .expect("a linked game folder");
    let folder = archivefs_core::launch::dosbox_overlay::RealFolder::inspect(&real).unwrap();
    let overlay = store.open(&row, &folder, "config").unwrap();
    std::fs::write(overlay.mount.upper.join("SAVE.DAT"), "level 3").unwrap();
    let linked = LinkedReady {
        game,
        changes: Some(overlay.clone()),
        replaced: None,
        kept_by: KeptBy::Layer,
        sizes: Vec::new(),
        unfinished: Vec::new(),
        removals: Vec::new(),
        interrupted: None,
    };
    assert!(linked.has_changes());
    let note = reset_linked_changes(&linked, &DosBoxClosed);
    assert!(note.contains("moved aside, not deleted"), "{note}");
    assert!(!linked.has_changes());
    let kept: Vec<_> = std::fs::read_dir(&overlay.folder)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("upper.reset-")
        })
        .collect();
    // Reset makes one moved-aside folder and, beside it, that folder's small
    // record (`<folder>.txt`: why it was moved, and the Keep tick). The
    // run on ba8e38bf counted the record as a second set of changes.
    let (kept, records): (Vec<_>, Vec<_>) =
        kept.into_iter().partition(|entry| entry.path().is_dir());
    assert_eq!(kept.len(), 1);
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].file_name().to_string_lossy(),
        format!("{}.txt", kept[0].file_name().to_string_lossy())
    );
    assert!(
        std::fs::read_to_string(records[0].path())
            .unwrap()
            .lines()
            .any(|line| line == "reason=reset")
    );
    let earlier = overlay.earlier();
    assert_eq!(earlier.len(), 1);
    assert_eq!(earlier[0].path, kept[0].path());
    assert_eq!(
        std::fs::read_to_string(kept[0].path().join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert!(
        note.contains(&kept[0].path().display().to_string()),
        "{note}"
    );
    assert_eq!(
        reset_linked_changes(&linked, &DosBoxClosed),
        "This game has no kept changes."
    );
}

// --- a computer that cannot layer changes: EmuWiz keeps its own copy ----------

/// A linked game checked with a bubblewrap that runs the plain sandbox and
/// fails both ways of layering, as on a computer that allows neither.
fn check_without_layering(f: &Fixture, row: &Path) -> DosBoxCheck {
    let no_layer = f.bwrap_ok.with_file_name("bwrap-no-layer");
    executable(
        &no_layer,
        "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in --uid | --overlay-src) exit 1 ;; esac\ndone\nexit 0\n",
    );
    check_dosbox_game_in(
        row,
        &CanonicalIdentityStatus::Unknown,
        binding(f),
        DosBoxHostAccess::none(),
        &no_layer,
        Ok(overlays(f)),
    )
}

fn linked_of(check: &DosBoxCheck) -> &LinkedReady {
    match check {
        DosBoxCheck::Ready(ready) => ready.linked.as_ref().expect("a linked game"),
        DosBoxCheck::Refused(reasons) => panic!("refused: {reasons:?}"),
    }
}

fn wait_for(job: &copy::CopyJob) -> String {
    for _ in 0..2000 {
        if let Some(outcome) = job.finished() {
            return outcome;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the copy did not end");
}

#[test]
fn a_computer_that_cannot_layer_changes_asks_once_then_plays_the_game_from_its_own_copy() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let row = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let before = listing(&real);

    // The check does not refuse: it says what the copy takes and where it
    // goes, and has copied nothing.
    let check = check_without_layering(&f, &row);
    let linked = linked_of(&check);
    let KeptBy::CopyOffered(offer) = &linked.kept_by else {
        panic!("expected the copy to be offered: {:?}", linked.kept_by);
    };
    let sentence = offer.sentence();
    assert!(
        sentence.starts_with(
            "On this computer EmuWiz cannot keep your changes separate from a linked folder, so \
             it needs its own copy of this game to play it ("
        ),
        "{sentence}"
    );
    assert!(sentence.contains(&offer.destination.display().to_string()));
    assert!(!offer.destination.exists());
    assert!(!linked.has_changes());
    assert_eq!(listing(&real), before);

    // The player confirms: the copy is made on a worker.
    let overlay = linked
        .changes
        .clone()
        .expect("the game's folder of kept changes");
    let job = copy::CopyJob::start(
        &egui::Context::default(),
        overlay,
        real.join("dosbox.conf"),
        Box::new(|_| Ok(())),
    );
    let outcome = wait_for(&job);
    assert!(outcome.contains("now keeps its own copy"), "{outcome}");
    assert_eq!(listing(&real), before);

    // Checked again: the game is on its copy, which holds what the original
    // holds, and is not asked about again.
    let check = check_without_layering(&f, &row);
    let linked = linked_of(&check);
    let KeptBy::Copy(kept) = &linked.kept_by else {
        panic!("expected the kept copy: {:?}", linked.kept_by);
    };
    assert_eq!(kept, &offer.destination);
    assert_eq!(linked.replaced, None);
    assert_eq!(
        std::fs::read(kept.join("dosbox.conf")).unwrap(),
        std::fs::read(real.join("dosbox.conf")).unwrap()
    );

    // A save in the copy is kept; Reset moves the copy aside, not deleted.
    std::fs::write(kept.join("SAVE.DAT"), "level 3").unwrap();
    assert!(linked.has_changes());
    let note = reset_linked_changes(linked, &DosBoxClosed);
    assert!(note.contains("moved aside, not deleted"), "{note}");
    let earlier = linked.changes.as_ref().unwrap().earlier();
    assert_eq!(earlier.len(), 1);
    assert_eq!(
        std::fs::read_to_string(earlier[0].path.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert_eq!(listing(&real), before);
}

#[test]
fn storage_that_does_not_answer_starts_no_copy() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let row = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let check = check_without_layering(&f, &row);
    let linked = linked_of(&check);
    let overlay = linked.changes.clone().unwrap();
    let job = copy::CopyJob::start(
        &egui::Context::default(),
        overlay.clone(),
        real.join("dosbox.conf"),
        Box::new(|_| Err("The place this game is kept is not answering".into())),
    );
    let outcome = wait_for(&job);
    assert!(outcome.contains("not answering"), "{outcome}");
    assert!(!overlay.folder.join("copy").exists());
    assert!(matches!(
        linked_of(&check_without_layering(&f, &row)).kept_by,
        KeptBy::CopyOffered(_)
    ));
}

// --- the shared running-emulator protection, and the player's removals --------

use archivefs_core::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};

/// The process scan's answer when DOSBox is closed.
struct DosBoxClosed;
impl QuiescenceProvider for DosBoxClosed {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        assert_eq!(binding.emulator, "DOSBox");
        EmulatorQuiescence::Closed
    }
    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        _: &archivefs_core::memory_card_inventory::restore_guard::CardWriteLease,
    ) -> EmulatorQuiescence {
        self.observe(binding)
    }
}

/// The process scan's answer `0`.
struct DosBoxIs(EmulatorQuiescence);
impl QuiescenceProvider for DosBoxIs {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &archivefs_core::memory_card_inventory::restore_guard::CardWriteLease,
    ) -> EmulatorQuiescence {
        self.0
    }
}

#[test]
fn reset_use_again_and_removal_are_refused_unless_dosbox_is_known_to_be_closed() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let row = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let check = check_without_layering(&f, &row);
    let overlay = linked_of(&check).changes.clone().unwrap();
    std::fs::write(overlay.mount.upper.join("SAVE.DAT"), "level 3").unwrap();
    let check = check_without_layering(&f, &row);
    // Refused outright: its saves are in a layer this "computer" cannot mount.
    assert!(matches!(check, DosBoxCheck::Refused(_)));

    for (answer, words) in [
        (EmulatorQuiescence::Running, "emulator is running"),
        (EmulatorQuiescence::Unknown, "cannot tell whether"),
    ] {
        let refused = overlay.reset_when_closed(&DosBoxIs(answer)).unwrap_err();
        assert!(refused.contains(words), "{refused}");
        assert!(refused.contains("Nothing was changed"), "{refused}");
        let on_page = LinkedReady {
            game: archivefs_core::launch::locate_linked_dosbox_game(&row)
                .unwrap()
                .unwrap(),
            changes: Some(overlay.clone()),
            replaced: None,
            kept_by: KeptBy::Layer,
            sizes: Vec::new(),
            unfinished: Vec::new(),
            removals: Vec::new(),
            interrupted: None,
        };
        let note = reset_linked_changes(&on_page, &DosBoxIs(answer));
        if answer == EmulatorQuiescence::Unknown {
            assert_eq!(note, CANNOT_TELL_RESET);
        } else {
            assert!(note.contains("emulator is running"), "{note}");
        }
        assert_eq!(
            std::fs::read_to_string(overlay.mount.upper.join("SAVE.DAT")).unwrap(),
            "level 3"
        );
        assert!(overlay.earlier().is_empty());
    }
    // Closed: Reset works, and so does the rest.
    let aside = overlay.reset_when_closed(&DosBoxClosed).unwrap().unwrap();
    for answer in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        assert!(
            overlay
                .use_again_when_closed(&aside, &DosBoxIs(answer))
                .is_err()
        );
        assert!(overlay.remove_earlier(&aside, &DosBoxIs(answer)).is_err());
        assert!(aside.join("SAVE.DAT").exists());
    }
    // The Keep tick refuses removal, with the reason.
    overlay.set_kept_by_player(&aside, true).unwrap();
    let refused = overlay.remove_earlier(&aside, &DosBoxClosed).unwrap_err();
    assert!(refused.contains("Untick Keep"), "{refused}");
    assert!(aside.join("SAVE.DAT").exists());
    overlay.set_kept_by_player(&aside, false).unwrap();
    // The player's confirmed removal: gone, its bytes reported, one line in
    // the journal, nothing else touched.
    assert_eq!(overlay.remove_earlier(&aside, &DosBoxClosed).unwrap(), 7);
    assert!(!aside.exists());
    assert!(overlay.earlier().is_empty());
    let journal = std::fs::read_to_string(overlay.folder.join("journal.log")).unwrap();
    assert!(
        journal.contains("removed by the player: earlier saved disk"),
        "{journal}"
    );
}

#[test]
fn an_unfinished_copy_is_listed_with_its_size_and_removed_only_when_asked() {
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let row = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let before = listing(&real);
    let overlay = linked_of(&check_without_layering(&f, &row))
        .changes
        .clone()
        .unwrap();
    // Left by an EmuWiz that is gone (no such process), and one this EmuWiz
    // would be making now if its process id were alive elsewhere.
    let abandoned = overlay.folder.join("copy.partial-4194304999-1700000000");
    std::fs::create_dir(&abandoned).unwrap();
    std::fs::write(abandoned.join("GAME.EXE"), [0u8; 1234]).unwrap();
    let running = overlay.folder.join("copy.partial-1-1700000000");
    std::fs::create_dir(&running).unwrap();

    // Checking again lists it with its size and removes nothing.
    let check = check_without_layering(&f, &row);
    let linked = linked_of(&check);
    assert_eq!(
        linked.unfinished,
        vec![(abandoned.clone(), Counted::exact(1234))]
    );
    assert!(abandoned.exists());
    // A copy another live process is making is neither listed nor removable.
    assert!(overlay.remove_unfinished(&running).is_err());
    assert!(running.exists());
    // Anything else in the folder is not an unfinished copy.
    assert!(overlay.remove_unfinished(&overlay.mount.upper).is_err());

    assert_eq!(overlay.remove_unfinished(&abandoned).unwrap(), 1234);
    assert!(!abandoned.exists());
    assert!(
        linked_of(&check_without_layering(&f, &row))
            .unfinished
            .is_empty()
    );
    assert_eq!(listing(&real), before);
}

#[test]
fn the_removal_questions_name_the_game_what_goes_and_what_stays() {
    let row = super::super::kept_disk::EarlierRow {
        path: PathBuf::from("/x"),
        unix_seconds: 0,
        why: "set aside by Reset",
        kept_by_player: false,
        bytes: Some(Counted::exact(1_200_000_000)),
        locked: None,
    };
    let (title, body) = super::super::kept_disk::remove_earlier_question("Keen", &row, false);
    assert_eq!(title, "Remove this earlier saved disk of Keen?");
    assert!(
        body.contains("(1.2 GB) and the progress on it will be removed permanently."),
        "{body}"
    );
    let (_, only) = super::super::kept_disk::remove_earlier_question("Keen", &row, true);
    assert!(
        only.ends_with("It is the only earlier saved disk for this game."),
        "{only}"
    );
    assert!(body.contains("This cannot be undone."), "{body}");
    assert!(
        body.ends_with("The original game and your current saved disk are not affected."),
        "{body}"
    );
    // What could not be counted whole is not given as the exact size.
    let partly = super::super::kept_disk::EarlierRow {
        bytes: Some(Counted {
            bytes: 1_200_000_000,
            whole: false,
        }),
        ..row
    };
    let (_, body) = super::super::kept_disk::remove_earlier_question("Keen", &partly, false);
    assert!(body.contains("(at least 1.2 GB)"), "{body}");
    let (title, body) =
        super::super::kept_disk::remove_unfinished_question("Keen", Counted::exact(2_720));
    assert_eq!(title, "Remove the unfinished copy of Keen?");
    assert!(
        body.starts_with("An unfinished copy of this game (2.7 KB)"),
        "{body}"
    );
    assert!(body.contains("It holds no progress"), "{body}");
    assert!(body.contains("Removing it cannot be undone."), "{body}");
}

// --- the same actions, carried out on a worker -------------------------------

/// Every text the DOSBox card shows in one frame.
fn card_texts(ctx: &egui::Context, state: &mut StandaloneLaunchState) -> String {
    fn collect(shape: &egui::Shape, into: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                into.push_str(text.galley.text());
                into.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, into)),
            _ => {}
        }
    }
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show(ui, &dos(), state));
    });
    let mut texts = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut texts);
    }
    texts
}

#[test]
fn while_kept_changes_are_moved_the_game_is_neither_checked_nor_offered() {
    let f = fixture(CLEAN);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.dosbox.focus(Some(&f.game));
    let (release, wait) = mpsc::channel::<()>();
    let window = std::thread::current().id();
    state.dosbox.kept_job = Some(kept_changes::KeptJob::run(
        &ctx,
        f.game.clone(),
        "Moving this game's changes aside…",
        move || {
            assert_ne!(std::thread::current().id(), window);
            let _ = wait.recv();
            "Moved.".into()
        },
    ));
    // The window goes on drawing, says what is happening, and starts no
    // check, so there is nothing to approve or to play.
    let texts = card_texts(&ctx, &mut state);
    assert!(
        texts.contains("Moving this game's changes aside"),
        "{texts}"
    );
    assert!(state.dosbox.key.is_none() && state.dosbox.job.is_none());
    assert!(state.dosbox.request().is_none());

    // Another game can be looked at meanwhile; the work goes on, and is
    // still there when this game is shown again.
    let other = f.game.with_file_name("Another game");
    std::fs::create_dir(&other).unwrap();
    state.dosbox.focus(Some(&other));
    let texts = card_texts(&ctx, &mut state);
    assert!(!texts.contains("Moving this game's changes"), "{texts}");
    assert!(state.dosbox.key.is_some());
    state.dosbox.focus(Some(&f.game));
    let texts = card_texts(&ctx, &mut state);
    assert!(
        texts.contains("Moving this game's changes aside"),
        "{texts}"
    );
    assert!(state.dosbox.key.is_none());

    // Done: what happened is kept for the card and the game is checked anew.
    release.send(()).unwrap();
    for _ in 0..2000 {
        card_texts(&ctx, &mut state);
        if state.dosbox.kept_job.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(state.dosbox.kept_job.is_none(), "the work did not end");
    assert_eq!(state.dosbox.reset_note.as_deref(), Some("Moved."));
    assert!(state.dosbox.key.is_some());
}

#[test]
fn every_kept_action_says_what_happened_and_refuses_while_dosbox_may_be_running() {
    use kept_changes::{KeptAction, carry_out};
    let f = fixture(CLEAN);
    let real = f.game.canonicalize().unwrap();
    let aliases = tempfile::tempdir().unwrap();
    let row = aliases.path().join("Game One (link)");
    std::os::unix::fs::symlink(&real, &row).unwrap();
    let before = listing(&real);
    let linked = linked_of(&check_without_layering(&f, &row)).clone();
    let overlay = linked.changes.clone().unwrap();
    let save = overlay.mount.upper.join("SAVE.DAT");
    std::fs::write(&save, "level 3").unwrap();

    let running = DosBoxIs(EmulatorQuiescence::Running);
    let said = carry_out(&linked, &KeptAction::Reset, &running);
    assert!(said.contains("Nothing was deleted"), "{said}");
    assert_eq!(std::fs::read_to_string(&save).unwrap(), "level 3");

    let said = carry_out(&linked, &KeptAction::Reset, &DosBoxClosed);
    assert!(said.contains("moved aside, not deleted"), "{said}");
    let aside = overlay.earlier()[0].path.clone();

    for action in [
        KeptAction::UseAgain(aside.clone()),
        KeptAction::RemoveEarlier(aside.clone()),
    ] {
        let said = carry_out(&linked, &action, &running);
        assert!(said.starts_with("That could not be done"), "{said}");
        assert!(aside.join("SAVE.DAT").exists());
    }
    let said = carry_out(
        &linked,
        &KeptAction::Tick(aside.clone(), true),
        &DosBoxClosed,
    );
    assert_eq!(said, "Noted.");
    let said = carry_out(
        &linked,
        &KeptAction::RemoveEarlier(aside.clone()),
        &DosBoxClosed,
    );
    assert!(said.contains("Untick Keep"), "{said}");
    carry_out(
        &linked,
        &KeptAction::Tick(aside.clone(), false),
        &DosBoxClosed,
    );

    let said = carry_out(&linked, &KeptAction::UseAgain(aside), &DosBoxClosed);
    assert!(said.contains("in use again"), "{said}");
    assert_eq!(std::fs::read_to_string(&save).unwrap(), "level 3");
    assert_eq!(listing(&real), before);
}

/// A game linked into the library under two names, with something saved.
fn two_rows(f: &Fixture, aliases: &TempDir) -> (PathBuf, PathBuf, PathBuf) {
    let real = f.game.canonicalize().unwrap();
    let rows = ["Game One (link)", "Game One (second link)"].map(|name| {
        let row = aliases.path().join(name);
        std::os::unix::fs::symlink(&real, &row).unwrap();
        row
    });
    let overlay = linked_of(&check_without_layering(f, &rows[0]))
        .changes
        .clone()
        .unwrap();
    std::fs::write(overlay.mount.upper.join("SAVE.DAT"), "level 3").unwrap();
    let [first, second] = rows;
    (first, second, overlay.folder)
}

/// Draws until the action under way has ended.
fn draw_until_done(ctx: &egui::Context, state: &mut StandaloneLaunchState) -> String {
    let mut texts = String::new();
    for _ in 0..2000 {
        texts = card_texts(ctx, state);
        if state.dosbox.kept_job.is_none() {
            return texts;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the work did not end: {texts}");
}

#[test]
fn an_action_that_ends_while_another_game_is_shown_is_told_when_its_game_is_shown() {
    let f = fixture(CLEAN);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    let other = f.game.with_file_name("Another game");
    std::fs::create_dir(&other).unwrap();
    state.dosbox.kept_job = Some(kept_changes::KeptJob::run(
        &ctx,
        f.game.clone(),
        "Moving…",
        || "Moved aside, not deleted.".into(),
    ));
    state.dosbox.focus(Some(&other));
    let texts = draw_until_done(&ctx, &mut state);
    assert!(!texts.contains("Moved aside"), "{texts}");
    // Yet another visit elsewhere does not lose it.
    state.dosbox.focus(None);
    state.dosbox.focus(Some(&other));
    assert!(!card_texts(&ctx, &mut state).contains("Moved aside"));

    state.dosbox.focus(Some(&f.game));
    let texts = card_texts(&ctx, &mut state);
    assert!(texts.contains("Moved aside, not deleted."), "{texts}");
    // Also when the check that follows is refused.
    state.dosbox.job = None;
    state.dosbox.result = Some(refused("DOSBox is not installed."));
    let texts = card_texts(&ctx, &mut state);
    assert!(texts.contains("DOSBox is not installed."), "{texts}");
    assert!(texts.contains("Moved aside, not deleted."), "{texts}");
}

/// What happened to one game is not lost when something is done for another
/// before the first is shown again.
#[test]
fn what_happened_to_two_games_is_told_for_each() {
    let f = fixture(CLEAN);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    let second = f.game.with_file_name("Second game");
    let third = f.game.with_file_name("Third game");
    for folder in [&second, &third] {
        std::fs::create_dir(folder).unwrap();
    }
    state.dosbox.focus(Some(&third));
    for (game, said) in [(&f.game, "The first one."), (&second, "The second one.")] {
        state.dosbox.kept_job = Some(kept_changes::KeptJob::run(
            &ctx,
            game.clone(),
            "Moving…",
            move || said.into(),
        ));
        let texts = draw_until_done(&ctx, &mut state);
        assert!(!texts.contains(said), "{texts}");
    }
    state.dosbox.focus(Some(&f.game));
    let texts = card_texts(&ctx, &mut state);
    assert!(texts.contains("The first one."), "{texts}");
    assert!(!texts.contains("The second one."), "{texts}");
    state.dosbox.focus(Some(&second));
    let texts = card_texts(&ctx, &mut state);
    assert!(texts.contains("The second one."), "{texts}");
    assert!(!texts.contains("The first one."), "{texts}");
}

/// A worker that breaks off says so, and linked games can be started again.
#[test]
fn a_worker_that_breaks_off_does_not_hold_linked_games_back_for_good() {
    let f = fixture(CLEAN);
    let aliases = tempfile::tempdir().unwrap();
    let (row, _, _) = two_rows(&f, &aliases);
    let real_game = f.game.canonicalize().unwrap();
    let overlays = overlays(&f);
    let real = archivefs_core::launch::dosbox_overlay::RealFolder::inspect(&real_game).unwrap();
    let DosBoxCheck::Ready(mut ready) = check_dosbox_game_in(
        &real_game,
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
        Ok(overlays.clone()),
    ) else {
        panic!("the game was refused");
    };
    ready.linked = Some(LinkedReady {
        game: archivefs_core::launch::locate_linked_dosbox_game(&row)
            .unwrap()
            .unwrap(),
        changes: overlays.existing(&row, &real, "other"),
        replaced: None,
        kept_by: KeptBy::Layer,
        sizes: Vec::new(),
        unfinished: Vec::new(),
        removals: Vec::new(),
        interrupted: None,
    });
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.dosbox.focus(Some(&row));
    let shown = |state: &mut StandaloneLaunchState| {
        state.dosbox.key = Some((row.clone(), dos()));
        state.dosbox.job = None;
        state.dosbox.result = Some(DosBoxCheck::Ready(ready.clone()));
        assert!(state.dosbox.approve());
    };
    state.dosbox.kept_job = Some(kept_changes::KeptJob::run(
        &ctx,
        row.clone(),
        "Moving…",
        || panic!("the worker breaks off (this is the test)"),
    ));
    shown(&mut state);
    assert!(state.dosbox.request().is_none());
    // The link goes, so that the check of the real computer ends at once.
    std::fs::remove_file(&row).unwrap();
    let texts = draw_until_done(&ctx, &mut state);
    assert!(texts.contains("stopped unexpectedly"), "{texts}");
    shown(&mut state);
    assert!(state.dosbox.request().is_some());
}

#[test]
fn two_rows_of_one_folder_both_wait_while_its_changes_are_moved() {
    let f = fixture(CLEAN);
    let aliases = tempfile::tempdir().unwrap();
    let (first, second, folder) = two_rows(&f, &aliases);
    let overlays = overlays(&f);
    let real = archivefs_core::launch::dosbox_overlay::RealFolder::inspect(
        &f.game.canonicalize().unwrap(),
    )
    .unwrap();
    // The premise: the second row leads to the same kept changes.
    assert_eq!(
        overlays.existing(&second, &real, "other").unwrap().folder,
        folder
    );
    let DosBoxCheck::Ready(mut ready) = check_dosbox_game_in(
        &f.game.canonicalize().unwrap(),
        &dos(),
        binding(&f),
        DosBoxHostAccess::none(),
        &f.bwrap_ok,
        Ok(overlays.clone()),
    ) else {
        panic!("the game was refused");
    };
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.dosbox.focus(Some(&second));
    let show_second = |state: &mut StandaloneLaunchState, ready: &DosBoxReady| {
        state.dosbox.key = Some((second.clone(), dos()));
        state.dosbox.job = None;
        state.dosbox.result = Some(DosBoxCheck::Ready(Box::new(ready.clone())));
        assert!(state.dosbox.approve());
    };
    let (release, wait) = mpsc::channel::<()>();
    let start = |state: &mut StandaloneLaunchState| {
        state.dosbox.kept_job = Some(kept_changes::KeptJob::run(
            &ctx,
            first.clone(),
            "Moving…",
            move || {
                let _ = wait.recv();
                "Moved.".into()
            },
        ));
    };
    start(&mut state);
    // A game that is not linked keeps nothing there and is not held up.
    show_second(&mut state, &ready);
    assert!(state.dosbox.request().is_some());

    ready.linked = Some(LinkedReady {
        game: archivefs_core::launch::locate_linked_dosbox_game(&second)
            .unwrap()
            .unwrap(),
        changes: overlays.existing(&second, &real, "other"),
        replaced: None,
        kept_by: KeptBy::Layer,
        sizes: Vec::new(),
        unfinished: Vec::new(),
        removals: Vec::new(),
        interrupted: None,
    });
    show_second(&mut state, &ready);
    assert!(state.dosbox.request().is_none());
    let texts = card_texts(&ctx, &mut state);
    assert!(texts.contains(WAITS_FOR_KEPT_CHANGES), "{texts}");
    assert!(!texts.contains("User-approved"), "{texts}");

    // Afterwards this row is checked again: its answer is out of date. The
    // link goes first, so that this check, which looks at the real computer,
    // ends at once.
    std::fs::remove_file(&second).unwrap();
    release.send(()).unwrap();
    draw_until_done(&ctx, &mut state);
    assert!(state.dosbox.approval.is_none());
}

#[test]
fn a_removal_that_was_cut_off_is_listed_and_finished_only_when_asked() {
    use kept_changes::{KeptAction, carry_out};
    let f = fixture(CLEAN);
    let aliases = tempfile::tempdir().unwrap();
    let (row, _, folder) = two_rows(&f, &aliases);
    let left = folder.join(".upper.reset-1700000000.removing");
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join("SAVE.DAT"), [0u8; 1234]).unwrap();
    // The saved changes make a computer without layering refuse the game;
    // move them aside so that the page is shown.
    let overlay = overlays(&f)
        .existing(
            &row,
            &archivefs_core::launch::dosbox_overlay::RealFolder::inspect(
                &f.game.canonicalize().unwrap(),
            )
            .unwrap(),
            "",
        )
        .unwrap();
    overlay.reset().unwrap();

    let linked = linked_of(&check_without_layering(&f, &row)).clone();
    assert_eq!(linked.removals, vec![(left.clone(), 1234)]);
    assert!(left.exists());
    let (title, body) = super::super::kept_disk::finish_removal_question("Game One", &left, 1234);
    assert!(title.contains("Game One"));
    assert!(body.contains("cannot be undone") && body.contains("did not finish"));

    let said = carry_out(
        &linked,
        &KeptAction::FinishRemoval(left.clone()),
        &DosBoxClosed,
    );
    assert!(said.starts_with("Removed."), "{said}");
    assert!(!left.exists());
    assert_eq!(overlay.earlier().len(), 1);
}

#[test]
fn a_removal_that_stops_halfway_never_says_that_nothing_was_deleted() {
    use kept_changes::{KeptAction, carry_out};
    use std::os::unix::fs::PermissionsExt;
    let f = fixture(CLEAN);
    let aliases = tempfile::tempdir().unwrap();
    let (row, _, folder) = two_rows(&f, &aliases);
    let real = archivefs_core::launch::dosbox_overlay::RealFolder::inspect(
        &f.game.canonicalize().unwrap(),
    )
    .unwrap();
    let overlay = overlays(&f).existing(&row, &real, "").unwrap();
    let locked = overlay.mount.upper.join("LOCKED");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("A.DAT"), "1234").unwrap();
    let aside = overlay.reset().unwrap().unwrap();
    let linked = linked_of(&check_without_layering(&f, &row)).clone();
    let locked = aside.join("LOCKED");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Root may delete it all the same; then there is nothing to stop at.
    let as_root = std::fs::write(locked.join("probe"), "").is_ok();

    let said = carry_out(&linked, &KeptAction::RemoveEarlier(aside), &DosBoxClosed);
    if as_root {
        assert!(said.starts_with("Removed."), "{said}");
        return;
    }
    let left = overlay.unfinished_removals();
    assert_eq!(left.len(), 1, "{said}");
    std::fs::set_permissions(
        left[0].join("LOCKED"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert!(!said.contains("Nothing was deleted"), "{said}");
    assert!(said.contains("did not finish"), "{said}");
    assert!(said.contains(&left[0].display().to_string()), "{said}");
    assert!(left[0].starts_with(&folder));
    // The locked file, and the save when it was not reached before.
    assert!([4, 11].contains(&overlay.finish_removal(&left[0]).unwrap()));
    assert!(!left[0].exists());
}

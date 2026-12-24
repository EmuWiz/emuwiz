//! Guided library repair driven through Blue's controller on real
//! interrupted writes: a writer process killed mid-transaction.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::*;

const GAMES: i64 = 300;
const CHILD_DB: &str = "EMUWIZ_TEST_REPAIR_WRITER_DB";
const CHILD_MARKER: &str = "EMUWIZ_TEST_REPAIR_WRITER_MARKER";

fn journal_of(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push("-journal");
    PathBuf::from(name)
}

/// A current library with `GAMES` games, all committed.
fn library_with_games(dir: &Path) -> PathBuf {
    let database = dir.join("library.sqlite3");
    drop(archivefs_core::Database::open_or_create(&database).unwrap());
    let mut connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute(
            "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,x'2f726f6d73','now','now')",
            [],
        )
        .unwrap();
    let tx = connection.transaction().unwrap();
    for id in 1..=GAMES {
        let name = format!("game-{id:04}-{}", "x".repeat(600));
        tx.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(?1,1,?2,?2,?2,'direct_game_image',?3,'committed','now','now','now','now')", rusqlite::params![id, format!("g{id}").as_bytes(), name]).unwrap();
    }
    tx.commit().unwrap();
    database
}

/// Child process: starts a large write on the library and waits, holding
/// it, until it is killed. Does nothing unless the parent test runs it.
#[test]
#[ignore = "child process of the library repair tests; does nothing on its own"]
fn hot_journal_writer_child() {
    let Some(database) = std::env::var_os(CHILD_DB) else {
        return;
    };
    let marker = std::env::var_os(CHILD_MARKER).unwrap();
    let connection = rusqlite::Connection::open(PathBuf::from(database)).unwrap();
    // A small page cache makes SQLite write into the library file before
    // the change commits, as a large scan does.
    connection
        .execute_batch(
            "PRAGMA cache_size=5; BEGIN;
             UPDATE archives SET normalized_name = 'never committed', display_name = hex(randomblob(300));",
        )
        .unwrap();
    fs::write(marker, b"write in progress").unwrap();
    loop {
        std::thread::park();
    }
}

/// Starts the writer child and returns once its change is in the library
/// file and its journal is live.
fn start_writer(database: &Path) -> Child {
    let marker = database.with_file_name("writer-ready");
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gui_v2::library_repair::tests::hot_journal_writer_child",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_DB, database)
        .env(CHILD_MARKER, &marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the writer child never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

/// The library as a forced exit mid-write leaves it.
fn killed_mid_write(dir: &Path) -> PathBuf {
    let database = library_with_games(dir);
    let mut writer = start_writer(&database);
    writer.kill().unwrap();
    writer.wait().unwrap();
    database
}

fn library_files(database: &Path) -> (Vec<u8>, Option<Vec<u8>>) {
    (
        fs::read(database).unwrap(),
        fs::read(journal_of(database)).ok(),
    )
}

fn committed_games(database: &Path) -> i64 {
    rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM archives WHERE normalized_name = 'committed'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn integrity(database: &Path) -> String {
    rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap()
}

/// Polls the controller until its worker has reported.
fn settle(repair: &mut LibraryRepair) -> Option<Finished> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut finished = None;
    loop {
        finished = repair.poll().or(finished);
        if !repair.working() {
            return finished;
        }
        assert!(
            Instant::now() < deadline,
            "the repair worker never reported"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_library_left_by_a_killed_writer_is_repaired_undone_and_repaired_again_in_blue() {
    let temp = tempfile::tempdir().unwrap();
    let database = library_with_games(temp.path());
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());

    // The writer is still running: nothing to repair, and who it is is said.
    let mut writer = start_writer(&database);
    let writer_pid = writer.id();
    // The marker only says the child started: wait until the writer's lock is
    // visible in /proc/locks, which is how the holder is identified.
    let deadline = Instant::now() + Duration::from_secs(30);
    while crate::library_busy::write_lock_holder(&database) != Some(writer_pid) {
        assert!(
            Instant::now() < deadline,
            "the writer's lock never became visible in /proc/locks"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let held = library_files(&database);
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(
        repair.phase(),
        &Phase::StillSaving(Some(Holder::AnotherEmuWiz(writer_pid)))
    );
    // A repair started anyway refuses before creating anything.
    let refused = run_repair(&database, &Offer::Repair, &|_| {}).unwrap_err();
    assert_eq!(refused.holder, Some(Holder::AnotherEmuWiz(writer_pid)));
    assert!(refused.unchanged);
    let (_, said) = words(&Phase::Stopped(refused)).unwrap();
    assert!(said.contains(&format!(
        "Another EmuWiz on this computer (process {writer_pid})"
    )));
    assert!(said.contains("Nothing was changed."));
    assert_eq!(library_files(&database), held);
    assert!(archivefs_core::journal_recoveries(&database).is_empty());
    assert!(
        !fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains("recovery"))
    );

    // A forced exit mid-write: Blue offers the repair.
    writer.kill().unwrap();
    writer.wait().unwrap();
    assert!(archivefs_core::Database::open_read_only(&database).is_err());
    let interrupted = library_files(&database);
    assert!(interrupted.1.is_some());
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(repair.phase(), &Phase::Needed(Offer::Repair));
    // The safety copy and the tried repair are there; the library is not
    // changed until the button is pressed.
    assert_eq!(library_files(&database), interrupted);
    assert_eq!(archivefs_core::journal_recoveries(&database).len(), 1);
    repair.repair();
    assert!(repair.working());
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    let Phase::Repaired(repaired) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    assert!(repaired.opens);
    assert!(repaired.receipt.journal_restored_content);
    assert_eq!(repaired.receipt.state, JournalRecoveryState::Applied);
    assert!(!journal_of(&database).exists());
    assert_eq!(committed_games(&database), GAMES);
    assert_eq!(integrity(&database), "ok");
    // The verified safety copy is the pair exactly as the forced exit left it.
    let original = repaired.receipt.recovery_dir.join("original");
    assert_eq!(
        fs::read(original.join("library.sqlite3")).unwrap(),
        interrupted.0
    );
    assert_eq!(
        Some(fs::read(original.join("library.sqlite3-journal")).unwrap()),
        interrupted.1
    );
    let (_, said) = words(repair.phase()).unwrap();
    assert!(said.contains("Your library opens again"), "{said}");
    assert!(said.contains(&repaired.receipt.recovery_dir.display().to_string()));
    // The repair report stays when the library then loads.
    repair.library_loaded();
    assert!(matches!(repair.phase(), Phase::Repaired(_)));

    // Undo: the library and journal come back byte for byte.
    repair.ask_undo();
    repair.confirm_undo();
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    assert_eq!(repair.phase(), &Phase::Idle);
    assert!(repair.notice().unwrap().contains("The repair was undone"));
    assert_eq!(library_files(&database), interrupted);
    assert!(archivefs_core::Database::open_read_only(&database).is_err());

    // Blue offers the repair again, and it works again.
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(repair.phase(), &Phase::Needed(Offer::Repair));
    assert!(repair.notice().is_some());
    repair.repair();
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    assert!(matches!(repair.phase(), Phase::Repaired(_)));
    assert_eq!(committed_games(&database), GAMES);
    assert_eq!(archivefs_core::journal_recoveries(&database).len(), 2);
}

#[test]
fn a_repair_that_fails_leaves_the_library_byte_for_byte_and_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("data");
    fs::create_dir(&folder).unwrap();
    let database = killed_mid_write(&folder);
    let before = library_files(&database);
    // No safety copy can be made beside the library.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let Phase::Stopped(failure) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    assert!(failure.unchanged);
    assert_eq!(failure.holder, None);
    assert_eq!(library_files(&database), before);
    let (heading, said) = words(repair.phase()).unwrap();
    assert_eq!(heading, STOPPED_HEADING);
    assert!(said.contains("your library is exactly as it was"), "{said}");
    // Try again, once the folder is writable, repairs it.
    assert!(repair.retry());
    assert_eq!(repair.phase(), &Phase::Idle);
    // The app's reload fails again and asks for a fresh check.
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    assert!(
        matches!(repair.phase(), Phase::Repaired(_)),
        "{:?}",
        repair.phase()
    );
    assert_eq!(committed_games(&database), GAMES);
}

#[test]
fn a_repair_is_refused_while_this_window_still_has_the_library_open() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let before = library_files(&database);
    let open_here = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let failure = run_repair(&database, &Offer::Repair, &|_| {}).unwrap_err();
    assert_eq!(failure.holder, Some(Holder::ThisWindow));
    assert!(failure.unchanged);
    assert_eq!(library_files(&database), before);
    assert!(archivefs_core::journal_recoveries(&database).is_empty());
    drop(open_here);
}

#[test]
fn a_repair_cut_off_during_its_last_step_is_finished_not_restarted() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let prepared = archivefs_core::prepare_journal_recovery(&database).unwrap();
    // As a kill after the apply had started leaves the receipt.
    let receipt = prepared.recovery_dir.join("receipt.json");
    let text = fs::read_to_string(&receipt).unwrap();
    fs::write(&receipt, text.replace("\"prepared\"", "\"applying\"")).unwrap();
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(
        repair.phase(),
        &Phase::Needed(Offer::FinishRepair(prepared.recovery_dir.clone()))
    );
    assert_eq!(words(repair.phase()).unwrap().0, FINISH_REPAIR_HEADING);
    repair.repair();
    settle(&mut repair);
    let Phase::Repaired(repaired) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    assert_eq!(repaired.receipt.recovery_dir, prepared.recovery_dir);
    assert_eq!(archivefs_core::journal_recoveries(&database).len(), 1);
    assert_eq!(committed_games(&database), GAMES);
}

/// Independent review of a419a93f (R1): the Undo offer stays on screen
/// after the repair, and a player who then scans, renames or corrects
/// something must not lose that to Undo. Undo is refused plainly and the
/// library is left exactly as it is.
#[test]
fn undo_after_the_library_changed_since_the_repair_is_refused_and_says_why() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    let Phase::Repaired(repaired) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    // Something is saved to the library after the repair.
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE archives SET display_name = 'renamed after repair' WHERE id = 1",
            [],
        )
        .unwrap();
    let changed = library_files(&database);

    repair.ask_undo();
    repair.confirm_undo();
    settle(&mut repair);
    let Phase::Stopped(failure) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    assert!(failure.changed_since_repair);
    assert!(failure.unchanged);
    let (heading, said) = words(repair.phase()).unwrap();
    assert_eq!(heading, UNDO_REFUSED_HEADING);
    assert!(
        said.contains("changed since the repair, so Undo would lose those changes"),
        "{said}"
    );
    assert!(said.contains("Nothing was changed"), "{said}");
    let kept = repaired.receipt.recovery_dir.display().to_string();
    assert!(said.contains(&kept), "{said}");
    // Its button closes the card: trying again would only be refused again.
    assert_eq!(stopped_action(&failure), Some((DONE, Choice::Dismiss)));
    assert!(repair.dismiss());
    assert_eq!(repair.phase(), &Phase::Idle);
    assert_eq!(library_files(&database), changed);
    assert_eq!(
        archivefs_core::read_journal_recovery_receipt(&repaired.receipt.recovery_dir)
            .unwrap()
            .state,
        JournalRecoveryState::Applied
    );
}

#[test]
fn an_inert_controller_never_looks_at_a_library() {
    let mut repair = LibraryRepair::default();
    repair.library_unavailable();
    assert!(!repair.working());
    assert_eq!(repair.phase(), &Phase::Idle);
    assert!(!repair.takes_over_failure());
}

#[test]
fn what_the_player_reads_never_names_the_journal_or_a_command() {
    let folder = PathBuf::from("/data/safety-copy");
    let failure = |holder, unchanged, next| Failure {
        holder,
        unchanged,
        folder: Some(folder.clone()),
        next,
        technical: "rollback journal".into(),
        ..Failure::default()
    };
    let phases = [
        Phase::Checking(false),
        Phase::Checking(true),
        Phase::Needed(Offer::Repair),
        Phase::Stopped(Failure {
            copy_failed: true,
            ..failure(None, true, None)
        }),
        Phase::Stopped(Failure {
            left_unfinished: Some(Box::new(LeftUnfinished {
                folders: vec![folder.clone()],
            })),
            ..failure(None, true, None)
        }),
        Phase::Needed(Offer::FinishRepair(folder.clone())),
        Phase::Needed(Offer::FinishUndo(folder.clone())),
        Phase::Working(Step::SafetyCopy),
        Phase::Working(Step::Undoing),
        Phase::Stopped(failure(None, true, None)),
        Phase::Stopped(failure(
            None,
            false,
            Some(Offer::FinishRepair(folder.clone())),
        )),
        Phase::Stopped(failure(Some(Holder::ThisWindow), true, None)),
        Phase::Stopped(failure(
            Some(Holder::OtherProgram {
                pid: 9,
                name: "sqlite3".into(),
            }),
            true,
            None,
        )),
    ];
    for phase in &phases {
        let (heading, text) = words(phase).unwrap();
        for said in [heading, text.as_str(), UNSEEN, CONFIRM_UNDO] {
            let lower = said.to_lowercase();
            assert!(!lower.contains("journal"), "{phase:?}: {said}");
            assert!(!lower.contains("emuwiz-cli"), "{phase:?}: {said}");
            // GAME ID review: the screen cannot know that nothing is lost,
            // and repair is never optional "tidying".
            assert!(!lower.contains("nothing is lost"), "{phase:?}: {said}");
            assert!(!lower.contains("tidied"), "{phase:?}: {said}");
            assert!(!lower.contains("unfinished change"), "{phase:?}: {said}");
        }
    }
    // An AppImage has no "EmuWiz folder": name the document so it can be searched.
    assert!(MANUAL.contains("(DATABASE_RECOVERY.md)"), "{MANUAL}");
    assert!(!MANUAL.contains("EmuWiz folder"), "{MANUAL}");
    assert!(words(&Phase::Idle).is_none());
    assert!(words(&Phase::StillSaving(None)).is_none());
}

#[test]
fn blue_shows_the_repair_in_place_of_the_load_failure_and_holds_loads_while_it_runs() {
    use super::super::Route;
    use super::super::tests::{fixture, frame, text};
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let error = archivefs_core::Database::open_read_only(&database)
        .err()
        .unwrap()
        .to_string();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library_repair = LibraryRepair::pinned(&context, database.clone());
    app.loaded = false;
    app.library_load_failed(&error);
    assert!(app.library_repair.working(), "the check runs on the worker");
    // One message: the general one about the load waits for the check, and
    // the line that says it is checking stays inside the window.
    let notice = || super::super::Notice {
        message: "Loading your library could not finish.".into(),
        done: false,
        technical: String::new(),
    };
    app.library_repair.keep_load_notice(notice());
    app.router.current = Route::Home;
    let output = frame(&context, &mut app, [1280.0, 720.0]);
    for said in [CHECKING, CHECKING_CUT_OFF] {
        let line = super::super::tests::text_bounds(&output, said);
        assert!(line.iter().all(|line| line.right() <= 1280.0), "{line:?}");
    }
    settle(&mut app.library_repair);
    app.poll_library_repair();
    assert!(app.notice.is_none());
    app.router.current = Route::BrowsePlay;
    let shown = text(&frame(&context, &mut app, [1280.0, 720.0]));
    let has = |needle: &str| shown.iter().any(|line| line.contains(needle));
    assert!(has(NEEDED_HEADING), "{shown:?}");
    assert!(has(REPAIR), "{shown:?}");
    assert!(!has("could not be loaded"), "{shown:?}");
    assert!(!has("emuwiz-cli"), "{shown:?}");

    assert!(has("Your games and saves are not affected."), "{shown:?}");
    // The same message where the player is, not only on the Library pages.
    app.router.current = Route::Home;
    let shown = text(&frame(&context, &mut app, [1280.0, 720.0]));
    let has = |needle: &str| shown.iter().any(|line| line.contains(needle));
    assert!(has(NEEDED_HEADING), "{shown:?}");
    assert!(has(REPAIR), "{shown:?}");
    app.router.current = Route::BrowsePlay;
    // One press: no further question.
    app.library_repair.repair();
    // No library load starts beside the repair.
    app.retry_library_load();
    assert!(app.load_job.is_none());
    assert_eq!(settle(&mut app.library_repair), Some(Finished::Reload));
    let shown = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        shown.iter().any(|line| line.contains(REPAIRED_HEADING)),
        "{shown:?}"
    );
    assert!(shown.iter().any(|line| line.contains(UNDO)), "{shown:?}");
    assert_eq!(committed_games(&database), GAMES);
}

/// On a small window a finished repair leaves the games in reach without
/// Done, also when the load after it failed; Home says that in one line.
#[test]
fn a_finished_repair_leaves_the_games_in_reach_on_a_small_window() {
    use super::super::Route;
    use super::super::library_failure::NOT_REFRESHED_ON_HOME;
    use super::super::tests::{fixture, frame, text_bounds};
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = true;
    app.library_repair = LibraryRepair::pinned(&context, database);
    app.library_repair.library_unavailable();
    settle(&mut app.library_repair);
    app.library_repair.repair();
    settle(&mut app.library_repair);
    let bottom = |output: &egui::FullOutput, said: &str| {
        let found = text_bounds(output, said);
        assert!(!found.is_empty(), "{said} is shown");
        found.iter().map(|line| line.bottom()).fold(0.0, f32::max)
    };
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1280.0, 720.0]);
    let output = frame(&context, &mut app, [1280.0, 720.0]);
    assert!(bottom(&output, UNDO) < 360.0, "the card is short");
    app.library_load_failed("database error: the disk could not be read");
    // With the last list still shown, and with none at all.
    for (loaded, on_home) in [
        (true, NOT_REFRESHED_ON_HOME),
        (false, "Your game library could not be loaded"),
    ] {
        app.loaded = loaded;
        app.router.current = Route::BrowsePlay;
        frame(&context, &mut app, [1280.0, 720.0]);
        let output = frame(&context, &mut app, [1280.0, 720.0]);
        assert!(bottom(&output, UNDO) < 360.0, "the card is short");
        assert!(bottom(&output, "Retry") < 660.0, "Retry is in view");
        app.router.current = Route::Home;
        frame(&context, &mut app, [1280.0, 720.0]);
        let output = frame(&context, &mut app, [1280.0, 720.0]);
        assert!(bottom(&output, on_home) < 660.0, "Home says it");
        assert!(bottom(&output, "Retry") < 660.0, "Retry is in view");
    }
}

/// The check runs at every start: the same library is not copied again.
#[test]
fn checking_again_at_the_next_start_makes_no_second_copy() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    for _ in 0..2 {
        let mut repair = LibraryRepair::pinned(&context, database.clone());
        repair.library_unavailable();
        settle(&mut repair);
        assert_eq!(repair.phase(), &Phase::Needed(Offer::Repair));
    }
    assert_eq!(archivefs_core::journal_recoveries(&database).len(), 1);
}

/// A repair that does not work on the copy is said plainly and not offered.
#[test]
fn a_repair_that_fails_on_the_copy_is_not_offered() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let mut bytes = fs::read(&database).unwrap();
    for byte in &mut bytes[4096..] {
        *byte = 0x5a;
    }
    fs::write(&database, bytes).unwrap();
    let journal = fs::read(journal_of(&database)).unwrap();
    fs::write(journal_of(&database), &journal[..512]).unwrap();
    let before = library_files(&database);
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    let Phase::Stopped(failure) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    assert!(failure.copy_failed);
    // Not offered by itself again, but the person can ask for another try.
    assert_eq!(
        stopped_action(&failure),
        Some((CHECK_AGAIN, Choice::CheckAgain))
    );
    assert!(repair.retry());
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(recovery_folders(temp.path()).len(), 1, "remembered");
    assert!(repair.check_again());
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(recovery_folders(temp.path()).len(), 2, "asked for");
    let (heading, said) = words(repair.phase()).unwrap();
    assert_eq!(heading, COPY_FAILED_HEADING);
    assert!(said.contains("nothing in it was changed"), "{said}");
    assert_eq!(library_files(&database), before);
}

/// Too little room is said with the numbers, and says what to do.
#[test]
fn too_little_room_for_the_safety_copy_is_said_plainly() {
    let failure = Failure {
        unchanged: true,
        technical: format!(
            "database error: {} 900 MiB free beside the library database and only 120 MiB is free. Nothing was changed.",
            archivefs_core::RECOVERY_NEEDS_ROOM
        )
        .into(),
        ..Failure::default()
    };
    assert_eq!(
        stopped_action(&failure),
        Some(("Try again", Choice::CheckAgain))
    );
    let (heading, said) = words(&Phase::Stopped(failure)).unwrap();
    assert_eq!(heading, NO_ROOM_HEADING);
    assert!(
        said.contains("needs about 900 MB, and 120 MB is free"),
        "{said}"
    );
    assert!(said.contains("Nothing was copied or changed"), "{said}");
}

fn recovery_folders(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().contains(".journal-recovery-"))
        .collect()
}

/// Another change to an existing library that is cut off by a kill.
fn cut_off_again(database: &Path) {
    // The first writer's sign that it had started.
    fs::remove_file(database.with_file_name("writer-ready")).unwrap();
    let mut writer = start_writer(database);
    writer.kill().unwrap();
    writer.wait().unwrap();
}

/// EmuWiz ended after the repair (or its undo) had done its work but before
/// that was written down. The library loads, and the note stays behind. A
/// later cut-off change is a new one: it gets its own check and repair.
#[test]
fn a_step_that_only_looks_unfinished_never_stands_in_for_a_later_cut_off_change() {
    for left_as in ["applying", "undoing"] {
        let temp = tempfile::tempdir().unwrap();
        let database = killed_mid_write(temp.path());
        let context = egui::Context::default();
        let mut repair = LibraryRepair::pinned(&context, database.clone());
        repair.library_unavailable();
        settle(&mut repair);
        repair.repair();
        settle(&mut repair);
        let Phase::Repaired(repaired) = repair.phase().clone() else {
            panic!("{:?}", repair.phase());
        };
        repair.dismiss();
        let note = repaired.receipt.recovery_dir.join("receipt.json");
        let text = fs::read_to_string(&note).unwrap();
        let changed = text.replace("\"applied\"", &format!("\"{left_as}\""));
        assert_ne!(text, changed);
        fs::write(&note, changed).unwrap();
        assert!(archivefs_core::Database::open_read_only(&database).is_ok());

        cut_off_again(&database);
        repair.library_unavailable();
        settle(&mut repair);
        assert_eq!(repair.phase(), &Phase::Needed(Offer::Repair), "{left_as}");
        repair.repair();
        assert_eq!(settle(&mut repair), Some(Finished::Reload));
        let Phase::Repaired(second) = repair.phase().clone() else {
            panic!("{left_as}: {:?}", repair.phase());
        };
        assert_ne!(second.receipt.recovery_dir, repaired.receipt.recovery_dir);
        assert_eq!(committed_games(&database), GAMES);
        repair.dismiss();
    }
}

/// EmuWiz was closed during the check, twice: it stops copying by itself,
/// says where the copies are, deletes none, and goes on when asked.
#[test]
fn closing_during_the_check_again_and_again_does_not_fill_the_drive() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let left: Vec<PathBuf> = (1..=2)
        .map(|n| {
            let folder = temp.path().join(format!(
                "library.sqlite3.journal-recovery-20261223T10000{n}Z-1"
            ));
            fs::create_dir_all(folder.join("original")).unwrap();
            fs::write(folder.join("original/library.sqlite3"), b"part").unwrap();
            folder
        })
        .collect();
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    for _ in 0..2 {
        repair.library_unavailable();
        settle(&mut repair);
        let Phase::Stopped(failure) = repair.phase().clone() else {
            panic!("{:?}", repair.phase());
        };
        assert_eq!(failure.left_unfinished.as_ref().unwrap().folders, left);
        assert_eq!(
            stopped_action(&failure),
            Some((CHECK_AGAIN, Choice::CheckAgain))
        );
        let (_, said) = words(repair.phase()).unwrap();
        assert!(said.contains("does not delete them"), "{said}");
        let details = technical_of(repair.phase()).unwrap();
        for folder in &left {
            let folder = folder.display().to_string();
            assert!(!said.contains(&folder), "{said}");
            assert!(details.contains(&folder), "{details}");
        }
        assert_eq!(recovery_folders(temp.path()).len(), 2);
        assert!(repair.retry());
    }
    assert!(repair.check_again());
    repair.library_unavailable();
    settle(&mut repair);
    assert_eq!(repair.phase(), &Phase::Needed(Offer::Repair));
    assert!(left.iter().all(|folder| folder.exists()));
}

/// The load after the repair looks for installed games by itself. What it
/// finds waits until the card is closed, so that Undo still works.
#[test]
fn nothing_is_saved_by_itself_while_the_repair_can_be_undone() {
    use archivefs_core::launch::installed_game::{
        InstalledFolderReport, InstalledGameIdentity, InstalledGameRecord, InstallerKind,
    };
    let root = PathBuf::from("/rpcs3/dev_hdd0/game");
    let found = || {
        Some(vec![InstalledFolderReport {
            install_root: root.clone(),
            listed: true,
            complete: true,
            records: vec![InstalledGameRecord {
                identity: InstalledGameIdentity {
                    installer: InstallerKind::Rpcs3,
                    platform: "PS3".into(),
                    stable_id: "NPEB00747".into(),
                },
                title: Some("A Game".into()),
                version: Some("01.00".into()),
                install_folder: root.join("NPEB00747"),
                startable: Ok(()),
            }],
            not_judged: Vec::new(),
        }])
    };
    let installed = |database: &Path| {
        archivefs_core::Database::open_read_only(database)
            .unwrap()
            .installed_game_rows()
            .unwrap()
            .len()
    };
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let interrupted = library_files(&database);
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    assert!(repair.holds_automatic_changes());
    let (_, said) = words(repair.phase()).unwrap();
    assert!(said.contains(UNTIL_DONE), "{said}");
    crate::gui_v2::installed_look::record_look(&database, found());
    assert_eq!(installed(&database), 0);
    repair.library_loaded();
    repair.ask_undo();
    repair.confirm_undo();
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    assert_eq!(library_files(&database), interrupted);
    assert!(!repair.holds_automatic_changes());

    // Repaired again and closed with Done: now it is saved.
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    assert!(repair.dismiss(), "the library is loaded again");
    crate::gui_v2::installed_look::record_look(&database, found());
    assert_eq!(installed(&database), 1);
}

/// An undo that stopped before it changed anything can be asked for again.
#[test]
fn try_again_after_a_stopped_undo_goes_back_to_the_repair() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    let open_here = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    open_here
        .query_row("SELECT COUNT(*) FROM archives", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    repair.ask_undo();
    repair.confirm_undo();
    settle(&mut repair);
    assert!(matches!(repair.phase(), Phase::Stopped(_)));
    assert!(repair.holds_automatic_changes());
    drop(open_here);
    assert!(!repair.retry(), "nothing to load again");
    assert!(matches!(repair.phase(), Phase::Repaired(_)));
    repair.ask_undo();
    repair.confirm_undo();
    assert_eq!(settle(&mut repair), Some(Finished::Reload));
    assert!(repair.notice().is_some());
}

/// Too little room to undo is not the message about repairing.
#[test]
fn too_little_room_to_undo_is_said_plainly() {
    let failure = Failure {
        unchanged: true,
        technical: format!(
            "database error: {} 900 MiB free beside the library database and only 120 MiB is free. Nothing was changed.",
            archivefs_core::UNDO_NEEDS_ROOM
        )
        .into(),
        ..Failure::default()
    };
    let (heading, said) = words(&Phase::Stopped(failure)).unwrap();
    assert_eq!(heading, NO_ROOM_TO_UNDO_HEADING);
    assert!(
        said.contains("needs about 900 MB, and 120 MB is free"),
        "{said}"
    );
}

/// While an undo is only half done, no message says the library works.
#[test]
fn a_half_undone_library_is_never_said_to_work() {
    let failure = |refusal: &str, half: bool| Failure {
        unchanged: !half,
        folder: Some("/library/repair".into()),
        next: half.then(|| Offer::FinishUndo("/library/repair".into())),
        technical: format!("{refusal} 900 MiB free and only 120 MiB is free.").into(),
        ..Failure::default()
    };
    for (refusal, expected) in [
        (archivefs_core::UNDO_NEEDS_ROOM, NO_ROOM_TO_UNDO_HEADING),
        (archivefs_core::UNDO_COPY_DAMAGED, COPY_DAMAGED_HEADING),
    ] {
        for half in [false, true] {
            let (heading, said) = words(&Phase::Stopped(failure(refusal, half))).unwrap();
            assert_eq!(heading, expected);
            assert_eq!(said.contains("repaired and works"), !half, "{said}");
            assert!(!said.contains("untouched"), "{said}");
        }
    }
}

/// When the check finds nothing to repair, the general message about the
/// load that failed is shown after all.
#[test]
fn a_failed_load_that_is_not_ours_keeps_its_message() {
    let temp = tempfile::tempdir().unwrap();
    let database = library_with_games(temp.path());
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.library_repair = LibraryRepair::pinned(&context, database);
    app.library_repair.library_unavailable();
    app.library_repair.keep_load_notice(super::super::Notice {
        message: "Loading your library could not finish.".into(),
        done: false,
        technical: String::new(),
    });
    settle(&mut app.library_repair);
    assert_eq!(app.library_repair.phase(), &Phase::Idle);
    app.poll_library_repair();
    assert!(app.notice.is_some());
}

/// The Undo question is shown with its own two buttons, without the report.
#[test]
fn the_undo_question_stands_alone() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database);
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    repair.ask_undo();
    let (heading, said) = words(repair.phase()).unwrap();
    assert_eq!(heading, CONFIRM_UNDO_HEADING);
    assert_eq!(said, CONFIRM_UNDO);
}

/// The load after the repair fails (a busy library, a read error): the card
/// with its Undo stays, and the failed load is said beside it.
#[test]
fn a_failed_load_after_the_repair_keeps_the_undo() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let interrupted = library_files(&database);
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.library_repair = LibraryRepair::pinned(&context, database.clone());
    app.library_repair.library_unavailable();
    settle(&mut app.library_repair);
    app.library_repair.repair();
    settle(&mut app.library_repair);
    for ask in [false, true] {
        if ask {
            app.library_repair.ask_undo();
        }
        app.library_load_failed("database error: the disk could not be read");
        assert!(!app.library_repair.working());
        assert!(app.library_repair.holds_automatic_changes());
        assert!(holds_automatic_changes_to(&database));
    }
    let output = context.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            app.show_library_failure(ui);
        });
    });
    let shown = format!("{:?}", output.shapes);
    assert!(shown.contains(CONFIRM_UNDO_HEADING));
    assert!(shown.contains("Retry"), "the failed load is not said");
    app.library_repair.confirm_undo();
    assert_eq!(settle(&mut app.library_repair), Some(Finished::Reload));
    assert_eq!(library_files(&database), interrupted);
}

/// The worker is gone without a word: nothing stays held back for it. Until
/// then the load's own save of renamed games waits too, or Undo would be
/// refused although nobody changed anything.
#[test]
fn a_repair_worker_that_vanished_holds_nothing_back() {
    let temp = tempfile::tempdir().unwrap();
    let database = killed_mid_write(temp.path());
    let context = egui::Context::default();
    let mut repair = LibraryRepair::pinned(&context, database.clone());
    repair.library_unavailable();
    settle(&mut repair);
    repair.repair();
    settle(&mut repair);
    assert!(holds_automatic_changes_to(&database));
    fs::create_dir(
        temp.path()
            .join(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
    )
    .unwrap();
    let save = || crate::gui_v2::collections::save_journalled_moves(&database);
    let repaired_files = library_files(&database);
    assert_eq!(save(), None);
    assert_eq!(library_files(&database), repaired_files);
    repair.ask_undo();
    let Phase::ConfirmUndo(repaired) = repair.phase().clone() else {
        panic!("{:?}", repair.phase());
    };
    repair.undoing = Some(repaired);
    repair.phase = Some(Phase::Working(Step::Undoing));
    let (gone, job) = mpsc::channel();
    drop(gone);
    repair.job = Some(job);
    repair.poll();
    assert!(matches!(repair.phase(), Phase::Stopped(_)));
    assert!(!holds_automatic_changes_to(&database));
    assert!(save().is_some());
}

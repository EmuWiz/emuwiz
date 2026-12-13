use super::*;
use crate::midlet::tests::{MANIFEST, jar};
use crate::palm_database::tests::database;
use std::cell::RefCell;

thread_local! {
    static SETUP: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Tests never read or write the real setup file.
pub(super) fn setup_path() -> Option<PathBuf> {
    Some(
        SETUP
            .with_borrow(Clone::clone)
            .unwrap_or_else(|| PathBuf::from("/nonexistent/emuwiz-test/pocket.json")),
    )
}

fn executable(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"#!/bin/false\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A folder to put on PATH whose `java` can open windows, or cannot.
fn java(root: &Path, windows: bool) -> PathBuf {
    let home = root.join("jvm");
    executable(&home.join("bin/java"));
    std::fs::create_dir_all(home.join("lib")).unwrap();
    if windows {
        std::fs::write(home.join("lib/libawt_xawt.so"), b"x").unwrap();
    }
    home.join("bin")
}

fn emulator_jar(path: &Path, main: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, jar(Some(&format!("Main-Class: {main}\r\n")))).unwrap();
}

const DESKTOP: &str = "org.recompile.freej2me.FreeJ2ME";

fn phone_installation(root: &Path) -> freej2me::Installation {
    let emulator = root.join("freej2me/freej2me_plus.jar");
    emulator_jar(&emulator, DESKTOP);
    freej2me::discover_in(None, [emulator].into_iter(), [java(root, true)].into_iter()).unwrap()
}

fn pumpkin(root: &Path) -> PathBuf {
    let folder = root.join("PumpkinOS");
    for part in ["bin/libpit.so", "bin/libos.so", "bin/libscriptlua.so"] {
        std::fs::create_dir_all(folder.join("bin")).unwrap();
        std::fs::write(folder.join(part), b"x").unwrap();
    }
    std::fs::create_dir_all(folder.join("vfs/app_install")).unwrap();
    std::fs::write(
        folder.join("vfs/app_install/BOOT.prc"),
        database("BOOT", b"libr", b"BOOT", b"1"),
    )
    .unwrap();
    executable(&folder.join("pumpkin"));
    folder.join("pumpkin")
}

fn arguments(command: &PreparedProcessCommand) -> Vec<String> {
    command
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_library_file_is_routed_by_its_own_kind_and_a_zip_by_the_recorded_system() {
    let route = |name: &str, recorded: Option<&str>| {
        PocketSystem::for_library_file(Path::new(name), recorded)
    };
    assert_eq!(route("/g/Snake.jar", None), Some(PocketSystem::Phone));
    assert_eq!(
        route("/g/Golf.PRC", Some("Palm OS")),
        Some(PocketSystem::Palm)
    );
    assert_eq!(
        route("/g/Snake.zip", Some("j2me")),
        Some(PocketSystem::Phone)
    );
    assert_eq!(route("/g/Golf.zip", Some("palm")), Some(PocketSystem::Palm));
    assert_eq!(route("/g/Snake.zip", None), None);
    assert_eq!(route("/g/Sonic.zip", Some("MegaDrive")), None);
    assert_eq!(route("/g/Sonic.md", Some("J2ME")), None);
}

#[test]
fn each_missing_piece_of_the_phone_setup_says_what_to_do_next() {
    let dir = tempfile::tempdir().unwrap();
    let emulator = dir.path().join("freej2me_plus.jar");
    let none = || std::iter::empty::<PathBuf>();

    let error = freej2me::discover_in(None, none(), none()).unwrap_err();
    assert!(error.contains("Java is not installed"), "{error}");
    assert!(error.contains("default-jre"), "{error}");

    let headless = tempfile::tempdir().unwrap();
    let path = java(headless.path(), false);
    let error = freej2me::discover_in(None, none(), [path].into_iter()).unwrap_err();
    assert!(error.contains("headless"), "{error}");

    let path = java(dir.path(), true);
    let error = freej2me::discover_in(None, none(), [path.clone()].into_iter()).unwrap_err();
    assert!(
        error.contains("https://github.com/TASEmulators/freej2me-plus/releases"),
        "{error}"
    );

    emulator_jar(&emulator, DESKTOP);
    freej2me::discover_in(None, [emulator].into_iter(), [path].into_iter()).unwrap();
}

#[test]
fn the_retroarch_part_and_unrelated_jars_are_refused_as_the_phone_emulator() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.jar");
    emulator_jar(&file, "org.recompile.freej2me.Libretro");
    let error = freej2me::check_emulator(&file).unwrap_err();
    assert!(error.contains("RetroArch"), "{error}");
    emulator_jar(&file, "com.example.Other");
    assert!(freej2me::check_emulator(&file).is_err());
    emulator_jar(&file, DESKTOP);
    freej2me::check_emulator(&file).unwrap();
}

#[test]
fn a_chosen_program_is_checked_kept_and_used() {
    let dir = tempfile::tempdir().unwrap();
    SETUP.set(Some(dir.path().join("config/pocket.json")));
    assert_eq!(selected_program(PocketSystem::Palm), None);
    let wrong = dir.path().join("other");
    executable(&wrong);
    let error = select_program(PocketSystem::Palm, &wrong).unwrap_err();
    assert!(error.contains("Nothing was changed"), "{error}");
    assert_eq!(selected_program(PocketSystem::Palm), None);

    let program = std::fs::canonicalize(pumpkin(dir.path())).unwrap();
    select_program(PocketSystem::Palm, &program).unwrap();
    assert_eq!(selected_program(PocketSystem::Palm), Some(program.clone()));
    assert_eq!(selected_program(PocketSystem::Phone), None);
    pumpkinos::discover_in(Some(program), std::iter::empty()).unwrap();
    SETUP.set(None);
}

#[test]
fn a_phone_game_runs_without_network_home_or_a_writable_game_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("My + Game.jar");
    std::fs::write(&source, jar(Some(MANIFEST))).unwrap();
    std::fs::write(source.with_extension("jad"), b"MIDlet-Name: Snake\n").unwrap();
    let before = std::fs::read(&source).unwrap();
    let game = freej2me::read_game(&source).unwrap();
    let data = dir.path().join("phone-games");
    let (session, run) =
        freej2me::prepare(&data, &phone_installation(dir.path()), &game, Some(1080)).unwrap();
    let command = sandboxed(&session, &run, &DosBoxHostAccess::none());
    assert_eq!(command.executable, Path::new(BWRAP_PATH));
    let arguments = arguments(&command);
    let line = arguments.join(" ");
    for wanted in ["--unshare-net", "--clearenv", "--lock-file /running.lock"] {
        assert!(line.contains(wanted), "{wanted}: {line}");
    }
    // Only the game's own data folder is writable.
    let writable: Vec<_> = arguments
        .windows(3)
        .filter(|three| three[0] == "--bind")
        .map(|three| (three[1].clone(), three[2].clone()))
        .collect();
    assert_eq!(
        writable,
        [(session.data().display().to_string(), "/data".to_string())]
    );
    // Arguments in the order FreeJ2ME-Plus reads them.
    assert!(
        line.ends_with("-jar /app/freej2me.jar file:///game/game.jar 0 240 320 2"),
        "{line}"
    );
    assert!(!line.contains("My + Game"), "{line}");
    assert!(session.game().join("game.jad").is_file());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[test]
fn the_screen_size_a_player_chose_for_a_phone_game_is_passed_back() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("game.jar");
    std::fs::write(&source, jar(Some(MANIFEST))).unwrap();
    let game = freej2me::read_game(&source).unwrap();
    let installation = phone_installation(dir.path());
    let data = dir.path().join("phone-games");
    let (session, _) = freej2me::prepare(&data, &installation, &game, None).unwrap();
    let root = session.root.clone();
    let config = session.data().join("config/Snake Deluxe");
    drop(session);
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("game.conf"),
        "scrheight:208\nscrwidth:176\nsound:on\n",
    )
    .unwrap();
    let (again, run) = freej2me::prepare(&data, &installation, &game, Some(1080)).unwrap();
    assert_eq!(again.root, root);
    let sizes: Vec<_> = run.arguments[6..].to_vec();
    assert_eq!(sizes, ["176", "208", "4"]);
}

#[test]
fn a_newer_version_keeps_its_folder_and_another_makers_game_gets_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let installation = phone_installation(dir.path());
    let root = |manifest: &str| {
        let source = dir.path().join("game.jar");
        std::fs::write(&source, jar(Some(manifest))).unwrap();
        let game = freej2me::read_game(&source).unwrap();
        let data = dir.path().join("phone-games");
        freej2me::prepare(&data, &installation, &game, None)
            .unwrap()
            .0
            .root
    };
    let first = root(MANIFEST);
    assert_eq!(root(&MANIFEST.replace("1.2", "1.3")), first);
    assert_ne!(root(&MANIFEST.replace("Example Games", "Other")), first);
}

#[test]
fn a_link_in_the_game_folder_is_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Golf.prc");
    std::fs::write(&source, database("Golf", b"appl", b"GOLF", b"1")).unwrap();
    let installation = pumpkinos::check_emulator(&pumpkin(dir.path())).unwrap();
    let program = pumpkinos::read_program(&source).unwrap();
    let data = dir.path().join("palm-games");
    let (session, _) = pumpkinos::prepare(&data, &installation, &program, &[], None).unwrap();
    // What a hostile program could leave behind for the next start.
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let vfs = session.data().join("vfs");
    std::fs::rename(&vfs, session.data().join("moved")).unwrap();
    drop(session);
    std::os::unix::fs::symlink(&outside, &vfs).unwrap();
    let error = pumpkinos::prepare(&data, &installation, &program, &[], None).unwrap_err();
    assert!(error.contains("is not a folder EmuWiz made"), "{error}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_palm_program_brings_its_own_data_and_libraries_only() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: Vec<u8>| std::fs::write(dir.path().join(name), bytes).unwrap();
    write("Golf.prc", database("Golf", b"appl", b"GOLF", b"1"));
    write("Golf-low.prc", database("Golf", b"appl", b"GOLF", b"2"));
    write("Levels.pdb", database("Levels", b"DATA", b"GOLF", b"3"));
    write("Math.prc", database("MathLib", b"libr", b"MthL", b"4"));
    write("Book.pdb", database("Book", b"TEXt", b"REAd", b"5"));
    write("protein.pdb", b"HEADER    OXYGEN".to_vec());
    let source = dir.path().join("Golf.prc");
    let program = pumpkinos::read_program(&source).unwrap();
    assert_eq!(program.summary().title, "Golf");
    assert!(
        program
            .summary()
            .details
            .contains(&"Data files that go with it: 2".to_string())
    );
    assert_eq!(pumpkinos::companions(&source, &program).len(), 2);

    let error = pumpkinos::read_program(&dir.path().join("Book.pdb")).unwrap_err();
    assert!(error.contains("no game found"), "{error}");
}

#[test]
fn a_second_start_never_installs_the_players_data_over_their_progress() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Golf.prc");
    std::fs::write(&source, database("Golf", b"appl", b"GOLF", b"1")).unwrap();
    std::fs::write(
        dir.path().join("Levels.pdb"),
        database("Levels", b"DATA", b"GOLF", b"3"),
    )
    .unwrap();
    let installation = pumpkinos::check_emulator(&pumpkin(dir.path())).unwrap();
    let data = dir.path().join("palm-games");
    let start = || {
        let program = pumpkinos::read_program(&source).unwrap();
        let companions = pumpkinos::companions(&source, &program);
        let (session, run) =
            pumpkinos::prepare(&data, &installation, &program, &companions, Some(1080)).unwrap();
        let inbox = session.data().join("vfs/app_install");
        let mut names = Vec::new();
        for entry in std::fs::read_dir(inbox).unwrap() {
            let path = entry.unwrap().path();
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
            // PumpkinOS consumes what it installs.
            std::fs::remove_file(path).unwrap();
        }
        names.sort();
        let command = sandboxed(&session, &run, &DosBoxHostAccess::none());
        assert!(arguments(&command).contains(&"--unshare-net".to_string()));
        names
    };
    let first = start();
    assert_eq!(first.len(), 3, "{first:?}");
    assert!(first[0].starts_with("data-"), "{first:?}");
    assert_eq!(first[1..], ["program.prc", "system-0.prc"]);
    assert_eq!(start(), [""; 0]);
    // A newer program replaces the program, and still not the data.
    std::fs::write(&source, database("Golf", b"appl", b"GOLF", b"new")).unwrap();
    assert_eq!(start(), ["program.prc"]);
    // A lost or damaged record is no reason to install the data again.
    let folder = std::fs::read_dir(&data).unwrap().next().unwrap().unwrap();
    let record = folder.path().join("record.json");
    let storage = folder.path().join("data/vfs/app_storage");
    std::fs::write(storage.join("Levels_4C6576656C73"), b"progress").unwrap();
    for damage in [Some("{\"data\": "), None] {
        match damage {
            Some(text) => std::fs::write(&record, text).unwrap(),
            None => std::fs::remove_file(&record).unwrap(),
        }
        assert_eq!(start(), ["program.prc", "system-0.prc"], "{damage:?}");
        assert_eq!(start(), [""; 0], "{damage:?}");
    }
}

#[test]
fn a_program_name_cannot_write_lua() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Evil.prc");
    std::fs::write(
        &source,
        database("x\"..os.exit()..\"\\", b"appl", b"EVIL", b"1"),
    )
    .unwrap();
    let installation = pumpkinos::check_emulator(&pumpkin(dir.path())).unwrap();
    let program = pumpkinos::read_program(&source).unwrap();
    let (session, _) = pumpkinos::prepare(
        &dir.path().join("palm-games"),
        &installation,
        &program,
        &[],
        None,
    )
    .unwrap();
    let script = std::fs::read_to_string(session.game().join("start.lua")).unwrap();
    assert!(
        script.contains(r#"launcher = "x\034\046\046os\046exit\040\041\046\046\034\092\000""#),
        "{script}"
    );
}

#[test]
fn a_program_named_with_digits_is_started_and_not_the_home_screen() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("2048.prc");
    std::fs::write(&source, database("2048", b"appl", b"2048", b"1")).unwrap();
    let installation = pumpkinos::check_emulator(&pumpkin(dir.path())).unwrap();
    let program = pumpkinos::read_program(&source).unwrap();
    let (session, _) = pumpkinos::prepare(
        &dir.path().join("palm-games"),
        &installation,
        &program,
        &[],
        None,
    )
    .unwrap();
    let script = std::fs::read_to_string(session.game().join("start.lua")).unwrap();
    assert!(script.contains(r#"launcher = "2048\000""#), "{script}");
}

#[test]
fn a_zip_with_one_game_works_and_two_games_are_never_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("game.zip");
    let write = |members: &[(&str, Vec<u8>)]| {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        for (name, bytes) in members {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };
    write(&[
        ("readme.txt", b"hello".to_vec()),
        ("Snake.jad", b"MIDlet-Name: Snake\n".to_vec()),
        ("Snake.jar", jar(Some(MANIFEST))),
    ]);
    let game = freej2me::read_game(&zip).unwrap();
    assert_eq!(game.summary().title, "Snake Deluxe");
    write(&[
        ("A.jar", jar(Some(MANIFEST))),
        ("B.jar", jar(Some(MANIFEST))),
    ]);
    assert!(
        freej2me::read_game(&zip)
            .unwrap_err()
            .contains("more than one")
    );

    let golf = database("Golf", b"appl", b"GOLF", b"1");
    let levels = database("Levels", b"DATA", b"GOLF", b"3");
    write(&[("Golf.prc", golf.clone()), ("Levels.pdb", levels.clone())]);
    let program = pumpkinos::read_program(&zip).unwrap();
    assert_eq!(pumpkinos::companions(&zip, &program).len(), 1);
    write(&[("Levels.pdb", levels)]);
    assert!(
        pumpkinos::read_program(&zip)
            .unwrap_err()
            .contains("no game found")
    );
    write(&[("A.prc", golf.clone()), ("B.prc", golf)]);
    assert!(pumpkinos::read_program(&zip).is_err());
}

#[test]
fn a_game_that_changed_after_the_check_is_refused() {
    assert!(same_game("a", "a").is_ok());
    assert!(same_game("a", "b").unwrap_err().contains("changed"));
}

#[test]
fn a_running_game_is_not_started_twice() {
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let open = || Session::open(&dir.path().join("games"), "Golf", &["x"]);
    let session = open().unwrap();
    // A second EmuWiz is refused before it can prepare anything.
    assert!(open().unwrap_err().contains("already starting or running"));
    let file = std::fs::File::open(session.lock()).unwrap();
    drop(session);
    // The EmuWiz that started it is gone; the sandbox still holds its lock.
    // SAFETY: the child only locks, waits for its parent's pipe and exits.
    let mut pipe = [0; 2];
    let mut ready = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe {
            let mut lock: libc::flock = std::mem::zeroed();
            lock.l_type = libc::F_RDLCK as libc::c_short;
            libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock);
            libc::write(ready[1], b"x".as_ptr().cast(), 1);
            let mut byte = 0u8;
            libc::read(pipe[0], (&raw mut byte).cast(), 1);
            libc::_exit(0);
        }
    }
    let mut byte = 0u8;
    unsafe { libc::read(ready[0], (&raw mut byte).cast(), 1) };
    let refused = open();
    unsafe {
        libc::write(pipe[1], b"x".as_ptr().cast(), 1);
        libc::waitpid(child, std::ptr::null_mut(), 0);
        for fd in pipe.into_iter().chain(ready) {
            libc::close(fd);
        }
    }
    assert!(refused.unwrap_err().contains("already starting or running"));
    open().unwrap();
}

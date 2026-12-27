use super::*;
use std::io::Write as _;

/// A trimmed single-sided 80-track disc: `!BOOT` plus one BASIC program.
pub(crate) fn disc(files: &[(&str, char, u16)], option: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; SECTOR * (2 + files.len())];
    bytes[..8].copy_from_slice(b"TESTDISC");
    bytes[0x105] = (files.len() * 8) as u8;
    bytes[0x106] = option << 4 | 3;
    bytes[0x107] = 0x20;
    for (index, (name, directory, execution)) in files.iter().enumerate() {
        let at = 8 + index * 8;
        bytes[at..at + 7].fill(b' ');
        bytes[at..at + name.len()].copy_from_slice(name.as_bytes());
        bytes[at + 7] = *directory as u8 | 0x80;
        let info = SECTOR + at;
        bytes[info + 2..info + 4].copy_from_slice(&execution.to_le_bytes());
        bytes[info + 4] = 10;
        bytes[info + 7] = (2 + index) as u8;
    }
    bytes
}

fn zip(members: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".zip").tempfile().unwrap();
    let mut writer = zip::ZipWriter::new(file.reopen().unwrap());
    for (name, bytes) in members {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
    file
}

fn standard() -> Vec<u8> {
    disc(&[("!BOOT", '$', 0xffff), ("GAME", '$', 0x8023)], 3)
}

#[test]
fn a_trimmed_disc_in_a_zip_starts_itself() {
    let file = zip(&[("Chuckie Egg.ssd", &standard()), ("readme.txt", b"hi")]);
    let disc = read_disc(file.path()).unwrap();
    assert_eq!(disc.kind, DiscKind::Ssd);
    assert_eq!(disc.title, "TESTDISC");
    assert!(disc.starts_itself());
    assert!(disc.manual_commands().is_empty());
}

#[test]
fn a_disc_without_boot_file_says_what_to_type() {
    let bytes = disc(
        &[
            ("HOBBIT", '$', 0x8023),
            ("CODE", '$', 0x1900),
            ("L", 'D', 0x801f),
        ],
        3,
    );
    let file = zip(&[("h.SSD", &bytes)]);
    let disc = read_disc(file.path()).unwrap();
    assert!(!disc.starts_itself());
    assert_eq!(
        disc.manual_commands(),
        ["CHAIN\"HOBBIT\"", "*RUN CODE", "CHAIN\"D.L\""]
    );
}

#[test]
fn a_boot_file_with_the_option_off_does_not_start_itself() {
    let file = zip(&[("h.ssd", &disc(&[("!BOOT", '$', 0)], 0))]);
    assert!(!read_disc(file.path()).unwrap().starts_itself());
}

#[test]
fn several_discs_none_and_bad_structure_are_refused() {
    let good = standard();
    let two = zip(&[("a.ssd", &good), ("b.ssd", &good)]);
    assert!(read_disc(two.path()).unwrap_err().contains("more than one"));
    let none = zip(&[("a.uef", b"UEF File!")]);
    assert!(read_disc(none.path()).unwrap_err().contains("no BBC Micro"));

    let mut cut = good.clone();
    cut.truncate(SECTOR * 3);
    let mut sectors = good.clone();
    sectors[0x107] = 0x21;
    let mut name = good.clone();
    name[8] = 3;
    let mut count = good.clone();
    count[0x105] = 9;
    let mut early = good.clone();
    early[SECTOR + 8 + 7] = 1;
    let empty = disc(&[], 3);
    for bytes in [
        cut,
        sectors,
        name,
        count,
        early,
        empty,
        vec![0; 100],
        vec![0xff; 4096],
    ] {
        let file = zip(&[("a.ssd", &bytes)]);
        assert!(read_disc(file.path()).is_err());
    }
}

/// A double-sided image keeps side 0's track 1 at physical track 2, so a
/// file there is present only once the image reaches that far.
#[test]
fn a_cut_short_double_sided_disc_is_refused() {
    // Only the catalogue: `!BOOT` at sector 2 has no data.
    let mut bare = standard();
    bare.truncate(2 * SECTOR);
    let file = zip(&[("a.dsd", &bare)]);
    assert!(read_disc(file.path()).unwrap_err().contains("cut short"));

    // `!BOOT` at logical sector 10 (side 0, track 1).
    let mut far = disc(&[("!BOOT", '$', 0xffff)], 3);
    far[SECTOR + 8 + 7] = 10;
    let mut single_length = far.clone();
    single_length.resize(11 * SECTOR, 0);
    let file = zip(&[("a.dsd", &single_length)]);
    assert!(read_disc(file.path()).unwrap_err().contains("cut short"));
    let file = zip(&[("a.ssd", &single_length)]);
    assert!(read_disc(file.path()).unwrap().starts_itself());
    let mut interleaved = far;
    interleaved.resize(21 * SECTOR, 0);
    let file = zip(&[("a.dsd", &interleaved)]);
    assert!(read_disc(file.path()).unwrap().starts_itself());
}

#[test]
fn an_oversized_member_is_refused() {
    let mut bytes = standard();
    bytes.resize(MAX_DISC_BYTES as usize + 1, 0);
    let file = zip(&[("a.dsd", &bytes)]);
    assert!(read_disc(file.path()).unwrap_err().contains("larger"));
}

fn program(directory: &Path) {
    std::fs::create_dir_all(directory).unwrap();
    let path = directory.join(EXECUTABLE);
    std::fs::write(&path, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn roms(directory: &Path) {
    std::fs::create_dir_all(directory.join("roms")).unwrap();
    for rom in REQUIRED_ROMS {
        std::fs::write(directory.join(rom), b"rom").unwrap();
    }
}

#[test]
fn discovery_needs_the_program_and_its_roms() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, opt) = (dir.path().join("bin"), dir.path().join("opt"));
    let find = || discover_in(std::slice::from_ref(&bin), std::slice::from_ref(&opt));
    assert_eq!(find(), Err(InstallationError::NotInstalled));
    program(&bin);
    assert!(matches!(
        find(),
        Err(InstallationError::RomsNotFound { .. })
    ));
    roms(&opt);
    assert_eq!(find().unwrap().working_directory, opt);
    std::fs::remove_file(opt.join(REQUIRED_ROMS[2])).unwrap();
    assert!(find().is_err());
    // Beside the program wins over another ROM folder.
    roms(&opt);
    roms(&bin);
    assert_eq!(
        find().unwrap().working_directory,
        std::fs::canonicalize(&bin).unwrap()
    );
}

#[test]
fn a_program_linked_into_path_uses_the_roms_beside_the_real_one() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, real) = (dir.path().join("bin"), dir.path().join("real"));
    std::fs::create_dir(&bin).unwrap();
    program(&real);
    roms(&real);
    std::os::unix::fs::symlink(real.join(EXECUTABLE), bin.join(EXECUTABLE)).unwrap();
    assert_eq!(
        discover_in(&[bin], &[]).unwrap().working_directory,
        std::fs::canonicalize(real).unwrap()
    );
}

#[test]
fn the_command_lets_the_game_write_its_kept_disc() {
    let installation = Installation {
        executable: "/x/beebjit".into(),
        working_directory: "/x".into(),
    };
    let plain = command_with(&installation, Path::new("/s/d.ssd"), Path::new("/none"));
    assert_eq!(plain.executable, Path::new("/x/beebjit"));
    assert_eq!(
        plain.arguments,
        [
            "-0",
            "/s/d.ssd",
            "-autoboot",
            "-swram",
            "4",
            "-writeable",
            "-mutable"
        ]
        .map(OsString::from)
    );
    assert_eq!(plain.working_directory.as_deref(), Some(Path::new("/x")));
    let fixed = command_with(&installation, Path::new("/s/d.ssd"), Path::new("/bin/sh"));
    assert_eq!(fixed.executable, Path::new("/bin/sh"));
    assert_eq!(
        fixed.arguments[..2],
        ["-R", "/x/beebjit"].map(OsString::from)
    );
    assert_eq!(fixed.arguments[2..], plain.arguments[..]);
}

/// Read-only copies an earlier EmuWiz made for each start.
fn old_copy(root: &Path) -> PathBuf {
    let copy = root.join("bbc-0123456789abcdef-1-1.ssd");
    std::fs::write(&copy, b"disc").unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o400)).unwrap();
    copy
}

#[test]
fn only_the_old_read_only_copies_are_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("bbc-sessions");
    let sessions = session_dir(&root).unwrap();
    let copy = old_copy(&root);
    prune(&sessions, SESSION_AGE);
    assert!(copy.exists(), "not old yet");
    // Not ours: another name, or a copy's name on a file that is not a
    // read-only copy.
    let other = root.join("keep.ssd");
    std::fs::write(&other, b"not ours").unwrap();
    let lookalike = root.join("bbc-0123456789abcdef-1-2.ssd");
    std::fs::write(&lookalike, b"writable").unwrap();
    for path in [&copy, &other, &lookalike] {
        make_old(path);
    }
    prune(&sessions, SESSION_AGE);
    assert!(!copy.exists());
    assert!(other.exists());
    assert!(lookalike.exists());
}

fn no_history(_: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}

fn keep(root: &Path, game: &Path) -> Result<KeptDisk, String> {
    keep_seeing(root, game, EmulatorQuiescence::Unknown)
}

struct Sees(EmulatorQuiescence);
impl QuiescenceProvider for Sees {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        assert_eq!(binding.emulator, "beebjit");
        self.0
    }
}

/// `sees`: what looking through the running programs would find. It is only
/// asked where the kernel cannot say.
fn keep_seeing(root: &Path, game: &Path, sees: EmulatorQuiescence) -> Result<KeptDisk, String> {
    keep_disc(root, game, &read_disc(game)?, &no_history, &Sees(sees))
}

#[test]
fn a_saved_disc_that_may_be_open_elsewhere_is_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let game = dir.path().join("Game.ssd");
    std::fs::write(&game, standard()).unwrap();
    let kept = keep(&root, &game).unwrap();
    let open = std::fs::OpenOptions::new()
        .write(true)
        .open(&kept.disk)
        .unwrap();
    assert!(keep(&root, &game).unwrap_err().contains("open in another"));
    drop(open);
    // A second hard link is one of the cases the kernel gives no answer for,
    // as on FUSE or a network folder.
    std::fs::hard_link(&kept.disk, dir.path().join("link")).unwrap();
    for (sees, says) in [
        (EmulatorQuiescence::Unknown, "cannot check"),
        (EmulatorQuiescence::Running, "already running"),
        (EmulatorQuiescence::CardInUse, "open in another"),
    ] {
        let refused = keep_seeing(&root, &game, sees).unwrap_err();
        assert!(refused.contains(says), "{refused}");
    }
    keep_seeing(&root, &game, EmulatorQuiescence::Closed).unwrap();
    assert_eq!(std::fs::read(&kept.disk).unwrap(), standard());
}

/// The handle is let go after the first 100 ms, which is all the lease waits
/// for by itself.
#[test]
fn a_saved_disc_let_go_a_moment_later_is_still_started() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let game = dir.path().join("Game.ssd");
    std::fs::write(&game, standard()).unwrap();
    let kept = keep(&root, &game).unwrap();
    let open = std::fs::OpenOptions::new()
        .write(true)
        .open(&kept.disk)
        .unwrap();
    // Just after the lease's own 100 ms, well inside the 500 ms of extra
    // patience: on a loaded runner this thread may start late, so the margin
    // to the end of that patience stays wide (it was 300 ms at 200 ms).
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(130));
        drop(open);
    });
    let again = keep(&root, &game).unwrap();
    release.join().unwrap();
    assert_eq!(again.disk, kept.disk);
}

#[test]
fn a_saved_disc_that_stays_open_is_refused_after_a_short_wait() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let game = dir.path().join("Game.ssd");
    std::fs::write(&game, standard()).unwrap();
    let kept = keep(&root, &game).unwrap();
    let _open = std::fs::OpenOptions::new()
        .write(true)
        .open(&kept.disk)
        .unwrap();
    let start = std::time::Instant::now();
    assert_eq!(
        keep(&root, &game).unwrap_err(),
        "this game's saved disc is open in another program. Close it first, so that neither overwrites the other's saves"
    );
    let waited = start.elapsed();
    // About 0.6 s; the rest is room for a busy test machine.
    assert!(waited < Duration::from_secs(3), "{waited:?}");
    assert_eq!(std::fs::read(&kept.disk).unwrap(), standard());
}

/// The rule the player relies on: what a game saves is there next time, and
/// the game file is the same to the byte, also when it cannot be written.
#[test]
fn a_save_is_there_at_the_next_start_and_the_game_file_is_unchanged() {
    for zipped in [false, true] {
        for kind in ["ssd", "dsd"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("game-working");
            let library = dir.path().join("library");
            std::fs::create_dir(&library).unwrap();
            let mut bytes = standard();
            if kind == "dsd" {
                bytes.resize(21 * SECTOR, 0);
            }
            let game = if zipped {
                let game = library.join("Game.zip");
                let made = zip(&[(&format!("Inside.{kind}"), &bytes), ("a.txt", b"hi")]);
                std::fs::copy(made.path(), &game).unwrap();
                game
            } else {
                let game = library.join(format!("Game.{kind}"));
                std::fs::write(&game, &bytes).unwrap();
                game
            };
            let before = std::fs::read(&game).unwrap();
            std::fs::set_permissions(&game, std::fs::Permissions::from_mode(0o400)).unwrap();
            std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o500)).unwrap();

            let first = keep(&root, &game).unwrap();
            assert_eq!(std::fs::read(&first.handed).unwrap(), bytes);
            assert_eq!(first.handed.extension().unwrap(), kind);
            let mut saved = bytes.clone();
            saved[2 * SECTOR] = 0x55;
            saved.resize(saved.len() + SECTOR, 1);
            std::fs::write(&first.handed, &saved).unwrap();

            let second = keep(&root, &game).unwrap();
            assert_eq!(second.disk, first.disk);
            assert_eq!(std::fs::read(&second.handed).unwrap(), saved);
            assert_eq!(std::fs::read(&game).unwrap(), before);
            std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}

#[test]
fn starting_again_from_the_game_file_keeps_the_saved_disc() {
    use crate::launch::game_working_copy::{RowKeptStatus, kept_status_for_row};
    use crate::launch::game_working_earlier::{Reason, earlier_of_row, reset};
    struct Closed;
    impl crate::save_snapshots::tree_restore::safety::QuiescenceProvider for Closed {
        fn observe(
            &self,
            _: &crate::save_snapshots::tree_restore::safety::DirectorySaveBinding,
        ) -> crate::save_snapshots::tree_restore::safety::EmulatorQuiescence {
            crate::save_snapshots::tree_restore::safety::EmulatorQuiescence::Closed
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let game = dir.path().join("Game.zip");
    std::fs::copy(zip(&[("a.ssd", &standard())]).path(), &game).unwrap();
    let kept = keep(&root, &game).unwrap();
    let mut saved = standard();
    saved[2 * SECTOR] = 0x55;
    std::fs::write(&kept.disk, &saved).unwrap();
    assert_eq!(
        kept_status_for_row(&root, &game, &game, &no_history),
        RowKeptStatus::Kept {
            folder: kept.folder.clone(),
            disk: kept.disk.clone()
        }
    );

    reset(&root, &kept.folder, Reason::Reset, &Closed).unwrap();
    let earlier = earlier_of_row(&root, &game);
    assert_eq!(earlier.len(), 1);
    let aside = earlier[0].copy.join(kept.disk.file_name().unwrap());
    assert_eq!(std::fs::read(aside).unwrap(), saved);
    let again = keep(&root, &game).unwrap();
    assert_eq!(std::fs::read(&again.handed).unwrap(), standard());
}

#[test]
fn a_saved_disc_that_cannot_hold_a_save_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let game = dir.path().join("Game.ssd");
    std::fs::write(&game, standard()).unwrap();
    let kept = keep(&root, &game).unwrap();
    std::fs::write(&kept.disk, [1u8; 300]).unwrap();
    assert!(keep(&root, &game).unwrap_err().contains("not a whole disc"));
    assert_eq!(std::fs::read(&kept.disk).unwrap(), [1u8; 300]);
    // SAFETY: geteuid has no preconditions. Root may write anything.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::write(&kept.disk, standard()).unwrap();
        std::fs::set_permissions(&kept.disk, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(
            keep(&root, &game)
                .unwrap_err()
                .contains("cannot be written")
        );
    }
}

#[test]
fn a_missing_emulator_or_rom_folder_names_the_official_place_and_the_folder() {
    for error in [
        InstallationError::NotInstalled,
        InstallationError::RomsNotFound {
            executable: "/x/beebjit".into(),
        },
    ] {
        let words = error.explanation();
        assert!(words.contains(OFFICIAL_SOURCE), "{words}");
        assert!(words.contains(INSTALL_FOLDER), "{words}");
        assert!(words.contains("does not supply"), "{words}");
    }
}

/// Sets a file's modification time three days back.
fn make_old(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let old = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as libc::time_t
        - 3 * 24 * 3600;
    let times = [
        libc::timespec {
            tv_sec: old,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: old,
            tv_nsec: 0,
        },
    ];
    // SAFETY: valid path and two timespecs.
    let result = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(result, 0);
}

/// Codex review on #607: a session folder that is a link to another folder
/// was followed, and old `bbc-*.ssd` files there (the person's own games)
/// were deleted. A link, or a folder others can use, is now refused: nothing
/// is created there and nothing is removed.
#[test]
fn a_linked_or_shared_session_folder_is_never_used_or_cleaned() {
    let dir = tempfile::tempdir().unwrap();
    let games = dir.path().join("games");
    std::fs::create_dir(&games).unwrap();
    let personal = games.join("bbc-personal.ssd");
    std::fs::write(&personal, b"the person's game").unwrap();
    let copy_named = games.join("bbc-0123456789abcdef-1-2.ssd");
    std::fs::write(&copy_named, b"also theirs").unwrap();
    std::fs::set_permissions(&copy_named, std::fs::Permissions::from_mode(0o400)).unwrap();
    make_old(&personal);
    make_old(&copy_named);
    let root = dir.path().join("bbc-sessions");
    std::os::unix::fs::symlink(&games, &root).unwrap();
    let error = session_dir(&root).err().unwrap();
    assert!(error.contains("session folder"), "{error}");
    assert!(personal.exists() && copy_named.exists(), "nothing removed");
    assert_eq!(
        std::fs::read_dir(&games).unwrap().count(),
        2,
        "nothing added"
    );

    // A real folder others can read or write is not private either.
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(session_dir(&shared).is_err());
    assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 0);
}

#[test]
fn only_the_exact_copy_name_counts_as_ours() {
    assert!(is_copy_name(
        "bbc-0123456789abcdef-4242-1733100000000000000.ssd"
    ));
    assert!(is_copy_name("bbc-0123456789abcdef-1-2.dsd"));
    for name in [
        "bbc-personal.ssd",
        "bbc-0123456789abcdef-1.ssd",
        "bbc-0123456789abcdeg-1-2.ssd",
        "bbc-0123456789abcdef-1-2.uef",
        "bbc-0123456789abcdef-x-2.ssd",
    ] {
        assert!(!is_copy_name(name), "{name}");
    }
}

/// What a remembered choice does and does not notice. The choice is bound to
/// path, size and modification time, so an edit that keeps both keeps it; the
/// new content is still read and checked as a disc, and a disc that changed
/// after it was checked is refused at launch by its content.
#[test]
fn a_same_size_same_time_edit_keeps_a_remembered_choice_but_not_a_checked_launch() {
    use crate::launch::remembered_launch_system::RememberedLaunchSystem;
    let file = tempfile::Builder::new().suffix(".ssd").tempfile().unwrap();
    let mut bytes = standard();
    std::fs::write(file.path(), &bytes).unwrap();
    let time = std::fs::metadata(file.path()).unwrap().modified().unwrap();
    let remembered =
        RememberedLaunchSystem::for_current_file(file.path(), super::PLATFORM_ID).unwrap();
    let checked = read_disc(file.path()).unwrap().sha256;

    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(file.path(), &bytes).unwrap();
    file.as_file().set_modified(time).unwrap();

    assert!(remembered.matches_unchanged(file.path()));
    assert_ne!(read_disc(file.path()).unwrap().sha256, checked);
    let refused = launch_disc(file.path(), &checked).err().unwrap();
    assert!(refused.contains("changed after it was checked"));

    // Something that is not a BBC disc cannot inherit the choice: there is
    // nothing to start.
    std::fs::write(file.path(), vec![0xff; bytes.len()]).unwrap();
    file.as_file().set_modified(time).unwrap();
    assert!(remembered.matches_unchanged(file.path()));
    assert!(read_disc(file.path()).is_err());
    assert!(launch_disc(file.path(), &checked).is_err());
}

/// Two copies and no choice are refused (never the first by name); the chosen
/// one alone is used; a chosen copy that has gone uses no other.
#[test]
fn the_chosen_copy_is_the_only_one_used_and_two_unchosen_are_refused() {
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
    let _guard = test_guard();
    let dir = tempfile::tempdir().unwrap();
    let (first, second, opt) = (
        dir.path().join("a"),
        dir.path().join("b"),
        dir.path().join("opt"),
    );
    program(&first);
    program(&second);
    roms(&opt);
    let search = vec![first.clone(), second.clone()];
    let find = || discover_choosing(search.clone(), std::slice::from_ref(&opt));

    set_in_memory_for_test("beebjit", None);
    assert!(matches!(find(), Err(InstallationError::Several { .. })));

    set_in_memory_for_test(
        "beebjit",
        Some(Choice::Path {
            path: second.join(EXECUTABLE),
        }),
    );
    assert_eq!(find().unwrap().executable, second.join(EXECUTABLE));

    std::fs::remove_file(second.join(EXECUTABLE)).unwrap();
    assert_eq!(find(), Err(InstallationError::NotInstalled));
    set_in_memory_for_test("beebjit", None);
    // One single copy, none chosen: exactly as before.
    assert_eq!(find().unwrap().executable, first.join(EXECUTABLE));
}

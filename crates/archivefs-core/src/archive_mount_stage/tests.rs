//! Real mounts use ratarmount (FUSE) and are skipped, with a message, where
//! the tools are absent.

use super::*;
use std::fs;

const ROM: &[u8] = b"synthetic mega drive rom bytes";

pub(crate) fn write_7z(path: &Path, files: &[(&str, &[u8])]) {
    let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
    // As the library's own single-game archives are stored.
    writer.set_encrypt_header(false);
    for (name, bytes) in files {
        let mut entry = sevenz_rust2::ArchiveEntry::new_file(name);
        entry.size = bytes.len() as u64;
        writer.push_archive_entry(entry, Some(*bytes)).unwrap();
    }
    writer.finish().unwrap();
}

fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    use std::io::Write as _;
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in files {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

pub(crate) fn tools_available() -> bool {
    let ready = crate::command_available("ratarmount")
        && crate::command_available("fusermount3")
        && Path::new("/dev/fuse").exists();
    if !ready {
        eprintln!("skipped: ratarmount/fusermount3 or /dev/fuse unavailable");
    }
    ready
}

fn stage(archive: &Path, platform: &str, base: &Path) -> Result<StagedCartridge, StageZipError> {
    stage_with(
        archive,
        platform,
        |_| true,
        &RatarmountBackend::new("ratarmount"),
        base,
    )
}

#[test]
fn only_archives_the_system_cannot_take_itself_are_mounted() {
    let mounts = |name: &str, platform: &str| is_archive_mount_request(Path::new(name), platform);
    assert!(mounts("/g/a.7z", "Sega 32X"));
    assert!(mounts("/g/a.7Z", "SNES"));
    assert!(mounts("/g/a.zip", "Saturn"));
    // Zipped cartridges keep their extraction route; native archives, floppy
    // systems (saves go into the image) and loose files are left alone.
    assert!(mounts("/g/a.7z", "ZX Spectrum"));
    assert!(!mounts("/g/a.zip", "ZX Spectrum"));
    assert!(!mounts("/g/a.zip", "Sega 32X"));
    assert!(!mounts("/g/a.7z", "Arcade"));
    assert!(!mounts("/g/a.zip", "Arcade"));
    assert!(!mounts("/g/a.7z", "DOS"));
    assert!(!mounts("/g/a.7z", "NEC PC-8801"));
    assert!(!mounts("/g/a.zip", "Sharp X68000"));
    assert!(!mounts("/g/a.md", "MegaDrive"));
}

#[test]
fn exactly_one_game_of_the_system_is_selected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.7z");
    write_7z(&path, &[("Game (USA).md", ROM), ("readme.txt", b"hello")]);
    assert_eq!(
        mounted_member(&path, "MegaDrive").unwrap(),
        (PathBuf::from("Game (USA).md"), ROM.len() as u64)
    );
    // Wrong system, two games, and a file that is not an archive.
    assert!(mounted_member(&path, "SNES").is_err());
    write_7z(&path, &[("a.md", ROM), ("b.md", b"other")]);
    assert!(mounted_member(&path, "MegaDrive").is_err());
    // Writable disk images and a spelling cores refuse, on cartridge systems.
    for (name, platform) in [("a.atr", "Atari 8-bit"), ("a.fds", "NES"), ("a.unh", "NES")] {
        write_7z(&path, &[(name, ROM)]);
        assert!(mounted_member(&path, platform).is_err(), "{name}");
    }
    write_7z(&path, &[("a.nes", ROM)]);
    assert!(mounted_member(&path, "NES").is_ok());
    fs::write(&path, b"not a 7z").unwrap();
    assert!(mounted_member(&path, "MegaDrive").is_err());
    // A disc ZIP must hold the whole disc its sheet names.
    let disc = dir.path().join("d.zip");
    let cue: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    let bin = vec![0u8; 2352 * 4];
    write_zip(&disc, &[("d.cue", cue), ("d.bin", &bin)]);
    assert_eq!(
        mounted_member(&disc, "Saturn").unwrap().0,
        PathBuf::from("d.cue")
    );
    write_zip(&disc, &[("d.cue", cue)]);
    assert!(mounted_member(&disc, "Saturn").is_err());
    // Too large to seek in: pseudo-random bytes, so no compression limit hits.
    let sectors = MAX_ZIPPED_TRACK_BYTES as usize / 2352 + 1;
    let mut state = 1u32;
    let bin: Vec<u8> = (0..sectors * 2352)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let mut writer = zip::ZipWriter::new(fs::File::create(&disc).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in [("d.cue", cue), ("d.bin", &bin)] {
        writer.start_file(name, stored).unwrap();
        std::io::Write::write_all(&mut writer, bytes).unwrap();
    }
    writer.finish().unwrap();
    let refused = mounted_member(&disc, "Saturn").unwrap_err();
    assert!(refused.contains("too large to read smoothly"), "{refused}");
}

/// Needs no FUSE, so it also runs where the real-mount tests are skipped.
#[test]
fn the_mount_is_asked_for_read_only_without_an_index_and_unmounted_plainly() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let archive = dir.path().join("g.7z");
    write_7z(&archive, &[("g.md", ROM)]);
    let fake = dir.path().join("fake-ratarmount");
    fs::write(&fake, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let backend = RatarmountBackend::new(fake.to_str().unwrap());
    assert!(matches!(
        stage_with(&archive, "MegaDrive", |_| true, &backend, base.path()),
        Err(StageZipError::Refused(_))
    ));
    let args = fs::read_to_string(dir.path().join("fake-ratarmount.args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args[..4], ["--index-file", ":memory:", "-o", "ro"]);
    assert_eq!(args[4], archive.to_str().unwrap());
    assert!(args[5].contains(MOUNT_PREFIX));
    assert_eq!(args.len(), 6);
    let commands = crate::UNMOUNT_COMMANDS;
    assert_eq!(commands[0], ("fusermount3", &["-u"][..]));
    assert_eq!(commands[1], ("fusermount", &["-u"][..]));
    assert_eq!(commands[2], ("umount", &[][..]));
}

#[test]
fn a_mount_an_emulator_was_started_with_is_not_swept() {
    let base = tempfile::tempdir().unwrap();
    let gone = base
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("{MOUNT_PREFIX}4294967294-x"));
    fs::create_dir(&gone).unwrap();
    let mut emulator = std::process::Command::new("sh")
        .args(["-c", "read line", "sh"])
        .arg(gone.join("g.md"))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Until the child has exec'd, /proc/<pid>/cmdline is still the forked
    // parent's: wait until the sweep can see the game path in it.
    let cmdline = format!("/proc/{}/cmdline", emulator.id());
    let wanted = gone.join("g.md");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !fs::read(&cmdline)
        .map(|bytes| String::from_utf8_lossy(&bytes).contains(wanted.to_str().unwrap()))
        .unwrap_or(false)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the emulator child never showed its command line"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    sweep_unused_mounts(base.path());
    let kept = gone.exists();
    drop(emulator.stdin.take());
    emulator.wait().unwrap();
    assert!(kept, "its game was still running");
    sweep_unused_mounts(base.path());
    assert!(!gone.exists());
}

#[test]
fn real_mount_shows_the_game_writes_nothing_and_is_released() {
    if !tools_available() {
        return;
    }
    let library = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let archive = library.path().join("Game (USA).7z");
    write_7z(&archive, &[("Game (USA).md", ROM)]);
    let before = fs::read(&archive).unwrap();

    let staged = stage(&archive, "MegaDrive", base.path()).unwrap();
    assert!(staged.is_mounted());
    assert_eq!(fs::read(staged.path()).unwrap(), ROM);
    // Saves cannot land beside the game: the mount refuses every write.
    let beside = staged.path().with_extension("srm");
    let error = fs::write(&beside, b"save").unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EROFS));
    assert!(
        fs::OpenOptions::new()
            .write(true)
            .open(staged.path())
            .is_err()
    );
    let root = staged.path().parent().unwrap().to_path_buf();
    drop(staged);
    assert!(!root.exists(), "unmounted and removed");
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert_eq!(fs::read_dir(library.path()).unwrap().count(), 1, "no index");
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
}

#[test]
fn real_disc_zip_mounts_every_track_beside_its_sheet() {
    if !tools_available() {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let disc = base.path().join("d.zip");
    let cue: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    let bin: Vec<u8> = (0..2352 * 4).map(|i| (i % 251) as u8).collect();
    write_zip(&disc, &[("d.cue", cue), ("d.bin", &bin)]);
    let staged = stage(&disc, "Saturn", base.path()).unwrap();
    assert_eq!(fs::read(staged.path()).unwrap(), cue);
    let track = staged.path().with_extension("bin");
    assert_eq!(fs::read(track).unwrap(), bin);
}

#[test]
fn spectrum_tapes_and_valid_snapshots_mount_but_disks_do_not() {
    let base = tempfile::tempdir().unwrap();
    let archive = base.path().join("g.7z");
    // Writable disk images stay out; so does a set of two tape sides.
    for names in [&["a.dsk"][..], &["a.trd"], &["a.scl"], &["a.tap", "b.tap"]] {
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, &b"x"[..])).collect();
        write_7z(&archive, &files);
        assert!(
            mounted_member(&archive, "ZX Spectrum").is_err(),
            "{names:?}"
        );
    }
    if !tools_available() {
        return;
    }
    let snapshot = crate::synthetic_media::zx_z80_v1();
    write_7z(&archive, &[("g.z80", &snapshot)]);
    let staged = stage(&archive, "ZX Spectrum", base.path()).unwrap();
    assert_eq!(fs::read(staged.path()).unwrap(), snapshot);
    drop(staged);
    write_7z(&archive, &[("g.z80", b"not a snapshot")]);
    assert!(matches!(
        stage(&archive, "ZX Spectrum", base.path()),
        Err(StageZipError::Refused(_))
    ));
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
}

/// The rules a loose Spectrum file is held to, asked about the one game in a
/// `.7z`: a valid tape or snapshot shows its system, a `.tzx` never does.
#[test]
fn only_a_valid_tape_or_snapshot_in_a_spectrum_archive_shows_its_system() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("g.7z");
    let member = |name: &str, bytes: &[u8], platform: &str| {
        let ext = Path::new(name).extension().unwrap().to_str().unwrap();
        let file = base.path().join(format!("{ext}-{}.7z", bytes.len()));
        write_7z(&file, &[("read me.txt", b"notes"), (name, bytes)]);
        mounted_member_shows_system(&file, platform)
    };
    // One header block: length 19, flag 0, seventeen bytes, XOR checksum.
    let mut tap = vec![19, 0, 0];
    tap.extend([1u8; 17]);
    tap.push(1);
    let mut tzx = b"ZXTape!\x1a\x01\x14".to_vec();
    tzx.extend([0x30, 1, b'x']);
    let snapshot = crate::synthetic_media::zx_z80_v1();
    use crate::launch::unverified_media::spectrum_member_shows_system as shows;
    assert!(shows(Path::new("g.tap"), &tap));
    assert!(shows(Path::new("G.Z80"), &snapshot));
    assert!(!shows(Path::new("g.tzx"), &tzx));
    assert!(!shows(Path::new("g.tap"), b"not a tape"));
    assert!(!shows(Path::new("g.z80"), b"not a snapshot"));
    if !tools_available() {
        return;
    }
    assert!(member("g.z80", &snapshot, "ZX Spectrum"));
    // Never read where a replaced archive could look unchanged.
    {
        use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
            }
        }
        let _reset = Reset;
        FILESYSTEM_OVERRIDE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path: &Path| {
                path.extension()
                    .is_some_and(|e| e == "7z")
                    .then_some(Filesystem {
                        device: 1,
                        id: None,
                    })
            }));
        });
        assert!(!member("g.z80", &snapshot, "ZX Spectrum"));
    }
    assert!(member("g.tap", &tap, "ZX Spectrum"));
    assert!(!member("g.tzx", &tzx, "ZX Spectrum"));
    assert!(!member("g.z80", b"not a snapshot", "ZX Spectrum"));
    assert!(!member("g.z80", &snapshot, "Amstrad CPC"));
    // Two games, or no game, show nothing.
    write_7z(&path, &[("a.tap", &tap), ("b.tap", &tap)]);
    assert!(!mounted_member_shows_system(&path, "ZX Spectrum"));
    fs::write(&path, b"not an archive").unwrap();
    assert!(!mounted_member_shows_system(&path, "ZX Spectrum"));
}

/// The launch-time check of each extracted member: `EMUWIZ_MEMBER_LIST` names
/// a file of `system<TAB>path` lines; prints `ok|no<TAB>system<TAB>path`.
#[test]
#[ignore = "needs EMUWIZ_MEMBER_LIST"]
fn launch_checks_of_listed_members() {
    use crate::launch::evidence_bridge::canonical_identity_from_game_report;
    use crate::launch::{CanonicalIdentityStatus, unverified_media};
    let list = fs::read_to_string(std::env::var_os("EMUWIZ_MEMBER_LIST").unwrap()).unwrap();
    for (platform, path) in list.lines().filter_map(|line| line.split_once('\t')) {
        let path = Path::new(path);
        let keyed = unverified_media::platform_media_identity_fresh(path, platform).is_some();
        let rom = supported_loose_rom_format(path, staging_platform(platform)).is_none()
            || matches!(
                canonical_identity_from_game_report(
                    &crate::game_identity::inspect_catalogued_game_identity(path, Some(platform))
                )
                .0,
                CanonicalIdentityStatus::Resolved(id) if id.platform_id == platform
            );
        let ok = keyed && rom && structure_ok(path, platform);
        println!(
            "{}\t{platform}\t{}",
            if ok { "ok" } else { "no" },
            path.display()
        );
    }
}

/// Coverage of a real library: `EMUWIZ_7Z_LIST` names a file of
/// `system<TAB>path` lines. Reads archive directories only; mounts nothing.
#[test]
#[ignore = "needs EMUWIZ_7Z_LIST"]
fn census_of_listed_archives() {
    use std::os::unix::ffi::OsStrExt;
    let list = fs::read(std::env::var_os("EMUWIZ_7Z_LIST").unwrap()).unwrap();
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for line in list.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let tab = line.iter().position(|b| *b == b'\t').unwrap();
        let platform = std::str::from_utf8(&line[..tab]).unwrap();
        let path = Path::new(std::ffi::OsStr::from_bytes(&line[tab + 1..]));
        let answer = if !path.exists() {
            "not on disk now".to_string()
        } else if !is_archive_mount_request(path, platform) {
            "not this route".to_string()
        } else {
            match mounted_member(path, platform) {
                Ok((name, _)) => format!(
                    "MOUNTABLE .{}",
                    name.extension().unwrap().to_string_lossy().to_lowercase()
                ),
                Err(why) => format!("refused: {}", why.chars().take(90).collect::<String>()),
            }
        };
        *counts.entry(format!("{platform}: {answer}")).or_default() += 1;
    }
    for (key, count) in counts {
        println!("{count:6} {key}");
    }
}

#[test]
fn real_mount_in_use_survives_and_is_swept_once_unused() {
    if !tools_available() {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let archive = base.path().join("g.7z");
    write_7z(&archive, &[("g.md", ROM)]);
    let staged = stage(&archive, "MegaDrive", base.path()).unwrap();
    let root = staged.path().parent().unwrap().to_path_buf();
    let open = fs::File::open(staged.path()).unwrap();
    drop(staged);
    assert!(root.join("g.md").exists(), "a file in use keeps its mount");
    sweep_unused_mounts(base.path());
    assert!(root.join("g.md").exists(), "not even by the sweep");
    drop(open);
    sweep_unused_mounts(base.path());
    assert!(!root.exists(), "released once unused");
    // A mount a launch holds is never swept; a vanished owner's folder is.
    let staged = stage(&archive, "MegaDrive", base.path()).unwrap();
    sweep_unused_mounts(base.path());
    assert!(staged.path().exists());
    let gone = base.path().join(format!("{MOUNT_PREFIX}4294967294-x"));
    fs::create_dir(&gone).unwrap();
    sweep_unused_mounts(base.path());
    assert!(!gone.exists());
}

#[test]
fn a_refused_or_unmountable_archive_leaves_nothing_behind() {
    let base = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let archive = library.path().join("g.7z");
    write_7z(&archive, &[("g.md", ROM)]);
    let run = |accept: bool, program: &str| {
        stage_with(
            &archive,
            "MegaDrive",
            |_| accept,
            &RatarmountBackend::new(program),
            base.path(),
        )
        .unwrap_err()
    };
    assert_eq!(run(false, "ratarmount"), StageZipError::NotAccepted);
    assert!(matches!(
        run(true, "/nonexistent/ratarmount"),
        StageZipError::Refused(_)
    ));
    // A tool that claims success without mounting is not believed.
    assert!(matches!(run(true, "true"), StageZipError::Refused(_)));
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
}

#[test]
fn without_ratarmount_a_7z_cartridge_is_unpacked_by_the_staging_engine() {
    if !tools_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("Game.7z");
    write_7z(&archive, &[("Game.sfc", &[3u8; 4096])]);
    let before = fs::read(&archive).unwrap();

    let staged = stage_unpacked(&archive, "SNES", |_| true).unwrap();
    assert!(!staged.is_mounted());
    assert!(crate::zip_cartridge_stage::is_staged_copy(staged.path()));
    assert_eq!(fs::read(staged.path()).unwrap(), [3u8; 4096]);
    let folder = staged.path().parent().unwrap().to_path_buf();
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    drop(staged);
    assert!(!folder.exists());
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert!(matches!(
        stage_unpacked(&archive, "SNES", |_| false),
        Err(StageZipError::NotAccepted)
    ));
}

#[test]
fn a_disc_zip_that_cannot_be_opened_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Game.zip");
    write_zip(&path, &[("readme.txt", b"no disc in here")]);
    assert!(matches!(
        mount_refusal(&path, "Saturn"),
        Some(MountRefusal::Contents(why)) if why.contains("cue/bin")
    ));
    // These two list ZIP as their own type, so no disc ZIP of theirs is
    // mounted, whatever it holds; that is said only of one that can be read.
    for system in ["PSX", "PS2"] {
        assert_eq!(
            mount_refusal(&path, system),
            Some(MountRefusal::NotFromZip),
            "{system}"
        );
        let broken = dir.path().join("Broken.zip");
        fs::write(&broken, b"not a zip").unwrap();
        assert!(matches!(
            mount_refusal(&broken, system),
            Some(MountRefusal::Contents(_))
        ));
    }
    // Another route's file, and a file that is not there.
    assert_eq!(mount_refusal(&path, "NES"), None);
}

/// A zipped disc with uncompressed tracks is never mounted with a Ratarmount
/// whose Python can read those wrongly: it is refused with the reason, and the
/// program is not started for it.
#[test]
fn a_zip_the_ratarmount_in_use_can_read_wrongly_is_not_mounted() {
    use std::os::unix::fs::PermissionsExt as _;
    let base = tempfile::tempdir().unwrap();
    let program = base.path().join("ratarmount-of-3.12");
    let mounted = base.path().join("mounted");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 'cpython 3.12.3' || echo x >> '{}'\n",
        mounted.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let disc = base.path().join("d.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&disc).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for name in ["d.cue", "d.bin"] {
        use std::io::Write as _;
        writer.start_file(name, stored).unwrap();
        writer
            .write_all(b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n")
            .unwrap();
    }
    writer.finish().unwrap();
    let backend = RatarmountBackend::new(program.to_str().unwrap());
    let why = backend.refusal(&disc).unwrap();
    assert!(
        why.contains("3.12.3") && why.contains(crate::ratarmount_runtime::SETTINGS_PLACE),
        "{why}"
    );
    let told = backend.mount_for_play(&disc, base.path()).unwrap_err();
    assert!(told.to_string().contains("3.12.3"), "{told}");
    assert!(!mounted.exists(), "never asked to mount it");
    // Chosen for one game: then, and for that file only, it is asked.
    assert!(!chosen_once(&disc));
    play_once_although_faulty(&disc);
    assert!(chosen_once(&disc));
    assert!(!chosen_once(&base.path().join("another.zip")));
    backend
        .clone()
        .although_faulty()
        .mount_for_play(&disc, base.path())
        .unwrap();
    assert!(mounted.exists());
    assert!(backend.refusal(&disc).is_some(), "nothing was remembered");
    // Every other archive goes to it as before.
    let other = base.path().join("one.zip");
    write_zip(&other, &[("a.bin", b"x")]);
    assert_eq!(backend.refusal(&other), None);
}

/// The same disc ZIP kept elsewhere, with a link to it in the library.
#[test]
fn a_disc_zip_that_is_a_link_is_listed_and_mounted_like_the_file_it_leads_to() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["library", "elsewhere", "mounts"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    let (real, link) = (root.join("elsewhere/d.zip"), root.join("library/d.zip"));
    let cue: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    write_zip(&real, &[("d.cue", cue), ("d.bin", &[7_u8; 2352 * 4])]);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        mounted_member(&link, "Saturn"),
        mounted_member(&real, "Saturn")
    );
    assert!(mounted_member(&link, "Saturn").is_ok());
    if tools_available() {
        let staged = stage(&link, "Saturn", &root.join("mounts")).unwrap();
        assert_eq!(fs::read(staged.path()).unwrap(), cue);
    }
    // What it leads to is gone: refused, and never called a disc.
    fs::remove_file(&real).unwrap();
    assert!(mounted_member(&link, "Saturn").is_err());
}

/// Folders no game is read from stay closed to a link at Play as well.
#[test]
fn a_link_into_a_hidden_home_folder_is_refused_at_play() {
    let dir = tempfile::tempdir().unwrap();
    let hidden = tempfile::Builder::new()
        .prefix(".made-up-discs-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let (real, link) = (hidden.path().join("d.zip"), dir.path().join("d.zip"));
    let cue: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    write_zip(&real, &[("d.cue", cue), ("d.bin", &[7_u8; 2352 * 4])]);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(mounted_member(&real, "Saturn").is_ok());
    assert!(mounted_member(&link, "Saturn").is_err());
}

#[test]
fn a_disc_zip_below_a_linked_system_folder_is_listed_for_play() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("library")).unwrap();
    fs::create_dir(root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("library/saturn")).unwrap();
    let cue: &[u8] = b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    write_zip(
        &root.join("elsewhere/d.zip"),
        &[("d.cue", cue), ("d.bin", &[7_u8; 2352 * 4])],
    );
    assert!(mounted_member(&root.join("library/saturn/d.zip"), "Saturn").is_ok());
}

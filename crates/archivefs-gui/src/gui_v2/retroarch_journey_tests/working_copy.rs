//! Play of a zipped home-computer game through Blue: the emulator is handed a
//! copy kept in EmuWiz's data folder, the same one next time, and the ZIP is
//! unchanged.
//!
//! The ordinary tests use synthetic games and the recording fake RetroArch.
//! [`a_real_game_keeps_its_save`] (ignored) plays a real game twice with a
//! private copy of a native RetroArch, pressing the keys it is given.
use super::mounted_archive::{command, files, install_real, real_info, tools};
use super::*;

const CHILD: &str = "gui_v2::retroarch_journey_tests::working_copy::child_entry";
const MARK: &str = "EMUWIZ_WORKING_COPY_JOURNEY";
const CASE: &str = "EMUWIZ_WORKING_COPY_CASE";
/// An archive to play for real: a copy is played, never this file.
const REAL_PLAY: &str = "EMUWIZ_REAL_PLAY";
/// Folder of BIOS files, subfolders included.
const REAL_BIOS: &str = "EMUWIZ_REAL_BIOS";
/// Where a real play leaves its screenshots.
const REAL_KEEP: &str = "EMUWIZ_REAL_KEEP";
/// `true` or `false`: RetroArch's `global_core_options` for a real PC-8801 play.
const REAL_GLOBAL_OPTIONS: &str = "EMUWIZ_REAL_GLOBAL_OPTIONS";
/// Set to back the kept copy up after the first real play, restore it after
/// the second, and play a third time.
const REAL_BACKUP: &str = "EMUWIZ_REAL_BACKUP";
/// What to do in each play: `w<seconds>` waits, `s` takes a screenshot,
/// `+key` holds and `-key` releases an X key, anything else is an X key
/// pressed once (`k:` before a key of those names).
/// A file of RetroArch settings for a real play; they win over the test's own.
const REAL_SETTINGS: &str = "EMUWIZ_REAL_SETTINGS";
/// A file of the core's options for a real play.
const REAL_OPTIONS: &str = "EMUWIZ_REAL_OPTIONS";
/// Ends a real play with Blue's Stop instead of RetroArch's own quit.
const REAL_STOP: &str = "EMUWIZ_REAL_STOP";
/// Name of a blank disk to add to the game before the first real play.
const REAL_SAVE_DISK: &str = "EMUWIZ_REAL_SAVE_DISK";
const REAL_KEYS: [&str; 2] = ["EMUWIZ_REAL_KEYS_1", "EMUWIZ_REAL_KEYS_2"];

struct Case {
    folder: &'static str,
    system: &'static str,
    core: &'static str,
    core_name: &'static str,
    info: &'static str,
    members: &'static [&'static str],
    /// What RetroArch is started with, inside the kept folder.
    started: &'static str,
}

const CASES: [Case; 5] = [
    Case {
        folder: "msx",
        system: "MSX",
        core: "fmsx",
        core_name: "fMSX",
        info: "display_name = \"Microsoft - MSX (fMSX)\"\nsystemname = \"MSX\"\n\
               supported_extensions = \"rom|mx1|mx2|dsk|fdi|cas|m3u\"\n\
               database = \"Microsoft - MSX|Microsoft - MSX2\"\n",
        members: &["Synthetic (Japan).rom"],
        started: "Synthetic (Japan).rom",
    },
    Case {
        folder: "c64",
        system: "Commodore 64",
        core: "vice_x64sc",
        core_name: "VICE x64sc",
        info: "display_name = \"Commodore - C64 (VICE x64sc, accurate)\"\nsystemname = \"C64\"\n\
               supported_extensions = \"d64|t64|tap|prg|crt|zip|m3u\"\n\
               database = \"Commodore - 64\"\n",
        members: &["Synthetic (World).crt"],
        started: "Synthetic (World).crt",
    },
    Case {
        folder: "x68000",
        system: "Sharp X68000",
        core: "px68k",
        core_name: "PX68k",
        info: "display_name = \"Sharp - X68000 (PX68k)\"\nsystemname = \"Sharp X68000\"\n\
               supported_extensions = \"dim|img|d88|88d|hdm|dup|2hd|xdf|hdf|cmd|m3u\"\n\
               database = \"Sharp - X68000\"\n",
        members: &[
            "alts/Synthetic (Disk B) [Alt 1].hdm",
            "Synthetic (Disk B).hdm",
            "Synthetic (Disk A).hdm",
        ],
        started: "Synthetic (Disk A).m3u",
    },
    Case {
        folder: "pc-8801",
        system: "NEC PC-8801",
        core: "quasi88",
        core_name: "QUASI88",
        info: "display_name = \"NEC - PC-8000 / PC-8800 series (QUASI88)\"\n\
               systemname = \"PC-8000 / PC-8800 series\"\n\
               supported_extensions = \"d88|u88|m3u\"\n\
               database = \"NEC - PC-8001 - PC-8801\"\n",
        members: &["Synthetic (User disk).d88", "Synthetic (Disk A).d88"],
        started: "Synthetic (Disk A).m3u",
    },
    Case {
        folder: "c128",
        system: "Commodore 128",
        core: "vice_x128",
        core_name: "VICE x128",
        info: "display_name = \"Commodore - C128 (VICE x128)\"\nsystemname = \"C128\"\n\
               supported_extensions = \"d64|d71|g64|m3u\"\n\
               database = \"Commodore - 128\"\n",
        members: &[],
        started: "",
    },
];

fn write_zip(path: &Path, case: &Case) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for member in case.members {
        let mut bytes = vec![0x41u8; 16_464];
        if member.ends_with(".crt") {
            bytes[..16].copy_from_slice(b"C64 CARTRIDGE   ");
        }
        bytes.extend_from_slice(member.as_bytes());
        writer
            .start_file(*member, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap();
}

const WRITES_OFF: &str = "q88_save_to_disk_image = \"disabled\"\n";

fn core_options(config: &Path, global: bool) -> PathBuf {
    config.parent().unwrap().join(if global {
        "retroarch-core-options.cfg"
    } else {
        "config/QUASI88/QUASI88.opt"
    })
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(path, target).unwrap();
        }
    }
}

fn archive_path(case: &Case, root: &Path) -> PathBuf {
    originals(&root.join("collection").join(case.folder))[0]
        .0
        .clone()
}

/// The game's files and their contents, in the order of their names.
fn originals(folder: &Path) -> Saved {
    let mut found: Saved = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    found.sort();
    found
}

fn kept_folder(root: &Path) -> PathBuf {
    find_folder(
        root,
        archivefs_core::launch::game_working_copy::WORKING_COPY_DIR,
    )
    .expect("EmuWiz keeps a copy in its data folder")
}

fn find_folder(dir: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if !path.is_dir() || path.is_symlink() {
            None
        } else if entry.file_name() == name {
            Some(path)
        } else {
            find_folder(&path, name)
        }
    })
}

fn run(index: usize, real: Option<&Path>) {
    let case = &CASES[index];
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = VerifiedGameFixture::build_at(&root).unwrap();
    let collection = root.join("collection");
    let folder = collection.join(case.folder);
    fs::create_dir_all(&folder).unwrap();
    match real {
        // A folder holds the disks of one game.
        Some(real) if real.is_dir() => copy_tree(real, &folder),
        Some(real) => {
            fs::copy(real, folder.join(real.file_name().unwrap())).unwrap();
        }
        None => write_zip(&folder.join("Synthetic (World).zip"), case),
    }
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "working-copy-journey",
    )
    .unwrap();
    let fake = fixture.fake_retroarch("mGBA").unwrap();
    if real.is_some_and(|game| game.extension().is_some_and(|e| e == "7z")) {
        let tools = tools().expect("a 7z needs ratarmount");
        let config = fs::read_to_string(&fixture.config_path).unwrap();
        fs::write(
            &fixture.config_path,
            config.replace(
                "ratarmount_bin = \"ratarmount\"",
                &format!("ratarmount_bin = \"{}\"", tools.ratarmount.display()),
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&tools.fusermount, root.join("retroarch/bin/fusermount3"))
            .unwrap();
    }
    let mut settings = fs::read_to_string(&fake.config).unwrap();
    let global = std::env::var(REAL_GLOBAL_OPTIONS)
        .ok()
        .filter(|_| real.is_some() && case.core == "quasi88");
    if let Some(value) = &global {
        assert!(value == "true" || value == "false", "{value}");
        settings.push_str(&format!("global_core_options = \"{value}\"\n"));
    }
    let global = global.as_deref() == Some("true");
    if real.is_some() {
        install_real(&root, &fake, case.core, &mut settings);
        real_info(&fake, case.core);
        // Keys go to the emulated computer, not to RetroArch's shortcuts.
        for name in [
            "player1_a",
            "player1_b",
            "player1_x",
            "player1_y",
            "player1_start",
            "player1_select",
            "save_state",
            "load_state",
            "menu_toggle",
            "screenshot",
            "fps_toggle",
            "pause_toggle",
            "reset",
            "hold_fast_forward",
            "toggle_fast_forward",
            "rewind",
            "audio_mute",
            "exit_emulator",
            "game_focus_toggle",
            "desktop_menu_toggle",
            "toggle_fullscreen",
            "shader_next",
            "shader_prev",
            "cheat_toggle",
            "frame_advance",
            "movie_record_toggle",
            "state_slot_increase",
            "state_slot_decrease",
            "grab_mouse_toggle",
        ] {
            settings.push_str(&format!("input_{name} = \"nul\"\n"));
        }
        // The pad buttons some cores change disks with.
        settings.push_str("input_player1_l = \"num7\"\ninput_player1_r = \"num8\"\n");
    } else {
        let core = fake.cores_dir.join(format!("{}_libretro.so", case.core));
        archivefs_core::verified_game_fixture::compile_stub_core(&core, case.core_name).unwrap();
        fs::write(
            fake.root.join(format!("info/{}.info", case.core)),
            case.info,
        )
        .unwrap();
    }
    if let Some(own) = real.and_then(|_| std::env::var_os(REAL_SETTINGS)) {
        settings.insert_str(0, &fs::read_to_string(own).unwrap());
        // RetroArch keeps a repeated line and sorts it when it saves.
        let mut named = std::collections::BTreeSet::new();
        settings = settings
            .lines()
            .filter(|line| named.insert(line.split('=').next().unwrap().trim().to_string()))
            .map(|line| format!("{line}\n"))
            .collect();
    }
    if let Some(own) = real.and_then(|_| std::env::var_os(REAL_OPTIONS)) {
        let options = fake
            .config
            .parent()
            .unwrap()
            .join("config")
            .join(case.core_name);
        fs::create_dir_all(&options).unwrap();
        fs::copy(own, options.join(format!("{}.opt", case.core_name))).unwrap();
    }
    fs::write(&fake.config, settings).unwrap();
    if case.core == "quasi88" {
        // Off for the core, as on a careful person's machine: EmuWiz turns it
        // on for the kept copy alone.
        let options = core_options(&fake.config, global);
        fs::create_dir_all(options.parent().unwrap()).unwrap();
        fs::write(options, WRITES_OFF).unwrap();
    }
    if let Some(bios) = real.and_then(|_| std::env::var_os(REAL_BIOS)) {
        copy_tree(Path::new(&bios), &root.join("retroarch/system"));
    }

    let archive = archive_path(case, &root);
    let before = originals(&folder);
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(fixture.child_environment())
        .env("EMUWIZ_TEST_REAL_ENVIRONMENT", "1")
        .env("RUST_MIN_STACK", "8388608")
        .env("XDG_CONFIG_HOME", root.join("retroarch/config"))
        .env("PATH", root.join("retroarch/bin"))
        .env(ROOT, &root)
        .env(MARK, "1")
        .env(CASE, index.to_string());
    if real.is_some() {
        child.env("DISPLAY", std::env::var_os("DISPLAY").unwrap());
        for name in [
            REAL_KEEP,
            REAL_BACKUP,
            REAL_SAVE_DISK,
            REAL_STOP,
            REAL_KEYS[0],
            REAL_KEYS[1],
            "LIBGL_ALWAYS_SOFTWARE",
        ]
        .into_iter()
        .chain([
            "__GLX_VENDOR_LIBRARY_NAME",
            "__EGL_VENDOR_LIBRARY_FILENAMES",
        ]) {
            if let Some(value) = std::env::var_os(name) {
                child.env(name, value);
            }
        }
    }
    let output = child.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && text.contains("journey working-copy: ok"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{text}");
    if real.is_some() {
        let settings = fs::read_to_string(&fake.config).unwrap();
        let log = fs::read_to_string(root.join("logs/retroarch.log")).unwrap_or_default();
        for line in settings
            .lines()
            .filter(|line| line.starts_with("global_core_options"))
            .chain(
                log.lines()
                    .filter(|line| line.to_lowercase().contains("options")),
            )
        {
            println!("{line}");
        }
    }
    assert!(
        originals(archive.parent().unwrap()) == before,
        "the originals changed, or something was written beside them"
    );
    if case.core == "quasi88" {
        let options = core_options(&fake.config, global);
        let shared = fs::read_to_string(&options).unwrap();
        assert!(shared.contains(WRITES_OFF.trim()), "{shared}");
        let kept = fs::read_dir(fake.config.parent().unwrap().join("config/QUASI88"))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .filter(|text| text.contains("q88_save_to_disk_image = \"enabled\""))
            .count();
        assert_eq!(kept, 1, "writes are on for the kept copy alone");
    }
}

#[test]
fn a_zipped_msx_cartridge_plays_from_its_kept_copy() {
    run(0, None);
}

#[test]
fn a_zipped_c64_cartridge_plays_from_its_kept_copy() {
    run(1, None);
}

#[test]
fn a_zipped_x68000_disk_set_plays_from_its_kept_copy() {
    run(2, None);
}

#[test]
fn a_zipped_pc8801_disk_set_plays_from_its_kept_copy() {
    run(3, None);
}

const VERIFIED_CHILD: &str =
    "gui_v2::retroarch_journey_tests::working_copy::verified_x68000_child_entry";
const VERIFIED: &str = "EMUWIZ_VERIFIED_X68000";
const X68000_GAME: &str = "collection/x68000/Game.zip";

fn zip_of_disk(path: &Path, disk: &[u8]) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    writer
        .start_file("Game.hdm", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(disk).unwrap();
    writer.finish().unwrap();
}

fn x68000_disk() -> Vec<u8> {
    (0..1_261_568u32).map(|at| (at / 1024) as u8).collect()
}

/// A zipped raw X68000 disk in a folder named `x68000`, checked by the real
/// check against a list of DIM images, and Blue showing it.
fn verified_x68000(scenario: &str) {
    use archivefs_core::dat::sources as dats;
    use sha1::Digest;
    let owned = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(owned.path()).unwrap().join("profile");
    let fixture = VerifiedGameFixture::build_at(&root).unwrap();
    let zip = root.join(X68000_GAME);
    let collection = root.join("collection");
    fs::create_dir_all(zip.parent().unwrap()).unwrap();
    let disk = x68000_disk();
    zip_of_disk(&zip, &disk);
    archivefs_core::add_source_folder_at(&fixture.config_path, &fixture.database_path, &collection)
        .unwrap();
    archivefs_core::scan_source_folder_at(
        &fixture.config_path,
        &fixture.database_path,
        &collection,
        "verified-x68000",
    )
    .unwrap();

    // The listed image: a 256-byte DIM header, then the same disk.
    let mut dim = vec![0u8; 256];
    dim[1..155].fill(1);
    dim[0xab..0xb8].copy_from_slice(b"DIFC HEADER  ");
    dim[0xfe] = 0x16;
    dim.extend_from_slice(&disk);
    let mut crc = archivefs_core::identity_source::hashing::Crc32::new();
    crc.update(&dim);
    let sha1: String = sha1::Sha1::digest(&dim)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = "Sharp X68000 - Games - [DIM]";
    let list = root.join("catalogue/x68000.dat");
    fs::write(&list, format!(
        "<datafile><header><name>{name}</name><description>{name}</description><version>1</version><author>TOSEC</author></header>\
         <game name=\"Game (1990)(Maker)\"><rom name=\"Game (1990)(Maker).dim\" size=\"{}\" crc=\"{}\" sha1=\"{sha1}\"/></game></datafile>",
        dim.len(),
        crc.finish_hex(),
    ))
    .unwrap();
    let sources = fixture.config_dir.join("dat_sources.toml");
    let (mut registry, _) = dats::DatSourceRegistry::from_config(
        &dats::load_dat_sources_config_from(&sources).unwrap(),
    );
    // Added, checked and given its system, as the catalogue page leaves one.
    let mut entry = dats::DatSourceEntry::new(
        "x68000".into(),
        "Fixture X68000".into(),
        list.clone(),
        dats::DatSourceKind::File,
    );
    entry.set_platform_by_person(Some("Sharp X68000".into()));
    entry.health = dats::validate_dat_source(&entry, Default::default())
        .0
        .to_health(&list, dats::DatSourceKind::File);
    registry.add(entry).unwrap();
    dats::save_dat_sources_config_to(&sources, &registry.to_config()).unwrap();
    let managed_root = root.join("managed-dats");
    let catalogue = archivefs_core::dat::catalogue_selection::resolve_catalogue(
        &archivefs_core::dat::catalogue_selection::CatalogueRef::local("x68000"),
        archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
            local_registry: &registry,
            managed_sources: &Default::default(),
            managed_root: &managed_root,
            limits: Default::default(),
        },
    )
    .unwrap();
    let totals = archivefs_core::dat::library_verification::preview_library_verification(
        catalogue,
        fixture.database_path.clone(),
        "Sharp X68000".into(),
        None,
    )
    .unwrap()
    .execute(
        &archivefs_core::safe_read::TrustedRoots::none(),
        &std::sync::atomic::AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    assert_eq!(totals.verified, 1);

    let fake = fixture.fake_retroarch("mGBA").unwrap();
    let case = &CASES[2];
    if scenario != "no-core" {
        let core = fake.cores_dir.join("px68k_libretro.so");
        archivefs_core::verified_game_fixture::compile_stub_core(&core, case.core_name).unwrap();
        // The system files the real core's own description asks for.
        let info = format!(
            "{}firmware_count = 2\nfirmware0_path = \"keropi/iplrom.dat\"\nfirmware0_opt = \"false\"\n\
             firmware1_path = \"keropi/cgrom.dat\"\nfirmware1_opt = \"false\"\n",
            case.info
        );
        fs::write(fake.root.join("info/px68k.info"), info).unwrap();
        let system = fake.root.join("system/keropi");
        fs::create_dir_all(&system).unwrap();
        let mut settings = fs::read_to_string(&fake.config).unwrap();
        settings.push_str(&format!(
            "system_directory = \"{}\"\n",
            fake.root.join("system").display()
        ));
        fs::write(&fake.config, settings).unwrap();
        fs::write(system.join("cgrom.dat"), b"synthetic stand-in").unwrap();
        if scenario != "no-system-file" {
            fs::write(system.join("iplrom.dat"), b"synthetic stand-in").unwrap();
        }
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", VERIFIED_CHILD, "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(fixture.child_environment())
        .env("EMUWIZ_TEST_REAL_ENVIRONMENT", "1")
        .env("RUST_MIN_STACK", "8388608")
        .env("XDG_CONFIG_HOME", root.join("retroarch/config"))
        .env("PATH", root.join("retroarch/bin"))
        .env(ROOT, &root)
        .env(VERIFIED, scenario)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && text.contains("journey verified-x68000: ok"),
        // The reason first and on one line: CI keeps only the first lines.
        "{scenario}: {}\n{text}",
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .replace('\n', " | ")
    );
}

#[test]
fn a_verified_zipped_x68000_disk_is_played_without_asking_for_its_system() {
    verified_x68000("play");
}

#[test]
fn a_verified_x68000_disk_that_changed_is_said_to_have_changed_and_not_started() {
    verified_x68000("changed");
}

#[test]
fn a_verified_x68000_disk_replaced_after_play_was_offered_is_not_started() {
    verified_x68000("changed-at-play");
}

#[test]
fn a_verified_x68000_disk_with_no_core_says_what_would_start_it() {
    verified_x68000("no-core");
}

#[test]
fn a_verified_x68000_disk_without_the_system_files_names_the_missing_one() {
    verified_x68000("no-system-file");
}

/// The file's stamp has not been looked at yet: "Checking", never "a guess".
#[test]
fn a_verified_x68000_disk_not_looked_at_yet_is_being_checked_not_a_guess() {
    verified_x68000("late-answer");
}

/// The look at the file never comes back: said, and then as not verified.
#[test]
fn a_verified_x68000_disk_that_cannot_be_looked_at_says_so() {
    verified_x68000("no-answer");
}

/// Game Details while its own check of the saved match is still running.
#[test]
fn a_verified_x68000_disk_whose_match_is_being_confirmed_is_not_a_guess() {
    verified_x68000("match-pending");
}

/// Draws as if the game's storage delivers it, but nothing asked about the
/// file since has been answered.
fn unanswered(zip: &Path, work: impl FnOnce()) {
    use archivefs_core::save_library::storage::Storage;
    use archivefs_core::source_availability::{Availability, ProbeResult};
    crate::storage_gate::on_silent_remote_storage(|| {
        crate::storage_gate::watch().note_probe(
            zip,
            &ProbeResult {
                availability: Availability::Available,
                storage: Storage::Remote,
                elapsed: Duration::ZERO,
                bytes_read: 1,
                reader_ended: true,
                detail: String::new(),
            },
        );
        work();
    });
}

/// Draws for three seconds, long enough for every remembered answer to be
/// built again, and forgets what the first second said.
fn draw_a_while(blue: &mut Blue) {
    for frame in 0..30 {
        blue.paint();
        if frame == 10 {
            blue.seen.clear();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

const GUESSES: [&str; 3] = [
    "Try once as Sharp X68000",
    "only a guess from the folder",
    "System taken from the folder name",
];

#[test]
fn verified_x68000_child_entry() {
    let Some(scenario) = std::env::var(VERIFIED).ok() else {
        return;
    };
    let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();
    let zip = root.join(X68000_GAME);
    let recorded = root.join("retroarch/record/args.txt");
    let original = fs::read(&zip).unwrap();
    let mut other = x68000_disk();
    other[500_000] ^= 1;
    let mut blue = open(&fixture, &zip);
    let try_once = "Try once as Sharp X68000";
    match scenario.as_str() {
        "play" => {
            blue.wait_until(|b| b.shown(PLAY) || b.shown(try_once), 60);
            assert!(blue.shown(PLAY) && !blue.saw(try_once), "{:?}", blue.last);
            // The game's own pages say the same, and where the system is from.
            let launch = blue.app.router.current.clone();
            for page in [Route::Game(blue.game), Route::ReviewIdentity(blue.game)] {
                blue.app.router.current = page;
                blue.wait_until(
                    |b| {
                        b.shown("Confirmed by an exact match in TOSEC")
                            && !b.shown("Recheck needed")
                    },
                    60,
                );
                assert!(!blue.shown("Taken from the folder name"), "{:?}", blue.last);
            }
            blue.app.router.current = launch;
            blue.wait_until(|b| b.shown(PLAY), 60);
            blue.guard_executables(&root);
            blue.click(PLAY);
            let args = blue.wait_for_exit(recorded.parent().unwrap()).join("\n");
            assert!(args.contains("px68k"), "{args}");
            // One disk is started from a private list: the kept copy of it,
            // then an empty disk the game can save on.
            let list = args.lines().find(|line| line.ends_with("/Game.m3u"));
            let list = PathBuf::from(list.unwrap_or_else(|| panic!("{args}")));
            assert!(list.starts_with(&root), "{args}");
            let text = fs::read_to_string(&list).unwrap();
            let disks: Vec<PathBuf> = text
                .lines()
                .map(|disk| list.parent().unwrap().join(disk))
                .collect();
            assert!(disks.len() == 2 && disks[0].ends_with("Game.hdm"), "{text}");
            assert!(
                fs::read(&disks[0]).unwrap() == x68000_disk(),
                "not the verified disk"
            );
            assert!(fs::read(&zip).unwrap() == original, "the archive changed");
        }
        "changed" => {
            zip_of_disk(&zip, &other);
            blue.wait_until(|b| b.shown("changed since it was verified"), 60);
            assert!(!blue.shown(PLAY), "{:?}", blue.last);
        }
        "changed-at-play" => {
            blue.wait_until(|b| b.shown(PLAY), 60);
            blue.guard_executables(&root);
            // Pressed where Play stood, whether the page has noticed or not.
            let play = bounds(&blue.paint(), PLAY)[0].center();
            zip_of_disk(&zip, &other);
            blue.click_at(play);
            // It says why: the page's own reason, or the launch's refusal.
            blue.wait_until(
                |b| {
                    b.shown("This file has changed since it was verified")
                        || b.shown("The game file changed")
                },
                45,
            );
            for _ in 0..20 {
                blue.paint();
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(!recorded.exists(), "a changed file was started");
        }
        "late-answer" => {
            blue.wait_until(|b| b.shown(PLAY), 60);
            for (page, checking) in [
                (
                    blue.app.router.current.clone(),
                    "is checking this game's file",
                ),
                (
                    Route::Game(blue.game),
                    "Checking whether this game is ready",
                ),
            ] {
                blue.app.router.current = page;
                unanswered(&zip, || {
                    draw_a_while(&mut blue);
                    assert!(blue.shown(checking), "{:?}", blue.last);
                    // By now it also says what it is waiting for.
                    blue.wait_until(|b| b.shown("Still waiting for the "), 10);
                    assert!(!blue.saw(PLAY), "{:?}", blue.last);
                    for guess in GUESSES {
                        assert!(!blue.saw(guess), "{guess}: {:?}", blue.last);
                    }
                });
                // The answer comes.
                blue.wait_until(|b| !b.shown(checking), 60);
                for guess in GUESSES {
                    assert!(!blue.saw(guess), "{guess}: {:?}", blue.last);
                }
            }
            blue.app.router.current = Route::Task {
                section: Section::Launch,
                game: blue.game,
            };
            blue.wait_until(|b| b.shown(PLAY), 60);
            // Once answered, it stays answered: over redraws for longer than
            // an answer is held before it is asked again, and over visits.
            let launch = blue.app.router.current.clone();
            crate::storage_gate::on_answering_remote_storage(|| {
                draw_a_while(&mut blue);
                blue.wait_until(|b| b.shown(PLAY), 60);
                blue.seen.clear();
                for page in [&Route::ReviewIdentity(blue.game), &launch, &launch] {
                    blue.app.router.current = page.clone();
                    for frame in 0..40 {
                        blue.paint();
                        let laid_out = frame > 2 && page == &launch;
                        assert!(!laid_out || blue.shown(PLAY), "{:?}", blue.last);
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                assert!(!blue.saw("is checking this game's file"), "{:?}", blue.last);
            });
        }
        "match-pending" => {
            blue.wait_until(|b| b.shown(PLAY), 60);
            blue.app.router.current = Route::Game(blue.game);
            // No worker runs, so the answer stays out for as long as drawn.
            super::super::tests::panel_pending(&mut blue.app, blue.game);
            draw_a_while(&mut blue);
            let checking = "Checking whether this game is ready";
            assert!(blue.shown(checking), "{:?}", blue.last);
            // It is the check that is awaited, not the drive.
            blue.wait_until(|b| b.shown("Still checking this game against"), 10);
            assert!(!blue.saw("Still waiting for the"), "{:?}", blue.last);
            for guess in GUESSES {
                assert!(!blue.saw(guess), "{guess}: {:?}", blue.last);
            }
            crate::storage_gate::waited_too_long();
            let unfinished = "The check has not finished yet";
            blue.wait_until(|b| b.shown(unfinished) && b.shown("Try anyway"), 10);
            assert!(!blue.saw("could not look at this file"), "{:?}", blue.last);
            blue.app.review.verification_guidance.invalidate();
            let confirmed = |b: &Blue| {
                b.app
                    .review
                    .verification_guidance
                    .result_for(b.game)
                    .is_some()
            };
            blue.wait_until(
                |b| confirmed(b) && !b.shown(checking) && !b.shown(unfinished),
                60,
            );
            // The next visit confirms the same match again, without taking
            // Play away meanwhile.
            blue.seen.clear();
            super::super::tests::panel_pending(&mut blue.app, blue.game);
            draw_a_while(&mut blue);
            assert!(!blue.saw(checking), "{:?}", blue.last);
            assert!(!blue.saw(unfinished), "{:?}", blue.last);
            for guess in GUESSES {
                assert!(!blue.saw(guess), "{guess}: {:?}", blue.last);
            }
            // An answer that does not confirm it: as any game that is not
            // verified, and the earlier confirmation no longer counts.
            blue.app.review.verification_guidance.set_for_test(
                blue.game,
                None,
                Some(super::super::game_verification_guidance::Guidance {
                    reason: "Verification status unavailable",
                    explanation: String::new(),
                    action: super::super::game_verification_guidance::Action::Review,
                    checked: None,
                }),
            );
            blue.wait_until(|b| b.shown("only a guess from the folder"), 30);
            blue.seen.clear();
            super::super::tests::panel_pending(&mut blue.app, blue.game);
            blue.wait_until(|b| b.shown(checking), 30);
        }
        "no-answer" => {
            blue.wait_until(|b| b.shown(PLAY), 60);
            unanswered(&zip, || {
                draw_a_while(&mut blue);
                crate::storage_gate::waited_too_long();
                draw_a_while(&mut blue);
                // Said at the one limit, without a second wait for what could
                // be tried instead.
                assert!(
                    blue.shown("could not look at this file just now"),
                    "{:?}",
                    blue.last
                );
                assert!(!blue.saw(PLAY), "{:?}", blue.last);
                assert!(!blue.saw("folder guess"), "{:?}", blue.last);
            });
            blue.wait_until(|b| b.shown(PLAY) && !b.shown(try_once), 60);
        }
        "no-core" | "no-system-file" => {
            blue.app.router.current = Route::Game(blue.game);
            let wanted = if scenario == "no-core" {
                "RetroArch with its PX68k core can"
            } else {
                "keropi/iplrom.dat"
            };
            blue.wait_until(|b| b.shown(wanted), 60);
            assert!(!blue.shown("Recheck needed"), "{:?}", blue.last);
            assert!(!blue.shown("keropi/cgrom.dat"), "{:?}", blue.last);
        }
        other => panic!("{other}"),
    }
    println!("journey verified-x68000: ok");
}

/// Opt-in: `EMUWIZ_REAL_PLAY=<game.zip>`, `EMUWIZ_WORKING_COPY_CASE=<n>`,
/// key scripts and a private X display.
#[test]
#[ignore = "real RetroArch: needs EMUWIZ_REAL_PLAY and a private DISPLAY"]
fn a_real_game_keeps_its_save() {
    let game = PathBuf::from(std::env::var_os(REAL_PLAY).expect("EMUWIZ_REAL_PLAY"));
    let index = std::env::var(CASE).map_or(0, |index| index.parse().unwrap());
    run(index, Some(&game));
}

#[test]
fn child_entry() {
    let Some(root) = std::env::var_os(MARK).and_then(|_| std::env::var_os(ROOT)) else {
        return;
    };
    let root = PathBuf::from(root);
    let case = &CASES[std::env::var(CASE).unwrap().parse::<usize>().unwrap()];
    let real = std::env::var_os(REAL_KEYS[0]).is_some();
    let fixture = VerifiedGameFixture::reopen(&root).unwrap();
    let archive = archive_path(case, &root);
    let recorded = root.join("retroarch/record/args.txt");
    let mut handed = Vec::new();
    let backup = real && std::env::var_os(REAL_BACKUP).is_some();
    let mut states = Vec::new();
    if let Some(name) = std::env::var(REAL_SAVE_DISK).ok().filter(|_| real) {
        use archivefs_core::save_snapshots::{history::default_closure_observer, kept_copies};
        let folders = kept_copies::Folders::in_use().unwrap();
        let observer = default_closure_observer();
        let disk =
            kept_copies::add_save_disk(&folders, &archive, case.system, &name, &observer).unwrap();
        println!("added {}", disk.display());
    }
    for play in 0..if backup { 3 } else { 2 } {
        let mut blue = open(&fixture, &archive);
        start(&mut blue, case, &root);
        if real {
            play_for_real(&mut blue, &root, play);
            if backup {
                states.push(saved(&kept_folder(&root)));
                back_up_or_restore(&archive, play, &states);
            }
        } else {
            blue.wait_until(|_| recorded.exists(), 45);
            let args = fs::read_to_string(&recorded).unwrap();
            let kept = kept_folder(&root);
            let started = args
                .lines()
                .find(|arg| arg.ends_with(case.started))
                .unwrap_or_else(|| panic!("the kept game is handed over: {args}"));
            assert!(Path::new(started).starts_with(&kept), "{args}");
            assert!(!args.contains(".zip"), "{args}");
            handed.push(started.to_string());
            fs::remove_file(&recorded).unwrap();
            // A save the game wrote must still be there for the second play.
            let save = Path::new(started).with_file_name("save");
            match play {
                0 => fs::write(save, "progress").unwrap(),
                _ => assert_eq!(fs::read_to_string(save).unwrap(), "progress"),
            }
        }
        for _ in 0..5 {
            blue.paint();
        }
        assert!(!blue.saw("could not be launched"), "{:?}", blue.seen);
    }
    if !real {
        assert_eq!(handed[0], handed[1], "the same copy both times");
    }
    println!("journey working-copy: ok");
}

/// A freshly started Blue, showing the game.
pub(super) fn open(fixture: &VerifiedGameFixture, archive: &Path) -> Blue {
    let context = eframe::egui::Context::default();
    context.style_mut(|style| style.animation_time = 0.0);
    let mut app = super::super::tests::fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(super::super::verified_game_fixture_tests::load(fixture));
    let game = app
        .library
        .games
        .iter()
        .find(|game| game.archive.absolute_path == archive)
        .expect("the archive is in the Library")
        .archive
        .id;
    app.router.current = Route::Task {
        section: Section::Launch,
        game,
    };
    let mut blue = Blue {
        context,
        app,
        game,
        last: Vec::new(),
        seen: Vec::new(),
    };
    blue.paint();
    blue
}

fn start(blue: &mut Blue, case: &Case, root: &Path) {
    let try_once = format!("Try once as {}", case.system);
    blue.wait_until(|b| b.shown(&try_once) || b.shown(PLAY), 60);
    blue.guard_executables(root);
    if !blue.shown(PLAY) {
        blue.click(&try_once);
    }
    blue.wait_until(|b| b.shown(PLAY), 60);
    blue.guard_executables(root);
    blue.click(PLAY);
}

fn play_for_real(blue: &mut Blue, root: &Path, play: usize) {
    let until = Instant::now() + Duration::from_secs(45);
    while !blue.shown("Stop RetroArch") {
        blue.paint();
        std::thread::sleep(Duration::from_millis(100));
        if Instant::now() > until {
            let said: std::collections::BTreeSet<_> = blue.seen.iter().collect();
            panic!("RetroArch did not start; seen: {said:#?}");
        }
    }
    let keep = PathBuf::from(std::env::var_os(REAL_KEEP).expect("EMUWIZ_REAL_KEEP"));
    let mut shot = 0;
    for step in std::env::var(REAL_KEYS[play.min(1)])
        .unwrap()
        .split_whitespace()
    {
        if step == "s" {
            shot += 1;
            let target = keep.join(format!("play{}-{shot}.png", play + 1));
            let taken = Command::new("/usr/bin/import")
                .args(["-window", "root"])
                .arg(target)
                .status()
                .unwrap();
            assert!(taken.success());
        } else if let Some(seconds) = step.strip_prefix('w').and_then(|s| s.parse::<f64>().ok()) {
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
                blue.paint();
            }
        } else {
            let (key, actions): (&str, &[&str]) =
                match (step.strip_prefix('+'), step.strip_prefix('-')) {
                    (Some(key), _) => (key, &["keydown"]),
                    (_, Some(key)) => (key, &["keyup"]),
                    _ => (
                        step.strip_prefix("k:").unwrap_or(step),
                        &["keydown", "keyup"],
                    ),
                };
            for action in actions {
                Command::new("/usr/bin/xdotool")
                    .args([*action, key])
                    .status()
                    .unwrap();
                // A key held longer is one the computer repeats.
                let held = if *action == "keydown" { 70 } else { 250 };
                std::thread::sleep(Duration::from_millis(held));
            }
        }
    }
    if std::env::var_os(REAL_STOP).is_some() {
        let agree = blue.last.iter().find(|s| s.starts_with("I confirm"));
        let agree = agree.expect("Stop asks first").clone();
        blue.click(&agree);
        blue.click("Stop RetroArch");
    } else {
        command("QUIT");
        std::thread::sleep(Duration::from_millis(500));
        command("QUIT");
    }
    // A one-off try goes back to the question once the game has ended.
    blue.wait_until(|b| !b.shown("Stop RetroArch"), 45);
    let kept = kept_folder(root);
    println!("play {} kept files: {:?}", play + 1, files(&kept));
    // RetroArch's own settings, and what was made for this game.
    let settings = Command::new("/usr/bin/find")
        .arg(root.join("retroarch/config"))
        .args([
            "-type", "f", "(", "-name", "*.cfg", "-o", "-name", "*.opt", ")",
        ])
        .args(["-exec", "/usr/bin/sha256sum", "{}", "+"])
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&settings.stdout));
    let sums = Command::new("/usr/bin/find")
        .arg(&kept)
        .args(["-type", "f", "-exec", "/usr/bin/sha256sum", "{}", "+"])
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&sums.stdout));
}

type Saved = Vec<(PathBuf, Vec<u8>)>;

/// Every kept game file and its contents.
fn saved(kept: &Path) -> Saved {
    let mut found = Vec::new();
    let mut pending = vec![kept.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() && !name.starts_with('.') && name != "by-name" {
                pending.push(entry.path());
            } else if kind.is_file() && !name.starts_with('.') {
                found.push((entry.path(), fs::read(entry.path()).unwrap()));
            }
        }
    }
    found.sort();
    found
}

fn back_up_or_restore(game: &Path, play: usize, states: &[Saved]) {
    use archivefs_core::save_snapshots::{history::default_closure_observer, kept_copies};
    let folders = kept_copies::Folders::in_use().unwrap();
    let observer = default_closure_observer();
    let copy = || {
        let mut copies = kept_copies::for_game(&folders, game, &[], &observer);
        assert_eq!(copies.len(), 1);
        copies.remove(0)
    };
    match play {
        0 => {
            let made = kept_copies::back_up(&folders, &copy().folder, &observer).unwrap();
            println!(
                "backed up {} bytes",
                made.snapshot.manifest.source_size_bytes
            );
        }
        1 => {
            assert_ne!(states[0], states[1], "the second play saved something");
            let backup = copy().backups[0].snapshot.clone();
            let preview = kept_copies::preview(&folders, &backup, &observer).unwrap();
            assert!(preview.ready(), "{:?}", preview.refusals);
            println!("restore replaces {:?}", preview.files_to_replace);
            // A restore that cannot change one disk changes none.
            let disks: Vec<PathBuf> = fs::read_dir(&copy().folder)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_dir())
                .collect();
            if disks.len() > 1 {
                use std::os::unix::fs::PermissionsExt;
                let mode = |bits| fs::Permissions::from_mode(bits);
                fs::set_permissions(&disks[1], mode(0o500)).unwrap();
                let failed = kept_copies::restore(&folders, &backup, &preview, &observer);
                fs::set_permissions(&disks[1], mode(0o700)).unwrap();
                println!("with one disk locked: {}", failed.unwrap_err());
                assert_eq!(saved(&folders.copies), states[1], "no disk was changed");
            }
            let preview = kept_copies::preview(&folders, &backup, &observer).unwrap();
            assert!(preview.ready(), "{:?}", preview.refusals);
            let journal = kept_copies::restore(&folders, &backup, &preview, &observer).unwrap();
            let restored = saved(&folders.copies);
            assert_eq!(restored, states[0], "the first play's progress is back");
            kept_copies::undo(&journal, &observer).unwrap();
            assert_eq!(saved(&folders.copies), states[1], "Undo: the second play's");
            let preview = kept_copies::preview(&folders, &backup, &observer).unwrap();
            kept_copies::restore(&folders, &backup, &preview, &observer).unwrap();
            println!("restored, undone and restored again");
        }
        _ => println!("played on from the restored copy"),
    }
}

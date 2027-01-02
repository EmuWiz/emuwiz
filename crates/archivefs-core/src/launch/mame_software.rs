//! MAME software-list launching for computers and consoles that have no
//! libretro core: Acorn Archimedes, Acorn Electron and Casio Loopy.
//!
//! Planning only. Given a platform, one media file and the folders MAME reads
//! ROM sets from, it names the MAME machine, the media option and the BIOS
//! zip the player must supply, and it reports exactly which zip is missing.
//! Nothing here runs MAME, opens an archive or reads a BIOS: presence is a
//! file-name check, so the plan is testable without any firmware.
//!
//! Machine and BIOS names were read from MAME 0.264 (`-listroms`, run in an
//! isolated profile) and its `hash/*.xml` software lists, 2026-12-15.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// One platform MAME plays through a machine plus a media slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftwareMachine {
    /// Canonical platform name as stored in the library.
    pub platform: &'static str,
    /// MAME machine (driver) shortname.
    pub machine: &'static str,
    /// The zip the player must supply (without `.zip`), found in a ROM path.
    /// Empty for a machine that has no system ROM at all.
    pub bios_set: &'static str,
    /// MAME software lists that hold this platform's titles.
    pub software_lists: &'static [&'static str],
}

pub const SOFTWARE_MACHINES: &[SoftwareMachine] = &[
    SoftwareMachine {
        platform: "Acorn Archimedes",
        machine: "aa310",
        bios_set: "aa310",
        software_lists: &["archimedes", "archimedes_hdd", "archimedes_rom"],
    },
    SoftwareMachine {
        platform: "Acorn Electron",
        machine: "electron",
        bios_set: "electron",
        software_lists: &[
            "electron_cass",
            "electron_flop",
            "electron_rom",
            "electron_cart",
        ],
    },
    SoftwareMachine {
        platform: "CasioLoopy",
        machine: "casloopy",
        bios_set: "casloopy",
        software_lists: &["casloopy"],
    },
    // Measured with the installed MAME's `-listroms`: no ROMs required.
    SoftwareMachine {
        platform: "VC 4000",
        machine: "vc4000",
        bios_set: "",
        software_lists: &["vc4000"],
    },
    SoftwareMachine {
        platform: "Apple IIGS",
        machine: "apple2gs",
        bios_set: "apple2gs",
        software_lists: &[
            "apple2gs_flop_clcracked",
            "apple2gs_flop_orig",
            "apple2gs_flop_misc",
        ],
    },
    SoftwareMachine {
        platform: "Sega Beena",
        machine: "beena",
        bios_set: "beena",
        software_lists: &["sega_beena_cart"],
    },
];

#[must_use]
pub fn machine_for_platform(platform: &str) -> Option<&'static SoftwareMachine> {
    SOFTWARE_MACHINES
        .iter()
        .find(|m| m.platform.eq_ignore_ascii_case(platform))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoftwarePlanError {
    UnsupportedPlatform,
    /// The file type is not one this machine can load.
    UnsupportedMedia(String),
    /// The player must supply this BIOS zip (e.g. `aa310.zip`).
    MissingBios(String),
}

impl SoftwarePlanError {
    /// Plain-English explanation for the player.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UnsupportedPlatform => {
                "MAME does not play this system through EmuWiz yet.".into()
            }
            Self::UnsupportedMedia(ext) => {
                format!("EmuWiz does not know how to load a .{ext} file on this system with MAME.")
            }
            Self::MissingBios(zip) => format!(
                "MAME needs the system ROM file {zip} for this system. Put it in your MAME ROM folder and try again."
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftwareLaunch {
    pub machine: &'static str,
    /// Arguments after the executable, media path last-but-options included.
    pub arguments: Vec<OsString>,
}

/// Which MAME media slot a file goes into, by extension.
fn media_option(platform: &str, extension: &str) -> Option<&'static str> {
    let ext = extension.to_ascii_lowercase();
    match platform {
        "Acorn Archimedes" => match ext.as_str() {
            "adf" | "adl" | "ads" | "adm" | "dsk" | "img" | "zip" => Some("-flop1"),
            "hdf" | "chd" => Some("-hard1"),
            _ => None,
        },
        "Acorn Electron" => match ext.as_str() {
            "uef" | "csw" | "wav" | "tzx" => Some("-cass"),
            "ssd" | "dsd" | "adf" | "adl" | "dsk" | "zip" => Some("-flop1"),
            "rom" | "bin" => Some("-cart1"),
            _ => None,
        },
        "CasioLoopy" => match ext.as_str() {
            "bin" | "rom" | "zip" => Some("-cart"),
            _ => None,
        },
        "VC 4000" => match ext.as_str() {
            "bin" | "rom" | "zip" => Some("-cart"),
            "pgm" | "tvc" => Some("-quik"),
            _ => None,
        },
        // The 3.5-inch drives are slots 3 and 4; only they take a 2MG.
        "Apple IIGS" => (ext == "2mg").then_some("-flop3"),
        "Sega Beena" => matches!(ext.as_str(), "bin" | "zip").then_some("-cart"),
        _ => None,
    }
}

/// Largest ZIP looked into here; these systems' games are far smaller.
const MAX_ZIP_BYTES: u64 = 64 * 1024 * 1024;

/// Whether the open `file`, named `path`, is a game MAME's machine for
/// `platform` takes: a file for one of its slots, or a ZIP holding exactly one
/// file, for the slot a ZIP is put in (MAME opens the ZIP itself). Reads at
/// most the ZIP's list of files.
pub(crate) fn takes_game(file: &std::fs::File, path: &Path, platform: &str) -> bool {
    let Some(machine) = machine_for_platform(platform) else {
        return false;
    };
    let option_of = |name: &Path| {
        media_option(
            machine.platform,
            name.extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default(),
        )
    };
    let Some(option) = option_of(path) else {
        return false;
    };
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    {
        return true;
    }
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_ZIP_BYTES)
    {
        return false;
    }
    let Some(archive) = file
        .try_clone()
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
    else {
        return false;
    };
    // A name that cannot be read is a file nobody can judge.
    let Ok(names) = archive.file_names().collect::<Result<Vec<_>, _>>() else {
        return false;
    };
    let mut files = names.iter().filter(|name| !name.ends_with('/'));
    let (Some(only), None) = (files.next(), files.next()) else {
        return false;
    };
    let only = Path::new(only.as_ref());
    !only
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        && option_of(only) == Some(option)
}

/// BIOS zips from `bios_set` that no folder in `rom_paths` contains.
#[must_use]
pub fn missing_bios(machine: &SoftwareMachine, rom_paths: &[PathBuf]) -> Option<String> {
    if machine.bios_set.is_empty() {
        return None;
    }
    let zip = format!("{}.zip", machine.bios_set);
    let present = rom_paths.iter().any(|dir| {
        let file = dir.join(&zip);
        std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
    });
    (!present).then_some(zip)
}

/// Plan one launch. `media` is passed to MAME as a single argument and is
/// never expanded, copied or opened here.
pub fn plan_software_launch(
    platform: &str,
    media: &Path,
    rom_paths: &[PathBuf],
) -> Result<SoftwareLaunch, SoftwarePlanError> {
    let machine = machine_for_platform(platform).ok_or(SoftwarePlanError::UnsupportedPlatform)?;
    let extension = media
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_string();
    let option = media_option(machine.platform, &extension)
        .ok_or(SoftwarePlanError::UnsupportedMedia(extension))?;
    if let Some(zip) = missing_bios(machine, rom_paths) {
        return Err(SoftwarePlanError::MissingBios(zip));
    }
    let mut arguments: Vec<OsString> = vec![machine.machine.into()];
    // Electron disks need the Plus 3 disc interface.
    if machine.platform == "Acorn Electron" && option == "-flop1" {
        arguments.push("-exp".into());
        arguments.push("plus3".into());
    }
    arguments.push(option.into());
    arguments.push(media.as_os_str().to_os_string());
    Ok(SoftwareLaunch {
        machine: machine.machine,
        arguments,
    })
}

/// What the player sees for one of these systems before pressing Play.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoftwareSetup {
    /// MAME and the system's ROM file are both in place.
    Ready,
    /// No MAME program was found.
    MameMissing,
    /// MAME is there but this system's ROM zip is not in any ROM folder.
    BiosMissing(String),
}

impl SoftwareSetup {
    /// Plain words for the player; `None` when nothing is wrong.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Ready => None,
            Self::MameMissing => Some(
                "MAME plays this system, and EmuWiz could not find MAME. Install or set up MAME first.".into(),
            ),
            Self::BiosMissing(zip) => Some(SoftwarePlanError::MissingBios(zip.clone()).message()),
        }
    }
}

/// The setup state for `platform`, or `None` when MAME does not play it this way.
#[must_use]
pub fn setup_for(
    platform: &str,
    executable: Option<&Path>,
    rom_paths: &[PathBuf],
) -> Option<SoftwareSetup> {
    let machine = machine_for_platform(platform)?;
    if executable.is_none() {
        return Some(SoftwareSetup::MameMissing);
    }
    Some(match missing_bios(machine, rom_paths) {
        Some(zip) => SoftwareSetup::BiosMissing(zip),
        None => SoftwareSetup::Ready,
    })
}

/// The absolute ROM folders named by `rompath` in the player's `mame.ini`
/// (read only, never changed). Empty when the file is absent or unreadable.
#[must_use]
pub fn configured_rom_paths(home: &Path) -> Vec<PathBuf> {
    use crate::emulator_environment::mame::{
        MameProfileInspection, inspect_mame_profile, user_mame_config_path,
    };
    let fs = crate::emulator_environment::HostReadOnlyFilesystem;
    match inspect_mame_profile(&fs, &user_mame_config_path(home)) {
        MameProfileInspection::Present(profile) => profile
            .rompath
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect(),
        _ => Vec::new(),
    }
}

/// Everything needed to start one game, checked just before it starts.
pub fn start_command(
    platform: &str,
    media: &Path,
    executable: &Path,
    rom_paths: &[PathBuf],
) -> Result<crate::launch::process_spawn::PreparedProcessCommand, String> {
    let program = std::fs::symlink_metadata(executable)
        .map_err(|_| "MAME is no longer where EmuWiz found it.".to_string())?;
    if program.file_type().is_symlink() || !program.is_file() {
        return Err("The MAME program is not a regular file.".into());
    }
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&program.permissions()) & 0o111 == 0 {
        return Err("The MAME program is not allowed to run.".into());
    }
    let game = std::fs::symlink_metadata(media)
        .map_err(|_| "The game file is no longer available.".to_string())?;
    if game.file_type().is_symlink() || !game.is_file() {
        return Err("The game file is not a regular file.".into());
    }
    let folders: Vec<&PathBuf> = rom_paths
        .iter()
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
                && !path.to_string_lossy().contains(';')
        })
        .collect();
    let mut arguments: Vec<OsString> = match folders.split_first() {
        Some((first, rest)) => {
            let extra: Vec<PathBuf> = rest.iter().map(|path| (*path).clone()).collect();
            vec![
                "-rompath".into(),
                crate::arcade_mame_routing::rompath_argument(first, &extra),
            ]
        }
        // A machine without system ROMs needs no ROM folder.
        None if machine_for_platform(platform).is_some_and(|m| m.bios_set.is_empty()) => Vec::new(),
        None => return Err("MAME has no ROM folder set up.".into()),
    };
    let plan = plan_software_launch(platform, media, rom_paths).map_err(|e| e.message())?;
    arguments.extend(plan.arguments);
    Ok(crate::launch::process_spawn::PreparedProcessCommand {
        executable: executable.to_path_buf(),
        arguments,
        working_directory: None,
    })
}

/// Starts the checked command. Never kills or restarts it.
pub fn spawn_software(
    command: &crate::launch::process_spawn::PreparedProcessCommand,
) -> std::io::Result<crate::launch::process_spawn::WatchedProcess> {
    crate::launch::process_spawn::spawn_watched_process(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom_dir_with(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for n in names {
            std::fs::write(dir.path().join(n), b"fixture, not a real BIOS").unwrap();
        }
        dir
    }

    fn args(l: &SoftwareLaunch) -> Vec<String> {
        l.arguments
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn archimedes_disk_launches_on_the_aa310_with_the_floppy_option() {
        let roms = rom_dir_with(&["aa310.zip"]);
        let plan = plan_software_launch(
            "Acorn Archimedes",
            Path::new("/games/Agressor (United Kingdom).adf"),
            &[roms.path().to_path_buf()],
        )
        .unwrap();
        assert_eq!(
            args(&plan),
            ["aa310", "-flop1", "/games/Agressor (United Kingdom).adf"]
        );
    }

    #[test]
    fn electron_disks_get_the_plus3_and_tapes_do_not() {
        let roms = rom_dir_with(&["electron.zip"]);
        let paths = [roms.path().to_path_buf()];
        let disk =
            plan_software_launch("Acorn Electron", Path::new("/g/Elite.ssd"), &paths).unwrap();
        assert_eq!(
            args(&disk),
            ["electron", "-exp", "plus3", "-flop1", "/g/Elite.ssd"]
        );
        let tape =
            plan_software_launch("Acorn Electron", Path::new("/g/Elite.uef"), &paths).unwrap();
        assert_eq!(args(&tape), ["electron", "-cass", "/g/Elite.uef"]);
    }

    fn zip_of(path: &Path, names: &[&str]) {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for name in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&[7; 2048]).unwrap();
        }
        zip.finish().unwrap();
    }

    /// Seen in the window on 2027-01-02: a zipped VC 4000 game was refused
    /// before MAME was ever considered, because the system lists no format.
    #[test]
    fn a_zip_with_one_game_for_the_machine_gets_a_content_key() {
        use crate::launch::unverified_media::platform_media_identity_fresh as key;
        let dir = tempfile::tempdir().unwrap();
        let zip = |name: &str, holds: &[&str]| {
            let path = dir.path().join(name);
            zip_of(&path, holds);
            path
        };
        let game = zip("Air-Sea Battle (Europe).zip", &["airseaba.bin"]);
        let found = key(&game, "VC 4000").unwrap();
        assert_eq!(found.platform_id, "VC 4000");
        assert!(crate::launch::unverified_media::is_unverified_key(
            &found.game_key
        ));
        assert!(key(&game, "CasioLoopy").is_some());
        // Not one of these machines, and no ZIP among its formats: as before.
        assert!(key(&game, "Videopac").is_none());
        // Two files, another kind of file, nothing, no ZIP at all, or a tape
        // in the ZIP of a machine that puts a ZIP in its disk drive.
        for (name, holds) in [
            ("two.zip", &["a.bin", "b.bin"][..]),
            ("text.zip", &["read.txt"]),
            ("nested.zip", &["a.zip"]),
            ("empty.zip", &[]),
        ] {
            assert!(key(&zip(name, holds), "VC 4000").is_none(), "{name}");
        }
        let broken = dir.path().join("broken.zip");
        std::fs::write(&broken, b"not a zip").unwrap();
        assert!(key(&broken, "VC 4000").is_none());
        assert!(key(&zip("tape.zip", &["Elite.uef"]), "Acorn Electron").is_none());
        assert!(key(&zip("disk.zip", &["Elite.ssd"]), "Acorn Electron").is_some());
        // A loose cartridge, and a changed file has another key.
        let loose = dir.path().join("a.bin");
        std::fs::write(&loose, [1; 2048]).unwrap();
        let first = key(&loose, "VC 4000").unwrap();
        std::fs::write(&loose, [2; 2048]).unwrap();
        assert_ne!(key(&loose, "VC 4000").unwrap(), first);
    }

    /// Started for real on 2027-01-01 (installed MAME, jailed): the VC 4000
    /// machine asks for no ROM zip and no ROM folder.
    #[cfg(unix)]
    #[test]
    fn vc4000_starts_without_any_system_rom_or_rom_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("mame");
        std::fs::write(&program, b"x").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let game = dir.path().join("Air-Sea Battle (Europe).zip");
        std::fs::write(&game, b"x").unwrap();
        assert_eq!(
            setup_for("VC 4000", Some(&program), &[]),
            Some(SoftwareSetup::Ready)
        );
        let command = start_command("VC 4000", &game, &program, &[]).unwrap();
        assert_eq!(
            command.arguments,
            [
                OsString::from("vc4000"),
                "-cart".into(),
                game.clone().into_os_string()
            ]
        );
        // A machine that does need its ROM zip still says so.
        assert!(start_command("Sega Beena", &game, &program, &[]).is_err());
    }

    #[test]
    fn iigs_disks_go_in_the_three_and_a_half_inch_drive_and_need_the_rom_zip() {
        let none = rom_dir_with(&[]);
        let roms = rom_dir_with(&["apple2gs.zip"]);
        let disk = Path::new("/g/Arkanoid.2mg");
        assert_eq!(
            plan_software_launch("Apple IIGS", disk, &[none.path().to_path_buf()]),
            Err(SoftwarePlanError::MissingBios("apple2gs.zip".into()))
        );
        let plan = plan_software_launch("Apple IIGS", disk, &[roms.path().to_path_buf()]).unwrap();
        assert_eq!(args(&plan), ["apple2gs", "-flop3", "/g/Arkanoid.2mg"]);
    }

    #[test]
    fn loopy_cartridge_uses_the_cart_slot() {
        let roms = rom_dir_with(&["casloopy.zip"]);
        let plan = plan_software_launch(
            "CasioLoopy",
            Path::new("/g/Game.bin"),
            &[roms.path().to_path_buf()],
        )
        .unwrap();
        assert_eq!(args(&plan), ["casloopy", "-cart", "/g/Game.bin"]);
    }

    #[test]
    fn a_missing_bios_names_the_exact_zip_in_plain_words() {
        let empty = rom_dir_with(&[]);
        let err = plan_software_launch(
            "Acorn Archimedes",
            Path::new("/g/x.adf"),
            &[empty.path().to_path_buf()],
        )
        .unwrap_err();
        assert_eq!(err, SoftwarePlanError::MissingBios("aa310.zip".into()));
        assert!(err.message().contains("aa310.zip"));
        assert!(!err.message().contains("BIOS_SET"));
    }

    #[test]
    fn unknown_media_and_platforms_are_refused_not_guessed() {
        let roms = rom_dir_with(&["aa310.zip"]);
        let paths = [roms.path().to_path_buf()];
        assert_eq!(
            plan_software_launch("Acorn Archimedes", Path::new("/g/x.exe"), &paths),
            Err(SoftwarePlanError::UnsupportedMedia("exe".into()))
        );
        assert_eq!(
            plan_software_launch("SNES", Path::new("/g/x.sfc"), &paths),
            Err(SoftwarePlanError::UnsupportedPlatform)
        );
    }

    #[test]
    fn a_symlinked_bios_does_not_count_as_present() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.zip");
        std::fs::write(&target, b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.path().join("casloopy.zip")).unwrap();
        let machine = machine_for_platform("CasioLoopy").unwrap();
        #[cfg(unix)]
        assert_eq!(
            missing_bios(machine, &[dir.path().to_path_buf()]),
            Some("casloopy.zip".into())
        );
    }

    #[test]
    fn setup_names_the_missing_program_or_zip_and_start_command_checks_files() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms");
        std::fs::create_dir(&roms).unwrap();
        let paths = vec![roms.clone()];
        let program = dir.path().join("mame");
        assert_eq!(
            setup_for("Acorn Archimedes", None, &paths),
            Some(SoftwareSetup::MameMissing)
        );
        let missing = setup_for("Acorn Archimedes", Some(&program), &paths).unwrap();
        assert_eq!(missing, SoftwareSetup::BiosMissing("aa310.zip".into()));
        assert!(missing.message().unwrap().contains("aa310.zip"));
        assert_eq!(setup_for("Amiga", Some(&program), &paths), None);

        std::fs::write(roms.join("aa310.zip"), b"x").unwrap();
        assert_eq!(
            setup_for("Acorn Archimedes", Some(&program), &paths),
            Some(SoftwareSetup::Ready)
        );
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        let game = dir.path().join("game.adf");
        std::fs::write(&game, b"d").unwrap();
        // Not executable yet.
        assert!(start_command("Acorn Archimedes", &game, &program, &paths).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            let command = start_command("Acorn Archimedes", &game, &program, &paths).unwrap();
            let args: Vec<String> = command
                .arguments
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args[0], "-rompath");
            assert_eq!(args[2], "aa310");
            assert!(args.contains(&"-flop1".to_string()));
            // A missing BIOS still stops the launch with the plain message.
            std::fs::remove_file(roms.join("aa310.zip")).unwrap();
            let error = start_command("Acorn Archimedes", &game, &program, &paths).unwrap_err();
            assert!(error.contains("aa310.zip"), "{error}");
        }
    }
}

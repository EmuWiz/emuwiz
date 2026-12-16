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
        _ => None,
    }
}

/// BIOS zips from `bios_set` that no folder in `rom_paths` contains.
#[must_use]
pub fn missing_bios(machine: &SoftwareMachine, rom_paths: &[PathBuf]) -> Option<String> {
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
}

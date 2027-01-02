//! MSX turbo R games in RetroArch's blueMSX.
//!
//! The turbo R is a machine of its own (another processor, other system
//! files), and its games say so or crash on an MSX2. blueMSX has the machine,
//! but starts an MSX2 unless its "MSX type" option says turbo R. That option
//! is set for the game's own private copy only, the way
//! [`super::pc8801_disk_saves`] sets its option: RetroArch reads an options
//! file named after the copy's folder, and no library folder has such a name.
//! The core's own options and `retroarch.cfg` are left as they are.
//!
//! Some packages ship fMSX under blueMSX's file name. fMSX has no turbo R, so
//! a core counts only when it holds blueMSX's own option.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::copy_settings::{Settings, copy_folder, read, value};
use super::game_working_copy::create_whole;
use crate::emulator_environment::retroarch::ProfileRef;

pub const PLATFORM: &str = "MSX turboR";
/// The core's file name without `_libretro.so`.
pub const CORE_STEM: &str = "bluemsx";
/// What the real one is called where installed cores are listed by name, so
/// that fMSX under its file name does not count for the turbo R.
pub const CORE_SHOWN: &str = "blueMSX";
/// RetroArch's folder for the core's options.
const CORE: &str = "blueMSX";
const OPTION: &str = "bluemsx_msxtype";
const OPTION_PREFIX: &str = "bluemsx_";
const MACHINE: &str = "MSXturboR";
/// Real builds are under 2 MB.
pub(crate) const MAX_CORE_BYTES: usize = 32 * 1024 * 1024;

/// What blueMSX's own turbo R machine (`Machines/MSXturboR/config.ini`) loads,
/// inside RetroArch's system folder. Without one of them the machine does not
/// start.
pub const SYSTEM_FILES: &[&str] = &[
    "Machines/MSXturboR/config.ini",
    "Machines/Shared Roms/MSXTR.ROM",
    "Machines/Shared Roms/MSXTREXT.ROM",
    "Machines/Shared Roms/MSXTRMUS.ROM",
    "Machines/Shared Roms/MSXTROPT.ROM",
    "Machines/Shared Roms/MSXKANJI.rom",
    "Machines/Shared Roms/MSXDOS23.ROM",
    "Machines/Shared Roms/KANJI.rom",
    "Machines/Shared Roms/XBASIC2.rom",
    "Machines/Shared Roms/MOONSOUND.rom",
];

/// Whether `library` is blueMSX itself and not fMSX under its name.
pub(crate) fn is_bluemsx(library: &[u8]) -> bool {
    library
        .windows(OPTION.len())
        .any(|part| part == OPTION.as_bytes())
}

/// [`is_bluemsx`] for the core file `library`. Reads the file: for a worker.
#[must_use]
pub fn core_has_turbo_r(library: &Path) -> bool {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(library)
        .and_then(|file| file.take(MAX_CORE_BYTES as u64).read_to_end(&mut bytes))
        .is_ok()
        && is_bluemsx(&bytes)
}

/// Sets the turbo R for the private copy `started`, or says why the game
/// cannot be started. Never leaves it to start as an MSX2.
pub(super) fn start_as_turbo_r(
    started: &Path,
    wanted: &ProfileRef,
    arguments: &[OsString],
) -> Result<(), String> {
    set_up(&Settings::of(wanted)?, started, arguments)
}

fn set_up(settings: &Settings, started: &Path, arguments: &[OsString]) -> Result<(), String> {
    let library = arguments
        .iter()
        .position(|argument| argument == "-L")
        .and_then(|at| arguments.get(at + 1))
        .map(PathBuf::from)
        .ok_or("RetroArch was given no core")?;
    let bytes = std::fs::read(&library)
        .map_err(|error| format!("{} could not be read: {error}", library.display()))?;
    if !is_bluemsx(&bytes) {
        return Err(format!(
            "{} is not blueMSX but another emulator under its name, and that one has no MSX turbo \
             R. Choose the RetroArch that has the real blueMSX core",
            library.display()
        ));
    }
    let system = settings.path_of("system_directory").ok_or(
        "RetroArch's settings do not name its system folder, so EmuWiz cannot tell whether the \
         MSX turbo R's system files are there. Set it in RetroArch (Settings > Directory > \
         System/BIOS)",
    )?;
    let missing: Vec<&str> = SYSTEM_FILES
        .iter()
        .copied()
        .filter(|file| !system.join(file).is_file())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "the MSX turbo R's own system files are not all there. Missing in {}: {}. They come \
             with the full blueMSX package (its Machines folder). EmuWiz cannot supply them",
            system.display(),
            missing.join(", ")
        ));
    }
    if !settings.on("game_specific_options", true) {
        return Err(
            "this game would start as an MSX2: RetroArch is set not to load options for one \
             folder. Turn on Settings > Configuration > \"Load Content-Specific Core Options \
             Automatically\" and try again"
                .into(),
        );
    }
    let copy = copy_folder(started).ok_or("this is not a game EmuWiz keeps a copy of")?;
    let folder = settings.core_folder(CORE)?;
    let is_turbo_r = |text: &str| value(text, OPTION).is_some_and(|set| set.starts_with(MACHINE));
    let refuse = |file: &Path| {
        format!(
            "this game would start as an MSX2: RetroArch's options in {} set another computer, \
             and EmuWiz does not change options that are already there. With RetroArch closed, \
             set {OPTION} = \"{MACHINE}\" in that file, or rename it and try again",
            file.display()
        )
    };
    // A game's own options come before its folder's.
    if let Some(own) = settings.game_options(CORE, started)?
        && let Some(text) = read(&own)?
    {
        return if is_turbo_r(&text) {
            Ok(())
        } else {
            Err(refuse(&own))
        };
    }
    let target = folder.join(format!("{copy}.opt"));
    if std::fs::symlink_metadata(&target).is_ok() {
        return if is_turbo_r(&read(&target)?.unwrap_or_default()) {
            Ok(())
        } else {
            Err(refuse(&target))
        };
    }
    // RetroArch reads this file instead of the core's options, so it starts
    // as a copy of them.
    let mut kept = settings.options(CORE, OPTION_PREFIX, &[OPTION])?;
    kept.push_str(&format!("{OPTION} = \"{MACHINE}\"\n"));
    std::fs::create_dir_all(&folder)
        .map_err(|error| error.to_string())
        .and_then(|()| create_whole(&target, kept.as_bytes()).map_err(|error| error.to_string()))
        .map_err(|error| format!("the MSX turbo R could not be chosen for this game: {error}"))
}

#[cfg(test)]
#[path = "msx_turbo_r_tests.rs"]
mod tests;

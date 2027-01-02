//! The first start of an emulator EmuWiz fetched as the only copy: it has no
//! settings until it was opened once, and Play needs them.
//!
//! EmuWiz makes none itself. It starts the fetched program without a game,
//! the same common way Play and the copies beside do, so the emulator writes
//! its settings in the ordinary folder. For that reason it never does so when
//! that folder already holds settings.

use std::path::Path;

use crate::emulator_download::{emulator_download_spec, managed_appimage_install};
use crate::launch::process_spawn::{PreparedProcessCommand, WatchedProcess, spawn_watched_process};
use crate::patch_manager as pm;

/// What Play's own finders say about an emulator's ordinary settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirstStartSettings {
    /// Play accepts them.
    Exist,
    /// There are none (yet).
    Missing,
    /// Something is there that the finder refuses (a link, an unreadable
    /// folder), or the question could not be asked: never treated as "none".
    CannotTell,
}

/// The answer over one finder's profiles. Settings of a Flatpak are not those
/// of a fetched program, so a folder left by a removed Flatpak counts neither
/// as settings nor as an obstacle.
macro_rules! over {
    ($profiles:expr, $flatpak:pat, $missing:pat) => {{
        let mut answer = FirstStartSettings::Missing;
        for profile in $profiles
            .iter()
            .filter(|profile| !matches!(profile.installation_type, $flatpak))
        {
            if profile.eligible {
                answer = FirstStartSettings::Exist;
                break;
            }
            if profile
                .blockers
                .iter()
                .any(|blocker| !matches!(blocker.kind, $missing))
            {
                answer = FirstStartSettings::CannotTell;
            }
        }
        answer
    }};
}

fn ppsspp(roots: &pm::PpssppProfileDiscoveryRoots) -> FirstStartSettings {
    use pm::{PpssppInstallationType as T, PpssppProfileBlockerKind as K};
    over!(
        pm::discover_ppsspp_profiles(roots).profiles,
        T::FlatpakUser,
        K::MissingConfiguration | K::MissingPpssppEvidence
    )
}

fn pcsx2(roots: &pm::Pcsx2ProfileDiscoveryRoots) -> FirstStartSettings {
    use pm::{Pcsx2InstallationType as T, Pcsx2ProfileBlockerKind as K};
    let Ok(found) = pm::discover_pcsx2_profiles(roots) else {
        return FirstStartSettings::CannotTell;
    };
    over!(
        found.profiles,
        T::FlatpakUser | T::FlatpakSystem,
        K::MissingConfiguration | K::MissingPcsx2Evidence
    )
}

fn rpcs3(roots: &pm::Rpcs3ProfileDiscoveryRoots) -> FirstStartSettings {
    use pm::{Rpcs3InstallationType as T, Rpcs3ProfileBlockerKind as K};
    over!(
        pm::discover_rpcs3_profiles(roots).profiles,
        T::FlatpakUser,
        K::MissingConfiguration | K::MissingRpcs3Evidence
    )
}

fn xemu(roots: &pm::XemuProfileDiscoveryRoots) -> FirstStartSettings {
    use pm::{XemuInstallationType as T, XemuProfileBlockerKind as K};
    over!(
        pm::discover_xemu_profiles(roots).profiles,
        T::FlatpakUser,
        K::MissingConfiguration | K::MissingXemuEvidence
    )
}

/// Whether the settings Play needs exist for `emulator` (PPSSPP, PCSX2, RPCS3
/// or xemu, any case), asked of the finders Play uses. Read-only.
#[must_use]
pub fn first_start_settings(emulator: &str) -> FirstStartSettings {
    let unknown = FirstStartSettings::CannotTell;
    match emulator.to_ascii_lowercase().as_str() {
        "ppsspp" => {
            pm::PpssppProfileDiscoveryRoots::from_environment().map_or(unknown, |r| ppsspp(&r))
        }
        "pcsx2" => {
            pm::Pcsx2ProfileDiscoveryRoots::from_environment().map_or(unknown, |r| pcsx2(&r))
        }
        "rpcs3" => {
            pm::Rpcs3ProfileDiscoveryRoots::from_environment().map_or(unknown, |r| rpcs3(&r))
        }
        "xemu" => pm::XemuProfileDiscoveryRoots::from_environment().map_or(unknown, |r| xemu(&r)),
        _ => unknown,
    }
}

/// Starts the copy of `emulator` EmuWiz fetched, without a game, so that it
/// makes its settings. Refused when there is no such copy or when settings
/// (or something EmuWiz cannot judge) are already there: asked again here, not
/// taken from what the page showed. The caller owns the returned process
/// (EmuWiz neither waits for it nor stops it).
pub fn open_fetched_once(data_root: &Path, emulator: &str) -> Result<WatchedProcess, String> {
    open_with(data_root, emulator, first_start_settings(emulator))
}

/// Opens the player's own copy so that it makes its settings, without a game.
/// Only its program is started; nothing is installed, chosen or changed.
pub fn open_own_copy_once(program: &Path) -> Result<WatchedProcess, String> {
    if !std::fs::symlink_metadata(program).is_ok_and(|found| found.is_file()) {
        return Err("Its program is not there any more, so nothing was started.".into());
    }
    spawn_watched_process(&PreparedProcessCommand {
        executable: program.to_path_buf(),
        arguments: Vec::new(),
        working_directory: None,
    })
    .map_err(|error| format!("It could not be started: {error}"))
}

fn open_with(
    data_root: &Path,
    emulator: &str,
    settings: FirstStartSettings,
) -> Result<WatchedProcess, String> {
    let id = emulator.to_ascii_lowercase();
    if !crate::emulator_coverage::is_bulk_fetchable(&id) {
        return Err("EmuWiz does not set this emulator up this way.".into());
    }
    let program = emulator_download_spec(&id)
        .and_then(|spec| managed_appimage_install(data_root, spec))
        .ok_or("The copy EmuWiz downloaded was not found, so nothing was started.")?;
    match settings {
        FirstStartSettings::Missing => {}
        FirstStartSettings::Exist => {
            return Err("It already has its settings, so it does not need this step.".into());
        }
        FirstStartSettings::CannotTell => {
            return Err(
                "There is a settings folder EmuWiz cannot use, so nothing was started.".into(),
            );
        }
    }
    spawn_watched_process(&PreparedProcessCommand {
        executable: program,
        arguments: Vec::new(),
        working_directory: None,
    })
    .map_err(|error| format!("It could not be started: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn a_copy_that_is_gone_or_only_a_link_is_not_opened() {
        let folder = tempfile::tempdir().unwrap();
        let gone = folder.path().join("PCSX2.AppImage");
        assert!(open_own_copy_once(&gone).is_err());
        std::os::unix::fs::symlink("/bin/true", &gone).unwrap();
        assert!(open_own_copy_once(&gone).is_err());
    }

    fn ppsspp_roots(home: &Path) -> pm::PpssppProfileDiscoveryRoots {
        pm::PpssppProfileDiscoveryRoots {
            home: home.to_path_buf(),
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        }
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn home() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(dir.path()).unwrap();
        (dir, path)
    }

    #[test]
    fn settings_are_missing_until_the_emulator_wrote_its_own_file() {
        let (_dir, home) = home();
        let roots = ppsspp_roots(&home);
        assert_eq!(ppsspp(&roots), FirstStartSettings::Missing);
        // A first start that was broken off left folders but no settings.
        fs::create_dir_all(home.join(".config/ppsspp/PSP/SYSTEM")).unwrap();
        assert_eq!(ppsspp(&roots), FirstStartSettings::Missing);
        write(
            home.join(".config/ppsspp/PSP/SYSTEM/ppsspp.ini"),
            "[General]\n",
        );
        assert_eq!(ppsspp(&roots), FirstStartSettings::Exist);
    }

    #[test]
    fn a_folder_left_by_a_removed_flatpak_is_not_the_fetched_copys_settings() {
        let (_dir, home) = home();
        write(
            home.join(".var/app/org.ppsspp.PPSSPP/config/ppsspp/PSP/SYSTEM/ppsspp.ini"),
            "[General]\n",
        );
        assert_eq!(ppsspp(&ppsspp_roots(&home)), FirstStartSettings::Missing);
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_folder_that_is_a_link_is_never_taken_for_no_settings() {
        let (_dir, home) = home();
        write(home.join("real/PSP/SYSTEM/ppsspp.ini"), "[General]\n");
        fs::create_dir_all(home.join(".config")).unwrap();
        std::os::unix::fs::symlink(home.join("real"), home.join(".config/ppsspp")).unwrap();
        assert_ne!(ppsspp(&ppsspp_roots(&home)), FirstStartSettings::Missing);
    }

    #[cfg(unix)]
    fn fetched(root: &Path, id: &str) -> PathBuf {
        let spec = emulator_download_spec(id).unwrap();
        let folder = root.join("emulators").join(spec.id);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("install.json"), "{}").unwrap();
        let program = folder.join(spec.installed_binary);
        // Written by another process: a file this one has open for writing
        // while a parallel test starts a program cannot be started.
        let made = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\nexit 0\n' > "$1" && chmod 755 "$1""#,
                "sh",
            ])
            .arg(&program)
            .status()
            .unwrap();
        assert!(made.success());
        program
    }

    #[cfg(unix)]
    #[test]
    fn only_a_fetched_copy_without_settings_is_started() {
        let (_dir, root) = home();
        let refused = |id: &str, settings| open_with(&root, id, settings).err().unwrap_or_default();
        // Nothing fetched: nothing is started, whatever else is installed.
        assert!(refused("ppsspp", FirstStartSettings::Missing).contains("was not found"));
        let program = fetched(&root, "ppsspp");
        assert!(refused("PPSSPP", FirstStartSettings::Exist).contains("already has its settings"));
        assert!(refused("PPSSPP", FirstStartSettings::CannotTell).contains("cannot use"));
        // An emulator Play would not start from this folder.
        assert!(refused("dolphin", FirstStartSettings::Missing).contains("does not set"));
        // Without the record of EmuWiz's own download it is not EmuWiz's copy.
        fs::remove_file(program.with_file_name("install.json")).unwrap();
        assert!(refused("ppsspp", FirstStartSettings::Missing).contains("was not found"));
    }

    #[cfg(unix)]
    #[test]
    fn each_of_the_four_fetched_emulators_can_be_opened_once() {
        for id in ["ppsspp", "pcsx2", "rpcs3", "xemu"] {
            let (_dir, root) = home();
            fetched(&root, id);
            let mut process = open_with(&root, id, FirstStartSettings::Missing).unwrap();
            let start = std::time::Instant::now();
            while process.poll().is_none() {
                assert!(
                    start.elapsed().as_secs() < 20,
                    "{id} never reported its end"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

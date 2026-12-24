//! Shared-process execution for the pure WHDLoad command plans.

use std::fs;
use std::io::Read;

use crate::launch::amiga_whdload_command::{
    AmigaWHDLoadCommand, AmigaWHDLoadCommandPlan, WhdloadLaunchTrainer, WhdloadPackageFormat,
    fsuae_whdload_args_value,
};
use crate::launch::process_spawn::{self, PreparedProcessCommand, WatchedProcess};
use crate::patch_manager::WHDLOAD_TRAINER_MAX_CONFIG_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaWHDLoadLaunchError {
    pub detail: String,
}

pub struct LaunchedAmigaWHDLoadProcess {
    pub pid: u32,
    pub command: PreparedProcessCommand,
    watched: WatchedProcess,
}

impl LaunchedAmigaWHDLoadProcess {
    pub fn poll(&mut self) -> Option<&process_spawn::ProcessExitReport> {
        self.watched.poll()
    }
    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }
}

fn prepared(command: &AmigaWHDLoadCommand) -> PreparedProcessCommand {
    PreparedProcessCommand {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
    }
}

fn regular_file(path: &std::path::Path, label: &str) -> Result<(), AmigaWHDLoadLaunchError> {
    let metadata = fs::symlink_metadata(path).map_err(|e| AmigaWHDLoadLaunchError {
        detail: format!("{label} unavailable: {e}"),
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AmigaWHDLoadLaunchError {
            detail: format!("{label} is not a safe regular file"),
        });
    }
    Ok(())
}

fn real_directory(path: &std::path::Path, label: &str) -> Result<(), AmigaWHDLoadLaunchError> {
    let metadata = fs::symlink_metadata(path).map_err(|e| AmigaWHDLoadLaunchError {
        detail: format!("{label} unavailable: {e}"),
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AmigaWHDLoadLaunchError {
            detail: format!("{label} is not a real folder"),
        });
    }
    Ok(())
}

/// How long Play waits for the folders with the Kickstart files.
const KICKSTART_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// What this start needs is looked at anew, and the files to hand over are
/// read once more. A drive that does not answer ends the start, not EmuWiz.
fn amiberry_kickstart_arguments(
    command: &AmigaWHDLoadCommand,
) -> Result<Vec<std::ffi::OsString>, AmigaWHDLoadLaunchError> {
    use super::amiberry_whdload_helpers::{HelperCheck, KickstartPlaces, check_amiberry_helpers};
    let refused = |detail: &str| AmigaWHDLoadLaunchError {
        detail: detail.into(),
    };
    let places = KickstartPlaces::reader();
    let (settings, package, slave, executable) = (
        command.profile_configuration.clone(),
        command.target.clone(),
        command.slave.clone(),
        command.executable.clone(),
    );
    let (sender, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let start =
            check_amiberry_helpers(&settings, &package, &slave, Some(&executable), &places());
        let same = start.still_the_same();
        let _ = sender.send((start, same));
    });
    let Ok((start, same)) = answer.recv_timeout(KICKSTART_PATIENCE) else {
        return Err(refused(
            "The drive with your Kickstart files did not answer, so the game was not started. \
             Check the drive and press Play again.",
        ));
    };
    if let HelperCheck::Missing(detail) = &start.check {
        return Err(refused(detail));
    }
    if !same {
        return Err(refused(
            "A Kickstart file changed while EmuWiz was starting the game. Press Play again.",
        ));
    }
    Ok(start.arguments())
}

pub fn preflight_amiga_whdload_launch(
    plan: &AmigaWHDLoadCommandPlan,
) -> Result<PreparedProcessCommand, AmigaWHDLoadLaunchError> {
    let command = plan
        .command
        .as_ref()
        .ok_or_else(|| AmigaWHDLoadLaunchError {
            detail: super::amiga_whdload_command::blocked_message(&plan.blockers),
        })?;
    regular_file(&command.executable, "emulator executable")?;
    regular_file(&command.profile_configuration, "WHDLoad emulator profile")?;
    match command.target_format {
        // A package reached through a library link (the file itself, or a
        // linked folder above it) must pass the shared link gate; the
        // emulator is still given the row path. An installed folder, which
        // the game writes into, stays strict.
        WhdloadPackageFormat::Lha => {
            match crate::launch::linked_content::linked_file_identity(&command.target) {
                Some(linked) => {
                    linked.map_err(|detail| AmigaWHDLoadLaunchError {
                        detail: format!("verified WHDLoad package unavailable: {detail}"),
                    })?;
                }
                None => regular_file(&command.target, "verified WHDLoad package")?,
            }
        }
        WhdloadPackageFormat::InstalledDirectory => {
            real_directory(&command.target, "installed WHDLoad folder")?;
            regular_file(
                &command.target.join(&command.selected_slave),
                "selected WHDLoad slave",
            )?;
        }
    }
    // Looked at again here: the file may have gone since the page said "ready".
    let mut ready = prepared(command);
    if command.emulator == crate::patch_manager::AmigaEmulatorKind::Amiberry {
        let handed_over = amiberry_kickstart_arguments(command)?;
        // Before `--autoload`, which makes the Amiga ready with what it knows.
        let at = ready
            .arguments
            .iter()
            .position(|argument| argument == "--autoload")
            .unwrap_or(0);
        ready.arguments.splice(at..at, handed_over);
    }
    if let Some(trainer) = command.trainer.as_ref().filter(|t| !t.is_empty()) {
        verify_trainer(command, trainer)?;
        // Defence in depth for a caller-constructed command or stale candidate
        // plan. Valid bytes and argv do not establish an emulator consumer.
        return Err(AmigaWHDLoadLaunchError {
            detail: super::amiga_whdload_command::WHDLOAD_TRAINER_RUNTIME_UNSUPPORTED.into(),
        });
    }
    if command.emulator == crate::patch_manager::AmigaEmulatorKind::FsUae {
        return Err(AmigaWHDLoadLaunchError { detail: "FS-UAE WHDLoad requires authorized isolated boot preparation; direct package spawning is unsupported".into() });
    }
    Ok(ready)
}

pub fn spawn_amiga_whdload(
    command: PreparedProcessCommand,
) -> Result<LaunchedAmigaWHDLoadProcess, AmigaWHDLoadLaunchError> {
    let watched =
        process_spawn::spawn_watched_process(&command).map_err(|e| AmigaWHDLoadLaunchError {
            detail: format!("could not spawn WHDLoad emulator: {e}"),
        })?;
    let pid = watched.pid;
    Ok(LaunchedAmigaWHDLoadProcess {
        pid,
        command,
        watched,
    })
}

pub fn preflight_and_launch_amiga_whdload(
    plan: &AmigaWHDLoadCommandPlan,
) -> Result<LaunchedAmigaWHDLoadProcess, AmigaWHDLoadLaunchError> {
    #[cfg(target_os = "linux")]
    if let Some(command) = plan
        .command
        .as_ref()
        .filter(|c| c.emulator == crate::patch_manager::AmigaEmulatorKind::FsUae)
    {
        let blocked = |detail: String| AmigaWHDLoadLaunchError { detail };
        let request = command
            .boot_request
            .as_ref()
            .ok_or_else(|| blocked("Missing WHDLoad boot request".into()))?;
        // Derive storage from exact identity, never caller-supplied evidence.
        // Also detect saved values enabled since a previously plain plan.
        let canonical =
            super::amiga_whdload_trainer_launch::plan_fsuae_boot_with_saved_trainers(request);
        if canonical.command.as_ref() != Some(command) {
            return Err(blocked(
                "WHDLoad plan changed or trainer activation refused".into(),
            ));
        }
        let approval = request.boot.as_ref().map_err(|e| blocked(e.clone()))?;
        let prepared = super::fsuae_whdload_boot::prepare_boot_with_trainer(
            request,
            approval,
            command.trainer.as_ref(),
        )
        .map_err(blocked)?;
        let (command, watched) = prepared.spawn().map_err(blocked)?;
        let pid = watched.pid;
        return Ok(LaunchedAmigaWHDLoadProcess {
            pid,
            command,
            watched,
        });
    }
    spawn_amiga_whdload(preflight_amiga_whdload_launch(plan)?)
}

/// Largest slave file hashed when re-proving a trainer selection.
const MAX_SLAVE_BYTES: u64 = 16 * 1024 * 1024;

/// SHA-256 of a regular file, opened without following a final symlink and
/// checked on the opened handle, read with a size bound.
fn bounded_sha256(
    path: &std::path::Path,
    label: &str,
    limit: u64,
) -> Result<String, AmigaWHDLoadLaunchError> {
    use std::os::unix::fs::OpenOptionsExt;
    let unavailable = |e: std::io::Error| AmigaWHDLoadLaunchError {
        detail: format!("{label} unavailable: {e}"),
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(unavailable)?;
    if !file.metadata().map_err(unavailable)?.is_file() {
        return Err(AmigaWHDLoadLaunchError {
            detail: format!("{label} is not a safe regular file"),
        });
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| AmigaWHDLoadLaunchError {
            detail: format!("{label} unreadable: {e}"),
        })?;
    if bytes.len() as u64 > limit {
        return Err(AmigaWHDLoadLaunchError {
            detail: format!("{label} is larger than the bounded trainer check allows"),
        });
    }
    use sha2::Digest;
    Ok(sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Proves the saved trainer options a command carries are still exactly what
/// was planned: the bound slave is the command's selected slave and still has
/// the SHA-256 the options were checked against, the option file still holds
/// the bytes that were read, and the command carries precisely the expected
/// `--x-whdload-args` value. A stale or tampered selection is refused before
/// anything is spawned.
fn verify_trainer(
    command: &AmigaWHDLoadCommand,
    trainer: &WhdloadLaunchTrainer,
) -> Result<(), AmigaWHDLoadLaunchError> {
    if command.target_format != WhdloadPackageFormat::InstalledDirectory
        || trainer.slave_path != command.target.join(&command.selected_slave)
    {
        return Err(AmigaWHDLoadLaunchError {
            detail: "the saved trainer options are not bound to the slave this command runs".into(),
        });
    }
    let slave = bounded_sha256(&trainer.slave_path, "WHDLoad slave", MAX_SLAVE_BYTES)?;
    if !slave.eq_ignore_ascii_case(trainer.slave_sha256.trim()) {
        return Err(AmigaWHDLoadLaunchError {
            detail: "the slave changed since the trainer options were read; plan the launch again"
                .into(),
        });
    }
    let option_file = bounded_sha256(
        &trainer.option_file,
        "trainer option file",
        WHDLOAD_TRAINER_MAX_CONFIG_BYTES as u64,
    )?;
    if !option_file.eq_ignore_ascii_case(trainer.option_file_sha256.trim()) {
        return Err(AmigaWHDLoadLaunchError {
            detail: "the trainer option file changed since it was read; plan the launch again"
                .into(),
        });
    }
    let expected = std::ffi::OsString::from(format!(
        "--x-whdload-args={}",
        fsuae_whdload_args_value(&command.selected_slave, Some(trainer))
    ));
    if !command.arguments.contains(&expected) {
        return Err(AmigaWHDLoadLaunchError {
            detail: "the launch command does not carry the saved trainer options".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::amiga_whdload_command::tests::input;
    use crate::patch_manager::AmigaEmulatorKind;
    #[test]
    fn executor_receives_exact_planner_argv_without_shell() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("My Game.lha");
        let configuration = temp.path().join("profile.uae");
        fs::write(&package, b"verified package fixture").unwrap();
        fs::write(&configuration, b"profile fixture").unwrap();
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.target.as_mut().unwrap().package_path = package;
        value.profile.configuration = Some(configuration);
        // A real regular file: the preflight refuses symlinks, and /bin/true is
        // one on distributions whose coreutils is a multicall binary.
        let emulator = temp.path().join("amiberry");
        fs::write(&emulator, b"emulator fixture").unwrap();
        value.profile.executable = Some(emulator);
        let plan =
            crate::launch::amiga_whdload_command::build_amiberry_whdload_command_plan(&value);
        let command = plan.command.as_ref().unwrap();
        assert_eq!(
            preflight_amiga_whdload_launch(&plan).unwrap().arguments,
            command.arguments
        );
    }

    #[test]
    fn a_kickstart_from_the_bios_folder_goes_before_the_game_and_into_no_log() {
        use crate::launch::amiberry_kickstarts::made_up_rom;
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = temp.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            folder
        };
        let boot = folder("WHDBoot");
        fs::write(boot.join("WHDLoad"), b"made up").unwrap();
        let configuration = temp.path().join("amiberry.conf");
        fs::write(
            &configuration,
            format!(
                "whdboot_path={}\nrom_path={}\n",
                boot.display(),
                folder("ROMs").display()
            ),
        )
        .unwrap();
        let bios = folder("My drive/[BIOS] (all)");
        let rom = bios.join("Kick 3.1 [A1200] (v40).rom");
        fs::write(&rom, made_up_rom(512 * 1024, 0x1483_a091)).unwrap();
        crate::bios_folder::remember(Some(&bios)).unwrap();
        let package = temp.path().join("My Game (Europe) [v1].lha");
        fs::write(&package, b"verified package fixture").unwrap();
        let emulator = temp.path().join("Amiberry-8.5.0-x86_64.AppImage");
        fs::write(&emulator, b"emulator fixture").unwrap();
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.target.as_mut().unwrap().package_path = package.clone();
        value.profile.configuration = Some(configuration.clone());
        value.profile.executable = Some(emulator);
        let plan =
            crate::launch::amiga_whdload_command::build_amiberry_whdload_command_plan(&value);
        let shown = plan.command.as_ref().unwrap();
        assert!(!shown.preview.contains("kickstart_rom_file"));
        let started = preflight_amiga_whdload_launch(&plan).unwrap();
        crate::bios_folder::remember(None).unwrap();
        let mut handed = std::ffi::OsString::from("kickstart_rom_file=");
        handed.push(&rom);
        let kept: Vec<std::ffi::OsString> = vec![
            "--config".into(),
            configuration.into(),
            "--autoload".into(),
            package.into(),
        ];
        let mut expected = kept.clone();
        expected.splice(2..2, ["-s".into(), handed]);
        assert_eq!(started.arguments, expected);
        // The start log keeps the game and leaves the Kickstart out.
        assert_eq!(
            crate::launch::process_log::kept_arguments(&started.arguments),
            kept.iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_library_link_to_the_package_launches_and_a_broken_one_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("My Game.lha");
        let configuration = temp.path().join("profile.uae");
        fs::write(&real, b"verified package fixture").unwrap();
        fs::write(&configuration, b"profile fixture").unwrap();
        let library = temp.path().join("library");
        fs::create_dir(&library).unwrap();
        let link = library.join("My Game.lha");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.target.as_mut().unwrap().package_path = link.clone();
        value.profile.configuration = Some(configuration);
        let emulator = temp.path().join("amiberry");
        fs::write(&emulator, b"emulator fixture").unwrap();
        value.profile.executable = Some(emulator);
        let plan =
            crate::launch::amiga_whdload_command::build_amiberry_whdload_command_plan(&value);
        let command = plan.command.as_ref().unwrap();
        // The emulator is given the row (link) path, exactly as planned.
        assert_eq!(command.target, link);
        assert_eq!(
            preflight_amiga_whdload_launch(&plan).unwrap().arguments,
            command.arguments
        );
        assert_eq!(fs::read(&real).unwrap(), b"verified package fixture");
        // The link leads nowhere: refused with the cause.
        fs::remove_file(&real).unwrap();
        let refusal = preflight_amiga_whdload_launch(&plan).unwrap_err();
        assert!(refusal.detail.contains("not there"), "{}", refusal.detail);
    }

    #[test]
    fn fsuae_direct_preflight_refuses_without_private_boot_preparation() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("My Game.lha");
        let configuration = temp.path().join("fs-uae.conf");
        fs::write(&package, b"verified package fixture").unwrap();
        fs::write(&configuration, b"amiga_model = A1200\n").unwrap();
        let emulator = temp.path().join("fs-uae");
        fs::write(&emulator, b"emulator fixture").unwrap();
        let mut value = input(AmigaEmulatorKind::FsUae);
        value.target.as_mut().unwrap().package_path = package;
        value.profile.configuration = Some(configuration.clone());
        value.profile.executable = Some(emulator);
        let plan = crate::launch::amiga_whdload_command::build_fsuae_whdload_command_plan(&value);
        assert!(
            preflight_amiga_whdload_launch(&plan)
                .unwrap_err()
                .detail
                .contains("isolated boot preparation")
        );

        // Removed after planning, or replaced by something that is not a
        // regular file: the launch is refused, never sent without a config.
        fs::remove_file(&configuration).unwrap();
        assert!(preflight_amiga_whdload_launch(&plan).is_err());
        fs::create_dir(&configuration).unwrap();
        assert!(preflight_amiga_whdload_launch(&plan).is_err());
    }
}

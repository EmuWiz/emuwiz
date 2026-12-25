//! Starting an emulator the player registered ([`crate::custom_emulator`]).
//!
//! One argument list, no shell, no environment added: the program (or
//! `flatpak run <id>`), the player's arguments, and the game's path as exactly
//! one argument where `{game}` stands. Everything is checked again at the
//! moment of the start: the game is an absolute path to a regular file, the
//! program is still a regular executable file (or `flatpak` is on the path).
//! A program that is gone is said in words and nothing else is started; no
//! other emulator takes its place. The process is the ordinary watched
//! process, so ending, Stop and the one-time choice work as for every
//! emulator.
use super::process_spawn::{PreparedProcessCommand, WatchedProcess, spawn_watched_process};
use crate::custom_emulator::{CustomEmulator, Program, is_executable_file};
use std::path::{Path, PathBuf};

fn flatpak_on(path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_env?)
        .map(|dir| dir.join("flatpak"))
        .find(|candidate| is_executable_file(candidate))
}

/// The command for `game`, checked now. Nothing is started.
///
/// # Errors
/// In plain words, when the game or the program is not what was registered.
pub fn prepare(
    emulator: &CustomEmulator,
    game: &Path,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<PreparedProcessCommand, String> {
    if !game.is_absolute() || !std::fs::metadata(game).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "{} was not started: the game file is not there any more.",
            emulator.name
        ));
    }
    let (_, arguments) = emulator.command_for(game);
    let executable = match &emulator.program {
        Program::Executable { path } => {
            if !is_executable_file(path) {
                return Err(format!(
                    "{} was not started: its program ({}) is not there any more. Change it under Emulators, or choose another emulator for this game.",
                    emulator.name,
                    path.display()
                ));
            }
            path.clone()
        }
        Program::Flatpak { app_id } => flatpak_on(path_env).ok_or_else(|| {
            format!(
                "{} was not started: Flatpak is not installed, so {app_id} cannot run.",
                emulator.name
            )
        })?,
    };
    Ok(PreparedProcessCommand {
        executable,
        arguments,
        working_directory: None,
    })
}

/// Starts `emulator` with `game`.
///
/// # Errors
/// When [`prepare`] refuses, or the program cannot be started.
pub fn start(emulator: &CustomEmulator, game: &Path) -> Result<WatchedProcess, String> {
    let command = prepare(emulator, game, std::env::var_os("PATH").as_deref())?;
    spawn_watched_process(&command)
        .map_err(|error| format!("{} could not be started: {error}", emulator.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn emulator(program: Program, arguments: &[&str]) -> CustomEmulator {
        CustomEmulator {
            id: "stand-in".into(),
            name: "Stand-in".into(),
            copy_of: None,
            program,
            systems: vec!["NES".into()],
            extensions: vec!["nes".into()],
            arguments: arguments.iter().map(|a| (*a).to_owned()).collect(),
            settings_folder: None,
            same_folders: false,
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_game_is_one_argument_with_no_shell_and_a_gone_program_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = script(dir.path(), "emu", "#!/bin/sh\nexit 0\n");
        // A game name with spaces and shell characters stays ONE argument.
        let game = dir.path().join("a b; touch x $(y).nes");
        std::fs::write(&game, b"x").unwrap();
        let mine = emulator(Program::Executable { path: exe.clone() }, &["-f", "{game}"]);
        let command = prepare(&mine, &game, None).unwrap();
        assert_eq!(command.executable, exe);
        assert_eq!(
            command.arguments,
            vec![std::ffi::OsString::from("-f"), game.as_os_str().to_owned()]
        );
        assert!(command.working_directory.is_none());
        // Flatpak: `flatpak run <id> ...`, found on the path or said.
        let flat = emulator(
            Program::Flatpak {
                app_id: "org.example.Emu".into(),
            },
            &["{game}"],
        );
        let bin = tempfile::tempdir().unwrap();
        script(bin.path(), "flatpak", "#!/bin/sh\nexit 0\n");
        let command = prepare(&flat, &game, Some(bin.path().as_os_str())).unwrap();
        assert_eq!(command.arguments[..2], ["run", "org.example.Emu"]);
        assert!(prepare(&flat, &game, Some(dir.path().as_os_str())).is_err());
        // A gone game or program is said, nothing is started.
        assert!(prepare(&mine, &dir.path().join("gone.nes"), None).is_err());
        std::fs::remove_file(&exe).unwrap();
        let said = prepare(&mine, &game, None).unwrap_err();
        assert!(said.contains("not there any more"), "{said}");
    }

    #[test]
    fn a_stand_in_program_is_started_with_the_game_and_its_end_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let exe = script(
            dir.path(),
            "emu",
            &format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > '{}'\nexit 0\n",
                seen.display()
            ),
        );
        let game = dir.path().join("g.nes");
        std::fs::write(&game, b"x").unwrap();
        let mine = emulator(Program::Executable { path: exe }, &["{game}"]);
        let mut process = start(&mine, &game).unwrap();
        for _ in 0..200 {
            if process.poll().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            process
                .poll()
                .is_some_and(|r| r.status.as_ref().is_ok_and(|s| s.success()))
        );
        assert_eq!(
            std::fs::read(&seen).unwrap(),
            game.as_os_str().as_encoded_bytes()
        );
    }
}

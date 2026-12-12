//! What the selected RetroArch installation itself uses for every
//! provenance-critical setting a settings file leaves out (owner 2026-12-04).
//!
//! Nothing is built in. The installation is asked once: it is started in a
//! disposable folder (its HOME) with a settings file that names no critical
//! setting, no content, no window, sound, input, network or GameMode, runs a
//! few frames and exits, saving its settings on exit as it normally does.
//! Its rewrite is RetroArch's own value for each setting
//! ([`settings_check::Defaults`]). The result is sealed in the save-tracking
//! store under the SHA-256 of that RetroArch program, so each version is
//! measured once and a RetroArch update is measured again by itself, with no
//! new EmuWiz. An installation that cannot be measured has no defaults: a
//! left-out setting then stays refused (conservative protection).

use super::settings_check::Defaults;
use super::*;
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The measuring RetroArch's settings: no critical setting (a test checks),
/// and nothing that opens a window, plays sound, reads input or the network,
/// or asks GameMode for anything.
pub(super) const PROBE_SETTINGS: &str = "\
video_driver = \"null\"
audio_driver = \"null\"
audio_enable = \"false\"
input_driver = \"null\"
input_joypad_driver = \"null\"
microphone_driver = \"null\"
midi_driver = \"null\"
location_driver = \"null\"
camera_driver = \"null\"
gamemode_enable = \"false\"
menu_driver = \"rgui\"
network_cmd_enable = \"false\"
";

/// How long the measuring RetroArch may take (it needs about a second).
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// The largest rewrite read (RetroArch 1.22 writes about 110 KiB).
const PROBE_LIMIT: u64 = 4 * 1024 * 1024;
/// The sealed record kind. An EmuWiz from before it reads only its own kinds,
/// so it never sees these.
const DEFAULTS: &str = "defaults";

/// How to start the RetroArch installation being measured.
pub(super) enum Installation<'a> {
    /// A native RetroArch program.
    Native { executable: &'a Path },
    /// Flatpak RetroArch, started by `flatpak` from the user installation in
    /// `user_dir` (`None`: the system installation).
    Flatpak {
        flatpak: &'a Path,
        user_dir: Option<&'a Path>,
    },
}

#[derive(Serialize, Deserialize)]
struct DefaultsSeen {
    version: u32,
    /// `native:` or `flatpak:` and the SHA-256 of the RetroArch program.
    installation: String,
    defaults: Defaults,
}

/// The installation's sealed defaults, or (when `measure` is given and none
/// are sealed yet) measures, seals and returns them. `None` when they are
/// not known: nothing sealed and no measurement, or a measurement that
/// failed (told once as a diagnostic).
pub(super) fn installation_defaults(
    store: &store::Store,
    installation: &str,
    measure: Option<&Installation>,
) -> Option<Defaults> {
    let sealed = |store: &store::Store| -> Result<Option<Defaults>, String> {
        Ok(store
            .sealed::<DefaultsSeen>(DEFAULTS)?
            .into_iter()
            .find(|(seen, _)| seen.version == 1 && seen.installation == installation)
            .map(|(seen, _)| seen.defaults))
    };
    match sealed(store) {
        Ok(Some(defaults)) => return Some(defaults),
        Ok(None) => {}
        Err(why) => {
            diagnostic(format!(
                "RetroArch's own settings values are unreadable: {why}"
            ));
            return None;
        }
    }
    let measured = match self::measure(measure?) {
        Ok(defaults) => defaults,
        Err(why) => {
            diagnostic(format!(
                "RetroArch's own settings values could not be measured ({why}); a setting the settings file leaves out is treated as changed"
            ));
            return None;
        }
    };
    let name = format!("{}.{DEFAULTS}", &sha(installation.as_bytes())[..32]);
    let published = store.publish_sealed(
        &name,
        &DefaultsSeen {
            version: 1,
            installation: installation.to_string(),
            defaults: measured.clone(),
        },
    );
    // Another launch may have sealed the same installation first: use its
    // record, which is the one later checks read.
    match published {
        Ok(()) => Some(measured),
        Err(_) => sealed(store).ok().flatten(),
    }
}

/// The record key of a native RetroArch program with these bytes.
pub(super) fn native_installation(program_sha256: &str) -> String {
    format!("native:{program_sha256}")
}

/// The record key of an installed Flatpak RetroArch whose program (what its
/// sandbox runs) has these bytes.
pub(super) fn flatpak_installation(program_sha256: &str) -> String {
    format!("flatpak:{program_sha256}")
}

/// The command that starts the installation for the probe. A Flatpak is
/// given only the disposable folder (`host:reset` first, never `host`).
fn probe_command(
    installation: &Installation,
    text: &str,
    retroarch_arguments: &[String],
) -> Command {
    match installation {
        Installation::Native { executable } => {
            let mut command = Command::new(executable);
            command.env_clear().args(retroarch_arguments);
            command
        }
        Installation::Flatpak { flatpak, user_dir } => {
            let mut command = Command::new(flatpak);
            command
                .env_clear()
                .arg("run")
                .arg(if user_dir.is_some() {
                    "--user"
                } else {
                    "--system"
                })
                .args([
                    "--nofilesystem=host:reset",
                    &format!("--filesystem={text}"),
                    "--nodevice=all",
                    "--unshare=network",
                    "--nosocket=wayland",
                    "--nosocket=x11",
                    "--nosocket=pulseaudio",
                    "--nosocket=session-bus",
                    // Its Qt companion needs a display unless told otherwise.
                    "--env=QT_QPA_PLATFORM=offscreen",
                    crate::emulator_environment::retroarch::FLATPAK_APP_ID,
                ])
                .args(retroarch_arguments);
            if let Some(user_dir) = user_dir {
                // HOME is the disposable folder, so the person's own Flatpak
                // installation is named explicitly.
                command.env("FLATPAK_USER_DIR", user_dir);
            }
            command
        }
    }
}

/// Starts the installation in a disposable folder with [`PROBE_SETTINGS`]
/// and reads RetroArch's own rewrite of them.
pub(super) fn measure(installation: &Installation) -> Result<Defaults, String> {
    let scratch = tempfile::Builder::new()
        .prefix("emuwiz-retroarch-defaults-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let home = fs::canonicalize(scratch.path()).map_err(|e| e.to_string())?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let text = home
        .to_str()
        .filter(|t| !t.contains([':', ',', '=', '\n']))
        .ok_or("the disposable folder has a name Flatpak cannot be given")?
        .to_string();
    let settings = home.join("probe.cfg");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&settings)
        .and_then(|mut f| f.write_all(PROBE_SETTINGS.as_bytes()))
        .map_err(|e| e.to_string())?;
    let retroarch_arguments = [
        "--config".to_string(),
        format!("{text}/probe.cfg"),
        "--max-frames=3".to_string(),
    ];
    let mut command = probe_command(installation, &text, &retroarch_arguments);
    command
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Only what starting RetroArch needs: the session bus (its GameMode
    // client stops RetroArch without one) and, for Flatpak, the runtime
    // folder. No display, no XDG folders: those all follow HOME.
    if let Some(value) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        command.env("DBUS_SESSION_BUS_ADDRESS", value);
    }
    // The account's own runtime folder where the system keeps one; Flatpak
    // cannot start with a folder that is not a real runtime folder.
    let own = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
    if own.is_dir() {
        command.env("XDG_RUNTIME_DIR", own);
    } else if let Some(value) = std::env::var_os("XDG_RUNTIME_DIR") {
        command.env("XDG_RUNTIME_DIR", value);
    }
    // A program being replaced (a package update) is briefly busy.
    let mut tries = 0;
    let mut child = loop {
        match command.spawn() {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            spawned => break spawned.map_err(|e| e.to_string())?,
        }
    };
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > PROBE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("RetroArch did not finish".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if !status.success() {
        return Err(format!("RetroArch stopped with {status}"));
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&settings)
        .map_err(|e| e.to_string())?;
    let bytes = super::capture::read_up_to(&file, PROBE_LIMIT)?;
    if bytes.len() as u64 > PROBE_LIMIT {
        return Err("RetroArch's settings are larger than expected".into());
    }
    Defaults::from_rewrite(&bytes, &home)
}

#[cfg(test)]
mod tests {
    use super::super::settings_check::{MEASURED_NATIVE_1_21_0, measured};
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// A stand-in for a RetroArch program: a shell script.
    fn program(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("retroarch");
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The measuring RetroArch gets the disposable folder as HOME and
    /// working folder, only the measuring settings, and none of this
    /// process's display, settings-folder or loader variables; its rewrite,
    /// with the disposable HOME written in full, is read as RetroArch's own
    /// values.
    #[test]
    fn the_measuring_retroarch_runs_in_a_disposable_home_and_its_rewrite_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let rewrite = MEASURED_NATIVE_1_21_0.replace("~/", "$HOME/");
        let executable = program(
            dir.path(),
            &format!(
                "[ -n \"$DISPLAY$WAYLAND_DISPLAY$XDG_CONFIG_HOME$LD_PRELOAD\" ] && exit 3\n\
                 [ \"$1\" = --config ] && [ \"$2\" = \"$HOME/probe.cfg\" ] && [ \"$3\" = --max-frames=3 ] || exit 4\n\
                 [ \"$(pwd -P)\" = \"$HOME\" ] || exit 5\n\
                 grep -q '^video_driver = \"null\"$' \"$2\" || exit 6\n\
                 cat > \"$2\" <<EOF\n{rewrite}EOF\n"
            ),
        );
        let found = measure(&Installation::Native {
            executable: &executable,
        })
        .unwrap();
        assert_eq!(found, measured(MEASURED_NATIVE_1_21_0));
    }

    /// Acceptance on the test machine (owner 2026-12-04: native RetroArch
    /// 1.21.0 and Flatpak RetroArch 1.22.2): each installed RetroArch,
    /// measured by this code, gives the values recorded for it. Run by name
    /// with `--ignored`; it starts both installations.
    #[test]
    #[ignore = "starts the RetroArch installations on the test machine"]
    fn the_installed_retroarchs_measure_as_recorded() {
        use super::super::settings_check::MEASURED_FLATPAK_1_22_2;
        let native = measure(&Installation::Native {
            executable: Path::new("/usr/games/retroarch"),
        })
        .unwrap();
        assert_eq!(native, measured(MEASURED_NATIVE_1_21_0));
        // Tests run with an isolated HOME; the person's own Flatpak
        // installation is under their account's home folder.
        let account_home = unsafe {
            let entry = libc::getpwuid(libc::geteuid());
            assert!(!entry.is_null());
            PathBuf::from(std::ffi::OsStr::from_bytes(
                std::ffi::CStr::from_ptr((*entry).pw_dir).to_bytes(),
            ))
        };
        let user = account_home.join(".local/share/flatpak");
        let flatpak = measure(&Installation::Flatpak {
            flatpak: Path::new("/usr/bin/flatpak"),
            user_dir: Some(&user),
        })
        .unwrap();
        assert_eq!(flatpak, measured(MEASURED_FLATPAK_1_22_2));
    }

    /// No values from a RetroArch that failed or did not save its settings.
    #[test]
    fn a_failed_or_unsaved_measurement_gives_no_values() {
        let dir = tempfile::tempdir().unwrap();
        let failed = program(dir.path(), "exit 1\n");
        assert!(
            measure(&Installation::Native {
                executable: &failed
            })
            .is_err()
        );
        let dir = tempfile::tempdir().unwrap();
        let unsaved = program(dir.path(), "exit 0\n");
        let error = measure(&Installation::Native {
            executable: &unsaved,
        })
        .unwrap_err();
        assert!(error.contains("did not write its settings back"), "{error}");
    }

    /// The Flatpak probe is given only its disposable folder: `host:reset`
    /// comes first, never `--filesystem=host`, and the installation named is
    /// the user's (`--user`) or the system's (`--system`).
    #[test]
    fn the_flatpak_probe_is_given_only_its_disposable_folder() {
        let arguments = vec!["--config".to_string(), "/d/probe.cfg".to_string()];
        let user = Path::new("/home/p/.local/share/flatpak");
        for (user_dir, installation) in [(Some(user), "--user"), (None, "--system")] {
            let command = probe_command(
                &Installation::Flatpak {
                    flatpak: Path::new("/usr/bin/flatpak"),
                    user_dir,
                },
                "/d",
                &arguments,
            );
            let args: Vec<String> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(command.get_program(), "/usr/bin/flatpak");
            assert_eq!(args[0], "run");
            assert_eq!(args[1], installation);
            assert!(args.iter().any(|a| a == "--nofilesystem=host:reset"));
            assert!(args.iter().any(|a| a == "--filesystem=/d"));
            assert!(
                args.iter()
                    .all(|a| a != "--filesystem=host" && a != "--filesystem=home"),
                "{args:?}"
            );
            let reset = args.iter().position(|a| a == "--nofilesystem=host:reset");
            let grant = args.iter().position(|a| a == "--filesystem=/d");
            assert!(reset < grant, "the reset comes before the one grant");
            assert!(args.ends_with(&arguments), "RetroArch's own arguments last");
            let user_dir_env = command
                .get_envs()
                .find(|(k, _)| *k == "FLATPAK_USER_DIR")
                .and_then(|(_, v)| v);
            assert_eq!(user_dir_env.is_some(), user_dir.is_some());
        }
    }
}

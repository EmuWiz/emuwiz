//! Explore for ScummVM games: the player's own ScummVM opens the player's own
//! game folder in a throwaway sandbox, straight inside the discovery when the
//! list carries a saved starting point, or at the beginning with the steps
//! shown on screen when it does not.
//!
//! The sandbox holds system folders and the game (both read only) and one
//! session folder. The player's home, saves and ScummVM settings are not in
//! it at all, there is no network, and it closes when EmuWiz does.
//!
//! A recipe names `scummvm` as its core and gives, as options, the `engine`
//! and `game` ScummVM must recognise and the `identity-file` whose complete
//! SHA-1 is `rom_sha1`. `start-number` is the number the game's own makers
//! used to start at a chosen place, where a game has them. `core_version` is
//! the oldest ScummVM that can open the starting point: newer versions read
//! older saves, so the exact build is not required.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    Prepared, Refusal, ResearchRequest, Runner, disc_sha1, new_session_folder, read_capped,
    sha256_hex,
};
use crate::scummvm_detection::{detect_scummvm_directory_with_executable, scummvm_version};

/// The name a recipe uses for ScummVM.
pub(super) const SCUMMVM: &str = "scummvm";

/// The sandbox program. It comes with Flatpak and with most desktops.
const BWRAP: &str = "/usr/bin/bwrap";

/// The name of the one game in the session's settings, which also names its
/// save file.
const TARGET: &str = "explore";

/// The private settings with which Humongous Entertainment's own staff opened
/// the testing screens of these games. A recipe may set these and no others.
const DEVELOPER_SETTINGS: [&str; 7] = [
    "EatCheat",
    "FourthTime",
    "FoxTimesTwo",
    "IdRatherBe",
    "Speed",
    "SputmDebug",
    "WhosABigCheater",
];

/// `2.8.0` from `ScummVM 2.8.0 (Jan 14 2024)`, as numbers that compare.
fn version_numbers(text: &str) -> Option<Vec<u32>> {
    let word = text
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
    let digits: String = word
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let numbers: Vec<u32> = digits
        .split('.')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    (numbers.len() >= 2).then_some(numbers)
}

/// The file named `name` directly inside `folder`, whatever its letter case
/// (these games come from systems that ignore it).
fn file_in(folder: &Path, name: &str) -> Result<PathBuf, String> {
    std::fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
        .ok_or_else(|| format!("{name} is not in the game folder"))
}

/// The session's own ScummVM settings.
fn settings(scratch: &Path, engine: &str, game: &str) -> String {
    let root = scratch.display();
    format!(
        "[scummvm]\nversioninfo=2.8.0\nconfirm_exit=false\nupdates_check=0\nautosave_period=0\n\
         fullscreen=false\nsavepath={root}/saves\n\n\
         [{TARGET}]\nengineid={engine}\ngameid={game}\npath={root}/game\nsavepath={root}/saves\n\
         language=en\nsubtitles=true\n"
    )
}

/// What the sandbox shows the game, in the order `bwrap` applies it.
fn sandbox(
    scratch: &Path,
    game: &Path,
    program: &Path,
    env: &[(OsString, OsString)],
    no_input: bool,
) -> Vec<OsString> {
    let value = |key: &str| {
        env.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| PathBuf::from(v))
    };
    let mut args: Vec<OsString> = [
        "--die-with-parent",
        "--unshare-net",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--dev-bind",
        "/dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]
    .map(OsString::from)
    .into();
    if no_input {
        args.extend(["--tmpfs", "/dev/input"].map(OsString::from));
    }
    let mut show = |rule: &str, from: &Path, to: &Path| {
        args.push(rule.into());
        args.push(from.into());
        args.push(to.into());
    };
    show("--ro-bind", Path::new("/usr"), Path::new("/usr"));
    show("--ro-bind", Path::new("/etc"), Path::new("/etc"));
    let mut optional: Vec<PathBuf> = [
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/sys",
        "/run/udev",
        "/tmp/.X11-unix",
    ]
    .map(PathBuf::from)
    .into();
    // Only the display and sound sockets of the player's session.
    if let Some(runtime) = value("XDG_RUNTIME_DIR").filter(|p| p.is_absolute()) {
        optional.push(runtime.join("pulse"));
        optional.push(runtime.join("pipewire-0"));
        if let Some(wayland) = value("WAYLAND_DISPLAY") {
            optional.push(runtime.join(wayland));
        }
    }
    optional.extend(value("XAUTHORITY").filter(|p| p.is_absolute()));
    if !program.starts_with("/usr") {
        optional.push(program.to_path_buf());
    }
    for path in &optional {
        show("--ro-bind-try", path, path);
    }
    show("--bind", scratch, scratch);
    show("--ro-bind", game, &scratch.join("game"));
    args.push("--chdir".into());
    args.push(scratch.into());
    args.push("--".into());
    args
}

pub(super) fn prepare_scummvm(request: &ResearchRequest<'_>) -> Result<Prepared, Refusal> {
    use std::os::unix::fs::DirBuilderExt;
    let Runner::Native { program } = &request.runner else {
        return Err(Refusal::Plain("Explore needs your own ScummVM.".into()));
    };
    let option = |key: &str| {
        request
            .launch
            .core_options
            .get(key)
            .filter(|value| !value.starts_with('.'))
            .ok_or_else(|| Refusal::Setting(format!("no {key} is named")))
    };
    let (engine, game) = (option("engine")?, option("game")?);
    let identity_file = option("identity-file")?;
    // Keys and values were checked to be short plain words.
    let mut developer = String::new();
    let mut start_number = None;
    for (key, value) in &request.launch.core_options {
        if DEVELOPER_SETTINGS.contains(&key.as_str()) {
            developer.push_str(&format!("{key}={value}\n"));
        } else if key == "start-number" {
            start_number = Some(
                value
                    .parse::<u16>()
                    .map_err(|_| Refusal::Setting(format!("{key}={value}")))?,
            );
        } else if !["engine", "game", "identity-file"].contains(&key.as_str()) {
            return Err(Refusal::Setting(key.clone()));
        }
    }

    // The folder Play would use: a library link is followed once, through the
    // same gate.
    let folder = crate::launch::linked_content::resolve_launch_content(request.rom)
        .map_err(Refusal::RomUnreadable)?
        .real;
    if !folder.is_dir() {
        return Err(Refusal::Plain(
            "Explore needs the game's own folder, unpacked.".into(),
        ));
    }
    let identity = file_in(&folder, identity_file).map_err(Refusal::RomUnreadable)?;
    let found = disc_sha1(&identity).map_err(Refusal::RomUnreadable)?;
    if found != request.launch.rom_sha1.trim().to_ascii_lowercase() {
        return Err(Refusal::RomMismatch { found });
    }

    let installed = scummvm_version(program).unwrap_or_default();
    let wanted = version_numbers(&request.launch.core_version).ok_or(Refusal::NoCoreHash)?;
    if !version_numbers(&installed).is_some_and(|have| have >= wanted) {
        return Err(Refusal::Plain(format!(
            "This was made with ScummVM {}, and an older ScummVM cannot open it. Yours reports \
             \"{installed}\". Update ScummVM, then try again.",
            request.launch.core_version
        )));
    }
    // Nothing starts unless this ScummVM itself recognises the game.
    let detected = detect_scummvm_directory_with_executable(&folder, program)
        .map_err(|why| Refusal::Plain(format!("ScummVM does not recognise this copy: {why}.")))?;
    if &detected.engine_id != engine || &detected.game_id != game {
        return Err(Refusal::Plain(format!(
            "ScummVM recognises this folder as {}:{}, not as the game this discovery is in.",
            detected.engine_id, detected.game_id
        )));
    }

    let want_state = request.launch.state_sha256.trim().to_ascii_lowercase();
    let state = if want_state.is_empty() {
        None
    } else {
        let bytes = request
            .state
            .and_then(|path| read_capped(path, crate::patch_manager::MAX_SESSION_STATE_BYTES).ok())
            .filter(|bytes| sha256_hex(bytes) == want_state);
        // The steps describe what to do once inside, so starting elsewhere
        // would only mislead.
        Some(bytes.ok_or_else(|| {
            Refusal::Plain(
                "The saved starting point for this discovery is missing or damaged. Refresh the \
                 discoveries list, then try again."
                    .into(),
            )
        })?)
    };
    if !Path::new(BWRAP).is_file() {
        return Err(Refusal::Plain(
            "Explore keeps ScummVM away from your saves with a small program called bubblewrap, \
             which is not installed. Install the package \"bubblewrap\", then try again."
                .into(),
        ));
    }

    let scratch = new_session_folder(request.scratch_parent);
    // The path goes into a settings file, one setting a line.
    if scratch.to_string_lossy().chars().any(char::is_control) {
        return Err(Refusal::Scratch("its name cannot be used".into()));
    }
    let home = scratch.join("home");
    let saves = scratch.join("saves");
    for path in [&scratch, &home, &saves, &scratch.join("game")] {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))?;
    }
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::write(path, bytes)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    let config = scratch.join("scummvm.ini");
    write(
        &config,
        (settings(&scratch, engine, game) + &developer).as_bytes(),
    )?;

    let mut env = request.passthrough_env.clone();
    let no_input = env.iter().any(|(k, _)| k == "EMUWIZ_EXPLORE_NO_INPUT");
    env.retain(|(k, _)| k != "EMUWIZ_EXPLORE_NO_INPUT");
    for (key, sub) in [
        ("HOME", ""),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        env.push((key.into(), home.join(sub).into_os_string()));
    }

    let mut args = sandbox(&scratch, &folder, program, &env, no_input);
    args.push(program.into());
    let mut setting = OsString::from("--config=");
    setting.push(&config);
    args.push(setting);
    let mut instructions = Vec::new();
    if let Some(bytes) = &state {
        write(&saves.join(format!("{TARGET}.s01")), bytes)?;
        args.push("--save-slot=1".into());
        instructions.push("You start inside the discovery.".to_string());
    } else if let Some(number) = start_number {
        // These games look at the number only when debugging is on.
        args.push("--debuglevel=0".into());
        args.push(format!("--boot-param={number}").into());
        instructions.push("You start inside the discovery.".to_string());
    } else {
        instructions
            .push("The game starts from the beginning. Follow these steps to get there.".into());
    }
    args.push(TARGET.into());
    instructions.extend(request.launch.steps.iter().cloned());
    instructions.push(
        "Close the game window when you are done. Your own saves and settings are out of reach, \
         and anything saved here is deleted."
            .into(),
    );
    Ok(Prepared {
        scratch,
        program: BWRAP.into(),
        args,
        env,
        instructions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch_manager::KnownLaunch;
    use crate::research_launch::prepare;
    use std::os::unix::fs::PermissionsExt;

    struct World {
        _dir: tempfile::TempDir,
        root: PathBuf,
        launch: KnownLaunch,
    }

    /// A game folder, a saved starting point and a stand-in ScummVM that
    /// reports `version` and recognises the folder as `id`.
    fn world(version: &str, id: &str) -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for sub in ["freddi4", "sessions"] {
            std::fs::create_dir(root.join(sub)).unwrap();
        }
        std::fs::write(root.join("freddi4/FREDDI4.HE0"), b"index").unwrap();
        std::fs::write(root.join("start.state"), b"a saved room").unwrap();
        let program = root.join("scummvm");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\ncase \"$*\" in\n*--version*) echo 'Creating configuration file: /tmp/new.ini'; echo 'ScummVM {version} (Jan 1 2024)';;\n\
                 *--detect*) echo 'Game: {id} \"Freddi Fish 4\"';;\nesac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut launch: KnownLaunch = serde_json::from_str(
            r#"{"core":"scummvm","core_version":"2.8.0","steps":["Click any room."],
                "core_options":{"engine":"scumm","game":"freddi4","identity-file":"freddi4.he0","FourthTime":"c"}}"#,
        )
        .unwrap();
        launch.rom_sha1 = disc_sha1(&root.join("freddi4/FREDDI4.HE0")).unwrap();
        launch.core_sha256 = "a".repeat(64);
        launch.state_sha256 = sha256_hex(b"a saved room");
        World {
            _dir: dir,
            root,
            launch,
        }
    }

    impl World {
        fn prepare(&self) -> Result<Prepared, Refusal> {
            let program = self.root.join("scummvm");
            prepare(&ResearchRequest {
                launch: &self.launch,
                cheat: None,
                rom: &self.root.join("freddi4"),
                core: &program,
                state: Some(&self.root.join("start.state")),
                runner: Runner::Native {
                    program: program.clone(),
                },
                scratch_parent: &self.root.join("sessions"),
                real_home: None,
                passthrough_env: vec![("DISPLAY".into(), ":99".into())],
            })
        }

        fn refused(&self) -> String {
            let why = self.prepare().unwrap_err().explain();
            assert_eq!(
                std::fs::read_dir(self.root.join("sessions"))
                    .unwrap()
                    .count(),
                0,
                "nothing is made for a refused game"
            );
            why
        }
    }

    #[test]
    fn the_save_opens_the_discovery_and_only_the_session_can_be_written() {
        if !Path::new(BWRAP).is_file() {
            eprintln!("skipped: bubblewrap is not installed here");
            return;
        }
        let w = world("2026.4.0", "scumm:freddi4");
        let prepared = w.prepare().unwrap();
        let scratch = prepared.scratch.display().to_string();
        let args: Vec<String> = prepared
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            std::fs::read(prepared.scratch.join("saves/explore.s01")).unwrap(),
            b"a saved room"
        );
        let after: Vec<&str> = args
            .iter()
            .skip_while(|a| *a != "--")
            .map(String::as_str)
            .collect();
        let program = w.root.join("scummvm").display().to_string();
        let config = format!("--config={scratch}/scummvm.ini");
        assert_eq!(after, ["--", &program, &config, "--save-slot=1", "explore"]);
        let writable: Vec<_> = args
            .windows(3)
            .filter(|a| a[0] == "--bind")
            .map(|a| a[1].clone())
            .collect();
        assert_eq!(writable, [scratch.clone()]);
        let game = w.root.join("freddi4").display().to_string();
        assert!(
            args.windows(3)
                .any(|a| a == ["--ro-bind", &game, &format!("{scratch}/game")])
        );
        assert!(args.contains(&"--die-with-parent".into()));
        assert!(args.contains(&"--unshare-net".into()));
        let config = std::fs::read_to_string(prepared.scratch.join("scummvm.ini")).unwrap();
        assert!(config.ends_with("\nFourthTime=c\n"), "{config}");
        let home = prepared.env.iter().find(|(k, _)| k == "HOME").unwrap();
        assert!(Path::new(&home.1).starts_with(&prepared.scratch));
        assert_eq!(prepared.instructions[0], "You start inside the discovery.");
        assert_eq!(prepared.instructions[1], "Click any room.");
    }

    #[test]
    fn without_a_save_the_steps_lead_there() {
        if !Path::new(BWRAP).is_file() {
            eprintln!("skipped: bubblewrap is not installed here");
            return;
        }
        let mut w = world("2.8.0", "scumm:freddi4");
        w.launch.state_sha256.clear();
        let prepared = w.prepare().unwrap();
        assert!(prepared.instructions[0].contains("from the beginning"));
        assert!(!prepared.args.contains(&"--save-slot=1".into()));
        assert!(!prepared.scratch.join("saves/explore.s01").exists());
        let options = &mut w.launch.core_options;
        options.insert("start-number".into(), "193".into());
        let prepared = w.prepare().unwrap();
        assert!(prepared.args.contains(&"--boot-param=193".into()));
        assert_eq!(prepared.instructions[0], "You start inside the discovery.");
        let options = &mut w.launch.core_options;
        options.insert("start-number".into(), "x".into());
        assert!(matches!(w.prepare(), Err(Refusal::Setting(_))));
    }

    #[test]
    fn a_wrong_game_an_old_scummvm_and_a_damaged_save_are_each_explained() {
        let old = world("2.7.1", "scumm:freddi4").refused();
        assert!(old.contains("Update ScummVM"), "{old}");
        let other = world("2.8.0", "scumm:pajama").refused();
        assert!(other.contains("scumm:pajama"), "{other}");
        let w = world("2.8.0", "scumm:freddi4");
        std::fs::write(w.root.join("start.state"), b"changed").unwrap();
        assert!(w.refused().contains("missing or damaged"));
        let w = world("2.8.0", "scumm:freddi4");
        std::fs::write(w.root.join("freddi4/FREDDI4.HE0"), b"another release").unwrap();
        assert!(matches!(w.prepare(), Err(Refusal::RomMismatch { .. })));
        let mut w = world("2.8.0", "scumm:freddi4");
        w.launch
            .core_options
            .insert("savepath".into(), "elsewhere".into());
        assert!(matches!(w.prepare(), Err(Refusal::Setting(_))));
    }

    #[test]
    fn versions_compare_by_number() {
        let v = |text| version_numbers(text).unwrap();
        assert!(v("ScummVM 2026.4.0 (Oct 3 2026)") > v("2.8.0"));
        assert!(v("ScummVM 2.10.0git") > v("2.9.1"));
        assert_eq!(version_numbers("ScummVM"), None);
    }
}

//! Is somebody playing right now? Background identification steps aside.
//!
//! Automatic identification reads game files with the lowest CPU and disk
//! priority, but a person playing should not have it running at all. This
//! looks for a game or an emulator among the running processes, by their
//! short names. Of the one it finds it also reads the command line, only to
//! name the game. A streaming host (Sunshine, Parsec) says nothing: it runs
//! all day as a service, and somebody playing through it has a game or an
//! emulator running like anybody else.
//! It is a courtesy check, not a security one: a name it does not know is
//! simply not noticed, and then the low priority is what protects the game.
use std::path::Path;

/// Emulators and game wrappers: the process name (what `/proc/<pid>/comm`
/// shows, at most 15 characters) and what a person calls it.
const GAMING_PROGRAMS: &[(&str, &str)] = &[
    // Emulators EmuWiz launches or is used beside.
    ("retroarch", "RetroArch"),
    ("dolphin-emu", "Dolphin"),
    ("pcsx2", "PCSX2"),
    ("pcsx2-qt", "PCSX2"),
    ("rpcs3", "RPCS3"),
    ("ppsspp", "PPSSPP"),
    ("ppssppsdl", "PPSSPP"),
    ("duckstation-qt", "DuckStation"),
    ("duckstation-nogu", "DuckStation"),
    ("cemu", "Cemu"),
    ("xemu", "xemu"),
    ("xemu-kvm", "xemu"),
    ("yuzu", "yuzu"),
    ("ryujinx", "Ryujinx"),
    ("mgba", "mGBA"),
    ("mgba-qt", "mGBA"),
    ("mame", "MAME"),
    ("flycast", "Flycast"),
    ("snes9x", "Snes9x"),
    ("mednafen", "Mednafen"),
    ("fs-uae", "FS-UAE"),
    ("amiberry", "Amiberry"),
    ("scummvm", SCUMMVM),
    ("dosbox", "DOSBox"),
    ("dosbox-x", "DOSBox-X"),
    ("x64sc", "VICE"),
    ("mesen", "Mesen"),
    ("melonds", "melonDS"),
    ("desmume", "DeSmuME"),
    ("citra", "Citra"),
    ("azahar", "Azahar"),
    ("redream", "redream"),
    ("sameboy", "SameBoy"),
    // Steam runs every game under its "reaper" wrapper.
    ("reaper", STEAM_GAME),
    // Watching a stream on this computer is playing on it.
    ("moonlight", "Moonlight"),
    // Displays made for one game.
    ("gamescope", "a game in Gamescope"),
    ("gamescope-wl", "a game in Gamescope"),
];

const SCUMMVM: &str = "ScummVM";
const STEAM_GAME: &str = "a Steam game";

/// What a person calls the program with this process name, when it is a game
/// or an emulator.
fn known_program(name: &str) -> Option<&'static str> {
    let name = name.trim();
    GAMING_PROGRAMS
        .iter()
        .find(|(known, _)| name.eq_ignore_ascii_case(known))
        .map(|(_, label)| *label)
}

/// What Steam runs a Windows game in, from the folder beside the games: it
/// comes first on the command line, and is no game.
fn is_steam_tool(folder: &str) -> bool {
    let proton = folder.strip_prefix("Proton").is_some_and(|rest| {
        let rest = rest.trim_start_matches([' ', '-']);
        rest.is_empty()
            || rest.starts_with(|c: char| c.is_ascii_digit())
            || ["Experimental", "Hotfix", "EasyAntiCheat", "BattlEye"]
                .iter()
                .any(|tool| rest.starts_with(tool))
    });
    proton || folder.starts_with("SteamLinuxRuntime") || folder.starts_with("Steam Linux Runtime")
}

/// The game a program was started with, from its command line: the folder of
/// a Steam game, or the name of the file an emulator was given.
fn game_in(arguments: &[String]) -> Option<String> {
    const NOT_GAMES: &[&str] = &[
        "so", "cfg", "ini", "toml", "json", "yml", "yaml", "xml", "log", "sh", "py", "appimage",
        "exe",
    ];
    let steam = arguments.iter().find_map(|argument| {
        let (_, after) = argument.split_once("/steamapps/common/")?;
        let name = after.split('/').next()?;
        (!name.is_empty() && !is_steam_tool(name)).then_some(name)
    });
    if let Some(name) = steam {
        return Some(name.to_string());
    }
    arguments.iter().skip(1).rev().find_map(|argument| {
        let path = Path::new(argument);
        let extension = path.extension()?.to_str()?;
        if !path.is_absolute()
            || NOT_GAMES
                .iter()
                .any(|other| extension.eq_ignore_ascii_case(other))
        {
            return None;
        }
        Some(path.file_stem()?.to_str()?.to_string())
    })
}

/// The game or emulator running among the processes under `proc_root`
/// (`/proc`), in words: "Ico (PCSX2)", or "PCSX2" when its game is not known.
pub fn gaming_activity_in(proc_root: &Path) -> Option<String> {
    let entries = std::fs::read_dir(proc_root).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        if !file_name
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        let Some(program) = known_program(&comm) else {
            continue;
        };
        let arguments: Vec<String> = std::fs::read(entry.path().join("cmdline"))
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .map(|argument| String::from_utf8_lossy(argument).into_owned())
            .collect();
        // A ScummVM with no command line has ended and is only waiting to be
        // collected: nobody is playing it. A scan that asks ScummVM about
        // folders leaves these for an instant each. (Other programs keep
        // their meaning without a command line: a Steam game is one.)
        if program == SCUMMVM && arguments.iter().all(String::is_empty) {
            continue;
        }
        // EmuWiz asking ScummVM which game a folder holds is no game being
        // played: a library scan starts hundreds of these, one after another.
        // The same for its version and its list of known games: questions,
        // answered in a moment, with no window and no game.
        const QUESTIONS: &[&str] = &[
            "--detect",
            "--version",
            "--dump-all-detection-entries",
            "--list-games",
            "--list-all-games",
            "--list-engines",
            "--help",
        ];
        if program == SCUMMVM
            && arguments
                .iter()
                .any(|argument| QUESTIONS.contains(&argument.as_str()))
        {
            continue;
        }
        return Some(match game_in(&arguments) {
            Some(game) if program == STEAM_GAME => format!("{game} (Steam)"),
            Some(game) => format!("{game} ({program})"),
            None => program.to_string(),
        });
    }
    None
}

/// Whether a game or an emulator is running now, and which.
pub fn gaming_activity() -> Option<String> {
    gaming_activity_in(Path::new("/proc"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up `/proc` with these processes: name and command line.
    fn processes(list: &[(&str, &[&str])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (index, (comm, arguments)) in list.iter().enumerate() {
            let process = dir.path().join((100 + index).to_string());
            std::fs::create_dir(&process).unwrap();
            std::fs::write(process.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(process.join("cmdline"), arguments.join("\0")).unwrap();
        }
        // Not a process: never looked at.
        let own = dir.path().join("self");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(own.join("comm"), "rpcs3\n").unwrap();
        dir
    }

    fn playing(list: &[(&str, &[&str])]) -> Option<String> {
        gaming_activity_in(processes(list).path())
    }

    #[test]
    fn scummvm_asked_what_a_folder_holds_is_not_somebody_playing() {
        assert_eq!(
            playing(&[(
                "scummvm",
                &["/usr/bin/scummvm", "--path=/games/scummvm/loom", "--detect"]
            )]),
            None
        );
        assert_eq!(
            playing(&[(
                "scummvm",
                &["/usr/bin/scummvm", "--config=/x/scummvm.ini", "--version"]
            )]),
            None
        );
        // One that has just ended (no command line left) is nobody playing.
        assert_eq!(playing(&[("scummvm", &[])]), None);
        // A game started in ScummVM still is.
        assert!(
            playing(&[(
                "scummvm",
                &["/usr/bin/scummvm", "--path=/games/scummvm/loom", "loom"]
            )])
            .is_some_and(|what| what.contains("ScummVM"))
        );
    }

    #[test]
    fn a_streaming_host_alone_is_not_somebody_playing() {
        assert_eq!(playing(&[("sunshine", &["/usr/bin/sunshine"])]), None);
        assert_eq!(playing(&[("parsecd", &["parsecd"])]), None);
        assert_eq!(playing(&[("bash", &["bash"]), ("firefox", &[])]), None);
        assert_eq!(playing(&[]), None);
    }

    #[test]
    fn a_game_played_through_a_stream_is_noticed_and_named() {
        let found = playing(&[
            ("sunshine", &["/usr/bin/sunshine"]),
            (
                "pcsx2-qt",
                &["pcsx2-qt", "-batch", "/games/PS2/Ico (Europe).iso"],
            ),
        ]);
        assert_eq!(found.as_deref(), Some("Ico (Europe) (PCSX2)"));
    }

    #[test]
    fn games_are_named_from_what_was_started() {
        let cases: [(&str, &[&str], &str); 8] = [
            (
                "reaper",
                &[
                    "reaper",
                    "SteamLaunch",
                    "/s/steamapps/common/SteamLinuxRuntime_sniper/_v2-entry-point",
                    "/s/steamapps/common/Proton 9.0 (Beta)/proton",
                    "waitforexitandrun",
                    "/s/steamapps/common/Elden Ring/eldenring.exe",
                ],
                "Elden Ring (Steam)",
            ),
            (
                "reaper",
                &[
                    "reaper",
                    "/s/steamapps/common/Proton - Experimental/proton",
                    "/s/steamapps/common/Proton Pulse/pulse.exe",
                ],
                "Proton Pulse (Steam)",
            ),
            ("RetroArch", &["retroarch"], "RetroArch"),
            (
                "retroarch",
                &["retroarch", "-L", "/cores/snes9x.so", "/roms/Zelda.sfc"],
                "Zelda (RetroArch)",
            ),
            (
                "retroarch",
                &["retroarch", "/roms/Zelda.sfc", "-L", "/cores/snes9x.so"],
                "Zelda (RetroArch)",
            ),
            (
                "reaper",
                &["reaper", "SteamLaunch", "/s/steamapps/common/Hades/Hades"],
                "Hades (Steam)",
            ),
            ("reaper", &[], "a Steam game"),
            ("gamescope", &["gamescope"], "a game in Gamescope"),
        ];
        for (name, arguments, expected) in cases {
            assert_eq!(playing(&[(name, arguments)]).as_deref(), Some(expected));
        }
    }
}

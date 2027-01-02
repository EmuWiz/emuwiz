//! Is somebody playing right now? Background identification steps aside.
//!
//! Automatic identification reads game files with the lowest CPU and disk
//! priority, but a person playing should not have it running at all. This
//! looks for a game or an emulator among the running processes, by their
//! short names. Of the one it finds it also reads the command line, only to
//! name the game. A streaming host (Sunshine, Parsec) that is only installed
//! says nothing: it runs all day as a service. Nor does a stream somebody is
//! connected to, by itself (owner, 2027-01-01: "Distinguish Moonlight desktop
//! streaming from actual gameplay or measurable resource contention. I am
//! using EmuWiz remotely, not necessarily playing a game."): a person using
//! the desktop from another device wants their games identified meanwhile.
//! Work waits for an open stream only while the computer is measurably busy
//! (more work waiting than it has processors), so the stream stays smooth;
//! a game, also one started outside EmuWiz, is found as a game; and gaming
//! mode, switched on by hand, covers what cannot be seen from here.
//! It is a courtesy check, not a security one: a name it does not know is
//! simply not noticed, and then the low priority is what protects the game.
use std::path::Path;
use std::time::{Duration, SystemTime};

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
    ("scummvm", "ScummVM"),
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
    // A Windows game started any other way (Lutris, Heroic, Bottles, plain
    // Wine) has Wine's own server beside it for as long as it runs.
    ("wineserver", WINDOWS_PROGRAM),
    // Watching a stream on this computer is playing on it.
    ("moonlight", "Moonlight"),
    // Displays made for one game.
    ("gamescope", "a game in Gamescope"),
    ("gamescope-wl", "a game in Gamescope"),
];

const STEAM_GAME: &str = "a Steam game";
const WINDOWS_PROGRAM: &str = "a Windows game or program";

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

/// What is said while a stream is open, no game is known and the computer
/// is busy ([`computer_is_busy`]).
pub const BUSY_STREAM: &str = "this computer is busy while it streams to another device (Sunshine)";

/// Whether these words of [`gaming_activity`] are a stream on a busy
/// computer: no game was found.
pub fn is_busy_stream(activity: &str) -> bool {
    activity == BUSY_STREAM
}

/// Whether more work is waiting than the computer has processors: the load
/// of the last minute, as the system itself measures it (`loadavg` under
/// `proc_root`), against `processors`. Unreadable is not busy.
fn computer_is_busy(proc_root: &Path, processors: usize) -> bool {
    std::fs::read_to_string(proc_root.join("loadavg"))
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
        .is_some_and(|load| load > processors as f64)
}

/// The streaming host whose log tells whether somebody is connected.
const STREAM_HOST: &str = "sunshine";

/// How much of the end of the host's log is read.
const LOG_TAIL: u64 = 64 * 1024;

/// Whether the end of a Sunshine log says a client is connected now: its
/// last "connected" comes after its last "disconnected". A log that cannot
/// be read, or names neither, says nobody is.
fn stream_is_open(log: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(log) else {
        return false;
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if file
        .seek(SeekFrom::Start(length.saturating_sub(LOG_TAIL)))
        .is_err()
    {
        return false;
    }
    let mut tail = Vec::new();
    if file.take(LOG_TAIL).read_to_end(&mut tail).is_err() {
        return false;
    }
    let tail = String::from_utf8_lossy(&tail);
    match (
        tail.rfind("CLIENT CONNECTED"),
        tail.rfind("CLIENT DISCONNECTED"),
    ) {
        (Some(connected), Some(left)) => connected > left,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Where Sunshine keeps its log for the person at `home`.
fn stream_logs(home: &Path) -> [std::path::PathBuf; 2] {
    [
        home.join(".config/sunshine/sunshine.log"),
        home.join(".var/app/dev.lizardbyte.app.Sunshine/config/sunshine/sunshine.log"),
    ]
}

/// The game or emulator running among the processes under `proc_root`
/// (`/proc`), in words: "Ico (PCSX2)", or "PCSX2" when its game is not known.
pub fn gaming_activity_in(proc_root: &Path) -> Option<String> {
    gaming_activity_with(proc_root, &[])
}

/// [`gaming_activity_in`], and a stream somebody is connected to on a busy
/// computer: only when the streaming host is running, one of `logs` says a
/// client is there, and more work is waiting than there are processors. A
/// connected stream alone is nobody playing.
pub fn gaming_activity_with(proc_root: &Path, logs: &[std::path::PathBuf]) -> Option<String> {
    let processors = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    gaming_activity_on(proc_root, logs, processors)
}

fn gaming_activity_on(
    proc_root: &Path,
    logs: &[std::path::PathBuf],
    processors: usize,
) -> Option<String> {
    let entries = std::fs::read_dir(proc_root).ok()?;
    let mut windows = false;
    let mut host = false;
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
            host |= comm.trim().eq_ignore_ascii_case(STREAM_HOST);
            continue;
        };
        // Says least: a Steam game or an emulator beside it names the game.
        if program == WINDOWS_PROGRAM {
            windows = true;
            continue;
        }
        let arguments: Vec<String> = std::fs::read(entry.path().join("cmdline"))
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .map(|argument| String::from_utf8_lossy(argument).into_owned())
            .collect();
        return Some(match game_in(&arguments) {
            Some(game) if program == STEAM_GAME => format!("{game} (Steam)"),
            Some(game) => format!("{game} ({program})"),
            None => program.to_string(),
        });
    }
    if windows {
        return Some(WINDOWS_PROGRAM.to_string());
    }
    (host && logs.iter().any(|log| stream_is_open(log)) && computer_is_busy(proc_root, processors))
        .then(|| BUSY_STREAM.to_string())
}

/// The file in EmuWiz's data folder that says gaming mode is on: one line,
/// the time it ends (seconds since 1970), or [`UNTIL_OFF`] for "until it is
/// switched off". Anything can write it, also from another computer;
/// without it, or past that time, the mode is off.
pub const GAMING_MODE_FILE: &str = "gaming-mode";

/// How long gaming mode stays on when nobody says.
pub const GAMING_MODE_DEFAULT: Duration = Duration::from_secs(4 * 3600);

/// The longest a timed gaming mode can be on. A file that names a later
/// time is not believed (the mode is off): a wrong number never holds the
/// background work for good. Staying on with no end is asked for by name.
pub const GAMING_MODE_LONGEST: Duration = Duration::from_secs(12 * 3600);

/// What the file holds for a gaming mode without an end.
pub const UNTIL_OFF: &str = "until-off";

/// How long gaming mode is (still) on for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamingModeFor {
    /// It ends by itself after this long.
    Time(Duration),
    /// The person asked for no end: it stays on until it is switched off.
    UntilSwitchedOff,
}

const GAMING_MODE: &str = "gaming mode is on";

/// How much longer gaming mode is on, when it is. One small read.
pub fn gaming_mode_left(data_dir: &Path, now: SystemTime) -> Option<GamingModeFor> {
    let text = std::fs::read_to_string(data_dir.join(GAMING_MODE_FILE)).ok()?;
    if text.trim() == UNTIL_OFF {
        return Some(GamingModeFor::UntilSwitchedOff);
    }
    let until: u64 = text.trim().parse().ok()?;
    let now = now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    let left = until
        .checked_sub(now)
        .filter(|left| (1..=GAMING_MODE_LONGEST.as_secs()).contains(left))?;
    Some(GamingModeFor::Time(Duration::from_secs(left)))
}

/// Switches gaming mode on for `on_for` (a time of at most
/// [`GAMING_MODE_LONGEST`], or until switched off), or off. Touches only
/// [`GAMING_MODE_FILE`].
pub fn set_gaming_mode(
    data_dir: &Path,
    on_for: Option<GamingModeFor>,
    now: SystemTime,
) -> std::io::Result<()> {
    let file = data_dir.join(GAMING_MODE_FILE);
    let Some(on_for) = on_for else {
        return match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    let line = match on_for {
        GamingModeFor::UntilSwitchedOff => UNTIL_OFF.to_string(),
        GamingModeFor::Time(long) => {
            let until = now
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                + long.min(GAMING_MODE_LONGEST);
            until.as_secs().to_string()
        }
    };
    std::fs::create_dir_all(data_dir)?;
    let new = data_dir.join(format!("{GAMING_MODE_FILE}.new"));
    std::fs::write(&new, format!("{line}\n"))?;
    std::fs::rename(new, file)
}

/// Gaming mode in words, as the activity it is: "gaming mode is on (you
/// switched it on; it ends by itself in 3 h 58 min)".
pub fn gaming_mode_words(left: GamingModeFor) -> String {
    match gaming_mode_time(left) {
        Some(time) => format!("{GAMING_MODE} (you switched it on; it ends by itself in {time})"),
        None => format!("{GAMING_MODE} (you switched it on; it stays on until you switch it off)"),
    }
}

/// The time left in words ("3 h 58 min"); `None` for a mode without an end.
pub fn gaming_mode_time(left: GamingModeFor) -> Option<String> {
    let GamingModeFor::Time(left) = left else {
        return None;
    };
    let minutes = left.as_secs().div_ceil(60);
    Some(match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    })
}

/// The heavy background work that waits while somebody plays or gaming
/// mode is on, as the indicator names it. Only work that asks
/// [`gaming_activity`] belongs here.
pub const PAUSED_WORK: &str =
    "identifying and checking games, catalogue checks and updates, comparing duplicates";

/// What goes on as usual meanwhile.
pub const NOT_PAUSED: &str =
    "browsing, starting games, cheats, saves and everything you start yourself";

/// Whether these words of [`gaming_activity`] are gaming mode, not a game
/// that was found.
pub fn is_gaming_mode(activity: &str) -> bool {
    activity.starts_with(GAMING_MODE)
}

/// The rest of a sentence that begins "… is paused" for this activity: a
/// game that is running, or gaming mode.
pub fn paused_because(activity: &str) -> String {
    if is_gaming_mode(activity) {
        format!("because {activity}. It carries on by itself afterwards.")
    } else if is_busy_stream(activity) {
        format!(
            "because {activity}, so the stream stays smooth. It carries on by itself when the computer is less busy or the stream ends."
        )
    } else {
        format!(
            "while {activity} is running, so nothing slows your game. It carries on by itself when it stops."
        )
    }
}

/// Whether a game or an emulator is running now, and which; or gaming mode,
/// switched on by hand.
pub fn gaming_activity() -> Option<String> {
    let data = crate::app_dirs::data_dir().ok();
    chosen_or_found(data.as_deref(), SystemTime::now(), || {
        let logs = std::env::var_os("HOME").map(|home| stream_logs(Path::new(&home)));
        gaming_activity_with(
            Path::new("/proc"),
            logs.as_ref().map_or(&[][..], |logs| &logs[..]),
        )
    })
}

/// Gaming mode, which the person switched on, before anything EmuWiz found
/// by itself: the time left stays in view, and "Identify now anyway" beside
/// a found game never goes past it.
fn chosen_or_found(
    data_dir: Option<&Path>,
    now: SystemTime,
    found: impl FnOnce() -> Option<String>,
) -> Option<String> {
    data_dir
        .and_then(|data| gaming_mode_left(data, now))
        .map(gaming_mode_words)
        .or_else(found)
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

    /// A stream on a busy computer, or a game, never hides the gaming mode
    /// the person switched on.
    #[test]
    fn gaming_mode_comes_before_a_found_game_or_stream() {
        let data = tempfile::tempdir().unwrap();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let busy = || Some(BUSY_STREAM.to_string());
        let asked = || chosen_or_found(Some(data.path()), now, busy);
        assert_eq!(asked().as_deref(), Some(BUSY_STREAM));
        set_gaming_mode(data.path(), Some(GamingModeFor::UntilSwitchedOff), now).unwrap();
        assert!(is_gaming_mode(&asked().unwrap()));
        set_gaming_mode(data.path(), None, now).unwrap();
        assert_eq!(asked().as_deref(), Some(BUSY_STREAM));
        assert_eq!(chosen_or_found(None, now, || None), None);
    }

    /// r15 (owner: "Support a manual gaming mode where automatic detection
    /// is unavailable"): on by one small file, plainly worded, off by the
    /// same switch, and off by itself after its time, which is never more
    /// than twelve hours away.
    #[test]
    fn gaming_mode_is_on_until_switched_off_or_its_time_is_over() {
        let data = tempfile::tempdir().unwrap();
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        assert_eq!(gaming_mode_left(data.path(), start), None);
        let default = GamingModeFor::Time(GAMING_MODE_DEFAULT);
        set_gaming_mode(data.path(), Some(default), start).unwrap();
        let left = gaming_mode_left(data.path(), after(120)).unwrap();
        assert_eq!(
            left,
            GamingModeFor::Time(Duration::from_secs(4 * 3600 - 120))
        );
        let words = gaming_mode_words(left);
        assert_eq!(
            words,
            "gaming mode is on (you switched it on; it ends by itself in 3 h 58 min)"
        );
        assert_eq!(
            paused_because(&words),
            "because gaming mode is on (you switched it on; it ends by itself in 3 h 58 min). It carries on by itself afterwards."
        );
        assert!(paused_because("Ico (PCSX2)").starts_with("while Ico (PCSX2) is running"));
        assert!(is_gaming_mode(&words));
        assert!(!is_gaming_mode("Ico (PCSX2)"));
        // Over by itself.
        assert_eq!(gaming_mode_left(data.path(), after(4 * 3600)), None);
        // Off by the same switch; switching off twice is fine.
        set_gaming_mode(data.path(), None, after(120)).unwrap();
        assert_eq!(gaming_mode_left(data.path(), after(121)), None);
        set_gaming_mode(data.path(), None, after(122)).unwrap();
        // A file written by something else: a time further off than twelve
        // hours is not believed, and nonsense is "off".
        let file = data.path().join(GAMING_MODE_FILE);
        std::fs::write(&file, "9999999999\n").unwrap();
        assert_eq!(gaming_mode_left(data.path(), start), None);
        std::fs::write(&file, "1800003600\n").unwrap();
        assert_eq!(
            gaming_mode_left(data.path(), start),
            Some(GamingModeFor::Time(Duration::from_secs(3600)))
        );
        // No end, when that is asked for by name: on until switched off.
        set_gaming_mode(data.path(), Some(GamingModeFor::UntilSwitchedOff), start).unwrap();
        let days_later = after(30 * 24 * 3600);
        assert_eq!(
            gaming_mode_left(data.path(), days_later),
            Some(GamingModeFor::UntilSwitchedOff)
        );
        assert_eq!(
            gaming_mode_words(GamingModeFor::UntilSwitchedOff),
            "gaming mode is on (you switched it on; it stays on until you switch it off)"
        );
        set_gaming_mode(data.path(), None, days_later).unwrap();
        assert_eq!(gaming_mode_left(data.path(), days_later), None);
        std::fs::write(&file, "tonight").unwrap();
        assert_eq!(gaming_mode_left(data.path(), start), None);
        let time = |seconds| gaming_mode_time(GamingModeFor::Time(Duration::from_secs(seconds)));
        assert_eq!(time(60).as_deref(), Some("1 min"));
        assert_eq!(time(7200).as_deref(), Some("2 h"));
    }

    fn playing(list: &[(&str, &[&str])]) -> Option<String> {
        gaming_activity_in(processes(list).path())
    }

    #[test]
    fn a_streaming_host_alone_is_not_somebody_playing() {
        assert_eq!(playing(&[("sunshine", &["/usr/bin/sunshine"])]), None);
        assert_eq!(playing(&[("parsecd", &["parsecd"])]), None);
        assert_eq!(playing(&[("bash", &["bash"]), ("firefox", &[])]), None);
        assert_eq!(playing(&[]), None);
    }

    /// A Windows game started outside Steam and outside EmuWiz (Lutris,
    /// Heroic, plain Wine), played through a stream or at the computer.
    #[test]
    fn a_windows_game_started_outside_steam_is_somebody_playing() {
        let found = playing(&[
            ("sunshine", &["/usr/bin/sunshine"]),
            ("wineserver", &["/opt/wine/bin/wineserver"]),
            ("Game.exe", &["Z:\\games\\Game\\Game.exe"]),
        ]);
        assert_eq!(found.as_deref(), Some("a Windows game or program"));
    }

    /// Owner, 2027-01-01: "Do not treat my Moonlight desktop connection
    /// alone as active gameplay." A connected stream by itself pauses
    /// nothing, however long it lasts; it does only while more work is
    /// waiting than the computer has processors, and no longer than that.
    #[test]
    fn a_connected_stream_alone_pauses_nothing_and_a_busy_computer_with_one_does() {
        let host = processes(&[("sunshine", &["/usr/bin/sunshine"])]);
        let log = host.path().join("sunshine.log");
        let with = |text: &str, load: &str| {
            std::fs::write(&log, text).unwrap();
            std::fs::write(
                host.path().join("loadavg"),
                format!("{load} 1.00 1.00 2/900 4242\n"),
            )
            .unwrap();
            gaming_activity_on(host.path(), std::slice::from_ref(&log), 8)
        };
        const CONNECTED: &str = "[1] Info: CLIENT CONNECTED\n";
        // Using the desktop from another device: identification goes on.
        assert_eq!(with(CONNECTED, "0.40"), None);
        assert_eq!(with(CONNECTED, "7.90"), None);
        assert_eq!(with(CONNECTED, "8.00"), None);
        // More waiting than the eight processors can do: the stream first.
        assert_eq!(with(CONNECTED, "8.01").as_deref(), Some(BUSY_STREAM));
        assert_eq!(with(CONNECTED, "23.50").as_deref(), Some(BUSY_STREAM));
        // A busy computer nobody streams from is not a reason.
        assert_eq!(with("[1] Info: started\n", "23.50"), None);
        assert_eq!(
            with(
                "[1] Info: CLIENT CONNECTED\n[2] Info: CLIENT DISCONNECTED\n",
                "23.50"
            ),
            None
        );
        assert_eq!(
            with(
                "CLIENT CONNECTED\nCLIENT DISCONNECTED\nCLIENT CONNECTED\n",
                "23.50"
            )
            .as_deref(),
            Some(BUSY_STREAM)
        );
        // A load that cannot be read is not "busy".
        std::fs::write(&log, CONNECTED).unwrap();
        std::fs::remove_file(host.path().join("loadavg")).unwrap();
        assert_eq!(
            gaming_activity_on(host.path(), std::slice::from_ref(&log), 8),
            None
        );
        // The log of a host that is not running says nothing.
        let idle = processes(&[("bash", &["bash"])]);
        std::fs::write(idle.path().join("loadavg"), "23.50 1.00 1.00 2/900 4242\n").unwrap();
        assert_eq!(
            gaming_activity_on(idle.path(), std::slice::from_ref(&log), 8),
            None
        );
        // What the person reads then, and that it is not called a game.
        let words = paused_because(BUSY_STREAM);
        assert_eq!(
            words,
            "because this computer is busy while it streams to another device (Sunshine), so the \
             stream stays smooth. It carries on by itself when the computer is less busy or the \
             stream ends."
        );
        assert!(is_busy_stream(BUSY_STREAM) && !is_gaming_mode(BUSY_STREAM));
    }

    /// A game played through the stream is still a game, on an idle computer.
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

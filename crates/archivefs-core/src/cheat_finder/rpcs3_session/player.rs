//! Starting a Cheat Finder session on the player's own RPCS3, from a game
//! file alone: the one way in for the command line and for Blue.

use crate::emulator_install_choice::{self, Choice};
use crate::patch_manager::{
    Rpcs3InstallationType, Rpcs3ProfileDiscoveryRoots, discover_rpcs3_profiles,
};
use std::path::{Path, PathBuf};

use super::super::finder::StartFailure;
use super::super::kept_log::default_kept_logs_dir;
use super::super::profiles::{self, RPCS3_PROFILE_ID};
use super::super::standalone::flatpak::Devices;
use super::super::standalone::run::{StandaloneArgs, StandaloneRun};
use super::super::standalone::{Environment, SaveChoice, Waits};
use super::super::verified_builds::installed_flatpak_commit;
use super::{APP_ID, Output, Rpcs3Emulator, Rpcs3Files, Rpcs3Flatpak};

/// What the player chose for a session on RPCS3.
#[derive(Debug, Clone, Default)]
pub struct Rpcs3Start {
    /// Search without the frame counter's help.
    pub blind: bool,
    /// A test: the picture is drawn on the graphics card on a test display,
    /// with no input device and no sound. Otherwise RPCS3 is as the player
    /// has it.
    pub test_graphics: bool,
    /// A test with nothing drawn at all.
    pub test_silent: bool,
    /// Start without the player's saves.
    pub fresh: bool,
    /// The game's title id, when the caller already knows it.
    pub title_id: Option<String>,
}

fn refusal(reason: impl Into<String>) -> StartFailure {
    StartFailure {
        reason: reason.into(),
        closing: None,
        diagnostics: None,
        kept_log: None,
    }
}

/// How long a session may take to reach a game in play with its heap.
pub const START_WAIT: std::time::Duration = std::time::Duration::from_secs(240);
/// A start with a window: RPCS3 compiles the game's graphics first (about
/// 6,650 shader variants for the one game measured, which took 3 to 4
/// minutes on a fast machine). The wait is long; Stop ends it at once.
pub const FIRST_WINDOW_START_WAIT: std::time::Duration = std::time::Duration::from_secs(1200);

/// How long a start may take.
pub fn start_wait(silent: bool) -> std::time::Duration {
    if silent {
        START_WAIT
    } else {
        FIRST_WINDOW_START_WAIT
    }
}

/// The title id in a `PARAM.SFO` file's bytes.
pub fn title_id_from_sfo(bytes: &[u8]) -> Option<String> {
    let word = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    if bytes.get(..4)? != b"\0PSF" {
        return None;
    }
    let (keys, data, count) = (word(8)?, word(12)?, word(16)?.min(256));
    for i in 0..count {
        let entry = 20 + i * 16;
        let key_at =
            keys + u16::from_le_bytes(bytes.get(entry..entry + 2)?.try_into().ok()?) as usize;
        let key = bytes.get(key_at..)?.split(|b| *b == 0).next()?;
        if key == b"TITLE_ID" {
            let at = data + word(entry + 12)?;
            let value = bytes.get(at..at + 16)?.split(|b| *b == 0).next()?;
            let text = std::str::from_utf8(value).ok()?;
            return (!text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then(|| text.to_string());
        }
    }
    None
}

/// The title id of the game `content` (its program, or a folder holding
/// it): read from the `PARAM.SFO` beside it, within a small size.
pub fn title_id_of(content: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    let mut at = Some(content);
    for _ in 0..4 {
        let Some(dir) = at else { break };
        candidates.push(dir.join("PARAM.SFO"));
        candidates.push(dir.join("PS3_GAME").join("PARAM.SFO"));
        at = dir.parent();
    }
    candidates.into_iter().find_map(|file| {
        let meta = std::fs::symlink_metadata(&file).ok()?;
        (meta.is_file() && meta.len() <= 64 * 1024)
            .then(|| std::fs::read(&file).ok())
            .flatten()
            .and_then(|bytes| title_id_from_sfo(&bytes))
    })
}

/// The game's program file: `content` itself, or the `EBOOT.BIN` a game
/// folder holds. Saved cheats are kept under this file's own checksum, so
/// they belong to this version of the game.
pub fn program_of(content: &Path) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(content).ok()?;
    if meta.is_file() {
        return Some(content.to_path_buf());
    }
    if !meta.is_dir() {
        return None;
    }
    ["PS3_GAME/USRDIR/EBOOT.BIN", "USRDIR/EBOOT.BIN"]
        .iter()
        .map(|leaf| content.join(leaf))
        .find(|file| std::fs::symlink_metadata(file).is_ok_and(|m| m.is_file()))
}

/// Whether the player's RPCS3 has an update of this game installed (its own
/// copy of the game under `dev_hdd0/game`), which a session does not run.
/// A game that is itself installed there is not an update.
fn update_installed(config: &Path, title_id: &str, content: &Path) -> bool {
    let installed = config.join("dev_hdd0/game").join(title_id);
    !content.starts_with(&installed)
        && std::fs::symlink_metadata(installed.join("PARAM.SFO")).is_ok_and(|m| m.is_file())
}

/// Whether a session folder holds RPCS3's profile (so it is a PS3 session's).
fn holds_rpcs3_profile(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(format!("scratch/home/.var/app/{APP_ID}")))
        .is_ok_and(|m| m.is_dir())
}

/// Words for PS3 session folders still here after a crash: where, why, and
/// how the player can look at or remove them.
pub fn leftover_words(still_here: &[super::super::leftovers::StillHere]) -> Option<String> {
    let lines: Vec<String> = still_here
        .iter()
        .map(|h| {
            let why = if h.uncheckable {
                "EmuWiz can't check that nothing uses it".to_string()
            } else {
                h.reason.clone()
            };
            // Advice only where there is something the player can do.
            let advice = if h.active {
                String::new()
            } else if h.uncheckable {
                " Run `emuwiz-cli cheat-finder leftovers`; it shows how to check and remove it."
                    .to_string()
            } else {
                format!(
                    " To remove it yourself once nothing uses it: `emuwiz-cli cheat-finder leftovers`, then `leftovers --remove {} --token <token>` (the listing shows the token).",
                    h.name
                )
            };
            format!(
                "A folder from an earlier PS3 session is still here, because {why}: {}. It may hold a copy of a game's licence and saves.{advice}",
                h.path.display()
            )
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What the player is told before a start: PS3 session folders that a
/// crash left and that EmuWiz will not clear by itself. Read only.
pub fn leftover_warning(parent: &Path) -> Option<String> {
    let swept = super::super::leftovers::sweep(parent, &holds_rpcs3_profile, false).ok()?;
    leftover_words(&swept.still_here)
}

/// Clears this finder's own PS3 session folders that an earlier crash left
/// behind, by the checks of the `leftovers` command (never relaxed: a folder
/// is kept while a process EmuWiz cannot inspect might use it). Says how many
/// are really gone and which are still here, and why.
pub fn clear_own_leftovers(parent: &Path) -> Option<String> {
    let swept = super::super::leftovers::sweep(parent, &holds_rpcs3_profile, true).ok()?;
    let mut lines = Vec::new();
    if swept.cleared > 0 {
        lines.push(format!(
            "EmuWiz cleared {} folder{} an earlier session left behind.",
            swept.cleared,
            if swept.cleared == 1 { "" } else { "s" }
        ));
    }
    lines.extend(leftover_words(&swept.still_here));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Said before a start with a window, and while it waits. Measured once, on
/// one game; EmuWiz does not promise a time.
pub const FIRST_START_NOTE: &str = "Starting with a window takes several minutes: RPCS3 prepares the game's graphics first (3 to 4 minutes for the one game measured, longer for some). You can stop at any time.";

/// What a look at the player's RPCS3 found for one game (read only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// An update of this game is installed; a session runs without it.
    pub update_installed: bool,
    /// A start with a window takes several minutes.
    pub long_start: bool,
    pub title_id: String,
    /// The player has saves of this game that a session can start from.
    pub has_saves: bool,
    /// PS3 session folders a crash left that EmuWiz will not clear itself.
    pub leftover: Option<String>,
}

/// Why Cheat Finder cannot use the RPCS3 the player chose for Play, if it
/// cannot. Cheat Finder runs the RPCS3 Flatpak only; it never starts another
/// copy in place of the chosen one.
pub fn chosen_copy_problem(chosen: Option<&Choice>) -> Option<String> {
    match chosen {
        None => None,
        Some(Choice::Flatpak { app_id }) if app_id == APP_ID => None,
        Some(Choice::Flatpak { app_id }) => Some(format!(
            "You chose the RPCS3 Flatpak {app_id} for Play. Cheat Finder can use only the RPCS3 \
             Flatpak ({APP_ID}) for now, so it did not start. Choose that one in Emulator Setup \
             to use Cheat Finder with it"
        )),
        Some(Choice::Path { path }) => Some(format!(
            "You chose the RPCS3 at {} for Play. Cheat Finder can use only the RPCS3 Flatpak \
             ({APP_ID}) for now, so it did not start. Choose the Flatpak in Emulator Setup to \
             use Cheat Finder with it",
            path.display()
        )),
    }
}

/// What the page and the command line say before the start.
pub const COPY_NAME: &str = "RPCS3 (Flatpak)";

/// Other copies of RPCS3 on this computer (native, AppImage, portable),
/// found as Play's own discovery finds them. Read only.
fn other_copies() -> Vec<String> {
    let Ok(mut roots) = Rpcs3ProfileDiscoveryRoots::from_environment() else {
        return Vec::new();
    };
    roots.explicit_executables.extend(
        crate::diagnostics::profiles::managed_appimage_executable_for(
            &crate::diagnostics::profiles::discover_managed_appimage_installations(),
            "RPCS3",
        ),
    );
    roots
        .explicit_executables
        .extend(emulator_install_choice::chosen_programs("RPCS3"));
    discover_rpcs3_profiles(&roots)
        .profiles
        .iter()
        .filter(|p| p.eligible && p.installation_type != Rpcs3InstallationType::FlatpakUser)
        .map(|p| {
            format!(
                "{:?} at {}",
                p.installation_type,
                p.configuration_path.display()
            )
        })
        .collect()
}

/// The saved choice and the other copies, in words: `Some` when Cheat Finder
/// must not guess. With no choice saved and another RPCS3 beside the Flatpak,
/// it refuses and points to Emulator Setup; it never picks one by itself.
pub fn copy_problem(chosen: Option<&Choice>, others: &[String]) -> Option<String> {
    if let Some(why) = chosen_copy_problem(chosen) {
        return Some(why);
    }
    if chosen.is_none() && !others.is_empty() {
        return Some(format!(
            "EmuWiz found more than one RPCS3 ({COPY_NAME} and {}) and you have not chosen which \
             one to use. Choose one in Emulator Setup, then try again. Nothing was started",
            others.join(", ")
        ));
    }
    None
}

fn copy_check() -> Result<(), String> {
    let chosen = emulator_install_choice::get("RPCS3");
    let others = if chosen.is_none() {
        other_copies()
    } else {
        Vec::new()
    };
    copy_problem(chosen.as_ref(), &others).map_or(Ok(()), Err)
}

fn rpcs3_config() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .map(|h| h.join(".var/app").join(APP_ID).join("config/rpcs3"))
        .ok_or_else(|| "EmuWiz could not find your home folder".to_string())
}

/// A read-only look at the player's RPCS3 for `content`: the game, the
/// firmware and the game's saves. Starts nothing and changes nothing.
pub fn look(content: &Path) -> Result<Look, String> {
    copy_check()?;
    let config = rpcs3_config()?;
    let program = program_of(content).ok_or_else(|| {
        "EmuWiz found no PlayStation 3 program (EBOOT.BIN) at that place".to_string()
    })?;
    let title_id = title_id_of(&program).ok_or_else(|| {
        "EmuWiz could not tell which PlayStation 3 game this is (no PARAM.SFO beside it)"
            .to_string()
    })?;
    if !config.join("dev_flash").is_dir() {
        return Err(
            "RPCS3 has no firmware installed yet. Start RPCS3 once and install the PlayStation 3 \
             firmware, then check again"
                .into(),
        );
    }
    let saves = config.join("dev_hdd0/home/00000001/savedata");
    let has_saves = std::fs::read_dir(&saves).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&title_id))
    });
    Ok(Look {
        long_start: true,
        update_installed: update_installed(&config, &title_id, &program),
        title_id,
        has_saves,
        leftover: super::super::finder::default_scratch_parent()
            .ok()
            .and_then(|parent| leftover_warning(&parent)),
    })
}

/// Starts a Cheat Finder session for `content` on the player's RPCS3.
/// `parent` is where the session's own folder is made.
pub fn start_for_player(
    content: PathBuf,
    parent: PathBuf,
    options: &Rpcs3Start,
) -> Result<StandaloneRun<Rpcs3Emulator>, StartFailure> {
    copy_check().map_err(refusal)?;
    let profile = profiles::by_id(RPCS3_PROFILE_ID)
        .ok_or_else(|| refusal("Cheat Finder has no PlayStation 3 support in this version"))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| refusal("EmuWiz could not find your home folder"))?;
    let content = program_of(&content).ok_or_else(|| {
        refusal(
            "EmuWiz found no PlayStation 3 program (EBOOT.BIN) at that place. Nothing was started",
        )
    })?;
    let title_id = options
        .title_id
        .clone()
        .or_else(|| title_id_of(&content))
        .ok_or_else(|| {
            refusal(
                "EmuWiz could not tell which PlayStation 3 game this is (no PARAM.SFO beside \
                 it), so Cheat Finder cannot make sure RPCS3 runs the same game. Nothing was \
                 started",
            )
        })?;
    let user_dir = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| home.join(".local/share/flatpak"));
    let commit = installed_flatpak_commit(&user_dir, APP_ID).map_err(|_| {
        refusal(
            "EmuWiz could not find RPCS3 installed as a Flatpak for you, so it cannot start it \
             safely. Install RPCS3 first",
        )
    })?;
    let own = home.join(".var/app").join(APP_ID);
    let config = own.join("config/rpcs3");
    let dev_flash = config.join("dev_flash");
    if !dev_flash.is_dir() {
        return Err(refusal(
            "RPCS3 has no firmware installed yet. Start RPCS3 once and install the PlayStation 3 \
             firmware, then try again",
        ));
    }
    let exdata = config.join("dev_hdd0/home/00000001/exdata");
    let savedata = config.join("dev_hdd0/home/00000001/savedata");
    let test = options.test_graphics || options.test_silent;
    let output = match (options.test_graphics, options.test_silent) {
        (true, _) => Output::Graphics,
        (false, true) => Output::Silent,
        _ => Output::AsPlayed,
    };
    let mut emulator = Rpcs3Emulator::new(
        Rpcs3Flatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            user_dir,
            commit,
            devices: if options.test_graphics {
                Devices::GraphicsOnly
            } else if test {
                Devices::Hidden
            } else {
                Devices::AsInstalled
            },
            protect: vec![own, home.join(".config/rpcs3")],
            extra_options: Vec::new(),
        },
        Rpcs3Files {
            dev_flash,
            exdata: exdata.is_dir().then_some(exdata),
            savedata: savedata.is_dir().then_some(savedata),
            update_installed: update_installed(&config, &title_id, &content),
        },
        &title_id,
        output,
    );
    // The clearing can take a moment: the page says so.
    super::super::standalone::note_start(Some("Clearing an earlier session…"));
    let cleared = clear_own_leftovers(&parent);
    super::super::standalone::note_start(None);
    if let Some(note) = &cleared {
        emulator.add_note(note.clone());
    }
    let has_saves = emulator.save_choices().contains(&SaveChoice::PlayersCopies);
    let waits = Waits {
        connect: start_wait(output == Output::Silent),
        ..Waits::default()
    };
    StandaloneRun::start(
        emulator,
        StandaloneArgs {
            profile,
            scratch_parent: parent,
            content,
            saves: if options.fresh || !has_saves {
                SaveChoice::Fresh
            } else {
                SaveChoice::PlayersCopies
            },
            environment: Environment::from_process(),
            waits,
            kept_logs: default_kept_logs_dir(),
            store_root: StandaloneRun::<Rpcs3Emulator>::default_store(),
            blind: options.blind,
        },
    )
    .map_err(|mut failure| {
        // What the clean-up found is told with a failed start too.
        if let Some(note) = &cleared {
            failure.reason = format!("{} {note}", failure.reason);
        }
        failure
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_with_a_window_may_take_much_longer() {
        assert_eq!(start_wait(true), START_WAIT);
        assert_eq!(start_wait(false), FIRST_WINDOW_START_WAIT);
        assert!(FIRST_WINDOW_START_WAIT > START_WAIT);
    }

    #[test]
    fn with_no_choice_and_another_copy_it_refuses_and_names_both() {
        let others = vec!["Portable at /opt/rpcs3".to_string()];
        let said = copy_problem(None, &others).unwrap();
        assert!(
            said.contains("Emulator Setup")
                && said.contains("RPCS3 (Flatpak)")
                && said.contains("/opt/rpcs3"),
            "{said}"
        );
        assert_eq!(copy_problem(None, &[]), None);
        let own = Choice::Flatpak {
            app_id: APP_ID.into(),
        };
        assert_eq!(
            copy_problem(Some(&own), &others),
            None,
            "a saved choice of the Flatpak decides"
        );
    }

    #[test]
    fn only_the_rpcs3_flatpak_can_be_used_and_another_choice_is_refused_in_words() {
        assert_eq!(chosen_copy_problem(None), None);
        let own = Choice::Flatpak {
            app_id: APP_ID.into(),
        };
        assert_eq!(chosen_copy_problem(Some(&own)), None);
        let path = Choice::Path {
            path: "/opt/rpcs3/rpcs3".into(),
        };
        let said = chosen_copy_problem(Some(&path)).unwrap();
        assert!(
            said.contains("/opt/rpcs3/rpcs3") && said.contains("did not start"),
            "{said}"
        );
        let other = Choice::Flatpak {
            app_id: "org.example.Rpcs3".into(),
        };
        assert!(
            chosen_copy_problem(Some(&other))
                .unwrap()
                .contains("org.example.Rpcs3")
        );
    }

    fn sfo(title: &str) -> Vec<u8> {
        // header(20) + one entry(16) + key table + data table
        let keys = 36usize;
        let key = b"TITLE_ID\0";
        let data = keys + key.len();
        let mut v = Vec::new();
        v.extend_from_slice(b"\0PSF");
        v.extend_from_slice(&0x101u32.to_le_bytes());
        v.extend_from_slice(&(keys as u32).to_le_bytes());
        v.extend_from_slice(&(data as u32).to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&0u16.to_le_bytes());
        v.extend_from_slice(&0x204u16.to_le_bytes());
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(key);
        let mut value = title.as_bytes().to_vec();
        value.resize(16, 0);
        v.extend_from_slice(&value);
        v
    }

    #[test]
    fn the_title_id_is_read_from_a_param_sfo() {
        assert_eq!(
            title_id_from_sfo(&sfo("NPEB00526")).as_deref(),
            Some("NPEB00526")
        );
        assert_eq!(title_id_from_sfo(b"nope"), None);
        assert_eq!(title_id_from_sfo(&sfo("../x")), None);
    }
}

#[cfg(test)]
mod leftover_tests {
    use super::*;
    use crate::cheat_finder::leftovers::StillHere;

    fn here(uncheckable: bool, active: bool, reason: &str) -> StillHere {
        StillHere {
            name: "session-0123456789abcdef".into(),
            path: "/p/session-0123456789abcdef".into(),
            reason: reason.into(),
            uncheckable,
            active,
        }
    }

    #[test]
    fn the_advice_fits_what_the_player_can_really_do() {
        // A running session: nothing to remove, no advice.
        let running = leftover_words(&[here(
            false,
            true,
            "in use: a running Cheat Finder session holds it",
        )])
        .unwrap();
        assert!(
            !running.contains("--remove") && !running.contains("emuwiz-cli"),
            "{running}"
        );
        // A process that cannot be inspected: no token command, the listing explains.
        let unchecked =
            leftover_words(&[here(true, false, "process 1 (x) cannot be checked")]).unwrap();
        assert!(
            unchecked.contains(
                "Run `emuwiz-cli cheat-finder leftovers`; it shows how to check and remove it."
            ) && !unchecked.contains("--token"),
            "{unchecked}"
        );
        // Otherwise the removal command is named, and the wording is not certain.
        let other = leftover_words(&[here(false, false, "changed 5 s ago")]).unwrap();
        assert!(
            other.contains("--remove session-0123456789abcdef --token"),
            "{other}"
        );
        for text in [&running, &unchecked, &other] {
            assert!(
                text.contains("may hold a copy of a game's licence and saves"),
                "{text}"
            );
            assert!(!text.contains("holds a copy of this game's"), "{text}");
        }
    }

    #[test]
    fn nothing_to_clear_says_nothing() {
        let none = std::env::temp_dir().join(format!("no-sessions-{}", std::process::id()));
        assert_eq!(clear_own_leftovers(&none), None);
    }
}

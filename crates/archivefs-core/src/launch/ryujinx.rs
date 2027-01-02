//! Nintendo Switch launch through Ryujinx.
//!
//! Contract, checked against the installed Flatpak (Ryujinx 1.3.3,
//! `io.github.ryubing.Ryujinx`) in an empty scratch home:
//!
//! * `Ryujinx <game file>` starts that `.xci` or `.nsp` directly. The file is
//!   handed over where it is: nothing is extracted, copied or converted, and a
//!   Flatpak gets exactly that one file, read-only.
//! * Ryujinx keeps saves, settings, keys and firmware in its own profile
//!   (`<config>/Ryujinx`; for the Flatpak `~/.var/app/<id>/config/Ryujinx`),
//!   keyed by the game's title, never beside the game file. So a linked game
//!   is handed over as the real file the link leads to.
//! * A Ryujinx that was installed and never started has no profile at all. It
//!   creates one on its first start and then says "Keys not found"; keys and
//!   firmware are installed from its own menu (Actions → Install Keys,
//!   Actions → Install Firmware).
//!
//! EmuWiz never reads the keys or the firmware. The only thing it asks about
//! either is whether the keys file exists, by name (`stat`); it is never
//! opened, copied, hashed or listed. A Switch game file cannot be read
//! without keys, so EmuWiz does not look inside one either: the game is bound
//! by the file's own identity (device, inode, size, times) between the offer
//! and the start, and its catalogue identity stays whatever the library scan
//! recorded.

use std::path::{Path, PathBuf};

use super::installation::{LaunchInstallation, VisibilityPlan};
use super::installation_known::{
    KnownEmulator, KnownInstallRoots, discover_appimages, discover_flatpaks, flatpak_binary,
};
use super::linked_content::{LaunchContent, resolve_launch_content};
use super::process_spawn::{
    CapturedFileIdentity, PreparedProcessCommand, WatchedProcess, capture_file_identity,
    spawn_watched_process,
};

pub const ADAPTER_ID: &str = "ryujinx";
pub const PLATFORM_ID: &str = "Switch";
pub const FLATPAK_APP_ID: &str = "io.github.ryubing.Ryujinx";
/// Every Flatpak name Ryujinx is installed under, in the order looked for.
/// Each keeps its own profile folder.
pub const FLATPAK_APP_IDS: &[&str] = &[FLATPAK_APP_ID, "app.ryujinx.Ryujinx"];
/// Inside the profile folder. Checked for existence only.
pub const KEYS_FILE: &str = "system/prod.keys";
/// What a person does about missing keys, in Ryujinx's own words.
pub const KEYS_HOW_TO: &str = "Open Ryujinx and choose Actions > Install Keys, then Actions > Install Firmware. EmuWiz never reads your keys or firmware; it only checks that the keys file is there.";

const NATIVE_NAMES: [&str; 2] = ["Ryujinx", "ryujinx"];

pub const RYUJINX: KnownEmulator = KnownEmulator {
    id: "Ryujinx",
    appimage_stems: &["ryujinx"],
    flatpak_ids: FLATPAK_APP_IDS,
    portable_markers: &[],
};

/// Where an installation and its profile are looked for.
#[derive(Clone, Debug)]
pub struct Roots {
    pub known: KnownInstallRoots,
    /// `$XDG_CONFIG_HOME` (default `~/.config`), for a Ryujinx that is not a
    /// Flatpak.
    pub config_home: PathBuf,
}

impl Roots {
    #[must_use]
    pub fn from_environment() -> Option<Self> {
        let known = KnownInstallRoots::from_environment()?;
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| known.home.join(".config"));
        Some(Self { known, config_home })
    }
}

/// One Ryujinx that can be started, and the profile it uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    /// The program that is started: `flatpak` for a Flatpak.
    pub executable: PathBuf,
    pub installation: LaunchInstallation,
    /// Ryujinx's own profile folder. It need not exist yet.
    pub profile: PathBuf,
}

impl Installation {
    #[must_use]
    pub fn keys_path(&self) -> PathBuf {
        self.profile.join(KEYS_FILE)
    }

    /// Whether the keys file is there. Existence and size only (`stat`): the
    /// file is never opened.
    #[must_use]
    pub fn keys_present(&self) -> bool {
        std::fs::metadata(self.keys_path()).is_ok_and(|keys| keys.is_file() && keys.len() > 0)
    }

    /// What is missing, where it belongs and what to do.
    #[must_use]
    pub fn keys_missing_words(&self) -> String {
        format!(
            "Ryujinx is installed ({}) but has no keys yet, so it cannot start a game. {KEYS_HOW_TO} (Checked for: {})",
            self.kind_label(),
            self.keys_path().display()
        )
    }

    /// "Flatpak", "AppImage" or "installed program", for a status line.
    #[must_use]
    pub fn kind_label(&self) -> &'static str {
        match self.installation {
            LaunchInstallation::Flatpak { .. } => "Flatpak",
            LaunchInstallation::AppImage { .. } => "AppImage",
            LaunchInstallation::Native => "installed program",
        }
    }
}

fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The Ryujinx to use: the Flatpak EmuWiz installs and updates first, then an
/// AppImage in `~/Applications`, then a program on `PATH`. A Flatpak under
/// another name comes last: EmuWiz learned of it later, and it must not take
/// the place of the Ryujinx a player already uses, which has other saves and
/// (for now) cannot be chosen back. `Err` is a plain reason.
pub fn discover(roots: &Roots) -> Result<Installation, String> {
    if let Some(found) = flatpak(roots, |app_id| app_id == FLATPAK_APP_ID) {
        return found;
    }
    if let Some(found) = program(roots) {
        return Ok(found);
    }
    flatpak(roots, |_| true).unwrap_or_else(|| {
        Err("Ryujinx is not installed. Install it from Emulators, then re-check this game.".into())
    })
}

/// The first installed Flatpak whose name is `wanted`.
fn flatpak(roots: &Roots, wanted: impl Fn(&str) -> bool) -> Option<Result<Installation, String>> {
    let found = discover_flatpaks(&RYUJINX, &roots.known)
        .into_iter()
        .find(|found| wanted(&found.app_id))?;
    let installation = || {
        let executable = flatpak_binary(&roots.known).ok_or_else(|| {
            "Ryujinx is installed as a Flatpak, but the flatpak program itself was not found. Install Flatpak, then re-check.".to_string()
        })?;
        Ok(Installation {
            executable,
            installation: LaunchInstallation::Flatpak {
                app_id: found.app_id.clone(),
            },
            profile: roots
                .known
                .home
                .join(".var/app")
                .join(&found.app_id)
                .join("config/Ryujinx"),
        })
    };
    Some(installation())
}

/// An AppImage in `~/Applications`, then a program on `PATH`.
fn program(roots: &Roots) -> Option<Installation> {
    let profile = roots.config_home.join("Ryujinx");
    if let Some(appimage) = discover_appimages(&RYUJINX, &roots.known)
        .into_iter()
        .next()
    {
        return Some(Installation {
            executable: appimage.path,
            installation: LaunchInstallation::AppImage {
                extract_and_run: false,
            },
            profile,
        });
    }
    roots
        .known
        .path_dirs
        .iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| NATIVE_NAMES.iter().map(move |name| dir.join(name)))
        .find(|candidate| executable_file(candidate))
        .map(|executable| Installation {
            executable,
            installation: LaunchInstallation::Native,
            profile,
        })
}

/// Whether `path` is named like a game file Ryujinx starts directly.
#[must_use]
pub fn is_game_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("xci") || extension.eq_ignore_ascii_case("nsp")
        })
}

/// One game file as it was checked: where it really is and what it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    /// The library row and the real file it leads to (the same path when no
    /// link is involved).
    pub content: LaunchContent,
    /// The real file's identity. Nothing inside the file is read.
    pub identity: CapturedFileIdentity,
}

/// Checks the library row and resolves a linked one through the shared link
/// gate. Only names and `stat` results are used. `Err` is a plain reason.
pub fn inspect_game(row: &Path) -> Result<Game, String> {
    if !row.is_absolute() {
        return Err("the game's path is not absolute".into());
    }
    if !is_game_path(row) {
        return Err("Ryujinx is started with a .xci or .nsp game file; this is neither.".into());
    }
    let content = resolve_launch_content(row)?;
    let (metadata, identity) = capture_file_identity(&content.real)
        .map_err(|error| format!("{} cannot be used: {error}", row.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{} is not a game file", row.display()));
    }
    if metadata.len() == 0 {
        return Err(format!("{} is empty", row.display()));
    }
    Ok(Game {
        identity: content.bound.unwrap_or(identity),
        content,
    })
}

/// Why Play is not offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No Ryujinx that can be started.
    NotInstalled(String),
    /// Ryujinx is installed and its profile has no keys file yet. It can be
    /// opened so the person can install them there.
    KeysMissing(Installation),
    /// The game file cannot be used.
    Game(String),
}

impl Refusal {
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::NotInstalled(why) | Self::Game(why) => why.clone(),
            Self::KeysMissing(installation) => installation.keys_missing_words(),
        }
    }
}

/// Everything Play was offered on; compared again just before the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub installation: Installation,
    pub game: Game,
}

/// Whether `row` can be started in Ryujinx now.
pub fn offer(row: &Path, roots: &Roots) -> Result<Offer, Refusal> {
    let game = inspect_game(row).map_err(Refusal::Game)?;
    let installation = discover(roots).map_err(Refusal::NotInstalled)?;
    if !installation.keys_present() {
        return Err(Refusal::KeysMissing(installation));
    }
    Ok(Offer { installation, game })
}

/// The exact program and arguments. With a game: that one real file, which a
/// Flatpak is shown read-only and nothing else. Without: Ryujinx alone, for
/// setting it up.
pub fn command(
    installation: &Installation,
    game: Option<&Game>,
) -> Result<PreparedProcessCommand, String> {
    let mut visibility = VisibilityPlan::new();
    let mut arguments = Vec::new();
    if let Some(game) = game {
        visibility.read_only(&game.content.real, "the game file");
        arguments.push(game.content.real.clone().into_os_string());
    }
    let arguments = installation
        .installation
        .wrap_arguments(&visibility, arguments)
        .map_err(|error| format!("Ryujinx cannot be given this game: {error}"))?;
    Ok(PreparedProcessCommand {
        executable: installation.executable.clone(),
        arguments,
        working_directory: None,
    })
}

/// Repeats every check and returns the command only when the installation,
/// the game file and (for a linked game) where its link leads are all exactly
/// what was offered.
pub fn recheck(offered: &Offer, roots: &Roots) -> Result<PreparedProcessCommand, String> {
    let now = offer(&offered.game.content.row, roots).map_err(|refusal| refusal.explanation())?;
    if now.installation != offered.installation {
        return Err(
            "Ryujinx changed after this game was checked; nothing was started. Try again.".into(),
        );
    }
    if now.game != offered.game {
        return Err(if offered.game.content.linked() {
            "the linked game changed or now leads somewhere else; nothing was started. Try again."
        } else {
            "the game file changed after it was checked; nothing was started. Try again."
        }
        .into());
    }
    command(&now.installation, Some(&now.game))
}

fn environment_roots() -> Result<Roots, String> {
    Roots::from_environment().ok_or_else(|| "the home folder is unknown".to_string())
}

/// Starts the offered game after [`recheck`].
pub fn launch(offered: &Offer) -> Result<WatchedProcess, String> {
    let command = recheck(offered, &environment_roots()?)?;
    spawn_watched_process(&command).map_err(|error| format!("Ryujinx could not start: {error}"))
}

/// Opens Ryujinx with no game, so the person can install keys and firmware
/// there. Nothing of the person's is shown to a Flatpak beyond what its own
/// permissions already allow.
pub fn open_for_setup() -> Result<WatchedProcess, String> {
    let installation = discover(&environment_roots()?)?;
    spawn_watched_process(&command(&installation, None)?)
        .map_err(|error| format!("Ryujinx could not start: {error}"))
}

#[cfg(test)]
mod tests;

//! PS3 titles RPCS3 already has installed, read from its own profile.
//!
//! Read only: EmuWiz creates, moves, renames and deletes nothing in an RPCS3
//! profile, whoever installed the title (RPCS3 itself, EmuWiz's Install Game,
//! or the player by hand). One listing of `<dev_hdd0>/game` (capped) and one
//! bounded `PARAM.SFO` read per folder; no other file is opened. A link
//! inside the install folder is never followed. The folder RPCS3 itself is
//! configured with (`dev_hdd0`, including one RPCS3's own `vfs.yml` names)
//! is used as it is.
//!
//! What a folder is comes from its own `PARAM.SFO` (`CATEGORY`) and whether
//! it holds a program RPCS3 can start (`USRDIR/EBOOT.BIN`), never from its
//! name. The title shown is the title's own metadata, for display only.
//!
//! These functions read the disk: call them from a background worker, never
//! from the interface thread.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::launch::process_spawn::PreparedProcessCommand;
use crate::launch::rpcs3_packages::{installed_param_sfo, rpcs3_boot_command};
use crate::patch_manager::{
    Rpcs3InstallationType, Rpcs3LaunchBinding, Rpcs3ProfileDiscoveryRoots, discover_rpcs3_profiles,
    resolve_rpcs3_native_launch_binding,
};

/// The most folders one install folder listing looks at.
pub const MAX_INSTALLED_PS3_FOLDERS: usize = 4096;
/// The most of RPCS3's `vfs.yml` that is read.
const MAX_VFS_BYTES: u64 = 64 * 1024;
const MAX_DISPLAY_CHARS: usize = 128;

/// Why an installed title cannot be started in RPCS3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStartableReason {
    Ps1Classic,
    Ps2Classic,
    /// A PSP title or mini sold for PS3.
    PspTitle,
    /// No `USRDIR/EBOOT.BIN` (as a real file).
    NoProgram,
    /// The folder is not named after the title its `PARAM.SFO` states.
    FolderNameDiffers,
    /// A kind EmuWiz does not know; the text is the stated category.
    UnknownKind(String),
}

impl NotStartableReason {
    /// The plain reason Blue shows.
    pub fn sentence(&self) -> String {
        match self {
            Self::Ps1Classic => "Installed. RPCS3 cannot start this: it is a PS1 Classic.".into(),
            Self::Ps2Classic => "Installed. RPCS3 cannot start this: it is a PS2 Classic.".into(),
            Self::PspTitle => {
                "Installed. RPCS3 cannot start this: it is a PSP title sold for PS3.".into()
            }
            Self::NoProgram => "Installed, but it has no program RPCS3 can start \
                                (no USRDIR/EBOOT.BIN)."
                .into(),
            Self::FolderNameDiffers => "Installed, but its folder is not named after the game \
                                        it says it is, so EmuWiz does not start it."
                .into(),
            Self::UnknownKind(category) => format!(
                "Installed, but EmuWiz does not know what kind of title this is \
                 (category {category}), so it does not start it."
            ),
        }
    }
}

/// What an installed folder is to the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalledPs3Kind {
    /// A PS3 game with a program RPCS3 can start.
    Game,
    /// A homebrew or network application with a program RPCS3 can start.
    HomebrewApp,
    /// Installed, but there is nothing RPCS3 can start.
    NotStartable(NotStartableReason),
    /// Data of a game (an update or add-on): never a game of its own.
    GameData,
}

impl InstalledPs3Kind {
    pub fn startable(&self) -> bool {
        matches!(self, Self::Game | Self::HomebrewApp)
    }

    /// The one word or two Blue shows beside the title.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Game => "Game",
            Self::HomebrewApp => "Homebrew app",
            Self::NotStartable(_) => "Cannot be started in RPCS3",
            Self::GameData => "Game data",
        }
    }
}

/// One folder of `<dev_hdd0>/game` that states what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPs3Title {
    pub folder: PathBuf,
    /// `PARAM.SFO` `TITLE_ID` (the serial).
    pub title_id: String,
    /// `PARAM.SFO` `TITLE`: display only, never identity.
    pub title: Option<String>,
    pub category: Option<String>,
    /// `APP_VER` when stated, otherwise `VERSION`.
    pub app_version: Option<String>,
    /// `USRDIR/EBOOT.BIN` is there as a real file in a real folder.
    pub has_eboot: bool,
    pub kind: InstalledPs3Kind,
}

impl InstalledPs3Title {
    /// The folder's own name inside `<dev_hdd0>/game`.
    pub fn folder_name(&self) -> String {
        self.folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

impl InstalledPs3Title {
    /// This title as the Library's installer-neutral record. Game data is
    /// not a game and has no record.
    pub fn record(&self) -> Option<crate::launch::installed_game::InstalledGameRecord> {
        use crate::launch::installed_game::{
            InstalledGameIdentity, InstalledGameRecord, InstallerKind,
        };
        let startable = match &self.kind {
            InstalledPs3Kind::Game | InstalledPs3Kind::HomebrewApp => Ok(()),
            InstalledPs3Kind::NotStartable(reason) => Err(reason.sentence()),
            InstalledPs3Kind::GameData => return None,
        };
        Some(InstalledGameRecord {
            identity: InstalledGameIdentity {
                installer: InstallerKind::Rpcs3,
                platform: "PS3".into(),
                stable_id: self.title_id.clone(),
            },
            title: self.title.clone(),
            version: self.app_version.clone(),
            install_folder: self.folder.clone(),
            startable,
        })
    }
}

/// What one install folder holds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ps3InstalledInventory {
    /// In title-ID order, then folder order.
    pub titles: Vec<InstalledPs3Title>,
    /// Folders that are not listed, each with why (`name: reason`).
    pub skipped: Vec<String>,
    /// The listing is not the whole folder: it stopped at
    /// [`MAX_INSTALLED_PS3_FOLDERS`], or reading the folder failed part way.
    /// Games missing from an incomplete listing are never judged removed.
    pub capped: bool,
    /// The install folder itself was there and could be listed. When it is
    /// false nothing is known about what is installed: an empty inventory
    /// then is no evidence that a game was removed.
    pub listed: bool,
}

impl Ps3InstalledInventory {
    /// This install folder as the Library is told about it: the games that
    /// can be played, and exactly what the listing could not judge.
    pub fn library_report(
        &self,
        dev_hdd0: &Path,
    ) -> crate::launch::installed_game::InstalledFolderReport {
        crate::launch::installed_game::InstalledFolderReport {
            install_root: dev_hdd0.join("game"),
            listed: self.listed,
            complete: !self.capped,
            records: self
                .titles
                .iter()
                .filter_map(InstalledPs3Title::record)
                .collect(),
            // A folder that is there but could not be listed as a title
            // says nothing about the game of that name.
            not_judged: self
                .skipped
                .iter()
                .filter_map(|line| line.split_once(": "))
                .map(|(name, _)| name.to_string())
                .collect(),
        }
    }
}

/// A title ID as a `PARAM.SFO` states it: nine capital letters and digits
/// (`NPEB00747`; homebrew uses forms such as `NP00PKGI3`).
pub fn valid_installed_ps3_title_id(id: &str) -> bool {
    id.len() == 9
        && id
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// A folder name that can be passed on safely: letters, digits, `_` and `-`,
/// starting with a letter or digit, at most 32 characters. (Game data
/// folders are often the title ID with a suffix.)
fn usable_folder_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Metadata text made safe to show: control characters become spaces, the
/// ends are trimmed and the length is bounded. `None` when nothing is left.
fn display_text(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let shown: String = cleaned.trim().chars().take(MAX_DISPLAY_CHARS).collect();
    (!shown.is_empty()).then_some(shown)
}

fn kind_of(category: Option<&str>, has_eboot: bool, folder_is_title: bool) -> InstalledPs3Kind {
    use InstalledPs3Kind::{Game, GameData, HomebrewApp, NotStartable};
    match category {
        Some("GD") => GameData,
        Some("1P") => NotStartable(NotStartableReason::Ps1Classic),
        Some("2P" | "2G") => NotStartable(NotStartableReason::Ps2Classic),
        Some("PP" | "MN") => NotStartable(NotStartableReason::PspTitle),
        _ if !has_eboot => NotStartable(NotStartableReason::NoProgram),
        Some("HG" | "DG" | "CB") if !folder_is_title => {
            NotStartable(NotStartableReason::FolderNameDiffers)
        }
        Some("HG" | "DG") => Game,
        Some("CB") => HomebrewApp,
        other => NotStartable(NotStartableReason::UnknownKind(
            other
                .and_then(display_text)
                .unwrap_or_else(|| "not stated".into()),
        )),
    }
}

/// What the folder `<dev_hdd0>/game/<name>` is, read now. `Err` says in
/// plain words why it is not listed (a link, not a folder, no `PARAM.SFO`,
/// an unreadable one, no title ID).
pub fn inspect_installed_ps3_folder(
    dev_hdd0: &Path,
    name: &str,
) -> Result<InstalledPs3Title, String> {
    // Checked before it is joined, so it cannot leave the install folder.
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err("not a folder name".into());
    }
    let folder = dev_hdd0.join("game").join(name);
    let metadata = fs::symlink_metadata(&folder).map_err(|_| "it is not there".to_string())?;
    if metadata.file_type().is_symlink() {
        return Err("a link (links are not followed)".into());
    }
    if !metadata.is_dir() {
        return Err("not a folder".into());
    }
    match fs::symlink_metadata(folder.join("PARAM.SFO")) {
        Err(_) => return Err("no PARAM.SFO (not an installed title)".into()),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err("its PARAM.SFO is a link (links are not followed)".into());
        }
        Ok(_) => {}
    }
    if !usable_folder_name(name) {
        return Err("its folder name is not one EmuWiz passes on".into());
    }
    let sfo = installed_param_sfo(&folder)
        .ok_or_else(|| "its PARAM.SFO could not be read".to_string())?;
    let title_id = sfo
        .get_text("TITLE_ID")
        .filter(|id| valid_installed_ps3_title_id(id))
        .ok_or_else(|| "its PARAM.SFO does not state a title ID".to_string())?
        .to_string();
    let category = sfo.get_text("CATEGORY").and_then(display_text);
    let has_eboot = real_directory(&folder.join("USRDIR"))
        && real_file(&folder.join("USRDIR").join("EBOOT.BIN"));
    let kind = kind_of(category.as_deref(), has_eboot, name == title_id);
    Ok(InstalledPs3Title {
        title: sfo.get_text("TITLE").and_then(display_text),
        app_version: sfo
            .get_text("APP_VER")
            .or_else(|| sfo.get_text("VERSION"))
            .and_then(display_text),
        category,
        has_eboot,
        kind,
        title_id,
        folder,
    })
}

/// Everything installed under `<dev_hdd0>/game`. A missing or unreadable
/// install folder gives an empty inventory. Files in the install folder are
/// ignored; folders that are not titles are named in `skipped`.
pub fn installed_ps3_titles(dev_hdd0: &Path) -> Ps3InstalledInventory {
    let Ok(listing) = fs::read_dir(dev_hdd0.join("game")) else {
        return Ps3InstalledInventory::default();
    };
    installed_ps3_titles_from(dev_hdd0, listing)
}

fn installed_ps3_titles_from(
    dev_hdd0: &Path,
    listing: impl Iterator<Item = std::io::Result<fs::DirEntry>>,
) -> Ps3InstalledInventory {
    let mut inventory = Ps3InstalledInventory {
        listed: true,
        ..Ps3InstalledInventory::default()
    };
    let mut names = Vec::new();
    for entry in listing {
        if names.len() >= MAX_INSTALLED_PS3_FOLDERS {
            inventory.capped = true;
            break;
        }
        match entry {
            Ok(entry) => names.push(entry.file_name()),
            Err(_) => {
                // An I/O error part way: what was read is a partial view.
                inventory.capped = true;
                break;
            }
        }
    }
    names.sort();
    for name in names {
        let Some(name) = name.to_str() else {
            inventory
                .skipped
                .push(format!("{}: its name is not text", name.to_string_lossy()));
            continue;
        };
        match inspect_installed_ps3_folder(dev_hdd0, name) {
            Ok(title) => inventory.titles.push(title),
            // A plain file beside the titles is not worth a line.
            Err(reason) if reason == "not a folder" => {}
            Err(reason) => inventory.skipped.push(format!("{name}: {reason}")),
        }
    }
    inventory.titles.sort_by(|left, right| {
        (&left.title_id, &left.folder).cmp(&(&right.title_id, &right.folder))
    });
    inventory
}

/// Where RPCS3 keeps `dev_hdd0` for one profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rpcs3HddLocation {
    /// `<profile>/dev_hdd0`: RPCS3's own `vfs.yml` is absent or names it.
    Default(PathBuf),
    /// Another folder, named by RPCS3's own `vfs.yml`.
    Custom(PathBuf),
    /// `vfs.yml` names a folder EmuWiz cannot work out; nothing is listed
    /// rather than the wrong folder.
    Unresolved(String),
}

fn unquoted(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// The value of one top-level `key: value` line; no other line is kept.
fn vfs_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        line.strip_prefix(key)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(unquoted)
    })
}

/// Where RPCS3 keeps `/dev_hdd0/` (installed games) for this profile.
pub fn rpcs3_dev_hdd0_location(configuration_path: &Path) -> Rpcs3HddLocation {
    rpcs3_vfs_location(configuration_path, "dev_hdd0")
}

/// Where RPCS3 keeps `/dev_flash/` (the PS3 system software) for this profile.
pub fn rpcs3_dev_flash_location(configuration_path: &Path) -> Rpcs3HddLocation {
    rpcs3_vfs_location(configuration_path, "dev_flash")
}

/// Reads RPCS3's own `vfs.yml` for exactly two fields, the named device
/// folder and the `$(EmulatorDir)` it may be written relative to. Nothing else
/// in the file is kept, shown or passed on. The file is a real file of bounded
/// size; absent means the default location.
fn rpcs3_vfs_location(configuration_path: &Path, device: &str) -> Rpcs3HddLocation {
    use std::io::Read;
    let default = configuration_path.join(device);
    // The first of RPCS3's two places for the file that holds anything.
    let Some(path) = [
        configuration_path.join("vfs.yml"),
        configuration_path.join("config").join("vfs.yml"),
    ]
    .into_iter()
    .find(|path| fs::symlink_metadata(path).is_ok()) else {
        return Rpcs3HddLocation::Default(default);
    };
    // A link or anything else that is not a plain file is not read, and the
    // default folder is not assumed in its place.
    let Ok(file) = crate::launch::process_spawn::open_regular_file_nonblocking(&path) else {
        return Rpcs3HddLocation::Unresolved("RPCS3's vfs.yml could not be read".into());
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_VFS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_VFS_BYTES
    {
        return Rpcs3HddLocation::Unresolved("RPCS3's vfs.yml could not be read".into());
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Rpcs3HddLocation::Unresolved("RPCS3's vfs.yml is not text".into());
    };
    let Some(stated) = vfs_field(text, &format!("/{device}/")).filter(|value| !value.is_empty())
    else {
        return Rpcs3HddLocation::Default(default);
    };
    let unresolved = || {
        Rpcs3HddLocation::Unresolved(format!(
            "RPCS3's vfs.yml names a {device} folder EmuWiz cannot work out"
        ))
    };
    let resolved = match stated.strip_prefix("$(EmulatorDir)") {
        Some(rest) => {
            let base = match vfs_field(text, "$(EmulatorDir)").filter(|value| !value.is_empty()) {
                Some(emulator_dir) => PathBuf::from(emulator_dir),
                None => configuration_path.to_path_buf(),
            };
            base.join(rest.trim_start_matches('/'))
        }
        None => PathBuf::from(stated),
    };
    // Any other placeholder, a relative path or a path that climbs is not
    // guessed at.
    if resolved.to_string_lossy().contains("$(")
        || !resolved.is_absolute()
        || resolved
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return unresolved();
    }
    // Compared without a trailing separator.
    let resolved: PathBuf = resolved.components().collect();
    if resolved == default {
        Rpcs3HddLocation::Default(default)
    } else {
        Rpcs3HddLocation::Custom(resolved)
    }
}

/// One RPCS3 profile and what it has installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rpcs3InstalledProfile {
    pub profile_id: String,
    pub installation: Rpcs3InstallationType,
    pub configuration_path: PathBuf,
    /// `None` when the location could not be worked out (`note` says why).
    pub dev_hdd0: Option<PathBuf>,
    /// `dev_hdd0` is a folder RPCS3's own `vfs.yml` names.
    pub custom_location: bool,
    /// The RPCS3 that plays this profile's titles, or why there is none.
    pub binding: Result<Rpcs3LaunchBinding, String>,
    pub inventory: Ps3InstalledInventory,
    /// Why nothing is listed for this profile, when that is the case.
    pub note: Option<String>,
}

impl Rpcs3InstalledProfile {
    /// How Blue names the profile.
    pub fn label(&self) -> String {
        let kind = match self.installation {
            Rpcs3InstallationType::Native => "RPCS3",
            Rpcs3InstallationType::FlatpakUser => "RPCS3 (Flatpak)",
            Rpcs3InstallationType::Portable => "RPCS3 (AppImage)",
            Rpcs3InstallationType::Explicit => "RPCS3 (chosen folder)",
        };
        if self.custom_location {
            format!("{kind}, custom game folder")
        } else {
            kind.to_string()
        }
    }
}

/// Every RPCS3 profile found and its installed titles.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rpcs3InstalledScan {
    pub profiles: Vec<Rpcs3InstalledProfile>,
}

impl Rpcs3InstalledScan {
    /// The first profile, with a usable RPCS3, that has `title_id` installed
    /// as something RPCS3 can start.
    pub fn startable(
        &self,
        title_id: &str,
    ) -> Option<(&Rpcs3InstalledProfile, &InstalledPs3Title)> {
        self.profiles
            .iter()
            .filter(|profile| profile.binding.is_ok())
            .find_map(|profile| {
                profile
                    .inventory
                    .titles
                    .iter()
                    .find(|title| title.title_id == title_id && title.kind.startable())
                    .map(|title| (profile, title))
            })
    }
}

/// Looks at RPCS3's native profile, its Flatpak profile and any folder its
/// own `vfs.yml` names, and lists what each has installed. Two profile
/// entries that share one `dev_hdd0` (a native RPCS3 and an AppImage using
/// the same folder) are listed once, with the RPCS3 that can be started.
pub fn scan_rpcs3_installed(roots: &Rpcs3ProfileDiscoveryRoots) -> Rpcs3InstalledScan {
    scan_rpcs3_installed_gated(roots, &|_| Some(Box::new(())))
}

/// [`scan_rpcs3_installed`], asking `admit` before each game folder is
/// listed. `admit` hands back something to hold while that folder is read
/// (a reader permit counted against the storage's budget), or `None` when
/// the folder's storage is not answering: that folder is then not read at
/// all and its inventory says it could not be listed.
pub fn scan_rpcs3_installed_gated(
    roots: &Rpcs3ProfileDiscoveryRoots,
    admit: &dyn Fn(&Path) -> Option<Box<dyn std::any::Any>>,
) -> Rpcs3InstalledScan {
    let mut scan = Rpcs3InstalledScan::default();
    for profile in discover_rpcs3_profiles(roots).profiles {
        if !profile.eligible {
            continue;
        }
        let binding =
            resolve_rpcs3_native_launch_binding(&profile).map_err(|blocker| blocker.detail);
        let (dev_hdd0, custom_location, note) =
            match rpcs3_dev_hdd0_location(&profile.configuration_path) {
                Rpcs3HddLocation::Default(path) => (Some(path), false, None),
                Rpcs3HddLocation::Custom(path) => (Some(path), true, None),
                Rpcs3HddLocation::Unresolved(reason) => (None, false, Some(reason)),
            };
        if let Some(seen) = scan
            .profiles
            .iter_mut()
            .find(|seen| seen.dev_hdd0.is_some() && seen.dev_hdd0 == dev_hdd0)
        {
            if seen.binding.is_err() && binding.is_ok() {
                seen.binding = binding;
                seen.installation = profile.installation_type;
                seen.profile_id = profile.profile_id;
            }
            continue;
        }
        let mut note = note;
        let inventory = match dev_hdd0.as_deref() {
            Some(dev_hdd0) => match admit(&dev_hdd0.join("game")) {
                Some(_reading) => installed_ps3_titles(dev_hdd0),
                None => {
                    note = Some("its storage is not answering, so it was not read".into());
                    Ps3InstalledInventory::default()
                }
            },
            None => Ps3InstalledInventory::default(),
        };
        scan.profiles.push(Rpcs3InstalledProfile {
            profile_id: profile.profile_id,
            installation: profile.installation_type,
            configuration_path: profile.configuration_path,
            dev_hdd0,
            custom_location,
            binding,
            inventory,
            note,
        });
    }
    scan
}

/// The command that starts an installed title, checked again now:
/// `rpcs3 --no-gui <dev_hdd0>/game/<TITLE_ID>/USRDIR/EBOOT.BIN`.
///
/// The folder is read afresh. It is refused in plain words unless it is
/// still a title RPCS3 can start and its own `PARAM.SFO` still states
/// `expected_title_id` (the title the player chose from the list).
pub fn installed_ps3_entry_play_command(
    binding: &Rpcs3LaunchBinding,
    dev_hdd0: &Path,
    expected_title_id: &str,
) -> Result<PreparedProcessCommand, String> {
    if !valid_installed_ps3_title_id(expected_title_id) {
        return Err(format!("{expected_title_id} is not a PS3 title ID"));
    }
    let title = inspect_installed_ps3_folder(dev_hdd0, expected_title_id)
        .map_err(|reason| format!("{expected_title_id} can no longer be started: {reason}"))?;
    if title.title_id != expected_title_id {
        return Err(format!(
            "the installed game says it is {}, not {expected_title_id}",
            title.title_id
        ));
    }
    match &title.kind {
        InstalledPs3Kind::Game | InstalledPs3Kind::HomebrewApp => {}
        InstalledPs3Kind::NotStartable(reason) => return Err(reason.sentence()),
        InstalledPs3Kind::GameData => {
            return Err("this is game data, not a game RPCS3 can start".into());
        }
    }
    rpcs3_boot_command(binding, title.folder.join("USRDIR").join("EBOOT.BIN"))
}

/// One line of the installed list: a title, the game data that belongs to
/// it, and the Library entries that are the same game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps3InstalledEntry<'a, Row> {
    pub title: &'a InstalledPs3Title,
    /// Game data folders (updates, add-ons) stating the same title ID.
    pub data: Vec<&'a InstalledPs3Title>,
    /// Library entries of the same title ID: the same game, not another.
    pub library_rows: &'a [Row],
}

/// Joins an inventory with the Library by exact title ID. Every title is
/// ONE entry: game data is listed under the title it belongs to (game data
/// whose game is not installed is an entry of its own, still game data),
/// and a title the Library already has carries that Library entry instead
/// of becoming a second game.
pub fn join_installed_with_library<'a, Row>(
    inventory: &'a Ps3InstalledInventory,
    library_by_title: &'a BTreeMap<String, Vec<Row>>,
) -> Vec<Ps3InstalledEntry<'a, Row>> {
    let is_data = |title: &InstalledPs3Title| title.kind == InstalledPs3Kind::GameData;
    let has_base = |title_id: &str| {
        inventory
            .titles
            .iter()
            .any(|title| title.title_id == title_id && !is_data(title))
    };
    inventory
        .titles
        .iter()
        .filter(|title| !is_data(title) || !has_base(&title.title_id))
        .map(|title| Ps3InstalledEntry {
            title,
            data: if is_data(title) {
                Vec::new()
            } else {
                inventory
                    .titles
                    .iter()
                    .filter(|other| is_data(other) && other.title_id == title.title_id)
                    .collect()
            },
            library_rows: library_by_title
                .get(&title.title_id)
                .map_or(&[][..], Vec::as_slice),
        })
        .collect()
}

#[cfg(test)]
mod tests;

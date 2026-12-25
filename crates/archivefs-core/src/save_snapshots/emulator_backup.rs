//! One emulator's settings and saves, backed up as one verified whole before a
//! second version of that emulator first runs on them ("shared" side-by-side
//! mode, owner 2026-12-25: "preserve existing data, back up before shared
//! configuration changes"), and put back as one whole.
//!
//! - [`emulator_places`] names only places EmuWiz really knows for that
//!   emulator's layout: its settings files and its save folders, never
//!   installed games, updates, DLC or caches. Anything not certain (a folder
//!   moved to a place of the person's own, an emulator EmuWiz has no layout
//!   for) is [`EmulatorPlaces::NotKnown`], and shared mode is not offered.
//! - [`back_up_emulator_for_shared`] copies every place that exists through
//!   the ordinary snapshot code (each one a verified [`SaveSnapshot`]), all or
//!   nothing: free space first, refused while the emulator runs or when that
//!   is not known, every file verified, published by one rename. A place not
//!   there yet (the emulator never opened) is recorded as such, so a later
//!   "go back" knows nothing was lost there.
//! - [`restore_emulator_backup`] puts back the settings only (the usual way
//!   back to the older version) or the saves only (its own press: the number
//!   of newer save files from [`newer_save_files`] is said first, and the
//!   press carries that number, so it is refused if it is no longer true).
//!   It first backs up what is there now (the same way), then swaps every
//!   chosen folder, checks it, and puts back and checks the folders already
//!   swapped if anything differs or fails.
//! - One backup or restore of an emulator at a time (a lock file), and
//!   [`recover_interrupted_restores`] settles what one that stopped part-way
//!   left behind before anything else runs, as one whole: either every
//!   folder keeps the restored copy (the restore had finished putting them
//!   all back) or every folder goes back to what was there before it.
//! - Anything EmuWiz removes beside the emulator's folders is first renamed
//!   to a "gone" name in one step, so a removal cut short is never taken
//!   for a folder to keep or put back; the next tidy-up finishes it.
//!
//! Settings can hold sign-ins: copies are only the user's (folders 0700,
//! files 0600), and no message or error names a file inside a place or
//! quotes any contents. Each backup's list of files names them; it stays in
//! EmuWiz's own private folder.

use super::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshot,
    SaveSnapshotError, SaveSnapshotManifest, SaveSnapshotRequest,
    tree_restore::safety::{FilesystemSpace, RestoreSpaceProvider},
};
use crate::persistent_state_inventory::StateEmulator;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

/// Room kept free beyond the copies themselves.
const SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
/// Settings files read to find a moved folder are small; anything larger is
/// not read and the layout counts as not known.
const MAX_SETTINGS_READ: u64 = 1024 * 1024;
/// A backup's own lists of files (as the snapshot history allows).
const MAX_LIST_READ: u64 = 4 * 1024 * 1024;
const GROUP_FILE: &str = "emulator-backup.json";
const LOCK_FILE: &str = ".lock";
const LINK: &str =
    "One of the emulator's folders is a shortcut, which EmuWiz does not follow for backups.";
static NEXT_BACKUP: AtomicU64 = AtomicU64::new(0);
static NEXT_GONE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceKind {
    Settings,
    Saves,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmulatorPlace {
    pub path: PathBuf,
    pub kind: PlaceKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmulatorPlaces {
    /// Every place of the emulator's settings and saves (some may not exist
    /// yet).
    Known(Vec<EmulatorPlace>),
    /// Why EmuWiz cannot say: shared mode is not offered.
    NotKnown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupPurpose {
    /// Made before a second version of the emulator first ran on them.
    BeforeSharedVersion,
    /// What was there when an earlier backup was put back.
    BeforeRestore,
    /// The folder the person did not choose after a restore that stopped
    /// part-way left two (see [`settle_choice`]).
    KeptByChoice,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackedUpPlace {
    pub place: EmulatorPlace,
    /// False: the place did not exist when the backup was made (nothing to
    /// keep there; putting the backup back removes what is there then, after
    /// keeping it).
    pub existed: bool,
    pub was_file: bool,
    /// The place's snapshot folder, relative to the backup folder.
    pub snapshot: Option<PathBuf>,
    pub size_bytes: u64,
    pub files: usize,
    /// Empty folders inside the place (relative), made again when it is put
    /// back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty_folders: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmulatorBackup {
    pub format_version: u32,
    pub backup_id: String,
    /// [`StateEmulator::as_str`].
    pub emulator: String,
    pub profile_root: PathBuf,
    pub made_unix_seconds: u64,
    pub purpose: BackupPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_version: Option<String>,
    /// For [`BackupPurpose::BeforeRestore`]: the backup that restore put
    /// back, so a restore that stopped part-way can tell its own copy from a
    /// folder made since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_of: Option<String>,
    pub places: Vec<BackedUpPlace>,
    #[serde(skip)]
    pub storage_path: PathBuf,
}

impl EmulatorBackup {
    /// No place existed: the emulator had never kept anything here.
    /// Whether History may show the file names of this folder. Settings can
    /// hold sign-ins, and Cemu's saves folder also holds the console's account
    /// folder: those show only a count and a size.
    pub fn file_names_may_be_shown(&self, place: &BackedUpPlace) -> bool {
        place.place.kind == PlaceKind::Saves && self.emulator != StateEmulator::Cemu.as_str()
    }
    pub fn nothing_yet(&self) -> bool {
        self.places.iter().all(|place| !place.existed)
    }
    pub fn size_bytes(&self) -> u64 {
        self.places.iter().map(|place| place.size_bytes).sum()
    }
    pub fn files(&self) -> usize {
        self.places.iter().map(|place| place.files).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmulatorBackupRequest {
    pub emulator: StateEmulator,
    pub profile_root: PathBuf,
    /// [`default_emulator_backup_root`] in the app.
    pub storage_root: PathBuf,
    pub emulator_use: EmulatorUseStatus,
    pub now_unix_seconds: Option<u64>,
    /// The second version this backup is made for ("before version X first
    /// ran with your settings"), shown in History.
    pub for_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmulatorRestore {
    /// What was there before, kept first.
    pub before: EmulatorBackup,
    pub restored_backup_id: String,
    pub scope: RestoreScope,
    /// Said after the restore when a hidden copy of what was there could not
    /// be removed yet (the restore itself is complete and checked).
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmulatorBackupError {
    EmulatorRunning,
    EmulatorUseUnknown,
    NotKnown(String),
    InsufficientSpace {
        available: u64,
        required: u64,
    },
    SpaceUnknown,
    /// Another backup or restore of this emulator is running.
    Busy,
    /// Something a restore that stopped part-way left behind needs the
    /// person (the sentence says what).
    NeedsAttention(String),
    CopyFailed(String),
    VerifyFailed(String),
    /// The backup itself no longer checks out; nothing was changed.
    Damaged(String),
    RestoreFailed(String),
}

impl std::fmt::Display for EmulatorBackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmulatorRunning => write!(
                f,
                "The emulator is open. Close it first; nothing was copied or changed."
            ),
            Self::EmulatorUseUnknown => write!(
                f,
                "EmuWiz could not tell whether the emulator is open. Close it and try again; nothing was copied or changed."
            ),
            Self::NotKnown(why) => write!(f, "{why}"),
            Self::InsufficientSpace {
                available,
                required,
            } => write!(
                f,
                "Not enough free space for the backup: {} MB needed, {} MB free. Nothing was copied, and your earlier backups are unchanged.",
                required.div_ceil(1024 * 1024),
                available / (1024 * 1024)
            ),
            Self::SpaceUnknown => write!(
                f,
                "EmuWiz could not tell how much space is free for the backup. Nothing was copied."
            ),
            Self::Busy => write!(
                f,
                "EmuWiz is already backing up or putting back this emulator's settings and saves. Wait for that to finish and try again."
            ),
            Self::NeedsAttention(what) => write!(f, "{what}"),
            Self::CopyFailed(what) => write!(f, "The backup could not be made: {what}."),
            Self::VerifyFailed(what) => write!(
                f,
                "The backup could not be made: a copied file came out different from the original in {what}."
            ),
            Self::Damaged(what) => write!(
                f,
                "This backup is damaged ({what}), so it was not put back. Nothing was changed."
            ),
            Self::RestoreFailed(what) => write!(f, "{what}"),
        }
    }
}
impl std::error::Error for EmulatorBackupError {}

/// Where emulator backups are kept: beside the save snapshots, never inside
/// a game's snapshot history.
pub fn default_emulator_backup_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("emulator-backups"))
}

// ---------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------

/// The settings files and save folders of one emulator profile, or why they
/// are not known.
pub fn emulator_places(emulator: StateEmulator, profile_root: &Path) -> EmulatorPlaces {
    places_with(emulator, profile_root, &Homes::from_environment())
}

/// The person's ordinary settings and data folders (XDG), used only to tell
/// whether an emulator folder is the ordinary one.
#[derive(Clone, Debug, Default)]
struct Homes {
    config: Option<PathBuf>,
    data: Option<PathBuf>,
}

impl Homes {
    fn from_environment() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        let xdg = |name: &str, fallback: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
        };
        Self {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
        }
    }
}

fn places_with(emulator: StateEmulator, root: &Path, homes: &Homes) -> EmulatorPlaces {
    if !root.is_absolute() || root.parent().is_none() {
        return EmulatorPlaces::NotKnown(
            "EmuWiz could not tell where the emulator's folder is.".into(),
        );
    }
    if fs::symlink_metadata(root).is_ok_and(|m| m.file_type().is_symlink()) {
        return EmulatorPlaces::NotKnown(LINK.into());
    }
    let places = match emulator {
        StateEmulator::Ppsspp => ppsspp(root),
        StateEmulator::Cemu => cemu(root, homes),
        StateEmulator::Pcsx2 => pcsx2(root),
        StateEmulator::DuckStation => duckstation(root),
        StateEmulator::Rpcs3 => rpcs3(root),
        other => Err(format!(
            "EmuWiz does not know yet exactly where {} keeps its settings and saves.",
            other.as_str()
        )),
    };
    match places {
        Ok(places) => {
            if places
                .iter()
                .any(|place| link_on_the_way(root, &place.path))
            {
                return EmulatorPlaces::NotKnown(LINK.into());
            }
            EmulatorPlaces::Known(places)
        }
        Err(why) => EmulatorPlaces::NotKnown(why),
    }
}

/// True when the place, or any folder between the emulator's folder and the
/// place, is a shortcut. A place outside the emulator's folder (Cemu's game
/// data folder, `<mlc>/usr/save`) is checked up to that game data folder.
fn link_on_the_way(root: &Path, place: &Path) -> bool {
    let base = if place.starts_with(root) {
        root
    } else {
        match place.parent().and_then(Path::parent) {
            Some(base) => base,
            None => return true,
        }
    };
    place
        .ancestors()
        .take_while(|folder| folder.starts_with(base))
        .any(|folder| fs::symlink_metadata(folder).is_ok_and(|m| m.file_type().is_symlink()))
}

fn settings(path: PathBuf) -> EmulatorPlace {
    EmulatorPlace {
        path,
        kind: PlaceKind::Settings,
    }
}

fn saves(path: PathBuf) -> EmulatorPlace {
    EmulatorPlace {
        path,
        kind: PlaceKind::Saves,
    }
}

/// PPSSPP keeps everything on its "memory stick": `PSP/SYSTEM` settings,
/// `PSP/SAVEDATA` saves and `PSP/PPSSPP_STATE` states. `PSP/GAME`
/// (installed games), textures, cheats and caches are not part of it.
fn ppsspp(root: &Path) -> Result<Vec<EmulatorPlace>, String> {
    if root.join("memstick_dir.txt").exists() {
        return Err(
            "PPSSPP's memory stick is set to a folder of your own; EmuWiz does not back that up yet."
                .into(),
        );
    }
    // The profile is the folder holding `PSP`, or the memory stick itself.
    let stick = if !root.join("PSP").exists() && root.join("SYSTEM").is_dir() {
        root.to_path_buf()
    } else {
        root.join("PSP")
    };
    let system = stick.join("SYSTEM");
    let ini = system.join("ppsspp.ini");
    if ini_value(&ini, "General", "MemStickDirectory")?.is_some_and(|value| !value.is_empty()) {
        return Err(
            "PPSSPP's memory stick is set to a folder of your own; EmuWiz does not back that up yet."
                .into(),
        );
    }
    Ok(vec![
        settings(ini),
        settings(system.join("controls.ini")),
        // Holds the RetroAchievements sign-in: kept private like the rest.
        settings(system.join("ppsspp_retroachievements.dat")),
        saves(stick.join("SAVEDATA")),
        saves(stick.join("PPSSPP_STATE")),
    ])
}

/// Cemu: `settings.xml` and controller profiles; saves are `usr/save` of its
/// data folder (mlc), which also holds installed games (`usr/title`) and is
/// therefore never copied whole. A data folder set in `settings.xml` is used;
/// one that is set but missing, or a used Cemu whose data folder cannot be
/// found, is not known.
/// Cemu's own data folder when `settings.xml` names none, taken from where
/// this Cemu's settings are: the ordinary data folder only for the ordinary
/// settings folder, a Flatpak's own data folder for a Flatpak's settings
/// folder, otherwise nothing (only a folder inside the Cemu folder counts),
/// so one installation's settings are never paired with another's saves.
fn cemu_default_mlc(root: &Path, homes: &Homes) -> Option<PathBuf> {
    if let (Some(config), Some(data)) = (&homes.config, &homes.data)
        && config.join("Cemu") == root
    {
        return Some(data.join("Cemu/mlc01"));
    }
    // <home>/.var/app/<id>/config/Cemu → <home>/.var/app/<id>/data/Cemu/mlc01
    let config = root.parent()?;
    let app = config.parent()?;
    let apps = app.parent()?;
    let flatpak = root.file_name()? == "Cemu"
        && config.file_name()? == "config"
        && apps.file_name()? == "app"
        && apps.parent()?.file_name()? == ".var";
    flatpak.then(|| app.join("data/Cemu/mlc01"))
}

fn cemu(root: &Path, homes: &Homes) -> Result<Vec<EmulatorPlace>, String> {
    let config = root.join("settings.xml");
    let opened = config.exists();
    let mlc = match xml_tag(&config, "mlc_path")? {
        Some(set) => {
            let set = PathBuf::from(set);
            if !set.is_absolute() || !set.is_dir() {
                return Err(
                    "Cemu is set to keep its game data in a folder that is not there, so EmuWiz cannot tell where its saves are."
                        .into(),
                );
            }
            set
        }
        None => {
            let portable = root.join("mlc01");
            let default = cemu_default_mlc(root, homes);
            if portable.is_dir() {
                portable
            } else if let Some(default) = default.filter(|path| path.is_dir() || !opened) {
                default
            } else if !opened {
                // Never opened: nothing to keep anywhere yet.
                portable
            } else {
                return Err(
                    "EmuWiz could not find the folder where Cemu keeps its game data, so it cannot tell where its saves are."
                        .into(),
                );
            }
        }
    };
    Ok(vec![
        settings(config),
        settings(root.join("controllerProfiles")),
        // Settings made for single games.
        settings(root.join("gameProfiles")),
        // `usr/save` also holds the console's account files: backed up with
        // the saves, never named.
        saves(mlc.join("usr/save")),
    ])
}

/// PCSX2: `inis` settings, `memcards` and `sstates`, unless the settings move
/// them elsewhere.
fn pcsx2(root: &Path) -> Result<Vec<EmulatorPlace>, String> {
    let ini = root.join("inis/PCSX2.ini");
    for (key, default) in [("MemoryCards", "memcards"), ("Savestates", "sstates")] {
        if ini_value(&ini, "Folders", key)?.is_some_and(|value| value != default) {
            return Err(
                "PCSX2 keeps memory cards or save states in a folder of your own; EmuWiz does not back that up yet."
                    .into(),
            );
        }
    }
    Ok(vec![
        settings(root.join("inis")),
        // Settings made for single games.
        settings(root.join("gamesettings")),
        saves(root.join("memcards")),
        saves(root.join("sstates")),
    ])
}

/// DuckStation: `settings.ini`, `memcards` and `savestates`, unless the
/// settings move them elsewhere.
fn duckstation(root: &Path) -> Result<Vec<EmulatorPlace>, String> {
    let ini = root.join("settings.ini");
    for (section, key, default) in [
        ("MemoryCards", "Directory", "memcards"),
        ("Folders", "SaveStates", "savestates"),
    ] {
        if ini_value(&ini, section, key)?.is_some_and(|value| value != default) {
            return Err(
                "DuckStation keeps memory cards or save states in a folder of your own; EmuWiz does not back that up yet."
                    .into(),
            );
        }
    }
    Ok(vec![
        settings(ini),
        // Settings made for single games.
        settings(root.join("gamesettings")),
        saves(root.join("memcards")),
        saves(root.join("savestates")),
    ])
}

/// RPCS3: `config.yml` and input settings; saves are
/// `dev_hdd0/home/00000001/savedata` (never `dev_hdd0/game`, the installed
/// games), unless `vfs.yml` moves `dev_hdd0`.
/// RPCS3 (source: rpcs3/Emu/vfs_config.h, savestate_utils.cpp and
/// rpcs3qt/user_manager_dialog.cpp): `$(EmulatorDir)` is empty by default
/// (the settings folder), `/dev_hdd0/` is `$(EmulatorDir)dev_hdd0/`, every
/// console user has `dev_hdd0/home/<8 digits>/savedata`, and save states are
/// always in `savestates/` of the settings folder.
fn rpcs3(root: &Path) -> Result<Vec<EmulatorPlace>, String> {
    if let Some(text) = read_small(&root.join("vfs.yml"))? {
        let value = |key: &str| {
            text.lines().find_map(|line| {
                let rest = line.trim().strip_prefix(key)?.strip_prefix(':')?;
                Some(rest.trim().trim_matches('"').trim_matches('\'').to_string())
            })
        };
        let moved = value("$(EmulatorDir)").is_some_and(|dir| !dir.is_empty())
            || value("/dev_hdd0/").is_some_and(|dir| dir != "$(EmulatorDir)dev_hdd0/");
        if moved {
            return Err(
                "RPCS3's console drive is set to a folder of your own; EmuWiz does not back that up yet."
                    .into(),
            );
        }
    }
    let mut places = vec![
        settings(root.join("config.yml")),
        settings(root.join("input_configs")),
        // Settings made for single games.
        settings(root.join("custom_configs")),
        saves(root.join("dev_hdd0/home/00000001/savedata")),
    ];
    // Further console users, each with their own saves.
    let mut users: Vec<String> = fs::read_dir(root.join("dev_hdd0/home"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| {
                    name.len() == 8
                        && name.bytes().all(|b| b.is_ascii_digit())
                        && name != "00000001"
                })
                .collect()
        })
        .unwrap_or_default();
    users.sort();
    for user in users {
        places.push(saves(root.join(format!("dev_hdd0/home/{user}/savedata"))));
    }
    places.push(saves(root.join("savestates")));
    Ok(places)
}

const UNREADABLE: &str = "One of the emulator's settings files could not be read, so EmuWiz cannot tell where its settings and saves are.";

/// A small settings file's text, `None` when it is not there. Too large or
/// unreadable is an error (the layout is then not known).
fn read_small(path: &Path) -> Result<Option<String>, String> {
    read_limited(path, MAX_SETTINGS_READ)
}

fn read_limited(path: &Path, limit: u64) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE.into()),
        Ok(meta) if !meta.is_file() || meta.len() > limit => {
            return Err(UNREADABLE.into());
        }
        Ok(_) => {}
    }
    let bytes = fs::read(path).map_err(|_| UNREADABLE)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The value of `key` in `[section]` of an ini file (keys compared without
/// case). Only that one value is looked at.
fn ini_value(path: &Path, section: &str, key: &str) -> Result<Option<String>, String> {
    let Some(text) = read_small(path)? else {
        return Ok(None);
    };
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name.trim().eq_ignore_ascii_case(section);
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case(key)
        {
            return Ok(Some(value.trim().to_string()));
        }
    }
    Ok(None)
}

/// The text of the first `<tag>` of a small flat XML file.
fn xml_tag(path: &Path, tag: &str) -> Result<Option<String>, String> {
    let Some(text) = read_small(path)? else {
        return Ok(None);
    };
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = text.find(&open) else {
        return Ok(None);
    };
    let rest = &text[start + open.len()..];
    let Some(end) = rest.find(&close) else {
        return Err(UNREADABLE.into());
    };
    let value = quick_xml::escape::unescape(rest[..end].trim())
        .map_err(|_| UNREADABLE)?
        .trim()
        .to_string();
    Ok((!value.is_empty()).then_some(value))
}

/// What a backup would take, said before the person presses (sizes now).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupSummary {
    pub settings_bytes: u64,
    pub saves_bytes: u64,
    pub files: usize,
    /// Places that do not exist yet (nothing to keep there).
    pub empty_places: usize,
    /// Plain words for what is taken.
    pub taken: &'static str,
    /// Plain words for what is deliberately not taken.
    pub not_taken: &'static str,
}

/// The sizes and plain words for the confirmation, or why shared mode is not
/// offered. Reads only sizes and names, never contents.
pub fn backup_summary(
    emulator: StateEmulator,
    profile_root: &Path,
) -> Result<BackupSummary, EmulatorBackupError> {
    let places = match emulator_places(emulator, profile_root) {
        EmulatorPlaces::Known(places) => places,
        EmulatorPlaces::NotKnown(why) => return Err(EmulatorBackupError::NotKnown(why)),
    };
    let mut summary = BackupSummary {
        settings_bytes: 0,
        saves_bytes: 0,
        files: 0,
        empty_places: 0,
        // PPSSPP keeps its settings for single games loose beside its cache
        // folder, so they are not taken (and said so).
        taken: if emulator == StateEmulator::Ppsspp {
            "Taken: the emulator's main settings and controls, its saves and its save states."
        } else {
            "Taken: the emulator's main settings and controls, its settings made for single games, its saves and its save states."
        },
        not_taken: if emulator == StateEmulator::Ppsspp {
            "Not taken: settings made for single games, trophies and achievements, installed games, game updates and add-ons, caches, shader caches and texture packs."
        } else {
            "Not taken: trophies and achievements, installed games, game updates and add-ons, caches, shader caches and texture packs."
        },
    };
    for (index, place) in places.iter().enumerate() {
        if fs::symlink_metadata(&place.path).is_err() {
            summary.empty_places += 1;
            continue;
        }
        let entries = super::collect_files(&place.path).map_err(|error| {
            EmulatorBackupError::CopyFailed(format!(
                "{} {}. Nothing was copied",
                describe(place, index),
                reason(&error)
            ))
        })?;
        let bytes = entries.iter().map(|(_, m)| m.len()).sum::<u64>();
        summary.files += entries.len();
        match place.kind {
            PlaceKind::Settings => summary.settings_bytes += bytes,
            PlaceKind::Saves => summary.saves_bytes += bytes,
        }
    }
    Ok(summary)
}

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

/// Backs up every settings file and save folder of the emulator before a
/// second version first runs on them. Any error: nothing is kept and the
/// second version must not start.
pub fn back_up_emulator_for_shared(
    request: &EmulatorBackupRequest,
) -> Result<EmulatorBackup, EmulatorBackupError> {
    back_up(
        request,
        BackupPurpose::BeforeSharedVersion,
        &FilesystemSpace,
        &mut |_| {},
    )
}

fn use_check(status: EmulatorUseStatus) -> Result<(), EmulatorBackupError> {
    match status {
        EmulatorUseStatus::NotDetected => Ok(()),
        EmulatorUseStatus::Running | EmulatorUseStatus::CardInUse => {
            Err(EmulatorBackupError::EmulatorRunning)
        }
        EmulatorUseStatus::Unknown => Err(EmulatorBackupError::EmulatorUseUnknown),
    }
}

fn describe(place: &EmulatorPlace, index: usize) -> String {
    let kind = match place.kind {
        PlaceKind::Settings => "settings",
        PlaceKind::Saves => "saves",
    };
    format!("the {kind} (folder {})", index + 1)
}

/// Why a snapshot failed, without any path or file name.
fn reason(error: &SaveSnapshotError) -> &'static str {
    match error {
        SaveSnapshotError::Io { .. } => "could not be read or written",
        SaveSnapshotError::InvalidPath { .. } => {
            "holds a shortcut or a name EmuWiz cannot copy safely"
        }
        SaveSnapshotError::SourceChanged(_) => {
            "changed while it was copied (is the emulator open?)"
        }
        SaveSnapshotError::InsufficientSpace { .. } => "needs more free space than there is",
        SaveSnapshotError::EmulatorRunning
        | SaveSnapshotError::CardInUse
        | SaveSnapshotError::EmulatorUseUnknown => "may be in use by the emulator",
        // MAX_SNAPSHOT_FILES and MAX_SNAPSHOT_BYTES (a known limit).
        SaveSnapshotError::TooManyFiles => {
            "holds more than 4,096 files, more than one backup can take; nothing of yours is wrong"
        }
        SaveSnapshotError::TooLarge => {
            "is larger than 4 GB, more than one backup can take; nothing of yours is wrong"
        }
        SaveSnapshotError::Serialization(_) => "could not have its list of files saved",
    }
}

/// Names (relative), sizes and times of a folder's files; a single file is
/// one entry with an empty name, so a file looks the same under any name.
type Look = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;

fn look_at(path: &Path) -> Result<Option<Look>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("a folder could not be read".into()),
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("a folder is a shortcut, which EmuWiz does not follow".into())
        }
        Ok(meta) if meta.is_file() => Ok(Some(vec![(
            PathBuf::new(),
            meta.len(),
            meta.modified().ok(),
        )])),
        Ok(_) => super::collect_files(path)
            .map(|entries| {
                Some(
                    entries
                        .iter()
                        .map(|(relative, meta)| {
                            (relative.clone(), meta.len(), meta.modified().ok())
                        })
                        .collect(),
                )
            })
            .map_err(|error| format!("a folder {}", reason(&error))),
    }
}

fn is_file_look(look: &Look) -> bool {
    matches!(look.as_slice(), [(name, _, _)] if name.as_os_str().is_empty())
}

fn private_dir(path: &Path) -> Result<(), EmulatorBackupError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| {
            EmulatorBackupError::CopyFailed(
                "EmuWiz's backup folder could not be made. Nothing was copied".into(),
            )
        })?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| {
        EmulatorBackupError::CopyFailed(
            "EmuWiz's backup folder could not be made private. Nothing was copied".into(),
        )
    })
}

/// Folders 0700, files 0600, below and including `root`.
fn make_private(root: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if meta.is_dir() {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(root)? {
            make_private(&entry?.path())?;
        }
    } else if meta.is_file() {
        fs::set_permissions(root, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn back_up(
    request: &EmulatorBackupRequest,
    purpose: BackupPurpose,
    space: &dyn RestoreSpaceProvider,
    after_place: &mut dyn FnMut(usize),
) -> Result<EmulatorBackup, EmulatorBackupError> {
    use_check(request.emulator_use)?;
    let (_lock, dir) = lock_emulator(&request.storage_root, request.emulator)?;
    // Settled first: a stopped restore can change where the places are
    // (Cemu's settings name its game data folder).
    settle(request.emulator, &request.profile_root, &dir)?;
    let places = match emulator_places(request.emulator, &request.profile_root) {
        EmulatorPlaces::Known(places) => places,
        EmulatorPlaces::NotKnown(why) => return Err(EmulatorBackupError::NotKnown(why)),
    };
    let places = places
        .into_iter()
        .map(|place| {
            let from = place.path.clone();
            (place, from)
        })
        .collect();
    back_up_places(request, purpose, space, places, after_place, None).map(|(backup, _)| backup)
}

/// What a folder holds besides ordinary files: its empty folders, or why it
/// cannot be backed up (something that is not a file or folder, a file with a
/// second name elsewhere, another drive mounted inside).
fn inspect(path: &Path) -> Result<Vec<PathBuf>, &'static str> {
    use std::os::unix::fs::MetadataExt;
    let top = fs::symlink_metadata(path).map_err(|_| "could not be read")?;
    if top.is_file() {
        return if top.nlink() > 1 {
            Err(HARD_LINK)
        } else {
            Ok(Vec::new())
        };
    }
    let mut empty = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let folder = path.join(&relative);
        let mut any = false;
        for entry in fs::read_dir(&folder).map_err(|_| "could not be read")? {
            let entry = entry.map_err(|_| "could not be read")?;
            any = true;
            let meta = fs::symlink_metadata(entry.path()).map_err(|_| "could not be read")?;
            if meta.dev() != top.dev() {
                return Err("has another drive mounted inside it, which EmuWiz does not back up");
            }
            let name = relative.join(entry.file_name());
            if meta.file_type().is_symlink() {
                return Err("holds a shortcut, which EmuWiz does not follow");
            } else if meta.is_dir() {
                pending.push(name);
            } else if !meta.is_file() {
                return Err(
                    "holds something that is not a file or a folder (such as a pipe), which EmuWiz does not back up",
                );
            } else if meta.nlink() > 1 {
                return Err(HARD_LINK);
            }
        }
        if !any && !relative.as_os_str().is_empty() {
            empty.push(relative);
        }
    }
    empty.sort();
    Ok(empty)
}

const HARD_LINK: &str = "holds a file that also has another name elsewhere (a hard link), which EmuWiz does not back up yet";

/// Copies `places` (the caller holds the emulator's lock), each read from
/// the folder paired with it: its own, or for a folder set aside by a
/// stopped restore, where that folder is now (it is recorded under its own
/// place and never moved for the copy). Returns the backup and what each
/// folder looked like when it was copied (`None`: not there).
fn back_up_places(
    request: &EmulatorBackupRequest,
    purpose: BackupPurpose,
    space: &dyn RestoreSpaceProvider,
    places: Vec<(EmulatorPlace, PathBuf)>,
    after_place: &mut dyn FnMut(usize),
    restore_of: Option<&str>,
) -> Result<(EmulatorBackup, Vec<Option<Look>>), EmulatorBackupError> {
    use_check(request.emulator_use)?;
    let ending = if purpose == BackupPurpose::BeforeRestore {
        "The restore did not start; nothing was changed"
    } else {
        "No backup was kept"
    };
    // Measure first: nothing is written before the space is known.
    let mut first_look = Vec::with_capacity(places.len());
    let mut empty_folders = Vec::with_capacity(places.len());
    let mut required = 0u64;
    for (index, (place, from)) in places.iter().enumerate() {
        if fs::symlink_metadata(from).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(EmulatorBackupError::NotKnown(LINK.into()));
        }
        let refused = |why: &str| {
            EmulatorBackupError::CopyFailed(format!(
                "{} {why}. Nothing was copied",
                describe(place, index)
            ))
        };
        let seen = look_at(from).map_err(|why| {
            EmulatorBackupError::CopyFailed(format!(
                "{}: {why}. Nothing was copied",
                describe(place, index)
            ))
        })?;
        if let Some(seen) = &seen {
            required = required.saturating_add(seen.iter().map(|(_, size, _)| *size).sum());
            empty_folders.push(inspect(from).map_err(refused)?);
        } else {
            empty_folders.push(Vec::new());
        }
        first_look.push(seen);
    }
    private_dir(&request.storage_root)?;
    let available = space
        .available_bytes(&request.storage_root)
        .map_err(|_| EmulatorBackupError::SpaceUnknown)?;
    let required = required.saturating_add(SPACE_MARGIN_BYTES);
    if available < required {
        return Err(EmulatorBackupError::InsufficientSpace {
            available,
            required,
        });
    }
    let now = request
        .now_unix_seconds
        .unwrap_or_else(super::now_unix_seconds);
    let emulator_dir = request
        .storage_root
        .join(super::safe_component(request.emulator.as_str()));
    private_dir(&emulator_dir)?;
    let backup_id = format!(
        "{now}-{}-{}",
        std::process::id(),
        NEXT_BACKUP.fetch_add(1, Ordering::Relaxed)
    );
    let final_dir = emulator_dir.join(&backup_id);
    let partial = emulator_dir.join(format!(".{backup_id}.partial"));
    if final_dir.exists() || partial.exists() {
        return Err(EmulatorBackupError::CopyFailed(
            "a backup with the same name already exists. Nothing was copied".into(),
        ));
    }
    private_dir(&partial)?;
    let not_saved = || EmulatorBackupError::CopyFailed("it could not be saved safely".into());
    let made = (|| -> Result<EmulatorBackup, EmulatorBackupError> {
        let mut backed = Vec::with_capacity(places.len());
        for (index, ((place, from), seen)) in places.iter().zip(&first_look).enumerate() {
            let Some(seen) = seen else {
                backed.push(BackedUpPlace {
                    place: place.clone(),
                    existed: false,
                    was_file: false,
                    snapshot: None,
                    size_bytes: 0,
                    files: 0,
                    empty_folders: Vec::new(),
                });
                continue;
            };
            let was_file = is_file_look(seen);
            if seen.is_empty() {
                // An empty folder: nothing to copy, but it is put back.
                backed.push(BackedUpPlace {
                    place: place.clone(),
                    existed: true,
                    was_file: false,
                    snapshot: None,
                    size_bytes: 0,
                    files: 0,
                    empty_folders: empty_folders[index].clone(),
                });
                after_place(index);
                continue;
            }
            let folder = format!("place-{index}");
            let snapshot = super::create_snapshot(&SaveSnapshotRequest {
                location: SaveLocation {
                    path: from.clone(),
                    emulator: Some(request.emulator.as_str().to_string()),
                    profile: None,
                    artifact_type: match place.kind {
                        PlaceKind::Saves if !was_file => SaveArtifactType::SaveDirectory,
                        _ => SaveArtifactType::Other,
                    },
                    provenance: SaveProvenance::EmulatorProfile,
                },
                game_identity: Some(folder.clone()),
                platform: None,
                storage_root: partial.clone(),
                available_space_bytes: None,
                snapshot_id: Some("copy".into()),
                now_unix_seconds: Some(now),
                emulator_use: request.emulator_use,
            })
            .map_err(|error| {
                EmulatorBackupError::CopyFailed(format!(
                    "{} {}",
                    describe(place, index),
                    reason(&error)
                ))
            })?;
            super::verify_snapshot(&snapshot)
                .map_err(|_| EmulatorBackupError::VerifyFailed(describe(place, index)))?;
            // Never keep a backup whose list of files could not be read back.
            let list = fs::metadata(snapshot.storage_path.join("manifest.json"))
                .map_err(|_| not_saved())?;
            if list.len() > MAX_LIST_READ {
                return Err(EmulatorBackupError::CopyFailed(format!(
                    "{} has a list of files too long for one backup",
                    describe(place, index)
                )));
            }
            backed.push(BackedUpPlace {
                place: place.clone(),
                existed: true,
                was_file,
                snapshot: Some(PathBuf::from(folder).join("copy")),
                size_bytes: snapshot.manifest.source_size_bytes,
                files: snapshot.manifest.artifacts.len(),
                empty_folders: empty_folders[index].clone(),
            });
            after_place(index);
        }
        // Every folder once more as a whole: a file changed, added or removed
        // after its own copy means the backup is not one moment's state.
        for (index, ((place, from), first)) in places.iter().zip(&first_look).enumerate() {
            if look_at(from).ok().as_ref() != Some(first) {
                return Err(EmulatorBackupError::CopyFailed(format!(
                    "{} changed while it was copied (is the emulator open?)",
                    describe(place, index)
                )));
            }
        }
        let backup = EmulatorBackup {
            format_version: 1,
            backup_id: backup_id.clone(),
            emulator: request.emulator.as_str().to_string(),
            profile_root: request.profile_root.clone(),
            made_unix_seconds: now,
            purpose,
            for_version: request.for_version.clone(),
            restore_of: restore_of.map(str::to_string),
            places: backed,
            storage_path: final_dir.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&backup).map_err(|_| not_saved())?;
        super::write_file(&partial.join(GROUP_FILE), &bytes).map_err(|_| not_saved())?;
        make_private(&partial).map_err(|_| not_saved())?;
        fs::rename(&partial, &final_dir).map_err(|_| not_saved())?;
        for dir in [&final_dir, &emulator_dir] {
            super::sync_parent(dir).map_err(|_| not_saved())?;
        }
        Ok(backup)
    })();
    match made {
        Ok(backup) => Ok((backup, first_look)),
        Err(error) => {
            // Say "nothing was kept" only once the half-made folder is gone.
            let gone =
                fs::remove_dir_all(&partial).is_ok() || fs::symlink_metadata(&partial).is_err();
            let ending = if gone {
                ending.to_string()
            } else {
                format!(
                    "{ending}. An unfinished copy is still in EmuWiz's own private folder; EmuWiz removes it before the next backup or restore of this emulator"
                )
            };
            Err(match error {
                EmulatorBackupError::CopyFailed(what) => {
                    EmulatorBackupError::CopyFailed(format!("{what}. {ending}"))
                }
                EmulatorBackupError::VerifyFailed(what) => {
                    EmulatorBackupError::VerifyFailed(format!("{what}. {ending}"))
                }
                other => other,
            })
        }
    }
}

/// Every emulator backup kept under `storage_root`, newest first. A folder
/// without a readable record is skipped (a backup is only ever published
/// whole).
pub fn list_emulator_backups(storage_root: &Path) -> Vec<EmulatorBackup> {
    let mut found = Vec::new();
    let Ok(emulators) = fs::read_dir(storage_root) else {
        return found;
    };
    for emulator in emulators.flatten() {
        found.extend(backups_in(&emulator.path()));
    }
    found.sort_by(|a, b| {
        b.made_unix_seconds
            .cmp(&a.made_unix_seconds)
            .then_with(|| b.backup_id.cmp(&a.backup_id))
    });
    found
}

/// The published backups in one emulator's folder (hidden names skipped).
fn backups_in(dir: &Path) -> Vec<EmulatorBackup> {
    let Ok(backups) = fs::read_dir(dir) else {
        return Vec::new();
    };
    backups
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| load_backup(&entry.path()))
        .collect()
}

fn load_backup(folder: &Path) -> Option<EmulatorBackup> {
    let text = read_limited(&folder.join(GROUP_FILE), MAX_LIST_READ).ok()??;
    let mut backup: EmulatorBackup = serde_json::from_str(&text).ok()?;
    backup.storage_path = folder.to_path_buf();
    Some(backup)
}

fn load_snapshot(folder: &Path) -> Result<SaveSnapshot, EmulatorBackupError> {
    let text = read_limited(&folder.join("manifest.json"), MAX_LIST_READ)
        .ok()
        .flatten()
        .ok_or_else(|| EmulatorBackupError::Damaged("its list of files is missing".into()))?;
    let manifest: SaveSnapshotManifest = serde_json::from_str(&text)
        .map_err(|_| EmulatorBackupError::Damaged("its list of files is damaged".into()))?;
    Ok(SaveSnapshot {
        manifest,
        storage_path: folder.to_path_buf(),
    })
}

// ---------------------------------------------------------------------------
// One at a time, and what an interrupted restore left behind
// ---------------------------------------------------------------------------

/// Held for a whole backup, restore or clean-up of one emulator. The lock is
/// an flock on a descriptor std opens close-on-exec, so no program EmuWiz
/// starts meanwhile keeps it after we are done.
struct EmulatorLock {
    _file: fs::File,
}

fn lock_emulator(
    storage_root: &Path,
    emulator: StateEmulator,
) -> Result<(EmulatorLock, PathBuf), EmulatorBackupError> {
    private_dir(storage_root)?;
    let dir = storage_root.join(super::safe_component(emulator.as_str()));
    private_dir(&dir)?;
    let not_started = || {
        EmulatorBackupError::CopyFailed("EmuWiz could not start safely. Nothing was copied".into())
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(LOCK_FILE))
        .map_err(|_| not_started())?;
    match file.try_lock() {
        Ok(()) => Ok((EmulatorLock { _file: file }, dir)),
        Err(fs::TryLockError::WouldBlock) => Err(EmulatorBackupError::Busy),
        Err(_) => Err(not_started()),
    }
}

/// What [`recover_interrupted_restores`] found and did. A stopped restore is
/// settled as one whole: its folders are either all in `kept_restored` or
/// all in `put_back` (or, for a folder made since, in `choices`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// A restore that stopped part-way, undone: these folders are back as
    /// they were before it, so nothing of it was restored.
    pub put_back: Vec<PlaceKind>,
    /// A restore that stopped after it had put every folder back: finished.
    /// What was there before is in the backup made just before that restore
    /// (each hidden copy was checked against it before it was removed).
    pub kept_restored: Vec<PlaceKind>,
    /// Unfinished copies removed: half-made backups in EmuWiz's own folder,
    /// prepared copies and removals cut short beside the emulator's folders.
    pub removed_copies: usize,
    /// Folders EmuWiz could not settle. Backups and restores of this
    /// emulator are refused until they are; EmuWiz tries again each time.
    pub needs_attention: Vec<StuckFolder>,
    /// A folder set aside by a stopped restore while a folder has been made
    /// in its place since: both are kept, neither is changed, and the person
    /// chooses ([`settle_choice`]). Backups and restores of this emulator are
    /// refused until then; starting the emulator is not.
    pub choices: Vec<FolderChoice>,
}

/// A folder EmuWiz could not settle after a stopped restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StuckFolder {
    pub kind: PlaceKind,
    pub place: PathBuf,
    /// The emulator's folder itself is missing (what belongs there is beside
    /// it, hidden).
    pub place_missing: bool,
}

/// What a folder holds, for the person's choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderFacts {
    pub files: usize,
    /// The newest file's time.
    pub last_changed_unix_seconds: Option<u64>,
    /// False: the folder could not be read, and the numbers say nothing.
    pub readable: bool,
}

impl FolderFacts {
    fn of(path: &Path) -> Self {
        let Ok(entries) = super::collect_files(path) else {
            return Self::default();
        };
        Self {
            files: entries.len(),
            last_changed_unix_seconds: entries
                .iter()
                .filter_map(|(_, meta)| {
                    meta.modified()
                        .ok()?
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|age| age.as_secs())
                })
                .max(),
            readable: true,
        }
    }

    fn words(&self) -> String {
        if !self.readable {
            return "it could not be read just now".into();
        }
        let files = if self.files == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", self.files)
        };
        match self.last_changed_unix_seconds {
            Some(seconds) => format!("{files}, last changed {}", utc(seconds)),
            None => files,
        }
    }
}

/// Two folders for one place after a restore stopped part-way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderChoice {
    pub kind: PlaceKind,
    /// The emulator's folder (pass it to [`settle_choice`]).
    pub place: PathBuf,
    /// The folder as it was before the restore (set aside, hidden).
    pub before_restore: FolderFacts,
    /// The folder made in its place since.
    pub made_since: FolderFacts,
}

/// "2026-12-25 07:40 UTC".
fn utc(seconds: u64) -> String {
    // Days to a calendar date (proleptic Gregorian).
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let rest = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3_600,
        rest % 3_600 / 60
    )
}

impl RecoveryReport {
    /// A plain sentence for the page, or `None` when nothing was found.
    pub fn message(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.kept_restored.is_empty() {
            parts.push(format!(
                "A restore of this emulator stopped just before it was finished, after every folder had been put back. \
                 EmuWiz finished it: the emulator's {} now hold the restored copy, and what was there before is kept in \
                 the backup made just before that restore.",
                kinds(&self.kept_restored)
            ));
        }
        if !self.put_back.is_empty() {
            parts.push(format!(
                "A restore of this emulator stopped part-way. EmuWiz put the emulator's {} back as they were before \
                 that restore, so nothing of it was restored. You can press Restore again.",
                kinds(&self.put_back)
            ));
        }
        for stuck in &self.needs_attention {
            let kind = kinds(&[stuck.kind]);
            parts.push(if stuck.place_missing {
                format!(
                    "The emulator's {kind} folder is missing: a restore stopped part-way, and EmuWiz could not move \
                     the folder from before it back into place. Nothing in it is lost: it is right beside where it \
                     belongs, in a hidden folder whose name contains \"emuwiz-\", and it is also in the backup made \
                     just before that restore. EmuWiz tries again each time this page opens; until then it does not \
                     back up or put back this emulator's settings and saves."
                )
            } else {
                format!(
                    "A restore of this emulator stopped part-way, and EmuWiz could not finish tidying the emulator's \
                     {kind} folder. Nothing was deleted: beside it is a hidden folder whose name contains \"emuwiz-\". \
                     EmuWiz tries again each time this page opens; until then it does not back up or put back this \
                     emulator's settings and saves. The emulator itself can still be started."
                )
            });
        }
        for choice in &self.choices {
            parts.push(format!(
                "A restore of this emulator stopped part-way, and a new {} folder has been made in its place since. \
                 EmuWiz kept both and changed neither: the folder from before the restore ({}) and the folder made since ({}). \
                 Choose which one the emulator uses; the other is kept as a backup. Until then EmuWiz does not back up or \
                 put back this emulator's settings and saves; the emulator itself can still be started.",
                kinds(&[choice.kind]),
                choice.before_restore.words(),
                choice.made_since.words()
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

fn kinds(list: &[PlaceKind]) -> &'static str {
    match (
        list.contains(&PlaceKind::Settings),
        list.contains(&PlaceKind::Saves),
    ) {
        (true, true) => "settings and saves",
        (true, false) => "settings",
        _ => "saves",
    }
}

fn push_kind(list: &mut Vec<PlaceKind>, kind: PlaceKind) {
    if !list.contains(&kind) {
        list.push(kind);
    }
}

/// Settles what a restore or backup that stopped part-way (EmuWiz closed,
/// power lost) left behind for this emulator. The pages call it when they
/// open; every backup and restore calls it first and is refused while
/// anything needs attention.
pub fn recover_interrupted_restores(
    emulator: StateEmulator,
    profile_root: &Path,
    storage_root: &Path,
) -> Result<RecoveryReport, EmulatorBackupError> {
    if !storage_root
        .join(super::safe_component(emulator.as_str()))
        .is_dir()
    {
        return Ok(RecoveryReport::default());
    }
    let (_lock, dir) = lock_emulator(storage_root, emulator)?;
    Ok(recover_locked(emulator, profile_root, &dir))
}

fn settle(
    emulator: StateEmulator,
    profile_root: &Path,
    dir: &Path,
) -> Result<(), EmulatorBackupError> {
    let report = recover_locked(emulator, profile_root, dir);
    if report.needs_attention.is_empty() && report.choices.is_empty() {
        Ok(())
    } else {
        Err(EmulatorBackupError::NeedsAttention(
            report.message().unwrap_or_default(),
        ))
    }
}

/// Written (and synced) in EmuWiz's own folder before a restore moves any
/// folder, removed once it is finished or fully undone.
fn marker(dir: &Path, token: &str) -> PathBuf {
    dir.join(format!(".restoring-{token}"))
}

/// Removes what a finished tidy-up no longer needs: every "gone" leftover
/// beside this place from `token` (a removal cut short, finished without
/// asking: only things EmuWiz had decided to remove get that name).
fn finish_gone(target: &Path, token: &str) -> usize {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return 0;
    };
    let prefix = format!(".{}.emuwiz-gone-{token}-", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .filter(|entry| remove_tree(&entry.path()))
        .count()
}

fn recover_locked(emulator: StateEmulator, profile_root: &Path, dir: &Path) -> RecoveryReport {
    let mut report = RecoveryReport::default();
    // Half-made backups: never listed; under the lock none is being made.
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name.ends_with(".partial") && remove_tree(&entry.path()) {
                report.removed_copies += 1;
            }
        }
    }
    for backup in backups_in(dir) {
        if backup.purpose != BackupPurpose::BeforeRestore
            || backup.emulator != emulator.as_str()
            || backup.profile_root != profile_root
        {
            continue;
        }
        settle_restore(dir, &backup, &mut report);
    }
    report
}

/// One stopped restore (`before` is the backup it made first), settled as
/// one whole.
fn settle_restore(dir: &Path, before: &EmulatorBackup, report: &mut RecoveryReport) {
    let token = before.backup_id.as_str();
    let marked = marker(dir, token);
    let mut stuck = false;
    // Prepared copies and removals cut short: never anyone's folder.
    for place in &before.places {
        let target = &place.place.path;
        if let Some(stage) = beside(target, "stage", token)
            && fs::symlink_metadata(&stage).is_ok()
        {
            // Left for the next tidy-up if it cannot be moved now.
            if retire(target, &stage, token).is_ok() {
                report.removed_copies += 1;
            }
        }
        report.removed_copies += finish_gone(target, token);
        // A choice that stopped part-way in an earlier version of this code
        // left the folder made since under "since": put back when the place
        // is free, otherwise left alone and said.
        if let Some(since) = beside(target, "since", token)
            && fs::symlink_metadata(&since).is_ok()
        {
            if fs::symlink_metadata(target).is_err() && fs::rename(&since, target).is_ok() {
                push_kind(&mut report.put_back, place.place.kind);
            } else {
                stuck = true;
                report.needs_attention.push(StuckFolder {
                    kind: place.place.kind,
                    place: target.clone(),
                    place_missing: fs::symlink_metadata(target).is_err(),
                });
            }
        }
    }
    let asides: Vec<Option<PathBuf>> = before
        .places
        .iter()
        .map(|place| {
            beside(&place.place.path, "old", token)
                .filter(|aside| fs::symlink_metadata(aside).is_ok())
        })
        .collect();
    let started = fs::symlink_metadata(&marked).is_ok();
    if !started && asides.iter().all(Option::is_none) {
        return;
    }
    // Finished when every folder holds the restored copy and every hidden
    // folder still holds exactly what the backup made just before holds.
    let finished = !stuck
        && before.places.iter().zip(&asides).all(|(place, aside)| {
            restored_holds(dir, before, place, &place.place.path)
                && aside.as_ref().is_none_or(|aside| {
                    content_of(before, place)
                        .is_ok_and(|content| holds(aside, &content, place.was_file))
                })
        });
    let mut open = stuck;
    if finished {
        for (place, aside) in before.places.iter().zip(&asides) {
            if let Some(aside) = aside {
                match retire(&place.place.path, aside, token) {
                    Ok(_) => report.removed_copies += 1,
                    Err(()) => open = true,
                }
            }
            push_kind(&mut report.kept_restored, place.place.kind);
        }
    } else {
        // Undone, last folder first.
        for (place, aside) in before.places.iter().zip(&asides).rev() {
            let target = &place.place.path;
            let kind = place.place.kind;
            let present = fs::symlink_metadata(target).is_ok();
            match aside {
                Some(aside) => {
                    if present {
                        if !restored_holds(dir, before, place, target) {
                            // Made since: the person's choice; neither is touched.
                            report.choices.push(FolderChoice {
                                kind,
                                place: target.clone(),
                                before_restore: FolderFacts::of(aside),
                                made_since: FolderFacts::of(target),
                            });
                            open = true;
                            continue;
                        }
                        // This restore's own copy (also in the restored backup).
                        if retire(target, target, token).is_err() {
                            report.needs_attention.push(StuckFolder {
                                kind,
                                place: target.clone(),
                                place_missing: false,
                            });
                            open = true;
                            continue;
                        }
                    }
                    if fs::rename(aside, target).is_ok() {
                        push_kind(&mut report.put_back, kind);
                    } else {
                        report.needs_attention.push(StuckFolder {
                            kind,
                            place: target.clone(),
                            place_missing: true,
                        });
                        open = true;
                    }
                }
                None => {
                    // Not there before the restore: only this restore's own
                    // copy is removed.
                    if !place.existed && present && restored_holds(dir, before, place, target) {
                        if retire(target, target, token).is_ok() {
                            push_kind(&mut report.put_back, kind);
                        } else {
                            report.needs_attention.push(StuckFolder {
                                kind,
                                place: target.clone(),
                                place_missing: false,
                            });
                            open = true;
                        }
                    }
                }
            }
        }
    }
    if !open {
        let _ = fs::remove_file(&marked);
        let _ = super::sync_parent(&marked);
    }
}

/// Whether `live` holds exactly what the restore recorded in `before`
/// (its `restore_of`) put there.
fn restored_holds(dir: &Path, before: &EmulatorBackup, place: &BackedUpPlace, live: &Path) -> bool {
    let Some(id) = before.restore_of.as_deref() else {
        return false;
    };
    let Some(restored) = backups_in(dir).into_iter().find(|b| b.backup_id == id) else {
        return false;
    };
    let Some(then) = restored.places.iter().find(|p| p.place == place.place) else {
        return false;
    };
    content_of(&restored, then).is_ok_and(|content| holds(live, &content, then.was_file))
}

/// Which folder to use when a stopped restore left two ([`FolderChoice`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepFolder {
    /// The folder as it was before the restore.
    BeforeRestore,
    /// The folder made in its place since.
    MadeSince,
}

/// Uses the chosen folder. The other one is first kept as its own checked
/// backup ([`BackupPurpose::KeptByChoice`], restorable like any other), read
/// from where it is (the emulator's folder is never moved for the copy), and
/// only then removed. Returns that backup.
pub fn settle_choice(
    emulator: StateEmulator,
    profile_root: &Path,
    storage_root: &Path,
    place: &Path,
    keep: KeepFolder,
    emulator_use: EmulatorUseStatus,
) -> Result<EmulatorBackup, EmulatorBackupError> {
    settle_choice_with(
        emulator,
        profile_root,
        storage_root,
        place,
        keep,
        emulator_use,
        &mut |_| {},
    )
}

fn settle_choice_with(
    emulator: StateEmulator,
    profile_root: &Path,
    storage_root: &Path,
    place: &Path,
    keep: KeepFolder,
    emulator_use: EmulatorUseStatus,
    after_copy: &mut dyn FnMut(usize),
) -> Result<EmulatorBackup, EmulatorBackupError> {
    use_check(emulator_use)?;
    let (_lock, dir) = lock_emulator(storage_root, emulator)?;
    // Tidy up first, as before any backup or restore; the choices stay.
    let report = recover_locked(emulator, profile_root, &dir);
    let nothing = || {
        EmulatorBackupError::RestoreFailed(
            "There is no longer a choice to make for this folder, so this choice changed nothing."
                .into(),
        )
    };
    if !report.choices.iter().any(|choice| choice.place == place) {
        return Err(nothing());
    }
    let Some((before, known, aside)) = backups_in(&dir)
        .into_iter()
        .filter(|b| {
            b.purpose == BackupPurpose::BeforeRestore
                && b.emulator == emulator.as_str()
                && b.profile_root == profile_root
        })
        .find_map(|b| {
            let known = b
                .places
                .iter()
                .find(|p| p.place.path == place)?
                .place
                .clone();
            let aside = beside(place, "old", &b.backup_id)?;
            fs::symlink_metadata(&aside)
                .is_ok()
                .then_some((b, known, aside))
        })
    else {
        return Err(nothing());
    };
    let token = before.backup_id.clone();
    let request = EmulatorBackupRequest {
        emulator,
        profile_root: profile_root.to_path_buf(),
        storage_root: storage_root.to_path_buf(),
        emulator_use,
        now_unix_seconds: None,
        for_version: None,
    };
    // The folder not chosen, read where it is.
    let other = match keep {
        KeepFolder::BeforeRestore => place.to_path_buf(),
        KeepFolder::MadeSince => aside.clone(),
    };
    let (kept, _) = back_up_places(
        &request,
        BackupPurpose::KeptByChoice,
        &FilesystemSpace,
        vec![(known, other.clone())],
        after_copy,
        None,
    )?;
    match keep {
        KeepFolder::MadeSince => {
            if retire(place, &aside, &token).is_err() {
                return Err(EmulatorBackupError::RestoreFailed(
                    "The folder from before the restore is now also kept as a backup, but EmuWiz could not remove \
                     its hidden copy, so the choice is still open. The emulator's folder was not changed."
                        .into(),
                ));
            }
        }
        KeepFolder::BeforeRestore => {
            if retire(place, place, &token).is_err() {
                return Err(EmulatorBackupError::RestoreFailed(
                    "The choice could not be made: the folder made since could not be moved. Both folders are as \
                     they were; the folder made since is now also kept as a backup."
                        .into(),
                ));
            }
            if fs::rename(&aside, place).is_err() {
                return Err(EmulatorBackupError::RestoreFailed(
                    "The folder made since is kept as a backup, but the folder from before the restore could not be \
                     moved into place yet. It is safe right beside it in a hidden folder; EmuWiz moves it into place \
                     the next time this page opens."
                        .into(),
                ));
            }
        }
    }
    // The restore is settled once no folder of it is left set aside.
    let open = before.places.iter().any(|p| {
        beside(&p.place.path, "old", &token).is_some_and(|a| fs::symlink_metadata(a).is_ok())
    });
    if !open {
        let _ = fs::remove_file(marker(&dir, &token));
    }
    Ok(kept)
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

/// Which kinds of folder a restore puts back. Folders of a kind not chosen
/// are not touched at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestoreScope {
    /// Going back to the older version: its settings come back, every save
    /// stays where it is. The usual press.
    #[default]
    SettingsOnly,
    /// Only the older saves come back; settings stay as they are now. Its
    /// own press, after the card said [`newer_save_files`]: the number said
    /// travels with the press, and the restore is refused if it is no longer
    /// true. The newer saves are kept in the backup made just before. Never
    /// one press for both, so a settings change made after a settings restore
    /// is not lost.
    SavesOnly { newer_files_said: usize },
}

impl RestoreScope {
    fn takes(self, kind: PlaceKind) -> bool {
        match self {
            RestoreScope::SettingsOnly => kind == PlaceKind::Settings,
            RestoreScope::SavesOnly { .. } => kind == PlaceKind::Saves,
        }
    }
}

fn emulator_named(name: &str) -> Option<StateEmulator> {
    [
        StateEmulator::Ppsspp,
        StateEmulator::Cemu,
        StateEmulator::Pcsx2,
        StateEmulator::DuckStation,
        StateEmulator::Rpcs3,
    ]
    .into_iter()
    .find(|emulator| emulator.as_str() == name)
}

/// A name beside `target` for staging or keeping aside during a restore.
fn beside(target: &Path, what: &str, token: &str) -> Option<PathBuf> {
    let name = target.file_name()?.to_string_lossy().into_owned();
    Some(target.with_file_name(format!(".{name}.emuwiz-{what}-{token}")))
}

/// Removes `path` (beside `place`) in two steps: one rename to a "gone"
/// name, after which it is never taken for a folder to keep or put back,
/// then the removal. `Err`: it could not be moved and is exactly as it was.
/// `Ok(false)`: moved, but the removal was cut short; the next tidy-up
/// ([`finish_gone`]) finishes it without asking.
fn retire(place: &Path, path: &Path, token: &str) -> Result<bool, ()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(true);
    }
    let unique = format!(
        "{token}-{}-{}",
        std::process::id(),
        NEXT_GONE.fetch_add(1, Ordering::Relaxed)
    );
    let gone = beside(place, "gone", &unique).ok_or(())?;
    fs::rename(path, &gone).map_err(|_| ())?;
    Ok(remove_tree(&gone))
}

/// Removes a file or a folder tree; true once it is gone.
fn remove_tree(path: &Path) -> bool {
    let _ = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return true,
    };
    fs::symlink_metadata(path).is_err()
}

/// What one folder of a backup holds.
enum Content {
    Absent,
    EmptyFolder,
    Copy(Box<SaveSnapshot>),
}

/// The folder's content in `backup`, its copy checked file by file.
fn content_of(
    backup: &EmulatorBackup,
    place: &BackedUpPlace,
) -> Result<Content, EmulatorBackupError> {
    match (&place.snapshot, place.existed) {
        (Some(relative), true) => {
            let snapshot = load_snapshot(&backup.storage_path.join(relative))?;
            super::verify_snapshot(&snapshot).map_err(|_| {
                EmulatorBackupError::Damaged("a copied file no longer matches".into())
            })?;
            Ok(Content::Copy(Box::new(snapshot)))
        }
        (None, true) if !place.was_file && place.files == 0 => Ok(Content::EmptyFolder),
        (None, false) => Ok(Content::Absent),
        _ => Err(EmulatorBackupError::Damaged(
            "its list of files is damaged".into(),
        )),
    }
}

/// True when `path` holds exactly `content`: the same files (no more, no
/// fewer) with the same bytes.
fn holds(path: &Path, content: &Content, was_file: bool) -> bool {
    let meta = fs::symlink_metadata(path);
    match content {
        Content::Absent => meta.is_err(),
        Content::EmptyFolder => {
            meta.is_ok_and(|m| m.is_dir())
                && super::collect_files(path).is_ok_and(|files| files.is_empty())
        }
        Content::Copy(snapshot) => {
            let same = |file: &Path, sha256: &str| {
                super::hash_and_metadata(file).is_ok_and(|(_, digest, _)| digest == sha256)
            };
            if was_file {
                let [artifact] = snapshot.manifest.artifacts.as_slice() else {
                    return false;
                };
                return meta.is_ok_and(|m| m.is_file()) && same(path, &artifact.sha256);
            }
            if !meta.is_ok_and(|m| m.is_dir()) {
                return false;
            }
            let Ok(entries) = super::collect_files(path) else {
                return false;
            };
            let mut found: Vec<&PathBuf> = entries.iter().map(|(relative, _)| relative).collect();
            let mut wanted: Vec<&PathBuf> = snapshot
                .manifest
                .artifacts
                .iter()
                .map(|artifact| &artifact.relative_path)
                .collect();
            found.sort();
            wanted.sort();
            found == wanted
                && snapshot.manifest.artifacts.iter().all(|artifact| {
                    super::safe_join(path, &artifact.relative_path)
                        .is_ok_and(|file| same(&file, &artifact.sha256))
                })
        }
    }
}

/// Writes the folder's content at `stage` (a file, or a folder tree), every
/// file checked against the backup and given back its original time.
fn materialize(content: &Content, place: &BackedUpPlace, stage: &Path) -> Result<(), String> {
    materialize_files(content, place.was_file, place.place.kind, stage)?;
    let unsafe_name = |_| "the backup's list of files is damaged".to_string();
    for folder in &place.empty_folders {
        let made = super::safe_join(stage, folder).map_err(unsafe_name)?;
        fs::create_dir_all(made).map_err(|_| "a folder could not be made")?;
    }
    Ok(())
}

fn materialize_files(
    content: &Content,
    was_file: bool,
    kind: PlaceKind,
    stage: &Path,
) -> Result<(), String> {
    let mode = match kind {
        PlaceKind::Settings => 0o600,
        PlaceKind::Saves => 0o644,
    };
    let snapshot = match content {
        Content::Absent => return Ok(()),
        Content::EmptyFolder => {
            return fs::DirBuilder::new()
                .mode(0o755)
                .create(stage)
                .map_err(|_| "a folder could not be made".into());
        }
        Content::Copy(snapshot) => snapshot,
    };
    let files = snapshot.storage_path.join("files");
    let unsafe_name = |_| "the backup's list of files is damaged".to_string();
    if was_file {
        let [artifact] = snapshot.manifest.artifacts.as_slice() else {
            return Err("the backup's list of files is damaged".into());
        };
        let source = super::safe_join(&files, &artifact.relative_path).map_err(unsafe_name)?;
        return copy_checked(&source, stage, artifact, mode);
    }
    fs::DirBuilder::new()
        .mode(0o755)
        .create(stage)
        .map_err(|_| "a folder could not be made")?;
    for artifact in &snapshot.manifest.artifacts {
        let source = super::safe_join(&files, &artifact.relative_path).map_err(unsafe_name)?;
        let target = super::safe_join(stage, &artifact.relative_path).map_err(unsafe_name)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|_| "a folder could not be made")?;
        }
        copy_checked(&source, &target, artifact, mode)?;
    }
    Ok(())
}

fn copy_checked(
    source: &Path,
    target: &Path,
    artifact: &super::SaveArtifact,
    mode: u32,
) -> Result<(), String> {
    fs::copy(source, target).map_err(|_| "a file could not be copied")?;
    fs::set_permissions(target, fs::Permissions::from_mode(mode))
        .map_err(|_| "a file could not be copied")?;
    let file = fs::OpenOptions::new()
        .write(true)
        .open(target)
        .map_err(|_| "a file could not be checked")?;
    // Save lists and sync tools go by the time: keep the original one.
    if let Some(seconds) = artifact.modified_unix_seconds {
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .map_err(|_| "a file could not be copied")?;
    }
    file.sync_all()
        .map_err(|_| "a file could not be saved safely")?;
    let (_, digest, _) =
        super::hash_and_metadata(target).map_err(|_| "a file could not be checked")?;
    if digest != artifact.sha256 {
        return Err("a copied file came out different from the backup".into());
    }
    Ok(())
}

/// How many save files are newer than `backup` or exist only now: the newer
/// progress a [`RestoreScope::SavesOnly`] restore would replace (it is
/// kept in the backup made just before). Said on the card before that press.
pub fn newer_save_files(backup: &EmulatorBackup) -> Result<usize, EmulatorBackupError> {
    let mut count = 0;
    for (index, place) in backup.places.iter().enumerate() {
        if place.place.kind != PlaceKind::Saves {
            continue;
        }
        if fs::symlink_metadata(&place.place.path).is_err() {
            continue;
        }
        let entries = super::collect_files(&place.place.path).map_err(|error| {
            EmulatorBackupError::CopyFailed(format!(
                "{} {}. Nothing was copied",
                describe(&place.place, index),
                reason(&error)
            ))
        })?;
        let known: Vec<PathBuf> = match content_of(backup, place)? {
            Content::Copy(snapshot) => snapshot
                .manifest
                .artifacts
                .into_iter()
                .map(|artifact| artifact.relative_path)
                .collect(),
            _ => Vec::new(),
        };
        for (relative, meta) in entries {
            let newer = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .is_some_and(|age| age.as_secs() > backup.made_unix_seconds);
            if newer || !known.contains(&relative) {
                count += 1;
            }
        }
    }
    Ok(count)
}

/// Points a test can stop a restore at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Staged(usize),
    SetAside(usize),
    /// Every folder put back and checked; the hidden copies not yet removed.
    Checked,
}

/// One folder being put back.
struct Swap {
    target: PathBuf,
    kind: PlaceKind,
    /// What the backup made just before saw there.
    before_look: Option<Look>,
    stage: Option<PathBuf>,
    stage_look: Option<Look>,
    aside: Option<PathBuf>,
    put: bool,
}

/// Puts the chosen kinds of folder of an emulator backup back. What is there
/// now is backed up first (its own entry, [`BackupPurpose::BeforeRestore`]);
/// every folder is then prepared and checked beside its live folder, swapped
/// in, and checked again. If anything differs or fails, the folders already
/// swapped are put back and checked, and the sentence says what is certain.
pub fn restore_emulator_backup(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
    scope: RestoreScope,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    restore_with(
        backup,
        storage_root,
        emulator_use,
        scope,
        &FilesystemSpace,
        &mut |_| Ok(()),
    )
}

#[allow(clippy::needless_range_loop)] // swaps[index] is changed while &swaps is handed to undo
fn restore_with(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
    scope: RestoreScope,
    space: &dyn RestoreSpaceProvider,
    hook: &mut dyn FnMut(Step) -> Result<(), String>,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    use_check(emulator_use)?;
    let emulator = emulator_named(&backup.emulator).ok_or_else(|| {
        EmulatorBackupError::NotKnown(
            "This backup is of an emulator EmuWiz cannot put back.".into(),
        )
    })?;
    let (_lock, dir) = lock_emulator(storage_root, emulator)?;
    settle(emulator, &backup.profile_root, &dir)?;
    let chosen: Vec<&BackedUpPlace> = backup
        .places
        .iter()
        .filter(|place| scope.takes(place.place.kind))
        .collect();
    if chosen.is_empty() {
        return Err(EmulatorBackupError::RestoreFailed(
            "This backup holds nothing of that kind to put back. Nothing was changed.".into(),
        ));
    }
    if let RestoreScope::SavesOnly { newer_files_said } = scope {
        let now = newer_save_files(backup)?;
        if now != newer_files_said {
            return Err(EmulatorBackupError::RestoreFailed(format!(
                "The number of save files newer than this backup has changed since it was shown ({} now). \
                 Look at it again before putting the older saves back. Nothing was changed.",
                now
            )));
        }
    }
    // Every copy is checked before anything changes.
    let contents = chosen
        .iter()
        .map(|place| content_of(backup, place))
        .collect::<Result<Vec<_>, _>>()?;
    // The folders must still be the ones backed up (a moved data folder
    // would otherwise be put back in the wrong place).
    let now_places = match emulator_places(emulator, &backup.profile_root) {
        EmulatorPlaces::Known(places) => places,
        EmulatorPlaces::NotKnown(why) => return Err(EmulatorBackupError::NotKnown(why)),
    };
    if chosen
        .iter()
        .any(|place| !now_places.contains(&place.place))
    {
        return Err(EmulatorBackupError::RestoreFailed(
            "The emulator's folders moved since this backup was made, so it was not put back. Nothing was changed."
                .into(),
        ));
    }
    // KeepFolder what is there now (only the folders about to be replaced).
    let (before, looks) = back_up_places(
        &EmulatorBackupRequest {
            emulator,
            profile_root: backup.profile_root.clone(),
            storage_root: storage_root.to_path_buf(),
            emulator_use,
            now_unix_seconds: None,
            for_version: None,
        },
        BackupPurpose::BeforeRestore,
        space,
        chosen
            .iter()
            .map(|place| (place.place.clone(), place.place.path.clone()))
            .collect(),
        &mut |_| {},
        Some(&backup.backup_id),
    )?;
    let token = before.backup_id.clone();
    // Recorded before any folder moves, so a stop is settled as one whole.
    let marked = marker(&dir, &token);
    super::write_file(&marked, b"").map_err(|_| {
        EmulatorBackupError::RestoreFailed(
            "The backup could not be put back: EmuWiz could not write in its own folder. Nothing was changed; what is there is also kept as its own backup."
                .into(),
        )
    })?;
    let _ = super::sync_parent(&marked);
    let mut swaps: Vec<Swap> = chosen
        .iter()
        .zip(looks)
        .map(|(place, before_look)| Swap {
            target: place.place.path.clone(),
            kind: place.place.kind,
            before_look,
            stage: None,
            stage_look: None,
            aside: None,
            put: false,
        })
        .collect();
    // Prepare every folder beside its live folder.
    let staging = (|| -> Result<(), String> {
        for (index, (place, content)) in chosen.iter().zip(&contents).enumerate() {
            if !matches!(content, Content::Absent) {
                let swap = &mut swaps[index];
                let stage = beside(&swap.target, "stage", &token).ok_or("a folder has no name")?;
                if let Some(parent) = swap.target.parent() {
                    fs::create_dir_all(parent).map_err(|_| "a folder could not be made")?;
                }
                swap.stage = Some(stage.clone());
                materialize(content, place, &stage)?;
                swap.stage_look = look_at(&stage)?;
            }
            hook(Step::Staged(index))?;
        }
        Ok(())
    })();
    if let Err(what) = staging {
        let mut all_gone = true;
        for swap in &swaps {
            if let Some(stage) = &swap.stage {
                all_gone &= retire(&swap.target, stage, &token).is_ok();
            }
        }
        if all_gone {
            let _ = fs::remove_file(&marked);
        }
        return Err(EmulatorBackupError::RestoreFailed(format!(
            "The backup could not be put back: {what}. The emulator's own folders were not touched; what is there is also kept as its own backup."
        )));
    }
    // Swap in, keeping each live folder aside until all are in and checked.
    for index in 0..swaps.len() {
        let target = swaps[index].target.clone();
        if fs::symlink_metadata(&target).is_ok() {
            let Some(aside) = beside(&target, "old", &token) else {
                return Err(undo(&swaps, "a folder has no name", &token, &marked));
            };
            if fs::rename(&target, &aside).is_err() {
                return Err(undo(&swaps, "a folder could not be moved", &token, &marked));
            }
            swaps[index].aside = Some(aside);
        }
        if let Err(what) = hook(Step::SetAside(index)) {
            return Err(undo(&swaps, &what, &token, &marked));
        }
        // Anything written since the backup made just before looked would be
        // only in the set-aside folder: it must be exactly what that backup
        // saw.
        let now = match &swaps[index].aside {
            Some(aside) => look_at(aside).ok().flatten(),
            None => None,
        };
        if now != swaps[index].before_look {
            return Err(undo(
                &swaps,
                "the emulator's files changed while they were being put back (is the emulator open?)",
                &token,
                &marked,
            ));
        }
        if let Some(stage) = swaps[index].stage.clone() {
            if fs::rename(&stage, &target).is_err() {
                return Err(undo(&swaps, "a folder could not be moved", &token, &marked));
            }
            swaps[index].put = true;
        }
    }
    // Check every folder as it now is.
    for ((place, content), swap) in chosen.iter().zip(&contents).zip(&swaps) {
        if !holds(&swap.target, content, place.was_file) {
            return Err(undo(
                &swaps,
                "a folder did not match the backup after it was put back",
                &token,
                &marked,
            ));
        }
    }
    if let Err(what) = hook(Step::Checked) {
        return Err(undo(&swaps, &what, &token, &marked));
    }
    // What was set aside is in `before` (checked, and compared above): only
    // now removed.
    let mut all_gone = true;
    for swap in &swaps {
        if let Some(aside) = &swap.aside {
            all_gone &= retire(&swap.target, aside, &token) == Ok(true);
        }
        if let Some(parent) = swap.target.parent() {
            let _ = super::sync_parent(parent);
        }
    }
    let note = if all_gone {
        let _ = fs::remove_file(&marked);
        None
    } else {
        Some(
            "Put back and checked. A hidden copy of what was there before could not be removed yet; EmuWiz removes it the next time this page opens."
                .into(),
        )
    };
    Ok(EmulatorRestore {
        before,
        restored_backup_id: backup.backup_id.clone(),
        scope,
        note,
    })
}

/// Puts back every folder a failed restore touched, checks each one, and
/// says only what the checks proved.
fn undo(swaps: &[Swap], what: &str, token: &str, marked: &Path) -> EmulatorBackupError {
    let mut not_back: Vec<PlaceKind> = Vec::new();
    let mut aside_left = false;
    let mut kept_changed = false;
    for swap in swaps.iter().rev() {
        let touched = swap.put || swap.aside.is_some();
        if swap.put {
            // The restored copy is removed only while it is exactly what was
            // put there; anything written into it meanwhile is kept beside.
            if look_at(&swap.target).ok().flatten() == swap.stage_look {
                let _ = retire(&swap.target, &swap.target, token);
            } else if let Some(changed) = beside(&swap.target, "changed", token)
                && fs::rename(&swap.target, &changed).is_ok()
            {
                kept_changed = true;
            }
        } else if let Some(stage) = &swap.stage {
            let _ = retire(&swap.target, stage, token);
        }
        // Only into a free place: never over something still there.
        if let Some(aside) = &swap.aside
            && fs::symlink_metadata(&swap.target).is_err()
        {
            let _ = fs::rename(aside, &swap.target);
        }
        if !touched {
            continue;
        }
        let back = match &swap.aside {
            Some(aside) => {
                let left = fs::symlink_metadata(aside).is_ok();
                aside_left |= left;
                !left && fs::symlink_metadata(&swap.target).is_ok()
            }
            None => fs::symlink_metadata(&swap.target).is_err(),
        };
        if !back {
            push_kind(&mut not_back, swap.kind);
        }
    }
    let mut sentence = format!("The backup could not be put back: {what}.");
    if not_back.is_empty() {
        let _ = fs::remove_file(marked);
        sentence.push_str(
            " EmuWiz checked every folder it had touched: each is back as it was. What was there is also kept as its own backup.",
        );
    } else {
        sentence.push_str(&format!(
            " EmuWiz could not put the emulator's {} folder back as it was yet. Nothing is lost: what was there is in the backup made just before this restore",
            kinds(&not_back)
        ));
        sentence.push_str(if aside_left {
            ", and also still right beside that folder in a hidden folder whose name contains \"emuwiz-old\". EmuWiz tries again the next time this page opens."
        } else {
            ". EmuWiz tries again the next time this page opens."
        });
    }
    if kept_changed {
        sentence.push_str(
            " Something wrote into the emulator's folders during the restore; what it wrote is kept beside them in a hidden folder whose name contains \"emuwiz-changed\".",
        );
    }
    EmulatorBackupError::RestoreFailed(sentence)
}

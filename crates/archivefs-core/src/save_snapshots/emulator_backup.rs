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
//! - [`restore_emulator_backup`] first backs up what is there now (the same
//!   way), then puts every place back, verifies it, and rolls back the places
//!   already swapped if any step fails.
//!
//! Settings can hold sign-ins: copies are only the user's (folders 0700,
//! files 0600), and no message, error or manifest names a file inside a
//! place or quotes any contents.

use super::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshot,
    SaveSnapshotError, SaveSnapshotManifest, SaveSnapshotRequest,
    tree_restore::safety::{FilesystemSpace, RestoreSpaceProvider},
};
use crate::persistent_state_inventory::StateEmulator;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(test)]
mod tests;

/// Room kept free beyond the copies themselves.
const SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
/// Settings files read to find a moved folder are small; anything larger is
/// not read and the layout counts as not known.
const MAX_SETTINGS_READ: u64 = 1024 * 1024;
const GROUP_FILE: &str = "emulator-backup.json";
static NEXT_BACKUP: AtomicU64 = AtomicU64::new(0);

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
    pub places: Vec<BackedUpPlace>,
    #[serde(skip)]
    pub storage_path: PathBuf,
}

impl EmulatorBackup {
    /// No place existed: the emulator had never kept anything here.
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmulatorBackupError {
    EmulatorRunning,
    EmulatorUseUnknown,
    NotKnown(String),
    InsufficientSpace { available: u64, required: u64 },
    SpaceUnknown,
    CopyFailed(String),
    VerifyFailed(String),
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
                "Not enough free space for the backup: {} MB needed, {} MB free. Nothing was copied.",
                required.div_ceil(1024 * 1024),
                available / (1024 * 1024)
            ),
            Self::SpaceUnknown => write!(
                f,
                "EmuWiz could not tell how much space is free for the backup. Nothing was copied."
            ),
            Self::CopyFailed(what) => {
                write!(
                    f,
                    "The backup could not be made ({what}). Nothing was kept."
                )
            }
            Self::VerifyFailed(what) => write!(
                f,
                "The backup copy did not match the original ({what}). Nothing was kept."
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
    places_with(emulator, profile_root, data_home().as_deref())
}

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local/share"))
        })
}

fn places_with(emulator: StateEmulator, root: &Path, data_home: Option<&Path>) -> EmulatorPlaces {
    if !root.is_absolute() || root.parent().is_none() {
        return EmulatorPlaces::NotKnown(
            "The emulator's folder is not a usable absolute folder.".into(),
        );
    }
    if fs::symlink_metadata(root).is_ok_and(|m| m.file_type().is_symlink()) {
        return EmulatorPlaces::NotKnown(
            "The emulator's folder is a link; EmuWiz does not follow links for backups.".into(),
        );
    }
    let places = match emulator {
        StateEmulator::Ppsspp => ppsspp(root),
        StateEmulator::Cemu => cemu(root, data_home),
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
            for place in &places {
                if fs::symlink_metadata(&place.path).is_ok_and(|m| m.file_type().is_symlink()) {
                    return EmulatorPlaces::NotKnown(
                        "One of the emulator's folders is a link; EmuWiz does not follow links for backups."
                            .into(),
                    );
                }
            }
            EmulatorPlaces::Known(places)
        }
        Err(why) => EmulatorPlaces::NotKnown(why),
    }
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
fn cemu(root: &Path, data_home: Option<&Path>) -> Result<Vec<EmulatorPlace>, String> {
    let config = root.join("settings.xml");
    let opened = config.exists();
    let mlc = match xml_tag(&config, "mlc_path")? {
        Some(set) => {
            let set = PathBuf::from(set);
            if !set.is_absolute() || !set.is_dir() {
                return Err(
                    "Cemu's data folder is set to a folder that is not there; EmuWiz cannot back up its saves."
                        .into(),
                );
            }
            set
        }
        None => {
            let portable = root.join("mlc01");
            let default = data_home.map(|home| home.join("Cemu/mlc01"));
            if portable.is_dir() {
                portable
            } else if let Some(default) = default.filter(|path| path.is_dir()) {
                default
            } else if !opened {
                // Never opened: nothing to keep anywhere yet.
                portable
            } else {
                return Err(
                    "EmuWiz could not find Cemu's data folder, so it cannot tell where its saves are."
                        .into(),
                );
            }
        }
    };
    Ok(vec![
        settings(config),
        settings(root.join("controllerProfiles")),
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
        saves(root.join("memcards")),
        saves(root.join("savestates")),
    ])
}

/// RPCS3: `config.yml` and input settings; saves are
/// `dev_hdd0/home/00000001/savedata` (never `dev_hdd0/game`, the installed
/// games), unless `vfs.yml` moves `dev_hdd0`.
fn rpcs3(root: &Path) -> Result<Vec<EmulatorPlace>, String> {
    if let Some(text) = read_small(&root.join("vfs.yml"))? {
        let moved = text.lines().any(|line| {
            let line = line.trim();
            line.starts_with("/dev_hdd0/:")
                && !line
                    .trim_start_matches("/dev_hdd0/:")
                    .trim()
                    .trim_matches('"')
                    .starts_with("$(EmulatorDir)dev_hdd0")
        });
        if moved {
            return Err(
                "RPCS3's console drive is set to a folder of your own; EmuWiz does not back that up yet."
                    .into(),
            );
        }
    }
    Ok(vec![
        settings(root.join("config.yml")),
        settings(root.join("input_configs")),
        saves(root.join("dev_hdd0/home/00000001/savedata")),
    ])
}

/// A small settings file's text, `None` when it is not there. Too large or
/// unreadable is an error (the layout is then not known).
fn read_small(path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("An emulator settings file could not be read.".into()),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_SETTINGS_READ => {
            return Err("An emulator settings file is not a small regular file.".into());
        }
        Ok(_) => {}
    }
    let bytes = fs::read(path).map_err(|_| "An emulator settings file could not be read.")?;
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
        return Err("An emulator settings file could not be read.".into());
    };
    let value = quick_xml::escape::unescape(rest[..end].trim())
        .map_err(|_| "An emulator settings file could not be read.")?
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
        not_taken: "Installed games, game updates and add-ons, caches, shader caches and texture packs are not taken.",
    };
    for (index, place) in places.iter().enumerate() {
        if fs::symlink_metadata(&place.path).is_err() {
            summary.empty_places += 1;
            continue;
        }
        let entries = super::collect_files(&place.path).map_err(|error| {
            EmulatorBackupError::CopyFailed(format!(
                "{}: {}",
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
    format!("{kind}, place {}", index + 1)
}

/// Why a snapshot failed, without any path or file name.
fn reason(error: &SaveSnapshotError) -> &'static str {
    match error {
        SaveSnapshotError::Io { .. } => "a file could not be read or written",
        SaveSnapshotError::InvalidPath { .. } => "a link or unsafe path is inside",
        SaveSnapshotError::SourceChanged(_) => "it changed while it was copied",
        SaveSnapshotError::InsufficientSpace { .. } => "not enough free space",
        SaveSnapshotError::EmulatorRunning
        | SaveSnapshotError::CardInUse
        | SaveSnapshotError::EmulatorUseUnknown => "the emulator may be using it",
        SaveSnapshotError::TooManyFiles => "it holds more files than a backup may",
        SaveSnapshotError::TooLarge => "it is larger than a backup may be",
        SaveSnapshotError::Serialization(_) => "its record could not be written",
    }
}

type Look = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;

fn look(entries: &[(PathBuf, fs::Metadata)]) -> Look {
    entries
        .iter()
        .map(|(relative, meta)| (relative.clone(), meta.len(), meta.modified().ok()))
        .collect()
}

fn private_dir(path: &Path) -> Result<(), EmulatorBackupError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| {
            EmulatorBackupError::CopyFailed("the backup folder could not be made".into())
        })?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| {
        EmulatorBackupError::CopyFailed("the backup folder could not be made private".into())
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
    let places = match emulator_places(request.emulator, &request.profile_root) {
        EmulatorPlaces::Known(places) => places,
        EmulatorPlaces::NotKnown(why) => return Err(EmulatorBackupError::NotKnown(why)),
    };
    back_up_places(request, purpose, space, places, after_place)
}

fn back_up_places(
    request: &EmulatorBackupRequest,
    purpose: BackupPurpose,
    space: &dyn RestoreSpaceProvider,
    places: Vec<EmulatorPlace>,
    after_place: &mut dyn FnMut(usize),
) -> Result<EmulatorBackup, EmulatorBackupError> {
    use_check(request.emulator_use)?;
    // Measure first: nothing is written before the space is known.
    let mut measured = Vec::with_capacity(places.len());
    let mut first_look = Vec::with_capacity(places.len());
    let mut required = 0u64;
    for (index, place) in places.iter().enumerate() {
        match fs::symlink_metadata(&place.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                measured.push(None);
                first_look.push(None);
            }
            Err(_) => {
                return Err(EmulatorBackupError::CopyFailed(format!(
                    "{}: it could not be read",
                    describe(place, index)
                )));
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(EmulatorBackupError::NotKnown(
                    "One of the emulator's folders is a link; EmuWiz does not follow links for backups."
                        .into(),
                ));
            }
            Ok(meta) => {
                let entries = super::collect_files(&place.path).map_err(|error| {
                    EmulatorBackupError::CopyFailed(format!(
                        "{}: {}",
                        describe(place, index),
                        reason(&error)
                    ))
                })?;
                let size = entries.iter().map(|(_, m)| m.len()).sum::<u64>();
                required = required.saturating_add(size);
                measured.push(Some(meta.is_file()));
                first_look.push(Some(look(&entries)));
            }
        }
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
            "a backup with the same name already exists".into(),
        ));
    }
    private_dir(&partial)?;
    let made = (|| -> Result<EmulatorBackup, EmulatorBackupError> {
        let mut backed = Vec::with_capacity(places.len());
        for (index, (place, was_file)) in places.iter().zip(&measured).enumerate() {
            let Some(was_file) = *was_file else {
                backed.push(BackedUpPlace {
                    place: place.clone(),
                    existed: false,
                    was_file: false,
                    snapshot: None,
                    size_bytes: 0,
                    files: 0,
                });
                continue;
            };
            let folder = format!("place-{index}");
            let snapshot = super::create_snapshot(&SaveSnapshotRequest {
                location: SaveLocation {
                    path: place.path.clone(),
                    emulator: Some(request.emulator.as_str().to_string()),
                    profile: None,
                    artifact_type: match place.kind {
                        PlaceKind::Settings => SaveArtifactType::Other,
                        PlaceKind::Saves if was_file => SaveArtifactType::Other,
                        PlaceKind::Saves => SaveArtifactType::SaveDirectory,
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
                    "{}: {}",
                    describe(place, index),
                    reason(&error)
                ))
            })?;
            super::verify_snapshot(&snapshot)
                .map_err(|_| EmulatorBackupError::VerifyFailed(describe(place, index)))?;
            backed.push(BackedUpPlace {
                place: place.clone(),
                existed: true,
                was_file,
                snapshot: Some(PathBuf::from(folder).join("copy")),
                size_bytes: snapshot.manifest.source_size_bytes,
                files: snapshot.manifest.artifacts.len(),
            });
            after_place(index);
        }
        // Every place once more as a whole: a file changed, added or removed
        // after its own copy means the backup is not one moment's state.
        for (index, (place, first)) in places.iter().zip(&first_look).enumerate() {
            let now = match fs::symlink_metadata(&place.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(Vec::new()),
                Ok(_) => Some(
                    super::collect_files(&place.path)
                        .map(|entries| look(&entries))
                        .unwrap_or_default(),
                ),
            };
            if &now != first {
                return Err(EmulatorBackupError::CopyFailed(format!(
                    "{}: it changed while it was copied",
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
            places: backed,
            storage_path: final_dir.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&backup).map_err(|_| {
            EmulatorBackupError::CopyFailed("the backup record could not be written".into())
        })?;
        super::write_file(&partial.join(GROUP_FILE), &bytes).map_err(|_| {
            EmulatorBackupError::CopyFailed("the backup record could not be written".into())
        })?;
        make_private(&partial).map_err(|_| {
            EmulatorBackupError::CopyFailed("the backup could not be made private".into())
        })?;
        fs::rename(&partial, &final_dir).map_err(|_| {
            EmulatorBackupError::CopyFailed("the backup could not be published".into())
        })?;
        for dir in [&final_dir, &emulator_dir] {
            super::sync_parent(dir).map_err(|_| {
                EmulatorBackupError::CopyFailed("the backup could not be made durable".into())
            })?;
        }
        Ok(backup)
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    made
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
        let Ok(backups) = fs::read_dir(emulator.path()) else {
            continue;
        };
        for backup in backups.flatten() {
            if backup.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if let Some(loaded) = load_backup(&backup.path()) {
                found.push(loaded);
            }
        }
    }
    found.sort_by(|a, b| {
        b.made_unix_seconds
            .cmp(&a.made_unix_seconds)
            .then_with(|| b.backup_id.cmp(&a.backup_id))
    });
    found
}

fn load_backup(folder: &Path) -> Option<EmulatorBackup> {
    let text = read_small(&folder.join(GROUP_FILE)).ok()??;
    let mut backup: EmulatorBackup = serde_json::from_str(&text).ok()?;
    backup.storage_path = folder.to_path_buf();
    Some(backup)
}

fn load_snapshot(folder: &Path) -> Result<SaveSnapshot, EmulatorBackupError> {
    let text = read_small(&folder.join("manifest.json"))
        .ok()
        .flatten()
        .ok_or_else(|| EmulatorBackupError::VerifyFailed("a backup record is missing".into()))?;
    let manifest: SaveSnapshotManifest = serde_json::from_str(&text)
        .map_err(|_| EmulatorBackupError::VerifyFailed("a backup record is damaged".into()))?;
    Ok(SaveSnapshot {
        manifest,
        storage_path: folder.to_path_buf(),
    })
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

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

fn remove_any(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// Writes the snapshot's files at `stage` (a file, or a folder tree) and
/// checks every one against the snapshot.
fn materialize(
    snapshot: &SaveSnapshot,
    was_file: bool,
    kind: PlaceKind,
    stage: &Path,
) -> Result<(), String> {
    let files = snapshot.storage_path.join("files");
    let mode = match kind {
        PlaceKind::Settings => 0o600,
        PlaceKind::Saves => 0o644,
    };
    if was_file {
        let [artifact] = snapshot.manifest.artifacts.as_slice() else {
            return Err("a backed-up file is not one file".into());
        };
        let source = super::safe_join(&files, &artifact.relative_path).map_err(|_| "unsafe")?;
        copy_checked(&source, stage, &artifact.sha256, mode)?;
        return Ok(());
    }
    fs::DirBuilder::new()
        .mode(0o755)
        .create(stage)
        .map_err(|_| "a folder could not be made")?;
    for artifact in &snapshot.manifest.artifacts {
        let source = super::safe_join(&files, &artifact.relative_path).map_err(|_| "unsafe")?;
        let target = super::safe_join(stage, &artifact.relative_path).map_err(|_| "unsafe")?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|_| "a folder could not be made")?;
        }
        copy_checked(&source, &target, &artifact.sha256, mode)?;
    }
    Ok(())
}

fn copy_checked(source: &Path, target: &Path, sha256: &str, mode: u32) -> Result<(), String> {
    fs::copy(source, target).map_err(|_| "a file could not be copied")?;
    fs::set_permissions(target, fs::Permissions::from_mode(mode))
        .map_err(|_| "a file could not be copied")?;
    let file = fs::File::open(target).map_err(|_| "a file could not be checked")?;
    file.sync_all()
        .map_err(|_| "a file could not be made durable")?;
    let (_, digest, _) =
        super::hash_and_metadata(target).map_err(|_| "a file could not be checked")?;
    if digest != sha256 {
        return Err("a copied file does not match the backup".into());
    }
    Ok(())
}

/// Puts an emulator backup back. What is there now is backed up first (its
/// own entry, [`BackupPurpose::BeforeRestore`]); then every place is staged
/// and checked beside its live place, swapped in, and checked again. If any
/// step fails, the places already swapped are put back as they were and
/// nothing else changes.
pub fn restore_emulator_backup(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    restore_with(
        backup,
        storage_root,
        emulator_use,
        &FilesystemSpace,
        &mut |_| Ok(()),
    )
}

fn restore_with(
    backup: &EmulatorBackup,
    storage_root: &Path,
    emulator_use: EmulatorUseStatus,
    space: &dyn RestoreSpaceProvider,
    fail_at: &mut dyn FnMut(usize) -> Result<(), String>,
) -> Result<EmulatorRestore, EmulatorBackupError> {
    use_check(emulator_use)?;
    let emulator = emulator_named(&backup.emulator).ok_or_else(|| {
        EmulatorBackupError::NotKnown("This backup is of an emulator EmuWiz cannot restore.".into())
    })?;
    // Every copy is checked before anything changes.
    let mut snapshots = Vec::with_capacity(backup.places.len());
    for (index, place) in backup.places.iter().enumerate() {
        match (&place.snapshot, place.existed) {
            (Some(relative), true) => {
                let snapshot = load_snapshot(&backup.storage_path.join(relative))?;
                super::verify_snapshot(&snapshot).map_err(|_| {
                    EmulatorBackupError::VerifyFailed(describe(&place.place, index))
                })?;
                snapshots.push(Some(snapshot));
            }
            (None, false) => snapshots.push(None),
            _ => {
                return Err(EmulatorBackupError::VerifyFailed(
                    "the backup record is damaged".into(),
                ));
            }
        }
    }
    // The places must still be the ones backed up (a moved data folder
    // would otherwise be restored to the wrong place).
    let now_places = match emulator_places(emulator, &backup.profile_root) {
        EmulatorPlaces::Known(places) => places,
        EmulatorPlaces::NotKnown(why) => return Err(EmulatorBackupError::NotKnown(why)),
    };
    let then: Vec<&EmulatorPlace> = backup.places.iter().map(|p| &p.place).collect();
    if now_places.iter().collect::<Vec<_>>() != then {
        return Err(EmulatorBackupError::RestoreFailed(
            "The emulator's folders changed since this backup, so it was not put back. Nothing was changed."
                .into(),
        ));
    }
    // Keep what is there now.
    let before = back_up_places(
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
        now_places,
        &mut |_| {},
    )?;
    let token = before.backup_id.clone();
    let failed = |what: &str| {
        EmulatorBackupError::RestoreFailed(format!(
            "The backup could not be put back ({what}). Everything was left as it was; what was there is also kept as its own backup."
        ))
    };
    // Stage every place beside its live place.
    let mut staged: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let staging = (|| -> Result<(), String> {
        for (index, (place, snapshot)) in backup.places.iter().zip(&snapshots).enumerate() {
            let target = place.place.path.clone();
            let Some(snapshot) = snapshot else {
                staged.push((target, None));
                continue;
            };
            let stage = beside(&target, "stage", &token).ok_or("unsafe")?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|_| "a folder could not be made")?;
            }
            staged.push((target, Some(stage.clone())));
            materialize(snapshot, place.was_file, place.place.kind, &stage)?;
            fail_at(index)?;
        }
        Ok(())
    })();
    let clean_stages = |staged: &[(PathBuf, Option<PathBuf>)]| {
        for (_, stage) in staged {
            if let Some(stage) = stage {
                remove_any(stage);
            }
        }
    };
    if let Err(what) = staging {
        clean_stages(&staged);
        return Err(failed(&what));
    }
    // Swap in, keeping each live place aside until all are in.
    let mut swapped: Vec<(PathBuf, Option<PathBuf>, bool)> = Vec::new();
    let roll_back = |swapped: &[(PathBuf, Option<PathBuf>, bool)]| {
        for (target, aside, put) in swapped.iter().rev() {
            if *put {
                remove_any(target);
            }
            if let Some(aside) = aside {
                let _ = fs::rename(aside, target);
            }
        }
    };
    for (target, stage) in &staged {
        let had = fs::symlink_metadata(target).is_ok();
        let aside = if had {
            let aside = beside(target, "old", &token);
            match aside {
                Some(aside) if fs::rename(target, &aside).is_ok() => Some(aside),
                _ => {
                    roll_back(&swapped);
                    clean_stages(&staged);
                    return Err(failed("a place could not be set aside"));
                }
            }
        } else {
            None
        };
        let put = match stage {
            Some(stage) => {
                if fs::rename(stage, target).is_err() {
                    if let Some(aside) = &aside {
                        let _ = fs::rename(aside, target);
                    }
                    roll_back(&swapped);
                    clean_stages(&staged);
                    return Err(failed("a place could not be put back"));
                }
                true
            }
            None => false,
        };
        swapped.push((target.clone(), aside, put));
    }
    // Check every place as it now is.
    for (place, snapshot) in backup.places.iter().zip(&snapshots) {
        let target = &place.place.path;
        let good = match snapshot {
            None => fs::symlink_metadata(target).is_err(),
            Some(snapshot) => snapshot.manifest.artifacts.iter().all(|artifact| {
                let path = if place.was_file {
                    Ok(target.clone())
                } else {
                    super::safe_join(target, &artifact.relative_path)
                };
                path.ok()
                    .and_then(|path| super::hash_and_metadata(&path).ok())
                    .is_some_and(|(_, digest, _)| digest == artifact.sha256)
            }),
        };
        if !good {
            roll_back(&swapped);
            clean_stages(&staged);
            return Err(failed(
                "a place did not match the backup after it was put back",
            ));
        }
    }
    // What was set aside is kept in `before` (verified): only now removed.
    for (_, aside, _) in &swapped {
        if let Some(aside) = aside {
            remove_any(aside);
        }
    }
    for (target, _, _) in &swapped {
        if let Some(parent) = target.parent() {
            let _ = super::sync_parent(parent);
        }
    }
    Ok(EmulatorRestore {
        before,
        restored_backup_id: backup.backup_id.clone(),
    })
}

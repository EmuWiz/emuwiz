//! Keeps Snes9x's saves out of the game's own folder (#367).
//!
//! Upstream snes9x-gtk and snes9x-qt put battery saves (`.srm`), save states,
//! cheats, patches and exports in the ROM's folder unless their config names
//! other folders (gtk `S9xGetDirectory` falls back to the ROM folder;
//! qt defaults every `*Location` to `ROMDirectory`). EmuWiz treats that folder
//! as read-only source data, so each launch gets:
//!
//! * a private `XDG_CONFIG_HOME` holding a copy of the user's own Snes9x
//!   config (controllers, display and sound stay as the user set them) whose
//!   `[Files]` section is replaced so every folder points at
//! * one persistent save folder per game under EmuWiz's data directory,
//!   named by a digest of the verified game key.
//!
//! A battery save already beside the ROM (from earlier launches) is copied in
//! once, so progress carries over; the original is never changed. Its
//! fingerprint is kept: when the file beside the ROM later changes (Snes9x
//! started on its own), [`outside_save_change`] reports it and the person
//! chooses - [`use_outside_save`] (EmuWiz's copy is backed up first) or
//! [`keep_emuwiz_save`]. Nothing is ever copied either way without that
//! choice. [`export_save`] gives a copy for standalone use.
//!
//! Settings changed during the game (controls, display, sound, shaders,
//! fullscreen) are kept: when Snes9x exits, every setting outside `[Files]`
//! that changed during the session is written into the person's own Snes9x
//! settings (backed up first). EmuWiz's folder settings are never written
//! there.
//!
//! The unix `snes9x` port already keeps everything under `$HOME/.snes9x`, so
//! it is launched exactly as before. A Qt copy in portable mode (its config
//! beside the program) ignores `XDG_CONFIG_HOME`; it is refused rather than
//! allowed to write beside the game.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::save_snapshots::history::default_closure_observer;
use crate::save_snapshots::tree_restore::safety::QuiescenceProvider;

/// The largest user config copied (a real one is a few KiB).
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The largest battery save copied in (SNES SRAM is at most 128 KiB).
const MAX_SRAM_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snes9xPort {
    Gtk,
    Qt,
    /// The command-line unix port: saves under `$HOME/.snes9x` already.
    Unix,
}

impl Snes9xPort {
    /// The port, from the executable's file name as discovery accepts it.
    pub fn of(executable: &Path) -> Self {
        match executable.file_name().and_then(|name| name.to_str()) {
            Some("snes9x-gtk") => Self::Gtk,
            Some("snes9x-qt") => Self::Qt,
            _ => Self::Unix,
        }
    }

    fn config_file_name(self) -> Option<&'static str> {
        match self {
            Self::Gtk => Some("snes9x.conf"),
            Self::Qt => Some("snes9x-qt.conf"),
            Self::Unix => None,
        }
    }
}

/// What a launch adds: the child's environment and the game's save folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snes9xSaves {
    pub environment: Vec<(OsString, OsString)>,
    pub save_dir: PathBuf,
    /// Applied when Snes9x exits.
    pub settings: SettingsWriteBack,
}

/// Carries settings changed during a session back to the person's own file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsWriteBack {
    /// The private copy Snes9x read and writes back on exit.
    pub private: PathBuf,
    /// The person's own settings file (empty when there is no home).
    pub user: PathBuf,
    /// The private copy as EmuWiz wrote it.
    pub launched: String,
    /// Where the person's file is copied before it is changed.
    pub backups: PathBuf,
}

/// Where things are read from and written to; `from_environment` in real
/// launches, explicit folders in tests.
#[derive(Debug, Clone)]
pub struct Snes9xSaveRoots {
    /// EmuWiz's data directory.
    pub data_dir: PathBuf,
    /// The user's own config home (`$XDG_CONFIG_HOME` or `~/.config`).
    pub user_config_home: Option<PathBuf>,
    /// EmuWiz's backup settings (how many save-choice backups are kept).
    pub backup_settings: PathBuf,
    /// The user's home (the unix port keeps `~/.snes9x`).
    pub home: Option<PathBuf>,
}

impl Snes9xSaveRoots {
    pub fn from_environment() -> Result<Self, String> {
        let data_dir = crate::app_dirs::data_dir()
            .map_err(|error| format!("EmuWiz's data folder is unavailable: {error}"))?;
        let user_config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        Ok(Self {
            data_dir,
            user_config_home,
            backup_settings: crate::save_snapshots::destination::settings_path()?,
            home,
        })
    }
}

/// The person's settings file for this Snes9x when it is a link (a dotfile
/// manager's, say). EmuWiz never replaces a link, so settings changed while
/// playing are kept in EmuWiz's data folder instead; Play says so first.
pub fn linked_settings_file(executable: &Path, roots: &Snes9xSaveRoots) -> Option<PathBuf> {
    let name = Snes9xPort::of(executable).config_file_name()?;
    user_config_file(roots, name)
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()))
}

/// Whether EmuWiz gives this Snes9x a private save folder (gtk and qt). The
/// unix port keeps its own saves under `$HOME/.snes9x`, so nothing beside the
/// game is offered for import or blocks its launch.
pub fn keeps_private_saves(executable: &Path) -> bool {
    Snes9xPort::of(executable).config_file_name().is_some()
}

/// Prepares the private config and save folder for one launch. `None` for
/// the unix port, which needs nothing.
pub fn prepare_snes9x_saves(
    executable: &Path,
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Result<Option<Snes9xSaves>, String> {
    let port = Snes9xPort::of(executable);
    let Some(config_name) = port.config_file_name() else {
        return Ok(None);
    };
    if port == Snes9xPort::Qt
        && executable
            .parent()
            .is_some_and(|dir| dir.join(config_name).exists())
    {
        return Err(
            "This Snes9x keeps its settings beside the program, so EmuWiz cannot keep its saves \
             out of your game folder. Nothing was started."
                .into(),
        );
    }
    let digest = hex(&Sha256::digest(game_key.as_bytes()));
    let save_dir = save_folder(game_key, roots);
    let config_home = roots.data_dir.join("snes9x-config").join(&digest);
    let config_dir = config_home.join("snes9x");
    for dir in [&save_dir, &config_dir] {
        private_dir(dir)?;
    }
    let folder = config_value(&save_dir)?;

    let user_file = user_config_file(roots, config_name);
    let user_config = match &user_file {
        Some(path) => read_user_config(path)?,
        None => String::new(),
    };
    let config = with_files_section(&user_config, port, &folder);
    let private = config_dir.join(config_name);
    write_private(&private, config.as_bytes())?;
    seed_battery_save(rom, roots, &save_dir)?;

    Ok(Some(Snes9xSaves {
        environment: vec![("XDG_CONFIG_HOME".into(), config_home.into_os_string())],
        save_dir,
        settings: SettingsWriteBack {
            private,
            user: user_file.unwrap_or_default(),
            launched: config,
            backups: roots.data_dir.join("snes9x-settings-backups"),
        },
    }))
}

/// A folder only the user can open. Symlinks are refused.
fn private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("Could not create {}: {error}", path.display()))?;
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a plain folder.", path.display()));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("Could not protect {}: {error}", path.display()))
}

/// The save folder as a config value: refused if it holds a character either
/// config reader would split, unquote or treat as a comment.
fn config_value(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid text.", path.display()))?;
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\\' | '#' | ';' | ','))
    {
        return Err(format!(
            "EmuWiz's save folder {text} has a character Snes9x's settings cannot hold. Nothing \
             was started."
        ));
    }
    Ok(text.to_string())
}

/// The user's own config, or nothing when there is none. Never follows a
/// symlink to something that is not a small regular file.
fn read_user_config(path: &Path) -> Result<String, String> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{} is not a Snes9x settings file EmuWiz can copy. Nothing was started.",
            path.display()
        ));
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONFIG_BYTES).read_to_string(&mut text))
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    Ok(text)
}

/// The user's config with its `[Files]` section replaced by one that sends
/// every folder to `folder`.
pub(crate) fn with_files_section(user: &str, port: Snes9xPort, folder: &str) -> String {
    let mut out = String::new();
    let mut in_files = false;
    for line in user.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_files = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("Files");
        }
        if !in_files {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n[Files]\n");
    let keys: &[&str] = match port {
        Snes9xPort::Gtk => &[
            "SRAMDirectory",
            "SaveStateDirectory",
            "CheatDirectory",
            "PatchDirectory",
            "ExportDirectory",
        ],
        Snes9xPort::Qt => {
            for kind in ["SRAM", "State", "Cheat", "Patch", "Export"] {
                out.push_str(&format!("{kind}Location=Custom\n"));
            }
            &[
                "SRAMFolder",
                "StateFolder",
                "CheatFolder",
                "PatchFolder",
                "ExportFolder",
            ]
        }
        Snes9xPort::Unix => &[],
    };
    for key in keys {
        out.push_str(&format!("{key}=\"{folder}\"\n"));
    }
    out
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return Err(format!("{} is not a plain file.", path.display()));
    }
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

/// The battery save and its real-time-clock sidecar travel together.
const BATTERY_FILES: [&str; 2] = ["srm", "rtc"];

/// Which of the person's own Snes9x folders a save lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Battery,
    State,
}

/// A `[Files]` value from a Snes9x settings file, quotes removed; the last
/// one wins, as when Snes9x reads it.
fn files_value(text: &str, wanted: &str) -> Option<String> {
    let mut in_files = false;
    let mut found = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_files = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("Files");
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=')
            && in_files
            && key.trim().eq_ignore_ascii_case(wanted)
        {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            found = Some(value.to_string());
        }
    }
    found
}

/// Where the person's own Snes9x keeps this game's saves of `kind`: the
/// game's folder (Snes9x's default, and where older saves may be), then each
/// absolute folder their GTK (`snes9x.conf`: `SRAMDirectory`,
/// `SaveStateDirectory`) or Qt (`snes9x-qt.conf`: `SRAMLocation`/`SRAMFolder`,
/// `StateLocation`/`StateFolder`) settings name. Only reads.
fn own_folders(rom: &Path, roots: &Snes9xSaveRoots, kind: SaveKind) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = rom.parent().map(Path::to_path_buf).into_iter().collect();
    let Some(home) = &roots.user_config_home else {
        return folders;
    };
    let config_dir = home.join("snes9x");
    let private = roots.data_dir.join("snes9x-saves");
    let mut add = |folder: PathBuf| {
        if folder.is_absolute() && !folder.starts_with(&private) && !folders.contains(&folder) {
            folders.push(folder);
        }
    };
    if let Ok(text) = read_user_config(&config_dir.join("snes9x.conf")) {
        let key = match kind {
            SaveKind::Battery => "SRAMDirectory",
            SaveKind::State => "SaveStateDirectory",
        };
        if let Some(folder) = files_value(&text, key).filter(|f| !f.is_empty()) {
            add(PathBuf::from(folder));
        }
    }
    if let Ok(text) = read_user_config(&config_dir.join("snes9x-qt.conf")) {
        let (location, folder, subfolder) = match kind {
            SaveKind::Battery => ("SRAMLocation", "SRAMFolder", "sram"),
            SaveKind::State => ("StateLocation", "StateFolder", "state"),
        };
        match files_value(&text, location) {
            Some(value) if value.eq_ignore_ascii_case("ConfigDirectory") => {
                add(config_dir.join(subfolder));
            }
            Some(value) if value.eq_ignore_ascii_case("Custom") => {
                if let Some(folder) = files_value(&text, folder).filter(|f| !f.is_empty()) {
                    add(PathBuf::from(folder));
                }
            }
            _ => {}
        }
    }
    folders
}

fn kind_of(name: &OsStr) -> SaveKind {
    if Path::new(name)
        .extension()
        .is_some_and(|e| e == "srm" || e == "rtc")
    {
        SaveKind::Battery
    } else {
        SaveKind::State
    }
}

/// This game's `name` in each of the person's folders where it is a file.
fn candidates(rom: &Path, roots: &Snes9xSaveRoots, name: &OsStr) -> Vec<PathBuf> {
    own_folders(rom, roots, kind_of(name))
        .into_iter()
        .map(|folder| folder.join(name))
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
        .collect()
}

/// How a file of the person's is remembered: by name beside the game (as
/// before), by its full path anywhere else.
fn seen_key(rom: &Path, outside: &Path) -> String {
    if outside.parent() == rom.parent() {
        outside
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        outside.to_string_lossy().into_owned()
    }
}

/// A battery save's bytes and its clock's, if it has one.
type SaveWithClock = (Vec<u8>, Option<Vec<u8>>);

/// The one battery save of the person's to copy in on first use, when every
/// copy they have is the same, clock included (a missing `.rtc` differs from
/// a present one); `Err` when they differ (they are offered).
fn battery_source(rom: &Path, roots: &Snes9xSaveRoots) -> Result<Option<PathBuf>, ()> {
    let (Some(name), Some(clock)) = (named(rom, "srm"), named(rom, "rtc")) else {
        return Ok(None);
    };
    let mut first: Option<(PathBuf, SaveWithClock)> = None;
    for path in candidates(rom, roots, &name) {
        let Ok(bytes) = read_small(&path) else {
            continue;
        };
        let beside = path.with_file_name(&clock);
        let clock_bytes = match fs::symlink_metadata(&beside) {
            Ok(meta) if meta.is_file() => Some(read_small(&beside).map_err(|_| ())?),
            Ok(_) => return Err(()),
            Err(_) => None,
        };
        let pair = (bytes, clock_bytes);
        match &first {
            None => first = Some((path, pair)),
            Some((_, seen)) if *seen == pair => {}
            Some(_) => return Err(()),
        }
    }
    Ok(first.map(|(path, _)| path))
}

/// Copies the person's `<rom stem>.srm`, with the `<rom stem>.rtc` from the
/// same folder, into the save folder once, when the save folder has neither
/// yet, so a game's clock never pairs with another copy's battery save. The
/// person's folders are where their own Snes9x keeps saves (see
/// [`own_folders`]); differing copies are offered, never chosen. The
/// originals are only read.
fn seed_battery_save(rom: &Path, roots: &Snes9xSaveRoots, save_dir: &Path) -> Result<(), String> {
    if BATTERY_FILES
        .iter()
        .filter_map(|extension| named(rom, extension))
        .any(|name| fs::symlink_metadata(save_dir.join(name)).is_ok())
    {
        return Ok(());
    }
    let Ok(Some(source)) = battery_source(rom, roots) else {
        return Ok(());
    };
    for extension in BATTERY_FILES {
        let Some(name) = named(rom, extension) else {
            continue;
        };
        let from = source.with_file_name(&name);
        let Ok(meta) = fs::symlink_metadata(&from) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_SRAM_BYTES {
            continue;
        }
        let bytes = read_small(&from)?;
        write_private(&save_dir.join(&name), &bytes)?;
        remember(save_dir, &seen_key(rom, &from), &bytes)?;
        note_copied_from(save_dir, &bytes, &from);
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// This game's EmuWiz save folder (it may not exist yet).
pub fn save_folder(game_key: &str, roots: &Snes9xSaveRoots) -> PathBuf {
    roots
        .data_dir
        .join("snes9x-saves")
        .join(hex(&Sha256::digest(game_key.as_bytes())))
}

/// The profile id EmuWiz's own Snes9x saves are listed under.
pub const EMUWIZ_SNES9X_PROFILE: &str = "snes9x:emuwiz";

/// The Saves page's roots for EmuWiz's own Snes9x saves: one per game whose
/// folder exists, tied to that game's verified cartridge SHA-256 (the
/// `game_key`). A folder is named by the key's hash, so it is found only from
/// a verified key, never from a file or folder name.
pub fn state_roots(
    roots: &Snes9xSaveRoots,
    game_keys: impl IntoIterator<Item = String>,
) -> Vec<crate::persistent_state_inventory::PersistentStateRoot> {
    use crate::game_identity::{
        IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
    };
    use crate::persistent_state_inventory::{
        PersistentStateRoot, StateEmulator, StateInstallation,
    };
    let mut seen = std::collections::BTreeSet::new();
    game_keys
        .into_iter()
        .filter(|key| seen.insert(key.clone()))
        .filter_map(|key| {
            let folder = save_folder(&key, roots);
            let is_dir = fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir());
            is_dir.then(|| {
                let mut root =
                    PersistentStateRoot::configured(StateEmulator::Snes9x, &folder, None);
                root.installation = Some(StateInstallation {
                    installation_id: EMUWIZ_SNES9X_PROFILE.into(),
                    executable: None,
                    version: None,
                    profile: None,
                    firmware_context: None,
                    selected: true,
                });
                root.identity_evidence = vec![IdentityEvidence {
                    kind: IdentityKind::LooseRomSha256,
                    status: IdentityStatus::Verified,
                    value: Some(key),
                    confidence: IdentityConfidence::ExactBytes,
                    provenance: IdentityProvenance {
                        archive_path: folder.clone(),
                        member_path: None,
                        member_index: None,
                        method: "EmuWiz's Snes9x save folder for this confirmed game file".into(),
                    },
                    diagnostic: "folder named by the confirmed game file's SHA-256".into(),
                }];
                root
            })
        })
        .collect()
}

/// The snapshot location of one file in this game's EmuWiz save folder, as
/// the Saves page lists it: CHRONOS's guarded lookup over this game's root
/// (storage that is remote or not whole is refused before anything is read).
fn snapshot_location(
    game_key: &str,
    roots: &Snes9xSaveRoots,
    path: &Path,
    artifact_type: crate::save_snapshots::SaveArtifactType,
    guard: &crate::save_library::storage::Guard,
) -> Result<crate::save_snapshots::SaveLocation, String> {
    crate::save_library::pre_cheat::location_for_path_among(
        &state_roots(roots, [game_key.to_string()]),
        crate::persistent_state_inventory::StateEmulator::Snes9x,
        path,
        artifact_type,
        guard,
        &crate::sram_provenance::inventory_with_sram_origins,
    )
}

fn user_config_file(roots: &Snes9xSaveRoots, name: &str) -> Option<PathBuf> {
    roots
        .user_config_home
        .as_ref()
        .map(|home| home.join("snes9x").join(name))
}

/// A small regular file's bytes; symlinks and large files are refused.
fn read_small(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !meta.is_file() || meta.len() > MAX_SRAM_BYTES {
        return Err(format!("{} is not a save EmuWiz can copy.", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SRAM_BYTES).read_to_end(&mut bytes))
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    Ok(bytes)
}

/// Fingerprints of the saves beside the ROM that were copied in or
/// deliberately kept out, by file name.
const SEEN_RECORD: &str = "seen-beside-game.json";

fn seen(save_dir: &Path) -> std::collections::BTreeMap<String, String> {
    fs::read(save_dir.join(SEEN_RECORD))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn remember(save_dir: &Path, key: &str, bytes: &[u8]) -> Result<(), String> {
    remember_record(save_dir, key, hex(&Sha256::digest(bytes)))
}

/// What is remembered for a battery save's clock: its digest, or that the
/// save had none.
const NO_CLOCK: &str = "no clock";

fn clock_record(clock: Option<&[u8]>) -> String {
    clock.map_or_else(|| NO_CLOCK.to_string(), |bytes| hex(&Sha256::digest(bytes)))
}

/// The clock (`.rtc`) beside the battery save at `srm`, if it has one.
fn clock_beside(rom: &Path, srm: &Path) -> Result<(PathBuf, Option<Vec<u8>>), String> {
    let name = named(rom, "rtc").ok_or("This game has no save name.")?;
    let path = srm.with_file_name(name);
    let bytes = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Some(read_small(&path)?),
        Ok(_) => return Err(format!("{} is not a plain file.", path.display())),
        Err(_) => None,
    };
    Ok((path, bytes))
}

fn remember_record(save_dir: &Path, key: &str, value: String) -> Result<(), String> {
    let mut record = seen(save_dir);
    record.insert(key.to_string(), value);
    let text = serde_json::to_vec_pretty(&record)
        .map_err(|error| format!("Could not record the save: {error}"))?;
    replace_private(&save_dir.join(SEEN_RECORD), &text)
}

/// Where each copy EmuWiz made came from: the fingerprint of the bytes copied
/// and the date of the save they came from (`None` if it could not be read).
/// Keyed by fingerprint, so the date follows the bytes: an old copy put back
/// from the Saves page (a restore, Undo) still has its true date. A separate
/// record, so no file time is changed and nothing that looks at file times
/// (the keeper, snapshots, "asked again") is affected.
const COPIED_RECORD: &str = "copied-from-beside.json";

fn copied_from(save_dir: &Path) -> std::collections::BTreeMap<String, Option<i64>> {
    fs::read(save_dir.join(COPIED_RECORD))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Notes where a copy came from. Best effort: if it cannot be written the
/// date simply stays unknown, which shows no "newest" mark, never a wrong one.
fn note_copied_from(save_dir: &Path, bytes: &[u8], source: &Path) {
    let mut record = copied_from(save_dir);
    record
        .entry(hex(&Sha256::digest(bytes)))
        .or_insert_with(|| modified(source));
    if let Ok(text) = serde_json::to_vec_pretty(&record) {
        let _ = replace_private(&save_dir.join(COPIED_RECORD), &text);
    }
}

/// Whether a receipt's target is this save. The real places are compared (the
/// data folder or the home folder may be a link, and the receipt keeps the
/// path the snapshot was made under). If the two cannot both be resolved but
/// the file names are equal, it cannot be told, so it counts as the same.
fn same_save(receipt_target: &Path, inside: &Path) -> bool {
    if receipt_target == inside {
        return true;
    }
    match (fs::canonicalize(receipt_target), fs::canonicalize(inside)) {
        (Ok(theirs), Ok(ours)) => theirs == ours,
        _ => receipt_target.file_name() == inside.file_name(),
    }
}

/// Whether a restore (or its Undo) put exactly these bytes into this very
/// save: the restore receipts say so. Then the file's own time is the time of
/// that write, not of the progress. A snapshot of bytes already there changes
/// nothing about the file's time and does not count; only a write does. If a
/// receipt cannot be read it cannot be told, so this says yes (no date).
fn put_back_by_a_restore(roots: &Snes9xSaveRoots, inside: &Path, inside_sha: &str) -> bool {
    let Some(receipts) = restore_receipts(&roots.data_dir.join("restore-receipts")) else {
        return true;
    };
    receipts.iter().any(|receipt| {
        // The fingerprints first (memory only): the place is looked up only for
        // a receipt that names these very bytes, so a receipt of another save
        // (on a drive that may hang) is never touched.
        let wrote =
            |key: &str| receipt.get(key).and_then(serde_json::Value::as_str) == Some(inside_sha);
        let names_these_bytes = wrote("post_restore_actual_sha256")
            || wrote("post_restore_expected_sha256")
            || wrote("pre_restore_target_sha256");
        if !names_these_bytes {
            return false;
        }
        match receipt
            .pointer("/target_binding/target_path")
            .and_then(serde_json::Value::as_str)
        {
            Some(target) => same_save(Path::new(target), inside),
            // These bytes, and no way to tell which save: no date.
            None => true,
        }
    })
}

/// The date of the progress in EmuWiz's save (when it is certain) and whether
/// the save is a copy EmuWiz made. Only a write by the game counts by its own
/// file time; where who wrote the bytes cannot be told for certain, no date.
fn inside_progress(
    roots: &Snes9xSaveRoots,
    save_dir: &Path,
    inside: &Path,
    inside_sha: &str,
    own_time: Option<i64>,
) -> (Option<i64>, bool) {
    if let Some(from) = copied_from(save_dir).get(inside_sha) {
        return (*from, true);
    }
    // Copied in before the source date was recorded: still a copy, date unknown.
    if seen(save_dir).values().any(|digest| digest == inside_sha) {
        return (None, true);
    }
    // Put back by a restore (or its Undo): its file time is the restore's.
    if put_back_by_a_restore(roots, inside, inside_sha) {
        return (None, false);
    }
    // Written by the game since (or never copied): its own date is the progress.
    (own_time, false)
}

/// Writes through a temporary file and a rename, so a reader never sees half.
fn replace_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".emuwiz-new");
    let temporary = PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    write_private(&temporary, bytes)?;
    // The new bytes are on disk before the name moves, and the move itself is
    // on disk afterwards: a crash leaves the old save or the new, never a gap.
    fs::File::open(&temporary)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("Could not write {}: {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Could not replace {}: {error}", path.display()))?;
    if let Some(folder) = path.parent() {
        let _ = fs::File::open(folder).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

/// One of the person's saves and EmuWiz's copy of it.
struct Pair {
    name: OsString,
    outside: PathBuf,
    inside: PathBuf,
    save_dir: PathBuf,
}

/// A save of the person's that changed after EmuWiz copied it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideChange {
    /// The person's save.
    pub outside: PathBuf,
    /// EmuWiz's copy.
    pub inside: PathBuf,
    pub outside_modified_unix: Option<i64>,
    pub inside_modified_unix: Option<i64>,
}

fn modified(path: &Path) -> Option<i64> {
    let time = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// The first of the person's battery saves that differs both from what was
/// last copied in (or kept out) and from EmuWiz's copy. Only reads.
pub fn outside_save_change(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Option<OutsideChange> {
    beside_game_items(rom, game_key, roots)
        .into_iter()
        .find(|item| item.kind == BesideKind::BatterySave && item.replaces)
        .map(|item| OutsideChange {
            outside: item.outside,
            inside: item.inside,
            outside_modified_unix: item.outside_modified_unix,
            inside_modified_unix: item.inside_modified_unix,
        })
}

/// The person chose their battery save beside the game: EmuWiz's save and
/// clock are kept first, then replaced by theirs. Theirs is only read.
pub fn use_outside_save(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
) -> Result<PathBuf, String> {
    use_outside_save_with(rom, game_key, roots, &default_closure_observer())
}

fn use_outside_save_with(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    observer: &dyn QuiescenceProvider,
) -> Result<PathBuf, String> {
    let name = named(rom, "srm").ok_or("This game has no save name.")?;
    let outside = rom.parent().ok_or("This game has no folder.")?.join(&name);
    if fs::symlink_metadata(save_folder(game_key, roots).join(&name)).is_err() {
        return Err("EmuWiz has no save of this game to replace.".into());
    }
    use_beside_item_with(rom, game_key, roots, &outside, observer, None)?
        .ok_or_else(|| "EmuWiz's save was not kept first.".into())
}

/// The person chose EmuWiz's save: their battery save beside the game is not
/// asked about again until it changes again. Nothing is copied.
pub fn keep_emuwiz_save(rom: &Path, game_key: &str, roots: &Snes9xSaveRoots) -> Result<(), String> {
    let name = named(rom, "srm").ok_or("This game has no save name.")?;
    let outside = rom.parent().ok_or("This game has no folder.")?.join(&name);
    keep_emuwiz_item(rom, game_key, roots, &outside)
}

/// Largest Snes9x state read (they are a few hundred KiB).
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
/// The slots Snes9x's own menus and hotkeys use (`<stem>.000`-`.009`).
const STATE_SLOTS: std::ops::RangeInclusive<u16> = 0..=9;

/// What EmuWiz can say about a save state made outside it. Never Verified:
/// that needs a record of the run that made it (CHRONOS's state origin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateLevel {
    /// A Snes9x state; whether this Snes9x loads it is not proven.
    Unknown,
    /// Not a Snes9x state, so it is not imported.
    Incompatible(String),
}

/// `#!s9xsnp` at the start, plain or inside gzip (Snes9x compresses by
/// default). Only the first bytes are decompressed.
pub fn snes9x_state_level(bytes: &[u8]) -> StateLevel {
    const MAGIC: &[u8] = b"#!s9xsnp";
    let mut head = [0_u8; 8];
    let found = if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes)
            .read_exact(&mut head)
            .is_ok()
            && head == MAGIC
    } else {
        bytes.starts_with(MAGIC)
    };
    if found {
        StateLevel::Unknown
    } else {
        StateLevel::Incompatible("not a Snes9x save state".into())
    }
}

/// Whether `path` names a Snes9x state slot (`<stem>.000`-`.009`).
pub fn is_state_slot(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(|e| e.parse::<u16>().ok().filter(|_| e.len() == 3))
        .is_some_and(|slot| STATE_SLOTS.contains(&slot))
}

/// A restorable Snes9x state: a regular file (no link) within the size cap
/// with the Snes9x state header. Compatibility stays Unknown: the header
/// never proves this Snes9x loads it.
pub(crate) fn is_restorable_state(path: &Path) -> bool {
    read_capped(path, MAX_STATE_BYTES)
        .is_ok_and(|bytes| snes9x_state_level(&bytes) == StateLevel::Unknown)
}

/// A regular file's bytes, opened without following a link, up to `cap`.
fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !meta.is_file() || meta.len() > cap {
        return Err(format!("{} is not a save EmuWiz can copy.", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(cap)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    Ok(bytes)
}

/// What a save beside the game is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BesideKind {
    /// `<stem>.srm`, the game's own battery save.
    BatterySave,
    /// `<stem>.NNN`, a Snes9x state slot.
    State(u16),
}

/// A save beside the game that waits for the person: never copied in, or
/// changed since it was last copied in or kept out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BesideItem {
    pub name: String,
    pub kind: BesideKind,
    pub outside: PathBuf,
    pub inside: PathBuf,
    /// EmuWiz already has its own save of that name (a different one).
    pub replaces: bool,
    /// For a state: why it cannot be used, if it cannot.
    pub incompatible: Option<String>,
    pub outside_modified_unix: Option<i64>,
    pub inside_modified_unix: Option<i64>,
    /// The date of the PROGRESS in EmuWiz's save, when that is certain: for a
    /// copy EmuWiz made, the date of the save it came from (never the moment of
    /// copying); for a save the game wrote itself, its own date. `None` when
    /// it is not certain (a copy whose source date was not recorded).
    pub inside_progress_unix: Option<i64>,
    /// EmuWiz's save is still exactly a copy it made of one of the person's.
    pub inside_is_copy: bool,
    /// What was offered, as fingerprints: the person's save, EmuWiz's, and for
    /// a battery save the two clocks. An answer is only carried out while the
    /// files still match what the person was shown.
    pub outside_sha: String,
    pub inside_sha: Option<String>,
    pub outside_clock: Option<String>,
    pub inside_clock: Option<String>,
}

/// The text of an answer that no longer matches the files.
const CHANGED_SINCE_ASKED: &str =
    "This save changed since you were asked. Nothing was changed. The save as it is now is shown.";

/// The person's clock and EmuWiz's clock bytes, where each exists.
type OfferedClocks<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

/// Refuses unless the files are exactly what `item` showed.
fn still_as_offered(
    item: &BesideItem,
    outside: &[u8],
    inside: Option<&[u8]>,
    clocks: Option<OfferedClocks<'_>>,
) -> Result<(), String> {
    let digest = |bytes: &[u8]| hex(&Sha256::digest(bytes));
    let same_clocks = match &clocks {
        Some((theirs, ours)) => {
            item.outside_clock.as_deref() == Some(clock_record(*theirs).as_str())
                && item.inside_clock.as_deref() == Some(clock_record(*ours).as_str())
        }
        None => item.outside_clock.is_none(),
    };
    if digest(outside) == item.outside_sha && inside.map(digest) == item.inside_sha && same_clocks {
        Ok(())
    } else {
        Err(CHANGED_SINCE_ASKED.into())
    }
}

/// Files beside the game that are only reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BesideNotes {
    /// `<stem>.undo`: Snes9x's copy of a state before it was loaded.
    pub undo: Option<PathBuf>,
    /// `<stem>.cht`: Snes9x's own cheats, not loaded when EmuWiz starts it.
    pub cheats: Option<PathBuf>,
}

fn named(rom: &Path, extension: &str) -> Option<OsString> {
    let mut name = rom.file_stem()?.to_os_string();
    name.push(".");
    name.push(extension);
    Some(name)
}

/// The person's file at `outside` and EmuWiz's copy, when `outside` is one
/// of this game's Snes9x saves (`.srm` or a `.000`-`.009` slot) in one of the
/// person's own Snes9x folders.
fn checked_pair(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    outside: &Path,
) -> Result<Pair, String> {
    let name = outside
        .file_name()
        .ok_or("That is not one of this game's Snes9x saves.")?;
    let allowed = std::iter::once(named(rom, "srm"))
        .chain(STATE_SLOTS.map(|slot| named(rom, &format!("{slot:03}"))))
        .flatten()
        .any(|candidate| candidate == name);
    let folder = outside.parent().map(Path::to_path_buf);
    if !allowed
        || !folder.is_some_and(|folder| own_folders(rom, roots, kind_of(name)).contains(&folder))
    {
        return Err(format!(
            "{} is not one of this game's Snes9x saves.",
            outside.display()
        ));
    }
    let save_dir = save_folder(game_key, roots);
    Ok(Pair {
        outside: outside.to_path_buf(),
        inside: save_dir.join(name),
        name: name.to_os_string(),
        save_dir,
    })
}

/// The person's saves waiting for a choice, battery save first, then state
/// slots in order, from every folder their own Snes9x keeps saves in (see
/// [`own_folders`]). A battery save EmuWiz does not have yet is copied in at
/// launch instead, unless the person has differing copies: those are all
/// offered. Only reads, a fixed set of names; no listing.
pub fn beside_game_items(rom: &Path, game_key: &str, roots: &Snes9xSaveRoots) -> Vec<BesideItem> {
    let save_dir = save_folder(game_key, roots);
    let known = seen(&save_dir);
    let battery_offered =
        fs::symlink_metadata(save_dir.join(named(rom, "rtc").unwrap_or_default())).is_ok()
            || battery_source(rom, roots).is_err();
    let names = std::iter::once(named(rom, "srm").map(|name| (name, None)))
        .chain(
            STATE_SLOTS
                .map(|slot| named(rom, &format!("{slot:03}")).map(|name| (name, Some(slot)))),
        )
        .flatten();
    let mut items = Vec::new();
    for (name, slot) in names {
        let inside_path = save_dir.join(&name);
        let inside = read_capped(&inside_path, MAX_STATE_BYTES).ok();
        if slot.is_none() && inside.is_none() && !battery_offered {
            continue;
        }
        for outside_path in candidates(rom, roots, &name) {
            let Ok(outside) = read_capped(&outside_path, MAX_STATE_BYTES) else {
                continue;
            };
            let digest = hex(&Sha256::digest(&outside));
            // A battery save is the same only when its clock is too: a
            // changed, added or removed `.rtc` is a new choice.
            let (clock_known, clock_same, clocks) = if slot.is_none() {
                let Ok((clock_path, theirs)) = clock_beside(rom, &outside_path) else {
                    continue;
                };
                let ours = clock_beside(rom, &inside_path).ok().and_then(|(_, b)| b);
                let remembered = known
                    .get(&seen_key(rom, &clock_path))
                    .map_or(NO_CLOCK, String::as_str);
                (
                    remembered == clock_record(theirs.as_deref()),
                    ours == theirs,
                    Some((
                        clock_record(theirs.as_deref()),
                        clock_record(ours.as_deref()),
                    )),
                )
            } else {
                (true, true, None)
            };
            if (known.get(&seen_key(rom, &outside_path)) == Some(&digest) && clock_known)
                || (inside.as_deref() == Some(&outside[..]) && clock_same)
            {
                continue;
            }
            let inside_sha = inside.as_deref().map(|b| hex(&Sha256::digest(b)));
            let (inside_progress_unix, inside_is_copy) = match &inside_sha {
                Some(sha) => {
                    inside_progress(roots, &save_dir, &inside_path, sha, modified(&inside_path))
                }
                None => (None, false),
            };
            items.push(BesideItem {
                name: name.to_string_lossy().into_owned(),
                kind: slot.map_or(BesideKind::BatterySave, BesideKind::State),
                replaces: inside.is_some(),
                incompatible: match (slot, snes9x_state_level(&outside)) {
                    (Some(_), StateLevel::Incompatible(why)) => Some(why),
                    _ => None,
                },
                outside_modified_unix: modified(&outside_path),
                inside_modified_unix: inside.as_ref().and_then(|_| modified(&inside_path)),
                outside_sha: digest.clone(),
                inside_progress_unix,
                inside_is_copy,
                inside_sha,
                outside_clock: clocks.as_ref().map(|(theirs, _)| theirs.clone()),
                inside_clock: clocks.map(|(_, ours)| ours),
                outside: outside_path,
                inside: inside_path.clone(),
            });
        }
    }
    items
}

/// `.undo` and `.cht` beside the game, reported only.
pub fn beside_game_notes(rom: &Path) -> BesideNotes {
    let present = |extension: &str| {
        let path = rom.parent()?.join(named(rom, extension)?);
        fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file())
            .then_some(path)
    };
    BesideNotes {
        undo: present("undo"),
        cheats: present("cht"),
    }
}

/// Use the person's save at `outside` (as offered): copied in, slot number
/// kept. A battery save brings the clock (`.rtc`) from the same folder with
/// it. If EmuWiz had its own save or clock of that name, each is kept first
/// as a verified snapshot (restorable, with Undo, from the Saves page); the
/// battery save's or state's copy is returned. A clock EmuWiz had that the
/// person's folder lacks is kept, then taken out, so it never pairs with the
/// wrong save. The person's files are only read.
pub fn use_beside_item(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    outside: &Path,
) -> Result<Option<PathBuf>, String> {
    use_beside_item_with(
        rom,
        game_key,
        roots,
        outside,
        &default_closure_observer(),
        None,
    )
}

/// [`use_beside_item`] for the item the person was shown: refused, with
/// nothing changed, if either save or a clock is no longer what was offered.
pub fn use_offered_item(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    item: &BesideItem,
) -> Result<Option<PathBuf>, String> {
    use_beside_item_with(
        rom,
        game_key,
        roots,
        &item.outside,
        &default_closure_observer(),
        Some(item),
    )
}

fn use_beside_item_with(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    outside: &Path,
    observer: &dyn QuiescenceProvider,
    offered: Option<&BesideItem>,
) -> Result<Option<PathBuf>, String> {
    let pair = checked_pair(rom, game_key, roots, outside)?;
    let bytes = read_capped(&pair.outside, MAX_STATE_BYTES)?;
    let is_battery = kind_of(&pair.name) == SaveKind::Battery;
    if !is_battery && let StateLevel::Incompatible(why) = snes9x_state_level(&bytes) {
        return Err(format!(
            "{} was not imported: {why}.",
            pair.outside.display()
        ));
    }
    private_dir(&pair.save_dir)?;
    // Snes9x must be proved closed before anything is copied in, whether or
    // not EmuWiz has a save there yet (then the check is made on EmuWiz's
    // folder for this game, which exists), and again right before each file
    // is published.
    let closed = || -> Result<(), String> {
        use crate::save_snapshots::SaveQuiescenceRequirement;
        let target = if fs::symlink_metadata(&pair.inside).is_ok() {
            pair.inside.clone()
        } else {
            pair.save_dir.clone()
        };
        match crate::save_snapshots::history::restore_quiescence(
            crate::persistent_state_inventory::StateEmulator::Snes9x,
            &target,
            observer,
        ) {
            SaveQuiescenceRequirement::ConfirmedClosed => Ok(()),
            SaveQuiescenceRequirement::Unknown => {
                Err(crate::save_storage_guard::closure_unknown_words(
                    &target,
                    "Snes9x is running, or EmuWiz could not confirm it is closed, so nothing \
                      was copied in. Close Snes9x and try again.",
                ))
            }
            _ => Err(
                "Snes9x is running, or EmuWiz could not confirm it is closed, so nothing \
                      was copied in. Close Snes9x and try again."
                    .into(),
            ),
        }
    };
    closed()?;
    // The clock beside the person's save, and EmuWiz's clock.
    let clock = if is_battery {
        let (from, theirs) = clock_beside(rom, &pair.outside)?;
        let name = named(rom, "rtc").ok_or("This game has no save name.")?;
        Some((
            Pair {
                outside: from,
                inside: pair.save_dir.join(&name),
                name,
                save_dir: pair.save_dir.clone(),
            },
            theirs,
        ))
    } else {
        None
    };
    // What EmuWiz has now. Only a file that is not there counts as absent:
    // anything EmuWiz cannot read (a link, a folder, permissions, too large)
    // refuses the import before anything is written, so a save or clock is
    // never replaced or left behind unkept.
    let current = |path: &Path| -> Result<Option<Vec<u8>>, String> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(meta) if meta.is_file() => read_capped(path, MAX_STATE_BYTES).map(Some),
            _ => Err(format!(
                "EmuWiz could not read its own {}, so nothing was copied in.",
                path.display()
            )),
        }
    };
    let save_before = current(&pair.inside)?;
    let clock_before = match &clock {
        Some((clock, _)) => current(&clock.inside)?,
        None => None,
    };
    if let Some(item) = offered {
        still_as_offered(
            item,
            &bytes,
            save_before.as_deref(),
            clock
                .as_ref()
                .map(|(_, theirs)| (theirs.as_deref(), clock_before.as_deref())),
        )?;
    }
    // Everything EmuWiz is about to replace is kept first; nothing is written
    // unless every copy was made and verified.
    let mut made = Vec::new();
    if save_before.is_some() {
        made.push(keep_a_copy(&pair, game_key, roots, observer, None)?);
    }
    let kept = made.first().map(|snapshot| snapshot.storage_path.clone());
    if let (Some((clock, _)), Some(_)) = (&clock, &clock_before) {
        let with_save = made.first().cloned();
        made.push(keep_a_copy(
            clock,
            game_key,
            roots,
            observer,
            with_save.as_ref(),
        )?);
    }
    // Only once every copy of this choice is made: none of them is pruned.
    prune_save_choices(roots, &roots.data_dir.join("snapshots"), &made);
    publish(
        &pair.inside,
        save_before.as_deref(),
        Some(bytes.as_slice()),
        &closed,
    )?;
    if let Some((clock, theirs)) = &clock
        && (theirs.is_some() || clock_before.is_some())
    {
        publish(
            &clock.inside,
            clock_before.as_deref(),
            theirs.as_deref(),
            &closed,
        )
        .map_err(|why| format!("The save was copied in, but its clock was not: {why}"))?;
    }
    // The records come last: a save is only remembered as dealt with once
    // everything it brings is in place, so a failure never silences the question.
    remember(&pair.save_dir, &seen_key(rom, &pair.outside), &bytes)?;
    note_copied_from(&pair.save_dir, &bytes, &pair.outside);
    if let Some((clock, theirs)) = clock {
        remember_record(
            &clock.save_dir,
            &seen_key(rom, &clock.outside),
            clock_record(theirs.as_deref()),
        )?;
    }
    Ok(kept)
}

/// Puts `bytes` at `path` (or, for `None`, takes the file out) only while
/// Snes9x is still proved closed and `path` still holds exactly `before`. A
/// file that was not there is created without replacing anything
/// (`RENAME_NOREPLACE`), so one Snes9x wrote meanwhile is never lost.
fn publish(
    path: &Path,
    before: Option<&[u8]>,
    bytes: Option<&[u8]>,
    closed: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    closed()?;
    let changed = || {
        format!(
            "{} changed meanwhile, so it was left as it is.",
            path.display()
        )
    };
    match (before, bytes) {
        (None, Some(bytes)) => crate::atomic_text::create_new_private(path, bytes)
            .map_err(|error| format!("{} {error}", changed())),
        (Some(before), bytes) => {
            if read_capped(path, MAX_STATE_BYTES).ok().as_deref() != Some(before) {
                return Err(changed());
            }
            match bytes {
                Some(bytes) => replace_private(path, bytes),
                None => fs::remove_file(path)
                    .map_err(|error| format!("{} could not be taken out: {error}", path.display())),
            }
        }
        (None, None) => Ok(()),
    }
}

/// Keep EmuWiz's save (or, for a state EmuWiz does not have, leave it out):
/// the person's file at `outside` is not asked about again until it changes.
/// Nothing is copied.
pub fn keep_emuwiz_item(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    outside: &Path,
) -> Result<(), String> {
    keep_item(rom, game_key, roots, outside, None)
}

/// [`keep_emuwiz_item`] for the item the person was shown: refused, nothing
/// recorded, if either save or a clock is no longer what was offered (so a
/// newer save is never recorded as seen).
pub fn keep_offered_item(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    item: &BesideItem,
) -> Result<(), String> {
    keep_item(rom, game_key, roots, &item.outside, Some(item))
}

fn keep_item(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    outside: &Path,
    offered: Option<&BesideItem>,
) -> Result<(), String> {
    let pair = checked_pair(rom, game_key, roots, outside)?;
    let bytes = read_capped(&pair.outside, MAX_STATE_BYTES)?;
    private_dir(&pair.save_dir)?;
    if let Some(item) = offered {
        let current = |path: &Path| -> Result<Option<Vec<u8>>, String> {
            match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Ok(meta) if meta.is_file() => read_capped(path, MAX_STATE_BYTES).map(Some),
                _ => Err(CHANGED_SINCE_ASKED.to_string()),
            }
        };
        let inside = current(&pair.inside)?;
        let clocks = if kind_of(&pair.name) == SaveKind::Battery {
            let (_, theirs) = clock_beside(rom, &pair.outside)?;
            let ours = clock_beside(rom, &pair.inside).ok().and_then(|(_, b)| b);
            Some((theirs, ours))
        } else {
            None
        };
        still_as_offered(
            item,
            &bytes,
            inside.as_deref(),
            clocks.as_ref().map(|(t, o)| (t.as_deref(), o.as_deref())),
        )?;
    }
    if kind_of(&pair.name) == SaveKind::Battery {
        let (clock, theirs) = clock_beside(rom, &pair.outside)?;
        remember_record(
            &pair.save_dir,
            &seen_key(rom, &clock),
            clock_record(theirs.as_deref()),
        )?;
    }
    remember(&pair.save_dir, &seen_key(rom, &pair.outside), &bytes)
}

/// Folders a copy must never be written into: EmuWiz's Snes9x saves, the
/// game's own folder and every folder the person's Snes9x keeps saves in.
fn protected(rom: &Path, roots: &Snes9xSaveRoots) -> Vec<PathBuf> {
    let mut folders = vec![roots.data_dir.join("snes9x-saves")];
    for kind in [SaveKind::Battery, SaveKind::State] {
        for folder in own_folders(rom, roots, kind) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

/// Snapshot ids of saves kept by a save choice.
pub const SAVE_CHOICE_SNAPSHOT_PREFIX: &str = "save-choice-";

/// Ends the snapshot id of a clock kept with its battery save.
const CLOCK_SUFFIX: &str = "-clock";

/// The restore point a save-choice snapshot belongs to: a battery save and the
/// clock kept with it are one.
fn restore_point(snapshot_id: &str) -> &str {
    snapshot_id
        .strip_suffix(CLOCK_SUFFIX)
        .unwrap_or(snapshot_id)
}

/// Removes the oldest save-choice restore points of `made`'s game beyond the
/// number the person chose in the backup settings (10 unless changed;
/// unlimited keeps them all). A restore point is a battery save with its
/// clock, or a state slot, and is kept or removed whole. Never removed: the
/// restore point of `made` (the current choice), and any restore point with a
/// snapshot the person asked to keep, a damaged one, or one any restore
/// receipt names (as what was restored or as what its Undo needs). Nothing
/// is removed when the settings or a receipt cannot be read, or while a kept
/// save of this game cannot be listed: a snapshot whose manifest is
/// unreadable is left out of the listing, so its asked-for marker, its
/// receipts and the restore point it belongs to are unknown, and the readable
/// half of that restore point must not be removed without it. An unreadable
/// kept save in another game's folder pauses nothing here; one that cannot be
/// tied to a game folder pauses every game. Whoever is paused is told once
/// ([`take_retention_notices`]); nothing unreadable is deleted or repaired.
fn prune_save_choices(
    roots: &Snes9xSaveRoots,
    root: &Path,
    made: &[crate::save_snapshots::SaveSnapshot],
) -> usize {
    match try_prune_save_choices(roots, root, made) {
        Ok(removed) => removed,
        Err(paused) => {
            log::warn!("{}", paused.notice());
            if let Some(notice) = paused.new_notice(roots)
                && let Ok(mut notices) = RETENTION_PAUSED.lock()
            {
                notices.push(notice);
            }
            0
        }
    }
}

/// Why older save-choice restore points were not cleared.
#[derive(Debug, PartialEq, Eq)]
struct RetentionPaused {
    /// The game's folder of kept saves; `None` when every game is paused.
    game: Option<PathBuf>,
    /// What the listing said about each part it could not read.
    unreadable: Vec<String>,
}

/// Where EmuWiz remembers which pauses it has already told the person about.
const RETENTION_PAUSED_DIR: &str = "save-choice-retention-paused";
const WHOLE_LIBRARY_PAUSE: &str = "every-game.all";

impl RetentionPaused {
    fn notice(&self) -> String {
        let shown = self
            .unreadable
            .iter()
            .take(3)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("; ");
        let more = match self.unreadable.len().saturating_sub(3) {
            0 => String::new(),
            more => format!("; and {more} more"),
        };
        let (whose, others) = match &self.game {
            Some(game) => (
                format!(
                    "for the game whose kept saves are in {}, because a kept save there could \
                     not be read",
                    game.display()
                ),
                " Other games are cleared as usual.",
            ),
            None => (
                "for every game, because part of the kept saves could not be read and EmuWiz \
                 cannot tell which game it belongs to"
                    .to_owned(),
                "",
            ),
        };
        format!(
            "EmuWiz has stopped clearing older Snes9x restore points {whose}: {shown}{more}. \
             Nothing was deleted, and what could not be read was left exactly as it is.{others} \
             Clearing starts again by itself once it can be read or is no longer there."
        )
    }

    fn record(&self, roots: &Snes9xSaveRoots) -> PathBuf {
        let name = match self.game.as_deref().and_then(Path::file_name) {
            Some(game) => format!("{}.game", game.to_string_lossy()),
            None => WHOLE_LIBRARY_PAUSE.to_owned(),
        };
        roots.data_dir.join(RETENTION_PAUSED_DIR).join(name)
    }

    /// The notice, unless the person was already told about exactly this
    /// pause. If that cannot be remembered, they are told again.
    fn new_notice(&self, roots: &Snes9xSaveRoots) -> Option<String> {
        let notice = self.notice();
        let record = self.record(roots);
        if fs::read(&record).is_ok_and(|told| told == notice.as_bytes()) {
            return None;
        }
        if let Some(folder) = record.parent() {
            let _ = fs::create_dir_all(folder);
        }
        if let Err(error) = write_private(&record, notice.as_bytes()) {
            log::warn!("A paused-clearing notice may be shown again: {error}");
        }
        Some(notice)
    }
}

/// Clearing worked for `game`: a later pause is told afresh.
fn retention_resumed(roots: &Snes9xSaveRoots, game: &Path) {
    for resumed in [
        RetentionPaused {
            game: Some(game.to_path_buf()),
            unreadable: Vec::new(),
        },
        RetentionPaused {
            game: None,
            unreadable: Vec::new(),
        },
    ] {
        let record = resumed.record(roots);
        if fs::symlink_metadata(&record).is_ok_and(|meta| meta.is_file()) {
            let _ = fs::remove_file(record);
        }
    }
}

/// Pauses in clearing older restore points that the person has not been told
/// about yet. Blue collects these and shows each in Activity.
static RETENTION_PAUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Takes every paused-clearing notice recorded since the last call.
pub fn take_retention_notices() -> Vec<String> {
    RETENTION_PAUSED
        .lock()
        .map(|mut notices| std::mem::take(&mut *notices))
        .unwrap_or_default()
}

/// [`prune_save_choices`], saying why when nothing was removed because the
/// listing was incomplete.
fn try_prune_save_choices(
    roots: &Snes9xSaveRoots,
    root: &Path,
    made: &[crate::save_snapshots::SaveSnapshot],
) -> Result<usize, RetentionPaused> {
    use crate::save_snapshots::SaveSnapshot;
    use crate::save_snapshots::history::{MAX_LISTED_SNAPSHOTS, list_snapshots};
    use std::collections::{BTreeMap, BTreeSet};
    let settings = crate::save_snapshots::destination::load(&roots.backup_settings);
    let Ok(Some(keep)) = settings.map(|settings| settings.save_choice_keep) else {
        return Ok(0);
    };
    let Some(in_receipts) = named_by_restore_receipts(&roots.data_dir.join("restore-receipts"))
    else {
        return Ok(0);
    };
    let Some(newest) = made.last() else {
        return Ok(0);
    };
    let listing = list_snapshots(root);
    // Every kept save of a game is made in one folder directly under `root`,
    // named from the game's identity; this choice's own copies say which.
    let game_dir = newest
        .storage_path
        .parent()
        .filter(|game| game.parent() == Some(root))
        .filter(|game| made.iter().all(|s| s.storage_path.parent() == Some(game)));
    let all_placed = listing.unreadable.len() == listing.warnings.len()
        && listing.unreadable.iter().all(|path| {
            path.strip_prefix(root)
                .is_ok_and(|rest| rest.iter().count() >= 1)
        });
    if !listing.warnings.is_empty() {
        let Some(game_dir) = game_dir.filter(|_| all_placed) else {
            return Err(RetentionPaused {
                game: None,
                unreadable: listing.warnings,
            });
        };
        let here: Vec<String> = listing
            .unreadable
            .iter()
            .zip(&listing.warnings)
            .filter(|(path, _)| path.starts_with(game_dir))
            .map(|(_, warning)| warning.clone())
            .collect();
        if !here.is_empty() {
            return Err(RetentionPaused {
                game: Some(game_dir.to_path_buf()),
                unreadable: here,
            });
        }
    }
    if let Some(game_dir) = game_dir {
        retention_resumed(roots, game_dir);
    }
    let listing = listing.snapshots;
    if listing.len() >= MAX_LISTED_SNAPSHOTS || newest.manifest.game_identity.is_none() {
        return Ok(0);
    }
    let this_choice: BTreeSet<String> = made
        .iter()
        .map(|s| restore_point(&s.manifest.snapshot_id).to_owned())
        .collect();
    let mut points: BTreeMap<String, Vec<SaveSnapshot>> = BTreeMap::new();
    for snapshot in listing {
        if snapshot
            .manifest
            .snapshot_id
            .starts_with(SAVE_CHOICE_SNAPSHOT_PREFIX)
            && snapshot.manifest.emulator == newest.manifest.emulator
            && snapshot.manifest.game_identity == newest.manifest.game_identity
        {
            let point = restore_point(&snapshot.manifest.snapshot_id).to_owned();
            points.entry(point).or_default().push(snapshot);
        }
    }
    let removable = |point: &str, snapshots: &[SaveSnapshot]| {
        !this_choice.contains(point)
            && snapshots.iter().all(|s| {
                !in_receipts.contains(&s.manifest.snapshot_id)
                    && crate::save_snapshots::destination::not_asked_for(s)
                    && crate::save_snapshots::verify_snapshot(s).is_ok()
            })
    };
    let mut older: Vec<(u64, String, Vec<SaveSnapshot>)> = points
        .into_iter()
        .filter(|(point, snapshots)| removable(point, snapshots))
        .map(|(point, snapshots)| {
            let when = snapshots
                .iter()
                .map(|s| s.manifest.snapshot_unix_seconds)
                .max()
                .unwrap_or_default();
            (when, point, snapshots)
        })
        .collect();
    // Newest first; the current choice's restore point is one of the number.
    older.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    let gone: Vec<SaveSnapshot> = older
        .into_iter()
        .skip(keep.saturating_sub(this_choice.len()))
        .flat_map(|(_, _, snapshots)| snapshots)
        .collect();
    Ok(crate::save_snapshots::destination::remove_oldest(
        root, gone, 0, None,
    ))
}

/// Every restore receipt in `receipts`, as written. `None` when the folder or
/// any receipt cannot be read, because then what they say cannot be told.
fn restore_receipts(receipts: &Path) -> Option<Vec<serde_json::Value>> {
    let entries = match fs::read_dir(receipts) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        entries => entries.ok()?,
    };
    let mut all = Vec::new();
    for entry in entries {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        all.push(serde_json::from_slice(&fs::read(&path).ok()?).ok()?);
    }
    Some(all)
}

/// Every snapshot id a restore receipt in `receipts` names: the one restored
/// and the backup its Undo needs. `None` when any receipt cannot be read.
fn named_by_restore_receipts(receipts: &Path) -> Option<std::collections::BTreeSet<String>> {
    let mut named = std::collections::BTreeSet::new();
    for receipt in restore_receipts(receipts)? {
        for key in ["snapshot_id", "backup_snapshot_id"] {
            if let Some(id) = receipt.get(key).and_then(serde_json::Value::as_str) {
                named.insert(id.to_owned());
            }
        }
    }
    Some(named)
}

/// Keeps EmuWiz's copy before it is replaced: a CHRONOS save snapshot, listed
/// on the game's Saves page where it can be restored (with Undo). It must be
/// made and verify, and Snes9x must be proved closed; otherwise nothing is
/// replaced. Returns the snapshot; pruning is the caller's, once per choice.
fn keep_a_copy(
    pair: &Pair,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    observer: &dyn QuiescenceProvider,
    with_save: Option<&crate::save_snapshots::SaveSnapshot>,
) -> Result<crate::save_snapshots::SaveSnapshot, String> {
    use crate::save_snapshots::{
        EmulatorUseStatus, SaveArtifactType, SaveSnapshotError, SaveSnapshotRequest,
    };
    let refused =
        |why: String| format!("EmuWiz's save was not kept first, so nothing was changed: {why}");
    // A battery save and its clock are both the cartridge's own save.
    let is_battery = kind_of(&pair.name) == SaveKind::Battery;
    let artifact_type = if is_battery {
        SaveArtifactType::Sram
    } else {
        SaveArtifactType::SaveState
    };
    let guard = crate::save_library::storage::Guard::default();
    let storage_root = roots.data_dir.join("snapshots");
    let location =
        snapshot_location(game_key, roots, &pair.inside, artifact_type, &guard).map_err(refused)?;
    guard
        .require_local_destination(&storage_root)
        .map_err(refused)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    // A second choice in the same second gets the next number (two digits,
    // so the order of the ids is the order they were made in). A clock kept
    // with its save shares the save's id: one restore point.
    let ids: Vec<String> = match with_save {
        Some(save) => vec![format!("{}{CLOCK_SUFFIX}", save.manifest.snapshot_id)],
        None => (0..100u32)
            .map(|n| format!("{SAVE_CHOICE_SNAPSHOT_PREFIX}{now}-{n:02}"))
            .collect(),
    };
    for id in ids {
        let request = SaveSnapshotRequest {
            location: location.clone(),
            game_identity: Some(format!("LooseRomSha256:{game_key}")),
            platform: Some("SNES".into()),
            storage_root: storage_root.clone(),
            available_space_bytes: None,
            snapshot_id: Some(id),
            now_unix_seconds: Some(now),
            // Decided by the observer, under a kernel lease where possible.
            emulator_use: EmulatorUseStatus::Unknown,
        };
        match crate::save_snapshots::history::create_snapshot_observed_within(
            crate::persistent_state_inventory::StateEmulator::Snes9x,
            request,
            observer,
            // The choice between two saves is carried out on the window's
            // own thread.
            &crate::memory_card_inventory::restore_guard::LeasePatience::brief(),
        ) {
            Ok(snapshot) => {
                crate::save_snapshots::verify_snapshot(&snapshot).map_err(|error| {
                    refused(format!("the new snapshot did not verify: {error}"))
                })?;
                return Ok(snapshot);
            }
            Err(SaveSnapshotError::InvalidPath { detail, .. })
                if detail == "snapshot id already exists" => {}
            Err(error) => return Err(refused(crate::save_library::pre_cheat::explain(&error))),
        }
    }
    Err(refused(
        "too many snapshots were made for this save in one second".into(),
    ))
}

/// EmuWiz's saves of this game (battery save and state slots) copied for
/// standalone Snes9x into a new folder inside `folder`, each under the exact
/// name Snes9x looks for. Nothing anywhere is overwritten; the new folder is
/// returned.
pub fn export_save(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folder: &Path,
) -> Result<PathBuf, String> {
    named(rom, "srm").ok_or("This game has no save name.")?;
    let save_dir = save_folder(game_key, roots);
    let names: Vec<OsString> = BATTERY_FILES
        .iter()
        .map(|extension| named(rom, extension))
        .chain(STATE_SLOTS.map(|slot| named(rom, &format!("{slot:03}"))))
        .flatten()
        .filter(|name| fs::symlink_metadata(save_dir.join(name)).is_ok_and(|meta| meta.is_file()))
        .collect();
    if names.is_empty() {
        return Err("EmuWiz has no save for this game yet.".into());
    }
    let protected = protected(rom, roots);
    if protected.iter().any(|root| {
        let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        resolve(folder).starts_with(resolve(root))
    }) {
        return Err("That folder is EmuWiz's own or the game's; choose another.".into());
    }
    fs::create_dir_all(folder)
        .map_err(|error| format!("Could not create {}: {error}", folder.display()))?;
    let stem = rom
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "game".into());
    let export =
        crate::save_library::preserve::unused(folder, &format!("{stem} (Snes9x saves)"), "");
    fs::create_dir(&export)
        .map_err(|error| format!("Could not create {}: {error}", export.display()))?;
    for name in names {
        crate::save_library::preserve::export_copy(
            &save_dir.join(&name),
            &export,
            &protected,
            &crate::save_library::storage::Guard::default(),
        )
        .map_err(|error| format!("The save was not exported: {error:?}"))?;
    }
    Ok(export)
}

/// The value of `key` in `[section]` of a settings text, unquoted.
fn setting(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current = trimmed[1..trimmed.len() - 1].trim().to_string();
            continue;
        }
        if !current.eq_ignore_ascii_case(section) {
            continue;
        }
        if let Some((name, value)) = trimmed.split_once('=')
            && name.trim().eq_ignore_ascii_case(key)
        {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            return Some(value.to_string());
        }
    }
    None
}

/// Where Snes9x started on its own reads this game's battery save and its
/// state slots, from the person's own settings (never EmuWiz's private
/// copy). Often the game's own folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneFolders {
    pub battery: PathBuf,
    pub states: PathBuf,
}

pub fn standalone_save_folders(
    executable: &Path,
    rom: &Path,
    roots: &Snes9xSaveRoots,
) -> Option<StandaloneFolders> {
    let game_folder = rom.parent()?.to_path_buf();
    let read = |path: &Path| read_user_config(path).unwrap_or_default();
    let nonempty = |value: Option<String>| value.filter(|v| !v.is_empty()).map(PathBuf::from);
    match Snes9xPort::of(executable) {
        Snes9xPort::Gtk => {
            let text = user_config_file(roots, "snes9x.conf")
                .map(|path| read(&path))
                .unwrap_or_default();
            Some(StandaloneFolders {
                battery: nonempty(setting(&text, "Files", "SRAMDirectory"))
                    .unwrap_or_else(|| game_folder.clone()),
                states: nonempty(setting(&text, "Files", "SaveStateDirectory"))
                    .unwrap_or(game_folder),
            })
        }
        Snes9xPort::Qt => {
            let portable = executable
                .parent()
                .map(|dir| dir.join("snes9x-qt.conf"))
                .filter(|path| path.exists());
            let file = portable.or_else(|| user_config_file(roots, "snes9x-qt.conf"))?;
            let config_folder = file.parent()?.to_path_buf();
            let text = read(&file);
            // qt EmuConfig / Snes9xController::doFolder.
            let folder =
                |kind: &str, sub: &str| match setting(&text, "Files", &format!("{kind}Location"))
                    .as_deref()
                {
                    Some("ConfigDirectory") => config_folder.join(sub),
                    Some("Custom") => nonempty(setting(&text, "Files", &format!("{kind}Folder")))
                        .unwrap_or_else(|| game_folder.clone()),
                    _ => game_folder.clone(),
                };
            Some(StandaloneFolders {
                battery: folder("SRAM", "sram"),
                states: folder("State", "state"),
            })
        }
        Snes9xPort::Unix => {
            let default = roots.home.as_ref()?.join(".snes9x");
            let base = nonempty(setting(
                &read(&default.join("snes9x.conf")),
                "Unix",
                "BaseDir",
            ))
            .unwrap_or(default);
            Some(StandaloneFolders {
                battery: base.join("sram"),
                states: base.join("savestate"),
            })
        }
    }
}

/// EmuWiz's saves of this game (battery save into `folders.battery`, state
/// slots into `folders.states`), each under the exact name Snes9x looks
/// for. Before anything is written every target is checked: if one already
/// exists and `replace` is false, nothing is written and the first is named
/// ([`ExportStopped::Exists`]). With `replace` each existing file is backed
/// up first. The game's own folder needs `allow_game_folder`.
///
/// [`ExportStopped::Exists`]: super::standalone_save_export::ExportStopped::Exists
pub fn export_saves_to(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folders: &StandaloneFolders,
    allow_game_folder: bool,
    replace: bool,
) -> Result<
    Vec<super::standalone_save_export::ExportDone>,
    super::standalone_save_export::ExportStopped,
> {
    export_saves_to_with(
        rom,
        game_key,
        roots,
        folders,
        allow_game_folder,
        replace,
        &default_closure_observer(),
    )
}

/// [`export_saves_to`] that can be stopped between files: `cancelled` is asked
/// before each one. For a worker thread; see [`export_saves_to_cancellable`].
pub fn export_saves_to_stoppable(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folders: &StandaloneFolders,
    allow_game_folder: bool,
    replace: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<
    Vec<super::standalone_save_export::ExportDone>,
    super::standalone_save_export::ExportStopped,
> {
    export_saves_to_cancellable(
        rom,
        game_key,
        roots,
        folders,
        allow_game_folder,
        replace,
        &default_closure_observer(),
        cancelled,
    )
}

/// Snes9x proved closed for a file about to be replaced, held (CHRONOS's
/// kernel lease and process scan) until the replacement is done.
struct Snes9xClosed<'o> {
    observer: &'o dyn QuiescenceProvider,
}

impl super::standalone_save_export::ReplaceGuard for Snes9xClosed<'_> {
    fn hold<'t>(
        &'t self,
        target: &'t Path,
    ) -> Result<Box<dyn super::standalone_save_export::HeldWindow + 't>, String> {
        let held = crate::save_snapshots::single_file_guard::HeldClosure::open(
            crate::persistent_state_inventory::StateEmulator::Snes9x,
            target,
            self.observer,
        );
        if held.proved_closed() {
            Ok(Box::new(held))
        } else {
            Err("Snes9x is running, or EmuWiz could not confirm it is closed.".into())
        }
    }
}

impl super::standalone_save_export::HeldWindow
    for crate::save_snapshots::single_file_guard::HeldClosure<'_>
{
    fn still_closed(&self) -> bool {
        crate::save_snapshots::single_file_guard::HeldClosure::still_closed(self)
    }
}

/// [`export_saves_to`], with Snes9x proved closed by `observer` before a file
/// is replaced.
pub(crate) fn export_saves_to_with(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folders: &StandaloneFolders,
    allow_game_folder: bool,
    replace: bool,
    observer: &dyn QuiescenceProvider,
) -> Result<
    Vec<super::standalone_save_export::ExportDone>,
    super::standalone_save_export::ExportStopped,
> {
    export_saves_to_cancellable(
        rom,
        game_key,
        roots,
        folders,
        allow_game_folder,
        replace,
        observer,
        &|| false,
    )
}

/// [`export_saves_to_with`] that stops between two files once `cancelled`
/// says so. Each file is placed whole or not at all (written beside the
/// target, read back, then renamed), so a stop leaves every file either
/// complete or untouched, never half-written; the files done before the stop
/// stay, and the stop is reported as a refusal naming how many were done.
#[allow(clippy::too_many_arguments)]
pub(crate) fn export_saves_to_cancellable(
    rom: &Path,
    game_key: &str,
    roots: &Snes9xSaveRoots,
    folders: &StandaloneFolders,
    allow_game_folder: bool,
    replace: bool,
    observer: &dyn QuiescenceProvider,
    cancelled: &dyn Fn() -> bool,
) -> Result<
    Vec<super::standalone_save_export::ExportDone>,
    super::standalone_save_export::ExportStopped,
> {
    let closed = Snes9xClosed { observer };
    use super::standalone_save_export::{ExportStopped, SaveExport, export_save_to};
    let save_dir = save_folder(game_key, roots);
    let files: Vec<(OsString, &Path)> = BATTERY_FILES
        .iter()
        .map(|extension| named(rom, extension).map(|n| (n, &*folders.battery)))
        .chain(
            STATE_SLOTS
                .map(|slot| named(rom, &format!("{slot:03}")).map(|n| (n, &*folders.states))),
        )
        .flatten()
        .filter(|(name, _)| {
            fs::symlink_metadata(save_dir.join(name)).is_ok_and(|meta| meta.is_file())
        })
        .collect();
    if files.is_empty() {
        return Err(ExportStopped::Refused(
            "EmuWiz has no save for this game yet. Nothing was changed.".into(),
        ));
    }
    let protected = [roots.data_dir.join("snes9x-saves")];
    let backups = roots.data_dir.join("save-backups");
    let request = |name: &OsString, folder: &Path, replace: bool| {
        let source = save_dir.join(name);
        (source, folder.to_path_buf(), name.clone(), replace)
    };
    // Every target is checked before the first is written.
    let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    for (name, folder) in &files {
        if protected
            .iter()
            .any(|root| resolve(folder).starts_with(resolve(root)))
        {
            return Err(ExportStopped::Refused(
                "That folder is where EmuWiz keeps its own saves. Choose another folder.".into(),
            ));
        }
        let same_game_folder = rom
            .parent()
            .is_some_and(|game| resolve(game) == resolve(folder));
        if same_game_folder && !allow_game_folder {
            return Err(ExportStopped::GameFolder(folder.to_path_buf()));
        }
        let target = folder.join(name);
        if !replace && fs::symlink_metadata(&target).is_ok() {
            return Err(ExportStopped::Exists(target));
        }
    }
    let mut done = Vec::new();
    for (name, folder) in &files {
        if cancelled() {
            return Err(ExportStopped::Refused(format!(
                "Stopped as you asked: {} of {} files were exported, each one complete. Nothing was replaced without a backup.",
                done.len(),
                files.len()
            )));
        }
        let (source, folder, name, replace) = request(name, folder, replace);
        let one = export_save_to(&SaveExport {
            source: &source,
            folder: &folder,
            file_name: &name,
            game_folder: rom.parent(),
            allow_game_folder,
            protected: &protected,
            replace,
            backup_root: &backups,
            emulator: "Snes9x",
            closed: &closed,
        });
        match one {
            Ok(finished) => done.push(finished),
            // Files already exported stay (each is whole); say so instead of
            // claiming nothing was changed.
            Err(stopped) if !done.is_empty() => {
                let why = match stopped {
                    ExportStopped::Refused(why) => why,
                    other => other.to_string(),
                };
                return Err(ExportStopped::Refused(format!(
                    "{} {} of {} files were exported before this, each one complete.",
                    why.replace("Nothing was changed.", "").trim_end(),
                    done.len(),
                    files.len()
                )));
            }
            Err(stopped) => return Err(stopped),
        }
    }
    Ok(done)
}

/// `(section, key)` of a settings line, sections compared without case.
fn settings_lines(text: &str) -> Vec<(Option<(String, String)>, &str)> {
    let mut section = String::new();
    text.lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
                return (None, line);
            }
            if trimmed.starts_with('#') || trimmed.starts_with(';') {
                return (None, line);
            }
            match trimmed.split_once('=') {
                Some((key, _)) if !key.trim().is_empty() => {
                    (Some((section.clone(), key.trim().to_string())), line)
                }
                _ => (None, line),
            }
        })
        .collect()
}

fn section_name(text: &str, wanted: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let trimmed = line.trim();
        (trimmed.starts_with('[')
            && trimmed.ends_with(']')
            && trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case(wanted))
        .then(|| trimmed[1..trimmed.len() - 1].trim().to_string())
    })
}

/// `user` with every setting outside `[Files]` that differs between
/// `launched` and `exited` taken from `exited`. Settings nobody changed stay
/// exactly as in `user`. `None` when nothing changed.
pub(crate) fn merged_settings(user: &str, launched: &str, exited: &str) -> Option<String> {
    let before: std::collections::BTreeMap<_, _> = settings_lines(launched)
        .into_iter()
        .filter_map(|(key, line)| Some((key?, line.trim().to_string())))
        .collect();
    let mut changed: Vec<((String, String), String)> = Vec::new();
    for (key, line) in settings_lines(exited) {
        let Some(key) = key else { continue };
        if key.0 == "files" || before.get(&key) == Some(&line.trim().to_string()) {
            continue;
        }
        changed.retain(|(k, _)| k != &key);
        changed.push((key, line.trim().to_string()));
    }
    if changed.is_empty() {
        return None;
    }
    let mut pending = changed.clone();
    let mut out: Vec<String> = Vec::new();
    let mut section = String::new();
    let flush =
        |out: &mut Vec<String>, pending: &mut Vec<((String, String), String)>, section: &str| {
            let mut rest = Vec::new();
            for (key, line) in pending.drain(..) {
                if key.0 == section {
                    out.push(line);
                } else {
                    rest.push((key, line));
                }
            }
            *pending = rest;
        };
    for (key, line) in settings_lines(user) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            // New keys of the section just ended go at its end.
            while out.last().is_some_and(|l: &String| l.trim().is_empty()) {
                out.pop();
            }
            flush(&mut out, &mut pending, &section);
            if !out.is_empty() {
                out.push(String::new());
            }
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            out.push(line.to_string());
            continue;
        }
        match key.and_then(|key| changed.iter().find(|(k, _)| *k == key).cloned()) {
            Some((key, new)) => {
                out.push(new);
                pending.retain(|(k, _)| *k != key);
            }
            None => out.push(line.to_string()),
        }
    }
    flush(&mut out, &mut pending, &section);
    // Sections the person's file does not have yet.
    let mut sections: Vec<String> = Vec::new();
    for ((name, _), _) in &pending {
        if !sections.contains(name) {
            sections.push(name.clone());
        }
    }
    for name in sections {
        let header = section_name(exited, &name).unwrap_or(name.clone());
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(format!("[{header}]"));
        for (key, line) in &pending {
            if key.0 == name {
                out.push(line.clone());
            }
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    Some(text)
}

impl SettingsWriteBack {
    /// After Snes9x exits: keeps the settings changed during the session in
    /// the person's own file (copied first). Returns how many lines changed.
    pub fn apply(&self) -> Result<usize, String> {
        if self.user.as_os_str().is_empty() {
            return Ok(0);
        }
        let exited = read_user_config(&self.private)?;
        let user = read_user_config(&self.user)?;
        let Some(merged) = merged_settings(&user, &self.launched, &exited) else {
            return Ok(0);
        };
        let count = merged
            .lines()
            .zip(user.lines().chain(std::iter::repeat("")))
            .filter(|(a, b)| a != b)
            .count();
        let link = fs::symlink_metadata(&self.user).is_ok_and(|meta| meta.is_symlink());
        if link {
            // Replacing it would put a plain file where the person's link was
            // (a dotfile manager's, say). Keep the session's settings instead.
            private_dir(&self.backups)?;
            let name = self.user.file_name().unwrap_or_default().to_string_lossy();
            let kept = crate::save_library::preserve::unused(
                &self.backups,
                &format!("{}-{name}.session", unix_seconds()),
                "",
            );
            write_private(&kept, exited.as_bytes())?;
            return Err(format!(
                "{} is a link, so EmuWiz left it unchanged. The settings changed while \
                 playing are kept in {}.",
                self.user.display(),
                kept.display()
            ));
        }
        if fs::symlink_metadata(&self.user).is_ok() {
            private_dir(&self.backups)?;
            let seconds = unix_seconds();
            let name = self.user.file_name().unwrap_or_default().to_string_lossy();
            let backup = crate::save_library::preserve::unused(
                &self.backups,
                &format!("{seconds}-{name}"),
                "",
            );
            write_private(&backup, user.as_bytes())?;
        } else if let Some(parent) = self.user.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        replace_keeping_mode(&self.user, merged.as_bytes())?;
        Ok(count)
    }
}

/// Settings that could not go back to the person's own file when Snes9x
/// exited. The write-back runs in the exit watcher, so the GUI collects
/// these and shows each in Activity; they never stay only in a log.
static SETTINGS_NOT_KEPT: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Records why a session's settings were not written back.
pub fn report_settings_not_kept(reason: String) {
    log::warn!("Snes9x settings were not kept: {reason}");
    if let Ok(mut notices) = SETTINGS_NOT_KEPT.lock() {
        notices.push(reason);
    }
}

/// Takes every notice recorded since the last call.
pub fn take_settings_notices() -> Vec<String> {
    SETTINGS_NOT_KEPT
        .lock()
        .map(|mut notices| std::mem::take(&mut *notices))
        .unwrap_or_default()
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Replaces the person's own file in one step, keeping its permissions.
fn replace_keeping_mode(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    replace_private(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("Could not set {}: {error}", path.display()))
}

#[cfg(test)]
#[path = "snes9x_saves/tests.rs"]
mod tests;

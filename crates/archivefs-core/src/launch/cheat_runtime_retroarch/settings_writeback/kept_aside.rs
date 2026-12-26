//! Values from play that met a newer value in the person's RetroArch
//! settings (PANTHEON 2026-12-23, ORACLE): the newer value stayed, and the
//! one from play is kept here, one private file per launch (0600 in a 0700
//! folder in EmuWiz's data), for the person to choose:
//!
//! - "Use the values from <game>": those settings are written to their file
//!   (backup first, atomic, read back), only while no RetroArch is open on
//!   their own settings; Undo puts the file back as it was, only if it is
//!   still exactly what EmuWiz wrote;
//! - "Keep the current ones": nothing is written; the choice is recorded.
//!
//! Settings files can hold account details: only setting NAMES are ever
//! shown, logged or said; values stay in this file and the person's own.
//! Nothing here is ever deleted.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{SettingsWriteback, keep_backup, read_regular, replace, sha256, with_values};

/// The folder in EmuWiz's data the kept values go to.
pub const KEPT_DIR: &str = "retroarch-settings-kept";

/// Largest kept file read.
const MAX_KEPT_BYTES: u64 = 1024 * 1024;

/// One setting whose value from play met a newer one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptValue {
    pub key: String,
    pub value_from_game: String,
    pub value_at_launch: String,
}

/// What the person chose, with what Undo needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "choice")]
pub enum KeptChoice {
    /// The values from the game were written; `backup` is the file before,
    /// `written_sha256` (hex) the file as written.
    UsedTheGames {
        backup: PathBuf,
        written_sha256: String,
    },
    KeptTheCurrent,
}

/// One kept file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptRecord {
    pub game: String,
    /// The launch the values come from: one record per launch.
    #[serde(default)]
    pub launch: PathBuf,
    pub settings_file: PathBuf,
    pub created_unix: u64,
    pub keys: Vec<KeptValue>,
    #[serde(default)]
    pub choice: Option<KeptChoice>,
    /// When the choice was made (an older record has none).
    #[serde(default)]
    pub chosen_unix: Option<u64>,
}

/// What a surface shows: never a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptSummary {
    pub file: PathBuf,
    pub game: String,
    pub settings: Vec<String>,
    pub created_unix: u64,
    pub choice: Option<KeptChoice>,
    /// When the choice was made.
    pub chosen_unix: Option<u64>,
}

fn hex(bytes: &[u8]) -> String {
    sha256(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The kept folder, private, never a link.
fn private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let meta = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("the folder for kept settings is not a plain folder".into());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(|e| e.to_string())
}

/// Keeps `kept` for the person; returns the file. A launch's values are
/// kept once: asked again, its existing file is the answer.
pub(super) fn keep_aside(w: &SettingsWriteback, kept: Vec<KeptValue>) -> Result<PathBuf, String> {
    private_dir(&w.kept_dir)?;
    if let Some((file, mut record)) = list_records(&w.kept_dir)
        .into_iter()
        .find(|(_, record)| record.launch == w.launch_root && record.choice.is_none())
    {
        // Asked again for the same launch (an earlier write failed and
        // another setting changed meanwhile): the settings not kept yet are
        // added to the record, none is lost.
        let before = record.keys.len();
        for value in kept {
            if !record.keys.iter().any(|have| have.key == value.key) {
                record.keys.push(value);
            }
        }
        if record.keys.len() != before {
            save_record(&file, &record)?;
        }
        return Ok(file);
    }
    let record = KeptRecord {
        game: w.game.clone(),
        launch: w.launch_root.clone(),
        settings_file: w.real.clone(),
        created_unix: now_unix(),
        keys: kept,
        choice: None,
        chosen_unix: None,
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    let secs = record.created_unix;
    for n in 0..100u32 {
        let path = w.kept_dir.join(format!("kept-{secs}-{n}.json"));
        match write_new(&path, &bytes) {
            Ok(()) => return Ok(path),
            Err(_) if path.exists() => continue,
            Err(e) => return Err(e),
        }
    }
    Err("no free name for the kept settings".into())
}

fn read_record(file: &Path) -> Result<KeptRecord, String> {
    let meta = fs::symlink_metadata(file).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || meta.len() > MAX_KEPT_BYTES {
        return Err("the kept settings are not a plain file".into());
    }
    serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?)
        .map_err(|_| "the kept settings could not be read".to_string())
}

/// Replaces the record (new file beside it, then rename).
fn save_record(file: &Path, record: &KeptRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    replace(file, &bytes)?;
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())
}

fn list_records(dir: &Path) -> Vec<(PathBuf, KeptRecord)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("kept-") && n.ends_with(".json"))
        })
        .filter_map(|file| read_record(&file).ok().map(|record| (file, record)))
        .collect()
}

/// Every kept file in `dir`, oldest first, names only.
#[must_use]
pub fn list(dir: &Path) -> Vec<KeptSummary> {
    let mut out: Vec<KeptSummary> = list_records(dir)
        .into_iter()
        .map(|(file, record)| KeptSummary {
            game: record.game,
            settings: record.keys.into_iter().map(|k| k.key).collect(),
            created_unix: record.created_unix,
            choice: record.choice,
            chosen_unix: record.chosen_unix,
            file,
        })
        .collect();
    out.sort_by(|a, b| (a.created_unix, &a.file).cmp(&(b.created_unix, &b.file)));
    out
}

/// The settings-file lock for a kept record: its lock files are in EmuWiz's
/// data folder, the parent of the kept folder.
fn lock_for(kept_file: &Path, settings: &Path) -> Result<super::SettingsLock, String> {
    let data_dir = kept_file
        .parent()
        .and_then(Path::parent)
        .ok_or("EmuWiz's data folder could not be found")?;
    super::lock_settings_file(data_dir, settings)
}

/// "Use the values from <game>". `own_settings_free`: `Ok` only while no
/// RetroArch is open on the person's own settings.
pub fn use_the_games(
    file: &Path,
    backup_dir: &Path,
    own_settings_free: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let first = read_record(file)?;
    // The lock first, then the record is read again under it: another
    // window may have chosen while this one waited, and what this one backs
    // up must be the file as it is now.
    let _lock = lock_for(file, &first.settings_file)?;
    let mut record = read_record(file)?;
    if record.choice.is_some() {
        return Err("a choice was already made for these settings".into());
    }
    own_settings_free(&record.settings_file)?;
    let real_bytes = read_regular(&record.settings_file)?;
    let real = String::from_utf8(real_bytes.clone())
        .map_err(|_| "your settings file is not text".to_string())?;
    let keys: Vec<(String, String)> = record
        .keys
        .iter()
        .map(|k| (k.key.clone(), k.value_from_game.clone()))
        .collect();
    let text = with_values(&real, &keys);
    let backup = keep_backup(backup_dir, &real_bytes)?;
    if read_regular(&record.settings_file)? != real_bytes {
        return Err("your settings file changed just now; nothing was written, try again".into());
    }
    replace(&record.settings_file, text.as_bytes())?;
    if read_regular(&record.settings_file)? != text.as_bytes() {
        return Err(format!(
            "your settings file did not read back as written; the file as it was is kept at {}",
            backup.display()
        ));
    }
    record.chosen_unix = Some(now_unix());
    record.choice = Some(KeptChoice::UsedTheGames {
        backup,
        written_sha256: hex(text.as_bytes()),
    });
    save_record(file, &record)
}

/// "Keep the current ones": nothing is written.
pub fn keep_the_current(file: &Path) -> Result<(), String> {
    let first = read_record(file)?;
    let _lock = lock_for(file, &first.settings_file)?;
    let mut record = read_record(file)?;
    if record.choice.is_some() {
        return Err("a choice was already made for these settings".into());
    }
    record.chosen_unix = Some(now_unix());
    record.choice = Some(KeptChoice::KeptTheCurrent);
    save_record(file, &record)
}

/// Undoes the choice: after "Use the values", the file goes back as it was,
/// only if it is still exactly what EmuWiz wrote (and with a backup of it
/// as it is first); then the choice can be made again.
pub fn undo(
    file: &Path,
    backup_dir: &Path,
    own_settings_free: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let first = read_record(file)?;
    let _lock = lock_for(file, &first.settings_file)?;
    // Read again under the lock (another window may have undone it).
    let mut record = read_record(file)?;
    match record.choice.clone() {
        None => return Err("there is nothing to undo".into()),
        Some(KeptChoice::KeptTheCurrent) => {}
        Some(KeptChoice::UsedTheGames {
            backup,
            written_sha256,
        }) => {
            own_settings_free(&record.settings_file)?;
            let now = read_regular(&record.settings_file)?;
            if hex(&now) != written_sha256 {
                return Err(
                    "your settings file changed since then, so it was not put back; nothing was \
                     changed"
                        .into(),
                );
            }
            // The backup holds no sign-in: those lines come from the live file.
            let before = super::with_live_accounts(&read_regular(&backup)?, &now);
            keep_backup(backup_dir, &now)?;
            replace(&record.settings_file, &before)?;
            if read_regular(&record.settings_file)? != before {
                return Err("your settings file did not read back as it was".into());
            }
        }
    }
    record.choice = None;
    record.chosen_unix = None;
    save_record(file, &record)
}

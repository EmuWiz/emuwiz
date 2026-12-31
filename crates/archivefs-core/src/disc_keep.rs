//! How a zipped disc is played, and the unpacked copies a player chose to keep.
//!
//! A kept copy is a folder EmuWiz made itself, holding the disc image and a
//! note of which ZIP it came from. Only such folders are ever listed, counted
//! or removed, and removing one deletes those two files and the empty folder:
//! nothing else, and never an original archive or a save.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const SETTINGS_FILE: &str = "disc-play.json";
/// `emuwiz-kept-<pid>-<random>`.
pub(crate) const KEPT_PREFIX: &str = "emuwiz-kept-";
const NOTE_FILE: &str = "emuwiz-kept.json";
/// Written before a copy is unpacked: names the one file EmuWiz is writing,
/// so an interrupted copy can be cleaned up without touching anything else.
const UNFINISHED_FILE: &str = "emuwiz-kept-unfinished.json";
pub const DEFAULT_LIMIT_GB: u64 = 50;
/// The largest disc image one temporary extraction from a 7z or RAR may make.
pub const DEFAULT_TEMPORARY_LIMIT_GB: u64 = 20;

/// How to make a zipped disc openable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscPlayMode {
    /// A kept copy if there is one, else mount when that works, else unpack.
    #[default]
    Automatic,
    /// Play from the ZIP in place; refuse when this disc cannot be mounted.
    Mount,
    /// Unpack for this play and remove the copy afterwards.
    Temporary,
    /// Unpack once, keep the copy and reuse it.
    Keep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscPlaySettings {
    pub mode: DiscPlayMode,
    /// Where kept copies go. `None` is EmuWiz's cache folder.
    pub keep_folder: Option<PathBuf>,
    /// The most space kept copies may use, in GB.
    pub limit_gb: u64,
    /// The largest disc image unpacked for one play from a 7z or RAR, in GB.
    pub temporary_limit_gb: u64,
    /// The way chosen for one system (its name as the library files it),
    /// used where a game has no choice of its own.
    pub per_system: std::collections::BTreeMap<String, DiscPlayMode>,
    /// The way chosen for one game (its game key); the most specific choice.
    pub per_game: std::collections::BTreeMap<String, DiscPlayMode>,
}

impl Default for DiscPlaySettings {
    fn default() -> Self {
        Self {
            mode: DiscPlayMode::Automatic,
            keep_folder: None,
            limit_gb: DEFAULT_LIMIT_GB,
            temporary_limit_gb: DEFAULT_TEMPORARY_LIMIT_GB,
            per_system: Default::default(),
            per_game: Default::default(),
        }
    }
}

impl DiscPlaySettings {
    /// The saved settings; the defaults when none are saved or readable.
    pub fn load() -> Self {
        crate::app_dirs::config_path(SETTINGS_FILE)
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path =
            crate::app_dirs::config_path(SETTINGS_FILE).map_err(|error| error.to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        crate::atomic_write_text(&path, &text).map_err(|error| error.to_string())
    }

    /// The folder kept copies are in; it need not exist yet.
    pub fn kept_folder(&self) -> Result<PathBuf, String> {
        match &self.keep_folder {
            Some(folder) if folder.is_absolute() => Ok(folder.clone()),
            Some(_) => Err("the folder for kept copies must be a full path".into()),
            None => Ok(crate::disc_zip_stage::emuwiz_cache()?.join("disc-kept")),
        }
    }

    /// The way to make this game's disc openable: the game's own choice, else
    /// its system's, else the general one.
    pub fn mode_for(&self, system: &str, game_key: Option<&str>) -> DiscPlayMode {
        game_key
            .and_then(|key| self.per_game.get(key))
            .or_else(|| self.per_system.get(system))
            .copied()
            .unwrap_or(self.mode)
    }

    pub fn temporary_limit_bytes(&self) -> u64 {
        self.temporary_limit_gb.saturating_mul(1_000_000_000)
    }

    pub fn limit_bytes(&self) -> u64 {
        self.limit_gb.saturating_mul(1_000_000_000)
    }
}

/// Which disc a kept copy was made from. A ZIP that has since changed no
/// longer matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct KeptSource {
    pub zip: PathBuf,
    pub zip_bytes: u64,
    pub zip_modified_ns: u128,
    pub member: String,
    pub skipped: u64,
}

impl KeptSource {
    pub(crate) fn read(zip: &Path, member: &str, skipped: u64) -> Result<Self, String> {
        let metadata = std::fs::metadata(zip).map_err(|error| error.to_string())?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_nanos());
        Ok(Self {
            zip: zip.to_path_buf(),
            zip_bytes: metadata.len(),
            zip_modified_ns: modified,
            member: member.to_string(),
            skipped,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Note {
    source: KeptSource,
    file: String,
    bytes: u64,
    used_unix: u64,
}

/// One kept copy, as shown to the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptCopy {
    pub folder: PathBuf,
    pub zip: PathBuf,
    pub disc: PathBuf,
    pub bytes: u64,
    pub used_unix: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs())
}

/// The note in `folder`, only when `folder` is one EmuWiz made and finished.
fn read_note(folder: &Path) -> Option<Note> {
    let name = folder.file_name()?.to_str()?;
    if !name.starts_with(KEPT_PREFIX) || !real(folder)?.is_dir() {
        return None;
    }
    let note_path = folder.join(NOTE_FILE);
    if !real(&note_path)?.is_file() {
        return None;
    }
    let note: Note = serde_json::from_slice(&std::fs::read(note_path).ok()?).ok()?;
    let plain = Path::new(&note.file).file_name()?.to_str()? == note.file && note.file != NOTE_FILE;
    let disc = real(&folder.join(&note.file))?;
    (plain && disc.is_file() && disc.len() == note.bytes).then_some(note)
}

/// Every complete kept copy in `kept`, most recently played first.
pub fn kept_copies(kept: &Path) -> Vec<KeptCopy> {
    let Ok(entries) = std::fs::read_dir(kept) else {
        return Vec::new();
    };
    let mut copies: Vec<KeptCopy> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let folder = entry.path();
            let note = read_note(&folder)?;
            Some(KeptCopy {
                disc: folder.join(&note.file),
                folder,
                zip: note.source.zip,
                bytes: note.bytes,
                used_unix: note.used_unix,
            })
        })
        .collect();
    copies.sort_by(|a, b| b.used_unix.cmp(&a.used_unix).then(a.folder.cmp(&b.folder)));
    copies
}

/// The kept copy of exactly this disc, marked as just played.
pub(crate) fn reuse(kept: &Path, source: &KeptSource) -> Option<PathBuf> {
    kept_copies(kept).into_iter().find_map(|copy| {
        let mut note = read_note(&copy.folder)?;
        if note.source != *source {
            return None;
        }
        note.used_unix = now();
        // Only the order of the list depends on this.
        let _ = write_note(&copy.folder, &note);
        Some(copy.disc)
    })
}

fn write_note(folder: &Path, note: &Note) -> Result<(), String> {
    let text = serde_json::to_string(note).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&folder.join(NOTE_FILE), &text).map_err(|error| error.to_string())
}

fn real(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(path).ok()
}

#[derive(Debug, Serialize, Deserialize)]
struct Unfinished {
    file: String,
}

/// Records, before any byte is written, which file EmuWiz is about to create
/// in this folder.
pub(crate) fn begin(disc: &Path) -> Result<(), String> {
    let folder = disc.parent().ok_or("the copy has no folder")?;
    let file = disc
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the copy has no usable name")?
        .to_string();
    let text = serde_json::to_string(&Unfinished { file }).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&folder.join(UNFINISHED_FILE), &text)
        .map_err(|error| error.to_string())
}

/// Clears away an interrupted copy: only the file EmuWiz recorded writing and
/// its own marker, then the folder if it is empty. Anything else in the
/// folder (a save file the emulator made, a file the player put there) is
/// left exactly as it is, and so is the folder. A finished copy (it has its
/// note) is never touched here.
pub(crate) fn discard_unfinished(folder: &Path) {
    if real(&folder.join(NOTE_FILE)).is_some() {
        return;
    }
    let marker = folder.join(UNFINISHED_FILE);
    if let Some(file) = real(&marker)
        .filter(|meta| meta.is_file())
        .and_then(|_| std::fs::read_to_string(&marker).ok())
        .and_then(|text| serde_json::from_str::<Unfinished>(&text).ok())
        .map(|unfinished| unfinished.file)
        .filter(|file| {
            Path::new(file).file_name().and_then(|name| name.to_str()) == Some(file.as_str())
                && file != NOTE_FILE
                && file != UNFINISHED_FILE
        })
    {
        let disc = folder.join(file);
        if real(&disc).is_some_and(|meta| meta.is_file()) {
            let _ = std::fs::remove_file(disc);
        }
    }
    if real(&marker).is_some_and(|meta| meta.is_file()) {
        let _ = std::fs::remove_file(&marker);
    }
    // Fails, and leaves the folder, if anything else is inside.
    let _ = std::fs::remove_dir(folder);
}

/// Marks the finished copy at `disc` as kept. Written last, so an interrupted
/// copy is never taken for a whole one.
pub(crate) fn finish(disc: &Path, source: KeptSource) -> Result<(), String> {
    let folder = disc.parent().ok_or("the copy has no folder")?;
    let file = disc
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the copy has no usable name")?
        .to_string();
    let bytes = std::fs::metadata(disc)
        .map_err(|error| error.to_string())?
        .len();
    write_note(
        folder,
        &Note {
            source,
            file,
            bytes,
            used_unix: now(),
        },
    )?;
    // The copy is whole now; the marker has done its job.
    let _ = std::fs::remove_file(folder.join(UNFINISHED_FILE));
    Ok(())
}

/// Removes one kept copy the player asked to remove. Refused while something
/// was started with it.
pub fn remove_kept(kept: &Path, folder: &Path) -> Result<(), String> {
    if folder.parent() != Some(kept) {
        return Err("that folder is not a kept copy".into());
    }
    let note = read_note(folder).ok_or("that folder is not a kept copy")?;
    if crate::archive_mount_stage::named_by_a_process(folder) {
        return Err("that copy is being played; close the game first".into());
    }
    // Anything of the player's own in the folder (a save the emulator made,
    // a file they put there): leave everything as it is, the note and the
    // disc too, so the copy stays recognisable and listed.
    let others = std::fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name != NOTE_FILE && name != UNFINISHED_FILE && name != note.file.as_str()
        })
        .count();
    if others > 0 {
        return Err(
            "the folder holds other files besides the disc copy; nothing was removed".into(),
        );
    }
    std::fs::remove_file(folder.join(NOTE_FILE)).map_err(|error| error.to_string())?;
    std::fs::remove_file(folder.join(note.file)).map_err(|error| error.to_string())?;
    let _ = std::fs::remove_file(folder.join(UNFINISHED_FILE));
    // Fails, and leaves it, if anything else has been put inside.
    std::fs::remove_dir(folder).map_err(|error| format!("the folder was left: {error}"))
}

#[cfg(test)]
mod preference_tests {
    use super::*;

    #[test]
    fn the_games_choice_beats_the_systems_which_beats_the_general_one() {
        let mut settings = DiscPlaySettings::default();
        assert_eq!(
            settings.mode_for("GameCube", Some("GALE01")),
            DiscPlayMode::Automatic
        );
        settings
            .per_system
            .insert("GameCube".into(), DiscPlayMode::Temporary);
        assert_eq!(
            settings.mode_for("GameCube", Some("GALE01")),
            DiscPlayMode::Temporary
        );
        assert_eq!(
            settings.mode_for("Wii", Some("RSBE01")),
            DiscPlayMode::Automatic
        );
        settings
            .per_game
            .insert("GALE01".into(), DiscPlayMode::Mount);
        assert_eq!(
            settings.mode_for("GameCube", Some("GALE01")),
            DiscPlayMode::Mount
        );
        assert_eq!(
            settings.mode_for("GameCube", Some("GM4E01")),
            DiscPlayMode::Temporary
        );
        // Saved settings from before these choices existed still load.
        let old: DiscPlaySettings = serde_json::from_str(r#"{"mode":"mount"}"#).unwrap();
        assert_eq!(old.mode_for("Wii", None), DiscPlayMode::Mount);
        let round: DiscPlaySettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(round, settings);
    }
}

//! Per-game RetroArch core options, written with a journal and a backup.
//!
//! RetroArch reads `config/<Core>/<Content>.opt` for one game only. This module
//! changes only that file: never `retroarch.cfg`, never the core-wide
//! `<Core>.opt`, never another game's file. Every change is journalled first and
//! backed up, and [`restore_all`] puts the whole file back exactly (RetroArch
//! itself rewrites the file with every option when a game closes, so a restore
//! is by whole file, never by single key). A restore refuses when the file was
//! edited since, and never deletes: a file this module created is moved into the
//! journal folder.
//!
//! Design follows BigBrain's journalled `override.py` prototype.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Why a change was not made.
#[derive(Debug, PartialEq, Eq)]
pub enum OverrideError {
    /// A core folder, game name, option name or value that is not safe to use.
    BadName(String),
    /// The target is a link or not a plain file: refused.
    NotPlain(PathBuf),
    /// The file changed after the enhancement was applied (RetroArch or the
    /// player edited it): left alone.
    ChangedSince(PathBuf),
    /// The journal or a backup cannot be read.
    Journal(String),
    Io(String),
}

impl fmt::Display for OverrideError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName(what) => write!(f, "{what} cannot be used in a settings file name"),
            Self::NotPlain(path) => write!(
                f,
                "{} is not an ordinary file, so EmuWiz left it alone",
                path.display()
            ),
            Self::ChangedSince(path) => write!(
                f,
                "{} was changed after the enhancement was applied (by RetroArch or by you), so \
                 EmuWiz did not overwrite it",
                path.display()
            ),
            Self::Journal(why) => write!(f, "the change record could not be used: {why}"),
            Self::Io(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for OverrideError {}

fn io(error: std::io::Error) -> OverrideError {
    OverrideError::Io(error.to_string())
}

/// One option's value before and after, for "what changed".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    /// `None`: the game had no value of its own (it used the core's).
    pub before: Option<String>,
    pub after: String,
}

/// One journalled change to one game's file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub seq: u32,
    pub path: PathBuf,
    /// Whether the file existed before this change.
    pub existed: bool,
    /// Backup file name inside the journal folder, when the file existed.
    pub backup: Option<String>,
    pub sha256_before: Option<String>,
    pub sha256_after: String,
    pub label: String,
    pub changes: Vec<Change>,
    pub unix_time: u64,
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn plain_component(text: &str) -> bool {
    let path = Path::new(text);
    !text.is_empty()
        && text != "."
        && text != ".."
        && !text.contains(['/', '\\', '\0', '\n', '\r'])
        && matches!(path.components().next(), Some(Component::Normal(_)))
        && path.components().count() == 1
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn valid_value(value: &str) -> bool {
    !value.contains(['"', '\n', '\r', '\0'])
}

/// The game's own file: `<config>/<core folder>/<game>.opt`.
fn target(config_dir: &Path, core_folder: &str, stem: &str) -> Result<PathBuf, OverrideError> {
    for (what, text) in [("the core folder", core_folder), ("the game name", stem)] {
        if !plain_component(text) {
            return Err(OverrideError::BadName(what.to_string()));
        }
    }
    Ok(config_dir.join(core_folder).join(format!("{stem}.opt")))
}

fn read_plain(path: &Path) -> Result<Option<Vec<u8>>, OverrideError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => fs::read(path).map(Some).map_err(io),
        Ok(_) => Err(OverrideError::NotPlain(path.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}

/// `key = "value"` lines of an `.opt` file.
fn parse(bytes: &[u8]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        if let Some((key, value)) = line.split_once(" = ") {
            found.insert(
                key.trim().to_string(),
                value.trim().trim_matches('"').to_string(),
            );
        }
    }
    found
}

/// The values the game's own file holds now (empty when it has none).
pub fn current_values(
    config_dir: &Path,
    core_folder: &str,
    stem: &str,
) -> Result<BTreeMap<String, String>, OverrideError> {
    let path = target(config_dir, core_folder, stem)?;
    Ok(read_plain(&path)?.map_or_else(BTreeMap::new, |bytes| parse(&bytes)))
}

/// `old` with `values` set: changed lines keep their place, other lines stay
/// exactly as they were, new keys go at the end.
fn merged(old: &[u8], values: &BTreeMap<String, String>) -> Vec<u8> {
    let mut written: Vec<&str> = Vec::new();
    let mut out = String::new();
    let text = String::from_utf8_lossy(old);
    for line in text.lines() {
        match line.split_once(" = ") {
            Some((key, _)) if values.contains_key(key.trim()) => {
                let key = key.trim();
                out.push_str(&format!("{key} = \"{}\"\n", values[key]));
                written.push(key);
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (key, value) in values {
        if !written.contains(&key.as_str()) {
            out.push_str(&format!("{key} = \"{value}\"\n"));
        }
    }
    out.into_bytes()
}

/// How one emulator's per-game file holds its settings. The journal, backup
/// and restore below do not depend on it, so another emulator's per-game file
/// (Dolphin's `GameSettings/<GAMEID>.ini`, for example) is one more
/// implementation, not another writer.
pub trait OptionFormat {
    fn parse(&self, bytes: &[u8]) -> BTreeMap<String, String>;
    /// `old` with `values` set; every other line stays as it was.
    fn merge(&self, old: &[u8], values: &BTreeMap<String, String>) -> Vec<u8>;
    fn valid_key(&self, key: &str) -> bool;
    fn valid_value(&self, value: &str) -> bool;
}

/// RetroArch's `key = "value"` core option files.
pub struct RetroArchOpt;

impl OptionFormat for RetroArchOpt {
    fn parse(&self, bytes: &[u8]) -> BTreeMap<String, String> {
        parse(bytes)
    }
    fn merge(&self, old: &[u8], values: &BTreeMap<String, String>) -> Vec<u8> {
        merged(old, values)
    }
    fn valid_key(&self, key: &str) -> bool {
        valid_key(key)
    }
    fn valid_value(&self, value: &str) -> bool {
        valid_value(value)
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes `bytes` to `path` through a temporary file in the same folder.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), OverrideError> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| OverrideError::BadName("the file name".into()))?;
    let temp = path.with_file_name(format!(".{name}.emuwiz-tmp"));
    let mut file = fs::File::create(&temp).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&temp, path).map_err(io)
}

fn journal_files(journal_dir: &Path) -> Result<Vec<(u32, bool, PathBuf)>, OverrideError> {
    let mut found = Vec::new();
    let entries = match fs::read_dir(journal_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(io(e)),
    };
    for entry in entries {
        let path = entry.map_err(io)?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let restored = name.ends_with(".restored.json");
        let Some(number) = name
            .strip_suffix(".restored.json")
            .or_else(|| name.strip_suffix(".json"))
        else {
            continue;
        };
        if let Ok(seq) = number.parse::<u32>() {
            found.push((seq, restored, path));
        }
    }
    found.sort();
    Ok(found)
}

fn read_entry(path: &Path) -> Result<JournalEntry, OverrideError> {
    let bytes = fs::read(path).map_err(io)?;
    serde_json::from_slice(&bytes).map_err(|e| OverrideError::Journal(e.to_string()))
}

/// Changes still in force (not yet restored), oldest first.
pub fn pending(journal_dir: &Path) -> Result<Vec<JournalEntry>, OverrideError> {
    journal_files(journal_dir)?
        .into_iter()
        .filter(|(_, restored, _)| !restored)
        .map(|(_, _, path)| read_entry(&path))
        .collect()
}

/// Sets `values` in a RetroArch game's own file, journalling and backing it
/// up first. A nothing-to-change request writes nothing and returns `None`.
pub fn apply(
    config_dir: &Path,
    core_folder: &str,
    stem: &str,
    values: &BTreeMap<String, String>,
    journal_dir: &Path,
    label: &str,
) -> Result<Option<JournalEntry>, OverrideError> {
    let path = target(config_dir, core_folder, stem)?;
    let folder = path
        .parent()
        .ok_or_else(|| OverrideError::BadName("the core folder".into()))?;
    match fs::symlink_metadata(folder) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(OverrideError::NotPlain(folder.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Only the core's own folder is made, and only inside an
            // existing RetroArch config folder.
            for (key, value) in values {
                if !valid_key(key) || !valid_value(value) {
                    return Err(OverrideError::BadName(format!("the option {key:?}")));
                }
            }
            fs::create_dir(folder).map_err(io)?;
        }
        Err(e) => return Err(io(e)),
    }
    apply_to_file(&path, &RetroArchOpt, values, journal_dir, label)
}

/// The format-neutral writer: `path` is one game's own file in a folder that
/// already exists. Journals and backs it up first, then replaces it whole.
pub fn apply_to_file(
    path: &Path,
    format: &dyn OptionFormat,
    values: &BTreeMap<String, String>,
    journal_dir: &Path,
    label: &str,
) -> Result<Option<JournalEntry>, OverrideError> {
    for (key, value) in values {
        if !format.valid_key(key) {
            return Err(OverrideError::BadName(format!("the option name {key:?}")));
        }
        if !format.valid_value(value) {
            return Err(OverrideError::BadName(format!("the value for {key}")));
        }
    }
    let old = read_plain(path)?;
    let before = old.as_deref().map(|b| format.parse(b)).unwrap_or_default();
    let changes: Vec<Change> = values
        .iter()
        .filter(|(key, value)| before.get(*key) != Some(*value))
        .map(|(key, value)| Change {
            key: key.clone(),
            before: before.get(key).cloned(),
            after: value.clone(),
        })
        .collect();
    if changes.is_empty() {
        return Ok(None);
    }
    let new = format.merge(old.as_deref().unwrap_or_default(), values);

    fs::create_dir_all(journal_dir).map_err(io)?;
    let seq = journal_files(journal_dir)?
        .last()
        .map_or(0, |(seq, _, _)| seq + 1);
    let backup = old.as_ref().map(|_| format!("{seq:04}.before"));
    if let (Some(name), Some(bytes)) = (&backup, &old) {
        write_atomically(&journal_dir.join(name), bytes)?;
    }
    let entry = JournalEntry {
        seq,
        path: path.to_path_buf(),
        existed: old.is_some(),
        backup,
        sha256_before: old.as_deref().map(sha),
        sha256_after: sha(&new),
        label: label.to_string(),
        changes,
        unix_time: unix_now(),
    };
    // The record comes first: a stop between the two steps leaves a record
    // whose file is still as it was, which a restore recognises.
    let record =
        serde_json::to_vec_pretty(&entry).map_err(|e| OverrideError::Journal(e.to_string()))?;
    write_atomically(&journal_dir.join(format!("{seq:04}.json")), &record)?;
    write_atomically(path, &new)?;
    Ok(Some(entry))
}

/// Puts one change back. `Ok(true)` when the file was restored, `Ok(false)`
/// when it had never been changed (the record is closed either way).
fn restore_entry(journal_dir: &Path, entry: &JournalEntry) -> Result<bool, OverrideError> {
    let now = read_plain(&entry.path)?;
    let current = now.as_deref().map(sha);
    let unchanged = current == entry.sha256_before;
    if current.as_deref() != Some(entry.sha256_after.as_str()) && !unchanged {
        return Err(OverrideError::ChangedSince(entry.path.clone()));
    }
    if unchanged {
        return Ok(false);
    }
    match (&entry.backup, entry.existed) {
        (Some(name), true) => {
            let backup = fs::read(journal_dir.join(name)).map_err(io)?;
            if Some(sha(&backup)) != entry.sha256_before {
                return Err(OverrideError::Journal(format!(
                    "the backup {name} is not the file that was saved"
                )));
            }
            write_atomically(&entry.path, &backup)?;
        }
        _ => {
            // The game had no file of its own: move ours aside, never delete.
            let moved = journal_dir.join(format!("{:04}.removed", entry.seq));
            if fs::rename(&entry.path, &moved).is_err() {
                let bytes = fs::read(&entry.path).map_err(io)?;
                write_atomically(&moved, &bytes)?;
                fs::remove_file(&entry.path).map_err(io)?;
            }
        }
    }
    Ok(true)
}

/// Puts every change back, newest first, each file exactly as it was.
/// Returns the files restored. Stops at the first file that was edited since.
pub fn restore_all(journal_dir: &Path) -> Result<Vec<PathBuf>, OverrideError> {
    let mut done = Vec::new();
    for (seq, restored, record) in journal_files(journal_dir)?.into_iter().rev() {
        if restored {
            continue;
        }
        let entry = read_entry(&record)?;
        if restore_entry(journal_dir, &entry)? {
            done.push(entry.path.clone());
        }
        fs::rename(&record, journal_dir.join(format!("{seq:04}.restored.json"))).map_err(io)?;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Every file under `root` except the journal, by relative path and hash.
    fn snapshot(root: &Path, skip: &Path) -> BTreeMap<String, String> {
        fn walk(dir: &Path, root: &Path, skip: &Path, into: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.starts_with(skip) {
                    continue;
                }
                if path.is_dir() {
                    walk(&path, root, skip, into);
                } else {
                    into.insert(
                        path.strip_prefix(root).unwrap().display().to_string(),
                        sha(&fs::read(&path).unwrap()),
                    );
                }
            }
        }
        let mut into = BTreeMap::new();
        walk(root, root, skip, &mut into);
        into
    }

    fn scratch() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let journal = dir.path().join("journal");
        fs::create_dir_all(config.join("Dolphin")).unwrap();
        fs::write(
            dir.path().join("retroarch.cfg"),
            "video_fullscreen = \"false\"\n",
        )
        .unwrap();
        fs::write(
            config.join("Dolphin/Dolphin.opt"),
            "dolphin_efb_scale = \"1\"\n",
        )
        .unwrap();
        fs::write(
            config.join("Dolphin/Other Game.opt"),
            "dolphin_efb_scale = \"3\"\n",
        )
        .unwrap();
        fs::write(
            config.join("Dolphin/My Game.opt"),
            "dolphin_widescreen_hack = \"disabled\"\ncustom_line_kept = \"yes\"\n",
        )
        .unwrap();
        (dir, config, journal)
    }

    #[test]
    fn only_the_games_own_file_changes_and_a_restore_returns_it_exactly() {
        let (dir, config, journal) = scratch();
        let start = snapshot(dir.path(), &journal);
        apply(
            &config,
            "Dolphin",
            "My Game",
            &map(&[("dolphin_efb_scale", "2")]),
            &journal,
            "enhanced",
        )
        .unwrap()
        .unwrap();
        let after = snapshot(dir.path(), &journal);
        let changed: Vec<_> = after
            .iter()
            .filter(|(k, v)| start.get(*k) != Some(v))
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, "config/Dolphin/My Game.opt");
        // The line the player had is kept as it was.
        let text = fs::read_to_string(config.join("Dolphin/My Game.opt")).unwrap();
        assert!(text.contains("custom_line_kept = \"yes\""), "{text}");
        assert!(text.contains("dolphin_efb_scale = \"2\""), "{text}");

        apply(
            &config,
            "Dolphin",
            "New Game",
            &map(&[("dolphin_efb_scale", "4")]),
            &journal,
            "new game",
        )
        .unwrap();
        assert!(config.join("Dolphin/New Game.opt").is_file());
        assert_eq!(pending(&journal).unwrap().len(), 2);

        let restored = restore_all(&journal).unwrap();
        assert_eq!(restored.len(), 2);
        // Identical to the start, and the file EmuWiz made was moved, not deleted.
        assert_eq!(snapshot(dir.path(), &journal), start);
        assert!(journal.join("0001.removed").is_file());
        assert!(pending(&journal).unwrap().is_empty());
    }

    #[test]
    fn a_file_edited_after_the_change_is_not_overwritten() {
        let (_dir, config, journal) = scratch();
        apply(
            &config,
            "Dolphin",
            "My Game",
            &map(&[("dolphin_efb_scale", "2")]),
            &journal,
            "x",
        )
        .unwrap();
        let file = config.join("Dolphin/My Game.opt");
        let mut text = fs::read_to_string(&file).unwrap();
        text.push_str("added_later = \"1\"\n");
        fs::write(&file, &text).unwrap();
        let error = restore_all(&journal).unwrap_err();
        assert_eq!(error, OverrideError::ChangedSince(file.clone()));
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!(pending(&journal).unwrap().len(), 1);
    }

    #[test]
    fn a_stop_before_the_file_was_written_is_recognised_as_nothing_to_restore() {
        let (_dir, config, journal) = scratch();
        let file = config.join("Dolphin/My Game.opt");
        let original = fs::read(&file).unwrap();
        let entry = apply(
            &config,
            "Dolphin",
            "My Game",
            &map(&[("dolphin_efb_scale", "2")]),
            &journal,
            "x",
        )
        .unwrap()
        .unwrap();
        // As if the record was written but the file never replaced.
        fs::write(&file, &original).unwrap();
        assert!(restore_all(&journal).unwrap().is_empty());
        assert_eq!(fs::read(&file).unwrap(), original);
        assert!(
            journal
                .join(format!("{:04}.restored.json", entry.seq))
                .is_file()
        );
    }

    #[test]
    fn unsafe_names_and_links_are_refused() {
        let (dir, config, journal) = scratch();
        let one = map(&[("dolphin_efb_scale", "2")]);
        for stem in ["", ".", "..", "../x", "a/b", "a\\b"] {
            assert!(
                matches!(
                    apply(&config, "Dolphin", stem, &one, &journal, "x"),
                    Err(OverrideError::BadName(_))
                ),
                "{stem:?}"
            );
        }
        assert!(matches!(
            apply(&config, "../Dolphin", "My Game", &one, &journal, "x"),
            Err(OverrideError::BadName(_))
        ));
        assert!(matches!(
            apply(
                &config,
                "Dolphin",
                "My Game",
                &map(&[("bad key", "1")]),
                &journal,
                "x"
            ),
            Err(OverrideError::BadName(_))
        ));
        assert!(matches!(
            apply(
                &config,
                "Dolphin",
                "My Game",
                &map(&[("k", "a\"b")]),
                &journal,
                "x"
            ),
            Err(OverrideError::BadName(_))
        ));
        // A link in place of the game's file is never followed.
        #[cfg(unix)]
        {
            let real = dir.path().join("elsewhere.opt");
            fs::write(&real, "x = \"1\"\n").unwrap();
            std::os::unix::fs::symlink(&real, config.join("Dolphin/Linked.opt")).unwrap();
            assert!(matches!(
                apply(&config, "Dolphin", "Linked", &one, &journal, "x"),
                Err(OverrideError::NotPlain(_))
            ));
            assert_eq!(fs::read_to_string(&real).unwrap(), "x = \"1\"\n");
        }
    }

    #[test]
    fn what_changed_names_each_option_before_and_after_and_a_repeat_writes_nothing() {
        let (_dir, config, journal) = scratch();
        let values = map(&[
            ("dolphin_efb_scale", "2"),
            ("dolphin_widescreen_hack", "disabled"),
        ]);
        let entry = apply(&config, "Dolphin", "My Game", &values, &journal, "x")
            .unwrap()
            .unwrap();
        // The widescreen value was already that: only the scale changed.
        assert_eq!(
            entry.changes,
            vec![Change {
                key: "dolphin_efb_scale".into(),
                before: None,
                after: "2".into()
            }]
        );
        assert_eq!(
            current_values(&config, "Dolphin", "My Game").unwrap()["dolphin_efb_scale"],
            "2"
        );
        assert!(
            apply(&config, "Dolphin", "My Game", &values, &journal, "again")
                .unwrap()
                .is_none()
        );
        assert_eq!(pending(&journal).unwrap().len(), 1);
    }

    #[test]
    fn numbering_goes_on_after_a_restore() {
        let (_dir, config, journal) = scratch();
        let one = map(&[("dolphin_efb_scale", "2")]);
        apply(&config, "Dolphin", "My Game", &one, &journal, "first").unwrap();
        restore_all(&journal).unwrap();
        let second = apply(&config, "Dolphin", "My Game", &one, &journal, "second")
            .unwrap()
            .unwrap();
        assert_eq!(second.seq, 1);
    }
}

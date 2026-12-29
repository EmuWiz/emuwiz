//! A lookup of WHDLoad install names in the Amiberry WHDLoad game database.
//!
//! The database file (`whdload_db.json`, published by the Amiberry project at
//! its own site and rebuilt daily) lists every WHDLoad install by the name of
//! its archive (`Title_v1.3_Publisher`, `Title_v1.0_CD32`). EmuWiz never ships
//! or fetches it from here: a copy the person (or the existing downloader) put
//! in the data folder is read, once, from disk. This module makes no request.
//!
//! What a hit is: a NAME from a community list for an install whose own name
//! matches an entry exactly. It is not a content check (the file's bytes are
//! not compared) and never a verified identity, a platform or a rename. A name
//! that matches no entry, or matches more than one, gives nothing.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::Path;

use serde::Deserialize;

/// What the Game Details row says about the source; never "verified".
pub const NAMED_FROM_WHDLOAD_DATA: &str = "Named from WHDLoad data, not content-verified";

/// A bound on the data file (the real one is a few megabytes).
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_GAMES: usize = 200_000;
/// The file's name inside the data folder's `whdload` folder.
pub const DATA_FILE_NAME: &str = "whdload_db.json";

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    games: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    slave_default: String,
}

/// What the list says about one install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhdloadName {
    /// The install's name in the list (the archive name without extension).
    pub archive: String,
    /// The game's title as the list spells it.
    pub title: String,
    /// The first `v<digits...>` part of the install's name (`v1.3`), when it has one.
    pub version: Option<String>,
    /// The install's name carries a `CD32` part: the CD32 edition of the game.
    pub cd32: bool,
    /// The slave file WHDLoad starts, as the list gives it.
    pub slave: Option<String>,
}

impl WhdloadName {
    /// One line for a person: the title, the version and the edition.
    pub fn line(&self) -> String {
        let mut line = self.title.clone();
        if let Some(version) = &self.version {
            line.push_str(&format!(" · {version}"));
        }
        if self.cd32 {
            line.push_str(" · CD32 edition");
        }
        line
    }
}

/// The list, indexed by lower-cased install name. A name listed more than once
/// is kept out of the index: it names nothing.
#[derive(Debug, Default)]
pub struct WhdloadNameIndex {
    by_name: BTreeMap<String, Option<WhdloadName>>,
}

impl WhdloadNameIndex {
    pub fn len(&self) -> usize {
        self.by_name.values().flatten().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Parses the list's JSON. Anything it cannot read is an error, never a
    /// partial index.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let file: File = serde_json::from_slice(bytes)
            .map_err(|error| format!("the WHDLoad list could not be read: {error}"))?;
        if file.games.len() > MAX_GAMES {
            return Err("the WHDLoad list is larger than EmuWiz reads".into());
        }
        let mut by_name: BTreeMap<String, Option<WhdloadName>> = BTreeMap::new();
        for entry in file.games {
            let key = entry.filename.trim().to_ascii_lowercase();
            if key.is_empty() || entry.name.trim().is_empty() {
                continue;
            }
            let value = WhdloadName {
                version: version_part(&entry.filename),
                cd32: has_part(&entry.filename, "cd32"),
                archive: entry.filename.trim().to_string(),
                title: entry.name.trim().to_string(),
                slave: Some(entry.slave_default.trim().to_string()).filter(|s| !s.is_empty()),
            };
            match by_name.get(&key) {
                None => {
                    by_name.insert(key, Some(value));
                }
                Some(Some(same)) if *same == value => {}
                Some(_) => {
                    by_name.insert(key, None);
                }
            }
        }
        Ok(Self { by_name })
    }

    /// Reads the list from a file, bounded; `None` when there is no file.
    pub fn from_file(path: &Path) -> Option<Result<Self, String>> {
        let file = fs::File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Some(Err("the WHDLoad list is larger than EmuWiz reads".into()));
        }
        let mut bytes = Vec::new();
        if let Err(error) = file.take(MAX_FILE_BYTES).read_to_end(&mut bytes) {
            return Some(Err(format!("the WHDLoad list could not be read: {error}")));
        }
        Some(Self::from_json(&bytes))
    }

    /// The name of the install a file or folder is called, by the name alone:
    /// the file's name with its archive/disk-image ending removed, matched
    /// exactly (without regard to case) against the list.
    pub fn lookup(&self, path: &Path) -> Option<&WhdloadName> {
        let stem = install_name(path)?;
        self.by_name.get(&stem.to_ascii_lowercase())?.as_ref()
    }
}

/// The install name a path carries: its last part without one of the endings
/// WHDLoad installs come in.
fn install_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for ending in [".hdf", ".lha", ".lzh", ".lzx", ".zip", ".7z", ".adf"] {
        if lower.ends_with(ending) {
            return Some(name[..name.len() - ending.len()].to_string());
        }
    }
    // A WHDLoad install folder has the install's name.
    Some(name.to_string())
}

fn has_part(name: &str, part: &str) -> bool {
    name.split('_').any(|p| p.eq_ignore_ascii_case(part))
}

fn version_part(name: &str) -> Option<String> {
    name.split('_')
        .find(|part| {
            let mut chars = part.chars();
            matches!(chars.next(), Some('v' | 'V'))
                && chars.next().is_some_and(|c| c.is_ascii_digit())
        })
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{"schema_version":2,"game_count":4,"games":[
      {"filename":"Turrican2_v1.3_Psygnosis","name":"Turrican II","slave_default":"Turrican2.slave"},
      {"filename":"Lemmings_v1.1_CD32","name":"Lemmings","slave_default":"Lemmings.slave"},
      {"filename":"Twice_v1.0","name":"One Title","slave_default":"A.slave"},
      {"filename":"Twice_v1.0","name":"Other Title","slave_default":"B.slave"}
    ]}"#;

    fn index() -> WhdloadNameIndex {
        WhdloadNameIndex::from_json(LIST.as_bytes()).unwrap()
    }

    #[test]
    fn an_install_named_like_an_entry_gets_its_title_version_and_edition() {
        let index = index();
        let hit = index
            .lookup(Path::new("/games/Amiga/Lemmings_v1.1_CD32.hdf"))
            .unwrap();
        assert_eq!(hit.title, "Lemmings");
        assert_eq!(hit.version.as_deref(), Some("v1.1"));
        assert!(hit.cd32);
        assert_eq!(hit.line(), "Lemmings · v1.1 · CD32 edition");
        let plain = index
            .lookup(Path::new("/games/Turrican2_v1.3_Psygnosis.lha"))
            .unwrap();
        assert_eq!(plain.line(), "Turrican II · v1.3");
        assert!(!plain.cd32);
    }

    #[test]
    fn the_match_ignores_case_and_accepts_an_install_folder() {
        let index = index();
        assert!(
            index
                .lookup(Path::new("/g/turrican2_V1.3_psygnosis"))
                .is_some()
        );
    }

    #[test]
    fn a_name_that_matches_nothing_or_two_different_entries_gives_nothing() {
        let index = index();
        assert!(index.lookup(Path::new("/g/Unlisted_v1.0.hdf")).is_none());
        assert!(index.lookup(Path::new("/g/Twice_v1.0.hdf")).is_none());
        // Only the one-to-one entries are counted.
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn a_name_that_only_starts_like_an_entry_is_not_a_match() {
        let index = index();
        assert!(index.lookup(Path::new("/g/Lemmings_v1.1.hdf")).is_none());
        assert!(
            index
                .lookup(Path::new("/g/Lemmings_v1.1_CD32_extra.hdf"))
                .is_none()
        );
    }

    #[test]
    fn an_unreadable_list_is_an_error_and_a_missing_file_is_nothing() {
        assert!(WhdloadNameIndex::from_json(b"not json").is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(WhdloadNameIndex::from_file(&dir.path().join("none.json")).is_none());
        let path = dir.path().join(DATA_FILE_NAME);
        fs::write(&path, LIST).unwrap();
        assert_eq!(
            WhdloadNameIndex::from_file(&path).unwrap().unwrap().len(),
            2
        );
    }

    #[test]
    fn the_source_line_never_says_verified() {
        assert!(
            !NAMED_FROM_WHDLOAD_DATA
                .to_ascii_lowercase()
                .contains(" verified")
        );
        assert!(NAMED_FROM_WHDLOAD_DATA.contains("not content-verified"));
    }
}

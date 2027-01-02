//! Which arcade sets are versions of one game, as the installed arcade list
//! says itself (its parent and clone entries).
//!
//! Arcade pictures are named with a set's short name, and most collections
//! have them for the original only. Two arcade games often share a title and
//! nothing else, so a title never joins sets here. Kept in a small file,
//! because the arcade list is far too large to read for every look.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArcadeVersions {
    /// What the lists in use were when this was made.
    lists: String,
    /// By system: each set that is a version of another, and that other.
    original_of: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(skip)]
    versions_of: HashMap<(String, String), Vec<String>>,
}

impl ArcadeVersions {
    pub fn new(lists: String, original_of: BTreeMap<String, BTreeMap<String, String>>) -> Self {
        let mut made = Self {
            lists,
            original_of,
            versions_of: HashMap::new(),
        };
        made.index();
        made
    }

    fn index(&mut self) {
        for (system, sets) in &self.original_of {
            for (set, original) in sets {
                self.versions_of
                    .entry((system.clone(), original.clone()))
                    .or_default()
                    .push(set.clone());
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.original_of.is_empty()
    }

    /// Whether this was made from other lists than those in use now.
    pub fn is_older_than(&self, lists: &str) -> bool {
        self.lists != lists
    }

    /// The other versions of the game `set` is, the original first and the
    /// rest by name, so that every start gives the same answer.
    pub fn others<'a>(&'a self, system: &str, set: &'a str) -> Vec<&'a str> {
        let original = self
            .original_of
            .get(system)
            .and_then(|sets| sets.get(set))
            .map_or(set, String::as_str);
        let versions = self
            .versions_of
            .get(&(system.to_owned(), original.to_owned()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        std::iter::once(original)
            .chain(versions.iter().map(String::as_str))
            .filter(|other| *other != set)
            .collect()
    }

    fn default_file() -> Option<PathBuf> {
        let database = crate::default_database_path().ok()?;
        Some(database.parent()?.join("cache/arcade-versions.json"))
    }

    /// What was kept; nothing when there is none that can be read.
    pub fn kept() -> Self {
        Self::default_file()
            .map(|file| Self::read(&file))
            .unwrap_or_default()
    }

    fn read(file: &Path) -> Self {
        let mut read: Self = std::fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        read.index();
        read
    }

    /// Kept for the next start. When that fails it is made again then.
    pub fn keep(&self) {
        if let Some(file) = Self::default_file() {
            self.write(&file);
        }
    }

    fn write(&self, file: &Path) {
        if let Some(folder) = file.parent()
            && std::fs::create_dir_all(folder).is_ok()
            && let Ok(bytes) = serde_json::to_vec(self)
        {
            let _ = crate::homebrew_library::write_atomic(file, &bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_of_one_game_are_named_original_first_and_kept() {
        let sets = [("madeupa", "madeup"), ("madeupj", "madeup")]
            .map(|(set, original)| (set.to_owned(), original.to_owned()));
        let versions = ArcadeVersions::new(
            "one".into(),
            BTreeMap::from([("Arcade".to_owned(), BTreeMap::from(sets))]),
        );
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("cache/arcade-versions.json");
        versions.write(&file);
        let read = ArcadeVersions::read(&file);
        assert_eq!(read, versions);
        assert_eq!(read.others("Arcade", "madeupj"), ["madeup", "madeupa"]);
        assert_eq!(read.others("Arcade", "madeup"), ["madeupa", "madeupj"]);
        assert!(read.others("Arcade", "another").is_empty());
        assert!(read.others("Another system", "madeupj").is_empty());
        assert!(!read.is_older_than("one") && read.is_older_than("two"));
    }
}

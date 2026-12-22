//! Entries taken off the catalogue list in one go, with a lasting way back.
//!
//! The record is kept in the list's own file and written in the same save as
//! the removal, as the receipts of recognised systems are: there is never a
//! removal without its record, nor a record of one that did not happen. Only
//! the list changes; no catalogue file is touched either way.
use std::path::PathBuf;

use super::config::{DatSourceConfigEntry, RemovedSourceConfigEntry};
use super::{DatSourceEntry, DatSourceRegistry};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct RemovedSource {
    batch: String,
    unix_seconds: u64,
    folder: PathBuf,
    entry: DatSourceEntry,
}

impl RemovedSource {
    pub(super) fn from_config(config: RemovedSourceConfigEntry) -> Self {
        let id = config.entry.id.clone();
        Self {
            batch: config.removed_batch,
            unix_seconds: config.removed_unix_seconds,
            folder: config.removed_folder.into(),
            entry: config.entry.into_entry(id),
        }
    }

    pub(super) fn to_config(&self) -> RemovedSourceConfigEntry {
        RemovedSourceConfigEntry {
            removed_batch: self.batch.clone(),
            removed_unix_seconds: self.unix_seconds,
            removed_folder: self.folder.to_string_lossy().into_owned(),
            entry: DatSourceConfigEntry::from_entry(&self.entry),
        }
    }
}

/// One removal, as History shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub batch: String,
    pub unix_seconds: u64,
    pub folder: PathBuf,
    /// What Undo would put back.
    pub names: Vec<String>,
    /// Not put back: a catalogue with the same path is in the list again.
    pub in_list_again: Vec<String>,
}

impl DatSourceRegistry {
    /// Takes these entries off the list and keeps them as one removal. The
    /// ones that are not in the list are passed over; returns how many went.
    pub fn remove_recorded(
        &mut self,
        ids: &[String],
        batch: &str,
        unix_seconds: u64,
        folder: &std::path::Path,
    ) -> usize {
        let before = self.removed.len();
        for id in ids {
            if let Some(entry) = self.remove(id) {
                self.removed.push(RemovedSource {
                    batch: batch.to_string(),
                    unix_seconds,
                    folder: folder.to_path_buf(),
                    entry,
                });
            }
        }
        self.removed.len() - before
    }

    /// Whether this entry was taken off the list and can be put back.
    pub fn is_recorded_removal(&self, entry: &DatSourceEntry) -> bool {
        self.removed
            .iter()
            .any(|one| one.entry.id == entry.id && one.entry.path == entry.path)
    }

    /// The removals that are recorded, the newest first.
    pub fn removals(&self) -> Vec<Removal> {
        let mut removals: Vec<Removal> = Vec::new();
        for one in self.removed.iter().rev() {
            let at = match removals.iter().position(|r| r.batch == one.batch) {
                Some(at) => at,
                None => {
                    removals.push(Removal {
                        batch: one.batch.clone(),
                        unix_seconds: one.unix_seconds,
                        folder: one.folder.clone(),
                        names: Vec::new(),
                        in_list_again: Vec::new(),
                    });
                    removals.len() - 1
                }
            };
            let again = self.entries.iter().any(|now| now.path == one.entry.path);
            let name = one.entry.display_name.clone();
            if again {
                removals[at].in_list_again.insert(0, name);
            } else {
                removals[at].names.insert(0, name);
            }
        }
        removals.sort_by_key(|removal| std::cmp::Reverse(removal.unix_seconds));
        removals
    }

    /// Puts one removal back, switched off. What was added since stays as it
    /// is: an entry whose path is in the list again is not put back and stays
    /// recorded, and one whose ID was given away gets a new one. Returns how
    /// many came back.
    pub fn undo_removal(&mut self, batch: &str) -> usize {
        let mut back = 0;
        for one in std::mem::take(&mut self.removed) {
            let mut entry = one.entry.clone();
            entry.enabled = false;
            if self.get(&entry.id).is_some() {
                entry.id = self.suggest_id(&entry.path);
            }
            if one.batch == batch && self.put_back(entry).is_ok() {
                back += 1;
            } else {
                self.removed.push(one);
            }
        }
        back
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::{load_dat_sources_config_from, save_dat_sources_config_to};
    use super::super::{DatSourceKind, DatSourceRegistry};
    use super::*;
    use std::path::Path;

    fn entry(id: &str, path: &str) -> DatSourceEntry {
        let mut entry =
            DatSourceEntry::new(id.into(), id.into(), path.into(), DatSourceKind::Folder);
        entry.enabled = false;
        entry.platform = Some("atarist".into());
        entry.unknown_fields.insert("newer".into(), 7.into());
        entry
    }

    #[test]
    fn a_removal_outlives_a_restart_and_leaves_what_was_added_since_alone() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("dat_sources.toml");
        let mut registry = DatSourceRegistry::new();
        for id in ["atom", "bbc", "st", "keep"] {
            registry
                .put_back(entry(id, &format!("/gone/{id}")))
                .unwrap();
        }
        let before = registry.clone();
        let ids = ["atom", "bbc", "st", "unknown"].map(String::from);
        let gone = Path::new("/gone");
        assert_eq!(registry.remove_recorded(&ids, "one", 100, gone), 3);
        save_dat_sources_config_to(&file, &registry.to_config()).unwrap();

        // Restarted; meanwhile one path is back, and another ID is taken.
        let config = load_dat_sources_config_from(&file).unwrap();
        let (mut registry, problems) = DatSourceRegistry::from_config(&config);
        assert!(problems.is_empty());
        assert_eq!(registry.entries().len(), 1);
        let mut again = entry("bbc-new", "/gone/bbc");
        again.enabled = true;
        registry.put_back(again.clone()).unwrap();
        let mut other = entry("st", "/elsewhere/st");
        other.enabled = true;
        registry.put_back(other.clone()).unwrap();

        let removals = registry.removals();
        assert_eq!(removals.len(), 1);
        assert_eq!(removals[0].names, ["atom", "st"]);
        assert_eq!(removals[0].in_list_again, ["bbc"]);
        assert_eq!(removals[0].folder, gone);

        assert_eq!(registry.undo_removal("another"), 0);
        assert_eq!(registry.undo_removal("one"), 2);
        assert_eq!(
            registry.get("atom"),
            before.get("atom"),
            "exactly as it was"
        );
        assert_eq!(registry.get("bbc-new"), Some(&again));
        assert_eq!(registry.get("st"), Some(&other));
        let st = registry
            .entries()
            .iter()
            .find(|one| one.path == Path::new("/gone/st"))
            .unwrap();
        assert!(!st.enabled);
        assert_ne!(st.id, "st");
        // Only what is still out of the list stays recorded.
        assert!(registry.removals()[0].names.is_empty());
        assert_eq!(registry.undo_removal("one"), 0);
    }
}

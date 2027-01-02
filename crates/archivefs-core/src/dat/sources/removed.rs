//! Entries taken off the catalogue list in one go, with a lasting way back.
//!
//! The record is kept in the list's own file and written in the same save as
//! the removal, as the receipts of recognised systems are: there is never a
//! removal without its record, nor a record of one that did not happen. Only
//! the list changes; no catalogue file is touched either way.
use std::path::{Path, PathBuf};

use super::config::{DatSourceConfigEntry, RemovedSourceConfigEntry};
use super::{DatSourceEntry, DatSourceRegistry};

/// How many removals are kept. Before the oldest one that can still be undone
/// has to go, [`DatSourceRegistry::removal_that_must_go`] names it.
pub const REMOVALS_KEPT: usize = 50;

/// How the name of a removal begins that only gave entries a newer file.
const REPLACED: &str = "replaced-";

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
    /// Of those, how many were switched on.
    pub switched_on: usize,
    /// Not put back: a catalogue with the same path is in the list again.
    pub in_list_again: Vec<String>,
}

impl Removal {
    /// The entries stayed in the list, with a newer file each.
    pub fn is_replacement(&self) -> bool {
        self.batch.starts_with(REPLACED)
    }
}

impl DatSourceRegistry {
    /// Takes these entries off the list and keeps them as one removal. The
    /// ones that are not in the list are passed over; returns how many went.
    pub fn remove_recorded(
        &mut self,
        ids: &[String],
        batch: &str,
        unix_seconds: u64,
        folder: &Path,
    ) -> usize {
        if !ids.iter().any(|id| self.get(id).is_some()) {
            return 0;
        }
        self.make_room();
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

    /// Gives these entries another file each, a newer revision of the same
    /// list, and keeps them as they were as one removal. The system, the place
    /// and whether it is on stay; the new file has not been checked yet.
    pub fn replace_recorded(
        &mut self,
        files: &[(String, PathBuf, &str)],
        batch: &str,
        unix_seconds: u64,
        from: &Path,
    ) -> usize {
        if !files.iter().any(|(id, ..)| self.get(id).is_some()) {
            return 0;
        }
        self.make_room();
        let batch = format!("{REPLACED}{batch}");
        let before = self.removed.len();
        for (id, path, origin) in files {
            let Some(entry) = self.get_mut(id) else {
                continue;
            };
            let was = entry.clone();
            entry.path = path.clone();
            entry.origin = Some(origin.to_string());
            entry.health = Default::default();
            self.removed.push(RemovedSource {
                batch: batch.clone(),
                unix_seconds,
                folder: from.to_path_buf(),
                entry: was,
            });
        }
        self.removed.len() - before
    }

    /// Takes entries off together with a replacement ([`Self::replace_recorded`])
    /// of the same `batch`; its undo brings them back.
    pub(crate) fn take_with_replacement(
        &mut self,
        ids: &[String],
        batch: &str,
        unix_seconds: u64,
        from: &Path,
    ) {
        for id in ids {
            if let Some(entry) = self.remove(id) {
                self.removed.push(RemovedSource {
                    batch: format!("{REPLACED}{batch}"),
                    unix_seconds,
                    folder: from.to_path_buf(),
                    entry,
                });
            }
        }
    }

    /// The oldest removal, when the next one takes its place although it can
    /// still be undone. The person is told before or as it goes.
    pub fn removal_that_must_go(&self) -> Option<Removal> {
        let mut removals = self.removals();
        (removals.len() >= REMOVALS_KEPT && removals.iter().all(|one| !one.names.is_empty()))
            .then(|| removals.pop())
            .flatten()
    }

    /// Makes room for one more: what has nothing left to undo goes first.
    fn make_room(&mut self) {
        loop {
            let removals = self.removals();
            if removals.len() < REMOVALS_KEPT {
                return;
            }
            let Some(gone) = removals
                .iter()
                .rev()
                .find(|one| one.names.is_empty())
                .or(removals.last())
            else {
                return;
            };
            self.removed.retain(|one| one.batch != gone.batch);
        }
    }

    /// Whether this removal took this entry.
    pub fn removal_took(&self, batch: &str, id: &str) -> bool {
        self.removed
            .iter()
            .any(|one| one.batch == batch && one.entry.id == id)
    }

    /// The entries a removal would put back, as they were.
    pub fn removed_entries(&self, batch: &str) -> impl Iterator<Item = &DatSourceEntry> {
        self.removed
            .iter()
            .filter(move |one| one.batch == batch)
            .map(|one| &one.entry)
    }

    /// The entry was put back another way: nothing is left to undo for it.
    pub fn forget_removed(&mut self, entry: &DatSourceEntry) {
        self.changed();
        self.removed
            .retain(|one| one.entry.id != entry.id || one.entry.path != entry.path);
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
                        switched_on: 0,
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
                removals[at].switched_on += usize::from(one.entry.enabled);
                removals[at].names.insert(0, name);
            }
        }
        removals.sort_by_key(|removal| std::cmp::Reverse(removal.unix_seconds));
        removals
    }

    /// Puts one removal back as it was, on or off. What was added since stays as it
    /// is: an entry whose path is in the list again is not put back and stays
    /// recorded, and one whose ID was given away gets a new one. Returns how
    /// many came back.
    pub fn undo_removal(&mut self, batch: &str) -> usize {
        let mut back = 0;
        for one in std::mem::take(&mut self.removed) {
            let mut entry = one.entry.clone();
            if one.batch == batch
                && batch.starts_with(REPLACED)
                && !self.entries.iter().any(|now| now.path == entry.path)
                && let Some(now) = self.get_mut(&entry.id)
            {
                let id = entry.id.clone();
                *now = entry;
                back += 1;
                // The earlier revision is whole again: what was kept of it
                // beside the newer one goes.
                let import = batch.strip_prefix(REPLACED).unwrap_or(batch);
                let origin = crate::dat::catalogue_import::older_origin(&id, import);
                self.entries
                    .retain(|entry| entry.origin.as_deref() != Some(origin.as_str()));
                continue;
            }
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

    #[test]
    fn the_oldest_removal_is_named_before_it_goes() {
        let mut registry = DatSourceRegistry::new();
        let remove = |registry: &mut DatSourceRegistry, n: usize| {
            let id = format!("dat-{n}");
            registry
                .put_back(entry(&id, &format!("/gone/{id}")))
                .unwrap();
            registry.remove_recorded(&[id], &n.to_string(), n as u64, Path::new("/gone"));
        };
        for n in 0..REMOVALS_KEPT {
            assert_eq!(registry.removal_that_must_go(), None);
            remove(&mut registry, n);
        }
        assert_eq!(registry.removal_that_must_go().unwrap().batch, "0");
        remove(&mut registry, REMOVALS_KEPT);
        assert_eq!(registry.removals().len(), REMOVALS_KEPT);
        assert!(!registry.removal_took("0", "dat-0"));

        // One with nothing left to undo goes before any that can be undone.
        registry.put_back(entry("again", "/gone/dat-7")).unwrap();
        assert_eq!(registry.removal_that_must_go(), None);
        remove(&mut registry, REMOVALS_KEPT + 1);
        assert!(!registry.removal_took("7", "dat-7"));
        assert!(registry.removal_took("1", "dat-1"));
        // Taking off nothing pushes nothing out.
        assert_eq!(
            registry.remove_recorded(&["none".into()], "x", 99, Path::new("/")),
            0
        );
        assert_eq!(registry.removals().len(), REMOVALS_KEPT);
    }
}

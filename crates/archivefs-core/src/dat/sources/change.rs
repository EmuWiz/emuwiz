//! What a worker changed in the saved catalogue list, told to a page that has
//! that list open. The page takes the change into what it knows as saved and
//! into the list being edited, so its own unsaved edits stay and can be saved.
//! One notice per save: each says which revision it was made to.
use std::path::PathBuf;

use super::{DatSourceEntry, DatSourceRegistry, DatSourcesRevision};

#[derive(Debug, Clone, PartialEq)]
pub struct ListChange {
    /// The list the change was made to. A page that knows another one reads
    /// the file again instead.
    pub before: DatSourcesRevision,
    /// The list as saved with the change.
    pub after: DatSourcesRevision,
    pub added: Vec<DatSourceEntry>,
    pub taken_out: Option<TakenOut>,
}

/// Entries taken off the list, as [`DatSourceRegistry::remove_recorded`]
/// recorded them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenOut {
    pub ids: Vec<String>,
    pub batch: String,
    pub unix_seconds: u64,
    pub folder: PathBuf,
}

impl DatSourceRegistry {
    /// Makes the same change here. An entry that is there already stays as it
    /// is: it may have been edited.
    pub fn take_up(&mut self, change: &ListChange) {
        if let Some(out) = &change.taken_out {
            self.remove_recorded(&out.ids, &out.batch, out.unix_seconds, &out.folder);
        }
        for entry in &change.added {
            if self.get(&entry.id).is_none() {
                self.entries.push(entry.clone());
            }
        }
    }
}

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
    /// Entries whose system EmuWiz filled in by itself, as saved.
    pub recognised: Vec<DatSourceEntry>,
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
        self.changed();
        if let Some(out) = &change.taken_out {
            self.remove_recorded(&out.ids, &out.batch, out.unix_seconds, &out.folder);
        }
        for entry in &change.added {
            if self.get(&entry.id).is_none() {
                self.entries.push(entry.clone());
            }
        }
        for saved in &change.recognised {
            // A system chosen here meanwhile stays.
            if let Some(entry) = self.get_mut(&saved.id)
                && entry.platform.is_none()
            {
                entry.platform = saved.platform.clone();
                entry.platform_recognised_from = saved.platform_recognised_from.clone();
                entry.recognition_receipt = saved.recognition_receipt.clone();
                entry.platform_chosen_by_person = saved.platform_chosen_by_person;
                entry.platform_from_suggestion = saved.platform_from_suggestion;
                entry.automatic_system_declined = saved.automatic_system_declined;
            }
        }
    }
}

//! The page's side of the automatic catalogue additions: an Undo takes the
//! list out again. A worker adds it (`auto_catalogues::enter_in_list`).
//! Registry only: no DAT file, game or saved result is touched.
use super::{DatSourcesPageAction, DatSourcesPageState};
use std::path::Path;

impl DatSourcesPageState {
    /// Takes the catalogue at `path` out of the list and saves.
    pub(crate) fn drop_auto_added(&mut self, path: &Path) -> bool {
        // A worker may have added it since the page read the list.
        self.take_up_background_check();
        let Some(id) = self
            .draft
            .entries()
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| entry.id.clone())
        else {
            return false;
        };
        self.apply(DatSourcesPageAction::Remove { id });
        self.save();
        true
    }
}

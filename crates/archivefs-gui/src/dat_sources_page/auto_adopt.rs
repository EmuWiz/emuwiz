//! The page's side of the automatic catalogue additions: a list the AUTODAT
//! worker registered joins the catalogue list, and an Undo takes it out
//! again. Registry only: no DAT file, game or saved result is touched.
use super::{DatSourceKind, DatSourcesPageAction, DatSourcesPageState};
use std::path::{Path, PathBuf};

impl DatSourcesPageState {
    /// Adds each catalogue file not already listed, then saves once. Returns
    /// how many were added.
    pub(crate) fn adopt_auto_added(&mut self, paths: &[PathBuf]) -> usize {
        if self.load_error.is_some() {
            return 0;
        }
        let mut added = 0;
        for path in paths {
            if self.draft.entries().iter().any(|entry| entry.path == *path) {
                continue;
            }
            self.add(path.clone(), DatSourceKind::File);
            added += 1;
        }
        if added > 0 {
            self.save();
        }
        added
    }

    /// Whether the saved catalogue list holds the catalogue at `path`.
    pub(crate) fn has_saved_catalogue(&self, path: &Path) -> bool {
        self.saved.entries().iter().any(|entry| entry.path == path)
    }

    /// Takes the catalogue at `path` out of the list and saves.
    pub(crate) fn drop_auto_added(&mut self, path: &Path) -> bool {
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

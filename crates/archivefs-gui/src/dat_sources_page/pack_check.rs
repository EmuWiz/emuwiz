//! Takes the result of the background pack check (run by the automatic
//! catalogue update's worker) into the open DAT page: the refreshed DAT lists
//! replace the saved ones, ticked groups stay, and nothing is added or
//! activated. The page's own file write is the same atomic save the manual
//! "Refresh catalogues" uses.

use super::DatSourcesPageState;
use archivefs_core::dat::tosec_release_pack::save_tosec_packs;
use archivefs_core::dat::tosec_release_pack::suggest::PackRefresh;

impl DatSourcesPageState {
    /// Adopts each refreshed list whose pack still holds the list the check
    /// started from. Returns how many packs were updated. Refuses while the
    /// page is busy or its pack file could not be read.
    pub(crate) fn apply_background_pack_refreshes(&mut self, refreshes: &[PackRefresh]) -> usize {
        if self.is_busy() || self.tosec_load_error.is_some() {
            return 0;
        }
        let mut next = self.tosec_packs.clone();
        let mut updated = 0;
        for done in refreshes {
            if let Some(pack) = next.iter_mut().find(|p| p.pack_id == done.pack.pack_id)
                && pack.dats.len() == done.before
            {
                *pack = done.pack.clone();
                updated += 1;
            }
        }
        if updated == 0 {
            return 0;
        }
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next;
                updated
            }
            Err(_) => 0,
        }
    }
}

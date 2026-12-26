//! Takes the result of the background pack check (run by the automatic
//! catalogue update's worker) into the open DAT page: the refreshed DAT lists
//! replace the saved ones, ticked groups stay, and nothing is added or
//! activated. The page's own file write is the same atomic save the manual
//! "Read my pack folders again" uses.

use super::DatSourcesPageState;
use archivefs_core::dat::tosec_release_pack::save_tosec_packs;
use archivefs_core::dat::tosec_release_pack::suggest::PackRefresh;

impl DatSourcesPageState {
    /// Adopts each refreshed list whose pack still holds the list the check
    /// started from. Returns how many packs were updated, or why none could be:
    /// the page is busy, or its pack file could not be read or saved.
    pub(crate) fn apply_background_pack_refreshes(
        &mut self,
        refreshes: &[PackRefresh],
    ) -> Result<usize, String> {
        if let Some(error) = &self.tosec_load_error {
            return Err(error.clone());
        }
        if self.is_busy() {
            return Err("other catalogue work was running".into());
        }
        let mut next = self.tosec_packs.to_vec();
        let mut updated = 0;
        for done in refreshes {
            updated += usize::from(next.iter_mut().any(|pack| done.apply_to(pack)));
        }
        if updated == 0 {
            return Ok(0);
        }
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                Ok(updated)
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

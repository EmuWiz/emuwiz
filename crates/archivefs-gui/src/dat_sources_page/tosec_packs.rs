//! The saved TOSEC packs with their page summary.
//!
//! A pack lists thousands of catalogues. Summing them up again in every frame
//! made the whole page slow to draw, so the summary is kept until the packs
//! are changed. Changing them is only possible through [`DerefMut`] or by
//! replacing the value, and both forget the summary.

use super::{PersistedTosecPack, TosecPackView, tosec_pack_view};
use std::cell::OnceCell;
use std::ops::{Deref, DerefMut};

#[derive(Default)]
pub(super) struct TosecPacks {
    packs: Vec<PersistedTosecPack>,
    summary: OnceCell<Vec<TosecPackView>>,
}

impl TosecPacks {
    /// What the page shows. Whether a pack's folder is there can change at any
    /// time, so only that is looked at each time.
    pub(super) fn view(&self) -> Vec<TosecPackView> {
        let mut view = self
            .summary
            .get_or_init(|| self.packs.iter().map(tosec_pack_view).collect())
            .clone();
        for (shown, pack) in view.iter_mut().zip(&self.packs) {
            shown.availability = pack.availability();
        }
        view
    }
}

impl From<Vec<PersistedTosecPack>> for TosecPacks {
    fn from(packs: Vec<PersistedTosecPack>) -> Self {
        Self {
            packs,
            summary: OnceCell::new(),
        }
    }
}

impl Deref for TosecPacks {
    type Target = Vec<PersistedTosecPack>;

    fn deref(&self) -> &Self::Target {
        &self.packs
    }
}

impl DerefMut for TosecPacks {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.summary.take();
        &mut self.packs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::tosec_release_pack::PackAvailability;
    use std::sync::Arc;

    #[test]
    fn the_summary_is_kept_until_the_packs_change_and_a_lost_folder_shows_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("pack");
        std::fs::create_dir(&root).unwrap();
        let mut packs = TosecPacks::from(vec![PersistedTosecPack {
            pack_id: "pack".into(),
            root_path: root.clone(),
            imported_unix_seconds: 0,
            selections: Default::default(),
            ticked_dats: Default::default(),
            away_dats: Default::default(),
            news: Vec::new(),
            dats: Vec::new(),
        }]);
        let first = packs.view();
        assert_eq!(first[0].availability, PackAvailability::Available);
        assert!(
            Arc::ptr_eq(&first[0].groups, &packs.view()[0].groups),
            "the next frame uses the same summary"
        );

        std::fs::remove_dir(&root).unwrap();
        assert_eq!(packs.view()[0].availability, PackAvailability::Missing);

        packs[0].news.push("One catalogue is new".into());
        assert_eq!(packs.view()[0].news, ["One catalogue is new"]);
    }
}

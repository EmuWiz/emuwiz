//! The saved TOSEC packs with their page summary.
//!
//! A pack lists thousands of catalogues. Summing them up again in every frame
//! made the whole page slow to draw, so the summary is kept until the packs
//! are changed. Changing them is only possible through [`DerefMut`] or by
//! replacing the value, and both forget the summary.

use super::{PersistedTosecPack, TosecPackView, tosec_pack_view};
use archivefs_core::dat::sources::{DatSourceEntry, DatSourcesRevision};
use archivefs_core::dat::tosec_release_pack::UnusableDat;
use archivefs_core::dat::tosec_release_pack::change::{PackChange, pack_change};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};

type Changes = (String, usize, Option<DatSourcesRevision>, PackChange);

#[derive(Default)]
pub(super) struct TosecPacks {
    packs: Vec<PersistedTosecPack>,
    summary: OnceCell<Vec<TosecPackView>>,
    /// Which pack is the newest, and how many of its catalogues are ticked.
    newest: OnceCell<Option<(usize, usize)>>,
    /// What using a pack changes in this state of the catalogue list.
    change: RefCell<Option<Changes>>,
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

    /// Worked out once for every state of the packs and of the list, without
    /// the catalogues that preparing the pack `left_out`.
    pub(super) fn change(
        &self,
        pack_id: &str,
        left_out: &[UnusableDat],
        list: &[DatSourceEntry],
        revision: &Option<DatSourcesRevision>,
    ) -> Option<PackChange> {
        let mut kept = self.change.borrow_mut();
        if let Some((of, without, at, change)) = kept.as_ref()
            && of == pack_id
            && *without == left_out.len()
            && at == revision
        {
            return Some(change.clone());
        }
        let pack = self.packs.iter().find(|pack| pack.pack_id == pack_id)?;
        let left: BTreeSet<_> = left_out.iter().map(|dat| &dat.relative_path).collect();
        let usable = pack
            .selected_dats()
            .filter(|dat| !left.contains(&dat.relative_path));
        let change = pack_change(pack_id, usable, list);
        *kept = Some((
            pack_id.to_string(),
            left_out.len(),
            revision.clone(),
            change.clone(),
        ));
        Some(change)
    }

    pub(super) fn newest_ticked(&self) -> Option<(&PersistedTosecPack, usize)> {
        let (index, ticked) = (*self.newest.get_or_init(|| {
            let (index, pack) = self
                .packs
                .iter()
                .enumerate()
                .max_by_key(|(_, pack)| pack.imported_unix_seconds)?;
            Some((index, pack.selected_dats().count()))
        }))?;
        Some((&self.packs[index], ticked))
    }
}

impl From<Vec<PersistedTosecPack>> for TosecPacks {
    fn from(packs: Vec<PersistedTosecPack>) -> Self {
        Self {
            packs,
            summary: OnceCell::new(),
            newest: OnceCell::new(),
            change: RefCell::default(),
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
        self.newest.take();
        self.change.take();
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

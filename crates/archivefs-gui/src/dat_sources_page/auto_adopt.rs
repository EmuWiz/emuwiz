//! The page's side of what a worker changes in the saved catalogue list while
//! the page has it open (see [`ListChange`]).
use super::DatSourcesPageState;
use super::status::undo_dropped;
use archivefs_core::dat::sources::{DatSourcesRevision, ListChange};

impl DatSourcesPageState {
    /// A worker saved this change to the catalogue list. Taken up now, or once
    /// the page's own work is done; when it does not follow from the list this
    /// page knows, the file is read again as after any background check.
    /// Identification looks again once, after [`Self::list_changes_over`].
    pub(crate) fn hand_over_change(&mut self, change: ListChange) {
        self.more_list_changes = true;
        self.list_changes.push(change);
        self.take_up_list_changes();
        if !self.list_changes.is_empty() {
            crate::dat_catalogue_picker::note_check_finished(&self.config_path);
        }
    }

    /// The worker is done: whatever number of lists it changed, the library is
    /// read again once. False when this page does not ask for that: it was
    /// opened after the changes were saved, so it saw none.
    pub(crate) fn list_changes_over(&mut self) -> bool {
        let asked = self.identity_enrichment_generation;
        self.more_list_changes = false;
        self.signal_list_changes();
        self.identity_enrichment_generation != asked || !self.list_changes.is_empty()
    }

    /// The changes still waiting, each by the list it saved.
    pub(super) fn waiting_changes(&self) -> Vec<DatSourcesRevision> {
        (self.list_changes.iter())
            .map(|change| change.after.clone())
            .collect()
    }

    /// The file was read again, and the changes `waiting` before that are in
    /// it. One that was handed over during the reading may not be.
    pub(super) fn list_changes_read(&mut self, waiting: &[DatSourcesRevision]) {
        let all = self.list_changes.len();
        self.list_changes
            .retain(|change| !waiting.contains(&change.after));
        self.list_changed |= self.list_changes.len() != all;
        self.signal_list_changes();
    }

    fn signal_list_changes(&mut self) {
        if self.list_changed && !self.more_list_changes && self.list_changes.is_empty() {
            self.list_changed = false;
            self.identity_enrichment_generation += 1;
        }
    }

    /// Takes up the changes in the order they were saved, which is not always
    /// the order they arrive in. Edits that are not saved stay, and stay
    /// unsaved.
    pub(super) fn take_up_list_changes(&mut self) -> bool {
        if self.list_changes.is_empty() || self.is_busy() {
            return false;
        }
        let mut changed = false;
        while let Some(next) = self
            .list_changes
            .iter()
            .position(|change| self.saved_revision.as_ref() == Some(&change.before))
        {
            let change = self.list_changes.remove(next);
            if change.taken_out.is_some()
                && let Some(dropped) = self.saved.removal_that_must_go()
            {
                self.status_counts.said = Some(undo_dropped(&dropped));
            }
            let before = self.saved.clone();
            let mut saved = before.clone();
            saved.take_up(&change);
            self.draft.take_up(&change);
            self.saved = saved;
            self.update_all.coverage_outdated = true;
            self.list_changed = true;
            self.saved_revision = Some(change.after);
            self.remember_way_back(&before);
            for id in change.taken_out.iter().flat_map(|out| &out.ids) {
                self.forget_source(id);
            }
            // A save refused because of this change works now.
            if matches!(self.save_state, super::DatSaveState::Failed(_)) {
                self.save_state = super::DatSaveState::Idle;
            }
            changed = true;
        }
        let known = self.saved_revision.clone();
        self.list_changes
            .retain(|change| known.as_ref() != Some(&change.after));
        self.signal_list_changes();
        changed
    }
}

#[cfg(test)]
impl DatSourcesPageState {
    /// Presses Undo on the card and waits for its answer. The page itself is
    /// told by its next poll.
    pub(crate) fn undo_auto_added(&mut self, journal: &std::path::Path, key: &str) -> String {
        let context = eframe::egui::Context::default();
        let list = self.config_path.clone();
        self.auto_card
            .start_undo(journal, &list, key.to_string(), &context);
        let said = self.auto_card.message().map(str::to_string);
        let start = std::time::Instant::now();
        while self.auto_card.message() == said.as_deref() {
            assert!(start.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(2));
            self.poll();
        }
        self.auto_card.message().unwrap_or_default().to_string()
    }

    pub(crate) fn knows(&self, path: &std::path::Path) -> bool {
        self.draft.entries().iter().any(|entry| entry.path == path)
    }
}

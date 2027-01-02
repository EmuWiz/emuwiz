//! Makes the list of History away from the window.
//!
//! One rename of many thousand games is one entry made of every file it
//! touched, and the list is made again each time the history or the library
//! was read. On a large history that took a second, and the window stood still
//! for it. The list shown before stays until the new one is there.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rename_apply::RenameTransaction;
use archivefs_core::dat::rename_apply::seal::JournalEvidence;

use super::backend::DuplicateRepairRecord;
use super::history_view::{HistoryEntry, HistorySources, build_entries, fingerprint};
use super::library::Library;

/// A list that a worker can read while the window keeps it. Changing it while
/// it is being read changes a copy.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shared<T>(Arc<Vec<T>>);

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T> From<Vec<T>> for Shared<T> {
    fn from(list: Vec<T>) -> Self {
        Self(Arc::new(list))
    }
}

impl<T> FromIterator<T> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        items.into_iter().collect::<Vec<T>>().into()
    }
}

impl<T> Deref for Shared<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        Arc::make_mut(&mut self.0)
    }
}

/// What a list is made from.
pub(super) struct Inputs {
    quarantine: Shared<DuplicateRepairRecord>,
    playing_library: Shared<RenameTransaction>,
    organisation: Shared<RenameTransaction>,
    mame: Vec<RenameTransaction>,
    evidence: Shared<JournalEvidence>,
    library: Arc<Library>,
}

impl Inputs {
    fn entries(&self) -> Vec<HistoryEntry> {
        let sources = HistorySources {
            quarantine: &self.quarantine,
            playing_library: &self.playing_library,
            organisation: &self.organisation,
            mame: &self.mame,
            evidence: &self.evidence,
        };
        build_entries(&sources, Some(&self.library))
    }
}

pub(super) struct Building {
    answer: Receiver<Vec<HistoryEntry>>,
    key: u64,
    library: Arc<Library>,
}

impl super::App {
    /// Nothing of the history can be shown yet, and that is no answer.
    pub(super) fn history_not_there_yet(&self) -> bool {
        !self.repair_history_read
            || (self.history_building.is_some() && self.history_view.entries.is_empty())
    }

    /// Makes the list again only when the receipts or the library changed.
    /// No filesystem access: what followed each rename is read by
    /// [`super::history_follow`], away from the window too.
    pub(super) fn refresh_history_model(&mut self) {
        if let Some(building) = self.history_building.take() {
            match building.answer.try_recv() {
                Ok(entries) => super::frame_watch::timed("history: take the list", || {
                    self.history_built(entries, building.key, building.library);
                }),
                // One at a time: what changed since is made after it.
                Err(TryRecvError::Empty) => {
                    self.history_building = Some(building);
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.history_build_failed(building.key, building.library);
                }
            }
        }
        let key = fingerprint(
            &HistorySources {
                quarantine: &self.repair_history,
                playing_library: &self.playing_library_history,
                organisation: &self.canonical_organisation_history,
                mame: &self.organisation.mame_reconstruction.history,
                evidence: &self.journal_evidence,
            },
            self.library.games.len(),
        )
        .wrapping_add(archivefs_core::dat::rom_organisation::by_name_follow::changes());
        if self.history_view.is_built_for(key, &self.library) {
            return;
        }
        // Tests look at the finished list.
        if cfg!(test) {
            let entries = self.history_inputs().entries();
            return self.history_built(entries, key, self.library.clone());
        }
        self.start_history_build(key);
    }

    fn history_inputs(&self) -> Inputs {
        Inputs {
            quarantine: self.repair_history.clone(),
            playing_library: self.playing_library_history.clone(),
            organisation: self.canonical_organisation_history.clone(),
            mame: self.organisation.mame_reconstruction.history.clone(),
            evidence: self.journal_evidence.clone(),
            library: self.library.clone(),
        }
    }

    pub(super) fn start_history_build(&mut self, key: u64) {
        let inputs = super::frame_watch::timed("history: hand over", || self.history_inputs());
        let library = self.library.clone();
        let (sender, answer) = channel();
        let started = std::thread::Builder::new()
            .name("history-list".into())
            .spawn(move || {
                let _ = sender.send(inputs.entries());
            });
        match started {
            Ok(_) => {
                self.history_building = Some(Building {
                    answer,
                    key,
                    library,
                });
            }
            Err(_) => self.history_build_failed(key, library),
        }
    }

    /// Said where a history that cannot be read is said, with its "Try again".
    fn history_build_failed(&mut self, key: u64, library: Arc<Library>) {
        self.history_view.mark_built(key, library);
        self.repair_history_failed = Some("the list could not be made".into());
    }

    fn history_built(&mut self, mut entries: Vec<HistoryEntry>, key: u64, library: Arc<Library>) {
        let journals = self.canonical_organisation.journal_dir();
        let journals: Option<PathBuf> = if journals.as_os_str().is_empty() && !cfg!(test) {
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir().ok()
        } else {
            (!journals.as_os_str().is_empty()).then(|| journals.to_path_buf())
        };
        if let Some(journals) = journals {
            self.history_follow.list_changed(
                &mut entries,
                &self.canonical_organisation_history,
                &journals,
            );
            #[cfg(test)]
            self.history_follow.finish(&mut entries);
        }
        let previous = self.history_view.take_up(entries);
        self.history_view.mark_built(key, library);
        // Letting go of a large list takes time as well.
        let _ = std::thread::Builder::new()
            .name("history-list-old".into())
            .spawn(move || drop(previous));
    }

    /// Waits for the list being made; the next refresh takes it.
    #[cfg(test)]
    pub(super) fn wait_history_build(&mut self) {
        if let Some(building) = self.history_building.as_mut() {
            let entries = building.answer.recv().unwrap();
            let (sender, answer) = channel();
            sender.send(entries).unwrap();
            building.answer = answer;
        }
    }
}

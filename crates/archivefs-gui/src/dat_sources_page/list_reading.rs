//! Reads the saved catalogue list again after a background step changed it.
//!
//! A list of some thousand catalogues takes a second and more to read, and
//! background steps change it several times in a row: read on the window's
//! thread, the window stood still each time. So it is read on a thread of its
//! own, and what was read is taken only when the page still holds the list it
//! held when the reading began.

use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError};

use archivefs_core::dat::sources::{
    DatSourceRegistry, DatSourcesRevision, load_dat_sources_config_with_revision,
};

use super::{DatSaveState, DatSourcesPageState};

/// The list as it was read: once for the page's saved list, once for its draft.
pub(super) struct ListRead {
    saved: DatSourceRegistry,
    draft: DatSourceRegistry,
    problems: Vec<String>,
    revision: DatSourcesRevision,
}

impl ListRead {
    pub(super) fn of(config_path: &Path) -> Result<Box<Self>, String> {
        let (config, revision) = load_dat_sources_config_with_revision(config_path)
            .map_err(|error| error.to_string())?;
        let (saved, problems) = DatSourceRegistry::from_config(&config);
        Ok(Box::new(Self {
            draft: saved.clone(),
            saved,
            problems,
            revision,
        }))
    }
}

/// A reading at work, and what the page knew when it began.
pub(super) struct ListReading {
    answer: Receiver<Result<Box<ListRead>, String>>,
    generation: u64,
    held: Option<DatSourcesRevision>,
    /// The changes that waited then: they were saved, so the reading has them.
    waiting: Vec<DatSourcesRevision>,
}

impl DatSourcesPageState {
    /// Begins to read the list for the background check `generation`.
    pub(super) fn start_list_reading(&mut self, generation: u64) {
        let config_path = self.config_path.clone();
        let (sender, answer) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-list".into())
            .spawn(move || {
                let _ = sender.send(ListRead::of(&config_path));
            });
        match spawned {
            Ok(_) => {
                self.list_reading = Some(ListReading {
                    answer,
                    generation,
                    held: self.saved_revision.clone(),
                    waiting: self.waiting_changes(),
                });
            }
            Err(error) => {
                self.seen_check_generation = generation;
                self.load_error = Some(format!("The catalogue list could not be read: {error}"));
            }
        }
    }

    /// Takes over what was read; true when the page changed. When the page has
    /// work or edits of its own by now, or saved the list itself, the answer is
    /// dropped. The check then still counts as not taken up, and the list is
    /// read again.
    pub(super) fn poll_list_reading(&mut self) -> bool {
        let Some(reading) = self.list_reading.as_ref() else {
            return false;
        };
        let read = match reading.answer.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(read) => read,
            Err(TryRecvError::Disconnected) => {
                Err("The catalogue list could not be read.".to_string())
            }
        };
        let Some(reading) = self.list_reading.take() else {
            return false;
        };
        if self.is_dirty() || self.is_busy() || self.saved_revision != reading.held {
            return false;
        }
        self.seen_check_generation = reading.generation;
        let signalled = self.identity_enrichment_generation;
        // What a catalogue says about itself makes its system certain: the
        // reconcile that follows this sets it.
        let told = match &read {
            Ok(read) => !same_headers(&self.saved, &read.saved),
            Err(_) => false,
        };
        self.take_list(read, &reading.waiting);
        if told {
            self.signal_identification_since(signalled);
        }
        true
    }

    pub(super) fn take_list(
        &mut self,
        read: Result<Box<ListRead>, String>,
        waiting: &[DatSourcesRevision],
    ) {
        match read {
            Ok(read) => {
                self.take_saved(read.saved);
                self.saved_revision = Some(read.revision);
                self.list_changes_read(waiting);
                self.draft = read.draft;
                self.load_problems = read.problems;
                self.load_error = None;
                self.save_state = DatSaveState::Idle;
                // Undo is read from the saved receipts, so it stays
                // available after a reload.
                self.recognition_message = None;
            }
            Err(error) => self.load_error = Some(error),
        }
    }

    /// Waits until the answer is there; [`Self::poll_list_reading`] takes it.
    #[cfg(test)]
    pub(super) fn wait_list_reading(&mut self) {
        if let Some(reading) = self.list_reading.as_mut()
            && let Ok(read) = reading.answer.recv()
        {
            let (sender, answer) = std::sync::mpsc::channel();
            sender.send(read).unwrap();
            reading.answer = answer;
        }
    }
}

/// Whether every catalogue says the same about itself in both lists.
fn same_headers(one: &DatSourceRegistry, other: &DatSourceRegistry) -> bool {
    let of = |list: &DatSourceRegistry| -> Vec<_> {
        list.entries()
            .iter()
            .filter_map(|entry| Some((entry.id.clone(), entry.health.current_header()?.clone())))
            .collect()
    };
    of(one) == of(other)
}

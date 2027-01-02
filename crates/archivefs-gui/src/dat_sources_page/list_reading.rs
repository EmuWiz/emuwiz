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
    save_dat_sources_config_if_unchanged,
};

use super::{DatSaveState, DatSourcesPageState};

const NOT_FINISHED: &str = "the save did not finish";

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

/// What the page knew of the list when a worker began.
#[derive(Clone)]
pub(super) struct Known {
    held: Option<DatSourcesRevision>,
    /// The changes that waited then: they were saved, so a reading after that
    /// has them.
    waiting: Vec<DatSourcesRevision>,
}

impl Known {
    /// For a worker that changed the list itself: the list as it is now.
    pub(super) fn read_now(self, config_path: &Path) -> ReadByWorker {
        ReadByWorker {
            read: ListRead::of(config_path),
            known: self,
        }
    }
}

/// The list as a worker left it, read by that worker.
pub(super) struct ReadByWorker {
    known: Known,
    read: Result<Box<ListRead>, String>,
}

/// A reading at work, and what the page knew when it began.
pub(super) struct ListReading {
    answer: Receiver<Result<Box<ListRead>, String>>,
    generation: u64,
    known: Known,
}

impl DatSourcesPageState {
    pub(super) fn list_known(&self) -> Known {
        Known {
            held: self.saved_revision.clone(),
            waiting: self.waiting_changes(),
        }
    }

    /// Takes over the list a worker read after its own work. Read again here
    /// when there is none, or when the page saved or read the list meanwhile.
    pub(super) fn take_list_of_worker(&mut self, by_worker: Option<ReadByWorker>) {
        if self.is_busy() {
            return;
        }
        match by_worker {
            Some(done) if done.known.held == self.saved_revision => {
                self.take_list(done.read, &done.known.waiting);
            }
            _ => self.reload_setup(),
        }
    }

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
                    known: self.list_known(),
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
        if self.is_dirty() || self.is_busy() || self.saved_revision != reading.known.held {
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
        self.take_list(read, &reading.known.waiting);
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

    /// The list as an activation or its Undo left it, whatever the page holds;
    /// what follows from it is told by the caller.
    pub(super) fn take_list_as_it_is(&mut self, by_worker: ReadByWorker) -> Result<(), String> {
        let read = if by_worker.known.held == self.saved_revision {
            by_worker.read
        } else {
            ListRead::of(&self.config_path)
        }?;
        self.saved = read.saved;
        self.update_all.coverage_outdated = true;
        self.saved_revision = Some(read.revision);
        self.draft = read.draft;
        self.load_problems = read.problems;
        Ok(())
    }

    /// Saves the draft on a worker, and then lets identification look again.
    /// The list is refused as by any save when its file changed meanwhile.
    pub(super) fn save_in_background(&mut self) {
        self.start_list_saving();
        // A test sees the list as it is once the worker is through.
        if cfg!(test) {
            self.end_list_saving();
        }
    }

    pub(super) fn start_list_saving(&mut self) {
        let Some(revision) = (self.saved_revision.clone()).filter(|_| self.load_error.is_none())
        else {
            let signalled = self.identity_enrichment_generation;
            self.save();
            return self.signal_identification_since(signalled);
        };
        let (next, config_path) = (self.draft.clone(), self.config_path.clone());
        let (sender, answer) = std::sync::mpsc::channel();
        let list = next.clone();
        let spawned = std::thread::Builder::new()
            .name("catalogue-list-save".into())
            .spawn(move || {
                let saved = save_dat_sources_config_if_unchanged(
                    &config_path,
                    &revision,
                    &list.to_config(),
                );
                let _ = sender.send(saved.map_err(|error| error.to_string()));
            });
        match spawned {
            Ok(_) => self.list_saving = Some(ListSaving { answer, next }),
            Err(error) => self.save_state = DatSaveState::Failed(error.to_string()),
        }
    }

    pub(super) fn poll_list_saving(&mut self) -> bool {
        let Some(saving) = self.list_saving.as_ref() else {
            return false;
        };
        let answer = match saving.answer.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(answer) => answer,
            Err(TryRecvError::Disconnected) => Err(NOT_FINISHED.to_string()),
        };
        self.list_saved(answer);
        true
    }

    /// The person saves now: first the save that is at work ends.
    pub(super) fn end_list_saving(&mut self) {
        if let Some(saving) = self.list_saving.as_ref() {
            let answer = saving.answer.recv();
            self.list_saved(answer.unwrap_or_else(|_| Err(NOT_FINISHED.to_string())));
        }
    }

    fn list_saved(&mut self, answer: Result<DatSourcesRevision, String>) {
        let Some(saving) = self.list_saving.take() else {
            return;
        };
        let signalled = self.identity_enrichment_generation;
        let result = answer.map(|revision| self.saved_revision = Some(revision));
        self.registry_saved(saving.next, &[], result);
        self.signal_identification_since(signalled);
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

/// A save at work, and the list it saves.
pub(super) struct ListSaving {
    answer: Receiver<Result<DatSourcesRevision, String>>,
    next: DatSourceRegistry,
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

//! Background form of the TOSEC pack import and staging.
//!
//! Unpacking a pack ZIP, listing and hashing thousands of catalogue files, and
//! staging the selected ones are all slow disk work. They run on one worker
//! thread; the window only starts the job and later applies its result, so a
//! multi-gigabyte pack never freezes the page. Nothing here reads or changes a
//! game file; the staged snapshot still needs an explicit activation.
use super::list_reading::ReadByWorker;
use super::*;
use archivefs_core::dat::tosec_release_pack as tosec;
use archivefs_core::dat::tosec_release_pack::attempts::{self, AttemptState};
use archivefs_core::dat::tosec_release_pack::progress::{PackProgress, PackStep};
use archivefs_core::source_availability::{Bounded, StorageWatch};

/// What a finished unpack + inventory hands back to the window thread.
pub(super) struct Prepared {
    extracted: Option<tosec::unfinished::UnfinishedCopy>,
    pub(super) inventory: tosec::TosecPackInventory,
    /// Packs whose own folder is no longer there: the same release imported
    /// again takes their place.
    pub(super) gone: BTreeSet<String>,
    owned: BTreeSet<String>,
    owned_formats: super::update_all::OwnedFormats,
    /// Tick what suits the library and stage it, or leave that to the person.
    one_step: bool,
}

type Staged = Result<(TosecManagedCandidate, tosec::TosecSnapshotPreview), String>;

/// What a finished activation did, for the notice and the pack list.
pub(super) struct Activated {
    pack_id: String,
    outcome: tosec::TosecRegistrationOutcome,
    replaced: tosec::SupersedeOutcome,
    /// Ticked catalogues that preparing the pack left out.
    left_out: Vec<tosec::UnusableDat>,
    older_packs: Vec<String>,
    /// The verified games before it were noted, to compare with.
    noted: bool,
}

type NoIntroStagedParts = Result<
    (
        NoIntroPackImportReport,
        Option<NoIntroPackComparison>,
        Option<NoIntroPackDelta>,
    ),
    String,
>;

pub(super) enum TosecJobResult {
    Prepared(Box<Result<Prepared, tosec::TosecPackError>>),
    /// Every catalogue of the import is in a pack the person already has.
    AlreadyHave {
        catalogues: usize,
        imported_unix_seconds: u64,
    },
    /// The person cancelled an import; nothing of it was kept.
    Cancelled,
    Refreshed(super::update_all::RefreshedPacks),
    Activated(Box<Result<Activated, String>>, ReadByWorker),
    /// An earlier release is in use again, and what that did to the list.
    RolledBack(
        Box<Result<tosec::TosecRegistrationOutcome, String>>,
        ReadByWorker,
    ),
    /// What the person chose to add is this.
    Recognised {
        path: PathBuf,
        what: Result<super::add_any::Added, String>,
    },
    /// Every list in the folder or ZIP the person chose.
    ListsRead {
        path: PathBuf,
        read: Box<Result<archivefs_core::dat::catalogue_import::ListsRead, String>>,
    },
    NoIntroStaged(Box<NoIntroStagedParts>),
    /// With the systems in the library, read there: opening it can wait.
    NoIntroActivated(Box<Result<(NoIntroPackActivationReport, BTreeSet<String>), String>>),
    /// The pack used before is in use again.
    NoIntroRolledBack(Box<Result<NoIntroPackActivationReport, String>>),
    Staged {
        from_import: bool,
        result: Box<Staged>,
    },
}

pub(super) struct RunningTosecJob {
    pub(super) detail: String,
    /// Where stopping is safe at any moment: raised by Cancel.
    pub(super) cancel: Option<Arc<AtomicBool>>,
    /// The person's Cancel is noted, so that closing now does not undo it.
    cancel_noted: bool,
    /// How far a pack that is being read has come.
    progress: Option<Arc<PackProgress>>,
    messages: Receiver<TosecJobResult>,
    /// It changes the catalogue list: no edit may be made meanwhile.
    uses_pack: bool,
}

impl RunningTosecJob {
    /// What it is doing now, how many are done, and of how many if known.
    pub(super) fn now(&self) -> (String, usize, Option<usize>) {
        let Some(progress) = &self.progress else {
            let step = self.detail.split(". ").next().unwrap_or_default();
            return (step.trim_end_matches('.').to_string(), 0, None);
        };
        let (step, done, total) = progress.now();
        let step = match step {
            PackStep::Starting => "looking for it",
            PackStep::Unpacking => "unpacking files",
            PackStep::ReadingCatalogues => "reading catalogues",
            PackStep::ComparingWithLibrary => "looking at which systems you have",
        };
        (step.into(), done, total)
    }
}

/// Clears what an import that was interrupted (EmuWiz was closed) left behind.
/// Nothing is cleared when the saved packs cannot be read.
pub(super) fn clear_interrupted_imports(packs_path: &Path) {
    let Ok(parent) = archivefs_core::app_dirs::data_path("tosec_pack_zips") else {
        return;
    };
    let Ok(packs) = archivefs_core::dat::tosec_release_pack::load_tosec_packs(packs_path) else {
        return;
    };
    let registered: Vec<PathBuf> = packs.into_iter().map(|pack| pack.root_path).collect();
    let _ = tosec::unfinished::clear_unfinished(&parent, &registered);
}

/// Whether the ZIP or folder is there and its drive answers; on the worker.
fn source_answers(storage: &StorageWatch, source: &Path) -> Result<(), tosec::TosecPackError> {
    let why = match storage.stat_waiting(source, true) {
        Bounded::Answered(_) => return Ok(()),
        Bounded::Absent => "it is not there now",
        Bounded::Unreadable(_) => "it cannot be read",
        _ => "the drive it is on does not answer",
    };
    Err(tosec::TosecPackError::Unreadable(format!(
        "{} was not imported: {why}.",
        source.display()
    )))
}

/// Unpacks (for a ZIP), lists and checks a pack. Removes what it unpacked
/// when nothing is imported; what an interruption leaves is marked.
pub(super) fn prepare_pack(
    source: PathBuf,
    unpack_into: Option<PathBuf>,
    installed: &[PersistedTosecPack],
    database_path: Option<PathBuf>,
    one_step: bool,
    progress: &PackProgress,
) -> TosecJobResult {
    // Before unpacking: the new copy gets the folder name of a deleted one, and
    // would make that one look as if it were still there.
    let gone: BTreeSet<String> = installed
        .iter()
        .filter(|pack| {
            matches!(
                StorageWatch::shared().stat_waiting(&pack.root_path, true),
                Bounded::Absent
            )
        })
        .map(|pack| pack.pack_id.clone())
        .collect();
    let cancelled = || progress.cancelled();
    let (root, extracted, unpacked) = match unpack_into {
        Some(parent) => match tosec::suggest::unpack_pack_zip(&source, &parent, progress) {
            Ok((copy, count)) => (copy.folder().to_path_buf(), Some(copy), Some(count)),
            Err(_) if cancelled() => return TosecJobResult::Cancelled,
            Err(error) => return refused(error),
        },
        None => (source, None, None),
    };
    // Ends without importing: only the folder this import unpacked goes.
    let end = |extracted: Option<tosec::unfinished::UnfinishedCopy>, result: TosecJobResult| {
        if let Some(copy) = extracted {
            copy.discard();
        }
        result
    };
    if cancelled() {
        return end(extracted, TosecJobResult::Cancelled);
    }
    let inventory = match tosec::inventory_with_progress(&root, unpacked, progress) {
        Ok(inventory) => inventory,
        Err(_) if cancelled() => return end(extracted, TosecJobResult::Cancelled),
        Err(error) => return end(extracted, refused(error)),
    };
    // Before anything about the library is read: the same pack again needs none
    // of it, and is answered from the contents just listed.
    if inventory.incomplete_reason().is_none()
        && inventory.unreadable_dats.is_empty()
        && let Some(have) = installed.iter().find(|pack| {
            !gone.contains(&pack.pack_id)
                && tosec::suggest::same_catalogues(&inventory.dats, &pack.dats)
        })
    {
        return end(
            extracted,
            TosecJobResult::AlreadyHave {
                catalogues: have.dats.len(),
                imported_unix_seconds: have.imported_unix_seconds,
            },
        );
    }
    if cancelled() {
        return end(extracted, TosecJobResult::Cancelled);
    }
    progress.begin(PackStep::ComparingWithLibrary, None);
    let owned = super::update_all::owned_platforms(database_path.as_deref());
    let owned_formats =
        super::update_all::owned_formats(database_path.as_deref(), &owned, &progress.cancel);
    if cancelled() {
        return end(extracted, TosecJobResult::Cancelled);
    }
    TosecJobResult::Prepared(Box::new(Ok(Prepared {
        extracted,
        inventory,
        gone,
        owned,
        owned_formats,
        one_step,
    })))
}

pub(super) fn refused(error: tosec::TosecPackError) -> TosecJobResult {
    TosecJobResult::Prepared(Box::new(Err(error)))
}

/// What an import of a pack the person already has says.
pub(super) fn already_have_text(catalogues: usize, imported_unix_seconds: u64) -> String {
    let at = format_unix_timestamp(imported_unix_seconds);
    let when = match at.split_once(' ') {
        Some((date, _)) if imported_unix_seconds > 0 => format!(", imported on {date}"),
        _ => String::new(),
    };
    format!(
        "You already have this pack. Nothing to import. All {catalogues} catalogues are the same as in the pack you have{when}."
    )
}

impl DatSourcesPageState {
    /// Starts a one-step pack import (a ZIP or an extracted folder) off the
    /// window thread.
    pub(super) fn start_pack_import(&mut self, source: PathBuf) {
        self.start_pack_read(source, true, false);
    }

    /// Imports an extracted release folder without ticking anything new, as
    /// an import noted by an earlier version is repeated.
    #[cfg(test)]
    pub(super) fn start_pack_folder_import(&mut self, root: PathBuf) {
        self.start_pack_read(root, false, false);
    }

    /// `by_itself`: nobody pressed anything for it. Nothing here touches the
    /// file or its drive: a drive that hangs must not hold the window up.
    pub(super) fn start_pack_read(&mut self, source: PathBuf, one_step: bool, by_itself: bool) {
        self.tosec_action_error = None;
        if self.tosec_load_error.is_some() {
            self.tosec_action_error = Some(
                "Not changing TOSEC release packs: existing pack configuration could not be read."
                    .to_string(),
            );
            return;
        }
        if self.is_busy() {
            self.tosec_action_error =
                Some("Wait for the running catalogue operation to finish first.".to_string());
            return;
        }
        let database_path = self.database_path.clone();
        let installed = self.tosec_packs.to_vec();
        let packs_path = self.tosec_packs_path.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let asked = Arc::clone(&cancel);
        let progress = Arc::new(PackProgress::new(Arc::clone(&cancel)));
        let reading = Arc::clone(&progress);
        let storage = self.storage.clone();
        let importing = source.clone();
        let spawned = std::thread::Builder::new()
            .name("tosec-pack-import".to_string())
            .spawn(move || {
                let there = source_answers(&storage, &source);
                let key = there.is_ok().then(|| attempts::file_key(&source)).flatten();
                // Before anything is read, so that an import the program ends
                // in the middle of is known at the next start.
                let noted = attempts::begin(&packs_path, &source, key, one_step, by_itself);
                if asked.load(Ordering::Relaxed) {
                    // Cancelled before the note was there.
                    let _ = attempts::cancelled(&packs_path, &source, None);
                }
                let refuse = |error| {
                    let _ = sender.send(refused(error));
                };
                if let Err(error) = there {
                    return refuse(error);
                }
                if by_itself && let Err(error) = noted {
                    // It could not be told apart from one that never ran, and
                    // would start again and again.
                    return refuse(tosec::TosecPackError::Unreadable(format!(
                        "The catalogue pack {} was not imported by itself: EmuWiz could not save a note about it ({error}).",
                        source.display()
                    )));
                }
                let parent = if source.is_file() {
                    let parent = archivefs_core::app_dirs::data_path("tosec_pack_zips")
                        .and_then(|dir| {
                            std::fs::create_dir_all(&dir)?;
                            Ok(dir)
                        });
                    match parent {
                        Ok(parent) => {
                            clear_interrupted_imports(&packs_path);
                            Some(parent)
                        }
                        Err(error) => {
                            return refuse(tosec::TosecPackError::Unreadable(error.to_string()));
                        }
                    }
                } else {
                    None
                };
                let _ = sender.send(prepare_pack(
                    source,
                    parent,
                    &installed,
                    database_path,
                    one_step,
                    &reading,
                ));
            });
        if spawned.is_err() {
            self.tosec_action_error = Some("Could not start the import.".to_string());
            return;
        }
        self.update_all.importing = Some(importing);
        self.tosec_job = Some(RunningTosecJob {
            detail: "Unpacking and reading the catalogue pack. The window stays usable."
                .to_string(),
            cancel: Some(cancel),
            cancel_noted: false,
            progress: Some(progress),
            messages,
            uses_pack: false,
        });
    }

    /// Stages a pack's ticked groups off the window thread. `skip_verify` is
    /// for a pack whose listing was made moments ago by the same job.
    pub(super) fn start_tosec_stage(
        &mut self,
        pack_id: &str,
        skip_verify: bool,
        from_import: bool,
    ) {
        self.tosec_action_error = None;
        self.tosec_last_apply = None;
        self.tosec_managed_error = None;
        self.tosec_managed_preview = None;
        self.tosec_managed_staged = None;
        if self.is_busy() || self.tosec_load_error.is_some() || self.load_error.is_some() {
            self.tosec_action_error = Some(
                "Cannot stage TOSEC selections while a catalogue operation is running or the local catalogue list could not be read."
                    .to_string(),
            );
            return;
        }
        if self.has_unsaved_edits() {
            return;
        }
        let Some(pack) = self
            .tosec_packs
            .iter()
            .find(|pack| pack.pack_id == pack_id)
            .cloned()
        else {
            return;
        };
        if pack.selected_dats().next().is_none() {
            return;
        }
        let store = match self.tosec_managed_store() {
            Ok(store) => store,
            Err(error) => {
                self.tosec_managed_error = Some(error.clone());
                self.tosec_action_error = Some(error);
                return;
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let config_path = self.config_path.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tosec-pack-stage".to_string())
            .spawn(move || {
                let result = (|| -> Staged {
                    if !skip_verify {
                        tosec::verify_persisted_pack_is_complete(&pack)?;
                    }
                    let mut candidate = store
                        .stage_saved_pack(&pack, now)
                        .map_err(|error| error.to_string())?;
                    candidate
                        .look_up_catalogues_in_use(&config_path)
                        .map_err(|error| error.to_string())?;
                    let preview = store
                        .preview_activation(&candidate)
                        .map_err(|error| error.to_string())?;
                    Ok((candidate, preview))
                })();
                let _ = sender.send(TosecJobResult::Staged {
                    from_import,
                    result: Box::new(result),
                });
            });
        if spawned.is_err() {
            self.tosec_action_error = Some("Could not start preparing the catalogues.".to_string());
            return;
        }
        self.ticks_changed = false;
        self.tosec_job = Some(RunningTosecJob {
            detail: "Preparing the selected catalogues. The window stays usable.".to_string(),
            cancel: None,
            cancel_noted: false,
            progress: None,
            messages,
            uses_pack: false,
        });
    }

    pub(super) fn takes_pack_into_use(&self) -> bool {
        self.tosec_job.as_ref().is_some_and(|job| job.uses_pack)
    }

    /// Refuses, with the reason: the list is read again afterwards, and edits
    /// that are not saved would be lost.
    pub(super) fn has_unsaved_edits(&mut self) -> bool {
        let unsaved = self.is_dirty();
        if unsaved {
            self.tosec_action_error = Some(
                "Save or revert local DAT source edits before applying TOSEC selections, so no local changes are lost."
                    .to_string(),
            );
        }
        unsaved
    }

    /// Runs `work` on a named worker; the window applies its result later.
    pub(super) fn start_tosec_worker(
        &mut self,
        detail: &str,
        work: impl FnOnce() -> TosecJobResult + Send + 'static,
    ) {
        if self.is_busy() {
            self.tosec_action_error =
                Some("Wait for the running catalogue operation to finish first.".to_string());
            self.no_intro_action_error = self.tosec_action_error.clone();
            return;
        }
        let (sender, messages) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-work".to_string())
            .spawn(move || {
                let _ = sender.send(work());
            });
        if spawned.is_err() {
            self.tosec_action_error = Some("Could not start the catalogue work.".to_string());
            return;
        }
        self.tosec_job = Some(RunningTosecJob {
            detail: detail.to_string(),
            cancel: None,
            cancel_noted: false,
            progress: None,
            messages,
            uses_pack: false,
        });
    }

    /// Activates the staged TOSEC snapshot off the window thread. A newer
    /// release of a pack that is already registered replaces the older pack's
    /// registrations (carrying over its on/off, priority and platform choices),
    /// after a dated copy of the catalogue list is kept for Undo.
    pub(super) fn start_tosec_activation(&mut self, pack_id: &str) {
        self.tosec_action_error = None;
        self.tosec_managed_error = None;
        if self.has_unsaved_edits() {
            return;
        }
        if self.is_busy() {
            self.tosec_action_error =
                Some("Wait for the running catalogue operation to finish first.".to_string());
            return;
        }
        if self.tosec_managed_reading.is_some() {
            self.tosec_action_error =
                Some("EmuWiz is still reading the pack in use. Try again in a moment.".to_string());
            return;
        }
        let Some(candidate) = self.tosec_managed_staged.clone() else {
            self.tosec_action_error = Some(
                "Add the selected catalogues and review the preview before you start using them."
                    .to_string(),
            );
            return;
        };
        if candidate.snapshot.pack_id != pack_id {
            self.tosec_action_error = Some("The prepared TOSEC pack no longer matches this selection. Add the selected catalogues again.".to_string());
            return;
        }
        let expected_active = self
            .tosec_managed_view
            .active_sha256
            .as_deref()
            .map(str::to_string);
        let older_packs: Vec<String> =
            match self.tosec_packs.iter().find(|pack| pack.pack_id == pack_id) {
                Some(new_pack) => self
                    .tosec_packs
                    .iter()
                    .filter(|old| {
                        old.pack_id != pack_id
                            && matches!(
                                tosec::suggest::compare_pack_dats(&new_pack.dats, &old.dats),
                                tosec::suggest::PackRelation::Update { .. }
                            )
                    })
                    .map(|old| old.pack_id.clone())
                    .collect(),
                None => Vec::new(),
            };
        let older_records: Vec<_> = self
            .tosec_packs
            .iter()
            .filter(|pack| older_packs.contains(&pack.pack_id))
            .cloned()
            .collect();
        let store = match self.tosec_managed_store() {
            Ok(store) => store,
            Err(error) => {
                self.tosec_action_error = Some(error);
                return;
            }
        };
        let known = self.list_known();
        let config_path = self.config_path.clone();
        let pack_id = pack_id.to_string();
        self.start_tosec_worker(
            "Starting to use the selected catalogues. The window stays usable.",
            move || {
                let result = (|| -> Result<Activated, String> {
                    let now = unix_now();
                    // The way back first: without it nothing is changed.
                    let undo = tosec::prepare_undo(&config_path, &pack_id, older_records, now)
                        .map_err(|error| {
                            format!("Nothing was changed: the copy for Undo could not be kept ({error}).")
                        })?;
                    let before = verified_games(now);
                    store
                        .activate(&candidate, expected_active.as_deref())
                        .map_err(|error| {
                            tosec::drop_unused_undo_record(&config_path, &undo);
                            error.to_string()
                        })?;
                    // From here on the record without an end says that this
                    // did not finish, until the last line has.
                    let outcome = store
                        .register_active_snapshot_keeping(&config_path, now, &candidate.unusable)
                        .map_err(|error| error.to_string())?;
                    // The list has changed: only now is this the last change.
                    let noted = match before {
                        Ok(Some((games, note))) => games.save(&note).is_ok(),
                        Ok(None) => true,
                        Err(()) => false,
                    };
                    let replaced = tosec::supersede_in_registry(&config_path, &pack_id, now)
                        .map_err(|error| {
                            format!(
                                "The new catalogues are active, but replacing the older pack's entries failed ({error}); nothing was removed."
                            )
                        })?;
                    tosec::finish_undo_record(&config_path, &undo).map_err(|error| {
                        format!("The new catalogues are in use, but the record for Undo could not be completed ({error}).")
                    })?;
                    Ok(Activated {
                        pack_id: pack_id.clone(),
                        outcome,
                        replaced,
                        left_out: candidate.unusable.clone(),
                        older_packs,
                        noted,
                    })
                })();
                TosecJobResult::Activated(Box::new(result), known.read_now(&config_path))
            },
        );
        if let Some(job) = self.tosec_job.as_mut() {
            job.uses_pack = true;
        }
    }

    /// Uses an earlier stored release again. Its file is read whole and every
    /// catalogue of it is written and registered: never on this thread.
    pub(super) fn start_tosec_rollback(&mut self, hash: &str) {
        self.tosec_action_error = None;
        self.tosec_managed_error = None;
        if self.has_unsaved_edits() {
            return;
        }
        let store = match self.tosec_managed_store() {
            Ok(store) => store,
            Err(error) => {
                self.tosec_managed_error = Some(error.clone());
                self.tosec_action_error = Some(error);
                return;
            }
        };
        let config_path = self.config_path.clone();
        let known = self.list_known();
        let hash = hash.to_string();
        self.start_tosec_worker(
            "Going back to an earlier release. The window stays usable.",
            move || {
                let result = store
                    .rollback(&hash)
                    .and_then(|_| {
                        store.register_active_snapshot_to_registry(&config_path, unix_now())
                    })
                    .map_err(|error| error.to_string());
                TosecJobResult::RolledBack(Box::new(result), known.read_now(&config_path))
            },
        );
    }

    fn finish_tosec_rollback(
        &mut self,
        result: Result<tosec::TosecRegistrationOutcome, String>,
        list: ReadByWorker,
    ) {
        match result {
            Ok(outcome) => {
                self.reload_registry_after_tosec_activation(outcome, "rollback", list);
                self.identity_enrichment_generation += 1;
                self.tosec_managed_staged = None;
                self.tosec_managed_preview = None;
                // Catalogues that came back may never have been read.
                self.start_catalogue_check();
            }
            Err(error) => {
                // It may have ended after the list was changed.
                let signalled = self.identity_enrichment_generation;
                let before = self.saved_revision.clone();
                self.take_list_of_worker(Some(list));
                if self.saved_revision != before {
                    self.signal_identification_since(signalled);
                }
                self.tosec_managed_error = Some(error.clone());
                self.tosec_action_error = Some(error);
            }
        }
        self.refresh_tosec_managed_view();
    }

    fn finish_tosec_activation(&mut self, result: Result<Activated, String>, list: ReadByWorker) {
        match result {
            Ok(done) => {
                let refused = done.outcome.failed.iter();
                let refused = refused.chain(&done.outcome.conflicts);
                let refused: Vec<String> = refused
                    .chain(&done.outcome.deferred)
                    .map(|(path, why)| format!("{}: {why}", path.display()))
                    .collect();
                let registered = done.outcome.registered.iter();
                // By the pack and file, not the id: a catalogue that took over
                // an older one's place carries that one's id now.
                let added: Vec<_> = registered.map(|dat| dat.entry.ownership.clone()).collect();
                self.reload_registry_after_tosec_activation(done.outcome, &done.pack_id, list);
                // The catalogue set changed: the library reloads and the
                // automatic identification looks again at games no catalogue
                // listed before (its not-listed notes are keyed to the set).
                self.identity_enrichment_generation += 1;
                self.tosec_managed_staged = None;
                self.tosec_managed_preview = None;
                // A catalogue checks games only once its system is known, and
                // that is read from it first.
                self.start_catalogue_check();
                self.update_all.pack_undo_available =
                    tosec::latest_pack_update_journal(&self.config_path).is_some();
                let applied = self.tosec_last_apply.as_ref();
                let left_out = &done.left_out;
                let not_recognised = left_out.iter().filter(|dat| dat.not_recognised).count();
                let mut said = archivefs_core::dat::workflow_status::PackUsed {
                    added: applied.map_or(0, |applied| applied.registered),
                    // Also one that took over a catalogue that was off.
                    off: self
                        .saved
                        .entries()
                        .iter()
                        .filter(|entry| !entry.enabled && added.contains(&entry.ownership))
                        .count(),
                    replaced: done.replaced.replaced,
                    had: applied.map_or(0, |applied| applied.already_registered),
                    not_recognised,
                    unusable: left_out.len() - not_recognised + refused.len(),
                }
                .sentence();
                self.status_counts.not_added = left_out
                    .iter()
                    .map(|dat| dat.text())
                    .chain(refused)
                    .collect();
                if !done.noted {
                    said.push_str(
                        " How many games gain or lose a verified result can\u{2019}t be shown this time.",
                    );
                }
                self.update_all.activity_notes.push(said.clone());
                self.status_counts.said = Some(said);
                self.status_counts.pack_just_used = true;
                let replaced = done.replaced;
                if replaced.replaced > 0 {
                    // The older pack records only hold inventory choices; they
                    // go when every one of their registrations was replaced.
                    let goes = |id: &String| {
                        done.older_packs.contains(id) && replaced.emptied.contains(id)
                    };
                    if self.tosec_packs.iter().any(|pack| goes(&pack.pack_id)) {
                        let mut next = self.tosec_packs.to_vec();
                        next.retain(|pack| !goes(&pack.pack_id));
                        if tosec::save_tosec_packs(&self.tosec_packs_path, &next).is_ok() {
                            self.tosec_packs = next.into();
                        }
                    }
                    let backup = replaced
                        .backup
                        .as_ref()
                        .map(|path| {
                            format!(
                                " A copy of the previous catalogue list is kept at {}.",
                                path.display()
                            )
                        })
                        .unwrap_or_default();
                    self.update_all.pack_notice = Some(format!(
                        "Updated: {} catalogues from the older pack were replaced by the new release (their on/off, priority and system choices were kept).{backup} \"Roll back\" returns to the previous release.",
                        replaced.replaced
                    ));
                }
            }
            Err(error) => {
                // It may have ended after the list was changed.
                let signalled = self.identity_enrichment_generation;
                let before = self.saved_revision.clone();
                self.take_list_of_worker(Some(list));
                if self.saved_revision != before {
                    self.signal_identification_since(signalled);
                }
                self.update_all.pack_undo_available =
                    tosec::latest_pack_update_journal(&self.config_path).is_some();
                self.status_counts.said = Some(error.clone());
                self.tosec_managed_error = Some(error.clone());
                self.tosec_action_error = Some(error);
            }
        }
        self.refresh_tosec_managed_view();
    }

    /// Undoes the last replace-in-place update: the replaced catalogue entries
    /// come back with their choices, the new release's entries go, the older
    /// pack records are restored, and identification looks again.
    pub(super) fn undo_tosec_pack_update(&mut self) {
        if self.is_busy() {
            self.status_counts.said =
                Some("Wait for the running catalogue work to finish first.".into());
            return;
        }
        if self.has_unsaved_edits() {
            self.status_counts.said = self.tosec_action_error.clone();
            return;
        }
        let Some((journal_path, journal)) = tosec::latest_pack_update_journal(&self.config_path)
        else {
            self.update_all.pack_undo_available = false;
            return;
        };
        // The older pack records come back first: if they cannot be saved, the
        // recovery record is still unused and Undo can be tried again.
        let before = self.tosec_packs.to_vec();
        let mut next = before.clone();
        for pack in &journal.older_packs {
            if !next.iter().any(|existing| existing.pack_id == pack.pack_id) {
                next.push(pack.clone());
            }
        }
        if let Err(error) = tosec::save_tosec_packs(&self.tosec_packs_path, &next) {
            self.tosec_action_error = Some(format!(
                "Nothing was undone: the pack list could not be saved ({error}). You can try again."
            ));
            return;
        }
        match tosec::undo_pack_update(&self.config_path, &journal_path, unix_now()) {
            Ok(undo) => {
                self.status_counts.pack_just_used = false;
                let signalled = self.identity_enrichment_generation;
                self.tosec_packs = next.into();
                self.reload_setup();
                self.signal_identification_since(signalled);
                self.update_all.pack_undo_available =
                    tosec::latest_pack_update_journal(&self.config_path).is_some();
                self.update_all.pack_notice = Some(format!(
                    "Update undone: {} catalogues were put back and {} from the new release were removed. A copy of the list before this undo was kept next to it.",
                    undo.restored_entries, undo.removed_entries
                ));
                self.status_counts.said = self.update_all.pack_notice.clone();
            }
            Err(error) => {
                if tosec::save_tosec_packs(&self.tosec_packs_path, &before).is_err() {
                    // The older records stay listed; they switch nothing on.
                    self.tosec_packs = next.into();
                }
                self.tosec_action_error = Some(error.to_string());
            }
        }
        self.refresh_tosec_managed_view();
    }

    /// Notes the person's Cancel at once, also while the worker is still
    /// unpacking: closing EmuWiz now must not start the import again.
    pub(super) fn note_cancel(&mut self) {
        let asked = self.tosec_job.as_mut().is_some_and(|job| {
            let asked = job
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed));
            asked && !std::mem::replace(&mut job.cancel_noted, asked)
        });
        if asked && let Some(source) = &self.update_all.importing {
            // Said again when the worker ends; a fault to write shows then.
            let key = self.update_all.importing_download.clone();
            let _ = attempts::cancelled(&self.tosec_packs_path, source, key);
        }
    }

    pub(super) fn poll_tosec_job(&mut self) -> bool {
        self.note_cancel();
        // What follows a prepared pack depends on the one in use.
        if self.tosec_managed_reading.is_some() {
            return false;
        }
        let Some(job) = self.tosec_job.as_ref() else {
            return false;
        };
        let result = match job.messages.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.tosec_job = None;
                crate::gui_v2::free_later::hand_back_soon();
                self.update_all.importing_download = None;
                self.no_intro_one_press = false;
                let stopped = "The catalogue import stopped before it finished.";
                self.end_import(Some((AttemptState::Stopped, stopped.to_string())));
                self.tosec_action_error = Some(stopped.to_string());
                return true;
            }
        };
        self.tosec_job = None;
        self.apply_tosec_job_result(result);
        // Hundreds of lists were read: each import left hundreds of MB behind.
        crate::gui_v2::free_later::hand_back_soon();
        true
    }

    pub(super) fn apply_tosec_job_result(&mut self, result: TosecJobResult) {
        match result {
            TosecJobResult::Activated(result, list) => {
                self.finish_tosec_activation(*result, list);
            }
            TosecJobResult::RolledBack(result, list) => {
                self.finish_tosec_rollback(*result, list);
            }
            TosecJobResult::Recognised { path, what } => self.add_recognised(path, what),
            TosecJobResult::ListsRead { path, read } => self.lists_read(path, *read),
            TosecJobResult::NoIntroStaged(result) => {
                self.finish_no_intro_stage(*result);
                self.no_intro_pack_read();
            }
            TosecJobResult::NoIntroActivated(result) => self.finish_no_intro_activation(*result),
            TosecJobResult::NoIntroRolledBack(result) => self.finish_no_intro_rollback(*result),
            TosecJobResult::Refreshed(done) => self.finish_tosec_refresh(done),
            TosecJobResult::AlreadyHave {
                catalogues,
                imported_unix_seconds,
            } => {
                self.remember_imported_download();
                if self.prepare_registered() {
                    return;
                }
                self.end_import(None);
                let mut notice = already_have_text(catalogues, imported_unix_seconds);
                if self.tosec_packs.iter().any(|pack| {
                    pack.imported_unix_seconds == imported_unix_seconds
                        && pack.dats.len() == catalogues
                        && pack.selected_dats().next().is_none()
                }) {
                    notice.push_str(" None of them are ticked yet; tick any you want below.");
                }
                self.update_all.pack_notice = Some(notice.clone());
                self.update_all.activity_notes.push(notice);
            }
            TosecJobResult::Cancelled => {
                // The person's own answer: not started again by itself.
                self.remember_imported_download();
                self.end_import(Some((AttemptState::Cancelled, String::new())));
                self.update_all.pack_notice =
                    Some("Import cancelled. Your catalogues are unchanged.".to_string());
            }
            TosecJobResult::Prepared(prepared) => match *prepared {
                Err(error) => {
                    let state = if matches!(error, tosec::TosecPackError::Damaged(_)) {
                        // Not looked at again until the file changes.
                        self.remember_imported_download();
                        AttemptState::Damaged
                    } else {
                        self.update_all.importing_download = None;
                        AttemptState::Stopped
                    };
                    self.end_import(Some((state, error.to_string())));
                    self.tosec_action_error = Some(error.to_string());
                }
                Ok(prepared) => {
                    // Too much for a pack is a fault of the pack; what could not
                    // be read may be readable later.
                    let too_much = !prepared.inventory.scan_complete
                        && prepared.inventory.unreadable.is_empty();
                    let have = self
                        .tosec_packs
                        .iter()
                        .any(|pack| pack.pack_id == prepared.inventory.pack_id);
                    let registered = self.register_inventory(prepared.inventory, &prepared.gone);
                    if let Some(copy) = prepared.extracted {
                        // From here on the folder belongs to the registered pack.
                        if registered.is_some() {
                            copy.finish();
                        } else {
                            copy.discard();
                        }
                    }
                    match self.tosec_action_error.clone() {
                        Some(why) if registered.is_none() => {
                            let state = if too_much || have {
                                self.remember_imported_download();
                                AttemptState::Damaged
                            } else {
                                self.update_all.importing_download = None;
                                AttemptState::Stopped
                            };
                            self.end_import(Some((state, why)));
                        }
                        _ => self.remember_imported_download(),
                    }
                    match registered {
                        Some(registered) if prepared.one_step => {
                            // The note stays until the catalogues are prepared.
                            if let Some(source) = &self.update_all.importing {
                                let _ = attempts::registered(
                                    &self.tosec_packs_path,
                                    source,
                                    &registered.pack_id,
                                );
                            }
                            self.tosec_action_error = None;
                            self.finish_pack_import(
                                registered,
                                prepared.owned,
                                &prepared.owned_formats,
                                true,
                            );
                            if self.tosec_job.is_none() {
                                self.end_preparing(self.tosec_action_error.clone());
                            }
                        }
                        Some(registered) => {
                            self.end_import(None);
                            if let Some(note) = registered.update_note {
                                self.update_all.pack_notice = Some(note.clone());
                                self.update_all.activity_notes.push(note);
                            }
                        }
                        None => self.end_import(None),
                    }
                }
            },
            TosecJobResult::Staged {
                from_import,
                result,
            } => {
                if from_import {
                    self.end_preparing(result.as_ref().as_ref().err().cloned());
                } else if let Ok((candidate, _)) = result.as_ref() {
                    // By hand: the next start need not do it again.
                    self.forget_pack_note(&candidate.snapshot.pack_id);
                }
                match *result {
                    Ok((candidate, preview)) => {
                        self.tosec_managed_preview = Some(TosecManagedPreviewView {
                            release_identifier: preview.release_identifier.clone(),
                            release_version: preview.release_version,
                            dat_count: preview.dat_count,
                            selected_group_count: preview.selected_group_count,
                            total_snapshot_bytes: preview.total_snapshot_bytes,
                            differs_from_active: preview.differs_from_active,
                            revision_comparison: preview.revision_comparison,
                            unusable: candidate.unusable_text(),
                            by_release: candidate.by_release.clone(),
                        });
                        // The person has now seen and used what the last re-read said.
                        let pack_id = &candidate.snapshot.pack_id;
                        let mut next = self.tosec_packs.to_vec();
                        let pack = next.iter_mut().find(|pack| pack.pack_id == *pack_id);
                        if !from_import
                            && let Some(pack) = pack.filter(|pack| !pack.news.is_empty())
                        {
                            pack.news.clear();
                            if tosec::save_tosec_packs(&self.tosec_packs_path, &next).is_ok() {
                                self.tosec_packs = next.into();
                            }
                        }
                        let use_it = self.use_when_prepared.take().as_ref()
                            == Some(&candidate.snapshot.pack_id);
                        self.tosec_managed_staged = Some(candidate);
                        let undone = matches!(
                            self.tosec_managed_view.last_use,
                            Some((_, tosec::PackUse::Undone))
                        );
                        let by_itself = from_import
                            && !self.ticks_changed
                            // Unsaved edits would be lost; after an Undo the
                            // person decides.
                            && !self.is_dirty()
                            && !undone
                            && self.adds_by_itself()
                            && self.prepared_is_new()
                            && self
                                .pack_change(&preview.release_identifier)
                                .is_some_and(|change| change.only_adds());
                        if by_itself {
                            self.start_tosec_activation(&preview.release_identifier);
                        } else if from_import
                            // Not for the pack that is in use already: no
                            // "Use it" is shown for that one.
                            && (self.ticks_changed || self.prepared_is_new())
                            && let Some(notice) = self.update_all.pack_notice.as_mut()
                        {
                            notice.push_str(" Press \u{201c}Use it\u{201d} beside TOSEC to check your games against them.");
                        }
                        if use_it {
                            if self.ticks_changed || self.prepared_is_new() {
                                // Prepares once more if ticks changed meanwhile.
                                self.use_imported(&preview.release_identifier);
                            } else {
                                self.update_all.pack_notice = Some(
                                    "You already use this TOSEC release, or a newer one. Nothing was changed."
                                        .into(),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        self.use_when_prepared = None;
                        self.tosec_managed_error = Some(error);
                        self.tosec_action_error = self.tosec_managed_error.clone();
                    }
                }
                self.refresh_tosec_managed_view();
            }
        }
    }

    /// Whether "Add compatible catalogues automatically" is on.
    #[cfg(not(test))]
    pub(super) fn adds_by_itself(&self) -> bool {
        use archivefs_core::dat::auto_catalogues::{AutoState, default_state_path};
        default_state_path()
            .and_then(|path| AutoState::load(&path))
            .is_ok_and(|state| state.enabled)
    }

    /// Tests never read the person's settings.
    #[cfg(test)]
    pub(super) fn adds_by_itself(&self) -> bool {
        self.adds_by_itself
    }

    /// One press in the status: prepares the ticked catalogues of an imported
    /// pack unless they are, and starts using them.
    pub(super) fn use_imported(&mut self, pack_id: &str) {
        if self
            .tosec_managed_staged
            .as_ref()
            .is_some_and(|ready| ready.snapshot.pack_id == pack_id)
            && !self.ticks_changed
        {
            self.start_tosec_activation(pack_id);
            return;
        }
        self.start_tosec_stage(pack_id, false, false);
        if self.tosec_job.is_some() {
            self.use_when_prepared = Some(pack_id.to_string());
        }
    }

    /// The catalogues of an imported pack are prepared, or why they are not.
    fn end_preparing(&mut self, failed: Option<String>) {
        self.end_import(failed.map(|why| (AttemptState::Stopped, why)));
    }

    /// An import that ended after its pack was registered: prepares the
    /// ticked catalogues. `false` when there is nothing of the kind to do.
    pub(super) fn prepare_registered(&mut self) -> bool {
        let Some(source) = self.update_all.importing.clone() else {
            return false;
        };
        let pack_id = attempts::load(&self.tosec_packs_path)
            .into_iter()
            .find(|one| one.source == source)
            .and_then(|one| one.pack_id);
        let Some(pack) = self
            .tosec_packs
            .iter()
            .find(|pack| Some(&pack.pack_id) == pack_id.as_ref())
        else {
            return false;
        };
        let (pack_id, total) = (pack.pack_id.clone(), pack.dats.len());
        if pack.selected_dats().next().is_none() {
            self.end_import(None);
            self.update_all.pack_notice = Some(format!(
                "Imported {total} TOSEC catalogues. None are ticked yet; tick any you want below."
            ));
            return true;
        }
        self.update_all.pack_notice = Some(format!(
            "Imported {total} TOSEC catalogues. Preparing the ticked ones now."
        ));
        self.start_tosec_stage(&pack_id, false, true);
        if self.tosec_job.is_none() {
            self.end_preparing(self.tosec_action_error.clone());
        }
        true
    }

    /// Notes how the running import ended; `None` when it is done.
    fn end_import(&mut self, ended: Option<(AttemptState, String)>) {
        let Some(source) = self.update_all.importing.take() else {
            return;
        };
        if let Err(error) = attempts::end(&self.tosec_packs_path, &source, ended) {
            self.tosec_action_error = Some(error.to_string());
        }
        self.update_all.attempts = attempts::load(&self.tosec_packs_path);
    }

    /// The person asks for an import that did not finish.
    pub(super) fn try_import_again(&mut self, source: &Path) {
        let found = self
            .update_all
            .attempts
            .iter()
            .find(|one| one.source == source)
            .cloned();
        if let Some(one) = found {
            if one.pack_id.is_some() && !self.is_busy() {
                // Its pack is there, wherever the file is by now.
                self.tosec_action_error = None;
                self.update_all.importing = Some(one.source.clone());
                if self.prepare_registered() {
                    return;
                }
                self.update_all.importing = None;
            }
            let key = one.file_key.clone();
            self.start_pack_read(one.source, one.one_step, false);
            if self.tosec_job.is_some() {
                self.update_all.importing_download = key;
            }
        }
    }

    /// The pack is removed or prepared: the next start leaves it alone.
    pub(super) fn forget_pack_note(&mut self, pack_id: &str) {
        match attempts::forget_pack(&self.tosec_packs_path, pack_id) {
            Ok(keys) => {
                self.remember_downloads(keys);
            }
            Err(error) => self.tosec_action_error = Some(error.to_string()),
        }
        self.update_all.attempts = attempts::load(&self.tosec_packs_path);
    }

    /// Takes an import that did not finish off the page. No file is touched.
    /// The download counts as dealt with, or the next start would find it in
    /// Downloads and import it as if it were new.
    pub(super) fn forget_import(&mut self, source: &Path) {
        let key = self
            .update_all
            .attempts
            .iter()
            .find(|one| one.source == source)
            .and_then(|one| one.file_key.clone());
        if !self.remember_downloads(key.into_iter().collect()) {
            // Not saved: the note stays, as it is what holds the import back.
            return;
        }
        if let Err(error) = attempts::end(&self.tosec_packs_path, source, None) {
            self.tosec_action_error = Some(error.to_string());
        }
        self.update_all.attempts = attempts::load(&self.tosec_packs_path);
    }

    /// The imports that did not finish, without the one under way.
    pub(super) fn unfinished_imports(&self) -> Vec<attempts::ImportAttempt> {
        self.update_all
            .attempts
            .iter()
            .filter(|one| self.update_all.importing.as_ref() != Some(&one.source))
            .cloned()
            .collect()
    }

    /// Tests only: waits for the running job and applies its result.
    #[cfg(test)]
    pub(super) fn wait_tosec_job(&mut self) {
        while let Some(job) = self.tosec_job.take() {
            if let Ok(result) = job.messages.recv() {
                self.apply_tosec_job_result(result);
            }
        }
    }
}

/// The games verified before the catalogues change and where to note them, so
/// that the status can say how many gained and lost that. An error: it will not
/// know. Without a library there are none; tests never read the person's.
type VerifiedGames =
    Result<Option<(archivefs_core::dat::catalogue_change::VerifiedNow, PathBuf)>, ()>;

fn verified_games(now: u64) -> VerifiedGames {
    use archivefs_core::dat::catalogue_change::{VerifiedNow, paths};
    if cfg!(test) {
        return Ok(None);
    }
    let database = archivefs_core::default_database_path().map_err(|_| ())?;
    if !database.exists() {
        return Ok(None);
    }
    let (note, counted) = paths().map_err(|_| ())?;
    let games = VerifiedNow::take(&database, &counted, &note, now).map_err(|_| ())?;
    Ok(Some((games, note)))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

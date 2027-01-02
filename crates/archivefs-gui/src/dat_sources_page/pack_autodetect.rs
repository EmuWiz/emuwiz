//! Notices a catalogue pack the person has just downloaded by hand and carries
//! on from there, so nobody has to find the file again in a chooser.
//!
//! Once per session, and only while "Add compatible catalogues automatically"
//! is on, a worker looks at the ZIP files in Downloads (directory only). A
//! TOSEC pack is imported and staged by the normal background import: an
//! already-installed release is recognised by content and changes nothing, and
//! activation still waits for the person. A No-Intro pack is selected and
//! offered, because activating it replaces the registered No-Intro list. Each
//! download is acted on once. A ZIP of Redump DATs is never detected here;
//! the libretro mirror's Redump lists come from the automatic catalogue run
//! ([`archivefs_core::dat::auto_catalogues`]); redump.org is never fetched.
use super::list_reading::{Known, ReadByWorker};
use super::*;
use archivefs_core::dat::auto_catalogues::{self, AutoState};
use archivefs_core::dat::pack_detect::{DetectedPack, DetectedPackKind, detect_packs};
use archivefs_core::dat::tosec_release_pack::attempts;
use archivefs_core::source_availability::{Bounded, StorageWatch};

/// Whether the page of catalogues has something to take in by itself: a pack
/// in `downloads` that it did not act on yet, or a folder of lists that was
/// registered as one entry. The page is made when it is first needed, and a
/// person who stays on another one would wait for these for ever. Waits for
/// the files: for a worker, not the window's thread.
pub(crate) fn has_something_to_take_in(
    state_path: &Path,
    registry_path: &Path,
    downloads: Option<&Path>,
) -> bool {
    // EmuWiz was closed over it the last time, or could not do it: finished
    // at every start, also where nothing is added automatically.
    if !suggested::Suggested::load(registry_path)
        .still_to_carry()
        .is_empty()
    {
        return true;
    }
    let Ok(state) = AutoState::load(state_path) else {
        return false;
    };
    if !state.enabled {
        return false;
    }
    let folder = archivefs_core::dat::sources::load_dat_sources_config_from(registry_path)
        .map(|config| DatSourceRegistry::from_config(&config).0)
        .is_ok_and(|registry| {
            registry.entries().iter().any(|entry| {
                entry.enabled
                    && entry.kind == DatSourceKind::Folder
                    && entry.health.state() == DatHealthState::NotChecked
                    && matches!(
                        StorageWatch::shared().stat_waiting(&entry.path, true),
                        Bounded::Answered(_)
                    )
            })
        });
    folder
        || downloads.is_some_and(|downloads| {
            detect_packs(downloads)
                .iter()
                .any(|pack| !state.packs_seen.contains(&pack.seen_key()))
        })
}

/// What the look at a start found: an import to do again, the packs in
/// Downloads, and what was brought up to date in the saved list.
pub(super) type FoundAtStart = (
    Option<attempts::ImportAttempt>,
    Vec<DetectedPack>,
    Reconciled,
    Option<ReadByWorker>,
);

/// What a reconcile changed, and the list after it when it changed something.
pub(super) type ReconciledAndRead = (Reconciled, Option<ReadByWorker>);

/// [`reconcile_catalogues`] on a worker, and the list read again when that
/// changed it: the window takes over what was read.
pub(super) fn reconcile_and_read(
    state_path: &Path,
    registry_path: &Path,
    database_path: Option<&Path>,
    known: Known,
) -> ReconciledAndRead {
    let reconciled = reconcile_catalogues(state_path, registry_path, database_path);
    let list = (reconciled.notice().is_some()).then(|| known.read_now(registry_path));
    (reconciled, list)
}

impl DatSourcesPageState {
    /// The switch for automatic catalogues was turned: on, everything waits
    /// for it that a start does with it on; off, nothing starts any more, and
    /// nothing is undone.
    pub(super) fn automatic_catalogues_turned(&mut self, turned: super::auto_card::Turned) {
        self.automatic_turned_on = turned.on;
        if turned.on && self.is_dirty() {
            self.auto_card.waits();
        }
        self.pack_look_wanted = turned.on.then_some(turned.context);
    }

    #[cfg(test)]
    pub(crate) fn turn_automatic_for_test(&mut self, on: bool) {
        self.automatic_catalogues_turned(super::auto_card::Turned {
            on,
            context: egui::Context::default(),
        });
    }

    /// Whether the switch was turned on since this was last asked: the lists
    /// EmuWiz downloads itself are the window's to start.
    pub(crate) fn take_automatic_turned_on(&mut self) -> bool {
        std::mem::take(&mut self.automatic_turned_on)
    }

    /// Starts the one look at Downloads, when allowed and nothing else runs,
    /// and another one when the switch was turned on.
    pub(super) fn start_pack_detect_once(&mut self) {
        // Page tests must never read the real Downloads or the real settings.
        let at_start = !cfg!(test) && !self.pack_detect_started;
        if !at_start && self.pack_look_wanted.is_none()
            || self.pack_detect.is_some()
            || self.pack_reconcile.is_some()
            || self.catalogue_check.is_some()
            || self.is_busy()
            || self.is_dirty()
        {
            return;
        }
        self.pack_detect_started = true;
        let context = self.pack_look_wanted.take();
        let Some(state_path) = self.automatic_catalogues_path() else {
            return;
        };
        let enabled = AutoState::load(&state_path).is_ok_and(|state| state.enabled);
        let folder = if cfg!(test) {
            Some(self.config_path.with_file_name("Downloads"))
        } else {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads"))
        };
        let packs_path = self.tosec_packs_path.clone();
        let database_path = self.database_path.clone();
        let registry_path = self.config_path.clone();
        let known = self.list_known();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-detect".to_string())
            .spawn(move || {
                // An import cut off by the end of EmuWiz is taken up at a
                // start alone; later one may be under way.
                // Off, only one that the person began.
                let again = if at_start {
                    tosec_job::clear_interrupted_imports(&packs_path);
                    attempts::due_at_start(&packs_path, enabled, |source| {
                        matches!(
                            StorageWatch::shared().stat_waiting(source, true),
                            Bounded::Answered(_)
                        )
                    })
                } else {
                    None
                };
                let (packs, (reconciled, list)) = match folder.filter(|_| enabled) {
                    Some(folder) => (
                        detect_packs(&folder),
                        reconcile_and_read(
                            &state_path,
                            &registry_path,
                            database_path.as_deref(),
                            known,
                        ),
                    ),
                    None => Default::default(),
                };
                note_not_imported(&state_path, &packs_path, &packs);
                let _ = sender.send((again, packs, reconciled, list));
                if let Some(context) = context {
                    context.request_repaint();
                }
            });
        if spawned.is_ok() {
            self.pack_detect = Some(receiver);
        }
    }

    /// Whenever the library changes (a scan finished, a system was assigned),
    /// switches on the catalogues that were left off for a system the library
    /// now holds, and sets the systems that are certain. The work runs on its
    /// own thread; only the result is applied.
    pub(super) fn poll_pack_reconcile(&mut self) -> bool {
        if let Some(receiver) = self.pack_reconcile.as_ref() {
            return match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.pack_reconcile = None;
                    false
                }
                Ok((reconciled, list)) => {
                    self.pack_reconcile = None;
                    let took = self.take_reconciled(&reconciled, list);
                    if took {
                        self.pack_reconcile_seen = self.identity_enrichment_generation;
                    }
                    took
                }
            };
        }
        if self.identity_enrichment_generation == self.pack_reconcile_seen
            // It sets the systems itself, once it knows them.
            || self.catalogue_check.is_some()
            // The look at the start sets them too; not both at once.
            || self.pack_detect.is_some()
            || self.is_busy()
            || self.is_dirty()
        {
            return false;
        }
        self.pack_reconcile_seen = self.identity_enrichment_generation;
        let Some(state_path) = self.automatic_catalogues_path() else {
            return false;
        };
        let database_path = self.database_path.clone();
        let registry_path = self.config_path.clone();
        let known = self.list_known();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-reconcile".to_string())
            .spawn(move || {
                let _ = sender.send(reconcile_and_read(
                    &state_path,
                    &registry_path,
                    database_path.as_deref(),
                    known,
                ));
            });
        if spawned.is_ok() {
            self.pack_reconcile = Some(receiver);
        }
        false
    }

    /// Shows what a reconcile changed in the saved list, and lets
    /// identification look at the games again. Unsaved edits are never
    /// dropped for it: they keep the page as it is.
    pub(super) fn take_reconciled(
        &mut self,
        reconciled: &Reconciled,
        list: Option<ReadByWorker>,
    ) -> bool {
        let Some(notice) = reconciled.notice() else {
            return false;
        };
        if self.is_dirty() || self.is_busy() {
            return false;
        }
        let signalled = self.identity_enrichment_generation;
        self.take_list_of_worker(list);
        self.signal_identification_since(signalled);
        self.update_all.pack_notice = Some(notice);
        true
    }

    /// After the check of a pack just imported: saves what it recorded, so
    /// the reconcile can set the systems that are certain. Anything the person
    /// changed meanwhile is theirs to save; then nothing is saved here.
    pub(super) fn finish_pack_checks(&mut self) {
        if !std::mem::take(&mut self.pack_checks_autosave) {
            return;
        }
        let mut checked = self.saved.clone();
        for entry in self.draft.entries() {
            if let Some(saved) = checked.get_mut(&entry.id) {
                saved.health = entry.health.clone();
            }
        }
        if checked == self.draft || checked.to_config() == self.draft.to_config() {
            self.save_in_background();
        }
    }

    /// Records catalogues left off for a system the library lacks, and says so.
    pub(super) fn remember_left_off_pack_catalogues(&mut self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(path) = auto_catalogues::default_state_path() {
            let _ = AutoState::update(&path, |state| {
                state.inactive_pack_ids.extend(ids.iter().cloned());
                state.inactive_pack_ids.sort();
                state.inactive_pack_ids.dedup();
            });
        }
        self.update_all.pack_notice = Some(format!(
            "{} catalogues are for systems your library does not have yet. They are registered but left off{} Each one can also be switched on by hand in the catalogue list.",
            ids.len(),
            if self.adds_by_itself() {
                ", and switch on by themselves when you add those systems."
            } else {
                "."
            }
        ));
    }

    pub(super) fn poll_pack_detect(&mut self) -> bool {
        let Some(receiver) = self.pack_detect.as_ref() else {
            return false;
        };
        let (again, found, reconciled, list) = match receiver.try_recv() {
            Ok(found) => found,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pack_detect = None;
                return false;
            }
        };
        self.pack_detect = None;
        // The look at Downloads may have noted one that is not imported yet.
        self.update_all.attempts = attempts::load(&self.tosec_packs_path);
        let took = self.take_reconciled(&reconciled, list) | self.import_again(again);
        self.auto_card
            .looked(reconciled != Reconciled::default() || !found.is_empty());
        if self.is_busy() {
            // Try again on the next poll with the same answer.
            self.pack_detect_pending = found;
            return took;
        }
        self.act_on_detected_packs(found) || took
    }

    /// At a start: does an import again that did not finish. Once for each
    /// start, because this runs once.
    pub(super) fn import_again(&mut self, again: Option<attempts::ImportAttempt>) -> bool {
        let Some(again) = again.filter(|_| !self.is_busy()) else {
            return false;
        };
        if again.pack_id.is_some() {
            // Its pack is there; the file it came from is not needed again.
            if let Err(error) = attempts::begin(
                &self.tosec_packs_path,
                &again.source,
                again.file_key.clone(),
                again.one_step,
                true,
            ) {
                // As for an import: without a note it would start every time.
                self.tosec_action_error = Some(format!(
                    "The catalogues of an imported pack were not prepared by themselves: EmuWiz could not save a note about it ({error})."
                ));
                return false;
            }
            self.update_all.importing = Some(again.source.clone());
            if self.prepare_registered() {
                // The download is in the list already: never read it again.
                self.remember_downloads(again.file_key.into_iter().collect());
                return true;
            }
            self.update_all.importing = None;
        }
        self.start_pack_read(again.source.clone(), again.one_step, true);
        if self.tosec_job.is_none() {
            return false;
        }
        self.update_all.importing_download = again.file_key;
        self.update_all.pack_notice = Some(format!(
            "The import of \u{201c}{}\u{201d} did not finish last time. Importing it again now.",
            again
                .source
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        ));
        true
    }

    /// Acts on one TOSEC and one No-Intro pack at most, newest first, and
    /// remembers them so they are never acted on twice.
    pub(super) fn act_on_detected_packs(&mut self, found: Vec<DetectedPack>) -> bool {
        if found.is_empty() {
            return false;
        }
        let Some(state_path) = self.downloads_state_path() else {
            return false;
        };
        // It may have been switched off since the look began.
        let Some(state) = AutoState::load(&state_path)
            .ok()
            .filter(|state| state.enabled)
        else {
            return false;
        };
        let mut acted = false;
        let (mut did_tosec, mut did_no_intro) = (false, false);
        for pack in found {
            let key = pack.seen_key();
            // An import of this very file that did not finish has rules of its
            // own for starting again.
            let noted = self
                .update_all
                .attempts
                .iter()
                .any(|one| one.file_key.as_deref() == Some(key.as_str()));
            if noted || state.packs_seen.contains(&key) {
                continue;
            }
            match pack.kind {
                DetectedPackKind::Tosec if !did_tosec => {
                    did_tosec = true;
                    self.update_all.pack_notice = Some(format!(
                        "Found a TOSEC catalogue pack in Downloads ({} catalogues). Importing it now.",
                        pack.dat_count
                    ));
                    self.start_pack_read(pack.path.clone(), true, true);
                    acted = true;
                    // Noted as seen when the import has finished, so that one
                    // that was interrupted starts again.
                    if self.tosec_job.is_some() {
                        self.update_all.importing_download = Some(key);
                    }
                }
                DetectedPackKind::NoIntro if !did_no_intro => {
                    did_no_intro = true;
                    self.update_all.pack_notice = Some(format!(
                        "Found a No-Intro catalogue pack in Downloads ({} catalogues). Adding it now. Lists of yours that are newer stay.",
                        pack.dat_count
                    ));
                    // Noted as seen once its lists are in use or declined.
                    self.update_all.found_pack = Some((pack.path.clone(), key));
                    acted = true;
                }
                _ => {}
            }
        }
        acted
    }

    /// The import of a download found by itself has finished.
    pub(super) fn remember_imported_download(&mut self) {
        let done = self.update_all.importing_download.take();
        self.remember_downloads(done.into_iter().collect());
    }

    /// Where it is kept which downloads were dealt with.
    fn downloads_state_path(&self) -> Option<PathBuf> {
        self.automatic_catalogues_path()
            .or_else(|| auto_catalogues::default_state_path().ok())
    }

    /// `false`: that could not be saved, and the page says so.
    pub(super) fn remember_downloads(&mut self, keys: Vec<String>) -> bool {
        if keys.is_empty() {
            return true;
        }
        let path = self
            .downloads_state_path()
            .map_or_else(auto_catalogues::default_state_path, Ok);
        let saved = path.and_then(|path| {
            AutoState::update(&path, |fresh| {
                for list in [&mut fresh.packs_seen, &mut fresh.packs_settled] {
                    list.extend(keys.iter().cloned());
                    list.dedup();
                    let excess = list.len().saturating_sub(200);
                    list.drain(..excess);
                }
            })
        });
        if let Err(error) = &saved {
            self.tosec_action_error = Some(error.to_string());
        }
        saved.is_ok()
    }
}

/// A TOSEC download that an earlier EmuWiz (up to dev.10.4) began with: it
/// noted it as dealt with before the import was done, and kept no other note.
/// When its catalogues are in no pack, that import never finished. It is shown
/// as not imported yet, once; nothing is imported for it here.
pub(super) fn note_not_imported(state_path: &Path, packs_path: &Path, found: &[DetectedPack]) {
    use archivefs_core::dat::tosec_release_pack::load_tosec_packs;
    let (Ok(state), Ok(packs)) = (AutoState::load(state_path), load_tosec_packs(packs_path)) else {
        return;
    };
    for one in found {
        let key = one.seen_key();
        if one.kind != DetectedPackKind::Tosec
            || !state.packs_seen.contains(&key)
            || state.packs_settled.contains(&key)
        {
            continue;
        }
        if !packs.iter().any(|pack| one.is_in(pack))
            && attempts::not_imported(packs_path, &one.path, key.clone()).is_err()
        {
            continue;
        }
        let _ = AutoState::update(state_path, |fresh| fresh.packs_settled.push(key));
    }
}

/// What one reconcile changed in the saved catalogue list.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Reconciled {
    pub(super) switched_on: usize,
    pub(super) systems_set: usize,
}

impl Reconciled {
    pub(super) fn notice(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.switched_on > 0 {
            parts.push(match self.switched_on {
                1 => {
                    "1 catalogue was switched on because your library now holds its system.".into()
                }
                n => format!(
                    "{n} catalogues were switched on because your library now holds their system."
                ),
            });
        }
        if self.systems_set > 0 {
            let (which, beside) = match self.systems_set {
                1 => ("1 catalogue that names".to_string(), "that catalogue"),
                n => (format!("{n} catalogues that name"), "a catalogue"),
            };
            parts.push(format!(
                "EmuWiz set the system for {which} it clearly. To change it or take it off, press Change\u{2026} or Clear beside {beside} in the list below, then Save under \u{201c}Unsaved changes\u{201d} above the list."
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

/// The ids of the pack catalogues EmuWiz left off by itself.
pub(super) fn left_off_pack_ids() -> std::collections::BTreeSet<String> {
    // Page tests must never read the real settings.
    if cfg!(test) {
        return Default::default();
    }
    auto_catalogues::default_state_path()
        .ok()
        .and_then(|path| AutoState::load(&path).ok())
        .map(|state| state.inactive_pack_ids.into_iter().collect())
        .unwrap_or_default()
}

/// Brings the saved catalogue list up to date without anybody asking:
/// catalogues left off for want of a system switch on once the library holds
/// it, then the systems that are certain are set (undoable). Only while "Add
/// compatible catalogues automatically" is on; otherwise the page offers them.
pub(super) fn reconcile_catalogues(
    state_path: &Path,
    registry_path: &Path,
    database_path: Option<&Path>,
) -> Reconciled {
    let automatic = || AutoState::load(state_path).is_ok_and(|state| state.enabled);
    if !automatic() {
        return Reconciled::default();
    }
    let switched_on = reactivate_for_library(state_path, registry_path, database_path);
    let systems_set = if automatic() && registry_path.exists() {
        // A refusal (the list changed meanwhile) changes nothing; the next
        // reconcile looks again.
        archivefs_core::dat::sources::recognition::apply_automatic_matches(
            registry_path,
            &automatic,
        )
        .ok()
        .flatten()
        .map_or(0, |applied| applied.applied.len())
    } else {
        0
    };
    Reconciled {
        switched_on,
        systems_set,
    }
}

/// Switches left-off catalogues on; returns how many.
fn reactivate_for_library(
    state_path: &Path,
    registry_path: &Path,
    database_path: Option<&Path>,
) -> usize {
    let Ok(state) = AutoState::load(state_path) else {
        return 0;
    };
    if state.inactive_pack_ids.is_empty() {
        return 0;
    }
    let owned = super::update_all::owned_platforms(database_path);
    let mut inactive: std::collections::BTreeSet<String> =
        state.inactive_pack_ids.iter().cloned().collect();
    let Ok(switched) = archivefs_core::identity_source::no_intro::reactivate_owned_pack_catalogues(
        registry_path,
        &mut inactive,
        &owned,
    ) else {
        return 0;
    };
    let _ = AutoState::update(state_path, |fresh| {
        // Keep ids another writer added meanwhile; drop only those switched on.
        let mut merged: std::collections::BTreeSet<String> =
            fresh.inactive_pack_ids.iter().cloned().collect();
        merged.retain(|id| inactive.contains(id) || !state.inactive_pack_ids.contains(id));
        fresh.inactive_pack_ids = merged.into_iter().collect();
    });
    switched
}

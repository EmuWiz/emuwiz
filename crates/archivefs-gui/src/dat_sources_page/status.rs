//! The catalogue page's part of the one status that this page and Activity
//! show: the catalogues counted, the work under way, and what its buttons do.
use super::*;
use archivefs_core::dat::catalogue_overview::{
    CatalogueOverview, ProviderInUse, catalogue_overview, found_again,
};
use archivefs_core::dat::sources::removed::{REMOVALS_KEPT, Removal};
use archivefs_core::dat::sources::validation::validate_dat_path;
use archivefs_core::dat::tosec_release_pack::change::PackChange;
use archivefs_core::dat::updates::AUTOMATIC_UPDATE_INTERVAL_SECONDS;
use archivefs_core::dat::workflow_status::{
    Downloads, ReadyPack, StatusFacts, Step, Work, WorkKind, WorkflowStatus,
};
use archivefs_core::source_availability::{Bounded, StorageWatch};
use std::cell::RefCell;
use std::time::Duration;

use crate::workflow_status_view::Identification;

/// What a count was made of: another list or other packs are counted again.
type CountedFor = (Option<DatSourcesRevision>, usize, usize, u64);

/// The catalogues as last counted. Counting asks the disk which files are
/// still there, so it runs on a worker.
#[derive(Default)]
pub(super) struct Counter {
    overview: Option<CatalogueOverview>,
    of: Option<CountedFor>,
    job: Option<Receiver<CatalogueOverview>>,
    /// Looks where files the person pointed at are; how many were wanted.
    looking: Option<(Receiver<FoundFiles>, usize)>,
    /// What the last change made from the status did, in plain words.
    pub(super) said: Option<String>,
    /// The catalogues `said` counts as not added, by name.
    pub(super) not_added: Vec<String>,
    just_removed: Option<String>,
    pub(super) pack_just_used: bool,
    /// `said` is about systems that were set in one step from the status.
    pub(super) named_systems_just_used: bool,
    /// Looks whether the files of entries that come back are the same.
    pub(super) putting_back: Option<put_back::Looking>,
    /// Read from small files, so kept between frames.
    downloads: RefCell<Option<KeptDownloads>>,
}

/// Which sources it was read for, and when.
struct KeptDownloads {
    of: ManagedDatSources,
    at: Instant,
    downloads: Downloads,
}

/// Something else may write these files too, so they are read again calmly.
const DOWNLOADS_KEPT: Duration = Duration::from_secs(60);

impl Counter {
    pub(super) fn putting_back(&self) -> bool {
        self.putting_back.is_some()
    }
}

/// Entries of the list and where their files are now, or why not.
type FoundFiles = Result<Vec<(String, PathBuf)>, String>;

fn is_there(path: &Path) -> bool {
    matches!(
        StorageWatch::shared().stat_waiting(path, true),
        Bounded::Answered(_)
    )
}

/// The name of a new removal, and when it is.
fn new_removal() -> (String, u64) {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (since.as_nanos().to_string(), since.as_secs())
}

pub(super) fn undo_dropped(one: &Removal) -> String {
    format!(
        "History keeps the last {REMOVALS_KEPT} removals. The Undo of the oldest one ({}, from {}) made room for this one.",
        format_unix_timestamp(one.unix_seconds),
        one.folder.display()
    )
}

#[cfg(test)]
impl Counter {
    pub(super) fn settled(&self) -> bool {
        self.overview.is_some() && self.job.is_none() && self.looking.is_none()
    }
}

impl DatSourcesPageState {
    pub(super) fn poll_status_counts(&mut self) -> bool {
        self.poll_put_back();
        self.poll_found_files();
        if let Some(receiver) = &self.status_counts.job {
            match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.status_counts.job = None,
                Ok(overview) => {
                    self.status_counts.job = None;
                    self.status_counts.overview = Some(overview);
                    self.date_no_intro();
                    return true;
                }
            }
        }
        let now: CountedFor = (
            self.saved_revision.clone(),
            self.tosec_packs.len(),
            self.tosec_packs.iter().map(|pack| pack.dats.len()).sum(),
            self.tosec_packs
                .iter()
                .map(|pack| pack.imported_unix_seconds)
                .max()
                .unwrap_or(0),
        );
        if self.load_error.is_some() || self.status_counts.of.as_ref() == Some(&now) {
            return false;
        }
        self.status_counts.of = Some(now);
        let registry = self.saved.clone();
        let packs = self.tosec_packs.to_vec();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-count".to_string())
            .spawn(move || {
                let gone = |path: &Path| {
                    matches!(
                        StorageWatch::shared().stat_waiting(path, true),
                        Bounded::Absent
                    )
                };
                let _ = sender.send(catalogue_overview(&registry, &packs, &gone));
            });
        if spawned.is_ok() {
            self.status_counts.job = Some(receiver);
        }
        false
    }

    /// Changes when another catalogue has no system, or none has. `None`
    /// until they are counted.
    pub(crate) fn lists_without_system(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let overview = self.status_counts.overview.as_ref()?;
        let mut hasher = DefaultHasher::new();
        for lists in [&overview.choices, &overview.certain] {
            lists.len().hash(&mut hasher);
            for one in lists {
                (&one.id, &one.systems).hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    }

    pub(crate) fn counting_catalogues(&self) -> bool {
        self.status_counts.job.is_some()
    }

    /// Work that ends, or an action, may have changed what is installed.
    pub(super) fn read_downloads_again(&mut self) {
        self.status_counts.downloads.take();
    }

    fn downloads(&self) -> Downloads {
        let mut kept = self.status_counts.downloads.borrow_mut();
        if let Some(kept) = &*kept
            && kept.of == self.managed_sources
            && kept.at.elapsed() < DOWNLOADS_KEPT
        {
            return kept.downloads.clone();
        }
        let downloads = self.read_downloads();
        *kept = Some(KeptDownloads {
            of: self.managed_sources.clone(),
            at: Instant::now(),
            downloads: downloads.clone(),
        });
        downloads
    }

    fn read_downloads(&self) -> Downloads {
        let rows = [
            self.managed_rows_view(),
            self.redump_bios_rows_view(),
            self.redump_game_rows_view(),
            self.fbneo_rows_view(),
        ];
        let counts = update_all::count_catalogues(
            rows.iter()
                .flatten()
                .filter(|row| !update_all::is_manual_redump_games(row)),
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let next_check_in_days = rows
            .iter()
            .flatten()
            .filter(|row| {
                row.configured
                    && row.update_policy == ManagedDatUpdatePolicy::Automatic
                    && ManagedDatUpdatePolicy::automatic_possible(row.provider)
            })
            .map(|row| {
                let due = row.last_checked_unix.unwrap_or(0) + AUTOMATIC_UPDATE_INTERVAL_SECONDS;
                due.saturating_sub(now).div_ceil(24 * 60 * 60)
            })
            .min();
        Downloads {
            next_check_in_days,
            installed: counts.installed,
            not_installed: counts.missing,
            updates: counts.outdated,
            // One EmuWiz has compared before, and says when, is not unknown.
            never_compared: update_all::count_catalogues(
                rows.iter()
                    .flatten()
                    .filter(|row| !update_all::is_manual_redump_games(row))
                    .filter(|row| row.last_checked.is_none()),
            )
            .unchecked,
            failed: counts.failed,
        }
    }

    fn work(&self) -> Option<Work> {
        let work = |kind| Work {
            kind,
            done: 0,
            total: None,
            at: None,
            can_cancel: false,
            stopping: false,
        };
        if let Some(job) = &self.tosec_job {
            let asked = job.cancel.as_ref();
            let (step, done, total) = job.now();
            let source = self.update_all.importing.as_ref();
            return Some(Work {
                done,
                total,
                can_cancel: asked.is_some(),
                stopping: asked.is_some_and(|flag| flag.load(Ordering::Relaxed)),
                at: source
                    .and_then(|source| source.file_name())
                    .map(|name| name.to_string_lossy().into_owned()),
                ..work(if source.is_some() {
                    WorkKind::ImportingPack { step }
                } else {
                    WorkKind::Other { what: step }
                })
            });
        }
        if self.update_all.job.is_some() {
            return Some(work(WorkKind::DownloadingUpdates));
        }
        if self.update_health.job.is_some() {
            return Some(work(WorkKind::CheckingForUpdates));
        }
        if let Some(job) = &self.job {
            let progress = job.audit_progress.as_ref().map(|tracker| tracker.view(0));
            return Some(Work {
                can_cancel: matches!(job.kind, JobKind::Audit | JobKind::ValidateAll),
                stopping: job.cancel_requested,
                done: progress.as_ref().map_or(0, |p| p.files_checked as usize),
                total: progress.and_then(|p| p.total_files).map(|n| n as usize),
                ..work(match job.kind {
                    JobKind::Validate | JobKind::ValidateAll => WorkKind::CheckingCatalogues,
                    JobKind::Audit => WorkKind::Other {
                        what: "Checking games against a catalogue".into(),
                    },
                })
            });
        }
        if let Some(check) = &self.catalogue_check {
            let (done, total) = check.numbers();
            return Some(Work {
                done,
                total: (total > 0).then_some(total),
                can_cancel: true,
                stopping: check.cancel.load(Ordering::Relaxed),
                ..work(WorkKind::CheckingCatalogues)
            });
        }
        self.background_activity().map(|activity| {
            work(WorkKind::Other {
                what: activity.title.into(),
            })
        })
    }

    /// Dates the No-Intro catalogues whose file name has no date by what
    /// No-Intro wrote in them, as the check of its pack read it.
    pub(super) fn date_no_intro(&mut self) {
        let (Some(overview), Some(status), Ok(root)) = (
            &mut self.status_counts.overview,
            &self.no_intro_status,
            archivefs_core::app_dirs::data_path("no_intro_pack"),
        ) else {
            return;
        };
        let versions = update_health::no_intro_versions(status, &root);
        overview.no_intro.date_from_versions(|id| {
            let entry = self.saved.get(id)?;
            versions.get(&entry.path).cloned()
        });
    }

    /// Whether the catalogues of the active release check games. It is made
    /// active before the list is changed, so only the list can say: it holds
    /// them, or for each of them a file the person added.
    fn active_in_use(&self) -> bool {
        use archivefs_core::dat::tosec_release_pack::PackUse;
        let active = &self.tosec_managed_view;
        let Some(pack_id) = active.active_pack_id.as_ref() else {
            return false;
        };
        if matches!(&active.last_use, Some((pack, PackUse::Unfinished)) if pack == pack_id) {
            return false;
        }
        let entries = self.saved.entries();
        if entries.iter().any(|entry| {
            entry
                .ownership
                .imported_tosec_release_pack()
                .is_some_and(|(pack, _)| pack == pack_id)
        }) {
            return true;
        }
        let own: BTreeSet<_> = entries
            .iter()
            .filter(|entry| entry.enabled && entry.ownership.is_user_local())
            .filter_map(|entry| entry.path.file_name())
            .collect();
        !active.active_files.is_empty()
            && active
                .active_files
                .iter()
                .all(|name| own.contains(name.as_os_str()))
    }

    /// The prepared release, compared with the one in use. One that is active
    /// but not in use is nothing to compare with.
    pub(super) fn shown_preview(&self) -> Option<TosecManagedPreviewView> {
        let mut preview = self.tosec_managed_preview.clone()?;
        // One left out since is not offered again.
        if let Some(pack) = self
            .tosec_packs
            .iter()
            .find(|pack| pack.pack_id == preview.release_identifier)
        {
            let on: BTreeSet<&PathBuf> =
                pack.selected_dats().map(|dat| &dat.relative_path).collect();
            preview.by_release.retain(|path| on.contains(path));
        }
        if !self.active_in_use() {
            preview.differs_from_active = true;
            preview.revision_comparison = TosecRevisionComparison::NoActiveRelease;
        }
        Some(preview)
    }

    /// Whether the prepared pack is another release than the one in use.
    pub(super) fn prepared_is_new(&self) -> bool {
        self.shown_preview().is_some_and(|preview| {
            preview.differs_from_active
                && !matches!(
                    preview.revision_comparison,
                    TosecRevisionComparison::Older | TosecRevisionComparison::Same
                )
        })
    }

    pub(super) fn pack_change(&self, pack_id: &str) -> Option<PackChange> {
        let prepared = self.tosec_managed_staged.as_ref();
        let left_out = prepared
            .filter(|staged| staged.snapshot.pack_id == pack_id && !self.ticks_changed)
            .map_or(&[][..], |staged| &staged.unusable);
        self.tosec_packs.change(
            pack_id,
            left_out,
            self.saved.entries(),
            &self.saved_revision,
        )
    }

    /// Whether "Undo" takes back the pack that was just taken into use.
    pub(crate) fn pack_just_used(&self) -> bool {
        self.status_counts.pack_just_used && self.update_all.pack_undo_available && !self.is_busy()
    }

    /// Counted, and there is none.
    pub(crate) fn has_no_catalogue(&self) -> bool {
        let overview = self.status_counts.overview.as_ref();
        overview.is_some_and(|all| all.in_list == 0 && all.in_packs == 0)
    }

    /// The newest imported pack, when its ticked catalogues are not in use.
    pub(super) fn ready_pack(&self) -> Option<ReadyPack> {
        if self.tosec_job.is_some() || self.tosec_managed_reading.is_some() {
            return None;
        }
        if let (Some(staged), Some(preview)) =
            (&self.tosec_managed_staged, &self.tosec_managed_preview)
            && !self.ticks_changed
        {
            if !self.prepared_is_new() {
                return None;
            }
            return Some(ReadyPack {
                pack_id: staged.snapshot.pack_id.clone(),
                catalogues: preview.dat_count,
                change: self.pack_change(&staged.snapshot.pack_id)?,
            });
        }
        use archivefs_core::dat::tosec_release_pack::PackUse;
        let active = &self.tosec_managed_view;
        let ended = |id: &str| {
            let (pack, ended) = active.last_use.as_ref()?;
            (pack == id).then_some(*ended)
        };
        let (pack, catalogues) = self
            .tosec_packs
            .iter()
            .find(|pack| ended(&pack.pack_id) == Some(PackUse::Unfinished))
            .map(|pack| (pack, pack.selected_dats().count()))
            .or_else(|| self.tosec_packs.newest_ticked())?;
        if active.error.is_some() || catalogues == 0 {
            return None;
        }
        let is_active = active.active_pack_id.as_ref() == Some(&pack.pack_id)
            || active.active_source_path.as_ref() == Some(&pack.root_path);
        let used_since = active
            .active_since
            .is_some_and(|since| since >= pack.imported_unix_seconds);
        if ended(&pack.pack_id) != Some(PackUse::Unfinished)
            && self.active_in_use()
            && (is_active || used_since)
        {
            return None;
        }
        Some(ReadyPack {
            pack_id: pack.pack_id.clone(),
            catalogues,
            change: self.pack_change(&pack.pack_id)?,
        })
    }

    pub(super) fn no_intro_in_use(&self) -> Option<ProviderInUse> {
        let overview = self.status_counts.overview.as_ref()?;
        Some(overview.no_intro.clone())
    }

    /// The one status, from this page and from automatic identification.
    pub(crate) fn workflow_status(&self, identification: Identification) -> WorkflowStatus {
        WorkflowStatus::new(StatusFacts {
            work: self.work().or(identification.work),
            hold: identification.hold,
            catalogues: self.status_counts.overview.clone(),
            games: identification.games,
            games_updating: identification.updating,
            games_count_at: identification.count_at,
            games_wait_for_game: identification.waits_for_game,
            games_last_known: identification.last_known,
            lists_outdated: identification.lists_outdated,
            lists_last_known: identification.lists_last_known,
            catalogues_unreadable: self.load_error.is_some(),
            games_unreadable: identification.unreadable,
            systems_without_catalogue: identification.systems_without_catalogue,
            unfinished_imports: self.unfinished_imports(),
            ready_pack: self.ready_pack(),
            change: identification.change,
            downloads: self.downloads(),
        })
    }

    /// Takes the switched-off entries whose folder is gone off the list. No
    /// file is touched, and they can be put back.
    fn remove_old_entries(&mut self, folder: &Path) {
        if self.is_busy() {
            self.status_counts.said =
                Some("Wait for the running catalogue work to finish first.".into());
            return;
        }
        let ids: Vec<String> = self
            .status_counts
            .overview
            .iter()
            .flat_map(|overview| &overview.old_entries)
            .filter(|entry| entry.missing_folder == folder)
            // Only while it is still the entry that was counted.
            .filter(|entry| {
                self.saved
                    .get(&entry.id)
                    .is_some_and(|now| !now.enabled && now.path == entry.path)
            })
            .map(|entry| entry.id.clone())
            .collect();
        let (batch, now) = new_removal();
        let mut saved = self.saved.clone();
        let mut draft = self.draft.clone();
        let dropped = saved.removal_that_must_go();
        saved.remove_recorded(&ids, &batch, now, folder);
        draft.remove_recorded(&ids, &batch, now, folder);
        self.status_counts.said = dropped.map(|one| undo_dropped(&one));
        self.status_counts.just_removed = Some(batch);
        if self.save_registry(saved, &[]) {
            self.draft = draft;
        } else {
            self.status_counts.just_removed = None;
            self.status_counts.said = Some("The list could not be saved. Nothing changed.".into());
        }
    }

    /// Takes one catalogue off the list as it is edited; saved with the other
    /// edits, together with its way back.
    pub(super) fn remove_by_hand(&mut self, id: &str) -> bool {
        let Some(entry) = self.draft.get(id) else {
            return false;
        };
        let folder = entry.path.parent().unwrap_or(&entry.path).to_path_buf();
        let (batch, now) = new_removal();
        // One that was never saved leaves nothing to put back.
        if self.saved.get(id).is_none() {
            return self.draft.remove(id).is_some();
        }
        if let Some(dropped) = self.draft.removal_that_must_go() {
            self.status_counts.said = Some(undo_dropped(&dropped));
        }
        self.draft
            .remove_recorded(&[id.to_string()], &batch, now, &folder)
            > 0
    }

    /// The old entries taken off just now, whose Undo the status offers.
    pub(super) fn just_took_off(&self, id: &str) -> bool {
        self.status_counts
            .just_removed
            .as_ref()
            .is_some_and(|batch| self.saved.removal_took(batch, id))
    }

    /// The removal whose Undo goes when another one is made, if any.
    pub(crate) fn removal_that_must_go(&self) -> Option<Removal> {
        self.saved.removal_that_must_go()
    }

    /// Entries taken off the list that can still be put back, for History.
    pub(crate) fn removals(&self) -> Vec<Removal> {
        self.saved.removals()
    }

    /// The removal made last since EmuWiz was opened, while it can be undone:
    /// which one, and how many catalogues it took.
    pub(crate) fn just_removed(&self) -> Option<(String, usize)> {
        let batch = self.status_counts.just_removed.as_ref()?;
        let removal = self.saved.removals();
        let removal = removal.iter().find(|one| one.batch == *batch)?;
        (!removal.names.is_empty()).then(|| (batch.clone(), removal.names.len()))
    }

    /// Puts a removal back as it was; what was added since stays.
    pub(crate) fn undo_removal(&mut self, batch: &str) {
        if self.is_busy() {
            self.status_counts.said =
                Some("Wait for the running catalogue work to finish first.".into());
            return;
        }
        let entries = self.saved.removed_entries(batch).cloned().collect();
        self.look_before_putting_back(put_back::What::Removal(batch.to_string()), entries);
    }

    /// `unchanged`: the lists whose file is the same keep their results.
    pub(super) fn finish_undo_removal(&mut self, batch: &str, unchanged: &[String]) {
        let mut saved = self.saved.clone();
        let mut draft = self.draft.clone();
        let back = saved.undo_removal(batch);
        draft.undo_removal(batch);
        self.status_counts.said = Some(if back == 0 {
            "Nothing was put back: they are in your list again.".into()
        } else if self.save_registry(saved, unchanged) {
            self.draft = draft;
            format!("{back} put back in your list as before.")
        } else {
            "The list could not be saved. Nothing changed.".into()
        });
    }

    /// Undo stands beside what was said about it.
    pub(crate) fn named_systems_just_used(&self) -> bool {
        self.status_counts.named_systems_just_used
            && self.status_counts.said.is_some()
            && self.suggested_view().undo > 0
    }

    /// Uses the system the header of a catalogue set to the wrong one names.
    pub(crate) fn use_system_named_in_header(&mut self, id: &str, system: &str) {
        self.status_counts.said = None;
        self.status_counts.pack_just_used = false;
        self.use_named_system_for_wrong(id, system);
        self.status_counts.named_systems_just_used = matches!(self.suggested.answer(), Some(Ok(_)));
        self.status_counts.said = self.take_suggested_answer();
    }

    pub(crate) fn undo_named_systems(&mut self) {
        self.undo_suggested_systems();
        self.status_counts.said = self.take_suggested_answer();
    }

    pub(crate) fn status_said(&self) -> Option<&str> {
        self.status_counts.said.as_deref()
    }

    /// The names behind "were not added" in what was just said.
    pub(crate) fn not_added(&self) -> &[String] {
        let used = self.pack_just_used() && self.status_counts.said.is_some();
        if used {
            &self.status_counts.not_added
        } else {
            &[]
        }
    }

    /// Uses the file the person chose for this entry.
    pub(crate) fn use_file(&mut self, id: String, path: PathBuf) {
        let Some(kind) = self.saved.get(&id).map(|entry| entry.kind) else {
            return;
        };
        self.look_for_files(1, move || {
            validate_dat_path(&path, kind).map_err(|refusal| refusal.to_string())?;
            Ok(vec![(id, path)])
        });
    }

    /// Looks for the old entries of `gone` in the folder the person chose.
    pub(crate) fn use_folder(&mut self, gone: PathBuf, chosen: PathBuf) {
        let old: Vec<_> = self
            .status_counts
            .overview
            .iter()
            .flat_map(|overview| overview.old_entries.clone())
            .filter(|entry| entry.missing_folder == gone)
            .collect();
        let kinds: BTreeMap<String, DatSourceKind> = old
            .iter()
            .filter_map(|entry| Some((entry.id.clone(), self.saved.get(&entry.id)?.kind)))
            .collect();
        self.look_for_files(old.len(), move || {
            Ok(found_again(&old, &gone, &chosen, &is_there)
                .into_iter()
                .filter(|(id, path)| {
                    kinds
                        .get(id)
                        .is_some_and(|kind| validate_dat_path(path, *kind).is_ok())
                })
                .collect())
        });
    }

    fn look_for_files(
        &mut self,
        wanted: usize,
        look: impl FnOnce() -> FoundFiles + Send + 'static,
    ) {
        if self.is_busy() || self.status_counts.looking.is_some() {
            self.status_counts.said =
                Some("Wait for the running catalogue work to finish first.".into());
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-find".to_string())
            .spawn(move || {
                let _ = sender.send(look());
            });
        if spawned.is_ok() {
            self.status_counts.said = Some("Looking there\u{2026}".into());
            self.status_counts.looking = Some((receiver, wanted));
        }
    }

    fn poll_found_files(&mut self) {
        // Saving waits for other work of this page; the answer is kept.
        if self.is_busy() {
            return;
        }
        let Some((receiver, wanted)) = &self.status_counts.looking else {
            return;
        };
        let found = match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the look at the files ended early".to_string())
            }
            Ok(found) => found,
        };
        let wanted = *wanted;
        self.status_counts.looking = None;
        self.status_counts.said = Some(match found {
            Err(why) => format!("Nothing was changed: {why}."),
            Ok(found) => self.use_found_files(found, wanted),
        });
    }

    fn use_found_files(&mut self, found: Vec<(String, PathBuf)>, wanted: usize) -> String {
        let mut saved = self.saved.clone();
        let mut draft = self.draft.clone();
        let (mut used, mut there) = (0, 0);
        for (id, path) in found {
            if saved.entries().iter().any(|entry| entry.path == path) {
                there += 1;
                continue;
            }
            for registry in [&mut saved, &mut draft] {
                if let Some(entry) = registry.get_mut(&id) {
                    entry.path = path.clone();
                    entry.enabled = true;
                    entry.health = Default::default();
                }
            }
            used += 1;
        }
        if used > 0 {
            if !self.save_registry(saved, &[]) {
                return "The list could not be saved. Nothing changed.".into();
            }
            self.draft = draft;
            self.start_validate_matching(true);
        }
        let mut said = format!("{used} of {wanted} found there and in use again.");
        if there > 0 {
            said.push_str(&format!(" {there} already in your list."));
        }
        said
    }

    /// Switches these catalogues on, saves the list and reads them. What the
    /// person was still editing in the list stays as it is.
    fn switch_on(&mut self, ids: &[String]) {
        if self.is_busy() {
            self.status_counts.said =
                Some("Wait for the running catalogue work to finish first.".into());
            return;
        }
        let mut saved = self.saved.clone();
        let mut draft = self.draft.clone();
        let mut on = 0;
        for id in ids {
            for registry in [&mut draft, &mut saved] {
                if let Some(entry) = registry.get_mut(id) {
                    entry.enabled = true;
                }
            }
            on += usize::from(saved.get(id).is_some());
        }
        self.status_counts.said = Some(if on == 0 {
            "It is not in your list any more.".into()
        } else if self.save_registry(saved, &[]) {
            self.draft = draft;
            self.start_validate_matching(true);
            match on {
                1 => "1 catalogue is switched on.".into(),
                on => format!("{on} catalogues are switched on."),
            }
        } else {
            "The list could not be saved. Nothing changed.".into()
        });
    }

    /// Does what a button of the status says, where this page does it.
    /// `false`: the step belongs to another part of EmuWiz.
    pub(crate) fn take_status_step(&mut self, step: &Step) -> bool {
        self.status_counts.said = None;
        self.status_counts.pack_just_used = false;
        self.status_counts.named_systems_just_used = false;
        let action = match step {
            Step::UseForNamedSystems { choices, .. } => {
                self.use_suggested_systems(choices);
                // Undo stands there only for what this press did.
                self.status_counts.named_systems_just_used =
                    matches!(self.suggested.answer(), Some(Ok(_)));
                self.status_counts.said = self.take_suggested_answer();
                return true;
            }
            Step::RemoveOldEntries { folder, .. } => {
                self.remove_old_entries(folder);
                return true;
            }
            Step::SwitchOn { ids } => {
                self.switch_on(ids);
                return true;
            }
            Step::SetSystems { ids } => {
                let mut certain =
                    archivefs_core::dat::sources::recognition::safe_matches(&self.saved);
                certain.retain(|one| ids.contains(&one.source_id));
                self.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview: certain });
                self.status_counts.said = match &self.recognition_message {
                    Some(Ok(said)) => Some(format!("{said} You can undo this under Details.")),
                    Some(Err(why)) => Some(why.clone()),
                    None => None,
                };
                return true;
            }
            Step::UseImported { pack_id } => {
                self.apply(DatSourcesPageAction::UseImportedPack {
                    pack_id: pack_id.clone(),
                });
                return true;
            }
            Step::ImportPack { source, .. } => DatSourcesPageAction::TryImportAgain {
                source: source.clone(),
            },
            Step::CheckForUpdates => DatSourcesPageAction::CheckAllDatUpdates,
            Step::DownloadUpdates { .. } | Step::RetryDownloads => {
                DatSourcesPageAction::UpdateAllManagedDats
            }
            Step::ReadAgain => DatSourcesPageAction::ReloadSetup,
            _ => return false,
        };
        self.apply(action);
        true
    }
}

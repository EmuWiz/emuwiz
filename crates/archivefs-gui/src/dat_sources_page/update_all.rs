//! One-press "Update All" for every managed catalogue, a plain summary of
//! what is installed / up to date / outdated / missing / failed, one switch
//! for the weekly automatic updates, and a Retry for any source that failed.
//!
//! Everything runs through the existing verified update path
//! ([`update_all_managed_dats`]): the previous snapshot is kept for rollback,
//! a failing source never stops the others and never touches its installed
//! copy, and no game file is read, renamed or moved.
use super::*;
use archivefs_core::SetLacks;
use archivefs_core::dat::updates::update_all_managed_dats;

type RunResult = Result<
    Vec<(
        ManagedDatSourceId,
        Result<ManagedDatUpdateOutcome, String>,
        Option<String>,
    )>,
    String,
>;

use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_support::{
    CatalogueSupport, NeededCatalogue, PlatformCatalogueSupport, needed_catalogue,
    platform_catalogue_support,
};

use archivefs_core::dat::consulted_lists::ListProvider;

/// One system in the person's library and what its catalogue situation is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoverageRow {
    pub(crate) games: usize,
    pub(crate) support: PlatformCatalogueSupport,
    /// The system's main list, when another list of it is there but not
    /// that one (a disc system's Redump list, say).
    pub(crate) needed: Option<NeededCatalogue>,
    /// Which installed lists its games are checked against, and which not.
    pub(crate) lists: archivefs_core::dat::consulted_lists::SystemLists,
    /// How many of its files each provider's lists verified, each file once.
    pub(crate) matched: BTreeMap<ListProvider, usize>,
    /// Sets each provider's lists recognised and did not match, by what they
    /// lack.
    pub(crate) unmatched: BTreeMap<ListProvider, BTreeMap<SetLacks, usize>>,
}

/// A library that could not be read is read again after this.
pub(super) const COVERAGE_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Coordinator {
    /// What the last one-step pack import did, in plain English.
    pub(super) pack_notice: Option<String>,
    pub(super) pack_undo_available: bool,
    /// What each folder or ZIP of lists brought, since the person last chose
    /// one; the last is the one under way.
    pub(super) lists_import: Vec<std::sync::Arc<import_lists::ListsImport>>,
    /// The No-Intro pack that was offered when a folder was taken in.
    pub(super) pack_offered: Option<PathBuf>,
    /// The import under way changed the list.
    pub(super) import_changed: bool,
    /// Counts which of the imported lists identification asks.
    pub(super) import_use: Option<Receiver<archivefs_core::dat::catalogue_import::Use>>,
    /// The folder whose No-Intro lists are not settled yet. It stays on until
    /// they are, so that closing the program does not lose the question.
    pub(super) pack_folder: Option<PathBuf>,
    /// A No-Intro pack found in Downloads, and the key it is noted by.
    pub(super) found_pack: Option<(PathBuf, String)>,
    /// Registered folders that wait until the No-Intro question is answered.
    pub(super) folders_waiting: Vec<PathBuf>,
    /// Registered folders whose lists were asked for since the start.
    pub(super) folders_looked_at: std::collections::BTreeSet<PathBuf>,
    /// The folder EmuWiz is taking in by itself.
    pub(super) taking_in: Option<PathBuf>,
    /// The download being imported by itself; noted as done when it is.
    pub(super) importing_download: Option<String>,
    /// The ZIP or folder being imported.
    pub(super) importing: Option<PathBuf>,
    /// Imports that did not finish, as last read from their notes.
    pub(super) attempts: Vec<archivefs_core::dat::tosec_release_pack::attempts::ImportAttempt>,
    /// What imports and refreshes did to the person's choices, for Activity.
    pub(super) activity_notes: Vec<String>,
    pub(super) coverage: Vec<CoverageRow>,
    /// The recommended-catalogues preview is showing, waiting for a Confirm.
    pub(super) confirm_recommended: bool,
    pub(super) coverage_loaded: bool,
    /// The catalogue list was saved since the systems were last read.
    pub(super) coverage_outdated: bool,
    /// The last count could not read the library.
    pub(super) coverage_unreadable: bool,
    /// When to read it again after that.
    pub(super) coverage_retry: Option<std::time::Instant>,
    /// `None` inside: the library could not be read.
    pub(super) coverage_job: Option<Receiver<Option<Vec<CoverageRow>>>>,
    pub(super) job: Option<Receiver<RunResult>>,
    /// What the last run said for each source, in plain English.
    pub(super) report: Vec<ReportLine>,
}

/// Every system in the library with its catalogue situation. Reads the library
/// index and the installed catalogues only: no network, no game file.
fn read_coverage(database: &Path, failed_sources: &[String]) -> Option<Vec<CoverageRow>> {
    use archivefs_core::game_identity::IdentityPlatform;
    let library = archivefs_core::Database::open_read_only(database).ok()?;
    let counts = library.library_platform_counts().ok()?;
    let verified = library.verified_files_by_ecosystem().ok()?;
    let mut unmatched: BTreeMap<String, BTreeMap<ListProvider, BTreeMap<SetLacks, usize>>> =
        BTreeMap::new();
    for lacks in SetLacks::ALL {
        for (platform, makers) in library.unmatched_sets_by_ecosystem(lacks).ok()? {
            let of_system = unmatched.entry(platform).or_default();
            for (ecosystem, files) in makers {
                let provider = ListProvider::of_ecosystem(ecosystem);
                of_system.entry(provider).or_default().insert(lacks, files);
            }
        }
    }
    let inventory = crate::dat_catalogue_picker::reference_inventory().unwrap_or_default();
    let lists = archivefs_core::dat::reaudit::ReauditCatalogues::load_default()
        .map(|own| archivefs_core::dat::consulted_lists::consulted_lists(own.inputs()))
        .unwrap_or_default();
    let failed: BTreeSet<String> = counts
        .keys()
        .filter(|platform| {
            let wanted = IdentityPlatform::from_catalogue(Some(platform));
            failed_sources
                .iter()
                .any(|key| IdentityPlatform::from_catalogue(Some(key)) == wanted)
        })
        .cloned()
        .collect();
    let mut rows: Vec<CoverageRow> = counts
        .into_iter()
        .map(|(platform, games)| CoverageRow {
            games,
            support: platform_catalogue_support(&platform, &inventory, &failed),
            needed: needed_catalogue(&platform, &inventory),
            lists: lists.of(&platform),
            matched: verified
                .get(&platform)
                .into_iter()
                .flatten()
                .map(|(ecosystem, files)| (ListProvider::of_ecosystem(*ecosystem), *files))
                .collect(),
            unmatched: unmatched.remove(&platform).unwrap_or_default(),
        })
        .collect();
    rows.sort_by(|a, b| {
        (
            a.support.state,
            std::cmp::Reverse(a.games),
            &a.support.platform,
        )
            .cmp(&(
                b.support.state,
                std::cmp::Reverse(b.games),
                &b.support.platform,
            ))
    });
    Some(rows)
}

/// One source's plain-English result from the last Update All / Retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReportLine {
    pub(crate) source_id: ManagedDatSourceId,
    pub(crate) label: String,
    pub(crate) text: String,
    pub(crate) failed: bool,
}

/// The at-a-glance numbers over every configured catalogue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CatalogueCounts {
    pub(crate) installed: usize,
    pub(crate) up_to_date: usize,
    pub(crate) outdated: usize,
    /// Installed, but no check against the provider has produced a result:
    /// whether it is current is unknown, and is never shown as current.
    pub(crate) unchecked: usize,
    pub(crate) missing: usize,
    pub(crate) failed: usize,
}

pub(crate) fn count_catalogues<'a>(
    rows: impl IntoIterator<Item = &'a ManagedDatSourceRowView>,
) -> CatalogueCounts {
    let mut counts = CatalogueCounts::default();
    for row in rows.into_iter().filter(|row| row.configured) {
        if row.installed {
            counts.installed += 1;
        } else {
            counts.missing += 1;
        }
        match row.status {
            ManagedDatStatusView::UpToDate | ManagedDatStatusView::Updated => {
                counts.up_to_date += 1
            }
            ManagedDatStatusView::UpdateAvailable { .. } => counts.outdated += 1,
            ManagedDatStatusView::Failed { .. }
            | ManagedDatStatusView::Offline
            | ManagedDatStatusView::RateLimited { .. } => counts.failed += 1,
            _ if row.installed => counts.unchecked += 1,
            _ => {}
        }
    }
    counts
}

/// One line per catalogue that needs attention, with its technical detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttentionRow {
    pub(crate) name: String,
    pub(crate) reason: String,
    pub(crate) technical: String,
}

/// The whole list's check results in a few numbers. A catalogue whose file has
/// changed since its last check counts as not checked, and one no system uses
/// is counted apart, never as in use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ValidationSummary {
    pub(crate) in_use: usize,
    pub(crate) in_use_with_notes: usize,
    pub(crate) need_attention: usize,
    pub(crate) not_checked: usize,
    /// Readable, but no system's games are checked against it.
    pub(crate) not_used: usize,
    pub(crate) switched_off: usize,
    /// Readable, but with a change that only counts once it is saved.
    pub(crate) unsaved: usize,
    pub(crate) attention: Vec<AttentionRow>,
    pub(crate) unused: Vec<AttentionRow>,
}

const NO_SYSTEM: &str = "No system is set. Find it in the catalogue list and press \u{201c}Choose its system\u{2026}\u{201d}";

pub(crate) fn validation_summary(rows: &[DatSourceRowView]) -> ValidationSummary {
    let mut summary = ValidationSummary::default();
    for row in rows {
        if row.health_stale {
            summary.not_checked += 1;
            continue;
        }
        let reason = match row.health_state {
            DatHealthState::Valid | DatHealthState::ValidWithWarnings if row.use_unsaved => {
                summary.unsaved += 1;
                continue;
            }
            DatHealthState::Valid | DatHealthState::ValidWithWarnings => {
                let reason = match &row.catalogue_use {
                    CatalogueUse::InUse => {
                        if row.health_state == DatHealthState::Valid {
                            summary.in_use += 1;
                        } else {
                            summary.in_use_with_notes += 1;
                        }
                        continue;
                    }
                    CatalogueUse::SwitchedOff => {
                        summary.switched_off += 1;
                        continue;
                    }
                    CatalogueUse::NotChecked => {
                        summary.not_checked += 1;
                        continue;
                    }
                    CatalogueUse::NoSystem if row.kind_label == DatSourceKind::Folder.label() => {
                        "A folder of several catalogues. Import the single file you want to use"
                            .to_string()
                    }
                    CatalogueUse::NoSystem => NO_SYSTEM.to_string(),
                    CatalogueUse::NoChecksums => NO_CHECKSUMS.trim_end_matches('.').to_string(),
                    CatalogueUse::Refused { says } => format!(
                        "It can\u{2019}t be used for {}: the catalogue says {says}",
                        row.platform_display.as_deref().unwrap_or("its system"),
                    ),
                };
                summary.not_used += 1;
                summary.unused.push(AttentionRow {
                    name: row.display_name.clone(),
                    reason,
                    technical: row.path.clone(),
                });
                continue;
            }
            DatHealthState::NotChecked => {
                summary.not_checked += 1;
                continue;
            }
            // An old entry of a folder that is gone: no fault.
            DatHealthState::Unreadable if !row.enabled => {
                summary.switched_off += 1;
                continue;
            }
            DatHealthState::Invalid => "Part of this catalogue could not be read",
            DatHealthState::Unreadable => "The file or folder is missing or cannot be opened",
        };
        summary.need_attention += 1;
        summary.attention.push(AttentionRow {
            name: row.display_name.clone(),
            reason: reason.to_string(),
            technical: format!(
                "{} | {} | {}",
                row.path,
                row.health_state.label(),
                row.health_detail
                    .as_deref()
                    .unwrap_or("no further detail recorded")
            ),
        });
    }
    summary
}

/// A person-facing sentence for one source's result, and whether it failed.
pub(crate) fn plain_result(result: &Result<ManagedDatUpdateOutcome, String>) -> (String, bool) {
    match result {
        Ok(ManagedDatUpdateOutcome::Updated {
            upstream_revision, ..
        }) => (format!("Updated to {upstream_revision}."), false),
        Ok(ManagedDatUpdateOutcome::UpToDate { .. }) => ("Already up to date.".into(), false),
        Ok(ManagedDatUpdateOutcome::Disabled) => ("Skipped: updates are switched off.".into(), false),
        Ok(ManagedDatUpdateOutcome::UpdateAvailable { upstream_revision }) => (
            format!("A newer version ({upstream_revision}) exists but was not installed. Press Retry."),
            true,
        ),
        Ok(ManagedDatUpdateOutcome::Offline) => (
            "No internet connection, so nothing changed. Press Retry when you are online.".into(),
            true,
        ),
        Ok(ManagedDatUpdateOutcome::RateLimited { .. }) => (
            "The provider asked EmuWiz to wait. Your catalogue is unchanged; press Retry in a few minutes."
                .into(),
            true,
        ),
        Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
            ..
        }) => (
            "No automatic download exists for this one. Download it from the provider and use Import."
                .into(),
            false,
        ),
        Ok(ManagedDatUpdateOutcome::Failed { kind, detail }) => {
            (managed_dat_failure_message(*kind, detail), true)
        }
        Err(error) => (
            format!("Could not update this catalogue; your current copy was kept. Press Retry. ({error})"),
            true,
        ),
    }
}

impl DatSourcesPageState {
    /// Update every managed catalogue (`only` = a single source's Retry) on a
    /// background worker. Never touches the GUI thread with the network.
    pub(super) fn start_update_all(&mut self, only: Option<ManagedDatSourceId>) {
        if self.is_busy() || self.managed_load_error.is_some() {
            return;
        }
        self.managed_action_error = None;
        let sources = self.managed_sources.clone();
        let root = self.managed_root.clone();
        let database_path = self.database_path.clone();
        let (sender, receiver) = sync_channel(1);
        std::thread::spawn(move || {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let options = ManagedDatUpdateOptions::new(root, now);
            let outcomes = update_all_managed_dats(
                &sources,
                &options,
                &HttpsManagedDatTransport::default(),
                only.as_ref(),
            );
            let result: RunResult = match outcomes {
                Ok(outcomes) => Ok(outcomes
                    .into_iter()
                    .map(|(id, result)| {
                        // A failure to mark old results stale must never turn a
                        // successful update into a failed source: warn instead.
                        let warning = database_path.as_ref().and_then(|path| {
                            mark_stale_after_managed_update(path, &id, &result)
                                .err()
                                .map(|error| {
                                    format!(
                                        "Note: older check results could not be marked out of date ({error}); recheck your games."
                                    )
                                })
                        });
                        (id, result.map_err(|error| error.to_string()), warning)
                    })
                    .collect()),
                Err(error) => Err(error.to_string()),
            };
            let _ = sender.send(result);
        });
        self.update_all.job = Some(receiver);
    }

    /// Reads which systems the library holds and classifies each one's
    /// catalogue situation, on a worker: the count reads the whole library
    /// index, which held the window for seconds when the disk was busy. The
    /// rows shown until it answers are the previous ones. An earlier read
    /// still running is dropped, so its answer never replaces this one.
    pub(super) fn refresh_catalogue_coverage(&mut self) {
        self.update_all.coverage_loaded = true;
        self.update_all.coverage_outdated = false;
        self.update_all.coverage_retry = None;
        self.update_all.coverage_job = None;
        let Some(path) = self.database_path.clone() else {
            return;
        };
        let failed_sources: Vec<String> = self
            .update_all
            .report
            .iter()
            .filter(|line| line.failed)
            .map(|line| line.source_id.source_key.clone())
            .collect();
        self.read_coverage_with(move || read_coverage(&path, &failed_sources));
    }

    /// Runs `read` on a worker, never on the window thread.
    fn read_coverage_with(
        &mut self,
        read: impl FnOnce() -> Option<Vec<CoverageRow>> + Send + 'static,
    ) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("catalogue-coverage".into())
            .spawn(move || {
                let _ = sender.send(read());
            });
        self.update_all.coverage_unreadable = started.is_err();
        self.update_all.coverage_job = started.is_ok().then_some(receiver);
    }

    /// The systems in the library are being counted; nothing waits for it.
    pub(crate) fn coverage_loading(&self) -> bool {
        self.update_all.coverage_job.is_some()
    }

    /// As [`Self::coverage_loading`], or the count is still to begin: until
    /// then the page cannot say that there are no systems.
    pub(super) fn coverage_awaited(&self) -> bool {
        let to_begin = !self.update_all.coverage_loaded || self.update_all.coverage_outdated;
        self.coverage_loading() || (to_begin && self.database_path.is_some())
    }

    /// Takes up a finished count. The page is drawn after this in the same
    /// frame, and no catalogue has changed, so it is not reported as a change.
    fn poll_coverage(&mut self) {
        let Some(receiver) = &self.update_all.coverage_job else {
            return;
        };
        let rows = match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Ok(rows) => rows,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        self.update_all.coverage_job = None;
        crate::gui_v2::free_later::hand_back_soon();
        // A library that could not be read leaves the previous rows.
        self.update_all.coverage_unreadable = rows.is_none();
        self.update_all.coverage_retry = rows
            .is_none()
            .then(|| std::time::Instant::now() + COVERAGE_RETRY);
        if let Some(rows) = rows {
            self.update_all.coverage = rows;
        }
    }

    pub(super) fn poll_update_all(&mut self) -> bool {
        if !self.update_all.coverage_loaded && self.update_all.job.is_none() {
            self.refresh_catalogue_coverage();
        }
        // After an import, its Undo or any other change of the list. One
        // import saves several times: read once, when it is through. A library
        // that was being saved to is read again by itself.
        let again = self.update_all.coverage_retry;
        let due = again.is_some_and(|at| std::time::Instant::now() >= at);
        if (self.update_all.coverage_outdated || due)
            && !self.coverage_loading()
            && !self.lists_are_changing()
        {
            self.refresh_catalogue_coverage();
        }
        self.poll_coverage();
        self.poll_update_run()
    }

    fn poll_update_run(&mut self) -> bool {
        let Some(receiver) = &self.update_all.job else {
            return false;
        };
        match receiver.try_recv() {
            Ok(Err(error)) => {
                self.managed_action_error = Some(format!(
                    "Catalogues could not be updated: {error}. Nothing was changed."
                ));
                self.update_all.job = None;
                self.start_catalogue_check();
                true
            }
            Ok(Ok(results)) => {
                let labels: BTreeMap<String, String> = {
                    let view = self.view();
                    view.managed_rows
                        .iter()
                        .chain(&view.redump_bios_rows)
                        .chain(&view.redump_game_rows)
                        .chain(&view.fbneo_rows)
                        .map(|row| (managed_source_key(&row.source_id), managed_row_title(row)))
                        .collect()
                };
                let mut lines: Vec<ReportLine> = self
                    .update_all
                    .report
                    .drain(..)
                    .filter(|old| !results.iter().any(|(id, _, _)| *id == old.source_id))
                    .collect();
                for (id, result, warning) in results {
                    let key = managed_source_key(&id);
                    let (mut text, failed) = plain_result(&result);
                    if let Some(warning) = warning {
                        text = format!("{text} {warning}");
                    }
                    let status = match &result {
                        Ok(outcome) => managed_dat_status_from_outcome(outcome.clone()),
                        Err(_) => ManagedDatStatusView::Failed {
                            detail: text.clone(),
                        },
                    };
                    self.managed_statuses.insert(key.clone(), status);
                    lines.push(ReportLine {
                        label: labels.get(&key).cloned().unwrap_or_else(|| id.to_string()),
                        source_id: id,
                        text,
                        failed,
                    });
                }
                lines.sort_by(|a, b| a.label.cmp(&b.label));
                self.update_all.report = lines;
                self.update_all.job = None;
                self.start_catalogue_check();
                self.refresh_catalogue_coverage();
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.managed_action_error = Some(
                    "The catalogue update stopped unexpectedly. Nothing was changed; try again."
                        .into(),
                );
                self.update_all.job = None;
                self.start_catalogue_check();
                true
            }
        }
    }

    /// Confirmed one-click setup for the systems EmuWiz can download for you:
    /// adds each missing Redump catalogue for a system in the library (set to
    /// update weekly) and downloads it through the normal verified update.
    /// Systems that only allow a browser download are listed, not guessed.
    pub(super) fn set_up_recommended(&mut self, only: Option<&str>) {
        use archivefs_core::dat::updates::{RedumpBiosSystem, RedumpGameSystem};
        self.update_all.confirm_recommended = false;
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources.clone();
        let mut added = 0_usize;
        for row in self
            .update_all
            .coverage
            .iter()
            .filter(|row| row.support.state == CatalogueSupport::AvailableNotInstalled)
            .filter(|row| only.is_none_or(|one| same_platform(&row.support.platform, one)))
        {
            let wanted = archivefs_core::game_identity::IdentityPlatform::from_catalogue(Some(
                &row.support.platform,
            ));
            for system in RedumpGameSystem::all().iter().copied().filter(|system| {
                system.canonical_platform() == wanted
                    && archivefs_core::dat::updates::redump_games_automatic_download_permitted(
                        *system,
                    )
            }) {
                if next
                    .add_redump_games(system, ManagedDatUpdatePolicy::Automatic)
                    .is_ok()
                {
                    added += 1;
                }
                let bios = match system {
                    RedumpGameSystem::PlayStation => Some(RedumpBiosSystem::PlayStation),
                    RedumpGameSystem::PlayStation2 => Some(RedumpBiosSystem::PlayStation2),
                    RedumpGameSystem::Xbox => Some(RedumpBiosSystem::Xbox),
                    _ => None,
                };
                if let Some(bios) = bios
                    && next
                        .add_redump_bios(bios, ManagedDatUpdatePolicy::Automatic)
                        .is_ok()
                {
                    added += 1;
                }
            }
        }
        if added == 0 {
            self.update_all.pack_notice = Some(
                "Nothing more can be set up automatically. Systems marked \"Manual import only\" need a pack from the provider: use the Import buttons."
                    .into(),
            );
            return;
        }
        self.save_managed_sources(next);
        self.update_all.pack_notice = Some(format!(
            "Added {added} recommended catalogue(s) for the systems in your library, set to update weekly. Downloading now."
        ));
        self.start_update_all(None);
    }

    /// "Read my pack folders again": re-reads every imported pack's folder so the
    /// counts and DAT lists match what is really there. Choices are kept. The
    /// reading and hashing run on the catalogue worker.
    pub(super) fn refresh_tosec_packs(&mut self) {
        if self.is_busy() || self.tosec_load_error.is_some() {
            return;
        }
        self.tosec_action_error = None;
        let packs = self.tosec_packs.to_vec();
        let database_path = self.database_path.clone();
        self.start_tosec_worker(
            "Reading your catalogue packs' folders. The window stays usable.",
            move || {
                tosec_job::TosecJobResult::Refreshed(refresh_packs(
                    &packs,
                    database_path.as_deref(),
                ))
            },
        );
    }

    pub(super) fn finish_tosec_refresh(&mut self, done: RefreshedPacks) {
        let mut next = self.tosec_packs.to_vec();
        for refresh in &done.refreshes {
            next.iter_mut().any(|pack| refresh.apply_to(pack));
        }
        if next != *self.tosec_packs {
            match archivefs_core::dat::tosec_release_pack::save_tosec_packs(
                &self.tosec_packs_path,
                &next,
            ) {
                Ok(()) => self.tosec_packs = next.into(),
                Err(error) => {
                    self.tosec_action_error = Some(error.to_string());
                    return;
                }
            }
        }
        let notes = done.refreshes.iter().flat_map(|done| done.ticks.notes());
        self.update_all.activity_notes.extend(notes);
        self.update_all.pack_notice = Some(if done.lines.is_empty() {
            "No catalogue packs to refresh.".to_string()
        } else {
            format!(
                "{} Press Add selected catalogues to use any new ones.",
                done.lines.join(" ")
            )
        });
    }

    /// Synchronous form of the one-step import, for tests; the page uses
    /// `start_pack_import` so the window never waits on the disk.
    /// `unpack_into` is where a ZIP is unpacked (`None` for a folder).
    #[cfg(test)]
    fn import_pack_one_step_in(&mut self, source: PathBuf, unpack_into: Option<&Path>) {
        let mut extracted: Option<PathBuf> = None;
        let root = match unpack_into {
            Some(parent) => {
                match archivefs_core::dat::tosec_release_pack::suggest::extract_pack_zip(
                    &source, parent,
                ) {
                    Ok(root) => {
                        extracted = Some(root.clone());
                        root
                    }
                    Err(error) => {
                        self.tosec_action_error = Some(error.to_string());
                        return;
                    }
                }
            }
            None => source,
        };
        if self.tosec_load_error.is_some() {
            if let Some(folder) = extracted {
                let _ = std::fs::remove_dir_all(folder);
            }
            return;
        }
        let inventory =
            archivefs_core::dat::tosec_release_pack::inventory_release_pack(&root).unwrap();
        let Some(registered) = self.register_inventory(inventory, &BTreeSet::new()) else {
            // Nothing was imported: remove the folder this step just unpacked
            // so a retry is not refused as "already imported".
            if let Some(folder) = extracted {
                let _ = std::fs::remove_dir_all(folder);
            }
            return;
        };
        let owned = owned_platforms(self.database_path.as_deref());
        let formats = owned_formats(self.database_path.as_deref(), &owned, &Arc::default());
        self.finish_pack_import(registered, owned, &formats, false);
    }

    /// Everything after a pack is registered: tick the groups suggested for
    /// the library, save, and stage them. `stage_in_background` is how the
    /// window stays responsive; the synchronous form is for tests only.
    pub(super) fn finish_pack_import(
        &mut self,
        registered: RegisteredPack,
        owned: BTreeSet<String>,
        owned_formats: &OwnedFormats,
        stage_in_background: bool,
    ) {
        let RegisteredPack {
            pack_id,
            decided,
            update_note,
        } = registered;
        let mut next = self.tosec_packs.to_vec();
        let Some(pack) = next.iter_mut().find(|p| p.pack_id == pack_id) else {
            return;
        };
        let (mut suggested, mut left_out) =
            archivefs_core::dat::tosec_release_pack::suggest::suggest_selection_for_formats(
                &pack.dats,
                &owned,
                &|platform| owned_formats.get(platform).cloned().unwrap_or_default(),
            );
        // An update never overrides a choice: only groups made up entirely of
        // catalogues the person has not seen before are suggested.
        suggested.retain(|key| !decided.contains(key));
        left_out.retain(|key| !decided.contains(key));
        let total = pack.dats.len();
        let ticked = pack.selected_dats().count();
        let systems: BTreeSet<String> = suggested.iter().map(|k| k.system.clone()).collect();
        pack.selections.extend(suggested.iter().cloned());
        let anything_on = pack.selected_dats().next().is_some();
        if let Err(error) =
            archivefs_core::dat::tosec_release_pack::save_tosec_packs(&self.tosec_packs_path, &next)
        {
            self.tosec_action_error = Some(format!("Its choices could not be saved ({error})."));
            return;
        }
        self.tosec_packs = next.into();
        let dirty = self.is_dirty();
        self.update_all.pack_notice = Some(if suggested.is_empty() && !decided.is_empty() {
            format!("Imported {total} TOSEC catalogues; {ticked} are ticked, as before.")
        } else if suggested.is_empty() {
            format!(
                "Imported {total} TOSEC catalogues. None match the systems in your library, so none are ticked; tick any you want below."
            )
        } else {
            format!(
                "Imported {total} TOSEC catalogues. Ticked the {} groups suggested for your library ({}). Untick any you do not want.",
                suggested.len(),
                systems.into_iter().collect::<Vec<_>>().join(", ")
            )
        });
        if !left_out.is_empty()
            && let Some(notice) = self.update_all.pack_notice.as_mut()
        {
            let labels: Vec<String> = left_out.iter().map(|key| key.label()).collect();
            notice.push_str(&format!(
                " Not ticked because none of your files for that system are in its formats: {}.",
                labels.join(", ")
            ));
        }
        if let (Some(note), Some(notice)) = (update_note, self.update_all.pack_notice.as_mut()) {
            notice.insert_str(0, &format!("{note} "));
            self.update_all.activity_notes.push(note);
        }
        if anything_on && stage_in_background {
            self.start_tosec_stage(&pack_id, true, true);
        } else if anything_on {
            self.stage_tosec_selection(&pack_id);
            // Say honestly whether staging happened.
            let staged = !dirty && self.tosec_action_error.is_none();
            if let Some(notice) = self.update_all.pack_notice.as_mut() {
                notice.push_str(if staged {
                    " Press \u{201c}Use it\u{201d} beside TOSEC to check your games against them."
                } else {
                    " Not staged yet: save or discard your local DAT edits (or see the message above), then press Stage."
                });
            }
        }
    }

    /// The one weekly-updates switch: every source EmuWiz can fetch goes
    /// automatic (or manual). Sources switched off entirely stay off.
    pub(super) fn set_all_update_policy(&mut self, automatic: bool) {
        if !self.can_change_managed_sources() {
            return;
        }
        let policy = if automatic {
            ManagedDatUpdatePolicy::Automatic
        } else {
            ManagedDatUpdatePolicy::Manual
        };
        let descriptors = match self.managed_sources.descriptors() {
            Ok(descriptors) => descriptors,
            Err(error) => {
                self.managed_action_error = Some(error.to_string());
                return;
            }
        };
        let mut next = self.managed_sources.clone();
        let mut changed = false;
        for descriptor in descriptors {
            if descriptor.update_policy() == ManagedDatUpdatePolicy::Disabled
                || !ManagedDatUpdatePolicy::automatic_possible(descriptor.source_id().provider)
                || descriptor.redump_games_system().is_some_and(|system| {
                    !archivefs_core::dat::updates::redump_games_automatic_download_permitted(system)
                })
            {
                continue;
            }
            match next.set_update_policy(descriptor.source_id(), policy) {
                Ok(did) => changed |= did,
                Err(error) => {
                    self.managed_action_error = Some(error.to_string());
                    return;
                }
            }
        }
        if changed {
            self.save_managed_sources(next);
        }
    }
}

/// What re-reading the imported packs found, for the window to adopt.
pub(super) struct RefreshedPacks {
    refreshes: Vec<archivefs_core::dat::tosec_release_pack::suggest::PackRefresh>,
    lines: Vec<String>,
}

fn refresh_packs(packs: &[PersistedTosecPack], database_path: Option<&Path>) -> RefreshedPacks {
    use archivefs_core::dat::tosec_release_pack::suggest;
    let owned = owned_platforms(database_path);
    let mut found = RefreshedPacks {
        refreshes: Vec::new(),
        lines: Vec::new(),
    };
    let lines = &mut found.lines;
    for pack in packs {
        if pack.availability() != PackAvailability::Available {
            lines.push(format!(
                "{}: the folder is missing; nothing changed.",
                pack.pack_id
            ));
            continue;
        }
        let done = match suggest::refresh_pack(pack) {
            Ok(done) => done,
            Err(error) => {
                lines.push(format!("{}: {error}", pack.pack_id));
                continue;
            }
        };
        let mut notes = done.ticks.notes();
        if !done.unreadable.is_empty() {
            notes.push(suggest::unreadable_text(&done.unreadable));
        }
        let notes: String = notes.iter().map(|note| format!(" {note}.")).collect();
        lines.push(format!(
            "{}: {} catalogues found (was {}).{notes}",
            pack.pack_id, done.after, done.before
        ));
        // What the re-read folder holds for the systems in the library that
        // the saved list did not: shown with what each catalogue can verify.
        // Nothing is ticked or added.
        let offers = suggest::new_offers(pack, &done.pack.dats, &owned);
        if !offers.is_empty() {
            lines.push(format!("New for your library in {}:", pack.pack_id));
            for offer in offers.iter().take(8) {
                let coverage =
                    suggest::catalogue_coverage(&pack.root_path.join(&offer.relative_path));
                lines.push(format!(
                    "{}.",
                    suggest::offer_summary(offer, coverage.as_ref())
                ));
            }
            if offers.len() > 8 {
                lines.push(format!("(and {} more.)", offers.len() - 8));
            }
        }
        if done.pack != *pack {
            found.refreshes.push(done);
        }
    }
    found
}

/// An alternative for Redump systems, offered as a guided download only:
/// libretro-database (CC-BY-SA-4.0, by the libretro community) keeps a
/// periodic snapshot of Redump data. It may lag behind Redump and is not
/// Redump-verified. The automatic catalogue run fetches it for the systems a
/// library holds (libretro mirror only); redump.org itself is never fetched.
pub(crate) const LIBRETRO_NOTE: &str = "Another route for the Redump systems below: the libretro community keeps a snapshot of Redump data (CC-BY-SA-4.0, not Redump-verified, may lag behind). To have EmuWiz fetch them for you, use \"Add the libretro lists\" on this page; or download a system's file in your browser and Import it.";
pub(crate) const LIBRETRO_REDUMP_LINK: &str =
    "https://github.com/libretro/libretro-database/tree/master/metadat/redump";

/// Redump game lists are never downloaded automatically from redump.org
/// (Redump does not allow it), so they are not counted as automatic sources;
/// the libretro mirror's lists are the automatic catalogue run's.
pub(super) fn is_manual_redump_games(row: &ManagedDatSourceRowView) -> bool {
    row.provider == ManagedDatProvider::RedumpGames
        && redump_game_from_source_key(&row.source_id.source_key).is_some_and(|system| {
            !archivefs_core::dat::updates::redump_games_automatic_download_permitted(system)
        })
}

/// Each import that did not finish: what, why, and the way on.
fn show_unfinished_imports(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    for one in &view.unfinished_imports {
        let name = one.source.file_name().map_or_else(
            || one.source.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        ui.push_id(("unfinished-import", &one.source), |ui| {
            ui.strong(format!("Catalogue pack \u{201c}{name}\u{201d}"))
                .on_hover_text(one.source.display().to_string());
            ui.label(one.text());
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(
                    ui,
                    one.button(),
                    widgets::ActionStyle::Secondary,
                    !view.background_busy,
                )
                .on_disabled_hover_text("Waits for the catalogue work that is running.")
                .clicked()
                {
                    action = Some(DatSourcesPageAction::TryImportAgain {
                        source: one.source.clone(),
                    });
                }
                if widgets::action_button(
                    ui,
                    "Don\u{2019}t show again",
                    widgets::ActionStyle::Quiet,
                    true,
                )
                .on_hover_text("Takes it off this page. The file stays where it is.")
                .clicked()
                {
                    action = Some(DatSourcesPageAction::ForgetImport {
                        source: one.source.clone(),
                    });
                }
            });
        });
    }
    action
}

/// The catalogues EmuWiz downloads, the imports and the systems.
pub(super) fn show(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::full_width_card(ui, |ui| {
        ui.strong("The catalogues for your systems");
        if view.catalogue_coverage.iter().any(|row| {
            row.support.state == CatalogueSupport::ManualImportOnly
                && row
                    .support
                    .ecosystems
                    .contains(&archivefs_core::dat::model::DatEcosystem::Redump)
        }) {
            ui.horizontal_wrapped(|ui| {
                ui.weak(LIBRETRO_NOTE);
                ui.hyperlink_to("libretro-database (Redump folder)", LIBRETRO_REDUMP_LINK);
            });
        }
        let recommended: Vec<&CoverageRow> = view
            .catalogue_coverage
            .iter()
            .filter(|row| row.support.state == CatalogueSupport::AvailableNotInstalled)
            .collect();
        if !recommended.is_empty()
            && widgets::action_button(
            ui,
            "Set up recommended catalogues",
            widgets::ActionStyle::Primary,
            !view.background_busy && view.managed_load_error.is_none() && !recommended.is_empty(),
        )
        .on_hover_text("Shows what would be added for the systems in your library; nothing happens until you confirm.")
        .clicked()
        {
            action = Some(DatSourcesPageAction::PreviewRecommendedCatalogues);
        }
        if view.recommended_preview {
            widgets::card(ui, |ui| {
                ui.strong("These would be added and downloaded");
                for row in &recommended {
                    ui.label(format!(
                        "{} ({} games in your library)",
                        row.support.platform, row.games
                    ));
                }
                ui.weak("They update weekly. Verification results for these systems are marked out of date and re-checked against the new catalogue; no game file is renamed or moved, and you can roll any catalogue back.");
                ui.horizontal(|ui| {
                    if widgets::action_button(
                        ui,
                        "Add and download",
                        widgets::ActionStyle::Primary,
                        !view.background_busy,
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::SetUpRecommendedCatalogues);
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true)
                        .clicked()
                    {
                        action = Some(DatSourcesPageAction::CancelRecommendedCatalogues);
                    }
                });
            });
        }
        show_validation_summary(ui, view);
    });
    action
}

pub(crate) const READ_FOLDERS_AGAIN: &str = "Read my pack folders again";

/// Not an update: an unpacked release may have been changed by hand.
pub(super) fn show_read_folders_again(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    widgets::action_button(
        ui,
        READ_FOLDERS_AGAIN,
        widgets::ActionStyle::Secondary,
        !view.background_busy && view.tosec_load_error.is_none() && !view.tosec_packs.is_empty(),
    )
    .on_hover_text("For a TOSEC pack whose folder you changed yourself: counts again what is in it. Downloads nothing. Your ticked choices and history are kept.")
    .clicked()
    .then_some(DatSourcesPageAction::RefreshCatalogues)
}

/// The one button that brings every catalogue up to date, and whether that
/// happens by itself.
/// Whether every catalogue EmuWiz may download is on the weekly automatic
/// check, as the "Every week by itself" box shows.
pub(super) fn weekly_by_itself(view: &DatSourcesPageView) -> bool {
    let rows = view
        .managed_rows
        .iter()
        .chain(&view.redump_bios_rows)
        .chain(&view.redump_game_rows)
        .chain(&view.fbneo_rows)
        .filter(|row| {
            row.configured
                && row.update_policy != ManagedDatUpdatePolicy::Disabled
                && ManagedDatUpdatePolicy::automatic_possible(row.provider)
                && !is_manual_redump_games(row)
        });
    let (mut all, mut automatic) = (0usize, 0usize);
    for row in rows {
        all += 1;
        automatic += usize::from(row.update_policy == ManagedDatUpdatePolicy::Automatic);
    }
    all > 0 && automatic == all
}

pub(super) fn show_updates(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let rows = || {
        view.managed_rows
            .iter()
            .chain(&view.redump_bios_rows)
            .chain(&view.redump_game_rows)
            .chain(&view.fbneo_rows)
    };
    let fetchable: Vec<_> = rows()
        .filter(|row| {
            row.configured
                && row.update_policy != ManagedDatUpdatePolicy::Disabled
                && ManagedDatUpdatePolicy::automatic_possible(row.provider)
                && !is_manual_redump_games(row)
        })
        .collect();
    let automatic = fetchable
        .iter()
        .filter(|row| row.update_policy == ManagedDatUpdatePolicy::Automatic)
        .count();
    let can_run =
        !view.background_busy && view.managed_load_error.is_none() && !fetchable.is_empty();
    if widgets::action_button(
        ui,
        "Check for updates",
        widgets::ActionStyle::Secondary,
        can_run,
    )
    .on_hover_text("Looks for a newer version of every catalogue EmuWiz may download, and installs it. The version before is kept so you can go back. No game file is touched.")
    .clicked()
    {
        action = Some(DatSourcesPageAction::UpdateAllManagedDats);
    }
    let mut weekly = !fetchable.is_empty() && automatic == fetchable.len();
    // (the same figure `weekly_by_itself` reports for the summary line)
    if ui
        .add_enabled(
            can_run,
            egui::Checkbox::new(&mut weekly, "Every week by itself"),
        )
        .on_hover_text("Catalogues you add later join in. Lists a provider lets nobody download by program stay yours to add.")
        .changed()
    {
        action = Some(DatSourcesPageAction::SetAllManagedUpdatePolicy { automatic: weekly });
    }
    action
}

/// What the last update or import did, with what can be done about it.
pub(super) fn show_outcome(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    if view.update_all_running {
        ui.label("Updating catalogues…");
    }
    for line in &view.update_all_report {
        ui.horizontal_wrapped(|ui| {
            ui.strong(&line.label);
            ui.label(&line.text);
            if line.failed
                && widgets::action_button(
                    ui,
                    "Retry",
                    widgets::ActionStyle::Secondary,
                    !view.background_busy,
                )
                .clicked()
            {
                action = Some(DatSourcesPageAction::RetryManagedDat {
                    source_id: line.source_id.clone(),
                });
            }
        });
    }
    if view.update_all_report.iter().any(|line| line.failed) {
        ui.weak("Other catalogues were not affected. No Internet route? Download the catalogue from the provider's site and add it here.");
    }
    for import in &view.lists_import {
        import_lists::show(ui, import);
    }
    if let Some(notice) = &view.pack_notice {
        ui.label(notice);
    }
    if let Some(asked) = show_unfinished_imports(ui, view) {
        action = Some(asked);
    }
    if view.pack_undo_available
        && widgets::action_button(
            ui,
            "Undo the last catalogue update",
            widgets::ActionStyle::Secondary,
            !view.background_busy,
        )
        .on_hover_text("Puts back the catalogues the last update replaced, with their on/off, priority and system choices. Catalogues you added since are kept.")
        .clicked()
    {
        action = Some(DatSourcesPageAction::UndoTosecPackUpdate);
    }
    action
}

/// One plain line about every registered catalogue's last check, with the
/// ones needing attention listed on request and their technical detail under
/// a second, Advanced fold.
fn show_validation_summary(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    let summary = validation_summary(&view.rows);
    if view.rows.is_empty() {
        return;
    }
    ui.add_space(4.0);
    if summary.need_attention > 0 {
        egui::CollapsingHeader::new(format!(
            "Show the {} that need attention",
            summary.need_attention
        ))
        .default_open(false)
        .show(ui, |ui| {
            for row in &summary.attention {
                ui.label(format!("{}: {}.", row.name, row.reason));
                egui::CollapsingHeader::new("Advanced details")
                    .id_salt(&row.name)
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.weak(&row.technical);
                    });
            }
        });
    }
    show_unused(ui, &summary);
}

/// The catalogues that cannot be used, each with the reason. Those that only
/// have no system are counted above and have their button in the list.
fn show_unused(ui: &mut egui::Ui, summary: &ValidationSummary) {
    let unusable: Vec<_> = summary
        .unused
        .iter()
        .filter(|row| row.reason != NO_SYSTEM)
        .collect();
    if unusable.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!(
        "Show the {} that cannot be used, and why",
        unusable.len()
    ))
    .default_open(false)
    .show(ui, |ui| {
        for row in unusable {
            ui.label(format!("{}: {}.", row.name, row.reason))
                .on_hover_text(&row.technical);
        }
    });
}

#[cfg(test)]
mod tests;

/// The platforms the person's library holds games for (read-only query).
/// The lower-case formats of the person's files, by canonical platform.
pub(super) type OwnedFormats = std::collections::BTreeMap<String, BTreeSet<String>>;

/// The formats of the person's files for each owned platform, keyed by its
/// canonical id (the existing format-aware acquisition rule,
/// [`archivefs_core::dat::auto_catalogues::owned_formats`]). Reads the
/// library index and, of a sample of ZIPs, the names in them, for a limited
/// time; never a game file's content. A system whose ZIPs did not answer has
/// no formats, which means "not known". Empty without a library.
pub(super) fn owned_formats(
    database_path: Option<&Path>,
    owned: &BTreeSet<String>,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
) -> OwnedFormats {
    use archivefs_core::dat::auto_catalogues;
    let zips =
        archivefs_core::zip_open::NameReader::new(auto_catalogues::FORMATS_TIME, cancel.clone());
    let mut formats = OwnedFormats::new();
    let Some(db) =
        database_path.and_then(|path| archivefs_core::Database::open_read_only(path).ok())
    else {
        return formats;
    };
    for platform in owned {
        let canonical = archivefs_core::canonical_platform_for_alias(platform)
            .unwrap_or(platform)
            .to_string();
        formats
            .entry(canonical)
            .or_default()
            .extend(auto_catalogues::owned_formats(&db, platform, &zips));
    }
    formats
}

pub(super) fn owned_platforms(database_path: Option<&Path>) -> BTreeSet<String> {
    database_path
        .and_then(|path| archivefs_core::Database::open_read_only(path).ok())
        .and_then(|db| db.library_platform_counts().ok())
        .map(|counts| counts.into_keys().collect())
        .unwrap_or_default()
}

//! The catalogue page's part of the one status that this page and Activity
//! show: the catalogues counted, the work under way, and what its buttons do.
use super::*;
use archivefs_core::dat::catalogue_overview::{CatalogueOverview, catalogue_overview};
use archivefs_core::dat::workflow_status::{
    Downloads, StatusFacts, Step, Work, WorkKind, WorkflowStatus,
};
use archivefs_core::source_availability::{Bounded, StorageWatch};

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
}

impl DatSourcesPageState {
    pub(super) fn poll_status_counts(&mut self) -> bool {
        if let Some(receiver) = &self.status_counts.job {
            match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.status_counts.job = None,
                Ok(overview) => {
                    self.status_counts.job = None;
                    self.status_counts.overview = Some(overview);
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

    fn downloads(&self) -> Downloads {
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
        Downloads {
            installed: counts.installed,
            not_installed: counts.missing,
            updates: counts.outdated,
            never_compared: counts.unchecked,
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
            let step = job.detail.split(". ").next().unwrap_or_default();
            let step = step.trim_end_matches('.').to_string();
            let source = self.update_all.importing.as_ref();
            return Some(Work {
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
        if self.catalogue_check.is_some() {
            return Some(work(WorkKind::CheckingCatalogues));
        }
        self.background_activity().map(|activity| {
            work(WorkKind::Other {
                what: activity.title.into(),
            })
        })
    }

    /// The one status, from this page and from automatic identification.
    pub(crate) fn workflow_status(&self, identification: Identification) -> WorkflowStatus {
        WorkflowStatus::new(StatusFacts {
            work: self.work().or(identification.work),
            hold: identification.hold,
            catalogues: self.status_counts.overview.clone(),
            games: identification.games,
            catalogues_unreadable: self.load_error.is_some(),
            games_unreadable: identification.unreadable,
            systems_without_catalogue: identification.systems_without_catalogue,
            unfinished_imports: self.unfinished_imports(),
            downloads: self.downloads(),
        })
    }

    /// Does what a button of the status says, where this page does it.
    /// `false`: the step belongs to another part of EmuWiz.
    pub(crate) fn take_status_step(&mut self, step: &Step) -> bool {
        let action = match step {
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

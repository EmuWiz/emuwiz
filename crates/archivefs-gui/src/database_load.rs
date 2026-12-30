use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use archivefs_core::{
    ArchiveFsError, CatalogueDuplicateReport, CatalogueStats, CompletedScanSummary, Config,
    Database, DatabaseHealth, DatabaseUpgradeReport, PersistedArchive, PlatformAlias,
    PlatformProvenanceDetails, RecentScanAdditions, ScanPersistSummary, SourceFolderView,
};
use eframe::egui;

use super::{
    ActionFeedback, ActivityAction, ActivityOutcome, HistoryEntry, LibraryDatIdentitySummary,
    build_source_folder_views, catalogue_filename_duplicates, check_database_health,
    default_config_path, default_database_path, format_database_upgrade_success,
    format_scan_activity, latest_schema_version, load_source_folder_configs_from, scan_and_persist,
    upgrade_library_database,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DatabaseGeneration(pub(crate) u64);

impl DatabaseGeneration {
    pub(crate) const INITIAL: Self = Self(0);

    pub(crate) fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// One CUE disc waiting on an explicit re-check. See
/// [`archivefs_core::Database::revalidate_cue_disc`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscRecheck {
    pub(crate) archive_id: i64,
    pub(crate) source_id: String,
    pub(crate) reason: String,
}

/// A read-only snapshot of the persisted library catalogue: every row
/// `Database::load_archives` returned, plus aggregate stats and the most
/// recent completed scan, all read from one opened `Database` handle in
/// one background pass.
#[derive(Debug, Clone)]
pub(crate) struct CachedLibrarySnapshot {
    pub(crate) database_path: PathBuf,
    pub(crate) schema_version: i64,
    pub(crate) archives: Vec<PersistedArchive>,
    /// Current trusted topology evidence. Empty means unavailable/stale and
    /// deliberately causes the media-set page to retain its bounded fallback.
    pub(crate) media_topology: Vec<archivefs_core::media_set::MediaSet>,
    /// Reconstructed persisted DAT identity, keyed by archive id. Rendering
    /// reads this cache and never audits, hashes, or opens content.
    pub(crate) dat_identities: HashMap<i64, Vec<LibraryDatIdentitySummary>>,
    /// For each CUE disc with a current whole-disc verification: the
    /// fingerprints its files had when hashed. Preview and Launch recheck them.
    pub(crate) disc_members:
        HashMap<PathBuf, Vec<archivefs_core::identity_source::hashing::FileFingerprint>>,
    /// CUE discs whose saved whole-disc verification is no longer current
    /// (a file changed, went missing, or looks remounted), with the
    /// configured catalogue it can be re-checked against and why.
    pub(crate) disc_recheck: HashMap<PathBuf, DiscRecheck>,
    pub(crate) platform_details: HashMap<i64, PlatformProvenanceDetails>,
    pub(crate) stats: CatalogueStats,
    pub(crate) last_completed_scan: Option<CompletedScanSummary>,
    pub(crate) recently_found: Option<RecentScanAdditions>,
    pub(crate) platform_aliases: Vec<PlatformAlias>,
    /// Computed once on the database worker whenever this snapshot is
    /// loaded. Rendering only filters/sorts these cached groups; it never
    /// reruns duplicate detection per frame.
    pub(crate) duplicate_report: CatalogueDuplicateReport,
    /// Every configured source folder's merged config+database view - the
    /// Sources page's data, computed in this same background pass so the
    /// existing pointer-identity health-cache invalidation (see
    /// `HealthReportCacheKey`) automatically covers source config/status
    /// changes too, with no separate cache to keep in sync. Empty (never
    /// a load failure) if the config file cannot be read at this moment -
    /// source management is additive display data, not required for
    /// Library/Health/Duplicates to function.
    pub(crate) source_views: Vec<SourceFolderView>,
    /// Source-level catalogue health for those same sources, projected by the
    /// backend (`Database::source_health`) in this same pass. It lives in the
    /// snapshot so it can never describe a different database generation than
    /// the rest of the page: a superseded load is dropped whole, and every
    /// source action produces a new snapshot. Empty only when the config
    /// cannot be read; the GUI treats a source with no entry as *unknown*,
    /// never as healthy.
    pub(crate) source_health: Vec<archivefs_core::catalogue_health::SourceHealth>,
    /// Provider-neutral mod records imported explicitly by a caller. This is
    /// metadata only; records without local payload bytes remain browse-only.
    pub(crate) mod_catalogue_records: Vec<archivefs_core::mod_catalogue::ModCatalogueRecord>,
    /// Explicitly accepted ScreenScraper descriptive metadata, keyed by
    /// archive id. This is presentation enrichment only and is never fed to
    /// identity/platform resolution.
    pub(crate) screenscraper_enrichments:
        HashMap<i64, archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
}

// A one-shot value moved straight out of a worker channel
// (`DatabaseLoadResult`) and destructured by its single consumer; it is
// never stored or held in a collection, so the size gap does not matter.
#[allow(clippy::large_enum_variant)]
pub(crate) enum DatabaseOutcome {
    Loaded(CachedLibrarySnapshot),
    Scanned {
        snapshot: CachedLibrarySnapshot,
        scan_summary: ScanPersistSummary,
        upgrade: Option<DatabaseUpgradeReport>,
    },
}

pub(crate) enum DatabaseLoadError {
    NotCreated { database_path: PathBuf },
    Outdated { health: DatabaseHealth },
    Failed { message: String },
}

pub(crate) type DatabaseLoadResult = Result<DatabaseOutcome, DatabaseLoadError>;
pub(crate) type DatabaseMessage = (DatabaseGeneration, DatabaseLoadResult);

/// The Library Database status area's state - see requirement 3's exact
/// vocabulary ("Not created / Loading / Ready / Outdated / Error").
// Exactly one instance of this lives in `ArchiveFsApp`; the recoverable
// snapshots are already boxed. Boxing the remaining inline
// `ScanPersistSummary` would touch every read of `last_scan_summary` to
// save ~300 bytes once, which is not worth it here.
#[allow(clippy::large_enum_variant)]
pub(crate) enum DatabaseState {
    NotCreated {
        database_path: PathBuf,
    },
    Loading {
        generation: DatabaseGeneration,
        receiver: Receiver<DatabaseMessage>,
        worker: Option<thread::JoinHandle<()>>,
        previous: Option<Box<CachedLibrarySnapshot>>,
        scanning: bool,
    },
    Ready {
        snapshot: Box<CachedLibrarySnapshot>,
        last_scan_summary: Option<ScanPersistSummary>,
    },
    Outdated {
        health: DatabaseHealth,
        previous: Option<Box<CachedLibrarySnapshot>>,
    },
    Error {
        message: String,
        previous: Option<Box<CachedLibrarySnapshot>>,
    },
}

impl DatabaseState {
    /// The most recent known-good cached snapshot regardless of the
    /// current state, so a failed reload never discards useful data
    /// already on screen (requirement 7: retain the last useful database
    /// catalogue where safe).
    pub(crate) fn snapshot(&self) -> Option<&CachedLibrarySnapshot> {
        match self {
            Self::Ready { snapshot, .. } => Some(snapshot),
            Self::Loading { previous, .. }
            | Self::Outdated { previous, .. }
            | Self::Error { previous, .. } => previous.as_deref(),
            Self::NotCreated { .. } => None,
        }
    }

    pub(crate) fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub(crate) fn is_scanning(&self) -> bool {
        matches!(self, Self::Loading { scanning: true, .. })
    }

    pub(crate) fn status_label(&self) -> &'static str {
        match self {
            Self::NotCreated { .. } => "Not created",
            Self::Loading { .. } => "Loading",
            Self::Ready { .. } => "Ready",
            Self::Outdated { .. } => "Outdated",
            Self::Error { .. } => "Error",
        }
    }
}

pub(crate) fn start_database_load(
    context: egui::Context,
    generation: DatabaseGeneration,
    previous: Option<Box<CachedLibrarySnapshot>>,
    run_scan_first: bool,
) -> DatabaseState {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = load_database_snapshot(run_scan_first);
        let _ = sender.send((generation, result));
        context.request_repaint();
    });
    DatabaseState::Loading {
        generation,
        receiver,
        worker: Some(worker),
        previous,
        scanning: run_scan_first,
    }
}

pub(crate) fn load_database_snapshot(run_scan_first: bool) -> DatabaseLoadResult {
    let database_path = default_database_path().map_err(|error| DatabaseLoadError::Failed {
        message: error.to_string(),
    })?;
    let config_path = default_config_path().map_err(|error| DatabaseLoadError::Failed {
        message: error.to_string(),
    })?;

    let scan_config = if run_scan_first {
        Some(
            Config::load_default().map_err(|error| DatabaseLoadError::Failed {
                message: error.to_string(),
            })?,
        )
    } else {
        None
    };

    load_database_snapshot_at(&database_path, &config_path, scan_config.as_ref())
}

/// The logic behind [`load_database_snapshot`], taking the already-resolved
/// database path (and, for a scan, the already-loaded config) as
/// parameters instead of reading `HOME`/the default config path itself -
/// the same split `resolve_database_path` uses in
/// `archivefs-core/src/database.rs`, so tests can exercise every branch
/// against a temporary database path without touching the real home
/// directory. `config_path` supplies source views and locates the sibling
/// DAT registry; a missing or unreadable app config never fails the whole
/// snapshot load.
pub(crate) fn load_database_snapshot_at(
    database_path: &Path,
    config_path: &Path,
    scan_config: Option<&Config>,
) -> DatabaseLoadResult {
    if let Some(config) = scan_config {
        // A scan is an explicit write-authorized action. If its read-only
        // preflight finds an older database, preserve and verify a consistent
        // SQLite backup before allowing the existing migration chain to run.
        // The normal no-scan load below never reaches this branch.
        let upgrade = if database_path.is_file() {
            let health = check_database_health(database_path);
            // A file without a version is no older library: nothing to back up
            // or upgrade. This look only leaves the upgrade out. Under the
            // creation lock `open_or_create` makes the library if the file is
            // still empty, and refuses a file with any content.
            let unversioned = health.never_set_up() || health.schema_version == Some(0);
            if health.migrations_current || unversioned {
                None
            } else {
                // Older backups are moved aside, never deleted, so a full
                // set of them cannot stop the upgrade.
                let _ = archivefs_core::make_room_for_upgrade_backup(database_path);
                Some(upgrade_library_database(database_path).map_err(|error| {
                    DatabaseLoadError::Failed {
                        message: error.to_string(),
                    }
                })?)
            }
        } else {
            None
        };
        let mut database =
            Database::open_or_create(database_path).map_err(|error| DatabaseLoadError::Failed {
                message: error.to_string(),
            })?;
        let scan_summary =
            scan_and_persist(&mut database, config, "gui-scan-library").map_err(|error| {
                DatabaseLoadError::Failed {
                    message: error.to_string(),
                }
            })?;
        let snapshot = load_snapshot_from(&database, database_path, config_path)?;
        return Ok(DatabaseOutcome::Scanned {
            snapshot,
            scan_summary,
            upgrade,
        });
    }

    let health = check_database_health(database_path);
    if !health.database_exists {
        return Err(DatabaseLoadError::NotCreated {
            database_path: database_path.to_path_buf(),
        });
    }
    // A library lacking only an index is shown as it is; the app asks before
    // upgrading it.
    if !health.migrations_current
        && archivefs_core::pending_index_only_upgrade(database_path).is_none()
    {
        // A library made by a newer EmuWiz that says this one can read it
        // is shown read-only; the core refuses every write-capable open of
        // it. Otherwise the core's own words say why it cannot be read.
        let newer = health.database_opens
            && health.error.is_none()
            && health
                .schema_version
                .is_some_and(|version| version > latest_schema_version());
        if !newer {
            return Err(classify_unhealthy_database(health));
        }
    }

    let database =
        Database::open_read_only(database_path).map_err(|error| DatabaseLoadError::Failed {
            message: error.to_string(),
        })?;
    let snapshot = load_snapshot_from(&database, database_path, config_path)?;
    Ok(DatabaseOutcome::Loaded(snapshot))
}

/// Turns a `DatabaseHealth` that is not `migrations_current` into the
/// right `DatabaseLoadError` (requirement 7): a database that will not
/// even open is a hard `Failed`, one whose schema is *newer* than this
/// build understands is also `Failed` (with an explicit upgrade message,
/// not a silent "just run a scan"), and everything else - a database that
/// merely has pending migrations - is `Outdated`, which the caller can
/// offer to fix with a scan. `check_database_health` guarantees
/// `database_opens = false` implies `migrations_current = false`, so this
/// is only ever called when at least one of these three applies.
pub(crate) fn classify_unhealthy_database(health: DatabaseHealth) -> DatabaseLoadError {
    // `database_opens` alone is not enough to rule out a corrupt file:
    // Connection::open is lazy, so a garbage file still "opens" and only
    // fails once something actually reads page 1 - `health.error` carries
    // that failure through (see check_database_health) even when
    // `database_opens` is true.
    if !health.database_opens || health.error.is_some() {
        return DatabaseLoadError::Failed {
            message: health
                .error
                .clone()
                .unwrap_or_else(|| "the database could not be opened".to_string()),
        };
    }
    if let Some(version) = health.schema_version
        && version > latest_schema_version()
    {
        return DatabaseLoadError::Failed {
            message: format!(
                "This database's schema (version {version}) is newer than this build of \
                 EmuWiz supports (version {}). Upgrade EmuWiz, or remove the database \
                 file to rebuild it.",
                latest_schema_version()
            ),
        };
    }
    DatabaseLoadError::Outdated { health }
}

pub(crate) fn load_snapshot_from(
    database: &Database,
    database_path: &Path,
    config_path: &Path,
) -> Result<CachedLibrarySnapshot, DatabaseLoadError> {
    let catalogues = archivefs_core::dat::configured_catalogues::load_configured_catalogues(
        &config_path.with_file_name("dat_sources.toml"),
    );
    load_snapshot_with_catalogues(database, database_path, config_path, &catalogues)
}

pub(crate) fn load_snapshot_with_catalogues(
    database: &Database,
    database_path: &Path,
    config_path: &Path,
    configured_dat_sources: &HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
) -> Result<CachedLibrarySnapshot, DatabaseLoadError> {
    let to_failed = |error: ArchiveFsError| DatabaseLoadError::Failed {
        message: error.to_string(),
    };
    let schema_version = database.schema_version().map_err(to_failed)?;
    let archives = archivefs_core::record_standing::load_current_archives(database, database_path)
        .map_err(to_failed)?;
    let mut media_topology = database
        .load_media_topology_evidence(&archives)
        .map_err(to_failed)?;
    let screenscraper_enrichments = database
        .load_screenscraper_enrichments()
        .map_err(to_failed)?
        .into_iter()
        .map(|item| (item.archive_id, item))
        .collect();
    let mut dat_identities = HashMap::new();
    let mut disc_members = HashMap::new();
    let mut disc_recheck = HashMap::new();
    for archive in &archives {
        // The one shared freshness rule (core), also used outside Blue.
        let current = archivefs_core::dat::current_dat_identity::current_dat_identities(
            database,
            archive.id,
            &archive.absolute_path,
            configured_dat_sources,
        )
        .map_err(to_failed)?;
        let mut summaries = Vec::with_capacity(current.len());
        for item in current {
            use archivefs_core::dat::library_identity_summary::{
                DatProvenanceFreshness, DatVerificationState,
            };
            let identity = item.persisted;
            if item.source_configured
                && !identity.disc_members.is_empty()
                && matches!(
                    identity.verification_state,
                    DatVerificationState::VerifiedSingleMatch { .. }
                )
                && let Some(reason) = identity.disc_files_state().reason()
            {
                disc_recheck.insert(
                    archive.absolute_path.clone(),
                    DiscRecheck {
                        archive_id: archive.id,
                        source_id: identity.source.source_id.clone(),
                        reason,
                    },
                );
            }
            if let Some(summary) = item.summary {
                if summary.is_verified()
                    && summary.provenance_freshness == DatProvenanceFreshness::Current
                    && !identity.disc_members.is_empty()
                {
                    disc_members.insert(archive.absolute_path.clone(), identity.disc_members);
                }
                summaries.push(summary);
            }
        }
        if !summaries.is_empty() {
            dat_identities.insert(archive.id, summaries);
        }
    }
    // Saved catalogue-proven disc order is only kept while its evidence is.
    let mut inventory_revisions = HashMap::new();
    for source_id in configured_dat_sources.keys() {
        if let Some(meta) = database
            .expected_dat_inventory_meta(source_id)
            .map_err(to_failed)?
        {
            let inventory_sha = database
                .expected_dat_inventory_sha256(source_id)
                .map_err(to_failed)?;
            inventory_revisions.insert(source_id.clone(), (meta.source_revision, inventory_sha));
        }
    }
    let archive_ids = archives
        .iter()
        .map(|archive| (archive.absolute_path.as_path(), archive.id))
        .collect();
    media_topology.retain(|set| {
        crate::multidisc_launch_view::dat_order_still_backed(
            set,
            &archive_ids,
            &dat_identities,
            &inventory_revisions,
        )
    });
    // Disc orders the player confirmed by hand follow the verified sets and
    // never replace one. They are not verified: see `player_confirmed`.
    let (confirmed, _) = crate::multidisc_launch_view::player_confirmed_sets(
        database_path,
        &archives,
        &media_topology,
        &archivefs_core::bounded_paths::PathGate::new(),
    );
    media_topology.extend(confirmed);
    let platform_details = database
        .load_platform_provenance_details(&archives)
        .map_err(to_failed)?;
    let stats = database.catalogue_stats().map_err(to_failed)?;
    let last_completed_scan = database.latest_completed_scan().map_err(to_failed)?;
    let recently_found = database.latest_scan_additions().map_err(to_failed)?;
    let platform_aliases = database.list_platform_aliases().map_err(to_failed)?;
    let duplicate_report = catalogue_filename_duplicates(&archives);
    let source_views = load_source_folder_configs_from(config_path)
        .ok()
        .map(|sources| {
            let records = database.list_source_folders().unwrap_or_default();
            build_source_folder_views(&sources, &records)
        })
        .unwrap_or_default();
    let source_health = load_source_folder_configs_from(config_path)
        .ok()
        .map(|sources| {
            let roots: Vec<_> = sources.iter().map(|s| s.path.clone()).collect();
            database.source_health(&roots).unwrap_or_default()
        })
        .unwrap_or_default();
    let mod_catalogue_records = database.list_mod_catalogue_records().map_err(to_failed)?;
    Ok(CachedLibrarySnapshot {
        database_path: database_path.to_path_buf(),
        schema_version,
        archives,
        media_topology,
        dat_identities,
        disc_members,
        disc_recheck,
        platform_details,
        stats,
        last_completed_scan,
        recently_found,
        platform_aliases,
        duplicate_report,
        source_views,
        source_health,
        mod_catalogue_records,
        screenscraper_enrichments,
    })
}

/// What a finished database load settled, for the application to apply.
///
/// [`poll_database_load`] owns the database state machine itself - the
/// receiver, both staleness checks, the worker join and the state install.
/// It deliberately does not touch the app-global sinks; the entries it would
/// have written to them come back here instead, so the ordering and the
/// wording stay with the code that knows the outcome.
pub(crate) struct DatabaseLoadSettled {
    pub(crate) history: Option<HistoryEntry>,
    pub(crate) feedback: Option<ActionFeedback>,
}

/// Drain a finished database load into `database_state`.
///
/// Returns `None` while nothing has arrived, and also when the message that
/// arrived belongs to a superseded generation - in that case nothing at all
/// is applied, including `pending_source_scan_summary`, which is consumed
/// only once this load is committed to landing.
pub(crate) fn poll_database_load(
    database_state: &mut DatabaseState,
    database_generation: DatabaseGeneration,
    pending_source_scan_summary: &mut Option<ScanPersistSummary>,
) -> Option<DatabaseLoadSettled> {
    let message = match &*database_state {
        DatabaseState::Loading {
            generation,
            receiver,
            ..
        } => match receiver.try_recv() {
            Ok(message) => Some(message),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some((
                *generation,
                Err(DatabaseLoadError::Failed {
                    message: "background database loader stopped unexpectedly".to_string(),
                }),
            )),
        },
        DatabaseState::NotCreated { .. }
        | DatabaseState::Ready { .. }
        | DatabaseState::Outdated { .. }
        | DatabaseState::Error { .. } => None,
    };

    let (generation, result) = message?;
    // Two independent staleness checks, mirroring poll_load exactly:
    // (1) is this even the current database generation, and (2) does
    // the state we are about to replace still agree it is Loading at
    // that same generation (it could have been replaced by a newer
    // start_database_action call between the channel send and this
    // poll). Either mismatch means this message is from a previous
    // generation and must be ignored, never merged into current state.
    if generation != database_generation {
        return None;
    }
    let (previous, worker) = match std::mem::replace(
        database_state,
        DatabaseState::Error {
            message: "database load result pending".to_string(),
            previous: None,
        },
    ) {
        DatabaseState::Loading {
            generation: state_generation,
            previous,
            worker,
            ..
        } if state_generation == generation => (previous, worker),
        other => {
            *database_state = other;
            return None;
        }
    };
    if let Some(worker) = worker {
        let _ = worker.join();
    }

    // Consumed unconditionally, whatever `result` turns out to be below:
    // a pending Sources-page scan summary is only ever valid for the
    // very next reload completion, never a later one (requirement:
    // never invent a state transition - if this reload doesn't land in
    // `Ready`, there is no `last_scan_summary` to attach it to, so it
    // is simply dropped rather than held over).
    let pending_source_scan_summary = pending_source_scan_summary.take();
    let mut history = None;
    let mut feedback = None;
    *database_state = match result {
        Ok(DatabaseOutcome::Loaded(snapshot)) => DatabaseState::Ready {
            snapshot: Box::new(snapshot),
            last_scan_summary: pending_source_scan_summary,
        },
        Ok(DatabaseOutcome::Scanned {
            snapshot,
            scan_summary,
            upgrade,
        }) => {
            let activity = match &upgrade {
                Some(report) => format_database_upgrade_success(report, &scan_summary),
                None => format_scan_activity(&scan_summary),
            };
            history = Some(HistoryEntry::new(
                ActivityAction::LibraryDatabase,
                None,
                ActivityOutcome::Completed,
                activity.clone(),
            ));
            if upgrade.is_some() {
                feedback = Some(ActionFeedback {
                    succeeded: true,
                    message: activity,
                    cleanup: None,
                    warning: None,
                    more_information: None,
                });
            }
            DatabaseState::Ready {
                snapshot: Box::new(snapshot),
                last_scan_summary: Some(scan_summary),
            }
        }
        Err(DatabaseLoadError::NotCreated { database_path }) => {
            DatabaseState::NotCreated { database_path }
        }
        Err(DatabaseLoadError::Outdated { health }) => DatabaseState::Outdated { health, previous },
        Err(DatabaseLoadError::Failed { message }) => {
            history = Some(HistoryEntry::new(
                ActivityAction::LibraryDatabase,
                None,
                ActivityOutcome::Failed,
                message.clone(),
            ));
            DatabaseState::Error { message, previous }
        }
    };

    Some(DatabaseLoadSettled { history, feedback })
}

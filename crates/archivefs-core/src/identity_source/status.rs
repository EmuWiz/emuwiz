//! Provider status, and the internal API later stages call.
//!
//! Stage 1B builds no CLI and no GUI, but both will need the same handful of
//! operations. They live here so that adding a command or a card is wiring rather
//! than design, and so the rules - a disabled source makes no request, removal
//! needs confirmation, offline browsing never touches the network - are enforced
//! in one place instead of in each caller.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use super::cache::{
    CacheRefusal, IdentityCache, IdentityCacheLocation, load_cache, publish_cache, remove_cache,
};
/// Where a stopped read of RomM's list leaves its resume point, beside the cache.
const CHECKPOINT_FILE: &str = "romm-import-checkpoint.json";
/// The records of that resume point, one per line, only ever added to.
const CHECKPOINT_RECORDS_FILE: &str = "romm-import-checkpoint-records.jsonl";
/// The small file naming a resume point. Records written before the split sit in
/// `records`; newer ones are counted here and kept in the records file.
#[derive(Serialize, serde::Deserialize)]
struct CheckpointHeader {
    server_id: String,
    source_fingerprint: String,
    names_only: bool,
    imported_at: i64,
    next_offset: u32,
    page_size: u32,
    server_total: Option<u64>,
    #[serde(default)]
    record_count: Option<usize>,
    #[serde(default)]
    record_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    records: Vec<ExternalIdentityRecord>,
}
/// A resume point older than this is not used: the list has probably moved on.
const CHECKPOINT_MAX_AGE_SECONDS: i64 = 24 * 60 * 60;

use super::earlier_checksums::EarlierChecksums;
use super::hashing::LocalHashCache;
use super::matching::{IdentityGroup, LocalFileFacts, PathClaims, build_groups, match_record};
use super::model::{ExternalIdentityRecord, IdentityImportCounts, IdentityProvider};
use super::romm::capability::RommCapabilityReport;
use super::romm::client::{RommClient, RommRequestError, RommTransport};
use super::romm::config::{RommSourceConfig, ValidatedRommSource};
use super::romm::import::{
    CheckpointView, ImportCheckpoint, ImportFailure, ImportOutcome, ImportPlan, ImportScope,
    ResumeState, carry_file_detail, import_identity_planned, import_identity_walk,
    source_fingerprint,
};
use super::romm::updated::{OVERLAP_SECONDS, format_utc, newest_update};

/// Where a source is in its lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ProviderState {
    /// No URL, no token, nothing to do.
    NotConfigured,
    /// Configured but switched off. Nothing connects.
    Disabled,
    /// Configured and enabled, but no import has run yet.
    ///
    /// Distinct from both `Ready` and `Error`: there is no cache to serve, and
    /// nothing has gone wrong either. Reporting this as an error told people to
    /// go looking for a fault that did not exist.
    NeverImported,
    /// An import is running.
    Importing,
    /// A cache is published and the instance was reachable at last check.
    Ready,
    /// A cache is published and being served without the instance being
    /// reachable. Not an error: this is the offline case working as intended.
    ReadyOffline,
    /// A cache is published but something about it no longer fits - the mapping
    /// changed, or many records went stale.
    Stale { detail: String },
    /// The last operation failed. A previous cache may still be serving.
    Error { detail: String },
}

impl ProviderState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NotConfigured => "Not configured",
            Self::Disabled => "Disabled",
            Self::NeverImported => "Enabled, nothing imported yet",
            Self::Importing => "Importing",
            Self::Ready => "Ready",
            Self::ReadyOffline => "Ready (offline)",
            Self::Stale { .. } => "Stale",
            Self::Error { .. } => "Error",
        }
    }

    /// Whether cached identity can be served in this state.
    pub fn can_browse(&self) -> bool {
        matches!(
            self,
            Self::Ready | Self::ReadyOffline | Self::Stale { .. } | Self::Error { .. }
        )
    }
}

/// Everything a status view needs. Contains no secret: the token appears
/// nowhere, and the server is identified by its approved origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderStatus {
    pub provider: IdentityProvider,
    pub state: ProviderState,
    /// The approved origin, when configured. Never a token.
    pub server_id: Option<String>,
    pub server_version: Option<String>,
    pub platforms_imported: usize,
    pub records_imported: usize,
    pub counts: IdentityImportCounts,
    pub invalid_hashes: usize,
    pub unknown_platforms: usize,
    /// Translated paths claimed by more than one record.
    pub duplicate_mappings: usize,
    pub multi_file_groups: usize,
    pub last_successful_refresh_unix_seconds: Option<i64>,
    pub last_error: Option<String>,
    pub cache_size_bytes: Option<u64>,
    pub cache_path: Option<PathBuf>,
    /// How many records have a locally computed hash available.
    pub locally_verified: usize,
}

impl ProviderStatus {
    /// The status of a source that has never been configured.
    pub fn not_configured(provider: IdentityProvider) -> Self {
        Self {
            provider,
            state: ProviderState::NotConfigured,
            server_id: None,
            server_version: None,
            platforms_imported: 0,
            records_imported: 0,
            counts: IdentityImportCounts::default(),
            invalid_hashes: 0,
            unknown_platforms: 0,
            duplicate_mappings: 0,
            multi_file_groups: 0,
            last_successful_refresh_unix_seconds: None,
            last_error: None,
            cache_size_bytes: None,
            cache_path: None,
            locally_verified: 0,
        }
    }

    /// Builds a status from a published cache.
    pub fn from_cache(
        cache: &IdentityCache,
        location: &IdentityCacheLocation,
        hashes: &LocalHashCache,
        state: ProviderState,
    ) -> Self {
        let claims = PathClaims::of(&cache.records);
        Self {
            provider: cache.provider,
            state,
            server_id: Some(cache.server_id.clone()),
            server_version: cache.server_version.clone(),
            platforms_imported: cache.platforms.len(),
            records_imported: cache.records.len(),
            counts: cache.counts(),
            invalid_hashes: cache.rejected_hashes.len(),
            unknown_platforms: cache.unknown_platforms.len(),
            duplicate_mappings: claims.contested().len(),
            multi_file_groups: build_groups(&cache.records).len(),
            last_successful_refresh_unix_seconds: Some(cache.imported_at_unix_seconds),
            last_error: None,
            cache_size_bytes: location.cache_size_bytes(),
            cache_path: Some(location.cache_path()),
            locally_verified: cache
                .records
                .iter()
                .filter(|record| {
                    record
                        .archivefs_path
                        .as_deref()
                        .is_some_and(|path| hashes.get(path).is_some())
                })
                .count(),
        }
    }
}

/// The internal API later stages call. One place, so the rules hold for every
/// caller.
pub struct IdentitySourceApi {
    location: IdentityCacheLocation,
}

impl IdentitySourceApi {
    pub fn new(identity_root: &Path, provider: IdentityProvider) -> Self {
        Self {
            location: IdentityCacheLocation::new(identity_root, provider),
        }
    }

    pub fn location(&self) -> &IdentityCacheLocation {
        &self.location
    }

    /// Tests the connection and reports capabilities.
    ///
    /// The only operation that contacts the instance without a cache, and it is
    /// deliberately safe to run before a token exists - the heartbeat needs none.
    pub fn test_connection<T: RommTransport>(
        &self,
        source: &ValidatedRommSource,
        transport: &T,
        cancel: Option<&AtomicBool>,
    ) -> Result<RommCapabilityReport, RommRequestError> {
        RommClient::new(source, transport).capability_report(cancel)
    }

    /// Imports, matches and publishes, in that order.
    ///
    /// Nothing touches the live cache until the very last step, and a failure at
    /// any point leaves it untouched.
    ///
    /// The inputs arrive as a [`RefreshRequest`] rather than as eight parameters:
    /// a caller assembling a refresh has to supply a source, a transport, a
    /// capability report, a hash cache and two callbacks, and naming them at the
    /// call site is what makes that legible.
    pub fn refresh<T: RommTransport>(
        &self,
        request: RefreshRequest<'_, T>,
        facts_for: impl FnMut(&ExternalIdentityRecord) -> LocalFileFacts,
        on_progress: impl FnMut(super::romm::import::ImportProgress),
    ) -> Result<RefreshSummary, ImportFailure> {
        self.refresh_with_notes(request, false, facts_for, on_progress, &mut |_| {})
    }

    /// [`Self::refresh`] with two additions. `names_only` reads names, paths and
    /// hashes without the per-file lists (a rename needs nothing more), and keeps
    /// what the last full read knew about each game's files. Either way, a read
    /// that stopped part-way is continued from its last saved page when the same
    /// server reports the same total, and says so through `on_note`.
    pub fn refresh_with_notes<T: RommTransport>(
        &self,
        request: RefreshRequest<'_, T>,
        names_only: bool,
        facts_for: impl FnMut(&ExternalIdentityRecord) -> LocalFileFacts,
        on_progress: impl FnMut(super::romm::import::ImportProgress),
        on_note: &mut dyn FnMut(&str),
    ) -> Result<RefreshSummary, ImportFailure> {
        let RefreshRequest {
            source,
            transport,
            scope,
            capability,
            hashes,
            page_size,
            cancel,
            import_timeout,
        } = request;
        let resume = if matches!(scope, ImportScope::Full) {
            self.load_checkpoint()
        } else {
            None
        };
        // What saving resume points cost, counted for the log line at the end.
        let checkpoint_records = std::cell::Cell::new(0usize);
        let checkpoint_seconds = std::cell::Cell::new(0.0f64);
        let mut save = |view: &CheckpointView<'_>| {
            let began = std::time::Instant::now();
            checkpoint_records.set(checkpoint_records.get() + self.save_checkpoint(view));
            checkpoint_seconds.set(checkpoint_seconds.get() + began.elapsed().as_secs_f64());
        };
        let ImportOutcome {
            mut cache,
            progress,
            normalisation,
            adaptive,
            resume: resume_state,
            timing,
        } = import_identity_planned(
            source,
            transport,
            scope,
            capability,
            page_size,
            ImportPlan {
                names_only,
                resume,
                on_checkpoint: Some(&mut save),
            },
            on_progress,
            cancel,
            import_timeout,
        )?;
        match resume_state {
            ResumeState::Fresh => {}
            ResumeState::Resumed { records } => on_note(&format!(
                "Continued the earlier read of RomM's list: {records} games were already read."
            )),
            ResumeState::RestartedTotalChanged => on_note(
                "RomM's list changed since the earlier read stopped, so it is being read again from the start.",
            ),
        }
        if names_only
            && let Ok(previous) = load_cache(&self.location, None)
            && previous.server_id == cache.server_id
        {
            let carried = carry_file_detail(&mut cache.records, &previous);
            if carried > 0 {
                on_note(&format!(
                    "{carried} multi-file game(s) kept the file list from the last full read."
                ));
            }
        }

        // Matching happens before publication, so a published cache always has
        // verdicts in it and browsing never has to compute them.
        super::matching::match_all(&mut cache.records, hashes, facts_for, cancel)
            .map_err(|_| ImportFailure::Cancelled)?;
        cache.sort_deterministically();

        let publishing = std::time::Instant::now();
        // What RomM read at places this import no longer lists goes on its own
        // file first: it is the only proof of what was there.
        if let Ok(previous) = load_cache(&self.location, None)
            && let Err(error) =
                EarlierChecksums::of(&self.location).keep_before_replacing(&previous, &cache)
        {
            on_note(&format!(
                "The checksums of files that have moved could not be kept: {error}"
            ));
        }
        let path = publish_cache(&self.location, &cache).map_err(ImportFailure::Publish)?;
        let timing = RefreshTiming {
            requests: timing.requests,
            records_fetched: timing.records_fetched,
            records_written: checkpoint_records.get() + cache.records.len(),
            milliseconds_fetching: (timing.seconds_fetching * 1000.0) as u64,
            milliseconds_waiting: (timing.seconds_waiting * 1000.0) as u64,
            milliseconds_writing: ((checkpoint_seconds.get() + publishing.elapsed().as_secs_f64())
                * 1000.0) as u64,
        };
        log::info!(target: "romm_timing", "{}", timing.log_line());
        // Only after a successful publication is it safe to tidy up.
        let _ = super::cache::clean_temporary_files(&self.location);
        self.drop_checkpoint();
        Ok(RefreshSummary {
            cache_path: path,
            counts: cache.counts(),
            platforms: cache.platforms.len(),
            records: cache.records.len(),
            invalid_hashes: normalisation.rejected_hashes.len(),
            unknown_platforms: normalisation.unknown_platforms.len(),
            // Entries RomM returned that carried no usable identity at all,
            // so they never became a record and were never in a position to
            // carry game information either.
            game_information_failed: normalisation.skipped_records,
            groups: build_groups(&cache.records),
            progress,
            adaptive,
            timing,
            incremental: false,
            changed_game_ids: Vec::new(),
        })
    }

    /// Reads only what RomM changed since the newest update the held list knows,
    /// merges it into that list and publishes the result once.
    ///
    /// Every verdict already reached stays: only the records read again are
    /// matched afresh. Two guards keep it honest. A server that ignores
    /// `updated_after` would answer with everything, so the filtered total must
    /// be smaller than the unfiltered one or nothing is read this way. And a
    /// change filter cannot see a game removed from RomM, so when the server
    /// lists fewer games than are held, that is said and the held games are not
    /// dropped: a full refresh is what checks for removals.
    pub fn refresh_changes_with_notes<T: RommTransport>(
        &self,
        request: RefreshRequest<'_, T>,
        names_only: bool,
        facts_for: impl FnMut(&ExternalIdentityRecord) -> LocalFileFacts,
        on_progress: impl FnMut(super::romm::import::ImportProgress),
        on_note: &mut dyn FnMut(&str),
    ) -> Result<IncrementalRefresh, ImportFailure> {
        let RefreshRequest {
            source,
            transport,
            scope,
            capability,
            hashes,
            page_size,
            cancel,
            import_timeout,
        } = request;
        let not_possible = |why: &str| Ok(IncrementalRefresh::NotPossible(why.to_string()));
        if !matches!(scope, ImportScope::Full) {
            return not_possible("only a whole list can be refreshed by its changes");
        }
        if let Some(reason) = capability.api.blocking_reason() {
            return Err(ImportFailure::NotCapable { detail: reason });
        }
        let Ok(mut cache) = load_cache(&self.location, None) else {
            return not_possible("there is no earlier list to start from");
        };
        if cache.server_id != source.server_id()
            || cache.source_fingerprint != source_fingerprint(source)
            || cache.records.is_empty()
        {
            return not_possible("the earlier list is from another server or other settings");
        }
        let Some(newest) = newest_update(&cache.records) else {
            return not_possible("the earlier list carries no update times");
        };
        let after = format_utc(newest - OVERLAP_SECONDS);

        // Two one-record questions settle whether the filter does anything.
        let client = RommClient::new(source, transport);
        let asking = std::time::Instant::now();
        let unfiltered = client
            .roms_page_query(1, 0, false, None, cancel)
            .map_err(ImportFailure::Request)?
            .total;
        let narrowed = match client.roms_page_query(1, 0, false, Some(&after), cancel) {
            Ok(page) => page.total,
            // An older RomM that rejects the question outright is not an error
            // of this refresh: the whole list is read instead.
            Err(super::romm::client::RommRequestError::HttpStatus { .. }) => {
                return not_possible("this RomM did not accept a question about what changed");
            }
            Err(error) => return Err(ImportFailure::Request(error)),
        };
        let probing = asking.elapsed().as_secs_f64();
        if unfiltered > 1 && narrowed >= unfiltered {
            return not_possible(
                "RomM did not narrow its answer to what changed, so the whole list is read",
            );
        }

        let mut outcome = import_identity_walk(
            source,
            transport,
            ImportScope::Full,
            capability,
            page_size,
            ImportPlan {
                names_only,
                resume: None,
                on_checkpoint: None,
            },
            on_progress,
            cancel,
            import_timeout,
            Some(&after),
        )?;
        let mut fresh = std::mem::take(&mut outcome.cache.records);
        if names_only {
            carry_file_detail(&mut fresh, &cache);
        }
        let changed_game_ids: Vec<String> = fresh
            .iter()
            .map(|record| record.provider_game_id.clone())
            .collect();
        let read_again: std::collections::HashSet<(String, Option<String>)> = fresh
            .iter()
            .map(|record| {
                (
                    record.provider_game_id.clone(),
                    record.provider_file_id.clone(),
                )
            })
            .collect();
        cache.records.retain(|record| {
            !read_again.contains(&(
                record.provider_game_id.clone(),
                record.provider_file_id.clone(),
            ))
        });
        let kept = cache.records.len();
        cache.records.extend(fresh);
        super::matching::match_from(&mut cache.records, kept, hashes, facts_for, cancel)
            .map_err(|_| ImportFailure::Cancelled)?;
        cache.platforms = outcome.cache.platforms;
        cache.server_version = outcome.cache.server_version;
        cache.imported_at_unix_seconds = outcome.cache.imported_at_unix_seconds;
        cache.server_reported_total = Some(unfiltered);
        for hash in outcome.cache.rejected_hashes {
            if !cache.rejected_hashes.contains(&hash) {
                cache.rejected_hashes.push(hash);
            }
        }
        for platform in outcome.cache.unknown_platforms {
            if !cache.unknown_platforms.contains(&platform) {
                cache.unknown_platforms.push(platform);
            }
        }
        cache.sort_deterministically();

        let held = cache.records.len() as u64;
        if unfiltered < held {
            on_note(&format!(
                "RomM now lists {unfiltered} games and {held} are held here, so some may have been \
                 removed from RomM. A full refresh checks for that; nothing was dropped."
            ));
        }
        on_note(&format!(
            "Read only what RomM changed: {} game(s) were read again of {unfiltered}.",
            changed_game_ids.len()
        ));

        let publishing = std::time::Instant::now();
        let path = publish_cache(&self.location, &cache).map_err(ImportFailure::Publish)?;
        let _ = super::cache::clean_temporary_files(&self.location);
        let timing = RefreshTiming {
            requests: outcome.timing.requests + 2,
            records_fetched: outcome.timing.records_fetched,
            records_written: cache.records.len(),
            milliseconds_fetching: ((outcome.timing.seconds_fetching + probing) * 1000.0) as u64,
            milliseconds_waiting: (outcome.timing.seconds_waiting * 1000.0) as u64,
            milliseconds_writing: (publishing.elapsed().as_secs_f64() * 1000.0) as u64,
        };
        log::info!(target: "romm_timing", "{} incremental=true", timing.log_line());
        Ok(IncrementalRefresh::Done(Box::new(RefreshSummary {
            cache_path: path,
            counts: cache.counts(),
            platforms: cache.platforms.len(),
            records: cache.records.len(),
            invalid_hashes: outcome.normalisation.rejected_hashes.len(),
            unknown_platforms: outcome.normalisation.unknown_platforms.len(),
            game_information_failed: outcome.normalisation.skipped_records,
            groups: build_groups(&cache.records),
            progress: outcome.progress,
            adaptive: outcome.adaptive,
            timing,
            incremental: true,
            changed_game_ids,
        })))
    }

    pub(crate) fn checkpoint_path(&self) -> PathBuf {
        self.location.directory().join(CHECKPOINT_FILE)
    }

    /// A saved, still usable resume point, if there is one.
    ///
    /// The small header file names the resume point; the records themselves are
    /// in an append-only file beside it, of which the header says how many lines
    /// (and bytes) belong to it. A header from before that split carried the
    /// records itself and is still read.
    pub(crate) fn load_checkpoint(&self) -> Option<ImportCheckpoint> {
        use std::io::BufRead;
        let bytes = std::fs::read(self.checkpoint_path()).ok()?;
        let header: CheckpointHeader = serde_json::from_slice(&bytes).ok()?;
        let age = super::romm::import::now_unix_seconds() - header.imported_at;
        if !(0..=CHECKPOINT_MAX_AGE_SECONDS).contains(&age) {
            return None;
        }
        let records = match header.record_count {
            None => header.records,
            Some(count) => {
                let file = std::fs::File::open(self.checkpoint_records_path()).ok()?;
                let mut records = Vec::with_capacity(count);
                for line in std::io::BufReader::new(file).lines().take(count) {
                    records.push(serde_json::from_str(&line.ok()?).ok()?);
                }
                if records.len() != count {
                    return None;
                }
                records
            }
        };
        Some(ImportCheckpoint {
            server_id: header.server_id,
            source_fingerprint: header.source_fingerprint,
            names_only: header.names_only,
            imported_at: header.imported_at,
            next_offset: header.next_offset,
            page_size: header.page_size,
            server_total: header.server_total,
            records,
        })
    }

    pub(crate) fn checkpoint_records_path(&self) -> PathBuf {
        self.location.directory().join(CHECKPOINT_RECORDS_FILE)
    }

    /// Best effort: a checkpoint that cannot be written only means a stopped read
    /// starts again from the first record, as it always did.
    ///
    /// Writes only the records the last checkpoint of the same read did not
    /// already hold, so the bytes written over a whole read are the size of the
    /// list once, not once per checkpoint. Returns how many records it wrote.
    pub(crate) fn save_checkpoint(&self, view: &CheckpointView<'_>) -> usize {
        use std::io::{Seek, SeekFrom, Write};
        let directory = self.location.directory();
        if std::fs::create_dir_all(directory).is_err() {
            return 0;
        }
        // What the last checkpoint of this same read already holds.
        let (already, already_bytes) = std::fs::read(self.checkpoint_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CheckpointHeader>(&bytes).ok())
            .filter(|old| {
                old.server_id == view.server_id
                    && old.source_fingerprint == view.source_fingerprint
                    && old.names_only == view.names_only
                    && old.imported_at == view.imported_at
            })
            .and_then(|old| old.record_count.map(|count| (count, old.record_bytes)))
            .filter(|(count, _)| *count <= view.records.len())
            .unwrap_or((0, 0));
        let mut batch: Vec<u8> = Vec::new();
        for record in &view.records[already..] {
            if serde_json::to_writer(&mut batch, record).is_err() {
                return 0;
            }
            batch.push(b'\n');
        }
        let appended = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(self.checkpoint_records_path())?;
            // Anything past the last header's bytes is an unfinished earlier
            // write and is cut off before this one is added.
            file.set_len(already_bytes)?;
            file.seek(SeekFrom::Start(already_bytes))?;
            file.write_all(&batch)?;
            file.sync_all()
        })();
        if appended.is_err() {
            return 0;
        }
        let header = CheckpointHeader {
            server_id: view.server_id.to_string(),
            source_fingerprint: view.source_fingerprint.to_string(),
            names_only: view.names_only,
            imported_at: view.imported_at,
            next_offset: view.next_offset,
            page_size: view.page_size,
            server_total: view.server_total,
            record_count: Some(view.records.len()),
            record_bytes: already_bytes + batch.len() as u64,
            records: Vec::new(),
        };
        let Ok(bytes) = serde_json::to_vec(&header) else {
            return 0;
        };
        let temporary = directory.join(format!(
            ".romm-import-checkpoint-{}.tmp",
            std::process::id()
        ));
        let written = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, self.checkpoint_path())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
            return 0;
        }
        view.records.len() - already
    }

    fn drop_checkpoint(&self) {
        let _ = std::fs::remove_file(self.checkpoint_path());
        let _ = std::fs::remove_file(self.checkpoint_records_path());
    }

    /// Opens the published cache. Makes no network request, which is what offline
    /// browsing relies on.
    pub fn open_cache(&self, expected_server: Option<&str>) -> Result<IdentityCache, CacheRefusal> {
        load_cache(&self.location, expected_server)
    }

    /// One bounded page of cached records.
    pub fn list_records(
        &self,
        cache: &IdentityCache,
        offset: usize,
        limit: usize,
    ) -> Vec<ExternalIdentityRecord> {
        cache.page(offset, limit).to_vec()
    }

    /// Matches one EmuWiz path against the cache, for a details view.
    ///
    /// Uses only a cached hash, never computing one, so opening a game's details
    /// cannot start reading a four-gigabyte file.
    pub fn match_path(
        &self,
        cache: &IdentityCache,
        path: &Path,
        facts: &LocalFileFacts,
        hashes: &LocalHashCache,
    ) -> Option<(ExternalIdentityRecord, super::matching::MatchOutcome)> {
        let record = cache.record_for_path(path)?.clone();
        let claims = PathClaims::of(&cache.records);
        let outcome = match_record(&record, facts, &claims, hashes);
        Some((record, outcome))
    }

    /// Every cached record with a conflict.
    pub fn list_conflicts(&self, cache: &IdentityCache) -> Vec<ExternalIdentityRecord> {
        cache.conflicts().into_iter().cloned().collect()
    }

    /// The status summary, working from whatever is on disk.
    ///
    /// `reachable` says whether the instance answered recently, which is the only
    /// difference between `Ready` and `ReadyOffline`. Passing `false` never makes
    /// this contact anything.
    pub fn status(
        &self,
        config: &RommSourceConfig,
        hashes: &LocalHashCache,
        reachable: bool,
    ) -> ProviderStatus {
        if config.url.trim().is_empty() {
            return ProviderStatus::not_configured(IdentityProvider::Romm);
        }
        if !config.enabled {
            let mut status = ProviderStatus::not_configured(IdentityProvider::Romm);
            status.state = ProviderState::Disabled;
            status.cache_size_bytes = self.location.cache_size_bytes();
            return status;
        }
        match self.open_cache(None) {
            Ok(cache) => {
                let counts = cache.counts();
                // A cache whose records are mostly stale is reported as stale
                // rather than as ready: the identity is there, but it no longer
                // describes the library.
                let state = if counts.total > 0 && counts.stale * 2 > counts.total {
                    ProviderState::Stale {
                        detail: format!(
                            "{} of {} records point at files that are missing or changed",
                            counts.stale, counts.total
                        ),
                    }
                } else if reachable {
                    ProviderState::Ready
                } else {
                    ProviderState::ReadyOffline
                };
                ProviderStatus::from_cache(&cache, &self.location, hashes, state)
            }
            Err(CacheRefusal::Missing) => {
                let mut status = ProviderStatus::not_configured(IdentityProvider::Romm);
                // Configured and enabled but never imported. Neither `Ready` -
                // there is no fake ready state before a first import - nor an
                // error, because nothing has failed.
                status.state = ProviderState::NeverImported;
                status
            }
            Err(refusal) => {
                let mut status = ProviderStatus::not_configured(IdentityProvider::Romm);
                status.state = ProviderState::Error {
                    detail: refusal.detail(),
                };
                status.last_error = Some(refusal.detail());
                status.cache_size_bytes = self.location.cache_size_bytes();
                status
            }
        }
    }

    /// Disables the source. Configuration only - the cache is kept, so browsing
    /// can be re-enabled without another import.
    pub fn disable(&self, config: &mut RommSourceConfig) {
        config.enabled = false;
    }

    /// Removes the cached identity.
    ///
    /// `confirmed` is the boundary a CLI or GUI must cross: this function refuses
    /// unless the caller has already asked, so the confirmation cannot be
    /// forgotten in one caller and remembered in another.
    pub fn remove_cached_identity(&self, confirmed: bool) -> Result<bool, RemovalRefusal> {
        if !confirmed {
            return Err(RemovalRefusal::NotConfirmed);
        }
        let removed = remove_cache(&self.location).map_err(|error| RemovalRefusal::Failed {
            detail: error.kind().to_string(),
        })?;
        let _ = super::cache::clean_temporary_files(&self.location);
        Ok(removed)
    }
}

/// Why cached identity was not removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "reason")]
pub enum RemovalRefusal {
    /// The caller did not confirm.
    NotConfirmed,
    Failed {
        detail: String,
    },
}

impl RemovalRefusal {
    pub fn detail(&self) -> String {
        match self {
            Self::NotConfirmed => {
                "removing cached identity needs explicit confirmation; nothing was removed"
                    .to_string()
            }
            Self::Failed { detail } => format!("the cache could not be removed: {detail}"),
        }
    }
}

/// Everything one refresh needs.
///
/// A struct rather than a long parameter list, so a call site reads as a
/// description of the operation and a later stage cannot transpose two arguments
/// of the same type.
pub struct RefreshRequest<'a, T: RommTransport> {
    pub source: &'a ValidatedRommSource,
    pub transport: &'a T,
    pub scope: ImportScope,
    pub capability: &'a RommCapabilityReport,
    /// Already-computed local hashes. Never added to by a refresh: matching uses
    /// what is there and does not start hashing.
    pub hashes: &'a LocalHashCache,
    /// The page size to start with. Adaptive paging may step below it if a
    /// response is too large; it is never exceeded.
    pub page_size: u32,
    pub cancel: Option<&'a AtomicBool>,
    /// How long this import may run before it is abandoned - the previous
    /// cache is left untouched either way. See
    /// [`super::settings::ProviderSettings::effective_import_timeout`] for
    /// where a caller derives this from the person's own configuration.
    pub import_timeout: std::time::Duration,
}

/// What a successful refresh produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefreshSummary {
    pub cache_path: PathBuf,
    pub counts: IdentityImportCounts,
    pub platforms: usize,
    pub records: usize,
    pub invalid_hashes: usize,
    pub unknown_platforms: usize,
    /// Entries RomM returned that never became a cached record at all (no
    /// usable identity), and so could not be checked for game information
    /// either.
    pub game_information_failed: usize,
    pub groups: Vec<IdentityGroup>,
    pub progress: super::romm::import::ImportProgress,
    /// What adaptive paging had to do to get through the catalogue.
    pub adaptive: super::romm::import::AdaptivePagination,
    /// What the refresh cost, as it was logged.
    pub timing: RefreshTiming,
    /// Whether only what RomM changed was read and merged into the list held.
    pub incremental: bool,
    /// The games that were read again, when `incremental`: the only ones whose
    /// platform enrichment has anything new to say.
    pub changed_game_ids: Vec<String>,
}

/// What asking for only the changes came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncrementalRefresh {
    /// The changes were read and merged, and the list published.
    Done(Box<RefreshSummary>),
    /// Reading only the changes was not safe or not possible, and nothing was
    /// changed: the reason, in a sentence, for the caller to say before it
    /// reads the whole list instead.
    NotPossible(String),
}

/// What one refresh cost, so a real refresh can be measured instead of guessed
/// at. Only counts and seconds: nothing about the server or its records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RefreshTiming {
    /// Requests made while reading the list.
    pub requests: u32,
    pub records_fetched: usize,
    /// Records written to disk: resume points plus the published list.
    pub records_written: usize,
    pub milliseconds_fetching: u64,
    /// Time given to a person at the window between pages.
    pub milliseconds_waiting: u64,
    /// Time writing resume points and the published list.
    pub milliseconds_writing: u64,
}

impl RefreshTiming {
    /// The one line a refresh logs when it ends.
    pub fn log_line(&self) -> String {
        format!(
            "romm refresh requests={} records_fetched={} records_written={} \
             seconds_fetching={:.1} seconds_waiting={:.1} seconds_writing={:.1}",
            self.requests,
            self.records_fetched,
            self.records_written,
            self.milliseconds_fetching as f64 / 1000.0,
            self.milliseconds_waiting as f64 / 1000.0,
            self.milliseconds_writing as f64 / 1000.0
        )
    }
}

//! The DAT Sources page: register local DAT catalogues, check them, audit
//! against them.
//!
//! # Why this page exists
//!
//! DAT parsing, indexing, and the read-only audit have shipped for a while,
//! reachable only through `archivefs-cli dat …`, and only ever for a path typed
//! afresh each time. There was nowhere to *keep* a DAT. This page is that
//! place, and everything it does calls the same core the CLI does.
//!
//! # The shape, following Cheat Sources
//!
//! Authoritative state becomes a [`DatSourcesPageView`] through a pure
//! function, and the drawing code only draws. The properties worth testing
//! here (that a disabled source is still listed, that removing one does not
//! delete a file, that an audit reports only verdicts the core produced) are
//! data questions, answerable without a frame buffer.
//!
//! [`DatSourcesPageState`] holds a `saved` registry and a `draft` one. Edits
//! touch the draft; the file is written only on Save. The difference between
//! the two *is* the unsaved-change state, so "is this dirty?" cannot drift from
//! "would saving change anything?".
//!
//! # One background job at a time
//!
//! Validating a 200 MB catalogue and auditing a library are both long enough to
//! freeze a window, so both run on a worker thread with a cancellation flag and
//! a bounded progress channel. One job runs at a time: a second concurrent
//! parse of the same source would race for no benefit, and the design this
//! follows calls for at most one source operation in flight.
//!
//! # Nothing here writes to a ROM
//!
//! The page writes only its own durable DAT configuration: the local registry,
//! typed managed-source configuration, and persisted TOSEC pack selections.
//! Validation reads DAT files; an audit reads DAT files and ROMs. Removing a
//! source removes a registry entry. There is no rename, move, delete, archive
//! rewrite, or symlink change anywhere on this page, and none is deferred
//! behind a flag - the capability is simply not present.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Instant;

use archivefs_core::dat::catalogue_selection::{CatalogueAvailability, CatalogueRef};
use archivefs_core::dat::classification::{
    ContentSelectionPolicy, DatContentClassification, DatContentSummary,
};
use archivefs_core::dat::limits::DatLimits;
use archivefs_core::dat::mame_arcade_join::{MAME_0174_SHA256, MAME_0174_VERSION};
use archivefs_core::dat::managed_sources::{
    ManagedDatSources, default_managed_dat_sources_config_path, load_managed_dat_sources_from,
    resolve_fbneo_source, resolve_managed_dat_sources, resolve_redump_bios_sources,
    resolve_redump_games_sources, save_managed_dat_sources_to,
};
use archivefs_core::dat::model::{DatEcosystem, DatFormat};
use archivefs_core::dat::parser::DiagnosticSeverity;
use archivefs_core::dat::parsers::parse_dat_file;
use archivefs_core::dat::policy::{
    ClonePolicy, DatPolicyConfig, EffectiveDatPolicy, LanguageId, LanguagePreference, PolicyField,
    RegionId, RevisionPolicy, participating_sources, resolve, validate_policy_config,
};
use archivefs_core::dat::rename_apply::{
    ApplyError, ApplyExecution, ApplyOutcome, EntryState, ExactResumeExecution,
    ExactResumeInspection, ExactResumeOutcome, HardConflictMode, RecoveryCleanupClassification,
    RecoveryHistoryState, RollbackOutcome, RollbackResult, TransactionEntry, TransactionState,
    apply_transaction, archive_recovery_transactions, classify_recovery_cleanup,
    inspect_exact_resume, load_recovery_history_state, resume_exact_transaction,
};
use archivefs_core::dat::rename_plan::{
    PortabilityAssessment, PortabilityTarget, ProposalState, RenamePlan, RenamePlanContext,
    ReviewDecision, assess_component, build_rename_plan,
};
use archivefs_core::dat::rom_organisation::{game_rename::ReservedWatch, rename_guard};
use archivefs_core::dat::sources::audit_run::{
    CombinedDatAuditRequest, CombinedDatAuditSource, DatAuditOutcome, DatAuditProgress,
    DatAuditRequest, run_combined_dat_audit_with_targets, run_dat_audit_with_targets,
};
use archivefs_core::dat::sources::audit_targets::RemoteCount;
use archivefs_core::dat::sources::recognition::CatalogueUse;
use archivefs_core::dat::sources::{
    DatFileOutcome, DatHealthState, DatSourceEntry, DatSourceHealth, DatSourceKind,
    DatSourceRegistry, DatSourcesRevision, DatSourcesSaveError, DatValidationReport,
    UnresolvedDatSetting, load_dat_sources_config_with_revision,
    save_dat_sources_config_if_unchanged, suggest_display_name, validate_dat_source,
};
use archivefs_core::dat::tosec_release_pack::{
    PackAvailability, PersistedTosecPack, TosecManagedCandidate, TosecManagedSnapshotStore,
    TosecPackDat, TosecRevisionComparison, TosecSelectionKey, default_tosec_packs_path,
    load_tosec_packs, save_tosec_packs,
};
use archivefs_core::dat::updates::{
    HttpsManagedDatTransport, ManagedDatProvider, ManagedDatReadOnlySource,
    ManagedDatSourceDescriptor, ManagedDatSourceId, ManagedDatState, ManagedDatUpdateFailureKind,
    ManagedDatUpdateOptions, ManagedDatUpdateOutcome, ManagedDatUpdatePolicy, RedumpBiosSystem,
    RedumpGameSystem, check_managed_dat_update, import_managed_fbneo_dat, managed_dat_root,
    rollback_managed_dat_to_previous, update_managed_dat,
};
use archivefs_core::identity_source::no_intro::{
    NoIntroPackActivationReport, NoIntroPackClassification, NoIntroPackComparison,
    NoIntroPackDelta, NoIntroPackImportReport, NoIntroPackImportStatus, NoIntroPackInspection,
    activate_staged_no_intro_pack_at, compare_staged_no_intro_entries_at,
    compare_staged_no_intro_pack_at, load_current_no_intro_pack_summary,
    load_no_intro_snapshots_in_use_at, load_staged_no_intro_pack_summary_at,
    report_no_intro_lifecycle, rollback_no_intro_pack_at, stage_no_intro_pack,
};
use archivefs_core::safe_read::TrustedRoots;
use archivefs_core::source_availability::Bounded;
use eframe::egui;
use sha2::{Digest, Sha256};

use crate::dat_catalogue_picker::{DatCataloguePickerState, DatCatalogueWorkflow};
use crate::dat_coverage_panel::{
    CoverageLoad, CoveragePanelRequest, CoverageUnitView, MISSING_PAGE_SIZE, MissingListView,
    SourceCoverageEntry, is_arcade_ecosystem, project_arcade, project_canonical,
    show_coverage_section,
};
use crate::repair_history_page::presentation::{self, Tier};
// The page adapters moved here from `main.rs` still spell their own page's
// items `dat_sources_page::…`; keeping that name in scope leaves the moved
// bodies byte-for-byte identical to what `main.rs` ran.
use crate::dat_sources_page;
use crate::ui::{components as widgets, theme};
use crate::{
    ActivityAction, ActivityOutcome, ArchiveFsApp, Config, HistoryEntry, MainView,
    database_state_path,
};

mod add_any;
mod auto_adopt;
mod auto_card;
mod custom;
mod family_status_panel;
mod file_looks;
pub(crate) mod front;
mod import_lists;
pub(crate) mod in_place;
mod kept;
mod libretro_card;
pub(crate) mod long_list;
mod native_verification;
mod no_intro_check;
pub(crate) mod pack_autodetect;
mod pack_check;
mod platform_corrections_panel;
mod put_back;
mod save_result;
mod status;
mod suggested;
mod tosec_job;
mod tosec_packs;
#[cfg(test)]
pub(crate) use save_result::{DatSaveOutcome as FixtureDatSaveOutcome, persist_audit};
pub(crate) mod canonical_preview;
pub(crate) mod simple;
mod update_all;
mod update_health;
mod your_systems;
use save_result::{DatSaveOperation, DatSaveOutcome, DatSaveResult};

#[path = "dat_sources_page/authority_projection.rs"]
mod authority_projection;
#[path = "verify_summary.rs"]
mod verify_summary;
use authority_projection::{
    AuthorityEvidenceFact, AuthorityProjectionRow, freshness_label, project_platform,
};

/// Said once on the page, because a DAT audit is the one place a user might
/// reasonably expect a "fix it" button and there is deliberately not one.
pub(crate) const READ_ONLY_PROMISE: &str = "Your files won't be renamed unless you approve it. A DAT audit only reads files and \
     reports what it found; it does not move, delete or rewrite them.";
/// The short, simple promise shown on the page. Longer detail stays available
/// as a tooltip (`READ_ONLY_PROMISE`) but never front and centre.
pub(crate) const SAFE_PROMISE: &str = "Your files won't be renamed unless you approve it.";
pub(crate) const GAMES_ONLY_EXPLANATION: &str = "Games only hides entries confidently identified as things like magazines, music, demos, manuals, or other non-game material. Unknown entries are kept for review.";
/// The prominent, repeated statement the rename-planning section must show.
pub(crate) const PLAN_ONLY_PROMISE: &str = "Planning only — EmuWiz will not rename any files. This section derives suggested names \
     from verified DAT matches and explains them; nothing here changes, moves, deletes or rewrites \
     a file.";

/// Batches larger than this require a typed confirmation phrase such as
/// "RENAME 42 FILES" before any rename happens.
pub(crate) const TYPED_CONFIRMATION_THRESHOLD: usize = 8;

/// The exact phrase a user must type to confirm a large batch.
pub(crate) fn typed_confirmation_phrase(count: usize) -> String {
    format!("RENAME {count} FILES")
}

/// What Stage 1 supports, stated rather than implied by what happens to work.
pub(crate) const SUPPORTED_FORMATS: &str = "Logiqx XML (No-Intro, Redump) and ClrMamePro text (TOSEC, generic). Other formats are not \
     supported and are not silently accepted.";

/// How many progress messages may be queued before older ones are dropped.
///
/// A run over 25,000 files produces a message per file; if the window is busy,
/// an unbounded queue would grow until the run finished. Dropping progress is
/// free - the next message supersedes it - so the send is non-blocking and a
/// full channel simply means the display is a little behind.
const PROGRESS_QUEUE_DEPTH: usize = 64;

/// Files that must be processed before an ETA can be trusted at all.
const ETA_MIN_FILES: u64 = 100;

/// Seconds that must have elapsed before an ETA can be trusted at all.
const ETA_MIN_SECONDS: f64 = 5.0;

/// Blend for the exponential moving average of throughput: a single frame's
/// speed moves the estimate by this fraction of the way, so one fast sample
/// cannot make the ETA jump.
const ETA_SMOOTHING_ALPHA: f64 = 0.2;

// ---------------------------------------------------------------------------
// View model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatSaveState {
    Idle,
    Saved,
    Failed(String),
}

/// One source's row, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DatSourceRowView {
    pub(crate) arcade_verification: Option<String>,
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) path: String,
    pub(crate) kind_label: &'static str,
    pub(crate) enabled: bool,
    /// The assigned platform's display name, or `None` when unassigned.
    pub(crate) platform_display: Option<String>,
    /// The raw assigned ID, needed to keep the picker's exclusion list right.
    pub(crate) platform_id: Option<String>,
    /// The assignment names a platform this build does not know.
    pub(crate) platform_unresolved: bool,
    /// Formats the last validation actually saw. Empty until validated - this
    /// is never guessed from the filename.
    pub(crate) formats: Vec<String>,
    pub(crate) health_state: DatHealthState,
    pub(crate) health_detail: Option<String>,
    pub(crate) last_validated: Option<String>,
    /// The DAT changed since the stored verdict was taken, so the verdict
    /// describes a file that is no longer there.
    pub(crate) health_stale: bool,
    /// What must happen before an Audit can save verified disc order, or
    /// that an Audit is the next step. `None` when nothing is pending.
    pub(crate) audit_readiness: Option<String>,
    pub(crate) entry_count: Option<u64>,
    pub(crate) rom_count: Option<u64>,
    /// This row differs from what is on disk.
    pub(crate) changed: bool,
    /// A background job is running for this source.
    pub(crate) busy: bool,
    /// The last validation run's per-file breakdown, if one has been run.
    pub(crate) detail: Option<InspectView>,
    /// The last validation's diagnostics, grouped by (severity, code, message)
    /// and sorted by severity then code then message. Deterministic, bounded,
    /// and never reparsed to build.
    pub(crate) groups: Vec<DiagnosticGroupView>,
    /// The bounded safety limit stopped the last validation part-way through a
    /// folder, so the verdict covers only part of it. Must never be presented
    /// as "everything was checked".
    pub(crate) incomplete_load: bool,
    /// How many DAT files the last (incomplete) validation actually read.
    pub(crate) dat_files_read: Option<u64>,
    /// How many DAT files the folder holds, when genuinely known.
    pub(crate) dat_files_total: Option<u64>,
    /// Whether the full warning details are recorded in History & Logs. The
    /// card only ever points there when this is true; today the details are
    /// kept inline instead, so this stays false.
    pub(crate) history_link_available: bool,
    /// This is an existing user-local MAME file source for which the guarded
    /// replacement flow is available.  It is explicit view data so drawing
    /// never guesses authority from a filename.
    pub(crate) mame_replacement_available: bool,
    pub(crate) current_file_missing_or_invalid: bool,
    pub(crate) mame_replacement_checking: bool,
    pub(crate) mame_replacement_candidate: Option<MameReplacementCandidate>,
    /// Whether the library's games are checked against it, and why not.
    pub(crate) catalogue_use: CatalogueUse,
    /// For one whose header rules its system out: the system it names.
    pub(crate) named_system: Option<&'static str>,
    /// What tells it from the others of its name.
    pub(crate) told_apart: Option<String>,
    /// For one that is not an ordinary game list: what part it covers.
    pub(crate) covers: Option<suggested::Covers>,
    /// `catalogue_use` is what it will be after Save: the list, its file, its
    /// system or its switch has an unsaved change.
    pub(crate) use_unsaved: bool,
    /// The person chose its system, so that choice can be taken back.
    pub(crate) system_by_person: bool,
}

impl DatSourceRowView {
    /// Its name, with what tells it from others of that name.
    pub(crate) fn name_told_apart(&self) -> String {
        match &self.told_apart {
            Some(apart) => format!("{} \u{b7} {apart}", self.display_name),
            None => self.display_name.clone(),
        }
    }
}

impl Default for DatSourceRowView {
    fn default() -> Self {
        Self {
            arcade_verification: None,
            id: String::new(),
            display_name: String::new(),
            path: String::new(),
            kind_label: "DAT",
            enabled: false,
            platform_display: None,
            platform_id: None,
            platform_unresolved: false,
            formats: Vec::new(),
            health_state: DatHealthState::NotChecked,
            health_detail: None,
            last_validated: None,
            health_stale: false,
            audit_readiness: None,
            entry_count: None,
            rom_count: None,
            changed: false,
            busy: false,
            detail: None,
            groups: Vec::new(),
            incomplete_load: false,
            dat_files_read: None,
            dat_files_total: None,
            history_link_available: false,
            mame_replacement_available: false,
            current_file_missing_or_invalid: false,
            mame_replacement_checking: false,
            mame_replacement_candidate: None,
            catalogue_use: CatalogueUse::default(),
            named_system: None,
            told_apart: None,
            covers: None,
            use_unsaved: false,
            system_by_person: false,
        }
    }
}

/// A fully inspected local file awaiting the user's explicit approval.
/// Invalid candidates are retained too: the review card can then explain the
/// refusal without mutating the source or losing the useful file details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MameReplacementCandidate {
    pub(crate) source_id: String,
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) ecosystem: Option<DatEcosystem>,
    pub(crate) version: Option<String>,
    pub(crate) sha256: Option<String>,
    pub(crate) validation_error: Option<String>,
    health: Option<DatSourceHealth>,
}

impl MameReplacementCandidate {
    pub(crate) fn is_valid(&self) -> bool {
        self.validation_error.is_none() && self.health.is_some()
    }

    pub(crate) fn validation_result(&self) -> &str {
        self.validation_error
            .as_deref()
            .unwrap_or("Readable MAME DAT, not used yet")
    }
}

#[derive(Debug, Clone)]
struct MameReplacementContract {
    expected_version: Option<String>,
    expected_sha256: Option<String>,
}

fn mame_replacement_contract(entry: &DatSourceEntry) -> Option<MameReplacementContract> {
    if entry.kind != DatSourceKind::File || !entry.ownership.is_user_local() {
        return None;
    }
    if entry.id == "mame-0-174-arcade-xml" {
        return Some(MameReplacementContract {
            expected_version: Some(MAME_0174_VERSION.to_string()),
            expected_sha256: Some(MAME_0174_SHA256.to_string()),
        });
    }
    entry
        .health
        .arcade_catalogue_revisions
        .iter()
        .find(|revision| revision.ecosystem == DatEcosystem::MAMEArcade)
        .map(|revision| MameReplacementContract {
            expected_version: revision.version.clone(),
            expected_sha256: None,
        })
}

fn inspect_mame_replacement(
    entry: &DatSourceEntry,
    path: PathBuf,
    limits: DatLimits,
) -> MameReplacementCandidate {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "selected file".to_string());
    let mut candidate = MameReplacementCandidate {
        source_id: entry.id.clone(),
        path: path.clone(),
        file_name,
        size_bytes: None,
        ecosystem: None,
        version: None,
        sha256: None,
        validation_error: None,
        health: None,
    };
    let Some(contract) = mame_replacement_contract(entry) else {
        candidate.validation_error = Some("This source is not a replaceable MAME DAT.".into());
        return candidate;
    };
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".part"))
    {
        candidate.validation_error = Some("This file is incomplete.".into());
        return candidate;
    }
    let before = match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            candidate.validation_error = Some("This is not a regular file.".into());
            return candidate;
        }
        Err(_) => {
            candidate.validation_error = Some("This file cannot be read.".into());
            return candidate;
        }
    };
    candidate.size_bytes = Some(before.len());
    if before.len() == 0 {
        candidate.validation_error = Some("This file is incomplete.".into());
        return candidate;
    }

    let (sha256, prefix) = match sha256_and_prefix(&path) {
        Ok(evidence) => evidence,
        Err(_) => {
            candidate.validation_error = Some("This file cannot be read.".into());
            return candidate;
        }
    };
    candidate.sha256 = Some(sha256.clone());
    let prefix_text = String::from_utf8_lossy(&prefix);
    let prefix_lower = prefix_text.to_ascii_lowercase();
    if prefix_lower.contains("<html") || prefix_lower.contains("<!doctype html") {
        candidate.validation_error = Some("This is an HTML page, not a MAME DAT.".into());
        return candidate;
    }

    let mut probe = entry.clone();
    probe.path = path.clone();
    probe.health = DatSourceHealth::default();
    let (report, _) = validate_dat_source(&probe, limits);
    let parsed = report.files.first().and_then(|file| match &file.outcome {
        DatFileOutcome::Parsed {
            ecosystem, version, ..
        } => Some((*ecosystem, version.clone())),
        DatFileOutcome::Failed { .. } => None,
    });
    if let Some((ecosystem, parser_version)) = parsed {
        candidate.ecosystem = Some(ecosystem);
        candidate.version = parser_version.filter(|version| {
            let version = version.trim();
            !version.is_empty() && !version.eq_ignore_ascii_case("-not specified-")
        });
    }
    if candidate.version.is_none()
        && let Some(expected) = contract.expected_version.as_deref()
        && prefix_lower.contains(&format!("mame arcade {}", expected.to_ascii_lowercase()))
    {
        candidate.version = Some(expected.to_string());
    }

    let document_truncated = report.files.iter().any(|file| match &file.outcome {
        DatFileOutcome::Parsed { diagnostics, .. } => diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "document_truncated"),
        DatFileOutcome::Failed { .. } => false,
    });
    if document_truncated {
        candidate.validation_error = Some("This file is incomplete.".to_string());
        return candidate;
    }

    if !matches!(
        report.state,
        DatHealthState::Valid | DatHealthState::ValidWithWarnings
    ) {
        candidate.validation_error = Some(
            if report
                .files
                .iter()
                .any(|file| matches!(file.outcome, DatFileOutcome::Failed { .. }))
            {
                "This file is incomplete or malformed.".to_string()
            } else {
                format!("This file cannot be used: {}", report.summary)
            },
        );
        return candidate;
    }
    if candidate.ecosystem != Some(DatEcosystem::MAMEArcade) {
        candidate.validation_error = Some("This is not a MAME DAT.".into());
        return candidate;
    }
    if let Some(expected) = contract.expected_version.as_deref()
        && candidate.version.as_deref() != Some(expected)
    {
        candidate.validation_error = Some(format!("This DAT does not match MAME {expected}."));
        return candidate;
    }
    if let Some(expected) = contract.expected_sha256.as_deref()
        && sha256 != expected
    {
        candidate.validation_error = Some("This file does not match the expected checksum.".into());
        return candidate;
    }
    let after = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => {
            candidate.validation_error = Some("This file changed while it was checked.".into());
            return candidate;
        }
    };
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        candidate.validation_error = Some("This file changed while it was checked.".into());
        return candidate;
    }

    let mut health = report.to_health(&path, DatSourceKind::File);
    health.arcade_catalogue_revisions =
        vec![archivefs_core::dat::sources::ArcadeCatalogueRevision {
            ecosystem: DatEcosystem::MAMEArcade,
            version: candidate.version.clone(),
        }];
    candidate.health = Some(health);
    candidate
}

fn sha256_and_prefix(path: &Path) -> std::io::Result<(String, Vec<u8>)> {
    const PREFIX_LIMIT: usize = 64 * 1024;
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut prefix = Vec::with_capacity(PREFIX_LIMIT);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        if prefix.len() < PREFIX_LIMIT {
            let keep = (PREFIX_LIMIT - prefix.len()).min(read);
            prefix.extend_from_slice(&buffer[..keep]);
        }
    }
    let sha256 = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((sha256, prefix))
}

impl DatSourceRowView {
    /// A list games are checked against, as it was last checked. What that
    /// check noted about it does not stop it; see [`noted_in_plain_words`].
    pub(crate) fn in_use_as_checked(&self) -> bool {
        matches!(
            self.health_state,
            DatHealthState::Valid | DatHealthState::ValidWithWarnings
        ) && !self.health_stale
            && !self.incomplete_load
            && !self.use_unsaved
            && self.catalogue_use == CatalogueUse::InUse
    }

    /// Its last check passed, but no system's games are checked against it.
    pub(crate) fn readable_but_unused(&self) -> bool {
        matches!(
            self.health_state,
            DatHealthState::Valid | DatHealthState::ValidWithWarnings
        ) && !self.health_stale
            && matches!(
                self.catalogue_use,
                CatalogueUse::NoSystem | CatalogueUse::Refused { .. } | CatalogueUse::NoChecksums
            )
    }

    /// The line describing an incomplete catalogue load, or `None` when the
    /// load was complete.
    ///
    /// "512 of 2,024 DAT files read" is shown only when both numbers are
    /// genuinely known; otherwise the safety limit is named without inventing
    /// a total.
    pub(crate) fn incomplete_load_line(&self) -> Option<String> {
        if !self.incomplete_load {
            return None;
        }
        match (self.dat_files_read, self.dat_files_total) {
            (Some(read), Some(total)) => Some(format!("{read} of {total} DAT files read")),
            _ => Some("Processing stopped at the configured safety limit".to_string()),
        }
    }

    /// The groups of one severity, in deterministic order.
    pub(crate) fn groups_of(&self, severity: DiagnosticSeverity) -> Vec<&DiagnosticGroupView> {
        self.groups
            .iter()
            .filter(|group| group.severity == severity)
            .collect()
    }

    /// How many distinct diagnostic types (groups) have this severity.
    pub(crate) fn diagnostic_types(&self, severity: DiagnosticSeverity) -> usize {
        self.groups_of(severity).len()
    }

    /// How many total occurrences of this severity were found.
    pub(crate) fn diagnostic_occurrences(&self, severity: DiagnosticSeverity) -> usize {
        self.groups_of(severity)
            .iter()
            .map(|group| group.occurrence_count)
            .sum()
    }
}

/// The policy fields of one scope, borrowed for editing.
///
/// This is what lets a policy edit act on "global or this platform's
/// override" through one code path; the field shapes of
/// [`DatPolicyConfig`] and its per-platform override differ, but the four
/// editable fields are the same.
struct PolicyTargets<'a> {
    region: &'a mut Option<Vec<String>>,
    language: &'a mut Option<Vec<String>>,
    revision: &'a mut Option<String>,
    clone: &'a mut Option<String>,
    content: &'a mut Option<String>,
}

impl<'a> PolicyTargets<'a> {
    fn new(
        region: &'a mut Option<Vec<String>>,
        language: &'a mut Option<Vec<String>>,
        revision: &'a mut Option<String>,
        clone: &'a mut Option<String>,
        content: &'a mut Option<String>,
    ) -> Self {
        Self {
            region,
            language,
            revision,
            clone,
            content,
        }
    }

    /// The region list, creating it when absent.
    fn region_list(&mut self) -> &mut Vec<String> {
        self.region.get_or_insert_with(Vec::new)
    }

    /// The language list, creating it when absent.
    fn language_list(&mut self) -> &mut Vec<String> {
        self.language.get_or_insert_with(Vec::new)
    }

    /// Turns a list that has become empty back into "absent".
    ///
    /// Removing the last preference should mean "no preference, inherit the
    /// parent scope" - the `None` state - not "this scope explicitly prefers
    /// nothing", which is a distinction only a hand-edited file needs.
    fn normalise_empty_lists(&mut self) {
        if self.region.as_ref().is_some_and(Vec::is_empty) {
            *self.region = None;
        }
        if self.language.as_ref().is_some_and(Vec::is_empty) {
            *self.language = None;
        }
    }
}

/// Moves `list[index]` to `index + delta` (`-1` up, `+1` down), refusing to
/// move out of range. This is a *move*, not a swap: an entry moved up two
/// places passes over both neighbours rather than exchanging places with the
/// first one.
fn move_index(list: &mut Vec<String>, index: usize, delta: i32) {
    let target = match index.checked_add_signed(delta as isize) {
        Some(target) if target < list.len() => target,
        _ => return,
    };
    if target == index {
        return;
    }
    let value = list.remove(index);
    list.insert(target, value);
}

/// One DAT file inside a source, as the Inspect panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InspectFileView {
    pub(crate) file_name: String,
    pub(crate) status: &'static str,
    /// The format and counts, or the parser's error.
    pub(crate) detail: String,
    pub(crate) errors: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) notes: Vec<String>,
}

/// How many occurrence rows a diagnostic group will show before truncating.
/// The drill-down is bounded so a folder of hundreds of affected files cannot
/// produce an unbounded list.
pub(crate) const MAX_DIAGNOSTIC_OCCURRENCES_SHOWN: usize = 50;

/// One occurrence of a diagnostic, with the safe DAT filename and the location
/// the parser recorded (when it records one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiagnosticOccurrenceView {
    /// The DAT file's name only - never an absolute path.
    pub(crate) file_name: String,
    pub(crate) line: Option<usize>,
    pub(crate) column: Option<usize>,
}

/// Repeated diagnostics from a validation run, grouped into one row per
/// distinct (severity, code, message) so 512 identical DOCTYPE notes render as
/// one group with an occurrence count instead of 512 lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiagnosticGroupView {
    pub(crate) severity: DiagnosticSeverity,
    /// The stable parser code, e.g. "trusted_dtd_unavailable".
    pub(crate) code: &'static str,
    /// The diagnostic message, verbatim, deduplicated by the group key.
    pub(crate) message: String,
    /// Total occurrences across every DAT file in the source.
    pub(crate) occurrence_count: usize,
    /// Distinct DAT files that produced at least one occurrence.
    pub(crate) affected_file_count: usize,
    /// A bounded, deterministic list of occurrences (safe filename + location).
    pub(crate) occurrences: Vec<DiagnosticOccurrenceView>,
    /// More occurrences exist than are listed in `occurrences`.
    pub(crate) occurrences_truncated: bool,
    /// A stable id for the disclosure toggle.
    pub(crate) id: String,
}

/// What the last validation run found, in detail.
///
/// Present only after a source has actually been validated this session: the
/// persisted health carries a summary, but the per-file breakdown is not
/// written to the registry, because it can be several hundred lines and is
/// reproducible in a second by checking again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InspectView {
    pub(crate) files: Vec<InspectFileView>,
    /// Catalogue identities claimed by more than one file in a folder source.
    pub(crate) duplicate_identities: Vec<String>,
    /// Files in a folder source that were looked at and not taken, with why.
    pub(crate) skipped: Vec<String>,
    pub(crate) truncated: bool,
}

/// A setting kept but not understood, shown read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnresolvedDatRowView {
    pub(crate) explanation: String,
}

/// What a running job is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningJobView {
    pub(crate) source_id: String,
    pub(crate) what: &'static str,
    pub(crate) detail: String,
    pub(crate) cancellable: bool,
    /// True from the moment Cancel is pressed until the worker confirms it is
    /// gone. The card reads "Stopping…" while this is set, and the job stays
    /// busy until then - a stale progress line cannot restore an active look.
    pub(crate) cancellation_requested: bool,
    /// Structured audit progress, when the running job is an audit.
    pub(crate) progress: Option<AuditProgressView>,
    /// The source's assigned platform, shown only when it is authoritative
    /// (assigned and recognised by this build). Never guessed from the path.
    pub(crate) platform_display: Option<String>,
}

/// Coarse, privacy-safe state exported to GUI v2's shared Activity surface.
/// The DAT page remains the owner of execution and detailed progress; this is
/// deliberately only enough for navigation-independent lifecycle reporting.
#[derive(Debug, Clone)]
pub(crate) struct DatBackgroundActivity {
    pub(crate) title: &'static str,
    pub(crate) detail: String,
    /// Raised to stop it, where stopping is safe.
    pub(crate) cancel: Option<Arc<AtomicBool>>,
}

impl RunningJobView {
    /// The heading: "Auditing 'collection'" normally, "Stopping 'collection'…"
    /// the moment Cancel has been pressed. An empty `source_id` (only ever
    /// `ValidateAll`, which has no single source to name) omits the quoted
    /// subject entirely rather than rendering empty quotes.
    pub(crate) fn heading(&self) -> String {
        let verb = if self.cancellation_requested {
            "Stopping"
        } else {
            self.what
        };
        if self.source_id.is_empty() {
            verb.to_string()
        } else {
            format!("{verb} '{}'", self.source_id)
        }
    }
}

/// The ETA, in the only three states a running card can honestly show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EtaView {
    /// No estimate is possible yet - no samples, no total, or nothing left to
    /// estimate. Draw nothing.
    None,
    /// The run is progressing but has not gone far or long enough to trust a
    /// number. Draw "Estimating time remaining…".
    Estimating,
    /// A concrete estimate, in whole seconds remaining.
    About { seconds_remaining: u64 },
}

/// Structured progress for a running audit, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditProgressView {
    pub(crate) phase: &'static str,
    pub(crate) files_checked: u64,
    pub(crate) total_files: Option<u64>,
    /// The current folder or file, shortened for display. The full private
    /// path is never turned into a display string.
    pub(crate) current_path: Option<String>,
    pub(crate) elapsed_seconds: u64,
    pub(crate) percent: Option<u8>,
    pub(crate) eta: EtaView,
}

impl AuditProgressView {
    /// The position: "42 of 100" when the total is known, "42 files so far"
    /// when it is not. Never invents a count the run has not produced.
    pub(crate) fn position(&self) -> String {
        match self.total_files {
            Some(total) => format!("{} of {total}", self.files_checked),
            None => format!("{} files so far", self.files_checked),
        }
    }

    /// One line describing where the run is and how long it has taken.
    pub(crate) fn line(&self) -> String {
        let percentage = self
            .percent
            .map(|percent| format!(" ({percent}%)"))
            .unwrap_or_default();
        format!(
            "{} · {}{percentage} · {} elapsed",
            self.phase,
            self.position(),
            format_elapsed(self.elapsed_seconds)
        )
    }

    /// The ETA line, or `None` when nothing should be drawn.
    pub(crate) fn eta_line(&self) -> Option<String> {
        match &self.eta {
            EtaView::None => None,
            EtaView::Estimating => Some("Estimating time remaining…".to_string()),
            EtaView::About { seconds_remaining } => Some(format_eta_remaining(*seconds_remaining)),
        }
    }
}

/// Everything the page draws.
/// The pack in use as its store has it. What `before` says of the same pack is
/// kept: a pack never changes under its digest.
fn read_managed_view(
    store: Result<TosecManagedSnapshotStore, String>,
    config_path: &Path,
    before: TosecManagedLifecycleView,
) -> TosecManagedLifecycleView {
    let mut view = TosecManagedLifecycleView {
        last_use: archivefs_core::dat::tosec_release_pack::last_pack_use(config_path),
        ..TosecManagedLifecycleView::empty()
    };
    let read = |view: &mut TosecManagedLifecycleView| -> Result<(), String> {
        let store = store?;
        let failed = |error: archivefs_core::ArchiveFsError| {
            format!("TOSEC managed snapshot state could not be read: {error}")
        };
        let record = store.active_record().map_err(failed)?;
        let history = store.store().history_snapshots().map_err(failed)?;
        view.history_sha256 = history.into_iter().map(|one| one.sha256).collect();
        let Some(record) = record else {
            return Ok(());
        };
        view.active_since = Some(record.retrieved_at_unix_seconds);
        if before.error.is_none() && before.active_sha256.as_ref() == Some(&record.sha256) {
            view.active_release = before.active_release;
            view.active_pack_id = before.active_pack_id;
            view.active_files = before.active_files;
            view.active_dat_count = before.active_dat_count;
            view.active_source_path = before.active_source_path;
        } else if let Some(snapshot) = store.active_snapshot().map_err(failed)? {
            view.active_files = Arc::new(
                snapshot
                    .dats
                    .iter()
                    .filter_map(|(dat, _)| dat.relative_path.file_name())
                    .map(|name| name.to_os_string())
                    .collect(),
            );
            view.active_dat_count = snapshot.dats.len();
            view.active_release = snapshot.release_version;
            view.active_pack_id = Some(snapshot.pack_id);
            view.active_source_path = Some(snapshot.source_path);
        }
        view.active_sha256 = Some(record.sha256);
        Ok(())
    };
    if let Err(error) = read(&mut view) {
        view = TosecManagedLifecycleView {
            last_use: view.last_use,
            error: Some(error),
            ..TosecManagedLifecycleView::empty()
        };
    }
    view
}

/// A background check of new catalogues, and the systems set from it.
struct CatalogueCheck {
    finished: std::sync::mpsc::Receiver<(
        archivefs_core::dat::sources::auto_validate::AutoValidation,
        pack_autodetect::Reconciled,
    )>,
    /// How many were read, of how many.
    numbers: Arc<(AtomicUsize, AtomicUsize)>,
    cancel: Arc<AtomicBool>,
    attempt: u8,
    /// Another check was asked for while this one ran; whether this one had
    /// been cancelled by then.
    again: Option<bool>,
}

impl CatalogueCheck {
    fn numbers(&self) -> (usize, usize) {
        let (done, total) = &*self.numbers;
        (done.load(Ordering::Relaxed), total.load(Ordering::Relaxed))
    }
}

/// The recognition summary shown to a person.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RecognitionView {
    pub(crate) rows: Vec<archivefs_core::dat::sources::recognition::RecognitionRow>,
    pub(crate) safe: Vec<archivefs_core::dat::sources::recognition::SafeMatch>,
    /// The latest apply Undo can still reverse, from the saved receipts.
    pub(crate) undo: Option<archivefs_core::dat::sources::recognition::UndoableApply>,
    pub(crate) message: Option<Result<String, String>>,
    /// Counts the finished "check every catalogue" runs. The panel opens the
    /// safe-match preview once per new value, so a check leads straight to
    /// what it found instead of leaving a second hidden step.
    pub(crate) checks_finished: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DatSourcesPageView {
    pub(crate) platform_corrections: Option<platform_corrections_panel::PlatformCorrectionsView>,
    pub(crate) rows: Vec<DatSourceRowView>,
    pub(crate) update_health: Vec<update_health::HealthRow>,
    /// Plain-English result per catalogue from the last Update All / Retry.
    pub(crate) update_all_report: Vec<update_all::ReportLine>,
    pub(crate) update_all_running: bool,
    pub(crate) catalogue_coverage: Vec<update_all::CoverageRow>,
    pub(crate) coverage_loading: bool,
    /// Every system as Identify Games counts it.
    pub(crate) system_tallies:
        Option<std::sync::Arc<std::collections::BTreeMap<String, crate::gui_v2::Tally>>>,
    pub(crate) coverage_unreadable: bool,
    pub(crate) pack_notice: Option<String>,
    /// What each folder or ZIP of lists brought.
    pub(crate) lists_import: Vec<std::sync::Arc<import_lists::ListsImport>>,
    pub(crate) unfinished_imports:
        Vec<archivefs_core::dat::tosec_release_pack::attempts::ImportAttempt>,
    /// A replace-in-place update can be undone in one step.
    pub(crate) pack_undo_available: bool,
    pub(crate) recommended_preview: bool,
    /// Separately configured, app-managed DATs. These are never inferred from
    /// a local source's name, origin, or path.
    pub(crate) managed_rows: Vec<ManagedDatSourceRowView>,
    /// Fixed Redump BIOS datasets are separate from ordinary game/disc DATs
    /// even though both use the same typed managed-DAT updater.
    pub(crate) redump_bios_rows: Vec<ManagedDatSourceRowView>,
    /// The deliberately closed set of ordinary Redump game/disc datasets.
    /// Unconfigured systems remain visible so configuration is explicit.
    pub(crate) redump_game_rows: Vec<ManagedDatSourceRowView>,
    pub(crate) fbneo_rows: Vec<ManagedDatSourceRowView>,
    pub(crate) managed_load_error: Option<String>,
    pub(crate) managed_action_error: Option<String>,
    pub(crate) tosec_packs: Vec<TosecPackView>,
    pub(crate) tosec_load_error: Option<String>,
    pub(crate) tosec_action_error: Option<String>,
    pub(crate) tosec_last_apply: Option<TosecApplyView>,
    pub(crate) tosec_managed: TosecManagedLifecycleView,
    pub(crate) no_intro_selected_pack: Option<(String, u64)>,
    /// Why the pack just read is not used without asking.
    pub(crate) no_intro_question: Option<String>,
    /// The pack in use has just replaced another one.
    pub(crate) no_intro_replaced: bool,
    pub(crate) no_intro_staged: Option<NoIntroPackInspection>,
    pub(crate) no_intro_staged_comparison: Option<NoIntroPackComparison>,
    pub(crate) no_intro_delta: Option<NoIntroPackDelta>,
    pub(crate) no_intro_installed: Option<NoIntroPackInspection>,
    /// Read-only managed No-Intro lifecycle report. This is loaded once when
    /// the page state opens; rendering never walks DATs or reconstructs it.
    /// The No-Intro catalogues in the list, however they came in; `None`
    /// until they are counted.
    pub(crate) no_intro_in_use: Option<archivefs_core::dat::catalogue_overview::ProviderInUse>,
    pub(crate) no_intro_status:
        Option<Arc<archivefs_core::identity_source::no_intro::ManagedNoIntroStatusReport>>,
    pub(crate) no_intro_status_error: Option<String>,
    /// The pack is still being read: whether one is installed is not known.
    pub(crate) no_intro_checking: bool,
    pub(crate) no_intro_action_error: Option<String>,
    pub(crate) no_intro_import_status: Option<NoIntroPackImportStatus>,
    pub(crate) unresolved: Vec<UnresolvedDatRowView>,
    /// Problems found while reading the file that this build could not act on
    /// (an unusable ID, a second entry claiming one ID).
    pub(crate) load_problems: Vec<String>,
    pub(crate) dirty: bool,
    pub(crate) config_path: PathBuf,
    pub(crate) save_state: DatSaveState,
    /// The catalogue imported by hand last in this session.
    pub(crate) last_import: Option<String>,
    pub(crate) added_lists: Vec<String>,
    /// What the last saved change took out of use and can be put back.
    pub(crate) put_back: Vec<String>,
    /// Outcome of the last explicit platform assignment (`Ok` = saved).
    pub(crate) platform_assignment: Option<Result<String, String>>,
    pub(crate) suggested: suggested::SuggestedView,
    /// An imported TOSEC pack that is not in use.
    pub(crate) ready_pack: Option<archivefs_core::dat::workflow_status::ReadyPack>,
    /// How many of the changes that wait for Save remove a catalogue.
    pub(crate) removals_wait: usize,
    /// Which system each catalogue's header names, from its last check.
    pub(crate) recognition: RecognitionView,
    pub(crate) save_results: Vec<DatSaveResult>,
    pub(crate) load_error: Option<String>,
    /// The last add/remove attempt that was refused, with its reason.
    pub(crate) action_error: Option<String>,
    pub(crate) pending_consequences: Vec<String>,
    pub(crate) running: Option<RunningJobView>,
    /// A pack import, staging or activation on the catalogue worker.
    pub(crate) catalogue_work: Option<RunningJobView>,
    /// Any page-owned worker is running, including an explicit managed-DAT
    /// check/update which intentionally has no generic cancellation button.
    pub(crate) background_busy: bool,
    /// The final tally of the last completed (or cancelled) "Validate all"
    /// run, this session.
    pub(crate) last_validate_all_summary: Option<ValidateAllSummary>,
    /// The folders offered as audit targets: the configured library source
    /// folders, in configuration order.
    pub(crate) library_folders: Vec<PathBuf>,
    pub(crate) audit: Option<Box<AuditResultView>>,
    pub(crate) audit_error: Option<String>,
    /// Files the last audit skipped on network or archive-mounted storage.
    pub(crate) remote_offer: Option<RemoteCount>,
    pub(crate) identity_enrichment: Option<Box<archivefs_core::PlatformIdentityEnrichmentSummary>>,
    /// The DAT Matching Policy section, including the Effective Policy
    /// Summary resolved for the scope the user is inspecting.
    pub(crate) policy: DatPolicyView,
    /// The read-only rename-planning section, present when the latest audit
    /// produced a plan.
    pub(crate) rename_plan: Option<RenamePlanView>,
    /// The gated apply flow: review, confirmation, results and crash recovery.
    pub(crate) rename_apply: RenameApplyView,
    /// One row per configured DAT source for the "Collection coverage"
    /// section. `load` is `NotOpened` until the user expands that source.
    pub(crate) coverage_sources: Vec<SourceCoverageEntry>,
    /// Expected authoritative ecosystems joined to already-known local state.
    /// This is presentation-only; it never performs discovery or activation.
    pub(crate) authority_rows: Vec<AuthorityProjectionRow>,
    /// Cached RomM aggregates supplied by app state. Verify must not walk the
    /// provider catalogue while the page is repainting.
    pub(crate) romm_summary: Option<crate::romm_source::VerifyRommSummary>,
}

impl DatSourcesPageView {
    /// Whether the page has nothing registered yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// One explicitly configured, typed managed MAME software-list source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedDatSourceRowView {
    pub(crate) source_id: ManagedDatSourceId,
    pub(crate) provider: ManagedDatProvider,
    pub(crate) source_label: String,
    pub(crate) authoritative_name: String,
    pub(crate) configured: bool,
    pub(crate) update_policy: ManagedDatUpdatePolicy,
    pub(crate) installed: bool,
    pub(crate) current_revision: Option<String>,
    pub(crate) last_checked: Option<String>,
    /// The last check or download, whichever is later.
    pub(crate) last_checked_unix: Option<u64>,
    /// The previous locally retained snapshot's own revision label, as it
    /// stood while that snapshot was current - `None` when there is no
    /// previous snapshot, or one exists but predates this field (an older
    /// managed state on disk never had its demoted revision recorded).
    pub(crate) previous_revision: Option<String>,
    /// When the previous snapshot was originally acquired, formatted the
    /// same way `last_checked` is.
    pub(crate) previous_retrieved: Option<String>,
    /// Whether [`DatSourcesPageAction::RollbackManagedDat`] can actually do
    /// anything right now: a previous snapshot is recorded at all. The core
    /// rollback call still independently re-checks both objects exist on
    /// disk before touching anything - this only decides whether the
    /// control is offered.
    pub(crate) rollback_available: bool,
    pub(crate) status: ManagedDatStatusView,
    pub(crate) update_enabled: bool,
    pub(crate) busy: bool,
    pub(crate) technical: ManagedDatTechnicalView,
}

/// A bounded, read-only projection of one persisted TOSEC release pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecPackView {
    pub(crate) pack_id: String,
    pub(crate) root_path: PathBuf,
    pub(crate) availability: PackAvailability,
    pub(crate) imported_at: String,
    pub(crate) dat_count: usize,
    pub(crate) selected_dat_count: usize,
    pub(crate) groups: Arc<Vec<TosecSelectionGroupView>>,
    /// What the last re-read of the folder changed, in plain words.
    pub(crate) news: Vec<String>,
    /// Ticked catalogues the pack does not have now, by name.
    pub(crate) gone: Vec<String>,
    pub(crate) deferred_count: usize,
}

/// A pack that an import has just saved.
struct RegisteredPack {
    pack_id: String,
    /// Groups the user already chose about in the release it updates.
    decided: BTreeSet<TosecSelectionKey>,
    /// What the update changed, when it is one.
    update_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecSelectionGroupView {
    pub(crate) key: TosecSelectionKey,
    pub(crate) dat_count: usize,
    pub(crate) selected: bool,
    /// When only some of the group's catalogues are on: the ones that are off.
    pub(crate) left_off: Vec<String>,
    pub(crate) deferred_count: usize,
    pub(crate) raw_categories: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecApplyView {
    pub(crate) pack_id: String,
    pub(crate) registered: usize,
    pub(crate) already_registered: usize,
    pub(crate) removed: usize,
    pub(crate) deferred: usize,
    pub(crate) conflicts: usize,
    pub(crate) failed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecManagedLifecycleView {
    pub(crate) active_sha256: Option<String>,
    pub(crate) active_release: Option<String>,
    pub(crate) active_since: Option<u64>,
    pub(crate) active_dat_count: usize,
    pub(crate) active_source_path: Option<PathBuf>,
    active_pack_id: Option<String>,
    /// The file names of the catalogues in it.
    active_files: Arc<BTreeSet<std::ffi::OsString>>,
    /// The pack taken into use last, and how that ended.
    last_use: Option<(String, archivefs_core::dat::tosec_release_pack::PackUse)>,
    pub(crate) staged_preview: Option<TosecManagedPreviewView>,
    pub(crate) history_sha256: Vec<String>,
    /// It is being read again: what is said here can be out of date.
    pub(crate) being_read: bool,
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecManagedPreviewView {
    pub(crate) release_identifier: String,
    pub(crate) release_version: Option<String>,
    pub(crate) dat_count: usize,
    pub(crate) selected_group_count: usize,
    pub(crate) total_snapshot_bytes: u64,
    pub(crate) differs_from_active: bool,
    pub(crate) revision_comparison: TosecRevisionComparison,
    /// Ticked catalogues left out because they are not usable DATs, with why.
    pub(crate) unusable: String,
    /// Ticked catalogues recognised only by the release they came with.
    pub(crate) by_release: Vec<PathBuf>,
}

impl TosecManagedLifecycleView {
    fn empty() -> Self {
        Self {
            active_sha256: None,
            active_release: None,
            active_since: None,
            active_dat_count: 0,
            active_pack_id: None,
            active_files: Arc::default(),
            last_use: None,
            active_source_path: None,
            staged_preview: None,
            history_sha256: Vec::new(),
            being_read: false,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedDatTechnicalView {
    pub(crate) sha256: Option<String>,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    pub(crate) current_path: Option<String>,
    pub(crate) previous_snapshot: Option<String>,
    pub(crate) previous_path: Option<String>,
}

/// The human-facing result of an explicit managed-DAT operation. It is kept
/// separate from the persisted state: no status text is updater authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManagedDatStatusView {
    /// No automatic download exists for this catalogue; it is added by hand.
    ManualOnly,
    NotInstalled,
    Idle,
    Checking,
    UpdateAvailable {
        upstream_revision: String,
    },
    UpToDate,
    Updating,
    Updated,
    /// A local rollback to the previous snapshot just completed - distinct
    /// from `Updated` since no network activity produced it.
    RolledBack,
    Offline,
    RateLimited {
        retry_after_seconds: Option<u64>,
    },
    Disabled,
    Failed {
        detail: String,
    },
}

fn managed_row_freshness(
    row: &ManagedDatSourceRowView,
) -> archivefs_core::identity_source::freshness::DatFreshnessState {
    use archivefs_core::identity_source::freshness::DatFreshnessState;
    match (&row.status, row.installed) {
        (ManagedDatStatusView::UpToDate, true) => DatFreshnessState::Current,
        (ManagedDatStatusView::UpdateAvailable { .. }, true) => DatFreshnessState::UpdateAvailable,
        (ManagedDatStatusView::Failed { .. }, true) => DatFreshnessState::CheckFailed,
        (_, true) => DatFreshnessState::Unknown,
        _ => DatFreshnessState::NeverChecked,
    }
}

/// "13:22" as the Undo button names the minute of a press (for tests of the window).
#[cfg(test)]
pub(crate) fn suggested_clock_time(unix: u64) -> String {
    suggested::clock_time(unix)
}

fn now_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn managed_dat_status_from_outcome(outcome: ManagedDatUpdateOutcome) -> ManagedDatStatusView {
    match outcome {
        ManagedDatUpdateOutcome::Disabled => ManagedDatStatusView::Disabled,
        ManagedDatUpdateOutcome::UpToDate { .. } => ManagedDatStatusView::UpToDate,
        ManagedDatUpdateOutcome::UpdateAvailable { upstream_revision } => {
            ManagedDatStatusView::UpdateAvailable { upstream_revision }
        }
        ManagedDatUpdateOutcome::Updated { .. } => ManagedDatStatusView::Updated,
        ManagedDatUpdateOutcome::Offline => ManagedDatStatusView::Offline,
        ManagedDatUpdateOutcome::RateLimited {
            retry_after_seconds,
        } => ManagedDatStatusView::RateLimited {
            retry_after_seconds,
        },
        // Not a failure: this catalogue simply has no automatic download.
        ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
            ..
        } => ManagedDatStatusView::ManualOnly,
        ManagedDatUpdateOutcome::Failed { kind, detail } => ManagedDatStatusView::Failed {
            detail: managed_dat_failure_message(kind, &detail),
        },
    }
}

fn results_stale_for(database_path: &std::path::Path, source_ids: &[String]) -> Result<(), String> {
    let mut database =
        archivefs_core::Database::open_or_create(database_path).map_err(|e| e.to_string())?;
    for source_id in source_ids {
        database
            .mark_library_dat_identities_stale_for_source(source_id)
            .and_then(|_| database.mark_dat_set_results_stale_for_source(source_id))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The results of lists just saved, in one step of a worker: what still holds
/// is carried over to them, and only the rest is marked for another check.
fn carry_over_then_mark(
    database_path: &std::path::Path,
    lists: &DatSourceRegistry,
    managed_config: &std::path::Path,
    managed_root: &std::path::Path,
    source_ids: &[String],
    taken_back: &std::collections::BTreeSet<String>,
) -> Result<(), String> {
    use archivefs_core::dat::reaudit;
    let managed = load_managed_dat_sources_from(managed_config).map_err(|e| e.to_string())?;
    let configured = archivefs_core::dat::configured_catalogues::configured_catalogues(
        archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
            local_registry: lists,
            managed_sources: &managed,
            managed_root,
            limits: DatLimits::default(),
        },
    );
    let systems = reaudit::systems_of_lists(lists);
    let (there, gone): (Vec<String>, Vec<String>) = source_ids
        .iter()
        .cloned()
        .partition(|id| lists.get(id).is_some());
    let mut tries = 0;
    loop {
        tries += 1;
        match reaudit::carry_over_then_mark(
            database_path,
            &configured,
            &systems,
            &there,
            &gone,
            taken_back,
        ) {
            Ok(report) => {
                log::info!("saved results with the lists just saved: {}", report.line());
                return Ok(());
            }
            Err(error) if tries < 3 => {
                log::info!("saved results were not carried over yet ({error}); asking again");
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            Err(error) => return Err(error),
        }
    }
}

fn source_requires_dat_identity_stale_mark(
    before: &DatSourceEntry,
    after: &DatSourceEntry,
) -> bool {
    before.path != after.path
        || before.kind != after.kind
        || before.health.observed_size_bytes != after.health.observed_size_bytes
        || before.health.observed_modified_unix_seconds
            != after.health.observed_modified_unix_seconds
        // A legacy record has no sub-second part; gaining one on re-validation
        // is not a change of the file.
        || matches!(
            (
                before.health.observed_modified_subsec_nanos,
                after.health.observed_modified_subsec_nanos
            ),
            (Some(before), Some(after)) if before != after
        )
        || before.health.arcade_catalogue_revisions != after.health.arcade_catalogue_revisions
}

/// The switched-on catalogues and the system each is for: what decides which
/// lists identification consults.
fn catalogues_in_use(registry: &DatSourceRegistry) -> Vec<(&str, &Path, Option<&str>)> {
    let mut lists: Vec<_> = registry
        .entries()
        .iter()
        .filter(|entry| entry.enabled)
        .map(|entry| {
            (
                entry.id.as_str(),
                entry.path.as_path(),
                entry.platform.as_deref(),
            )
        })
        .collect();
    lists.sort_unstable();
    lists
}

/// Whether a completed managed-DAT-update job result should stale-mark that
/// source's prior audit results, and what to mark them with.
///
/// `Some((dat_source_id, upstream_revision))` only for a genuinely
/// successful, newly-published update (`Ok(ManagedDatUpdateOutcome::Updated
/// { .. })`) - `update_managed_dat` only ever reaches that variant after
/// the new snapshot passed every validation and was atomically published
/// (see `publish_validated_snapshot`), never on a failed download, a
/// validation failure, an offline/disabled/rate-limited/already-current
/// check, or a transport/build error. `dat_source_id` is the exact string a
/// managed catalogue's audit results are persisted under (see
/// [`archivefs_core::dat::catalogue_selection::managed_dat_audit_source_id`]),
/// never `ManagedDatSourceId`'s own `Display`.
/// Marks the saved identity and set-audit results checked against
/// `source_id` stale unless they were checked against `current_revision`:
/// what a person's own Update does after a catalogue changes.
fn mark_dat_source_stale(
    database_path: &std::path::Path,
    source_id: &str,
    current_revision: Option<&str>,
) -> archivefs_core::Result<()> {
    let mut database = archivefs_core::Database::open_or_create(database_path)?;
    database.mark_library_dat_identity_stale_for_source_revision(source_id, current_revision)?;
    database.mark_dat_set_results_stale(source_id, current_revision)?;
    Ok(())
}

/// After an update of managed source `source_id` (manual or automatic):
/// when it installed a new revision, the results saved against the old one
/// are marked stale, exactly as the DAT page does.
pub(crate) fn mark_stale_after_managed_update(
    database_path: &std::path::Path,
    source_id: &ManagedDatSourceId,
    result: &archivefs_core::Result<ManagedDatUpdateOutcome>,
) -> archivefs_core::Result<()> {
    match managed_update_stale_mark_target(source_id, result) {
        Some((dat_source_id, revision)) => {
            mark_dat_source_stale(database_path, &dat_source_id, Some(&revision))
        }
        None => Ok(()),
    }
}

fn managed_update_stale_mark_target(
    source_id: &ManagedDatSourceId,
    result: &archivefs_core::Result<ManagedDatUpdateOutcome>,
) -> Option<(String, String)> {
    let Ok(ManagedDatUpdateOutcome::Updated {
        upstream_revision, ..
    }) = result
    else {
        return None;
    };
    Some((
        archivefs_core::dat::catalogue_selection::managed_dat_audit_source_id(source_id),
        upstream_revision.clone(),
    ))
}

fn managed_dat_failure_message(kind: ManagedDatUpdateFailureKind, detail: &str) -> String {
    let message = match kind {
        ManagedDatUpdateFailureKind::Forbidden | ManagedDatUpdateFailureKind::NotFound => {
            "This catalogue's download is unavailable right now; your current copy was kept. Press Retry later, or download it from the provider's site and use Import"
        }
        ManagedDatUpdateFailureKind::Parser
        | ManagedDatUpdateFailureKind::WrongEcosystem
        | ManagedDatUpdateFailureKind::WrongAuthoritativeName
        | ManagedDatUpdateFailureKind::EmptyCatalogue
        | ManagedDatUpdateFailureKind::DownloadTooLarge
        | ManagedDatUpdateFailureKind::EmptyDownload
        | ManagedDatUpdateFailureKind::TruncatedDownload => {
            "Downloaded DAT failed validation; current copy kept"
        }
        ManagedDatUpdateFailureKind::Storage => "Could not store update; current copy kept",
        ManagedDatUpdateFailureKind::Network
        | ManagedDatUpdateFailureKind::Timeout
        | ManagedDatUpdateFailureKind::Tls => "Update check failed; existing DAT remains available",
        ManagedDatUpdateFailureKind::HttpStatus | ManagedDatUpdateFailureKind::InvalidResponse => {
            "Could not update this catalogue; your current copy was kept. Press Retry, or download the catalogue from the provider's site and use Import"
        }
        ManagedDatUpdateFailureKind::UnsupportedAcquisition => {
            "Remote acquisition is not verified; use a local DAT import"
        }
    };
    if detail.is_empty() {
        message.to_string()
    } else {
        format!("{message}: {detail}")
    }
}

// ---------------------------------------------------------------------------
// Rename planning view model
// ---------------------------------------------------------------------------

/// How the plan rows are filtered for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RenamePlanFilter {
    #[default]
    All,
    Suggested,
    AlreadyCanonical,
    Ambiguous,
    Conflicts,
    Unsupported,
    Blocked,
}

impl RenamePlanFilter {
    pub(crate) const ALL: [RenamePlanFilter; 7] = [
        RenamePlanFilter::All,
        RenamePlanFilter::Suggested,
        RenamePlanFilter::AlreadyCanonical,
        RenamePlanFilter::Ambiguous,
        RenamePlanFilter::Conflicts,
        RenamePlanFilter::Unsupported,
        RenamePlanFilter::Blocked,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Suggested => "Suggested",
            Self::AlreadyCanonical => "Already canonical",
            Self::Ambiguous => "Ambiguous",
            Self::Conflicts => "Conflicts",
            Self::Unsupported => "Unsupported",
            Self::Blocked => "Blocked",
        }
    }

    fn matches(self, row: &RenamePlanRowView) -> bool {
        match self {
            Self::All => true,
            Self::Suggested => row.state == ProposalState::Suggested,
            Self::AlreadyCanonical => row.state == ProposalState::AlreadyCanonical,
            Self::Ambiguous => row.state == ProposalState::Ambiguous,
            Self::Conflicts => row.state == ProposalState::Conflict,
            Self::Unsupported => row.state == ProposalState::Unsupported,
            Self::Blocked => matches!(
                row.state,
                ProposalState::Blocked
                    | ProposalState::ExcludedByContentPolicy
                    | ProposalState::UnclassifiedContent
            ),
        }
    }
}

/// The rename-planning section: the read-only plan derived from the latest
/// audit, with its counts and every row (the active filter lives in
/// [`DatSourcesPageUi`] and selects which rows are drawn).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenamePlanView {
    pub(crate) generation: u64,
    /// The full, unshortened folder this plan audited - used only for exact
    /// current-library comparisons (see `transaction_targets_root`), never
    /// displayed; `scan_root_short` is what the UI shows.
    pub(crate) scan_root: String,
    pub(crate) scan_root_short: String,
    pub(crate) platform_display: Option<String>,
    pub(crate) source_display_name: String,
    pub(crate) counts: archivefs_core::dat::rename_plan::RenamePlanCounts,
    pub(crate) audited_total: usize,
    pub(crate) verified_total: usize,
    pub(crate) truncated: bool,
    pub(crate) rows: Vec<RenamePlanRowView>,
    pub(crate) error: Option<String>,
}

impl RenamePlanView {
    /// Only the reason is shown: there is no plan behind it.
    fn not_produced(&self) -> bool {
        self.error.is_some() && self.scan_root.is_empty()
    }
}

fn portability_target_label(target: PortabilityTarget) -> &'static str {
    match target {
        PortabilityTarget::Linux => "Linux",
        PortabilityTarget::WindowsNtfs => "Windows / NTFS",
        PortabilityTarget::FatExfat => "FAT / exFAT",
    }
}

fn portability_target_help(target: PortabilityTarget) -> &'static str {
    match target {
        PortabilityTarget::Linux => "Native Linux naming rules.",
        PortabilityTarget::WindowsNtfs => {
            "Avoids Windows-forbidden characters, reserved names, trailing dots/spaces, and case-insensitive collisions."
        }
        PortabilityTarget::FatExfat => {
            "Portable naming suitable for FAT/exFAT-style destinations and case-insensitive filesystems."
        }
    }
}

fn portability_assessment_for_plan(
    plan: &RenamePlanView,
    target: PortabilityTarget,
) -> (usize, Vec<PortabilityAssessment>) {
    let assessments: Vec<PortabilityAssessment> = plan
        .rows
        .iter()
        .filter_map(|row| row.proposed_basename.as_deref())
        .map(|name| assess_component(name, target))
        .filter(|assessment| !assessment.is_portable())
        .collect();
    (assessments.len(), assessments)
}

/// One plan row, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenamePlanRowView {
    /// The source file's path. The row renders the basename and a shortened
    /// parent; the full path is kept only for identity and future apply work.
    pub(crate) source_path: PathBuf,
    pub(crate) current_basename: String,
    pub(crate) proposed_basename: Option<String>,
    pub(crate) platform_display: Option<String>,
    pub(crate) source_display_name: String,
    pub(crate) game_name: Option<String>,
    pub(crate) rom_name: Option<String>,
    pub(crate) verdict_label: String,
    pub(crate) content: ContentTechnicalView,
    pub(crate) state: ProposalState,
    pub(crate) object_kind_label: &'static str,
    pub(crate) explanations: Vec<String>,
    pub(crate) ambiguity_reason: Option<String>,
    pub(crate) collision_detail: Option<String>,
    pub(crate) blockers: Vec<String>,
    pub(crate) extension_preserved: bool,
    pub(crate) sanitisation_notes: Vec<String>,
    pub(crate) decision: Option<ReviewDecision>,
}

// ---------------------------------------------------------------------------
// Rename apply view model
// ---------------------------------------------------------------------------

/// The apply/recovery section of the rename-planning flow.
///
/// Everything the user sees here is derived by the core executor; the GUI only
/// renders the built transaction, records confirmations, and runs the core
/// apply/rollback functions on a worker thread. It never calls `fs::rename`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenameApplyView {
    /// The read-only review of the transaction the user is about to confirm.
    pub(crate) review: Option<ApplyReviewView>,
    /// The last apply outcome, with per-file results.
    pub(crate) outcome: Option<ApplyOutcomeView>,
    pub(crate) apply_error: Option<String>,
    /// Whether the safe-subset option is offered after an AbortAll conflict.
    pub(crate) subset_available: bool,
    pub(crate) rollback_result: Option<RollbackResultView>,
    pub(crate) rollback_error: Option<String>,
    pub(crate) resume_result: Option<ResumeResultView>,
    pub(crate) resume_error: Option<String>,
    pub(crate) apply_running: bool,
    pub(crate) rollback_running: bool,
    pub(crate) resume_running: bool,
    /// Interrupted transactions found on disk, offered for review.
    pub(crate) recovery: Vec<RecoveryTransactionView>,
    /// Why `recovery` may be incomplete: not read yet, or not readable.
    pub(crate) recovery_note: Option<&'static str>,
    /// The journal directory, shown for transparency.
    pub(crate) journal_dir: String,
    /// The error from the last failed attempt to persist a "Leave
    /// untouched" resolution, if any.
    pub(crate) recovery_resolution_error: Option<String>,
    pub(crate) recovery_archive_error: Option<String>,
    pub(crate) recovery_archive_confirm: Option<Vec<String>>,
    pub(crate) recovery_archive_outcome: Option<ArchiveRecoveryOutcome>,
}

/// The review a user must confirm before any rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyReviewView {
    /// The transaction built at review time (identity snapshots included).
    pub(crate) transaction: archivefs_core::dat::rename_apply::RenameTransaction,
    /// The exact old → new pairs, in plan order.
    pub(crate) rows: Vec<ApplyReviewRow>,
    /// Approved files that keep their file name (7z and RAR, or a file that
    /// cannot be read right now): their name and the reason. Not renames, so
    /// never counted in `rows`.
    pub(crate) kept: Vec<(String, &'static str)>,
    /// The trusted root the renames must stay inside, when configured.
    pub(crate) trusted_root: Option<String>,
    /// The exact phrase that must be typed to confirm, when required
    /// (`None` for small batches where a single confirm click suffices).
    pub(crate) required_phrase: Option<String>,
}

/// One old → new pair in the review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyReviewRow {
    pub(crate) current_basename: String,
    pub(crate) proposed_basename: String,
}

/// The per-file result of an apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyOutcomeView {
    pub(crate) transaction_id: String,
    pub(crate) state: TransactionState,
    pub(crate) requested: usize,
    pub(crate) applied: usize,
    pub(crate) skipped: usize,
    pub(crate) failed: usize,
    /// Entries still in flight (a rename may have happened but its completion or
    /// directory durability was not recorded). Never counted as applied or failed.
    pub(crate) unresolved: usize,
    /// Entries never attempted (the batch stopped before them).
    pub(crate) pending: usize,
    /// One actionable line per unresolved entry: path, stage and required action.
    pub(crate) recovery: Vec<String>,
    pub(crate) rows: Vec<ApplyRowView>,
}

impl ApplyOutcomeView {
    /// Builds the view's counts from the core summary so the GUI can never
    /// show a total that omits in-flight or pending entries.
    pub(crate) fn from_summary(
        summary: &archivefs_core::dat::rename_apply::TransactionSummary,
        transaction_id: String,
        state: TransactionState,
        rows: Vec<ApplyRowView>,
    ) -> Self {
        Self {
            transaction_id,
            state,
            requested: summary.requested,
            applied: summary.applied,
            skipped: summary.skipped,
            failed: summary.failed,
            unresolved: summary.unresolved,
            pending: summary.pending,
            recovery: summary
                .unresolved_entries
                .iter()
                .map(|entry| {
                    format!(
                        "{} ({}): {}",
                        entry.destination_path.display(),
                        entry.stage,
                        entry.required_action
                    )
                })
                .collect(),
            rows,
        }
    }

    /// True only when nothing is in flight, pending or failed.
    pub(crate) fn fully_resolved(&self) -> bool {
        self.unresolved == 0 && self.pending == 0 && self.failed == 0
    }

    /// The headline: "complete" is reserved for a fully resolved batch.
    pub(crate) fn headline(&self) -> &'static str {
        if self.unresolved > 0 {
            "Quick Rename NOT complete: recovery required"
        } else if self.failed > 0 || self.pending > 0 {
            "Quick Rename finished with problems"
        } else {
            "Quick Rename complete"
        }
    }

    /// The history line, with every bucket so the numbers reconcile.
    pub(crate) fn history_message(&self) -> String {
        format!(
            "requested {}, applied {}, skipped {}, failed {}, unresolved {}, pending {}",
            self.requested, self.applied, self.skipped, self.failed, self.unresolved, self.pending
        )
    }
}

/// One per-file apply result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyRowView {
    pub(crate) current_basename: String,
    pub(crate) proposed_basename: String,
    pub(crate) state: EntryState,
    pub(crate) failure_reason: Option<String>,
}

/// The outcome of a rollback pass, rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RollbackResultView {
    pub(crate) label: &'static str,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResumeResultView {
    pub(crate) transaction_id: String,
    pub(crate) headline: String,
    pub(crate) result: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExactResumeStatusView {
    Available,
    AlreadyComplete,
    UnavailableLegacy,
    Refused,
    NeedsCurrentPlan,
}

impl ExactResumeStatusView {
    fn label(self) -> &'static str {
        match self {
            Self::Available => "Exact resume available",
            Self::AlreadyComplete => "Already complete",
            Self::UnavailableLegacy => "Resume unavailable (legacy journal)",
            Self::Refused => "Resume unavailable",
            Self::NeedsCurrentPlan => "Resume requires a fresh plan",
        }
    }

    fn tone(self) -> widgets::StatusTone {
        match self {
            Self::Available => widgets::StatusTone::Success,
            Self::AlreadyComplete | Self::NeedsCurrentPlan => widgets::StatusTone::Info,
            Self::UnavailableLegacy | Self::Refused => widgets::StatusTone::Blocked,
        }
    }
}

/// One persisted transaction offered for rollback or crash recovery: either a
/// settled `Applied` batch (roll back the whole transaction) or an interrupted
/// batch (roll back completed steps or leave untouched).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryTransactionView {
    pub(crate) transaction_id: String,
    pub(crate) state: TransactionState,
    pub(crate) applied_count: usize,
    pub(crate) total_count: usize,
    /// A human-facing summary of what this transaction renamed, e.g.
    /// `Renamed "old.zip" -> "new.zip"` (single entry) or `Renamed 12
    /// files` (many) - computed once here, at view-build time, from the
    /// same `TransactionEntry::original_basename`/`proposed_basename`
    /// already recorded in the journal (never a new persisted field).
    pub(crate) human_summary: String,
    /// The folder this transaction's plan audited
    /// ([`archivefs_core::dat::rename_apply::RenameTransaction::source_scan_root`],
    /// recorded verbatim, for provenance only). Lets a consumer (Quick
    /// Rename) tell "this transaction concerns the folder I'm working in
    /// right now" apart from "this is some other, unrelated library" -
    /// see `transaction_targets_root`.
    pub(crate) source_scan_root: String,
    /// The user's persisted decision about this transaction's
    /// crash-recovery prompt, if any - see
    /// [`archivefs_core::dat::rename_apply::RecoveryResolution`]. `None`
    /// means it still genuinely needs a decision (or was never interrupted
    /// in the first place, for a settled `Applied` transaction).
    pub(crate) resolution: Option<archivefs_core::dat::rename_apply::RecoveryResolution>,
    pub(crate) exact_resume: ExactResumeStatusView,
    pub(crate) resume_action_available: bool,
    pub(crate) cleanup: RecoveryCleanupClassification,
    /// The shared Repair History presentation classification. Quick Rename
    /// keeps its compact, folder-aware layout, but must not invent a second
    /// meaning for the same journal state.
    pub(crate) presentation: presentation::TransactionPresentation,
}

impl RecoveryTransactionView {
    /// Builds the compact Quick Rename view from the same transaction facts
    /// Repair History presents. Folder relevance and layout remain Quick
    /// Rename concerns; tier and safe action meaning do not.
    #[cfg(test)]
    fn from_transaction(
        transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
        exact_resume: ExactResumeStatusView,
    ) -> Self {
        Self::from_facts(
            transaction,
            exact_resume,
            classify_recovery_cleanup(transaction),
        )
    }

    /// Like `from_transaction`, with the cleanup classification supplied.
    ///
    /// The cleanup classification is supplied: it reads and hashes every game
    /// file the journal names, so the page computes it once per journal load,
    /// off the window thread, and passes the cached answer here on every frame.
    fn from_facts(
        transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
        exact_resume: ExactResumeStatusView,
        cleanup: RecoveryCleanupClassification,
    ) -> Self {
        Self {
            transaction_id: transaction.transaction_id.clone(),
            state: transaction.state,
            applied_count: transaction.applied_count(),
            total_count: transaction.entries.len(),
            human_summary: rename_transaction_human_summary(&transaction.entries),
            source_scan_root: transaction.source_scan_root.clone(),
            resolution: transaction.recovery_resolution,
            resume_action_available: exact_resume == ExactResumeStatusView::Available,
            exact_resume,
            cleanup,
            presentation: presentation::classify(transaction, cleanup),
        }
    }
}

/// What the Quick Rename recovery list knows about each journal's cleanup
/// state. `classify_recovery_cleanup` reads and hashes every game file a
/// journal names, so it must never run once per frame on the window thread
/// (dev.10.2 did, which froze the window for seconds on every page once a
/// library held a few hundred renamed disc images). The answer is computed once
/// per journal load - on a low-priority worker when `background` is set, as in
/// the app - and reused until the journal list is re-read. Until it arrives a
/// journal reads as `Uncertain`, the conservative state that offers no cleanup.
/// Actions that act on the answer (for example `stale_recovery_ids`) still
/// classify afresh at the moment the user asks.
/// A cheap fingerprint of the journal folder: every entry's name, size and
/// modification time. It changes whenever a journal, the recovery sidecar or
/// an enrolment record is added, removed or rewritten; reading it opens no
/// journal.
fn journal_dir_stamp(dir: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    // Size and times alone can repeat when a journal is rewritten within the
    // timestamp granularity, so the inode and change time join them.
    type Entry = (
        std::ffi::OsString,
        u64,
        Option<std::time::SystemTime>,
        u64,
        i64,
        i64,
    );
    let mut entries: Vec<Entry> = match std::fs::read_dir(dir) {
        Ok(read) => read
            .flatten()
            .filter_map(|entry| {
                // A running change's lock file is not a journal: making or
                // locking it must not make the page read the folder again.
                if entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(archivefs_core::dat::rename_apply::journal::LIVE_LOCK_SUFFIX)
                {
                    return None;
                }
                let meta = entry.metadata().ok()?;
                #[cfg(unix)]
                let (ino, ctime, ctime_ns) = {
                    use std::os::unix::fs::MetadataExt;
                    (meta.ino(), meta.ctime(), meta.ctime_nsec())
                };
                #[cfg(not(unix))]
                let (ino, ctime, ctime_ns) = (0, 0, 0);
                Some((
                    entry.file_name(),
                    meta.len(),
                    meta.modified().ok(),
                    ino,
                    ctime,
                    ctime_ns,
                ))
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    entries.hash(&mut hasher);
    hasher.finish()
}

/// When a page being built reads the rename records. There can be hundreds of
/// megabytes of them, and a page is also built only to be asked something else.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameRecords {
    Now,
    /// The app: the first poll has them read, on a worker.
    WithTheFirstPoll,
}

/// What the page knows of earlier renames. An empty list means "there are
/// none" only once they were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EarlierRenames {
    NotReadYet,
    CouldNotBeRead,
    Known,
}

impl EarlierRenames {
    fn note(self) -> Option<&'static str> {
        match self {
            Self::NotReadYet => {
                Some("Looking for earlier renames that are unfinished or can be undone\u{2026}")
            }
            Self::CouldNotBeRead => Some(
                "Earlier renames could not be read, so unfinished ones are not listed here. Nothing was changed. Open History & Undo to see them.",
            ),
            Self::Known => None,
        }
    }
}

/// What the journal folder holds: the visibility index, and the transactions
/// that can still be acted on.
struct RecoveryRecords {
    archive: Result<RecoveryHistoryState, String>,
    transactions: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
}

impl RecoveryRecords {
    fn read(dir: &Path) -> Self {
        Self {
            archive: load_recovery_history_state(dir),
            transactions: DatSourcesPageState::load_reconciled_recovery_transactions(dir),
        }
    }
}

#[derive(Default)]
struct RecoveryCleanupChecks {
    shared: Arc<std::sync::Mutex<RecoveryCleanupShared>>,
    /// Compute on a worker thread instead of on the calling thread.
    background: bool,
}

#[derive(Default)]
struct RecoveryCleanupShared {
    /// Bumped whenever the journal list is re-read from disk.
    epoch: u64,
    /// The epoch a computation was started for, and the one `results` answers.
    started: Option<u64>,
    completed: Option<u64>,
    results: Arc<BTreeMap<String, RecoveryCleanupClassification>>,
    /// A worker finished since the page last looked.
    finished_unseen: bool,
}

impl RecoveryCleanupChecks {
    /// The journal list was re-read: earlier answers no longer apply.
    fn invalidate(&self) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.epoch += 1;
        }
    }

    /// True once after a worker delivered new answers, so the page repaints.
    fn take_finished(&self) -> bool {
        self.shared
            .lock()
            .map(|mut shared| std::mem::take(&mut shared.finished_unseen))
            .unwrap_or(false)
    }

    /// The answers for the current journal list, starting the computation the
    /// first time they are asked for. Cheap on every later call.
    fn results(
        &self,
        transactions: &[archivefs_core::dat::rename_apply::RenameTransaction],
    ) -> Arc<BTreeMap<String, RecoveryCleanupClassification>> {
        let Ok(mut shared) = self.shared.lock() else {
            return Arc::default();
        };
        let epoch = shared.epoch;
        if shared.completed == Some(epoch) {
            return Arc::clone(&shared.results);
        }
        let classify = |transactions: &[archivefs_core::dat::rename_apply::RenameTransaction]| {
            transactions
                .iter()
                .map(|transaction| {
                    (
                        transaction.transaction_id.clone(),
                        classify_recovery_cleanup(transaction),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        if !self.background {
            shared.results = Arc::new(classify(transactions));
            shared.completed = Some(epoch);
            shared.started = Some(epoch);
            return Arc::clone(&shared.results);
        }
        if shared.started != Some(epoch) {
            shared.started = Some(epoch);
            let transactions = transactions.to_vec();
            let handle = Arc::clone(&self.shared);
            let spawned = std::thread::Builder::new()
                .name("recovery-checks".into())
                .spawn(move || {
                    archivefs_core::dat::auto_identify::lower_this_thread_priority();
                    let answers = Arc::new(classify(&transactions));
                    if let Ok(mut shared) = handle.lock() {
                        // A newer journal read supersedes this answer.
                        if shared.epoch == epoch {
                            shared.results = answers;
                            shared.completed = Some(epoch);
                        }
                        shared.finished_unseen = true;
                    }
                });
            if spawned.is_err() {
                shared.started = None;
            }
        }
        Arc::clone(&shared.results)
    }
}

// ---------------------------------------------------------------------------
// DAT matching policy view model
// ---------------------------------------------------------------------------

/// The DAT Matching Policy section: what the user has set, at the scope they
/// are editing, plus the resolved Effective Policy Summary for that scope.
///
/// The GUI never implements policy logic: every resolved value in here is the
/// output of the core resolver, and every edit action maps onto the persisted
/// [`DatPolicyConfig`] through the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DatPolicyView {
    /// The scope being edited: `None` = global, otherwise a canonical
    /// platform id.
    pub(crate) scope: Option<String>,
    /// The scope's display label ("All platforms" or the platform's name).
    pub(crate) scope_label: String,
    /// The platforms a user can choose as a scope, derived from the platforms
    /// the registered sources cover.
    pub(crate) scopes_available: Vec<PolicyScopeOption>,
    pub(crate) region_preferences: Vec<PolicyPreferenceRowView>,
    pub(crate) language_preferences: Vec<PolicyPreferenceRowView>,
    pub(crate) revision_policy: RevisionPolicy,
    pub(crate) clone_policy: ClonePolicy,
    pub(crate) content_selection: ContentSelectionPolicy,
    pub(crate) effective: EffectivePolicySummaryView,
    /// Validation problems in the persisted policy (unknown values, bad
    /// platform keys). Never blocks a save; the values are preserved.
    pub(crate) problems: Vec<String>,
    /// False when the registry could not be read, so nothing can be edited.
    pub(crate) editable: bool,
}

/// One entry in an ordered preference list, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolicyPreferenceRowView {
    /// The stable value (`europe`, `en`, `multi`, `original`, …).
    pub(crate) value: String,
    /// What a person sees.
    pub(crate) label: String,
    /// 1-based position in the list.
    pub(crate) position: usize,
}

/// One selectable scope for the policy section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolicyScopeOption {
    /// `None` = "All platforms" (the global scope).
    pub(crate) id: Option<String>,
    pub(crate) label: String,
}

/// The Effective Policy Summary: the resolved policy for the current scope,
/// and where each value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EffectivePolicySummaryView {
    /// The resolved platform ("All platforms" or the platform's display name).
    pub(crate) platform: String,
    /// The sources consulted for this scope, in order.
    pub(crate) source_ordering: Vec<SourceOrderRow>,
    pub(crate) region: String,
    pub(crate) language: String,
    pub(crate) revision: String,
    pub(crate) clone: String,
    pub(crate) content: String,
    /// "field — where it came from" rows.
    pub(crate) source_of: Vec<(String, String)>,
}

/// One source in the summary's consultation order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceOrderRow {
    pub(crate) display_name: String,
    pub(crate) priority: u32,
    /// 1-based: "consulted 1st, 2nd, …".
    pub(crate) consulted_position: usize,
}

/// One verdict category, as a countable row.
///
/// The categories are exactly the ones
/// [`archivefs_core::dat::audit::AuditSummary`] carries. None is invented and
/// none is merged: "Probable (multiple)" is not folded into "Exact (multiple)",
/// because a CRC32 agreeing is not the same evidence as a SHA-1 agreeing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditCategoryView {
    pub(crate) label: &'static str,
    pub(crate) count: usize,
    pub(crate) meaning: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AuditResultView {
    pub(crate) source_display_name: String,
    pub(crate) source_id: String,
    pub(crate) dat_path: String,
    pub(crate) scan_root: String,
    /// The scan folder shortened for display, so a long private path does not
    /// take over the summary.
    pub(crate) scan_root_short: String,
    pub(crate) catalogue_names: Vec<String>,
    pub(crate) catalogue_entries: usize,
    pub(crate) headline: String,
    /// How long the run took, when it completed.
    pub(crate) elapsed_seconds: Option<u64>,
    pub(crate) categories: Vec<AuditCategoryView>,
    /// Per-file lines, capped for display.
    pub(crate) entries: Vec<AuditEntryView>,
    pub(crate) entries_truncated: usize,
    /// Archive-member evidence is visually separate from physical loose files.
    /// A complete single-member ZIP/7z exact match, or a package-level LHA
    /// slave match, may safely produce an outer-container proposal; member
    /// paths are never renamed directly.
    pub(crate) archives: Vec<ArchiveAuditView>,
    pub(crate) unhashed: Vec<(String, String)>,
    pub(crate) unreadable_catalogues: Vec<String>,
    pub(crate) truncated: bool,
    pub(crate) files_scanned: usize,
    /// Plain-language statement of what population was checked and what was
    /// deliberately not read (artwork, manuals, catalogue entries not on disk).
    pub(crate) population_note: String,
    pub(crate) content_selection: ContentSelectionPolicy,
    pub(crate) content_summary: DatContentSummary,
    /// The Effective Policy Summary annotation, when the audit carried a
    /// policy. Never changes a verdict; it shows the preferred candidate
    /// order for the files whose hash matched several catalogue entries.
    pub(crate) policy: Option<AuditPolicyView>,
    /// How much of this exact DAT/source snapshot the audit found locally,
    /// or `None` when a completion claim would not have a trustworthy basis
    /// (see [`dat_completion_view`]'s doc).
    pub(crate) completion: Option<DatCompletionView>,
}

/// How much of one selected DAT/source's catalogue the last audit verified
/// locally, and what that means in plain language.
///
/// "Verified" and "total" are never re-derived from a rescan: both come
/// straight from the already-loaded [`DatAuditOutcome`] a completed audit
/// produced - `total` from the catalogue's own declared entry count, and
/// `verified` from counting the *distinct* catalogue games this audit's
/// already-computed verdicts named with a confident, unambiguous
/// cryptographic match. Building this view is one pass over data the audit
/// already holds in memory; nothing here reads a file or a DAT again.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DatCompletionView {
    /// Distinct catalogue games this audit found unambiguous evidence for.
    pub(crate) verified: usize,
    /// The catalogue's own declared entry (game) count.
    pub(crate) total: usize,
    /// `verified / total`, as a percentage, rounded to two decimal places.
    /// `None` exactly when `state` is `Unknown` - a fabricated percentage
    /// over an untrustworthy total is worse than no percentage at all.
    pub(crate) percent: Option<f64>,
    pub(crate) state: DatCompletionState,
    /// `total - verified`, or `None` when `state` is `Unknown` and there is
    /// nothing safe to subtract from. Never derived from unmatched *local*
    /// files - see `extra_local_files`.
    pub(crate) missing: Option<usize>,
    /// Local files this audit compared that matched no catalogue entry at
    /// all (`AuditVerdict::NotInDat`). A distinct concept from `missing`:
    /// a library can have both catalogue entries with no local file
    /// (missing) and local files with no catalogue entry (extra) at once,
    /// and neither is derived from the other.
    pub(crate) extra_local_files: usize,
    /// The catalogue title(s) this completion is measured against - the
    /// same names already shown as "Catalogue: ...".
    pub(crate) source_title: String,
    /// The provider name, when the DAT header carries one EmuWiz recognises
    /// (its `<author>` or `<homepage>` text) - never guessed from the
    /// source's display name or file path.
    pub(crate) provider: Option<String>,
    /// The DAT header's own `<version>` text - the closest thing most
    /// publishers have to a revision/snapshot identifier. `None` when the
    /// header did not carry one, or (for a combined multi-source audit)
    /// when there is no single header to report.
    pub(crate) revision: Option<String>,
    /// True only when `state` is `Complete` and the provider looks like
    /// No-Intro - see this view's constructor for why this is the one
    /// provider-specific claim made here.
    pub(crate) no_intro_complete_badge: bool,
    /// Set when something about this run means the numbers above might
    /// understate (never overstate) how complete the collection actually
    /// is - a capped scan, or a catalogue file that failed to parse.
    pub(crate) caveat: Option<String>,
}

/// Deterministic completion states, ordered from best to worst. `Complete`
/// is the least reachable, matching `dat::set::SetState`'s own "Complete is
/// the least reachable" convention for the same reason: it is the one claim
/// that must never be produced by rounding or by a partial view of the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatCompletionState {
    /// `verified == total`, `total > 0`.
    Complete,
    /// `>= 95% and < 100%`.
    NearlyComplete,
    /// `> 0% and < 95%`.
    Incomplete,
    /// `verified == 0`, `total > 0`.
    NoneVerified,
    /// `total` is unavailable or not trustworthy as a denominator (for
    /// example a combined multi-source audit, or a catalogue that reported
    /// zero entries).
    Unknown,
}

impl DatCompletionState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Complete => "Complete",
            Self::NearlyComplete => "Nearly complete",
            Self::Incomplete => "Incomplete",
            Self::NoneVerified => "None verified",
            Self::Unknown => "Not enough information",
        }
    }

    pub(crate) fn tone(self) -> widgets::StatusTone {
        match self {
            Self::Complete => widgets::StatusTone::Success,
            Self::NearlyComplete => widgets::StatusTone::Warning,
            Self::Incomplete | Self::NoneVerified => widgets::StatusTone::Blocked,
            Self::Unknown => widgets::StatusTone::Pending,
        }
    }
}

/// Whether an outcome is the multi-source "audit everything enabled at once"
/// pass rather than one selected DAT/source. Mirrors the literal id
/// `run_combined_dat_audit_with_cache` constructs
/// (`crates/archivefs-core/src/dat/sources/audit_run.rs`); a combined pass
/// has no single catalogue snapshot, so it never gets a completion claim -
/// see [`dat_completion_view`].
fn is_combined_audit(outcome: &DatAuditOutcome) -> bool {
    outcome.source_id == "combined-enabled-dat-sources"
}

/// Builds the completion view for one audit outcome, or `None` when a
/// completion claim would not have a trustworthy basis: a combined
/// multi-source audit (no single selected DAT), or a catalogue that
/// declared zero entries (nothing to measure against).
///
/// # Why `verified` counts distinct games, not matched files
///
/// A library can hold more than one copy of the same ROM; counting matched
/// *files* would let duplicates inflate completion past what the catalogue
/// actually has. Counting distinct `game_name`s from
/// [`AuditVerdict::Exact`] verdicts avoids that, and matches this DAT
/// model's existing unit of "one catalogue set is one `<game>`" (see
/// `dat::set`'s module doc).
///
/// `AuditVerdict::ExactMultipleCandidates` is deliberately excluded from
/// this count even though [`AuditVerdict::is_confident`] treats it as
/// cryptographic evidence: it names several *candidate* games, and crediting
/// all of them (or guessing one) would overclaim which specific catalogue
/// entry is actually verified. A file audited this way still counts toward
/// `files_scanned`/the category breakdown elsewhere on the page; it is just
/// never presented as proof that one particular game is present.
///
/// # Why `verified` cannot exceed `total`
///
/// Ordinarily distinct-games-matched cannot exceed the catalogue's own
/// entry count, but a folder source can merge several DAT files whose game
/// names collide, or a DAT can declare an entry count that undercounts its
/// own `<game>` elements. Either way this clamps `verified` to `total`
/// rather than ever showing a percentage above 100%, and remembers that it
/// did so as a caveat rather than silently hiding the discrepancy.
fn dat_completion_view(outcome: &DatAuditOutcome) -> Option<DatCompletionView> {
    // A combined multi-source pass has no single selected DAT/snapshot to
    // measure "100%" against at all - not even an "Unknown" claim about one
    // - so this is the one case with no completion view whatsoever.
    if is_combined_audit(outcome) {
        return None;
    }

    let total = outcome.catalogue_entries;
    let extra_local_files = outcome.report.summary.not_in_dat;

    // A catalogue that declared zero entries has no trustworthy denominator:
    // showing a percentage or a missing count here would be fabricated,
    // never derived. This is the "Unknown/Not checked" state, not absence
    // of the widget - the page still names the source and says plainly that
    // there is not enough information.
    if total == 0 {
        return Some(DatCompletionView {
            verified: 0,
            total: 0,
            percent: None,
            state: DatCompletionState::Unknown,
            missing: None,
            extra_local_files,
            source_title: outcome.catalogue_names.join(", "),
            provider: provider_from_outcome(outcome),
            revision: revision_from_outcome(outcome),
            no_intro_complete_badge: false,
            caveat: Some(
                "This catalogue declared no entries, so completion cannot be measured against \
                 it."
                .to_string(),
            ),
        });
    }

    let mut confident_games: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for entry in &outcome.report.entries {
        if let archivefs_core::dat::audit::AuditVerdict::Exact { game_name, .. } = &entry.verdict {
            confident_games.insert(game_name.as_str());
        }
    }
    let raw_verified = confident_games.len();
    let verified = raw_verified.min(total);
    let clamped = raw_verified > total;

    let missing = total.saturating_sub(verified);
    let percent = (verified as f64 / total as f64) * 100.0;
    let rounded_percent = (percent * 100.0).round() / 100.0;

    let state = if verified == total {
        DatCompletionState::Complete
    } else if rounded_percent >= 95.0 {
        DatCompletionState::NearlyComplete
    } else if verified > 0 {
        DatCompletionState::Incomplete
    } else {
        DatCompletionState::NoneVerified
    };

    let provider = provider_from_outcome(outcome);
    let revision = revision_from_outcome(outcome);
    let no_intro_complete_badge =
        looks_like_no_intro(outcome) && state == DatCompletionState::Complete;

    let mut caveat_parts = Vec::new();
    if outcome.truncated {
        caveat_parts.push(
            "The local scan stopped at a safety limit, so more matching files may exist than \
             this run saw; completion may understate the true total, never overstate it."
                .to_string(),
        );
    }
    if outcome.population.remote_skipped > 0 {
        caveat_parts.push(format!(
            "{} file(s) on network or archive-mounted storage were not read, so completion may \
             understate the true total.",
            outcome.population.remote_skipped
        ));
    }
    if !outcome.unreadable_catalogues.is_empty() {
        caveat_parts.push(
            "Part of this source's catalogue could not be read, so the total entry count may be \
             lower than the source's real catalogue."
                .to_string(),
        );
    }
    if clamped {
        caveat_parts.push(format!(
            "{raw_verified} distinct catalogue games were matched, more than the catalogue's own \
             {total}-entry count; the percentage below is capped at 100%."
        ));
    }
    let caveat = if caveat_parts.is_empty() {
        None
    } else {
        Some(caveat_parts.join(" "))
    };

    Some(DatCompletionView {
        verified,
        total,
        percent: Some(rounded_percent.min(100.0)),
        state,
        missing: Some(missing),
        extra_local_files,
        source_title: outcome.catalogue_names.join(", "),
        provider,
        revision,
        no_intro_complete_badge,
        caveat,
    })
}

/// The provider name.
///
/// Prefers the already-detected [`archivefs_core::dat::model::DatEcosystem`] -
/// parse-time classification this crate already trusts, not a new text
/// heuristic - when it names something specific. The `Generic*` variants
/// mean the parser could not confirm a specific ecosystem, so those fall
/// through to the header's own `<author>`, then `<homepage>` text (several
/// No-Intro DATs put the provider name itself there rather than a URL).
/// `None` when nothing above is available - never guessed from the source's
/// display name or file path.
fn provider_from_outcome(outcome: &DatAuditOutcome) -> Option<String> {
    use archivefs_core::dat::model::DatEcosystem;
    match outcome.catalogue_ecosystem {
        Some(DatEcosystem::GenericLogiqx | DatEcosystem::GenericClrMamePro) | None => {
            provider_from_header_text(outcome)
        }
        Some(ecosystem) => Some(ecosystem.label().to_string()),
    }
}

fn provider_from_header_text(outcome: &DatAuditOutcome) -> Option<String> {
    outcome
        .catalogue_author
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or(outcome
            .catalogue_homepage
            .as_deref()
            .filter(|value| !value.trim().is_empty()))
        .map(str::to_string)
}

/// The DAT header's own `<version>` text, when non-empty.
fn revision_from_outcome(outcome: &DatAuditOutcome) -> Option<String> {
    outcome
        .catalogue_version
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

/// Whether this outcome's detected ecosystem is specifically No-Intro - the
/// one provider this view is allowed to badge specifically (see
/// [`DatCompletionView::no_intro_complete_badge`]'s doc for why). Reads the
/// same already-classified [`archivefs_core::dat::model::DatEcosystem`]
/// `provider_from_outcome` does, never a text guess.
fn looks_like_no_intro(outcome: &DatAuditOutcome) -> bool {
    matches!(
        outcome.catalogue_ecosystem,
        Some(archivefs_core::dat::model::DatEcosystem::NoIntro)
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchiveAuditView {
    pub(crate) archive_name: String,
    pub(crate) completion: String,
    pub(crate) members: Vec<ArchiveMemberAuditView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchiveMemberAuditView {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) verdict: Option<String>,
    pub(crate) detail: String,
    pub(crate) evidence_sources: Vec<String>,
}

/// The policy annotation of one audit result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditPolicyView {
    /// The sources consulted for this platform, in order.
    pub(crate) source_ordering: Vec<String>,
    /// One row per multi-candidate file that was ranked.
    pub(crate) notes: Vec<AuditPolicyNoteView>,
    /// `None` when no file needed a ranking.
    pub(crate) notes_truncated: Option<usize>,
}

/// One ranked multi-candidate file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditPolicyNoteView {
    pub(crate) file_name: String,
    pub(crate) verdict_label: String,
    /// The ranked candidates, in the deterministic display order.
    pub(crate) ranked: Vec<String>,
    /// The explanations, most decisive first.
    pub(crate) explanations: Vec<String>,
    /// Whether the policy picked a single winner, and its label.
    pub(crate) decided: bool,
    pub(crate) winner: Option<String>,
    /// Whether the policy could not decide, and why.
    pub(crate) ambiguous: bool,
    pub(crate) ambiguity_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditEntryView {
    pub(crate) file_name: String,
    pub(crate) verdict: &'static str,
    pub(crate) detail: String,
    /// Every enabled catalogue that supplied the agreeing exact match. This
    /// stays empty for ordinary one-source audits and non-actionable rows.
    pub(crate) evidence_sources: Vec<String>,
    pub(crate) content: Vec<ContentTechnicalView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentTechnicalView {
    pub(crate) classification: String,
    pub(crate) confidence: String,
    pub(crate) evidence: Vec<String>,
    pub(crate) original_metadata: Vec<(String, String)>,
    pub(crate) classifier_version: String,
}

/// How many audited files are listed individually.
///
/// The summary counts every file; the list is what a person reads, and 500
/// lines is already past the point of reading. The view says how many were
/// left out rather than implying the list is complete.
pub(crate) const MAX_AUDIT_ENTRIES_SHOWN: usize = 500;

/// How many rename-plan rows are drawn on one page. A verified library the
/// size of the proven Game Boy run (1839 actionable entries) must stay
/// scrollable and responsive; rendering all of them into one `ScrollArea`
/// at once is what this bounds against. Selection is unaffected by paging:
/// it is keyed by source path on [`DatSourcesPageState`], not by what is on
/// screen.
pub(crate) const RENAME_PLAN_PAGE_SIZE: usize = 150;

const QUICK_RENAME_VERIFIED_CORRECT_EXPLANATION: &str =
    "These files were checked and already have the expected canonical name.";
const QUICK_RENAME_UNRESOLVED_EXPLANATION: &str =
    "EmuWiz could not prove a safe rename, so these files were left untouched.";
const QUICK_RENAME_CONFLICT_EXPLANATION: &str = "Conflict means EmuWiz found competing safe interpretations and cannot choose one automatically. It does not necessarily mean the files are duplicates.";

/// The `[start, end)` slice bounds and total page count for page `page`
/// (0-based, clamped into range) over `total` rows at
/// [`RENAME_PLAN_PAGE_SIZE`] rows per page. Pulled out of the drawing
/// function so pagination math is unit-testable without an egui context -
/// an egui `ScrollArea` only *paints* the rows that fit in its visible
/// height regardless of how many are handed to it, so a rendered-text
/// assertion cannot see far-down rows even when they are correctly
/// included in the page.
pub(crate) fn rename_plan_page_bounds(total: usize, page: usize) -> (usize, usize, usize) {
    let page_count = total.div_ceil(RENAME_PLAN_PAGE_SIZE).max(1);
    let page = page.min(page_count - 1);
    let start = page * RENAME_PLAN_PAGE_SIZE;
    let end = (start + RENAME_PLAN_PAGE_SIZE).min(total);
    (start, end, page_count)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// One thing the page can ask for. Only `Save` writes the registry; only
/// `Validate` and `Audit` read anything else.
///
/// The policy actions all carry the scope they apply to (`None` = global,
/// otherwise a canonical platform id), so an edit made while inspecting one
/// platform's effective policy lands on that platform's override, never on
/// the global preferences by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatSourcesPageAction {
    /// Imports a pack whose import did not finish.
    TryImportAgain {
        source: PathBuf,
    },
    /// Takes such an import off the page.
    ForgetImport {
        source: PathBuf,
    },
    /// Runs the last audit again, reading the files on network or
    /// archive-mounted storage it skipped. `confirmed` is the number of
    /// files and the size the person was shown.
    AuditWithRemote {
        confirmed: RemoteCount,
    },
    PlatformCorrections(platform_corrections_panel::CorrectionsAction),
    ViewPlatformGames {
        platform: String,
    },
    ImportVerificationData {
        path: PathBuf,
    },
    /// Selects the destination naming profile for the read-only rename plan.
    /// Changing it invalidates the current preview so apply can never use a
    /// plan reviewed under a different target.
    SetPortabilityTarget {
        target: PortabilityTarget,
    },
    AddFile {
        path: PathBuf,
    },
    /// A DAT the person chose by hand: added, checked, and (when it passes)
    /// saved in one step, so Check Games can use it at once.
    ImportCatalogueFile {
        path: PathBuf,
    },
    /// A pack, a file or a folder of any provider: what it is, EmuWiz finds
    /// out itself.
    AddCatalogues {
        path: PathBuf,
    },
    /// Reads the chosen No-Intro pack and uses it when it is the newer one.
    UseChosenNoIntroPack,
    /// Leaves the No-Intro pack in use that is.
    KeepNoIntroPack,
    /// Starts a bounded, read-only inspection of a possible replacement for
    /// an existing local MAME source. No registry state changes here.
    ChooseMameReplacement {
        id: String,
        path: PathBuf,
    },
    /// Persists the already-validated candidate onto the existing source ID.
    UseMameReplacement {
        id: String,
    },
    CancelMameReplacement {
        id: String,
    },
    ChooseNoIntroPack {
        path: PathBuf,
    },
    ActivateNoIntroPack,
    RollbackNoIntroPack,
    AddFolder {
        path: PathBuf,
    },
    SetEnabled {
        id: String,
        enabled: bool,
    },
    SetPlatform {
        id: String,
        platform: Option<String>,
    },
    /// The user explicitly confirmed, after a verification proved the
    /// catalogue compatible, that it is `platform`'s catalogue: saved at once,
    /// alone, on top of what is already on disk (other unsaved edits stay
    /// unsaved).
    AssignPlatformNow {
        id: String,
        platform: String,
    },
    /// The person agreed that a catalogue whose header rules its system out is
    /// used for the one it names. Saved at once, unless other edits wait.
    UseNamedSystem {
        id: String,
        platform: String,
    },
    /// The person agreed to the one system that the header of each of these
    /// catalogues names: its id and that system. Saved at once.
    UseSuggestedSystems(Vec<(String, String)>),
    /// Takes all of those back that were not changed since.
    UndoSuggestedSystems,
    /// Takes back one earlier press of that button (its number in the note),
    /// the same way, leaving the others.
    UndoSuggestedBatch(u32),
    /// Undoes the last saved change that stopped catalogues being used as
    /// they were (see `put_back.rs`), saved at once and alone.
    PutBackCatalogues,
    /// Sets exactly the previewed recognised systems (see
    /// [`archivefs_core::dat::sources::recognition::apply_safe_matches`]).
    ApplyRecognisedSystems {
        preview: Vec<archivefs_core::dat::sources::recognition::SafeMatch>,
    },
    /// Clears the systems the last apply set, where still unchanged.
    UndoRecognisedSystems,
    /// Re-reads the settings from disk, discarding unsaved edits here.
    ReloadSetup,
    Remove {
        id: String,
    },
    Validate {
        id: String,
    },
    /// Validates every currently configured source (enabled or not - the
    /// per-source Validate button already does not require a source to be
    /// enabled, so this does not either), sequentially, on the same
    /// [`validate_dat_source`] path a single Validate uses. A no-op while a
    /// job is already running.
    ValidateAll,
    /// One guided step for arcade verification: checks the catalogues not yet
    /// checked (or changed since), assigns the Arcade system to a valid MAME
    /// arcade catalogue that has none (through the same journaled apply with
    /// Undo), and saves the setup so the result is kept. Reads DAT files
    /// only; the same bounded job, progress and Stop as `ValidateAll`.
    SetUpArcadeVerification,
    Audit {
        id: String,
        scan_root: PathBuf,
    },
    /// Explicit single-catalogue Verify flow. The existing combined audit
    /// remains a separate action and keeps its all-enabled semantics.
    VerifyCatalogue {
        reference: CatalogueRef,
        scan_root: PathBuf,
    },
    /// Read-only all-evidence audit for the normal Identify & Rename flow.
    /// The state gathers only enabled local DATs and validated installed game
    /// snapshots; BIOS metadata is never included.
    AuditAllEnabled {
        scan_root: PathBuf,
    },
    OpenDatSources,
    OpenAdvancedIdentifyRename,
    /// Adds one explicitly typed MAME software-list source. The authoritative
    /// name is validated by core; no remote endpoint is configurable here.
    AddManagedMameSoftwareList {
        authoritative_name: String,
    },
    /// Start using the ticked catalogues of an imported TOSEC pack.
    UseImportedPack {
        pack_id: String,
    },
    /// One click: sets up an automatic catalogue family (the default MAME
    /// software lists, or the Redump BIOS lists) as automatic sources.
    SetUpCatalogueFamily {
        family: archivefs_core::dat::catalogue_status::Family,
    },
    /// Removes only the managed-source configuration. Downloaded state and
    /// immutable objects are deliberately retained by core for later cleanup.
    RemoveManagedMameSoftwareList {
        authoritative_name: String,
    },
    AddManagedRedumpBios {
        system: RedumpBiosSystem,
    },
    RemoveManagedRedumpBios {
        system: RedumpBiosSystem,
    },
    /// The person switched automatic updates for one configured source on
    /// (automatic) or off (manual: updated only when they press Update).
    SetManagedUpdatePolicy {
        source_id: ManagedDatSourceId,
        policy: ManagedDatUpdatePolicy,
    },
    AddManagedRedumpGames {
        system: RedumpGameSystem,
    },
    RemoveManagedRedumpGames {
        system: RedumpGameSystem,
    },
    AddManagedFbneo,
    RemoveManagedFbneo,
    ImportManagedFbneo {
        path: PathBuf,
    },
    CheckAllDatUpdates,
    /// Check and update every managed catalogue; a failure in one never
    /// stops the others.
    UpdateAllManagedDats,
    /// Re-read imported catalogue folders; keeps ticked choices.
    RefreshCatalogues,
    /// Show what "recommended catalogues" would add; changes nothing.
    PreviewRecommendedCatalogues,
    /// Confirmed: add and download them.
    SetUpRecommendedCatalogues,
    /// Adds and downloads the catalogue EmuWiz can fetch for one system.
    SetUpSystemCatalogue {
        platform: String,
    },
    CancelRecommendedCatalogues,
    /// A TOSEC pack ZIP or extracted folder in one step, with the groups for
    /// the person's own systems ticked.
    ImportTosecPackOneStep {
        path: PathBuf,
    },
    /// Retry one catalogue that failed (check, then update if newer).
    RetryManagedDat {
        source_id: ManagedDatSourceId,
    },
    /// The one weekly-updates switch for every downloadable catalogue.
    SetAllManagedUpdatePolicy {
        automatic: bool,
    },
    CheckManagedDat {
        source_id: ManagedDatSourceId,
    },
    UpdateManagedDat {
        source_id: ManagedDatSourceId,
    },
    /// Swaps a managed source's current and previous local snapshot. Wholly
    /// offline and synchronous - see
    /// [`archivefs_core::dat::updates::rollback_managed_dat_to_previous`] -
    /// never routed through the network worker `CheckManagedDat`/
    /// `UpdateManagedDat` use.
    RollbackManagedDat {
        source_id: ManagedDatSourceId,
    },
    RemoveTosecReleasePack {
        pack_id: String,
    },
    SetTosecSelection {
        pack_id: String,
        key: TosecSelectionKey,
        enabled: bool,
    },
    /// Turn one catalogue off, not the rest of its group.
    LeaveOutTosecCatalogue {
        pack_id: String,
        relative_path: PathBuf,
    },
    /// Enable or disable every group whose label matches `filter`, across the
    /// whole pack. The filter is the same text the list is narrowed by, so a
    /// rendering limit can never become an action limit. Selection only: it
    /// does not stage and never touches a game file.
    SetTosecSelectionMatching {
        pack_id: String,
        filter: String,
        enabled: bool,
    },
    ApplyTosecSelection {
        pack_id: String,
    },
    ActivateTosecSnapshot {
        pack_id: String,
    },
    UndoTosecPackUpdate,
    RollbackTosecSnapshot {
        hash: String,
    },
    CancelJob,
    Save,
    Revert,
    SelectPolicyScope {
        scope: Option<String>,
    },
    MoveRegion {
        scope: Option<String>,
        index: usize,
        delta: i32,
    },
    AddRegion {
        scope: Option<String>,
        region: RegionId,
    },
    RemoveRegion {
        scope: Option<String>,
        index: usize,
    },
    MoveLanguage {
        scope: Option<String>,
        index: usize,
        delta: i32,
    },
    AddLanguage {
        scope: Option<String>,
        preference: LanguagePreference,
    },
    RemoveLanguage {
        scope: Option<String>,
        index: usize,
    },
    ClearRegion {
        scope: Option<String>,
    },
    ClearLanguage {
        scope: Option<String>,
    },
    SetRevisionPolicy {
        scope: Option<String>,
        policy: RevisionPolicy,
    },
    SetClonePolicy {
        scope: Option<String>,
        policy: ClonePolicy,
    },
    SetContentSelection {
        scope: Option<String>,
        policy: ContentSelectionPolicy,
    },
    /// Records or clears a review decision on one proposal. Decisions are
    /// session-only and never touch a file.
    SetReviewDecision {
        path: String,
        decision: Option<ReviewDecision>,
    },
    /// Clears every review decision for the current plan.
    ClearReviewDecisions,
    /// Accepts every actionable (`Suggested`) proposal in the current plan
    /// for review, regardless of the active display filter or which page a
    /// row is currently rendered on. Never touches a non-actionable row
    /// (unmatched, ambiguous, unsupported, conflicting, or blocked stay
    /// unselected) - session-only, like every other review decision.
    SelectAllActionable,
    /// Build the transaction for the approved, applicable proposals and show
    /// the read-only review. No mutation.
    BeginApplyReview,
    /// Quick Rename's one-click "prepare to rename": [`Self::SelectAllActionable`]
    /// immediately followed by [`Self::BeginApplyReview`]. Exists so the
    /// simple workflow never makes a user click Select, wait for a
    /// re-render, then click Rename - it is exactly those two existing
    /// steps, not a new one.
    QuickRenamePrepareApply,
    /// Confirm the review and run the apply in AbortAll mode. `typed` is the
    /// user's typed confirmation phrase, validated before any mutation.
    ConfirmApply {
        typed: String,
    },
    /// Re-run the apply applying only the independently safe subset, after an
    /// AbortAll conflict was shown and the user explicitly chose it.
    ConfirmApplySafeSubset {
        typed: String,
    },
    CancelApplyReview,
    /// Roll back the last applied (or recovered) transaction.
    RollbackTransaction {
        id: String,
    },
    ResumeTransaction {
        id: String,
    },
    /// A crash-recovery choice for an interrupted transaction.
    RecoveryChoice {
        id: String,
        choice: RecoveryChoice,
    },
    /// Archive one core-proven stale recovery record. This only updates the
    /// durable visibility sidecar, never the transaction journal or files.
    ArchiveStaleRecovery {
        id: String,
    },
    /// Open the explicit confirmation for the frozen stale-record set.
    OpenArchiveAllStaleRecovery,
    ConfirmArchiveAllStaleRecovery,
    CancelArchiveAllStaleRecovery,
    /// Forget the apply outcome display.
    ClearApplyOutcome,
    /// Quick Rename's "Rename another library" / "Rename N another
    /// library" reset: clears this session's chosen folder, scan result,
    /// plan, and apply outcome so the page returns to its initial "Choose
    /// library or folder…" state. Never touches DAT source configuration,
    /// the transaction journal directory, or `recovery_transactions`/
    /// `dismissed_recovery_ids` - those are library-wide state, not part of
    /// "this Quick Rename session".
    ResetQuickRenameSession,
    /// Session-only dismissal of every currently-settled (`Applied`)
    /// recovery transaction from Quick Rename's collapsed history list.
    /// Never deletes a journal - see `dismissed_recovery_ids`'s doc for why
    /// that would not be honest for an unresolved transaction, though a
    /// settled one *is* already safely removable via Repair History's
    /// existing "Clear completed history" (`remove_journal`), which this
    /// deliberately does not duplicate.
    HideSettledRecoveryHistory,
    /// Read this source's DAT coverage from the durable, already-computed
    /// core aggregation (`Database::platform_dat_coverage` /
    /// `arcade_dat_set_coverage`). One bounded database read - never a DAT
    /// parse, ROM inspection, hash, or audit.
    LoadCoverage {
        id: String,
    },
    /// Re-read a source's coverage after a re-validation.
    RefreshCoverage {
        id: String,
    },
    /// Fetch the next bounded page of a source's missing canonical
    /// identities (`Database::missing_dat_canonical_identities`).
    LoadMoreCoverageMissing {
        id: String,
    },
}

/// A crash-recovery choice, mirroring the journal recovery options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryChoice {
    RollBack,
    LeaveUntouched,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ArchiveRecoveryOutcome {
    pub(crate) archived: usize,
    pub(crate) rejected: Vec<String>,
}

// ---------------------------------------------------------------------------
// Background work
// ---------------------------------------------------------------------------

enum JobMessage {
    SaveResult {
        generation: Option<u64>,
        result: DatSaveResult,
    },
    Progress(String),
    /// Structured audit progress, kept structured so the page can compute
    /// percentages and an ETA instead of only echoing text.
    AuditProgress(DatAuditProgress),
    /// One source's validation report - a single Validate job's only result,
    /// or one of many in a `ValidateAll` job's sequential run. Which it is is
    /// decided entirely by `RunningJob::kind`; the report and the update it
    /// drives are identical either way; see `validate_dat_source`, the one
    /// path both use.
    Validated(Box<DatValidationReport>),
    /// `ValidateAll` only: sent immediately before each source starts, so the
    /// page can show which source is currently being read and mark its row
    /// busy - the same way `RunningJob::source_id` already does for a single
    /// Validate/Audit job.
    ValidatingNext {
        id: String,
        display_name: String,
    },
    /// `ValidateAll` only: every source has either been validated or (only
    /// when cancelled) skipped. The final tally already lives on
    /// `RunningJob::bulk`; this just marks the run over.
    ValidateAllFinished,
    Audited {
        /// The audit generation this result belongs to. A result from a stale
        /// generation is discarded so an older plan can never replace a newer
        /// one.
        generation: u64,
        outcome: Box<DatAuditOutcome>,
        enrichment: Option<Box<archivefs_core::PlatformIdentityEnrichmentSummary>>,
        /// The read-only Platform Corrections preview, when the audit found any.
        corrections: Option<Box<archivefs_core::PlatformCorrectionPreview>>,
        /// The read-only rename plan derived from the audit, when one could be
        /// built (and was not cancelled).
        plan: Option<Box<RenamePlan>>,
        /// Said with the plan when a History record is damaged.
        plan_notice: Option<String>,
    },
    Failed(String),
    /// An audit found only files on remote storage and read none of them.
    OnlyRemote(RemoteCount),
    Cancelled,
}

/// The last audit, so it can be run again with its remote files.
#[derive(Clone)]
enum AuditRun {
    One {
        request: Box<DatAuditRequest>,
        source_id: String,
        platform_display: Option<String>,
    },
    Combined(PathBuf),
}

fn audit_failure(error: archivefs_core::dat::sources::audit_run::DatAuditError) -> JobMessage {
    use archivefs_core::dat::sources::audit_run::DatAuditError as E;
    match error {
        E::OnlyRemote { files, bytes } => JobMessage::OnlyRemote(RemoteCount {
            games: files,
            bytes,
        }),
        error => JobMessage::Failed(error.to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Validate,
    ValidateAll,
    Audit,
}

/// `ValidateAll`-only running tally, carried on the job so the final summary
/// is exact even if the page never sees `ValidateAllFinished` (a panicked
/// worker still leaves whatever was already committed intact and visible).
#[derive(Debug, Clone, Copy)]
struct BulkValidationProgress {
    total: usize,
    completed: usize,
    valid: usize,
    changed: usize,
    failed: usize,
}

impl BulkValidationProgress {
    fn summary(self) -> ValidateAllSummary {
        ValidateAllSummary {
            total: self.total,
            valid: self.valid,
            changed: self.changed,
            failed: self.failed,
            skipped: self.total.saturating_sub(self.completed),
        }
    }
}

/// The final tally a "Validate all" run leaves for display, until the next
/// run replaces it or a Revert discards it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ValidateAllSummary {
    pub(crate) total: usize,
    pub(crate) valid: usize,
    pub(crate) changed: usize,
    pub(crate) failed: usize,
    /// Never validated because the run was cancelled before reaching them.
    /// Always `0` for a run that finished on its own.
    pub(crate) skipped: usize,
}

/// One source's outcome inside a "Validate all" run, classified from the
/// exact [`DatValidationReport`]/[`DatSourceHealth`] a single Validate
/// already produces and stores - no separate judgment call invented for the
/// bulk case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValidateAllOutcome {
    /// Parsed cleanly (or with warnings) and the recorded health did not
    /// change from what was already on file.
    Valid,
    /// Parsed cleanly (or with warnings), but the recorded health differs
    /// from what was on file before this run - including a source's very
    /// first validation, where "on file" was empty.
    Changed,
    /// The path is unreadable, or at least one registered DAT failed to
    /// parse.
    Failed,
}

fn classify_validate_all_outcome(
    state: DatHealthState,
    previous_health: Option<&DatSourceHealth>,
    new_health: &DatSourceHealth,
) -> ValidateAllOutcome {
    if matches!(state, DatHealthState::Invalid | DatHealthState::Unreadable) {
        return ValidateAllOutcome::Failed;
    }
    // `last_validated_unix_seconds` always differs (this run just set it), so
    // it is excluded from the comparison - otherwise every run would report
    // "changed" regardless of whether anything the user cares about moved.
    let mut new_without_timestamp = new_health.clone();
    new_without_timestamp.last_validated_unix_seconds = None;
    let mut previous_without_timestamp = previous_health.cloned().unwrap_or_default();
    previous_without_timestamp.last_validated_unix_seconds = None;
    if previous_without_timestamp == new_without_timestamp {
        ValidateAllOutcome::Valid
    } else {
        ValidateAllOutcome::Changed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManagedDatOperation {
    Check,
    Update,
}

fn managed_dat_action(
    source_id: ManagedDatSourceId,
    operation: ManagedDatOperation,
) -> DatSourcesPageAction {
    match operation {
        ManagedDatOperation::Check => DatSourcesPageAction::CheckManagedDat { source_id },
        ManagedDatOperation::Update => DatSourcesPageAction::UpdateManagedDat { source_id },
    }
}

struct ManagedDatJobMessage {
    source_id: ManagedDatSourceId,
    result: archivefs_core::Result<ManagedDatUpdateOutcome>,
}

/// A separate serial worker for explicit managed-DAT network operations.
/// Unlike local validation/audit jobs it is not cancellable: the core updater
/// has no cancellation contract, so presenting a cancel button would lie.
struct RunningManagedDatJob {
    source_id: ManagedDatSourceId,
    messages: Receiver<ManagedDatJobMessage>,
}

/// A rename apply or rollback worker result.
enum ApplyJobMessage {
    Applied(Box<ApplyOutcome>),
    RolledBack(Box<RollbackOutcome>),
    Resumed(Box<ExactResumeOutcome>),
    Failed(String),
    /// An AbortAll apply found hard conflicts; nothing was mutated and the
    /// safe-subset option is now offered.
    HardConflicts(String),
    Cancelled,
}

/// The dedicated worker for apply and rollback mutations. The GUI never calls
/// `std::fs::rename`; it sends the core executor's request here and renders the
/// result.
struct ApplyJob {
    cancel: Arc<AtomicBool>,
    messages: Receiver<ApplyJobMessage>,
}

/// A History & Logs record produced by an apply or rollback outcome. It carries
/// counts and the transaction id but never private paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenameHistoryRecord {
    pub(crate) action: RenameHistoryAction,
    pub(crate) transaction_id: String,
    pub(crate) message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenameHistoryAction {
    Apply,
    Rollback,
}

struct RunningJob {
    kind: JobKind,
    source_id: String,
    cancel: Arc<AtomicBool>,
    /// Set by [`DatSourcesPageAction::CancelJob`]. The visible card switches
    /// to "Stopping…" immediately; the job itself keeps running until the
    /// worker sends a terminal message, and anything that arrives afterwards
    /// is ignored rather than allowed to restore an active-looking state.
    cancel_requested: bool,
    messages: Receiver<JobMessage>,
    latest: String,
    /// When the job started, for elapsed time.
    started_at: Instant,
    /// Structured progress for audit jobs. `None` for validation.
    audit_progress: Option<AuditProgressTracker>,
    /// The source's resolved platform at job start, shown on the running card
    /// only when it is authoritative (assigned and recognised).
    platform_display: Option<String>,
    /// `Some` only for `JobKind::ValidateAll`: the running tally across the
    /// whole batch. `None` for every other kind.
    bulk: Option<BulkValidationProgress>,
}

struct RunningMameReplacementJob {
    source_id: String,
    messages: Receiver<MameReplacementCandidate>,
}

/// Sends without blocking, dropping the message when the queue is full.
///
/// The worker must never wait on the UI: a stalled window would otherwise stall
/// the audit, and the only thing lost by dropping is a progress line the next
/// one replaces.
fn send_progress(sender: &SyncSender<JobMessage>, message: JobMessage) {
    match sender.try_send(message) {
        Ok(()) | Err(TrySendError::Full(_)) => {}
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// Persists one validated source's expected DAT inventory - the durable
/// prerequisite for Expected/Missing/Full-set coverage - when, and only
/// when, this validation is trustworthy enough to replace what is already
/// stored.
///
/// Runs on the same worker thread `validate_dat_source` just ran on, right
/// after it - no second parse, no second DAT read. A `Invalid`/`Unreadable`
/// or cancelled-partial validation writes nothing, leaving any previously
/// persisted good inventory for this source exactly as it was (see
/// `crate::dat::expected_inventory`'s doc on why a failed/partial parse
/// must never destroy prior good inventory). The persistence outcome is sent
/// reliably and retained separately from the validation report.
fn persist_expected_inventory_if_valid(
    database_path: Option<&std::path::Path>,
    report: &archivefs_core::dat::sources::validation::DatValidationReport,
    expected: &archivefs_core::dat::expected_inventory::ExpectedDatInventoryProjection,
    sender: &SyncSender<JobMessage>,
) {
    let mut final_result = DatSaveResult::validation(report);
    if !matches!(
        report.state,
        DatHealthState::Valid | DatHealthState::ValidWithWarnings
    ) {
        final_result.outcome = DatSaveOutcome::PartialFailure;
        final_result.explanation = "Catalogue validation failed. Expected DAT inventory was not saved; any previous inventory was kept. Fix the source and validate it again.".to_string();
        final_result.technical_details.push(report.summary.clone());
    } else if let Some(database_path) = database_path {
        final_result.private_database_path(database_path);
        let result = archivefs_core::Database::open_or_create(database_path)
            .and_then(|mut database| database.persist_validated_dat_inventory(report, expected));
        match result {
            Ok(written) => {
                final_result
                    .technical_details
                    .push(format!("{written} expected identity row(s) saved."));
                if report.state == DatHealthState::ValidWithWarnings
                    || expected.duplicate_names_skipped > 0
                {
                    final_result.warn(format!(
                        "{} duplicate name(s) skipped. {}",
                        expected.duplicate_names_skipped, report.summary
                    ));
                }
            }
            Err(error) => final_result.failed("saving expected DAT inventory", error),
        }
    } else {
        final_result.outcome = DatSaveOutcome::NotSaved;
        final_result.explanation = "Catalogue validation finished, but no catalogue database was available. Open a catalogue and validate again to save expected inventory.".to_string();
    }
    let _ = sender.send(JobMessage::SaveResult {
        generation: None,
        result: final_result,
    });
}

/// The percentage, as a whole number, or `None` when the total is unknown or
/// zero. A total that is not known is never replaced by a guessed one.
fn format_percentage(checked: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    let percent = ((checked as f64 / total as f64) * 100.0).round() as i64;
    Some(percent.clamp(0, 100) as u8)
}

/// Seconds as a person would read an elapsed time: "42s", "3m 12s", "1h 5m".
fn format_elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

/// Remaining seconds as an approximate ETA: "About 12 minutes remaining".
fn format_eta_remaining(seconds: u64) -> String {
    if seconds < 60 {
        format!("About {} seconds remaining", seconds.max(1))
    } else if seconds < 3600 {
        let minutes = ((seconds + 30) / 60).max(1);
        format!(
            "About {minutes} {} remaining",
            if minutes == 1 { "minute" } else { "minutes" }
        )
    } else {
        let hours = ((seconds + 1800) / 3600).max(1);
        format!(
            "About {hours} {} remaining",
            if hours == 1 { "hour" } else { "hours" }
        )
    }
}

/// A path shortened for display: the last two components, with the private
/// leading part elided.
///
/// The user picked the folder, so showing part of it on the card is fine; the
/// point is that a long absolute path never takes over the running card, and
/// that a full private path is never turned into a display string. Short paths
/// are returned as they are.
fn shorten_path(path: &str) -> String {
    let mut components: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if components.len() <= 2 {
        return path.to_string();
    }
    let kept: Vec<&str> = components.split_off(components.len() - 2);
    format!("…/{}", kept.join("/"))
}

/// The source's platform, shown on the running card only when it is
/// authoritative: assigned by the user and recognised by this build. An
/// unassigned source has no platform to claim, and an unresolved one is not
/// presented as if it were real.
fn authoritative_platform(entry: &DatSourceEntry) -> Option<String> {
    entry
        .platform
        .as_ref()
        .filter(|_| entry.platform_is_resolved())
        .and_then(|_| entry.platform_display())
}

/// The region preference list as *authored* at `scope`: the global list, or a
/// platform override's own list (empty when that platform has no override).
fn authored_region_list(config: &DatPolicyConfig, scope: &Option<String>) -> Vec<String> {
    match scope {
        None => config.region_preferences.clone().unwrap_or_default(),
        Some(platform) => config
            .platforms
            .as_ref()
            .and_then(|overrides| overrides.get(platform))
            .and_then(|entry| entry.region_preferences.clone())
            .unwrap_or_default(),
    }
}

/// The language preference list as *authored* at `scope`.
fn authored_language_list(config: &DatPolicyConfig, scope: &Option<String>) -> Vec<String> {
    match scope {
        None => config.language_preferences.clone().unwrap_or_default(),
        Some(platform) => config
            .platforms
            .as_ref()
            .and_then(|overrides| overrides.get(platform))
            .and_then(|entry| entry.language_preferences.clone())
            .unwrap_or_default(),
    }
}

/// The list's entries by id: looking each one up in the list itself takes
/// longer than drawing them when there are thousands.
fn by_id(list: &DatSourceRegistry) -> std::collections::HashMap<&str, &DatSourceEntry> {
    list.entries()
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect()
}

/// A preference list rendered as one line for the summary, or "Any" when the
/// list is empty (an empty preference list means no preference - all regions
/// or languages are treated as equal).
fn render_preference_list(values: Vec<String>) -> String {
    if values.is_empty() {
        "Any".to_string()
    } else {
        values.join(", ")
    }
}

/// The Effective Policy Summary for one scope, derived entirely from the core
/// resolver's output - the GUI renders, it never re-resolves.
fn effective_summary_view(
    effective: &EffectiveDatPolicy,
    scope: &Option<String>,
) -> EffectivePolicySummaryView {
    let platform = match scope {
        None => "All platforms".to_string(),
        Some(id) => archivefs_core::platform::display_name_for(id).to_string(),
    };
    let source_ordering = effective
        .source_ordering
        .iter()
        .enumerate()
        .map(|(index, source)| SourceOrderRow {
            display_name: source.display_name.clone(),
            priority: source.priority,
            consulted_position: index + 1,
        })
        .collect();
    let region = render_preference_list(
        effective
            .region_preferences
            .iter()
            .map(|region| region.label().to_string())
            .collect(),
    );
    let language = render_preference_list(
        effective
            .language_preferences
            .iter()
            .map(|preference| preference.label().to_string())
            .collect(),
    );
    let source_of = vec![
        (
            "Region preference".to_string(),
            effective.scope_of[&PolicyField::Region].label().to_string(),
        ),
        (
            "Language preference".to_string(),
            effective.scope_of[&PolicyField::Language]
                .label()
                .to_string(),
        ),
        (
            "Revision policy".to_string(),
            effective.scope_of[&PolicyField::Revision]
                .label()
                .to_string(),
        ),
        (
            "Clone policy".to_string(),
            effective.scope_of[&PolicyField::Clone].label().to_string(),
        ),
        (
            "Content selection".to_string(),
            effective.scope_of[&PolicyField::Content]
                .label()
                .to_string(),
        ),
    ];
    EffectivePolicySummaryView {
        platform,
        source_ordering,
        region,
        language,
        revision: effective.revision_policy.label().to_string(),
        clone: effective.clone_policy.label().to_string(),
        content: effective.content_selection.label().to_string(),
        source_of,
    }
}

/// Groups the last validation's diagnostics by (severity, code, message),
/// accumulating per-group occurrence and affected-file counts.
///
/// The result is sorted by severity (Error, Warning, Note) then code then
/// message, so two runs over the same folder produce identical output. Occurrence
/// rows are kept bounded; the message string is cloned once per distinct type,
/// never once per occurrence. `source_id` scopes each group's stable id so the
/// open-group state can never bleed across sources.
fn group_diagnostics(source_id: &str, report: &DatValidationReport) -> Vec<DiagnosticGroupView> {
    use std::collections::{BTreeMap, BTreeSet};

    fn severity_rank(severity: DiagnosticSeverity) -> u8 {
        match severity {
            DiagnosticSeverity::Error => 0,
            DiagnosticSeverity::Warning => 1,
            DiagnosticSeverity::Note => 2,
        }
    }

    struct GroupAcc {
        severity: DiagnosticSeverity,
        occurrence_count: usize,
        affected_files: BTreeSet<String>,
        occurrences: Vec<DiagnosticOccurrenceView>,
        occurrences_truncated: bool,
    }

    // The key is ordered so the BTreeMap yields severity- then code- then
    // message-sorted groups.
    let mut groups: BTreeMap<(u8, &'static str, String), GroupAcc> = BTreeMap::new();

    for file in &report.files {
        let DatFileOutcome::Parsed { diagnostics, .. } = &file.outcome else {
            continue;
        };
        for diagnostic in diagnostics {
            let key = (
                severity_rank(diagnostic.severity),
                diagnostic.code,
                diagnostic.message.clone(),
            );
            let acc = groups.entry(key).or_insert_with(|| GroupAcc {
                severity: diagnostic.severity,
                occurrence_count: 0,
                affected_files: BTreeSet::new(),
                occurrences: Vec::new(),
                occurrences_truncated: false,
            });
            acc.occurrence_count += 1;
            acc.affected_files.insert(file.file_name.clone());
            if acc.occurrences.len() < MAX_DIAGNOSTIC_OCCURRENCES_SHOWN {
                acc.occurrences.push(DiagnosticOccurrenceView {
                    file_name: file.file_name.clone(),
                    line: diagnostic.line,
                    column: diagnostic.column,
                });
            } else {
                acc.occurrences_truncated = true;
            }
        }
    }

    groups
        .into_iter()
        .map(|((_, code, message), acc)| DiagnosticGroupView {
            severity: acc.severity,
            code,
            message: message.clone(),
            occurrence_count: acc.occurrence_count,
            affected_file_count: acc.affected_files.len(),
            occurrences: acc.occurrences,
            occurrences_truncated: acc.occurrences_truncated,
            // The id is scoped by source and severity so expanding a group on
            // one source can never leave another source's same-typed group
            // open, and a code reused at two severities cannot collide.
            id: format!(
                "{source_id}:{}:{code}:{message}",
                severity_rank(acc.severity)
            ),
        })
        .collect()
}

/// How far a running audit has got, structurally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuditPhase {
    ReadingCatalogue,
    Scanning,
    Hashing,
    Comparing,
}

impl AuditPhase {
    fn label(self) -> &'static str {
        match self {
            Self::ReadingCatalogue => "Reading catalogue",
            Self::Scanning => "Scanning",
            Self::Hashing => "Checking files",
            Self::Comparing => "Comparing",
        }
    }
}

/// The GUI-side record of a running audit's progress.
///
/// Kept off the view so the drawing function only draws. The ETA's smoothing
/// lives here because it is state across frames; the pure formatting helpers
/// stay free functions so tests can drive them without a clock. The ETA view
/// is computed at update time and cached, so a frozen run (a stall, or a run
/// being cancelled) shows the estimate it had at its last update rather than
/// one that keeps drifting as the wall clock moves.
#[derive(Debug)]
struct AuditProgressTracker {
    phase: AuditPhase,
    files_checked: u64,
    total_files: Option<u64>,
    current_path: Option<String>,
    eta: EtaEstimator,
    eta_view: EtaView,
}

impl AuditProgressTracker {
    fn new() -> Self {
        Self {
            phase: AuditPhase::ReadingCatalogue,
            files_checked: 0,
            total_files: None,
            current_path: None,
            eta: EtaEstimator::new(),
            eta_view: EtaView::None,
        }
    }

    /// Feeds one progress event. `elapsed_seconds` is the time since the run
    /// started, read by the caller so tests can supply a controlled clock.
    fn update(&mut self, event: &DatAuditProgress, elapsed_seconds: f64) {
        match event {
            DatAuditProgress::ReadingCatalogue { .. } => {
                self.phase = AuditPhase::ReadingCatalogue;
                self.files_checked = 0;
                self.total_files = None;
                self.current_path = None;
                self.eta_view = EtaView::None;
            }
            DatAuditProgress::CatalogueReady { .. } => {
                // Between phases; nothing new about files.
            }
            DatAuditProgress::Scanning {
                files_found,
                current_dir,
            } => {
                self.phase = AuditPhase::Scanning;
                self.files_checked = *files_found as u64;
                // The discovery phase does not know the total yet; an ETA is
                // impossible and none is invented.
                self.total_files = None;
                self.current_path = current_dir.clone();
                self.eta = EtaEstimator::new();
                self.eta_view = EtaView::None;
            }
            DatAuditProgress::Hashing {
                index,
                total,
                file_name,
            } => {
                self.phase = AuditPhase::Hashing;
                self.files_checked = *index as u64;
                self.total_files = Some(*total as u64);
                self.current_path = Some(file_name.clone());
                self.eta.update(*index as u64, elapsed_seconds);
                self.eta_view = self.eta.eta(*index as u64, *total as u64, elapsed_seconds);
            }
            DatAuditProgress::Comparing { files } => {
                self.phase = AuditPhase::Comparing;
                self.files_checked = *files as u64;
                self.total_files = Some(*files as u64);
                self.eta_view = EtaView::None;
            }
        }
    }

    /// The view for one frame. `elapsed_seconds` is supplied by the caller so
    /// tests do not depend on a real clock; it only feeds the elapsed label.
    fn view(&self, elapsed_seconds: u64) -> AuditProgressView {
        let percent = match self.total_files {
            Some(total) if total > 0 => format_percentage(self.files_checked, total),
            _ => None,
        };
        AuditProgressView {
            phase: self.phase.label(),
            files_checked: self.files_checked,
            total_files: self.total_files,
            current_path: self.current_path.as_deref().map(shorten_path),
            elapsed_seconds,
            percent,
            eta: self.eta_view.clone(),
        }
    }
}

/// Exponential-moving-average throughput, so the ETA does not jump from one
/// frame's speed.
#[derive(Debug, Clone, PartialEq)]
struct EtaEstimator {
    smoothed_files_per_second: Option<f64>,
    last: Option<(u64, f64)>,
}

impl EtaEstimator {
    fn new() -> Self {
        Self {
            smoothed_files_per_second: None,
            last: None,
        }
    }

    /// Feeds one sample. `elapsed_seconds` is the time since the run started.
    ///
    /// A stall (no new files between two samples) or a non-advancing clock
    /// leaves the smoothed rate untouched: the estimate freezes rather than
    /// decaying, which is what "if progress stalls, stop updating the ETA"
    /// means.
    fn update(&mut self, checked: u64, elapsed_seconds: f64) {
        if let Some((last_checked, last_elapsed)) = self.last {
            let delta_seconds = elapsed_seconds - last_elapsed;
            let delta_files = checked.saturating_sub(last_checked) as f64;
            if delta_seconds > 0.0 && delta_files > 0.0 {
                let rate = delta_files / delta_seconds;
                self.smoothed_files_per_second = Some(match self.smoothed_files_per_second {
                    Some(previous) => {
                        ETA_SMOOTHING_ALPHA * rate + (1.0 - ETA_SMOOTHING_ALPHA) * previous
                    }
                    None => rate,
                });
            }
        }
        self.last = Some((checked, elapsed_seconds));
    }

    /// The ETA for the current position, applying the confidence gates.
    fn eta(&self, checked: u64, total: u64, elapsed_seconds: f64) -> EtaView {
        let Some(rate) = self.smoothed_files_per_second else {
            return EtaView::None;
        };
        if checked < ETA_MIN_FILES || elapsed_seconds < ETA_MIN_SECONDS {
            return EtaView::Estimating;
        }
        if rate <= 0.0 || total <= checked {
            // Nothing left to estimate, or no forward movement.
            return EtaView::None;
        }
        let seconds_remaining = ((total - checked) as f64 / rate).ceil() as u64;
        EtaView::About { seconds_remaining }
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// One source's cached coverage read: the raw core result (or the database
/// error), plus the pages of missing canonical identities already fetched.
struct CoverageCacheEntry {
    result: Result<CoverageCoreOutcome, String>,
    /// Accumulated pages of missing canonical identities, in order.
    missing_names: Vec<String>,
    /// The offset the next `missing_dat_canonical_identities` page starts
    /// at.
    missing_next_offset: u32,
    /// Whether the last page returned a full `MISSING_PAGE_SIZE` (so more
    /// may exist).
    missing_has_more: bool,
}

/// The core coverage struct a read produced, tagged by unit so the GUI
/// never feeds an Arcade result into the canonical-entry view.
enum CoverageCoreOutcome {
    Canonical(Box<archivefs_core::dat::coverage::PlatformDatCoverage>),
    Arcade(Box<archivefs_core::dat::coverage::ArcadeDatSetCoverage>),
}

/// The catalogues whose results are being marked, and the answer to come.
type MarkingStale = (Vec<String>, Receiver<Result<(), String>>);

pub(crate) struct DatSourcesPageState {
    custom: custom::Controller,
    libretro: libretro_card::Controller,
    auto_card: auto_card::Controller,
    config_path: PathBuf,
    /// Dedicated configuration and storage for explicitly managed DATs. This
    /// remains wholly separate from the user-local DAT registry above.
    managed_config_path: PathBuf,
    managed_root: PathBuf,
    managed_sources: ManagedDatSources,
    managed_load_error: Option<String>,
    managed_action_error: Option<String>,
    managed_statuses: kept::Counted<BTreeMap<String, ManagedDatStatusView>>,
    managed_job: Option<RunningManagedDatJob>,
    update_all: update_all::Coordinator,
    status_counts: status::Counter,
    update_health: update_health::Coordinator,
    /// Persisted, user-selected local TOSEC release packs. This is wholly
    /// separate from both the local DAT registry and managed remote sources.
    tosec_packs_path: PathBuf,
    tosec_packs: tosec_packs::TosecPacks,
    tosec_load_error: Option<String>,
    tosec_action_error: Option<String>,
    tosec_last_apply: Option<TosecApplyView>,
    tosec_managed_staged: Option<TosecManagedCandidate>,
    /// The person asked to use this pack; it is being prepared for that.
    use_when_prepared: Option<String>,
    /// Ticks changed since the prepared catalogues were chosen.
    ticks_changed: bool,
    #[cfg(test)]
    adds_by_itself: bool,
    tosec_managed_preview: Option<TosecManagedPreviewView>,
    tosec_managed_error: Option<String>,
    tosec_managed_view: TosecManagedLifecycleView,
    /// The view above is being read again.
    tosec_managed_reading: Option<Receiver<TosecManagedLifecycleView>>,
    no_intro_selected_pack: Option<PathBuf>,
    /// The file or folder the prepared pack was read from in this session.
    no_intro_staged_from: Option<PathBuf>,
    /// The pack being read is used straight away when that is certain.
    no_intro_one_press: bool,
    no_intro_question: Option<String>,
    no_intro_replaced: bool,
    no_intro_staged: Option<NoIntroPackInspection>,
    no_intro_staged_comparison: Option<NoIntroPackComparison>,
    no_intro_delta: Option<NoIntroPackDelta>,
    no_intro_installed: Option<NoIntroPackInspection>,
    no_intro_check: Option<std::sync::mpsc::Receiver<no_intro_check::Saved>>,
    /// Shared with the view: it lists every catalogue of the pack.
    no_intro_status:
        Option<Arc<archivefs_core::identity_source::no_intro::ManagedNoIntroStatusReport>>,
    no_intro_status_error: Option<String>,
    no_intro_action_error: Option<String>,
    no_intro_import_status: Option<NoIntroPackImportStatus>,
    /// Existing EmuWiz catalogue to enrich after a completed audit. Absent
    /// in injected tests and when no catalogue exists.
    database_path: Option<PathBuf>,
    native_verification_busy: bool,
    /// What is on disk, as last read or last written.
    saved: DatSourceRegistry,
    /// A background check of never-checked catalogues, started after a
    /// download, update or import finished. Sends once when it is done.
    catalogue_check: Option<CatalogueCheck>,
    /// A catalogue the person just imported by hand, kept only while its
    /// check runs: when the check passes it is saved, so it is usable at
    /// once with no Save or Validate step.
    import_autosave: Option<String>,
    /// The catalogue imported by hand last, so the page can say which system
    /// it was given, or ask for one.
    last_import: Option<String>,
    /// Lists EmuWiz added by itself for the library, and what became of them.
    added_lists: Vec<String>,
    put_back: Vec<put_back::PutBack>,
    /// The last background-check count this page has taken up.
    seen_check_generation: u64,
    /// Changes workers made to the saved list, not taken up yet.
    list_changes: Vec<archivefs_core::dat::sources::ListChange>,
    /// The worker that makes them is not done.
    more_list_changes: bool,
    /// Some were taken up, and identification has not been told.
    list_changed: bool,
    /// The exact file `saved` was read from or written as. Every save is
    /// refused unless the file still holds it, so an edit made elsewhere is
    /// never silently overwritten. `None` when the file could not be read.
    saved_revision: Option<DatSourcesRevision>,
    /// Outcome of the last apply or undo.
    recognition_message: Option<Result<String, String>>,
    recognition_checks_finished: u32,
    arcade_setup_pending: bool,
    /// What the user has edited but not yet saved.
    draft: DatSourceRegistry,
    load_error: Option<String>,
    load_problems: Vec<String>,
    save_state: DatSaveState,
    platform_assignment: Option<Result<String, String>>,
    /// The systems last set for many catalogues at once, with their Undo.
    suggested: suggested::Suggested,
    system_tallies:
        Option<std::sync::Arc<std::collections::BTreeMap<String, crate::gui_v2::Tally>>>,
    /// Results of catalogues taken back, being marked for another check.
    marking_stale: Vec<MarkingStale>,
    /// The results of these are being carried over to the lists just saved;
    /// `carry_next` were saved meanwhile.
    carrying: Option<MarkingStale>,
    carry_next: std::collections::BTreeSet<String>,
    /// The list being saved is an earlier one put back.
    taking_back: bool,
    /// To be marked when that is done: carrying over takes marks off.
    mark_next: std::collections::BTreeSet<String>,
    /// Whether EmuWiz was told not to set a system by itself, for each
    /// catalogue the person chose one for. Undo puts it back.
    declined_before_choice: BTreeMap<String, bool>,
    save_results: BTreeMap<(DatSaveOperation, String), DatSaveResult>,
    /// Sources validated this session whose next step, an Audit, has not run
    /// yet. Only used to point at that step; nothing runs automatically.
    validated_awaiting_audit: kept::Counted<BTreeSet<String>>,
    action_error: Option<String>,
    /// The last validation report for each source, this session.
    validations: kept::Counted<BTreeMap<String, DatValidationReport>>,
    /// On-demand DAT coverage reads, keyed by source id. Populated only
    /// when the user expands a source's coverage panel; each value is one
    /// bounded read of the authoritative core aggregation plus the pages
    /// of missing identities the user has scrolled to. Never recomputed
    /// here, never involves a DAT parse / ROM / hash / audit.
    coverage_cache: kept::Counted<BTreeMap<String, CoverageCacheEntry>>,
    /// The grouped diagnostics for each validated source, derived once when the
    /// report lands and cached so the per-frame view rebuild does not re-group
    /// thousands of diagnostics. Kept in lockstep with `validations`.
    diagnostic_groups: kept::Counted<BTreeMap<String, Vec<DiagnosticGroupView>>>,
    /// The final tally of the last completed (or cancelled) "Validate all"
    /// run, this session. `None` until one has run at least once, and reset
    /// to `None` at the start of the next run and on Revert.
    last_validate_all_summary: Option<ValidateAllSummary>,
    audit: Option<Box<DatAuditOutcome>>,
    audit_error: Option<String>,
    /// What the last audit skipped on remote storage, and how to run that
    /// audit again with those files once the person confirmed them.
    remote_offer: Option<RemoteCount>,
    last_audit_run: Option<AuditRun>,
    /// How long the most recent completed audit took, read from the job's start
    /// instant when its result arrived. `None` until an audit completes.
    audit_elapsed_seconds: Option<u64>,
    job: Option<RunningJob>,
    mame_replacement_job: Option<RunningMameReplacementJob>,
    /// A TOSEC pack import/staging running on its own worker thread.
    tosec_job: Option<tosec_job::RunningTosecJob>,
    /// Asks whether a pack's drive answers; only the import worker waits.
    storage: archivefs_core::source_availability::StorageWatch,
    /// Size and time of the catalogue files, for the page to show.
    file_looks: file_looks::FileLooks,
    keeper: std::cell::RefCell<kept::Keeper>,
    /// The once-per-session look at Downloads for a freshly downloaded pack.
    pack_detect: Option<Receiver<pack_autodetect::FoundAtStart>>,
    pack_detect_started: bool,
    /// Automatic catalogues were just switched on, so the look is due again.
    pack_look_wanted: Option<egui::Context>,
    /// The same for the lists EmuWiz downloads itself.
    automatic_turned_on: bool,
    /// The library change the left-off catalogues were last reconciled for.
    pack_reconcile_seen: u64,
    pack_reconcile: Option<Receiver<pack_autodetect::Reconciled>>,
    /// The running check is of a pack just imported into a saved list: its
    /// results are saved when it ends.
    pack_checks_autosave: bool,
    pack_detect_pending: Vec<archivefs_core::dat::pack_detect::DetectedPack>,
    mame_replacement_candidate: Option<MameReplacementCandidate>,
    /// Decides whether a symlinked ROM may be followed while hashing, exactly
    /// as it does everywhere else in the build.
    trusted: TrustedRoots,
    library_folders: Vec<PathBuf>,
    limits: DatLimits,
    /// The DAT matching policy scope being edited and inspected. `None` is the
    /// global scope; a value is a canonical platform id. Persisted nowhere - it
    /// only decides which preferences the policy section reads and writes.
    policy_scope: Option<String>,
    /// The read-only rename plan derived from the latest audit.
    rename_plan: Option<RenamePlan>,
    /// Why the plan could not be produced, when it could not.
    rename_plan_error: Option<String>,
    /// Monotonically increasing audit generation. Each audit start bumps it;
    /// a result carrying an older generation is a stale plan and is dropped.
    audit_generation: u64,
    /// Set when a current audit has had a chance to enrich the catalogue; the
    /// shell consumes it to reload Library metadata once.
    identity_enrichment_completed: bool,
    /// Bumped each time an audit's results are saved, so a host with its own
    /// library (GUI v2) can notice and reload without competing for the
    /// one-shot flag above.
    identity_enrichment_generation: u64,
    identity_enrichment: Option<Box<archivefs_core::PlatformIdentityEnrichmentSummary>>,
    /// Platform Corrections preview, selection, Apply and Undo.
    platform_corrections: platform_corrections_panel::PlatformCorrectionsState,
    /// Session-only review decisions, keyed by source path. Recording one
    /// never touches a file; nothing here persists them (deferral documented).
    review_decisions: BTreeMap<String, ReviewDecision>,
    /// The durable transaction journal directory.
    transaction_dir: PathBuf,
    /// Set when the data folder (and so the journal folder) could not be
    /// resolved, for example two existing setups. Every journal read or write
    /// on this page then refuses with this text; there is no fallback folder.
    journal_dir_unavailable: Option<String>,
    /// The transaction built at review time, awaiting confirmation.
    apply_review: Option<archivefs_core::dat::rename_apply::RenameTransaction>,
    /// 7z and RAR archives among the approved rows: they keep their file name,
    /// so they are not in the review's transaction; shown as rows saying so.
    apply_kept: Vec<(String, &'static str)>,
    /// The approved source paths the review was built from.
    apply_approved: std::collections::BTreeSet<String>,
    /// The last apply outcome (worker result).
    apply_outcome: Option<ApplyOutcome>,
    apply_error: Option<String>,
    /// Whether the safe-subset option is offered after an AbortAll conflict.
    subset_available: bool,
    apply_running: bool,
    rollback_running: bool,
    rollback_result: Option<RollbackResult>,
    rollback_error: Option<String>,
    resume_running: bool,
    resume_result: Option<ExactResumeOutcome>,
    resume_error: Option<String>,
    /// The apply/rollback worker.
    apply_job: Option<ApplyJob>,
    /// Transactions found on disk that are still actionable: settled `Applied`
    /// batches (eligible for rollback after a restart) and interrupted batches
    /// (offered for crash recovery). `RolledBack` journals are neither.
    recovery_transactions: Vec<archivefs_core::dat::rename_apply::RenameTransaction>,
    /// Cleanup classification of `recovery_transactions`, computed once per
    /// journal load and off the window thread (see `RecoveryCleanupChecks`).
    recovery_cleanup: RecoveryCleanupChecks,
    /// What the journal folder looked like when the recovery list was last
    /// read, and when it was last looked at (see `refresh_recovery_if_changed`).
    recovery_stamp: Option<u64>,
    recovery_stamp_checked: Option<std::time::Instant>,
    /// The records being read on a worker (see `read_recovery_apart`).
    recovery_read: Option<std::sync::mpsc::Receiver<RecoveryRecords>>,
    earlier_renames: EarlierRenames,
    /// The error from the last failed attempt to persist a "Leave
    /// untouched" resolution to a journal (disk I/O, an unreadable
    /// journal, …). `None` on success or before any attempt.
    recovery_resolution_error: Option<String>,
    /// Transaction ids dismissed from Quick Rename's own "View
    /// recovery/history" list via "Hide settled history". Deliberately
    /// session-only and deliberately *not* used for "Leave untouched"
    /// (that is now a durable, per-transaction `recovery_resolution` on the
    /// journal itself - see `handle_recovery_choice` and
    /// `RenameTransaction::needs_attention`): "Hide settled history" is a
    /// temporary display preference about already-settled, already-safe
    /// history, not a decision about an unresolved transaction, and the two
    /// must not be conflated. Filtered out of `recovery_transactions` on
    /// every reload so the hide sticks for the rest of this session
    /// (`refresh_recovery` reloads from disk on every poll and would
    /// otherwise re-surface it next frame).
    dismissed_recovery_ids: std::collections::BTreeSet<String>,
    /// Durable visibility-only archive state shared with Repair History. It
    /// never rewrites transaction journals or touches game files.
    recovery_archive_state: RecoveryHistoryState,
    recovery_archive_error: Option<String>,
    recovery_archive_confirm: Option<Vec<String>>,
    recovery_archive_outcome: Option<ArchiveRecoveryOutcome>,
    /// History & Logs records produced by apply/rollback outcomes, drained by
    /// the shell. No private paths are included.
    history_records: Vec<RenameHistoryRecord>,
}

impl DatSourcesPageState {
    /// Loads the registry, falling back to an empty one when the file is absent.
    ///
    /// A parse failure is surfaced rather than swallowed, and saving is refused
    /// while it stands: writing an empty registry over a file that failed to
    /// parse would destroy content the user may still want to fix by hand.
    pub(crate) fn load(
        config_path: PathBuf,
        library_folders: Vec<PathBuf>,
        trusted: TrustedRoots,
    ) -> Self {
        Self::load_with_journal_resolver(
            config_path,
            library_folders,
            trusted,
            archivefs_core::dat::rename_apply::default_rename_transaction_dir,
        )
    }

    /// [`Self::load`] with only the journal-folder resolver injected, so a
    /// test can drive the production load path with a resolver that fails
    /// (for example two existing setups) without setting environment
    /// variables. Everything else is exactly what `load` does, including the
    /// other app-folder lookups (read only; the GUI test binary runs them in
    /// its private HOME/XDG, see `install_test_environment!`).
    fn load_with_journal_resolver<E: std::fmt::Display>(
        config_path: PathBuf,
        library_folders: Vec<PathBuf>,
        trusted: TrustedRoots,
        resolve_journal_dir: impl FnOnce() -> Result<PathBuf, E>,
    ) -> Self {
        // No fallback folder (it used to be the shared temp folder): when the
        // data folder cannot be resolved the page refuses every journal action.
        let transaction_dir = resolve_journal_dir().map_err(|error| error.to_string());
        let managed_config_path = default_managed_dat_sources_config_path()
            .unwrap_or_else(|_| config_path.with_file_name("managed_dat_sources.toml"));
        let managed_root =
            managed_dat_root().unwrap_or_else(|_| config_path.with_file_name("managed-dats"));
        let mut state = Self::load_with_resolved_transaction_dir(
            config_path,
            library_folders,
            trusted,
            transaction_dir,
            managed_config_path,
            managed_root,
            RenameRecords::WithTheFirstPoll,
        );
        state.start_no_intro_check();
        state
    }

    /// [`Self::load`] with the rename-transaction journal directory injected,
    /// so tests never read or write the real home directory.
    // Only the test suite constructs a page this way; the production entry
    // point is [`Self::load`]. Kept out of `#[cfg(test)]` so the rustdoc
    // link above still resolves.
    #[allow(dead_code)]
    pub(crate) fn load_with_transaction_dir(
        config_path: PathBuf,
        library_folders: Vec<PathBuf>,
        trusted: TrustedRoots,
        transaction_dir: PathBuf,
    ) -> Self {
        // Tests and injected callers stay entirely inside their supplied
        // registry location rather than reading the real app configuration.
        let managed_config_path = config_path.with_file_name("managed_dat_sources.toml");
        let managed_root = config_path.with_file_name("managed-dats");
        Self::load_with_transaction_dir_and_managed_paths(
            config_path,
            library_folders,
            trusted,
            transaction_dir,
            managed_config_path,
            managed_root,
        )
    }

    /// Testable/injected variant with dedicated managed config and object
    /// roots. It performs local reads only; it never starts a network action.
    pub(crate) fn load_with_transaction_dir_and_managed_paths(
        config_path: PathBuf,
        library_folders: Vec<PathBuf>,
        trusted: TrustedRoots,
        transaction_dir: PathBuf,
        managed_config_path: PathBuf,
        managed_root: PathBuf,
    ) -> Self {
        Self::load_with_resolved_transaction_dir(
            config_path,
            library_folders,
            trusted,
            Ok(transaction_dir),
            managed_config_path,
            managed_root,
            RenameRecords::Now,
        )
    }

    /// The constructor every load goes through. `Err` (the data folder could
    /// not be resolved) reads no journal folder at all and makes every
    /// journal action refuse; see `journal_dir_unavailable`.
    fn load_with_resolved_transaction_dir(
        config_path: PathBuf,
        library_folders: Vec<PathBuf>,
        trusted: TrustedRoots,
        transaction_dir: Result<PathBuf, String>,
        managed_config_path: PathBuf,
        managed_root: PathBuf,
        records: RenameRecords,
    ) -> Self {
        let (transaction_dir, journal_dir_unavailable) = match transaction_dir {
            Ok(dir) => (dir, None),
            Err(error) => (
                PathBuf::new(),
                archivefs_core::dat::rename_apply::journal::journal_dir_or_refusal::<String>(Err(
                    error,
                ))
                .err(),
            ),
        };
        let mut load_error = None;
        let mut load_problems = Vec::new();
        let mut saved_revision = None;
        let saved = match load_dat_sources_config_with_revision(&config_path) {
            Ok((config, revision)) => {
                let (registry, problems) = DatSourceRegistry::from_config(&config);
                load_problems = problems;
                saved_revision = Some(revision);
                registry
            }
            Err(error) => {
                load_error = Some(error.to_string());
                DatSourceRegistry::new()
            }
        };
        let suggested = suggested::Suggested::load(&config_path);
        let draft = saved.clone();
        let (managed_sources, managed_load_error) =
            match load_managed_dat_sources_from(&managed_config_path) {
                Ok(sources) => (sources, None),
                Err(error) => (ManagedDatSources::new(), Some(error.to_string())),
            };
        // Keep injected/test pages inside the supplied configuration tree;
        // production callers pass the normal app-owned default path above.
        let tosec_packs_path = if managed_config_path
            == default_managed_dat_sources_config_path()
                .unwrap_or_else(|_| config_path.with_file_name("managed_dat_sources.toml"))
        {
            default_tosec_packs_path()
                .unwrap_or_else(|_| config_path.with_file_name("tosec_release_packs.json"))
        } else {
            config_path.with_file_name("tosec_release_packs.json")
        };
        let (tosec_packs, tosec_load_error) = match load_tosec_packs(&tosec_packs_path) {
            Ok(packs) => (packs, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        // The durable journal directory and any transactions found in it that
        // are still actionable: settled `Applied` batches offered for rollback
        // and interrupted batches offered for explicit crash recovery. Uses
        // the exact same reconciliation `refresh_recovery` applies to an
        // already-running page, so a transaction rediscovered after a
        // restart can never disagree with one the page had open the whole
        // time - see `load_reconciled_recovery_transactions`.
        let read_now = records == RenameRecords::Now && journal_dir_unavailable.is_none();
        let mut recovery_transactions = if !read_now {
            Vec::new()
        } else {
            Self::load_reconciled_recovery_transactions(&transaction_dir)
        };
        let (recovery_archive_state, recovery_archive_error) = if !read_now {
            (RecoveryHistoryState::default(), None)
        } else {
            match load_recovery_history_state(&transaction_dir) {
                Ok(state) => (state, None),
                Err(error) => (RecoveryHistoryState::default(), Some(error)),
            }
        };
        recovery_transactions.retain(|transaction| {
            !recovery_archive_state
                .archived_transaction_ids
                .contains(&transaction.transaction_id)
        });
        // A replace-in-place update journalled in an earlier session can still
        // be undone after a restart.
        let pack_undo_available =
            archivefs_core::dat::tosec_release_pack::latest_pack_update_journal(&config_path)
                .is_some();
        let mut state = Self {
            custom: custom::Controller::default(),
            libretro: libretro_card::Controller::default(),
            auto_card: auto_card::Controller::default(),
            config_path,
            managed_config_path,
            managed_root,
            managed_sources,
            managed_load_error,
            managed_action_error: None,
            managed_statuses: Default::default(),
            managed_job: None,
            status_counts: Default::default(),
            update_all: update_all::Coordinator {
                pack_undo_available,
                attempts: archivefs_core::dat::tosec_release_pack::attempts::load(
                    &tosec_packs_path,
                ),
                ..Default::default()
            },
            update_health: update_health::Coordinator::default(),
            tosec_packs_path,
            tosec_packs: tosec_packs.into(),
            tosec_load_error,
            tosec_action_error: None,
            tosec_last_apply: None,
            tosec_managed_staged: None,
            use_when_prepared: None,
            ticks_changed: false,
            #[cfg(test)]
            adds_by_itself: false,
            tosec_managed_preview: None,
            tosec_managed_error: None,
            tosec_managed_view: TosecManagedLifecycleView::empty(),
            tosec_managed_reading: None,
            no_intro_selected_pack: None,
            no_intro_staged_from: None,
            no_intro_one_press: false,
            no_intro_question: None,
            no_intro_replaced: false,
            no_intro_staged: None,
            no_intro_staged_comparison: None,
            no_intro_delta: None,
            no_intro_installed: None,
            no_intro_check: None,
            no_intro_status: None,
            no_intro_status_error: None,
            no_intro_action_error: None,
            no_intro_import_status: None,
            database_path: None,
            native_verification_busy: false,
            coverage_cache: Default::default(),
            saved,
            saved_revision,
            recognition_message: None,
            recognition_checks_finished: 0,
            arcade_setup_pending: false,
            draft,
            load_error,
            load_problems,
            save_state: DatSaveState::Idle,
            platform_assignment: None,
            declined_before_choice: BTreeMap::new(),
            suggested,
            system_tallies: None,
            marking_stale: Vec::new(),
            carrying: None,
            carry_next: Default::default(),
            taking_back: false,
            mark_next: Default::default(),
            save_results: BTreeMap::new(),
            validated_awaiting_audit: Default::default(),
            action_error: None,
            validations: Default::default(),
            diagnostic_groups: Default::default(),
            last_validate_all_summary: None,
            catalogue_check: None,
            import_autosave: None,
            last_import: None,
            added_lists: Vec::new(),
            put_back: Vec::new(),
            seen_check_generation: 0,
            list_changes: Vec::new(),
            more_list_changes: false,
            list_changed: false,
            audit: None,
            audit_error: None,
            remote_offer: None,
            last_audit_run: None,
            audit_elapsed_seconds: None,
            job: None,
            mame_replacement_job: None,
            tosec_job: None,
            storage: archivefs_core::source_availability::StorageWatch::shared().clone(),
            file_looks: Default::default(),
            keeper: Default::default(),
            pack_detect: None,
            pack_detect_started: false,
            pack_look_wanted: None,
            automatic_turned_on: false,
            pack_reconcile_seen: 0,
            pack_reconcile: None,
            pack_checks_autosave: false,
            pack_detect_pending: Vec::new(),
            mame_replacement_candidate: None,
            trusted,
            library_folders,
            limits: DatLimits::default(),
            policy_scope: None,
            rename_plan: None,
            rename_plan_error: None,
            audit_generation: 0,
            identity_enrichment_completed: false,
            identity_enrichment_generation: 0,
            identity_enrichment: None,
            platform_corrections: Default::default(),
            review_decisions: BTreeMap::new(),
            transaction_dir,
            journal_dir_unavailable: journal_dir_unavailable.clone(),
            apply_review: None,
            apply_kept: Vec::new(),
            apply_approved: std::collections::BTreeSet::new(),
            apply_outcome: None,
            // Shown as soon as the page opens, not only when an action is
            // refused.
            apply_error: journal_dir_unavailable,
            subset_available: false,
            apply_running: false,
            rollback_running: false,
            rollback_result: None,
            rollback_error: None,
            resume_running: false,
            resume_result: None,
            resume_error: None,
            apply_job: None,
            recovery_transactions,
            recovery_cleanup: RecoveryCleanupChecks::default(),
            recovery_read: None,
            earlier_renames: if records == RenameRecords::Now {
                EarlierRenames::Known
            } else {
                EarlierRenames::NotReadYet
            },
            recovery_stamp: None,
            recovery_stamp_checked: None,
            recovery_resolution_error: None,
            dismissed_recovery_ids: std::collections::BTreeSet::new(),
            recovery_archive_state,
            recovery_archive_error,
            recovery_archive_confirm: None,
            recovery_archive_outcome: None,
            history_records: Vec::new(),
        };
        state.refresh_tosec_managed_view();
        state
    }

    pub(crate) fn with_database_path(mut self, database_path: Option<PathBuf>) -> Self {
        self.database_path = database_path.filter(|path| path.is_file());
        // What EmuWiz was closed over the last time.
        let to_mark = self.suggested.still_to_mark();
        let left = self.suggested.still_to_carry();
        if !left.is_empty() {
            self.carry_results_over_in_background(left);
        }
        if !to_mark.is_empty() {
            self.mark_results_stale_in_background(to_mark);
        }
        self
    }

    /// The running app computes recovery-journal cleanup states on a worker so
    /// drawing never waits on game files; tests keep the immediate answer.
    pub(crate) fn with_background_recovery_checks(mut self) -> Self {
        self.recovery_cleanup.background = true;
        self
    }

    pub(crate) fn identity_enrichment_generation(&self) -> u64 {
        self.identity_enrichment_generation
    }

    pub(crate) fn take_identity_enrichment_completed(&mut self) -> bool {
        std::mem::take(&mut self.identity_enrichment_completed)
    }

    /// How many sources are registered on disk, right now - what Home
    /// shows once this page has been visited this session. Reads `saved`,
    /// not `draft`: an unsaved edit should not change what Home reports.
    pub(crate) fn registered_source_count(&self) -> usize {
        self.saved.len()
    }

    /// Whether the draft differs from what is on disk.
    ///
    /// Compared as serialised configuration, because that is exactly what a
    /// save would write: an edit that round-trips to the same document is
    /// genuinely not a change.
    /// After a download, update or import finishes, checks the catalogues
    /// nobody has checked yet, so nobody has to press Validate. Runs the
    /// shared pass on a worker (never this thread) against this page's own
    /// list, and only for catalogues whose file exists. The pass saves under
    /// the list's revision check, so it never overwrites a newer change.
    pub(super) fn start_catalogue_check(&mut self) {
        self.try_catalogue_check(1);
    }

    fn try_catalogue_check(&mut self, attempt: u8) {
        if let Some(check) = self.catalogue_check.as_mut() {
            // It may have read the list before the newest came to it.
            check.again = Some(check.cancel.load(Ordering::Relaxed));
            return;
        }
        if self.load_error.is_some() {
            return;
        }
        let path = self.config_path.clone();
        let database_path = self.database_path.clone();
        let automatic = self.automatic_catalogues_path();
        let limits = self.limits;
        let (sender, finished) = std::sync::mpsc::channel();
        let numbers: Arc<(AtomicUsize, AtomicUsize)> = Default::default();
        let cancel = Arc::new(AtomicBool::new(false));
        self.catalogue_check = Some(CatalogueCheck {
            finished,
            numbers: numbers.clone(),
            cancel: cancel.clone(),
            attempt,
            again: None,
        });
        std::thread::spawn(move || {
            let checked = archivefs_core::dat::sources::auto_validate::check_catalogues(
                &path,
                limits,
                &cancel,
                &mut |_, done, total| {
                    numbers.0.store(done, Ordering::Relaxed);
                    numbers.1.store(total, Ordering::Relaxed);
                },
            )
            .unwrap_or_default();
            // Only what a catalogue says about itself makes its system
            // certain, so the systems are set now and not before.
            let reconciled = match automatic {
                Some(automatic) if checked.checked_any() && !checked.not_saved => {
                    pack_autodetect::reconcile_catalogues(
                        &automatic,
                        &path,
                        database_path.as_deref(),
                    )
                }
                _ => Default::default(),
            };
            let _ = sender.send((checked, reconciled));
        });
    }

    /// When the check is done, takes up what it saved and lets identification
    /// look again, unless the page has unsaved edits of its own (those are
    /// never replaced).
    fn poll_catalogue_check(&mut self) -> bool {
        // The answer waits while other work changes the list.
        if self.is_busy() {
            return false;
        }
        let Some(check) = self.catalogue_check.as_ref() else {
            return false;
        };
        let answer = check.finished.try_recv();
        if matches!(answer, Err(std::sync::mpsc::TryRecvError::Empty)) {
            return false;
        }
        let (attempt, stopped) = (check.attempt, check.cancel.load(Ordering::Relaxed));
        // A cancel after the last request is meant for that one too.
        let again = check.again.is_some_and(|earlier| earlier || !stopped);
        self.catalogue_check = None;
        let (checked, reconciled) = answer.unwrap_or_default();
        if checked.not_saved && !stopped && attempt < 3 {
            // The list was changed meanwhile: once more, with the new one.
            self.try_catalogue_check(attempt + 1);
            return true;
        }
        if !self.is_dirty() && !self.take_reconciled(&reconciled) {
            let signalled = self.identity_enrichment_generation;
            self.reload_setup();
            if checked.checked_any() && !checked.not_saved {
                self.signal_identification_since(signalled);
            }
        }
        if again {
            self.try_catalogue_check(1);
        }
        true
    }

    /// Where the choices for automatic catalogues are kept. Page tests never
    /// read the person's: theirs count only when a test wrote them.
    pub(super) fn automatic_catalogues_path(&self) -> Option<PathBuf> {
        if cfg!(test) {
            let path = self.config_path.with_file_name("auto_catalogues.json");
            return path.exists().then_some(path);
        }
        archivefs_core::dat::auto_catalogues::default_state_path().ok()
    }

    pub(crate) fn is_dirty(&self) -> bool {
        // Equal lists, the usual case, need no copy of either.
        self.draft.revision() != self.saved.revision()
            && self.draft != self.saved
            && self.draft.to_config() != self.saved.to_config()
    }

    /// Whether a background job is running.
    /// The last "Use for this system" save result, taken once.
    pub(crate) fn take_platform_assignment(&mut self) -> Option<Result<String, String>> {
        self.platform_assignment.take()
    }

    /// Asks for the next frame after a `poll`. A running job, which can take
    /// half an hour, is looked at ten times a second, not at the screen's rate.
    pub(crate) fn look_again(&self, context: &egui::Context, changed: bool) {
        let reading = self.catalogue_check.is_some()
            || self.tosec_managed_reading.is_some()
            || !self.marking_stale.is_empty()
            || self.recovery_read.is_some();
        if self.is_busy() || reading || self.file_looks.is_looking() {
            context.request_repaint_after(std::time::Duration::from_millis(100));
        } else if changed {
            context.request_repaint();
        }
    }

    /// Results are being carried over to lists just saved, or marked: until
    /// then a check would read games again whose results still hold.
    pub(crate) fn results_are_moving(&self) -> bool {
        self.carrying.is_some()
            || !self.carry_next.is_empty()
            || !self.mark_next.is_empty()
            || !self.marking_stale.is_empty()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.job.is_some()
            || self.native_verification_busy
            || self.mame_replacement_job.is_some()
            || self.tosec_job.is_some()
            || self.apply_job.is_some()
            || self.managed_job.is_some()
            || self.update_health.job.is_some()
            || self.update_all.job.is_some()
            || self.status_counts.putting_back()
    }

    pub(crate) fn background_activity(&self) -> Option<DatBackgroundActivity> {
        if self.update_all.job.is_some() {
            return Some(DatBackgroundActivity {
                title: "Updating catalogues",
                detail: "Checking and updating every catalogue, one at a time.".into(),
                cancel: None,
            });
        }
        if self.update_health.job.is_some() {
            return Some(DatBackgroundActivity {
                title: "Checking DAT updates",
                detail: "Checking installed providers serially; no catalogues are replaced.".into(),
                cancel: None,
            });
        }
        if let Some(job) = &self.job {
            return Some(DatBackgroundActivity {
                title: match job.kind {
                    JobKind::Validate | JobKind::ValidateAll => "Validating DAT",
                    JobKind::Audit => "Rechecking library",
                },
                detail: job.latest.clone(),
                cancel: matches!(job.kind, JobKind::Audit | JobKind::ValidateAll)
                    .then(|| job.cancel.clone()),
            });
        }
        if let Some(job) = &self.tosec_job {
            return Some(DatBackgroundActivity {
                title: "Preparing catalogues",
                detail: job.detail.clone(),
                cancel: job.cancel.clone(),
            });
        }
        if let Some(check) = &self.catalogue_check {
            let (done, total) = check.numbers();
            return Some(DatBackgroundActivity {
                title: "Reading new catalogues",
                detail: format!("{done} of {total}"),
                cancel: Some(check.cancel.clone()),
            });
        }
        if let Some(job) = &self.mame_replacement_job {
            return Some(DatBackgroundActivity {
                title: "Checking replacement DAT",
                detail: format!("Validating candidate for {}", job.source_id),
                cancel: None,
            });
        }
        if let Some(job) = &self.managed_job {
            let status = self
                .managed_statuses
                .get(&managed_source_key(&job.source_id));
            return Some(DatBackgroundActivity {
                title: if matches!(status, Some(ManagedDatStatusView::Updating)) {
                    "Updating verification data"
                } else {
                    "Checking verification data"
                },
                detail: job.source_id.to_string(),
                cancel: None,
            });
        }
        if self.results_are_moving() {
            return Some(DatBackgroundActivity {
                title: "Keeping your verified games",
                detail: "Carrying saved results over to the new catalogues. No game is read."
                    .into(),
                cancel: None,
            });
        }
        if self.apply_running {
            return Some(DatBackgroundActivity {
                title: "Applying verified renames",
                detail: "Writing the approved transaction and its recovery journal.".to_string(),
                cancel: None,
            });
        }
        if self.rollback_running || self.resume_running {
            return Some(DatBackgroundActivity {
                title: "Restoring verification history",
                detail: "Using the existing transaction journal.".to_string(),
                cancel: None,
            });
        }
        None
    }

    pub(crate) fn background_error(&self) -> Option<String> {
        self.managed_action_error
            .clone()
            .or_else(|| self.audit_error.clone())
            .or_else(|| self.apply_error.clone())
            .or_else(|| self.rollback_error.clone())
            .or_else(|| self.resume_error.clone())
            .or_else(|| self.action_error.clone())
    }

    /// Signals cancellation and immediately forgets the running job, whatever
    /// it targets.
    ///
    /// Dropping `self.job` drops the channel's receiving end, so any message
    /// the worker later sends - including one already in flight - fails
    /// silently on the sending side (every send in this module is `let _ =
    /// sender.send(...)`) rather than being read by a future `poll()`. That is
    /// what makes this safe to call even though the worker thread itself is
    /// not joined: it keeps running to whatever its own bound is (a parse
    /// bounded by `DatLimits`, or an audit that now observes `cancel`), but
    /// nothing it produces can reach page state again.
    fn abandon_running_job(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// [`Self::abandon_running_job`], but only when the running job targets
    /// `id` - so removing one source does not cancel an audit or validation
    /// legitimately running against a different one.
    fn abandon_job_for(&mut self, id: &str) {
        if self.job.as_ref().is_some_and(|job| job.source_id == id) {
            self.abandon_running_job();
        }
    }

    /// Drains whatever the worker has sent since the last frame.
    ///
    /// Called before [`Self::view`] so the view stays a pure function of state.
    /// Returns true when something arrived, so the caller can request a repaint
    /// only when there is a reason to.
    /// Drains the rename apply/rollback worker, if one is running.
    fn poll_apply(&mut self) -> bool {
        let Some(job) = self.apply_job.as_mut() else {
            return false;
        };
        let mut changed = false;
        let mut finished = false;
        let mut refresh_recovery = false;
        loop {
            match job.messages.try_recv() {
                Ok(ApplyJobMessage::Applied(outcome)) => {
                    let summary = outcome.summary.clone();
                    let transaction_id = outcome.transaction.transaction_id.clone();
                    self.history_records.push(RenameHistoryRecord {
                        action: RenameHistoryAction::Apply,
                        transaction_id,
                        message: format!(
                            "requested {}, applied {}, skipped {}, failed {}, unresolved {}, pending {}",
                            summary.requested,
                            summary.applied,
                            summary.skipped,
                            summary.failed,
                            summary.unresolved,
                            summary.pending
                        ),
                    });
                    self.apply_outcome = Some(*outcome);
                    self.apply_error = None;
                    self.apply_running = false;
                    self.apply_review = None;
                    changed = true;
                    finished = true;
                }
                Ok(ApplyJobMessage::RolledBack(outcome)) => {
                    let transaction_id = outcome.transaction.transaction_id.clone();
                    let label = match &outcome.result {
                        RollbackResult::FullyRolledBack => "fully rolled back",
                        RollbackResult::PartiallyRolledBack { .. } => "partially rolled back",
                        RollbackResult::RollbackFailed { .. } => "rollback failed",
                    };
                    self.history_records.push(RenameHistoryRecord {
                        action: RenameHistoryAction::Rollback,
                        transaction_id,
                        message: label.to_string(),
                    });
                    self.rollback_result = Some(outcome.result.clone());
                    self.rollback_error = None;
                    self.rollback_running = false;
                    self.apply_outcome = Some(ApplyOutcome {
                        transaction: outcome.transaction.clone(),
                        summary:
                            archivefs_core::dat::rename_apply::TransactionSummary::from_transaction(
                                &outcome.transaction,
                            ),
                    });
                    changed = true;
                    finished = true;
                }
                Ok(ApplyJobMessage::Resumed(outcome)) => {
                    self.resume_result = Some(*outcome);
                    self.resume_error = None;
                    self.resume_running = false;
                    refresh_recovery = true;
                    changed = true;
                    finished = true;
                }
                Ok(ApplyJobMessage::HardConflicts(detail)) => {
                    self.apply_error = Some(detail);
                    self.subset_available = true;
                    self.apply_running = false;
                    changed = true;
                    finished = true;
                }
                Ok(ApplyJobMessage::Failed(error)) => {
                    if self.apply_running {
                        self.apply_error = Some(error);
                        self.apply_running = false;
                    } else if self.rollback_running {
                        self.rollback_error = Some(error);
                        self.rollback_running = false;
                    } else if self.resume_running {
                        self.resume_error = Some(error);
                        self.resume_running = false;
                    }
                    changed = true;
                    finished = true;
                }
                Ok(ApplyJobMessage::Cancelled) => {
                    self.apply_running = false;
                    self.rollback_running = false;
                    self.resume_running = false;
                    changed = true;
                    finished = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.apply_running = false;
                    self.rollback_running = false;
                    self.resume_running = false;
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.apply_job = None;
            // Whatever the job was (apply, undo, resume, cancelled), it may
            // have rewritten journals: show their real state at once, never
            // a list the folder fingerprint has not caught up with yet.
            refresh_recovery = true;
        }
        if refresh_recovery {
            self.refresh_recovery();
        }
        changed
    }

    /// Re-reads still-actionable transactions from the journal directory,
    /// reconciling any that need it, so the counts and rollback eligibility
    /// reflect what actually happened. A settled `Applied` transaction is
    /// listed as-is, eligible for rollback.
    fn refresh_recovery_if_changed(&mut self) {
        const LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(1000);
        if self.journal_dir_unavailable.is_some() || self.recovery_read.is_some() {
            return;
        }
        if self.recovery_stamp.is_some()
            && self
                .recovery_stamp_checked
                .is_some_and(|at| at.elapsed() < LOOK_EVERY)
        {
            return;
        }
        let now = journal_dir_stamp(&self.transaction_dir);
        if self.recovery_stamp == Some(now) {
            self.recovery_stamp_checked = Some(std::time::Instant::now());
            return;
        }
        if !(self.recovery_cleanup.background && self.read_recovery_apart(now)) {
            self.refresh_recovery();
        }
    }

    /// Has the records read on a worker; the list stays as it was until they
    /// are there. `stamp` was taken before, so a change made while reading is
    /// seen again. False when no worker could be started.
    fn read_recovery_apart(&mut self, stamp: u64) -> bool {
        let (sender, receiver) = std::sync::mpsc::channel();
        let dir = self.transaction_dir.clone();
        let started = std::thread::Builder::new()
            .name("rename-records".into())
            .spawn(move || {
                let _ = sender.send(RecoveryRecords::read(&dir));
            })
            .is_ok();
        if started {
            self.recovery_stamp = Some(stamp);
            self.recovery_stamp_checked = Some(std::time::Instant::now());
            self.recovery_read = Some(receiver);
        }
        started
    }

    /// Takes up what the worker read. True when the list was replaced.
    fn poll_recovery_read(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(receiver) = &self.recovery_read else {
            return false;
        };
        match receiver.try_recv() {
            Ok(records) => {
                self.recovery_read = None;
                self.take_recovery(records);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                // Read again when the folder next changes, not every frame.
                self.recovery_read = None;
                self.earlier_renames = EarlierRenames::CouldNotBeRead;
                true
            }
        }
    }

    fn refresh_recovery(&mut self) {
        if self.journal_dir_unavailable.is_some() {
            return;
        }
        // Taken before reading, so a change made while reading is seen again.
        self.recovery_stamp = Some(journal_dir_stamp(&self.transaction_dir));
        self.recovery_stamp_checked = Some(std::time::Instant::now());
        // A read still under way is older than this one.
        self.recovery_read = None;
        let records = RecoveryRecords::read(&self.transaction_dir);
        self.take_recovery(records);
    }

    fn take_recovery(&mut self, records: RecoveryRecords) {
        self.earlier_renames = EarlierRenames::Known;
        match records.archive {
            Ok(state) => {
                self.recovery_archive_state = state;
                self.recovery_archive_error = None;
            }
            Err(error) => {
                // A damaged sidecar must never cause a journal to disappear
                // or make an archive action available.
                self.recovery_archive_state = RecoveryHistoryState::default();
                self.recovery_archive_error = Some(error);
            }
        }
        let mut recovery = records.transactions;
        // The transaction applied this session is already shown by the apply
        // outcome card; do not list it a second time in the recovery list.
        if let Some(outcome) = &self.apply_outcome {
            recovery.retain(|transaction| {
                transaction.transaction_id != outcome.transaction.transaction_id
            });
        }
        // Re-applied on every reload: this is a session-only UI dismissal
        // (see `dismissed_recovery_ids`'s own doc), not a journal edit, so it
        // has to be re-excluded every time this function re-reads the
        // journal directory from disk.
        recovery.retain(|transaction| {
            !self
                .dismissed_recovery_ids
                .contains(&transaction.transaction_id)
        });
        recovery.retain(|transaction| {
            !self
                .recovery_archive_state
                .archived_transaction_ids
                .contains(&transaction.transaction_id)
        });
        self.recovery_transactions = recovery;
        self.recovery_cleanup.invalidate();
    }

    fn stale_recovery_ids(&self) -> Vec<String> {
        if self.recovery_archive_error.is_some() {
            return Vec::new();
        }
        self.recovery_transactions
            .iter()
            .filter(|transaction| classify_recovery_cleanup(transaction).is_stale())
            .map(|transaction| transaction.transaction_id.clone())
            .collect()
    }

    fn archive_stale_recovery(&mut self, ids: &[String]) {
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.recovery_archive_error = Some(refusal.clone());
            return;
        }
        if self.recovery_archive_error.is_some() {
            return;
        }
        let before = self.recovery_archive_state.archived_transaction_ids.len();
        match archive_recovery_transactions(&self.transaction_dir, ids) {
            Ok((archive_state, rejected)) => {
                let archived = archive_state
                    .archived_transaction_ids
                    .len()
                    .saturating_sub(before);
                self.recovery_archive_state = archive_state;
                self.recovery_archive_outcome = Some(ArchiveRecoveryOutcome { archived, rejected });
                self.refresh_recovery();
            }
            Err(error) => {
                self.recovery_archive_outcome = Some(ArchiveRecoveryOutcome {
                    archived: 0,
                    rejected: vec![error],
                });
            }
        }
    }

    /// Every still-actionable transaction in `transaction_dir`, reconciled
    /// against the filesystem/entry-state evidence where needed - the one
    /// path both [`Self::refresh_recovery`] (a page already open) and
    /// [`Self::load_with_transaction_dir`] (a fresh load, e.g. after a
    /// restart) use, so the two can never disagree about what a settled
    /// transaction's state actually is.
    ///
    /// A transaction is reconciled (via
    /// [`archivefs_core::dat::rename_apply::reconcile_recovery`]) whenever
    /// either an entry is still in-flight (`Applying`/`RollingBack`) or the
    /// transaction's own overall state is still `Applying` even though its
    /// entries may have already durably settled - the second case is what a
    /// final journal write that failed to land after every entry finished
    /// looks like, and is exactly what `reconcile_recovery` now also
    /// repairs.
    fn load_reconciled_recovery_transactions(
        transaction_dir: &Path,
    ) -> Vec<archivefs_core::dat::rename_apply::RenameTransaction> {
        let (mut recovery, _) =
            archivefs_core::dat::rename_apply::find_rollbackable_transactions(transaction_dir);
        for transaction in &mut recovery {
            let needs_reconciliation = transaction.state
                == archivefs_core::dat::rename_apply::TransactionState::Applying
                || transaction.entries.iter().any(|entry| {
                    matches!(
                        entry.state,
                        archivefs_core::dat::rename_apply::EntryState::Applying
                            | archivefs_core::dat::rename_apply::EntryState::RollingBack
                    )
                });
            if needs_reconciliation {
                let _ = archivefs_core::dat::rename_apply::reconcile_recovery(
                    transaction,
                    transaction_dir,
                );
            }
        }
        recovery
    }

    /// When a background check (startup, Check Games) finished after this page
    /// read the list, takes up what it saved, unless the page has unsaved
    /// edits of its own. Cheap: a counter compare unless something changed.
    pub(crate) fn take_up_background_check(&mut self) -> bool {
        let changed = self.take_up_list_changes();
        let now = crate::dat_catalogue_picker::checks_finished_for(&self.config_path);
        if now == self.seen_check_generation {
            return changed;
        }
        if self.is_dirty() || self.is_busy() {
            return changed;
        }
        self.seen_check_generation = now;
        let read = |list: &DatSourceRegistry| -> Vec<_> {
            let entries = list.entries().iter();
            entries
                .filter_map(|entry| {
                    Some((entry.id.clone(), entry.health.current_header()?.clone()))
                })
                .collect()
        };
        let (before, signalled) = (read(&self.saved), self.identity_enrichment_generation);
        self.reload_setup();
        // What a catalogue says about itself makes its system certain: the
        // reconcile that follows this sets it.
        if read(&self.saved) != before {
            self.signal_identification_since(signalled);
        }
        true
    }

    pub(crate) fn poll(&mut self) -> bool {
        let working = self.is_busy();
        let changed = self.poll_work();
        // Here and not where the page is drawn: other pages tell about the
        // same files.
        let also = self.managed_state_files();
        self.file_looks
            .poll(&self.storage, &self.draft, also, changed);
        if working && !self.is_busy() {
            self.read_downloads_again();
        }
        changed
    }

    fn poll_work(&mut self) -> bool {
        let mut changed = self.poll_apply();
        changed |= self.recovery_cleanup.take_finished();
        if let Some(turned) = self.auto_card.take_turned() {
            self.automatic_catalogues_turned(turned);
        }
        if let Some(change) = self.auto_card.poll() {
            self.hand_over_change(change);
            self.list_changes_over();
            changed = true;
        }
        changed |= self.take_up_background_check();
        let (corrections_changed, library_changed) = self
            .platform_corrections
            .poll(self.database_path.as_deref());
        changed |= corrections_changed;
        if library_changed {
            // Library views reload: systems and results changed.
            self.identity_enrichment_generation += 1;
            self.identity_enrichment_completed = true;
        }
        changed |= self.poll_managed_dat_job();
        changed |= self.poll_catalogue_check();
        changed |= self.poll_marking_stale();
        changed |= self.poll_status_counts();
        changed |= self.poll_no_intro_check();
        if self.no_intro_one_press && self.no_intro_check.is_none() && self.tosec_job.is_none() {
            self.no_intro_pack_read();
            changed = true;
        }
        changed |= self.poll_health_checks();
        changed |= self.poll_update_all();
        changed |= self.poll_mame_replacement_job();
        changed |= self.poll_managed_view();
        changed |= self.poll_tosec_job();
        self.start_pack_detect_once();
        changed |= self.poll_pack_detect();
        changed |= self.poll_pack_reconcile();
        self.take_in_a_folder();
        changed |= self.poll_import_use();
        if !self.pack_detect_pending.is_empty() && !self.is_busy() {
            let pending = std::mem::take(&mut self.pack_detect_pending);
            changed |= self.act_on_detected_packs(pending);
        }
        // Surface (and reconcile) interrupted transactions so the recovery
        // banner appears as soon as the page is entered, and again whenever
        // the journal folder changes. Re-reading and re-parsing every journal
        // on every frame made the window thread read tens of MB per second.
        changed |= self.poll_recovery_read();
        self.refresh_recovery_if_changed();
        let Some(job) = self.job.as_mut() else {
            return changed;
        };
        // Cancel can also be pressed in Activity.
        job.cancel_requested |= job.cancel.load(Ordering::Relaxed);
        let mut finished = false;
        let mut arcade_setup_ready = false;
        // A check's own result landed: it is recorded after the drain, when
        // the running job is no longer borrowed.
        let mut results_ready = false;
        // Read the clock once per drain pass. Every queued message was produced
        // between this pass and the last one, so they all share one elapsed
        // value; timestamping each message afresh would make a drained backlog
        // look like an enormous files-per-second rate and collapse the ETA to
        // near zero. The `delta_seconds > 0` guard inside `EtaEstimator::update`
        // then skips every message after the first of the burst. The job stays
        // alive for the whole pass - terminal messages only flag `finished`,
        // which clears `self.job` after the loop - so reading `job.started_at`
        // here is safe.
        let elapsed = job.started_at.elapsed().as_secs_f64();
        // Coalescing: the detail line is derived once per drain pass from the
        // last progress event, so a backlog of a thousand messages builds one
        // string instead of a thousand. The tracker still ingests every event
        // (that is what keeps the ETA smooth); only the string work is shared.
        let mut last_audit_progress: Option<DatAuditProgress> = None;
        loop {
            match job.messages.try_recv() {
                Ok(JobMessage::SaveResult { generation, result }) => {
                    if generation.is_none_or(|generation| generation == self.audit_generation) {
                        if result.operation == DatSaveOperation::Audit {
                            self.validated_awaiting_audit.remove(&result.source_id);
                        }
                        let previous = self.save_results.get(&result.key());
                        if result.outcome != DatSaveOutcome::NotSaved
                            || !previous.is_some_and(DatSaveResult::is_failure)
                        {
                            self.save_results.insert(result.key(), result);
                        }
                        changed = true;
                    }
                }
                Ok(JobMessage::Progress(line)) => {
                    // Once cancellation has been requested, stale progress must
                    // not restore an active-looking detail line.
                    if !job.cancel_requested {
                        job.latest = line;
                    }
                    changed = true;
                }
                Ok(JobMessage::AuditProgress(event)) => {
                    // Once cancellation is requested, progress is frozen: the
                    // detail line, the position, and the ETA all stop moving so
                    // a stale report cannot restore an active-looking state.
                    if !job.cancel_requested
                        && let Some(tracker) = job.audit_progress.as_mut()
                    {
                        tracker.update(&event, elapsed);
                        last_audit_progress = Some(event);
                    }
                    changed = true;
                }
                Ok(JobMessage::Validated(report)) => {
                    if job.kind == JobKind::Validate && job.cancel_requested {
                        // A single Validate's result landing after
                        // cancellation was requested must not repopulate
                        // state: the user stopped this job. `ValidateAll`
                        // does not take this branch - see its own arm below
                        // for why a bulk run's already-computed results are
                        // never discarded this way.
                        finished = true;
                    } else {
                        let id = report.source_id.clone();
                        // Captured before the overwrite below, so a
                        // `ValidateAll` run can tell whether this source's
                        // recorded health actually changed.
                        let previous_health = self.draft.get(&id).map(|entry| entry.health.clone());
                        // The health the run observed is written onto the
                        // *draft*, so it becomes an unsaved change like any
                        // other and the user chooses whether to keep it -
                        // exactly the same for a bulk run as for a single one.
                        let mut new_health = None;
                        if let Some(entry) = self.draft.get_mut(&id) {
                            let health = report.to_health(&entry.path.clone(), entry.kind);
                            new_health = Some(health.clone());
                            entry.set_health(health);
                        }
                        // The grouped diagnostics are derived once here, when
                        // the report lands, and cached: the view is rebuilt
                        // every frame, and re-grouping thousands of diagnostics
                        // per frame would be pure churn for an unchanged report.
                        let groups = group_diagnostics(&id, &report);
                        let state = report.state;
                        if matches!(
                            state,
                            DatHealthState::Valid | DatHealthState::ValidWithWarnings
                        ) {
                            self.validated_awaiting_audit.insert(id.clone());
                        }
                        self.validations.insert(id.clone(), *report);
                        self.diagnostic_groups.insert(id, groups);
                        changed = true;
                        match job.kind {
                            JobKind::ValidateAll => {
                                // Committed regardless of `cancel_requested`:
                                // this source had already finished (or was
                                // already in flight) when Cancel was pressed,
                                // so its real result is kept - only sources
                                // not yet reached are ever skipped. The job
                                // itself only ends on `ValidateAllFinished`.
                                if let (Some(bulk), Some(new_health)) =
                                    (job.bulk.as_mut(), new_health)
                                {
                                    bulk.completed += 1;
                                    match classify_validate_all_outcome(
                                        state,
                                        previous_health.as_ref(),
                                        &new_health,
                                    ) {
                                        ValidateAllOutcome::Valid => bulk.valid += 1,
                                        ValidateAllOutcome::Changed => bulk.changed += 1,
                                        ValidateAllOutcome::Failed => bulk.failed += 1,
                                    }
                                }
                            }
                            JobKind::Validate | JobKind::Audit => {
                                finished = true;
                                if job.kind == JobKind::Validate {
                                    // The check's own result is kept now, like
                                    // the inventory it saved: it must not wait
                                    // for a Save press to survive a restart.
                                    results_ready = true;
                                }
                            }
                        }
                    }
                }
                Ok(JobMessage::ValidatingNext { id, display_name }) => {
                    // Tracks reality (which source the worker is actually
                    // reading) even while "Stopping…" is showing, exactly
                    // like a single Validate/Audit job's own `source_id`
                    // does - only the terminal message is gated on
                    // cancellation, not this.
                    job.source_id = id;
                    if let Some(bulk) = job.bulk.as_ref() {
                        job.latest = format!(
                            "Validating {} of {}: {display_name}",
                            bulk.completed + 1,
                            bulk.total
                        );
                    }
                    changed = true;
                }
                Ok(JobMessage::ValidateAllFinished) => {
                    if let Some(bulk) = job.bulk {
                        self.last_validate_all_summary = Some(bulk.summary());
                    }
                    // One write for the whole run, not one per catalogue.
                    results_ready = true;
                    // Say what the check found, in the same place Apply is.
                    let safe =
                        archivefs_core::dat::sources::recognition::safe_matches(&self.draft).len();
                    self.recognition_message = Some(Ok(if safe == 0 {
                        "Checked your catalogues. No system can be set automatically.".to_string()
                    } else {
                        format!(
                            "Checked your catalogues. {safe} can be set automatically: review them below, then apply."
                        )
                    }));
                    self.recognition_checks_finished += 1;
                    if self.arcade_setup_pending {
                        // `job` is released below; finish after the page
                        // owns the checked drafts again.
                        arcade_setup_ready = true;
                    }
                    changed = true;
                    finished = true;
                }
                Ok(JobMessage::Audited {
                    generation,
                    outcome,
                    enrichment,
                    corrections,
                    plan,
                    plan_notice,
                }) => {
                    if job.cancel_requested {
                        // A cancelled audit never appears complete - even when
                        // the worker finished before it observed the flag, the
                        // page must not present the late result as a completed
                        // audit.
                        finished = true;
                    } else if generation != self.audit_generation {
                        // A stale generation (an older worker's result landing
                        // after a newer audit started) can never replace the
                        // current audit or plan.
                        finished = true;
                    } else {
                        // The elapsed time is measured from the job's own start
                        // instant, so the summary can say how long the run took
                        // without the worker carrying any timestamps.
                        self.audit_elapsed_seconds = Some(job.started_at.elapsed().as_secs());
                        let skipped = RemoteCount {
                            games: outcome.population.remote_skipped,
                            bytes: outcome.population.remote_skipped_bytes,
                        };
                        self.remote_offer = (skipped.games > 0).then_some(skipped);
                        self.audit = Some(outcome);
                        self.identity_enrichment_completed = self.database_path.is_some();
                        if self.database_path.is_some() {
                            self.identity_enrichment_generation += 1;
                        }
                        self.identity_enrichment = enrichment;
                        self.platform_corrections
                            .set_preview(corrections, self.database_path.as_deref());
                        self.audit_error = None;
                        match plan {
                            Some(plan) => {
                                self.rename_plan = Some(*plan);
                                self.rename_plan_error = plan_notice;
                            }
                            None => {
                                self.rename_plan = None;
                                self.rename_plan_error = Some(
                                    "the rename plan could not be produced (cancelled or the \
                                     source files could not be inspected)"
                                        .to_string(),
                                );
                            }
                        }
                        changed = true;
                        finished = true;
                    }
                }
                Ok(JobMessage::OnlyRemote(skipped)) => {
                    self.audit = None;
                    self.audit_elapsed_seconds = None;
                    if !job.cancel_requested {
                        self.remote_offer = Some(skipped);
                    }
                    changed = true;
                    finished = true;
                }
                Ok(JobMessage::Failed(error)) => {
                    match job.kind {
                        JobKind::Audit => {
                            self.audit = None;
                            self.audit_elapsed_seconds = None;
                            if !job.cancel_requested {
                                self.audit_error = Some(error);
                            }
                        }
                        JobKind::Validate | JobKind::ValidateAll => {
                            if !job.cancel_requested {
                                self.action_error = Some(error);
                            }
                        }
                    }
                    changed = true;
                    finished = true;
                }
                Ok(JobMessage::Cancelled) => {
                    // A cancelled audit produces no summary and no elapsed time.
                    self.audit = None;
                    self.audit_elapsed_seconds = None;
                    changed = true;
                    finished = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The worker stopped without sending `ValidateAllFinished`
                    // (e.g. it panicked). Whatever it had already committed to
                    // `self.draft`/`self.validations` is real and stays; the
                    // tally accumulated so far is still worth showing rather
                    // than silently losing the whole run's summary.
                    if job.kind == JobKind::ValidateAll
                        && let Some(bulk) = job.bulk
                    {
                        self.last_validate_all_summary = Some(bulk.summary());
                        changed = true;
                    }
                    finished = true;
                    break;
                }
            }
        }
        // Derive the detail line once from the last progress event of the pass.
        if let Some(event) = last_audit_progress {
            job.latest = describe(&event);
        }
        if finished {
            self.job = None;
            if arcade_setup_ready {
                self.finish_arcade_setup();
            }
            self.finish_import_autosave();
            self.finish_pack_checks();
        }
        if results_ready {
            self.record_validation_results();
        }
        changed
    }

    fn poll_mame_replacement_job(&mut self) -> bool {
        let Some(job) = self.mame_replacement_job.as_ref() else {
            return false;
        };
        match job.messages.try_recv() {
            Ok(candidate) => {
                self.mame_replacement_candidate = Some(candidate);
                self.mame_replacement_job = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.action_error = Some(
                    "The replacement DAT check stopped before producing a result.".to_string(),
                );
                self.mame_replacement_job = None;
                true
            }
        }
    }

    /// Drops what the page holds about a catalogue that left the list.
    fn forget_source(&mut self, id: &str) {
        self.validations.remove(id);
        self.diagnostic_groups.remove(id);
        if self
            .audit
            .as_ref()
            .is_some_and(|outcome| outcome.source_id == id)
        {
            // A result attributed to a source that is no longer
            // registered would have nothing to point at.
            self.audit = None;
            self.rename_plan = None;
            self.rename_plan_error = None;
            self.review_decisions.clear();
            self.abandon_apply_work();
        }
    }

    /// Applies one action.
    pub(crate) fn apply(&mut self, action: DatSourcesPageAction) {
        let revision = self.saved_revision.clone();
        self.apply_action(action);
        self.read_downloads_again();
        // The list on this page is about to be the one with the new pack: an
        // edit made meanwhile would be lost without a word.
        if self.takes_pack_into_use() && self.saved_revision == revision && self.is_dirty() {
            self.draft = self.saved.clone();
            self.action_error = Some(
                "Your change was not made: the catalogues of a pack are being taken into use. Make it again in a moment."
                    .to_string(),
            );
        }
    }

    fn apply_action(&mut self, action: DatSourcesPageAction) {
        // Any action clears the "saved" flash: leaving it up while the user
        // makes a new edit would say the current state is what is on disk.
        if !matches!(action, DatSourcesPageAction::Save) {
            self.save_state = DatSaveState::Idle;
        }
        if !matches!(action, DatSourcesPageAction::AssignPlatformNow { .. }) {
            self.platform_assignment = None;
        }
        self.suggested.forget_said();
        match action {
            DatSourcesPageAction::PlatformCorrections(action) => {
                self.platform_corrections
                    .handle(action, self.database_path.as_deref());
            }
            DatSourcesPageAction::ImportVerificationData { path }
            | DatSourcesPageAction::ImportCatalogueFile { path } => {
                self.import_catalogue_file(path);
            }
            DatSourcesPageAction::AddFile { path } => self.add(path, DatSourceKind::File),
            DatSourcesPageAction::ChooseMameReplacement { id, path } => {
                self.start_mame_replacement_check(id, path)
            }
            DatSourcesPageAction::UseMameReplacement { id } => self.use_mame_replacement(&id),
            DatSourcesPageAction::CancelMameReplacement { id } => {
                if self
                    .mame_replacement_candidate
                    .as_ref()
                    .is_some_and(|candidate| candidate.source_id == id)
                {
                    self.mame_replacement_candidate = None;
                }
            }
            DatSourcesPageAction::SetPortabilityTarget { .. } => {
                self.rename_plan = None;
                self.rename_plan_error = Some(
                    "Destination profile changed; run Verify again to rebuild the preview."
                        .to_string(),
                );
                self.review_decisions.clear();
                self.abandon_apply_work();
            }
            DatSourcesPageAction::ChooseNoIntroPack { path } => {
                self.no_intro_selected_pack = Some(path);
                self.no_intro_action_error = None;
                self.no_intro_import_status = None;
            }
            DatSourcesPageAction::AddCatalogues { path } => self.add_catalogues(path),
            DatSourcesPageAction::UseChosenNoIntroPack => {
                if let Some(path) = self.no_intro_selected_pack.take() {
                    self.import_lists(path, false);
                }
            }
            DatSourcesPageAction::KeepNoIntroPack => {
                self.no_intro_question = None;
                self.no_intro_staged = None;
                self.no_intro_staged_comparison = None;
                self.settle_pack_folder(true);
            }
            DatSourcesPageAction::ActivateNoIntroPack => self.activate_no_intro_pack(),
            DatSourcesPageAction::RollbackNoIntroPack => self.rollback_no_intro_pack(),
            DatSourcesPageAction::AddFolder { path } => self.add(path, DatSourceKind::Folder),
            DatSourcesPageAction::SetEnabled { id, enabled } => {
                if let Some(entry) = self.draft.get_mut(&id) {
                    entry.enabled = enabled;
                }
            }
            DatSourcesPageAction::SetPlatform { id, platform } => {
                self.note_before_choice(&id);
                if let Some(entry) = self.draft.get_mut(&id) {
                    // A system set by hand is the person's own choice.
                    entry.set_platform_by_person(platform.filter(|value| !value.trim().is_empty()));
                }
            }
            DatSourcesPageAction::ApplyRecognisedSystems { preview } => {
                self.apply_recognised(preview)
            }
            DatSourcesPageAction::UndoRecognisedSystems => self.undo_recognised(),
            DatSourcesPageAction::ReloadSetup => self.reload_setup(),
            DatSourcesPageAction::AssignPlatformNow { id, platform } => {
                self.platform_assignment = Some(self.assign_platform_now(&id, &platform, false));
            }
            DatSourcesPageAction::UseNamedSystem { id, platform } => {
                if self.is_dirty() {
                    if let Some(entry) = self.draft.get_mut(&id) {
                        entry.set_platform_by_person(Some(platform));
                    }
                } else if let Err(error) = self.assign_platform_now(&id, &platform, true) {
                    self.action_error = Some(error);
                }
            }
            DatSourcesPageAction::UseSuggestedSystems(choices) => {
                self.use_suggested_systems(&choices);
            }
            DatSourcesPageAction::UndoSuggestedSystems => self.undo_suggested_systems(),
            DatSourcesPageAction::UndoSuggestedBatch(batch) => self.undo_suggested_batch(batch),
            DatSourcesPageAction::PutBackCatalogues => self.put_back_catalogues(),
            DatSourcesPageAction::Remove { id } => {
                self.action_error = None;
                // A job in flight for exactly this source must not be allowed
                // to complete after removal: `poll()` would otherwise write a
                // validation or audit result for a source no longer in the
                // registry. The GUI already keeps Remove disabled while any
                // job runs, but that is a presentation-layer gate, not a
                // guarantee this state machine can rely on - so it is
                // enforced here too.
                self.abandon_job_for(&id);
                // Registry only. The DAT file, the folder, and everything in it
                // are untouched - see `DatSourceRegistry::remove`.
                if self.remove_by_hand(&id) {
                    self.forget_source(&id);
                }
            }
            DatSourcesPageAction::Validate { id } => self.start_validate(id),
            DatSourcesPageAction::ValidateAll => self.start_validate_all(),
            DatSourcesPageAction::SetUpArcadeVerification => self.set_up_arcade_verification(),
            DatSourcesPageAction::LoadCoverage { id }
            | DatSourcesPageAction::RefreshCoverage { id } => self.load_coverage(&id),
            DatSourcesPageAction::LoadMoreCoverageMissing { id } => {
                self.load_more_coverage_missing(&id)
            }
            DatSourcesPageAction::Audit { id, scan_root } => self.start_audit(id, scan_root),
            DatSourcesPageAction::VerifyCatalogue {
                reference,
                scan_root,
            } => self.start_selected_catalogue_audit(reference, scan_root),
            DatSourcesPageAction::AuditAllEnabled { scan_root } => {
                self.start_combined_audit(scan_root, None)
            }
            DatSourcesPageAction::AuditWithRemote { confirmed } => {
                self.audit_with_remote(confirmed)
            }
            DatSourcesPageAction::OpenDatSources
            | DatSourcesPageAction::ViewPlatformGames { .. }
            | DatSourcesPageAction::OpenAdvancedIdentifyRename => {}
            DatSourcesPageAction::AddManagedMameSoftwareList { authoritative_name } => {
                self.add_managed_mame_software_list(authoritative_name);
            }
            DatSourcesPageAction::UseImportedPack { pack_id } => {
                self.use_imported(&pack_id);
                if self.tosec_job.is_none() {
                    self.status_counts.said = self.tosec_action_error.clone();
                }
            }
            DatSourcesPageAction::SetUpCatalogueFamily { family } => {
                self.set_up_catalogue_family(family);
            }
            DatSourcesPageAction::RemoveManagedMameSoftwareList { authoritative_name } => {
                self.remove_managed_mame_software_list(&authoritative_name);
            }
            DatSourcesPageAction::AddManagedRedumpBios { system } => {
                self.add_managed_redump_bios(system);
            }
            DatSourcesPageAction::RemoveManagedRedumpBios { system } => {
                self.remove_managed_redump_bios(system);
            }
            DatSourcesPageAction::SetManagedUpdatePolicy { source_id, policy } => {
                self.set_managed_update_policy(&source_id, policy);
            }
            DatSourcesPageAction::AddManagedRedumpGames { system } => {
                self.add_managed_redump_games(system);
            }
            DatSourcesPageAction::RemoveManagedRedumpGames { system } => {
                self.remove_managed_redump_games(system);
            }
            DatSourcesPageAction::AddManagedFbneo => self.add_managed_fbneo(),
            DatSourcesPageAction::RemoveManagedFbneo => self.remove_managed_fbneo(),
            DatSourcesPageAction::ImportManagedFbneo { path } => self.import_managed_fbneo(path),
            DatSourcesPageAction::CheckAllDatUpdates => self.start_health_checks(None),
            DatSourcesPageAction::UpdateAllManagedDats => self.start_update_all(None),
            DatSourcesPageAction::RefreshCatalogues => self.refresh_tosec_packs(),
            DatSourcesPageAction::PreviewRecommendedCatalogues => {
                self.update_all.confirm_recommended = true;
            }
            DatSourcesPageAction::CancelRecommendedCatalogues => {
                self.update_all.confirm_recommended = false;
            }
            DatSourcesPageAction::SetUpRecommendedCatalogues => self.set_up_recommended(None),
            DatSourcesPageAction::SetUpSystemCatalogue { platform } => {
                self.set_up_recommended(Some(&platform));
            }
            DatSourcesPageAction::ImportTosecPackOneStep { path } => {
                self.start_pack_import(path);
            }
            DatSourcesPageAction::TryImportAgain { source } => self.try_import_again(&source),
            DatSourcesPageAction::ForgetImport { source } => self.forget_import(&source),
            DatSourcesPageAction::RetryManagedDat { source_id } => {
                self.start_update_all(Some(source_id));
            }
            DatSourcesPageAction::SetAllManagedUpdatePolicy { automatic } => {
                self.set_all_update_policy(automatic);
            }
            DatSourcesPageAction::CheckManagedDat { source_id }
                if self.managed_health_row(&source_id).is_some() =>
            {
                self.start_health_checks(Some(source_id));
            }
            DatSourcesPageAction::CheckManagedDat { source_id } => {
                self.start_managed_dat_operation(source_id, ManagedDatOperation::Check);
            }
            DatSourcesPageAction::UpdateManagedDat { source_id } => {
                self.start_managed_dat_operation(source_id, ManagedDatOperation::Update);
            }
            DatSourcesPageAction::RollbackManagedDat { source_id } => {
                self.rollback_managed_dat(source_id);
            }
            DatSourcesPageAction::RemoveTosecReleasePack { pack_id } => {
                self.remove_tosec_pack(&pack_id);
            }
            DatSourcesPageAction::SetTosecSelection {
                pack_id,
                key,
                enabled,
            } => self.set_tosec_selection(&pack_id, key, enabled),
            DatSourcesPageAction::LeaveOutTosecCatalogue {
                pack_id,
                relative_path,
            } => self.leave_out_tosec_catalogue(&pack_id, &relative_path),
            DatSourcesPageAction::SetTosecSelectionMatching {
                pack_id,
                filter,
                enabled,
            } => self.set_tosec_selection_matching(&pack_id, &filter, enabled),
            DatSourcesPageAction::ApplyTosecSelection { pack_id } => {
                self.start_tosec_stage(&pack_id, false, false);
            }
            DatSourcesPageAction::ActivateTosecSnapshot { pack_id } => {
                self.activate_tosec_snapshot(&pack_id);
            }
            DatSourcesPageAction::UndoTosecPackUpdate => self.undo_tosec_pack_update(),
            DatSourcesPageAction::RollbackTosecSnapshot { hash } => {
                self.start_tosec_rollback(&hash);
            }
            DatSourcesPageAction::CancelJob => {
                if let Some(job) = self.job.as_mut() {
                    job.cancel.store(true, Ordering::Relaxed);
                    // The visible card flips to "Stopping…" this frame; the job
                    // stays busy until the worker confirms termination.
                    job.cancel_requested = true;
                } else if let Some(cancel) =
                    self.tosec_job.as_ref().and_then(|job| job.cancel.as_ref())
                {
                    cancel.store(true, Ordering::Relaxed);
                    self.note_cancel();
                } else if let Some(check) = &self.catalogue_check {
                    check.cancel.store(true, Ordering::Relaxed);
                }
            }
            DatSourcesPageAction::Revert => {
                // A running job's result would otherwise still land after the
                // discard it was supposed to be swept away by: `poll()` does
                // not check that the job's source survived the revert, so a
                // job left running here would populate `self.audit` (or a
                // stale `self.validations` entry) for a source the user just
                // discarded - including one that no longer exists in the
                // registry at all, if it had never been saved. Dropping the
                // job unconditionally, not just when its target vanished,
                // matches what "discard changes" means: nothing this job
                // would report is still trustworthy against the reverted
                // state, whether or not the row it targeted survives.
                self.abandon_running_job();
                self.draft = self.saved.clone();
                self.action_error = None;
                // Discard also forgets the session's validation records: a
                // re-added source (which reuses its auto-suggested id) must not
                // show yesterday's Inspect detail or diagnostic groups next to
                // a "Not checked" badge. Both maps are discarded together.
                self.validations.clear();
                self.diagnostic_groups.clear();
                // A "Validate all" summary describes a run against the
                // discarded draft's sources; it goes with it, same as the
                // per-source validation records above.
                self.last_validate_all_summary = None;
                // The policy scope is not persisted, so discarding returns it
                // to the global scope rather than leaving a platform selected
                // whose override the user just discarded.
                self.policy_scope = None;
                // The audit result, its plan and the session-only review
                // decisions describe a discarded state, so they go with it.
                self.remote_offer = None;
                self.audit = None;
                self.audit_elapsed_seconds = None;
                self.rename_plan = None;
                self.rename_plan_error = None;
                self.review_decisions.clear();
                self.abandon_apply_work();
            }
            DatSourcesPageAction::Save => self.save(),
            DatSourcesPageAction::SelectPolicyScope { scope } => {
                self.policy_scope = scope;
            }
            DatSourcesPageAction::MoveRegion {
                scope,
                index,
                delta,
            } => {
                self.with_policy_targets(&scope, |targets| {
                    move_index(targets.region_list(), index, delta);
                });
            }
            DatSourcesPageAction::AddRegion { scope, region } => {
                self.with_policy_targets(&scope, |targets| {
                    let list = targets.region_list();
                    if !list.iter().any(|value| value == region.as_str()) {
                        list.push(region.as_str().to_string());
                    }
                });
            }
            DatSourcesPageAction::RemoveRegion { scope, index } => {
                self.with_policy_targets(&scope, |targets| {
                    let list = targets.region_list();
                    if index < list.len() {
                        list.remove(index);
                    }
                });
            }
            DatSourcesPageAction::MoveLanguage {
                scope,
                index,
                delta,
            } => {
                self.with_policy_targets(&scope, |targets| {
                    move_index(targets.language_list(), index, delta);
                });
            }
            DatSourcesPageAction::AddLanguage { scope, preference } => {
                self.with_policy_targets(&scope, |targets| {
                    let list = targets.language_list();
                    if !list.iter().any(|value| value == preference.as_str()) {
                        list.push(preference.as_str().to_string());
                    }
                });
            }
            DatSourcesPageAction::RemoveLanguage { scope, index } => {
                self.with_policy_targets(&scope, |targets| {
                    let list = targets.language_list();
                    if index < list.len() {
                        list.remove(index);
                    }
                });
            }
            DatSourcesPageAction::ClearRegion { scope } => {
                self.with_policy_targets(&scope, |targets| {
                    targets.region_list().clear();
                });
            }
            DatSourcesPageAction::ClearLanguage { scope } => {
                self.with_policy_targets(&scope, |targets| {
                    targets.language_list().clear();
                });
            }
            DatSourcesPageAction::SetRevisionPolicy { scope, policy } => {
                self.with_policy_targets(&scope, |targets| {
                    *targets.revision = Some(policy.as_str().to_string());
                });
            }
            DatSourcesPageAction::SetClonePolicy { scope, policy } => {
                self.with_policy_targets(&scope, |targets| {
                    *targets.clone = Some(policy.as_str().to_string());
                });
            }
            DatSourcesPageAction::SetContentSelection { scope, policy } => {
                self.with_policy_targets(&scope, |targets| {
                    *targets.content = Some(policy.as_str().to_string());
                });
                // The completed audit remains authoritative, but its selection
                // annotation and any action plan were built for the old policy.
                self.remote_offer = None;
                self.audit = None;
                self.audit_error = None;
                self.rename_plan = None;
                self.rename_plan_error = None;
                self.review_decisions.clear();
                self.abandon_apply_work();
            }
            DatSourcesPageAction::SetReviewDecision { path, decision } => match decision {
                Some(decision) => {
                    self.review_decisions.insert(path, decision);
                }
                None => {
                    self.review_decisions.remove(&path);
                }
            },
            DatSourcesPageAction::ClearReviewDecisions => {
                self.review_decisions.clear();
            }
            DatSourcesPageAction::SelectAllActionable => self.select_all_actionable(),
            DatSourcesPageAction::BeginApplyReview => self.begin_apply_review(),
            DatSourcesPageAction::QuickRenamePrepareApply => {
                // Quick Rename's single "prepare to rename" step: the whole
                // point of the button is "make every currently safe file
                // ready to rename," so it always selects every actionable
                // proposal fresh (never a partial manual selection left over
                // from Review changes) before building the same apply
                // review the advanced planner uses. No new engine: this is
                // exactly `SelectAllActionable` followed by
                // `BeginApplyReview`, just as one click instead of two.
                self.select_all_actionable();
                self.begin_apply_review();
            }
            DatSourcesPageAction::ConfirmApply { typed } => {
                self.confirm_apply(HardConflictMode::AbortAll, typed)
            }
            DatSourcesPageAction::ConfirmApplySafeSubset { typed } => {
                self.confirm_apply(HardConflictMode::SkipUnsafeSubset, typed)
            }
            DatSourcesPageAction::CancelApplyReview => {
                self.apply_review = None;
                self.apply_error = None;
                self.subset_available = false;
            }
            DatSourcesPageAction::RollbackTransaction { id } => self.start_rollback(id),
            DatSourcesPageAction::ResumeTransaction { id } => self.start_exact_resume(id),
            DatSourcesPageAction::RecoveryChoice { id, choice } => {
                self.handle_recovery_choice(id, choice)
            }
            DatSourcesPageAction::ArchiveStaleRecovery { id } => {
                self.archive_stale_recovery(std::slice::from_ref(&id));
            }
            DatSourcesPageAction::OpenArchiveAllStaleRecovery => {
                let ids = self.stale_recovery_ids();
                if !ids.is_empty() {
                    self.recovery_archive_confirm = Some(ids);
                }
            }
            DatSourcesPageAction::ConfirmArchiveAllStaleRecovery => {
                if let Some(ids) = self.recovery_archive_confirm.take() {
                    self.archive_stale_recovery(&ids);
                }
            }
            DatSourcesPageAction::CancelArchiveAllStaleRecovery => {
                self.recovery_archive_confirm = None;
            }
            DatSourcesPageAction::ClearApplyOutcome => {
                self.apply_outcome = None;
                self.rollback_result = None;
                self.apply_error = None;
                self.rollback_error = None;
                self.resume_result = None;
                self.resume_error = None;
            }
            DatSourcesPageAction::ResetQuickRenameSession => {
                self.remote_offer = None;
                self.audit = None;
                self.audit_error = None;
                self.identity_enrichment = None;
                self.rename_plan = None;
                self.rename_plan_error = None;
                self.review_decisions.clear();
                self.abandon_apply_work();
            }
            DatSourcesPageAction::HideSettledRecoveryHistory => {
                for transaction in &self.recovery_transactions {
                    if transaction.state == TransactionState::Applied {
                        self.dismissed_recovery_ids
                            .insert(transaction.transaction_id.clone());
                    }
                }
                self.recovery_transactions
                    .retain(|transaction| transaction.state != TransactionState::Applied);
            }
        }
    }

    /// Marks every currently actionable (`Suggested`) proposal as accepted
    /// for review. Session-only, like every other review decision; never
    /// touches a file.
    fn select_all_actionable(&mut self) {
        if let Some(plan) = self.rename_plan.as_ref() {
            for proposal in &plan.proposals {
                if proposal.state.is_actionable() {
                    self.review_decisions.insert(
                        proposal.source_path.to_string_lossy().into_owned(),
                        ReviewDecision::AcceptedForReview,
                    );
                }
            }
        }
    }

    /// Builds the transaction for the approved, applicable proposals and shows
    /// the read-only review. No mutation.
    fn begin_apply_review(&mut self) {
        let Some(plan) = self.rename_plan.as_ref() else {
            self.apply_error = Some("no rename plan is available".to_string());
            return;
        };
        let approved: std::collections::BTreeSet<String> = self
            .review_decisions
            .iter()
            .filter(|(_, decision)| archivefs_core::dat::rename_apply::is_approved(decision))
            .map(|(path, _)| path.clone())
            .collect();
        if approved.is_empty() {
            self.apply_error = Some(
                "no proposals are accepted for review; accept at least one Suggested proposal"
                    .to_string(),
            );
            return;
        }
        match archivefs_core::dat::rename_apply::build_transaction_reporting_kept(
            plan,
            &approved,
            plan.generation,
        ) {
            Ok((transaction, kept)) => {
                self.apply_approved = approved;
                // The reason per file is read here, once, with the build: the
                // window never opens a file to say why while drawing.
                self.apply_kept = kept
                    .iter()
                    .map(|path| {
                        (
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                            // Not a 7z or RAR: held by its system.
                            archivefs_core::dat::rename_policy::keeps_its_name(path).unwrap_or(
                                archivefs_core::dat::rename_policy::SYSTEM_KEEPS_ITS_NAME_WHY,
                            ),
                        )
                    })
                    .collect();
                self.apply_review = Some(transaction);
                self.apply_error = None;
                self.subset_available = false;
            }
            Err(error) => {
                self.apply_error = Some(error.to_string());
            }
        }
    }

    /// Confirms the review and runs the apply on a worker thread. The typed
    /// confirmation is validated here (the drawing layer collects it), so a
    /// large batch cannot be confirmed without the exact phrase.
    fn confirm_apply(&mut self, mode: HardConflictMode, typed: String) {
        let Some(review) = self.apply_review.as_ref() else {
            return;
        };
        let count = review.entries.len();
        let required = typed_confirmation_phrase(count);
        if count > TYPED_CONFIRMATION_THRESHOLD && typed.trim() != required {
            self.apply_error = Some(format!("type {required} to confirm this batch"));
            return;
        }
        self.spawn_apply(mode);
    }

    /// Spawns the apply worker for the current review transaction.
    fn spawn_apply(&mut self, mode: HardConflictMode) {
        if self.apply_job.is_some() || self.resume_running {
            return;
        }
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.apply_error = Some(refusal.clone());
            return;
        }
        let Some(review) = self.apply_review.as_ref() else {
            return;
        };
        let mut transaction = review.clone();
        let approved = self.apply_approved.clone();
        let current_generation = self.rename_plan.as_ref().map(|p| p.generation).unwrap_or(0);
        let trusted = self.trusted.clone();
        let journal_dir = self.transaction_dir.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let apply_sender = sender.clone();

        std::thread::spawn(move || {
            // Read fresh, directly before the writes: a game that would take
            // a name an unfinished Undo still needs is held back.
            let watch = match ReservedWatch::open(&journal_dir, &transaction.transaction_id, false)
            {
                Ok(watch) => watch,
                Err(why) => {
                    let _ = apply_sender.send(ApplyJobMessage::Failed(why));
                    return;
                }
            };
            let _hold_back = archivefs_core::dat::rename_apply::executor::HoldBack::enter(
                rename_guard::reserved_names_gate(watch, &transaction.entries, None),
            );
            let result = apply_transaction(&mut ApplyExecution {
                transaction: &mut transaction,
                approved_paths: approved,
                current_generation,
                trusted,
                journal_dir,
                hard_conflict_mode: mode,
                cancel: &worker_cancel,
                directory_policy:
                    archivefs_core::dat::rename_apply::preflight::DirectoryPolicy::SameDirectory,
                allow_symlink_source: false,
            });
            let _ = match result {
                Ok(outcome) => apply_sender.send(ApplyJobMessage::Applied(Box::new(outcome))),
                Err(ApplyError::Cancelled) => apply_sender.send(ApplyJobMessage::Cancelled),
                Err(ApplyError::HardConflicts(conflicts)) => {
                    let detail = conflicts
                        .iter()
                        .map(|(path, reasons)| {
                            format!(
                                "{}: {}",
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string()),
                                reasons.join("; ")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    apply_sender.send(ApplyJobMessage::HardConflicts(format!(
                        "preflight found {} hard conflict(s); nothing was renamed.\n{detail}",
                        conflicts.len()
                    )))
                }
                Err(error) => apply_sender.send(ApplyJobMessage::Failed(error.to_string())),
            };
        });

        self.apply_job = Some(ApplyJob { cancel, messages });
        self.apply_running = true;
        self.apply_error = None;
        self.subset_available = false;
    }

    /// Rolls back a transaction (the last applied one, or a recovered one).
    fn start_rollback(&mut self, transaction_id: String) {
        if self.apply_job.is_some() || self.resume_running {
            return;
        }
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.rollback_error = Some(refusal.clone());
            return;
        }
        // Load the journal for this transaction id.
        let Some(path) =
            archivefs_core::dat::rename_apply::journal_path(&self.transaction_dir, &transaction_id)
        else {
            self.rollback_error = Some("transaction id cannot name a journal".to_string());
            return;
        };
        let mut transaction = match archivefs_core::dat::rename_apply::read_journal(&path) {
            Ok(transaction) => transaction,
            Err(error) => {
                self.rollback_error = Some(format!("journal unreadable: {error}"));
                return;
            }
        };
        let journal_dir = self.transaction_dir.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let rollback_sender = sender.clone();
        std::thread::spawn(move || {
            let result = crate::optical_conversion_page::rollback_journal_transaction(
                &mut transaction,
                &journal_dir,
                &worker_cancel,
            );
            let _ = match result {
                Ok(outcome) => rollback_sender.send(ApplyJobMessage::RolledBack(Box::new(outcome))),
                Err(error) => rollback_sender.send(ApplyJobMessage::Failed(error)),
            };
        });
        self.apply_job = Some(ApplyJob { cancel, messages });
        self.rollback_running = true;
        self.rollback_error = None;
    }

    /// Starts exact resume using only the approval-bound journal and the
    /// current plan identity. The current core executor performs every
    /// filesystem reconciliation and mutation check immediately before work.
    fn start_exact_resume(&mut self, transaction_id: String) {
        if self.apply_job.is_some() || self.resume_running {
            return;
        }
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.resume_error = Some(refusal.clone());
            return;
        }
        let Some(plan) = self.rename_plan.as_ref() else {
            self.resume_error = Some(
                "exact resume needs the current approved plan; run a fresh audit first".to_string(),
            );
            return;
        };
        let Some(path) =
            archivefs_core::dat::rename_apply::journal_path(&self.transaction_dir, &transaction_id)
        else {
            self.resume_error = Some("transaction id cannot name a journal".to_string());
            return;
        };
        let transaction = match archivefs_core::dat::rename_apply::read_journal(&path) {
            Ok(transaction) => transaction,
            Err(error) => {
                self.resume_error = Some(format!("journal unreadable: {error}"));
                return;
            }
        };
        let digest =
            archivefs_core::dat::rename_apply::compute_plan_digest(plan, &self.apply_approved);
        if !matches!(
            inspect_exact_resume(&transaction, plan.generation, &digest),
            ExactResumeInspection::Available { .. }
        ) {
            self.resume_error =
                Some("exact resume is no longer available for this transaction".to_string());
            return;
        }
        let mut transaction = transaction;
        let current_generation = plan.generation;
        let trusted = self.trusted.clone();
        let journal_dir = self.transaction_dir.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = resume_exact_transaction(&mut ExactResumeExecution {
                transaction: &mut transaction,
                current_generation,
                current_plan_digest: digest,
                trusted,
                journal_dir,
                cancel: &worker_cancel,
            });
            let _ = match result {
                Ok(outcome) => sender.send(ApplyJobMessage::Resumed(Box::new(outcome))),
                Err(error) => sender.send(ApplyJobMessage::Failed(error.to_string())),
            };
        });
        self.apply_job = Some(ApplyJob { cancel, messages });
        self.resume_running = true;
        self.resume_result = None;
        self.resume_error = None;
    }

    /// Handles a crash-recovery choice for an interrupted transaction.
    fn handle_recovery_choice(&mut self, id: String, choice: RecoveryChoice) {
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.recovery_resolution_error = Some(refusal.clone());
            return;
        }
        match choice {
            RecoveryChoice::RollBack => self.start_rollback(id),
            RecoveryChoice::LeaveUntouched => {
                // Persisted durably to the journal itself
                // (`recovery_resolution`) so the choice survives a restart -
                // no journal is written to lie about `state`, and nothing is
                // deleted. See `RenameTransaction::needs_attention` for how
                // this is told apart from "genuinely still needs a
                // decision" without touching the truthful `state` field at
                // all.
                match archivefs_core::dat::rename_apply::resolve_leave_untouched(
                    &self.transaction_dir,
                    &id,
                ) {
                    Ok(updated) => {
                        self.recovery_resolution_error = None;
                        if let Some(existing) = self
                            .recovery_transactions
                            .iter_mut()
                            .find(|transaction| transaction.transaction_id == id)
                        {
                            *existing = updated;
                        }
                    }
                    Err(error) => {
                        self.recovery_resolution_error =
                            Some(format!("your choice could not be saved: {error}"));
                    }
                }
            }
        }
    }

    /// History & Logs records produced by apply/rollback outcomes, drained by
    /// the shell. No private paths are included.
    pub(crate) fn drain_history_records(&mut self) -> Vec<RenameHistoryRecord> {
        std::mem::take(&mut self.history_records)
    }

    /// Abandons in-memory apply/review state (the journals and files are
    /// untouched; an in-flight worker simply stops delivering to this page).
    fn abandon_apply_work(&mut self) {
        if let Some(job) = self.apply_job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.apply_review = None;
        self.apply_outcome = None;
        self.apply_error = None;
        self.subset_available = false;
        self.apply_running = false;
        self.rollback_running = false;
        self.rollback_result = None;
        self.rollback_error = None;
        self.resume_running = false;
        self.resume_result = None;
        self.resume_error = None;
    }

    /// Applies `edit` to the four policy fields at `scope` (global or one
    /// platform's override).
    ///
    /// Editing a platform scope creates the override entry on demand; when
    /// the edit leaves it empty it is pruned again, so saving never writes an
    /// empty `[policy.platforms.X]` table the user did not ask for.
    fn with_policy_targets(
        &mut self,
        scope: &Option<String>,
        edit: impl FnOnce(&mut PolicyTargets<'_>),
    ) {
        match scope {
            None => {
                let policy = self.draft.policy_mut();
                let mut targets = PolicyTargets::new(
                    &mut policy.region_preferences,
                    &mut policy.language_preferences,
                    &mut policy.revision_policy,
                    &mut policy.clone_policy,
                    &mut policy.content_selection,
                );
                edit(&mut targets);
                targets.normalise_empty_lists();
            }
            Some(platform) => {
                let overrides = self
                    .draft
                    .policy_mut()
                    .platforms
                    .get_or_insert_with(BTreeMap::new);
                let entry = overrides.entry(platform.clone()).or_default();
                let mut targets = PolicyTargets::new(
                    &mut entry.region_preferences,
                    &mut entry.language_preferences,
                    &mut entry.revision_policy,
                    &mut entry.clone_policy,
                    &mut entry.content_selection,
                );
                edit(&mut targets);
                targets.normalise_empty_lists();
                self.prune_empty_overrides();
            }
        }
    }

    /// Removes platform override entries that no longer set anything, and the
    /// whole `platforms` map when it is empty.
    fn prune_empty_overrides(&mut self) {
        let policy = self.draft.policy_mut();
        let Some(overrides) = policy.platforms.as_mut() else {
            return;
        };
        overrides.retain(|_, entry| {
            entry.region_preferences.is_some()
                || entry.language_preferences.is_some()
                || entry.revision_policy.is_some()
                || entry.clone_policy.is_some()
                || entry.content_selection.is_some()
        });
        if overrides.is_empty() {
            policy.platforms = None;
        }
    }

    fn add(&mut self, path: PathBuf, kind: DatSourceKind) {
        self.action_error = None;
        let entry = DatSourceEntry {
            origin: Some("added on the DAT Sources page".to_string()),
            ..DatSourceEntry::new(
                self.draft.suggest_id(&path),
                suggest_display_name(&path),
                path,
                kind,
            )
        };
        if let Err(error) = self.draft.add(entry) {
            self.action_error = Some(error.to_string());
        }
    }

    fn start_mame_replacement_check(&mut self, id: String, path: PathBuf) {
        if self.is_busy() {
            return;
        }
        let Some(entry) = self.draft.get(&id).cloned() else {
            self.action_error = Some("The DAT source no longer exists.".to_string());
            return;
        };
        if mame_replacement_contract(&entry).is_none() {
            self.action_error = Some("This source is not a replaceable MAME DAT.".to_string());
            return;
        }
        self.action_error = None;
        self.mame_replacement_candidate = None;
        let limits = self.limits;
        let (sender, messages) = std::sync::mpsc::channel();
        let worker_id = id.clone();
        let _ = std::thread::Builder::new()
            .name("mame-dat-replacement-check".to_string())
            .spawn(move || {
                let candidate = inspect_mame_replacement(&entry, path, limits);
                let _ = sender.send(candidate);
            });
        self.mame_replacement_job = Some(RunningMameReplacementJob {
            source_id: worker_id,
            messages,
        });
    }

    fn use_mame_replacement(&mut self, id: &str) {
        let Some(candidate) = self
            .mame_replacement_candidate
            .as_ref()
            .filter(|candidate| candidate.source_id == id)
            .cloned()
        else {
            self.action_error = Some("Choose and validate a replacement DAT first.".to_string());
            return;
        };
        let Some(health) = candidate.health.clone() else {
            self.action_error = Some(
                candidate
                    .validation_error
                    .unwrap_or_else(|| "This replacement DAT is not valid.".to_string()),
            );
            return;
        };
        if health.is_stale_for(&candidate.path, DatSourceKind::File) {
            self.action_error =
                Some("This file changed after it was checked. Choose it again.".to_string());
            return;
        }

        // Persist from the saved registry, not the whole draft: choosing a DAT
        // must never silently commit unrelated edits that happen to be open on
        // this page. The draft keeps those edits and receives only the same
        // path/health replacement.
        let mut next_saved = self.saved.clone();
        let Some(saved_entry) = next_saved.get_mut(id) else {
            self.action_error = Some("Save this source before replacing its DAT.".to_string());
            return;
        };
        if mame_replacement_contract(saved_entry).is_none() {
            self.action_error = Some("This source is not a replaceable MAME DAT.".to_string());
            return;
        }
        saved_entry.path = candidate.path.clone();
        saved_entry.health = health.clone();
        match self.save_checked(&next_saved) {
            Ok(()) => {
                let before = self.saved.clone();
                self.take_saved(next_saved);
                self.remember_way_back(&before);
                if let Some(draft_entry) = self.draft.get_mut(id) {
                    draft_entry.path = candidate.path;
                    draft_entry.health = health;
                }
                self.validations.remove(id);
                self.diagnostic_groups.remove(id);
                self.coverage_cache.remove(id);
                self.mame_replacement_candidate = None;
                self.save_state = DatSaveState::Saved;
                self.action_error = None;
                if let Some(database_path) = self.database_path.clone()
                    && let Ok(mut database) =
                        archivefs_core::Database::open_or_create(database_path)
                    && let Err(error) = database
                        .mark_library_dat_identities_stale_for_source(id)
                        .and_then(|_| database.mark_dat_set_results_stale_for_source(id))
                {
                    self.action_error = Some(format!(
                        "The catalogue was saved, but the results found with it could not be marked for another check: {error}. Until they are checked again, such games may still be shown as verified."
                    ));
                }
            }
            Err(error) => self.save_state = DatSaveState::Failed(error.to_string()),
        }
    }

    fn stage_no_intro_pack(&mut self) {
        self.no_intro_action_error = None;
        let Some(path) = self.no_intro_selected_pack.clone() else {
            self.no_intro_action_error = Some("Choose a No-Intro ZIP first.".to_string());
            return;
        };
        self.no_intro_staged_from = Some(path.clone());
        self.start_tosec_worker(&no_intro_pack_work("Preparing", Some(&path)), move || {
            let staged = stage_no_intro_pack(&path).map_err(|error| error.to_string());
            let result = staged.map(|report| {
                let root = archivefs_core::app_dirs::data_path("no_intro_pack").ok();
                let comparison = root
                    .as_deref()
                    .and_then(|root| compare_staged_no_intro_pack_at(root).ok().flatten());
                let delta = root
                    .as_deref()
                    .and_then(|root| compare_staged_no_intro_entries_at(root).ok().flatten());
                (report, comparison, delta)
            });
            tosec_job::TosecJobResult::NoIntroStaged(Box::new(result))
        });
    }

    fn finish_no_intro_stage(
        &mut self,
        result: Result<
            (
                NoIntroPackImportReport,
                Option<NoIntroPackComparison>,
                Option<NoIntroPackDelta>,
            ),
            String,
        >,
    ) {
        match result {
            Ok((report, comparison, delta)) => {
                self.no_intro_import_status = Some(report.status);
                self.no_intro_staged = Some(inspection_from_import_report(&report));
                self.no_intro_staged_comparison = comparison;
                self.no_intro_delta = delta;
            }
            Err(error) => {
                self.no_intro_staged_from = None;
                self.no_intro_action_error = Some(error);
            }
        }
    }

    fn activate_no_intro_pack(&mut self) {
        self.no_intro_action_error = None;
        self.no_intro_question = None;
        let root = match archivefs_core::app_dirs::data_path("no_intro_pack") {
            Ok(root) => root,
            Err(error) => {
                self.no_intro_action_error = Some(error.to_string());
                return;
            }
        };
        let database_path = self.database_path.clone();
        self.start_tosec_worker(
            &no_intro_pack_work("Activating", self.no_intro_staged_from.as_deref()),
            move || {
                tosec_job::TosecJobResult::NoIntroActivated(Box::new(
                    activate_staged_no_intro_pack_at(&root)
                        .map(|report| {
                            let owned = update_all::owned_platforms(database_path.as_deref());
                            (report, owned)
                        })
                        .map_err(|error| error.to_string()),
                ))
            },
        );
    }

    fn finish_no_intro_activation(
        &mut self,
        result: Result<(NoIntroPackActivationReport, BTreeSet<String>), String>,
    ) {
        match result {
            Ok((report, owned)) => {
                self.report_no_intro_lists(&add_any::PackVerdict::Use);
                // Saved together with the lists.
                self.settle_pack_folder(false);
                self.no_intro_import_status = Some(report.import.status);
                self.no_intro_replaced = self.no_intro_installed.is_some();
                self.no_intro_staged = None;
                self.no_intro_staged_comparison = None;
                self.no_intro_delta = None;
                self.start_no_intro_check();
                let (replaced, left_off_before) = self.take_no_intro_pack_entries();
                let mut name_counts = std::collections::BTreeMap::<String, usize>::new();
                for source in &report.import.accepted {
                    *name_counts.entry(source.system_name.clone()).or_default() += 1;
                }
                // Catalogues for systems the library does not hold yet stay
                // registered but off; they switch on by themselves once the
                // library holds that system (see pack_autodetect).
                let mut left_off: Vec<String> = Vec::new();
                for source in report.import.accepted {
                    if self
                        .draft
                        .entries()
                        .iter()
                        .any(|entry| entry.path == source.artifact_path)
                    {
                        continue;
                    }
                    let name =
                        archivefs_core::identity_source::no_intro::pack_catalogue_display_name(
                            &source.system_name,
                            source.upstream_version.as_deref(),
                            name_counts.get(&source.system_name).copied().unwrap_or(0) > 1,
                        );
                    let entry = DatSourceEntry {
                        display_name: name.clone(),
                        origin: Some(archivefs_core::dat::older_entries::pack_origin(
                            source.artifact_name.starts_with(
                                archivefs_core::identity_source::no_intro::OLDER_ENTRIES,
                            ),
                        )),
                        ..DatSourceEntry::new(
                            self.draft.suggest_id(&source.artifact_path),
                            name,
                            source.artifact_path,
                            DatSourceKind::File,
                        )
                    };
                    let wanted = archivefs_core::identity_source::no_intro::pack_catalogue_wanted(
                        &entry.display_name,
                        &owned,
                    );
                    let mut entry = entry;
                    entry.enabled = wanted;
                    archivefs_core::identity_source::no_intro::carry_over_pack_choices(
                        &mut entry,
                        &replaced,
                        &left_off_before,
                    );
                    let id = entry.id.clone();
                    if let Err(error) = self.draft.add(entry) {
                        self.no_intro_action_error = Some(error.to_string());
                        break;
                    }
                    if !wanted {
                        left_off.push(id);
                    }
                }
                let signalled = self.identity_enrichment_generation;
                self.save();
                self.remember_left_off_pack_catalogues(&left_off);
                // A new catalogue set: let identification look again at games
                // that were in no catalogue (see finish_tosec_activation).
                self.signal_identification_since(signalled);
                // New catalogues are checked straight away, the checks are
                // saved, and the systems that are certain are then set by
                // the reconcile (see `finish_pack_checks`). Reads DAT files
                // only.
                let clean = !self.is_dirty();
                self.start_validate_matching(true);
                self.pack_checks_autosave = clean && self.job.is_some();
            }
            Err(error) => self.no_intro_action_error = Some(error),
        }
    }

    /// Takes every No-Intro pack catalogue out of the list, for the ones that
    /// replace them. Returns them with the ids EmuWiz had left off by itself.
    fn take_no_intro_pack_entries(
        &mut self,
    ) -> (Vec<DatSourceEntry>, std::collections::BTreeSet<String>) {
        let replaced: Vec<DatSourceEntry> = self
            .draft
            .entries()
            .iter()
            .filter(|entry| {
                archivefs_core::dat::older_entries::is_from_pack(entry.origin.as_deref())
            })
            .cloned()
            .collect();
        for entry in &replaced {
            let _ = self.draft.remove(&entry.id);
        }
        (replaced, pack_autodetect::left_off_pack_ids())
    }

    fn rollback_no_intro_pack(&mut self) {
        self.no_intro_action_error = None;
        let root = match archivefs_core::app_dirs::data_path("no_intro_pack") {
            Ok(root) => root,
            Err(error) => {
                self.no_intro_action_error = Some(error.to_string());
                return;
            }
        };
        self.start_tosec_worker(
            "Putting the earlier No-Intro pack back. The window stays usable.",
            move || {
                tosec_job::TosecJobResult::NoIntroRolledBack(Box::new(
                    rollback_no_intro_pack_at(&root).map_err(|error| error.to_string()),
                ))
            },
        );
    }

    fn finish_no_intro_rollback(&mut self, result: Result<NoIntroPackActivationReport, String>) {
        match result {
            Ok(report) => {
                self.no_intro_replaced = false;
                self.no_intro_import_status = Some(report.import.status);
                self.start_no_intro_check();
                let (replaced, left_off_before) = self.take_no_intro_pack_entries();
                let mut name_counts = std::collections::BTreeMap::<String, usize>::new();
                for source in &report.import.accepted {
                    *name_counts.entry(source.system_name.clone()).or_default() += 1;
                }
                for source in report.import.accepted {
                    if self
                        .draft
                        .entries()
                        .iter()
                        .any(|entry| entry.path == source.artifact_path)
                    {
                        continue;
                    }
                    let name =
                        archivefs_core::identity_source::no_intro::pack_catalogue_display_name(
                            &source.system_name,
                            source.upstream_version.as_deref(),
                            name_counts.get(&source.system_name).copied().unwrap_or(0) > 1,
                        );
                    let entry = DatSourceEntry {
                        display_name: name.clone(),
                        origin: Some(archivefs_core::dat::older_entries::pack_origin(
                            source.artifact_name.starts_with(
                                archivefs_core::identity_source::no_intro::OLDER_ENTRIES,
                            ),
                        )),
                        ..DatSourceEntry::new(
                            self.draft.suggest_id(&source.artifact_path),
                            name,
                            source.artifact_path,
                            DatSourceKind::File,
                        )
                    };
                    let mut entry = entry;
                    archivefs_core::identity_source::no_intro::carry_over_pack_choices(
                        &mut entry,
                        &replaced,
                        &left_off_before,
                    );
                    if let Err(error) = self.draft.add(entry) {
                        self.no_intro_action_error = Some(error.to_string());
                        break;
                    }
                }
                self.taking_back = true;
                self.save();
                self.taking_back = false;
            }
            Err(error) => self.no_intro_action_error = Some(error),
        }
    }

    /// Registers only the known public WHDLoad catalogue shape.  The source
    /// remains `UserLocal`: its provenance is presentation/audit information,
    /// never authority to update a remote Retroplay collection.
    fn add_whdload_catalogue(&mut self, path: PathBuf) {
        self.action_error = None;
        let parsed = match parse_dat_file(&path, DatLimits::default()) {
            Ok(parsed) => parsed.dat,
            Err(error) => {
                self.action_error = Some(format!("WHDLoad DAT could not be parsed: {error}"));
                return;
            }
        };
        if parsed.source.format != DatFormat::ClrMamePro
            || parsed.source.name.as_deref() != Some("Commodore - Amiga - WHDLoad")
        {
            self.action_error = Some(
                "That file is not the expected Commodore - Amiga - WHDLoad ClrMamePro catalogue; it was not added."
                    .to_string(),
            );
            return;
        }
        let entry = DatSourceEntry {
            display_name: "WHDLoad / Retroplay catalogue".to_string(),
            origin: Some(
                "WHDLoad / Retroplay-derived local catalogue selected through DAT Sources"
                    .to_string(),
            ),
            ..DatSourceEntry::new(
                self.draft.suggest_id(&path),
                "WHDLoad / Retroplay catalogue".to_string(),
                path,
                DatSourceKind::File,
            )
        };
        if let Err(error) = self.draft.add(entry) {
            self.action_error = Some(error.to_string());
        }
    }

    #[cfg(test)]
    pub(crate) fn added_lists(&self) -> &[String] {
        &self.added_lists
    }

    /// Takes up what a background step says about the lists it added, and
    /// reads the managed sources again: they are in the file, not yet here.
    pub(crate) fn show_added_lists(&mut self, lines: &[String]) {
        if self.added_lists == lines {
            return;
        }
        self.added_lists = lines.to_vec();
        self.managed_sources_from_disk();
        self.managed_statuses.look_again();
        self.start_catalogue_check();
    }

    /// The managed sources as the file has them now: a background step (the
    /// per-system lists added for the library) may have written to it while
    /// this page was open, and saving the page's older copy would write
    /// that back out. Falls back to the page's copy when the file cannot be
    /// read (the caller's own save then reports the problem).
    fn managed_sources_from_disk(&mut self) -> ManagedDatSources {
        if let Ok(fresh) = load_managed_dat_sources_from(&self.managed_config_path) {
            self.managed_sources = fresh;
        }
        self.managed_sources.clone()
    }

    /// Persists a new managed source immediately. Unlike local DAT sources,
    /// this configuration is not a draft: it grants only the fixed typed MAME
    /// descriptor authority, and must survive a restart before any download.
    fn add_managed_mame_software_list(&mut self, authoritative_name: String) {
        self.managed_action_error = None;
        if self.managed_load_error.is_some() {
            self.managed_action_error = Some(
                "Not changing managed sources: their existing configuration could not be read."
                    .to_string(),
            );
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if let Err(error) =
            next.add_mame_software_list(authoritative_name, ManagedDatUpdatePolicy::Automatic)
        {
            self.managed_action_error = Some(error.to_string());
            return;
        }
        match save_managed_dat_sources_to(&self.managed_config_path, &next) {
            Ok(()) => self.managed_sources = next,
            Err(error) => self.managed_action_error = Some(error.to_string()),
        }
    }

    /// Removes configuration only. The core deliberately leaves immutable
    /// snapshots and state in place for a later explicit maintenance command.
    fn remove_managed_mame_software_list(&mut self, authoritative_name: &str) {
        self.managed_action_error = None;
        if self.managed_job.is_some() {
            return;
        }
        if self.managed_load_error.is_some() {
            self.managed_action_error = Some(
                "Not changing managed sources: their existing configuration could not be read."
                    .to_string(),
            );
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if next.remove_mame_software_list(authoritative_name).is_none() {
            return;
        }
        match save_managed_dat_sources_to(&self.managed_config_path, &next) {
            Ok(()) => {
                self.managed_sources = next;
                self.managed_statuses.remove(&managed_source_key(
                    &ManagedDatSourceId::mame_software_list(authoritative_name.to_string())
                        .expect("configured MAME source names were validated by core"),
                ));
            }
            Err(error) => self.managed_action_error = Some(error.to_string()),
        }
    }

    fn set_managed_update_policy(
        &mut self,
        source_id: &ManagedDatSourceId,
        policy: ManagedDatUpdatePolicy,
    ) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        match next.set_update_policy(source_id, policy) {
            Ok(true) => self.save_managed_sources(next),
            Ok(false) => {}
            Err(error) => self.managed_action_error = Some(error.to_string()),
        }
    }

    fn save_managed_sources(&mut self, next: ManagedDatSources) {
        match save_managed_dat_sources_to(&self.managed_config_path, &next) {
            Ok(()) => self.managed_sources = next,
            Err(error) => self.managed_action_error = Some(error.to_string()),
        }
    }

    fn can_change_managed_sources(&mut self) -> bool {
        self.managed_action_error = None;
        if self.managed_job.is_some() || self.managed_load_error.is_some() {
            if self.managed_load_error.is_some() {
                self.managed_action_error = Some(
                    "Not changing managed sources: their existing configuration could not be read."
                        .to_string(),
                );
            }
            return false;
        }
        true
    }

    fn set_up_catalogue_family(&mut self, family: archivefs_core::dat::catalogue_status::Family) {
        use archivefs_core::dat::catalogue_status::Family;
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        let result = match family {
            Family::MameLists => next.add_default_mame_software_lists().map(|_| ()),
            Family::RedumpBios => [
                RedumpBiosSystem::PlayStation,
                RedumpBiosSystem::PlayStation2,
                RedumpBiosSystem::Xbox,
            ]
            .into_iter()
            .try_for_each(|system| {
                match next.add_redump_bios(system, ManagedDatUpdatePolicy::Automatic) {
                    Err(archivefs_core::ArchiveFsError::Config(message))
                        if message.contains("already configured") =>
                    {
                        Ok(())
                    }
                    other => other,
                }
            }),
            // The other families are supplied by the person; nothing to set up.
            _ => return,
        };
        if let Err(error) = result {
            self.managed_action_error = Some(error.to_string());
            return;
        }
        self.save_managed_sources(next);
    }

    fn add_managed_redump_bios(&mut self, system: RedumpBiosSystem) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if let Err(error) = next.add_redump_bios(system, ManagedDatUpdatePolicy::Automatic) {
            self.managed_action_error = Some(error.to_string());
            return;
        }
        self.save_managed_sources(next);
    }

    fn remove_managed_redump_bios(&mut self, system: RedumpBiosSystem) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if next.remove_redump_bios(system).is_none() {
            return;
        }
        let source_id = ManagedDatSourceId::redump_bios(system);
        self.managed_statuses
            .remove(&managed_source_key(&source_id));
        self.save_managed_sources(next);
    }

    fn add_managed_redump_games(&mut self, system: RedumpGameSystem) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if let Err(error) = next.add_redump_games(system, ManagedDatUpdatePolicy::Automatic) {
            self.managed_action_error = Some(error.to_string());
            return;
        }
        self.save_managed_sources(next);
    }

    fn remove_managed_redump_games(&mut self, system: RedumpGameSystem) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if next.remove_redump_games(system).is_none() {
            return;
        }
        let source_id = ManagedDatSourceId::redump_games(system);
        self.managed_statuses
            .remove(&managed_source_key(&source_id));
        self.save_managed_sources(next);
    }

    fn add_managed_fbneo(&mut self) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if let Err(error) = next.add_fbneo(ManagedDatUpdatePolicy::Manual) {
            self.managed_action_error = Some(error.to_string());
            return;
        }
        self.save_managed_sources(next);
    }

    fn remove_managed_fbneo(&mut self) {
        if !self.can_change_managed_sources() {
            return;
        }
        let mut next = self.managed_sources_from_disk();
        if next.remove_fbneo().is_none() {
            return;
        }
        self.managed_statuses.remove(&managed_source_key(
            &ManagedDatSourceDescriptor::fbneo()
                .unwrap()
                .source_id()
                .clone(),
        ));
        self.save_managed_sources(next);
    }

    fn import_managed_fbneo(&mut self, path: PathBuf) {
        self.managed_action_error = None;
        if !self.can_change_managed_sources() {
            return;
        }
        let Some(config) = self.managed_sources.fbneo_entry() else {
            self.managed_action_error = Some("FBNeo managed source is not configured".to_string());
            return;
        };
        let descriptor = match config.descriptor() {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.managed_action_error = Some(error.to_string());
                return;
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let options = ManagedDatUpdateOptions::new(self.managed_root.clone(), now);
        match import_managed_fbneo_dat(&descriptor, &options, &path) {
            Ok(outcome) => {
                self.managed_statuses.insert(
                    managed_source_key(descriptor.source_id()),
                    managed_dat_status_from_outcome(outcome),
                );
            }
            Err(error) => self.managed_action_error = Some(error.to_string()),
        }
    }

    /// Checks a finished inventory and, when it is new, saves the pack. `None`
    /// when nothing was saved; the page then says why.
    fn register_inventory(
        &mut self,
        inventory: archivefs_core::dat::tosec_release_pack::TosecPackInventory,
        gone: &BTreeSet<String>,
    ) -> Option<RegisteredPack> {
        self.tosec_action_error = None;
        // A partial inventory must never be saved: staging later treats the
        // saved list as the whole pack, so the DATs the walk stopped before
        // would silently vanish from every selection.
        if let Some(problem) = inventory.incomplete_reason() {
            self.tosec_action_error = Some(format!(
                "Nothing imported: {problem}. Check that the folder can be read, or choose a \
                 smaller one, such as the TOSEC folder inside the release."
            ));
            return None;
        }
        if inventory.dats.is_empty() && !inventory.unreadable_dats.is_empty() {
            self.tosec_action_error = Some(
                "Nothing imported: none of the catalogue files in this folder could be read. Check that the drive is connected and that you may read them, then try again."
                    .to_string(),
            );
            return None;
        }
        // The unpacked copy of this very pack was deleted by hand: the new copy
        // has its place and name, and takes over its entry with the choices.
        let takes_over = |pack: &PersistedTosecPack| {
            pack.pack_id == inventory.pack_id
                && gone.contains(&pack.pack_id)
                && !matches!(
                    archivefs_core::dat::tosec_release_pack::suggest::compare_pack_dats(
                        &inventory.dats,
                        &pack.dats
                    ),
                    archivefs_core::dat::tosec_release_pack::suggest::PackRelation::Unrelated
                )
        };
        if self
            .tosec_packs
            .iter()
            .any(|pack| pack.pack_id == inventory.pack_id && !takes_over(pack))
        {
            self.tosec_action_error = Some(
                "This TOSEC release pack is already configured. Remove it first before importing a new inventory."
                    .to_string(),
            );
            return None;
        }
        // The same release imported again (or an updated one) is recognised by
        // the exact content of its catalogues, so a re-import never registers
        // the same data twice and an update keeps what the user had chosen.
        // With several older releases, the newest that knows a catalogue decides.
        use archivefs_core::dat::tosec_release_pack::suggest::{
            PackRelation, carry_ticks_from, compare_pack_dats,
        };
        let mut update_note = None;
        let mut older: Vec<&PersistedTosecPack> = Vec::new();
        let mut newest_first: Vec<&PersistedTosecPack> = self.tosec_packs.iter().collect();
        newest_first.sort_by_key(|pack| std::cmp::Reverse(pack.imported_unix_seconds));
        for pack in newest_first {
            match compare_pack_dats(&inventory.dats, &pack.dats) {
                PackRelation::Identical if gone.contains(&pack.pack_id) => {
                    older.push(pack);
                    update_note.get_or_insert_with(|| {
                        let stays = if takes_over(pack) {
                            ""
                        } else {
                            " The older entry stays until you remove it."
                        };
                        format!("The same release as a pack whose folder is no longer there, so this copy is used from now on. Your previous choices were kept.{stays}")
                    });
                }
                PackRelation::Identical => {
                    // Not a failure: the pack is already installed.
                    self.update_all.pack_notice = Some(tosec_job::already_have_text(
                        pack.dats.len(),
                        pack.imported_unix_seconds,
                    ));
                    return None;
                }
                PackRelation::Update {
                    unchanged,
                    changed,
                    added,
                    removed,
                } => {
                    older.push(pack);
                    update_note.get_or_insert_with(|| format!(
                        "Updated release of the pack you already have: {changed} changed, {added} new, {removed} no longer included, {unchanged} unchanged. Your previous choices were kept. The older pack stays until you remove it."
                    ));
                }
                PackRelation::Unrelated => {}
            }
        }
        let ticks = carry_ticks_from(&older, &inventory.dats);
        let news = ticks.notes();
        if let Some(note) = &mut update_note {
            note.extend(news.iter().map(|line| format!(" {line}.")));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        if !inventory.unreadable_dats.is_empty() {
            let files: Vec<String> = inventory
                .unreadable_dats
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            let left_out = format!(
                "{} catalogue file(s) could not be read and were left out; the rest was imported: {}.",
                files.len(),
                files
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            );
            update_note = Some(match update_note {
                Some(note) => format!("{note} {left_out}"),
                None => left_out,
            });
        }
        let pack_id = inventory.pack_id.clone();
        let mut next = self.tosec_packs.to_vec();
        next.retain(|pack| pack.pack_id != pack_id);
        next.push(PersistedTosecPack {
            pack_id: inventory.pack_id,
            root_path: inventory.pack_root,
            imported_unix_seconds: now,
            selections: ticks.selections,
            ticked_dats: ticks.ticked_dats,
            away_dats: ticks.away_dats,
            news,
            dats: inventory.dats,
        });
        next.sort_by(|left, right| left.pack_id.cmp(&right.pack_id));
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                Some(RegisteredPack {
                    pack_id,
                    decided: ticks.decided,
                    update_note,
                })
            }
            Err(error) => {
                self.tosec_action_error = Some(error.to_string());
                None
            }
        }
    }

    /// Lines for Activity since the last call.
    pub(crate) fn take_activity_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.update_all.activity_notes)
    }

    /// Removing a pack changes its saved selection/inventory configuration
    /// only. Already registered local DAT entries remain until the user makes
    /// an explicit selection application while the pack still exists.
    fn remove_tosec_pack(&mut self, pack_id: &str) {
        self.tosec_action_error = None;
        if self.tosec_load_error.is_some() {
            self.tosec_action_error = Some(
                "Not changing TOSEC release packs: existing pack configuration could not be read."
                    .to_string(),
            );
            return;
        }
        let mut next = self.tosec_packs.to_vec();
        let before = next.len();
        next.retain(|pack| pack.pack_id != pack_id);
        if next.len() == before {
            return;
        }
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                self.forget_pack_note(pack_id);
            }
            Err(error) => self.tosec_action_error = Some(error.to_string()),
        }
    }

    fn set_tosec_selection(&mut self, pack_id: &str, key: TosecSelectionKey, enabled: bool) {
        self.tosec_action_error = None;
        if self.tosec_load_error.is_some() {
            self.tosec_action_error = Some(
                "Not changing TOSEC release packs: existing pack configuration could not be read."
                    .to_string(),
            );
            return;
        }
        let mut next = self.tosec_packs.to_vec();
        let Some(pack) = next.iter_mut().find(|pack| pack.pack_id == pack_id) else {
            return;
        };
        if enabled {
            let selected_group: Vec<_> = pack
                .dats
                .iter()
                .filter(|dat| dat.selection_key() == key)
                .collect();
            if selected_group.is_empty() {
                self.tosec_action_error = Some(
                    "That TOSEC selection group is no longer present in the stored inventory."
                        .to_string(),
                );
                return;
            }
            if selected_group.iter().any(|dat| tosec_dat_is_deferred(dat)) {
                self.tosec_action_error = Some(
                    "TOSEC-ISO and TOSEC-PIX catalogues are deferred by current TOSEC support and cannot be enabled."
                        .to_string(),
                );
                return;
            }
            pack.set_group(&key, true);
        } else {
            pack.set_group(&key, false);
        }
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                self.ticks_changed = true;
            }
            Err(error) => self.tosec_action_error = Some(error.to_string()),
        }
    }

    fn leave_out_tosec_catalogue(&mut self, pack_id: &str, relative_path: &Path) {
        self.tosec_action_error = None;
        let mut next = self.tosec_packs.to_vec();
        let Some(pack) = next.iter_mut().find(|pack| pack.pack_id == pack_id) else {
            return;
        };
        pack.leave_out(relative_path);
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                self.ticks_changed = true;
            }
            Err(error) => self.tosec_action_error = Some(error.to_string()),
        }
    }

    /// Bulk selection over every group of the pack whose label matches
    /// `filter`. One validated write; groups TOSEC support defers are never
    /// enabled. Changes the pending selection only.
    fn set_tosec_selection_matching(&mut self, pack_id: &str, filter: &str, enabled: bool) {
        self.tosec_action_error = None;
        if self.tosec_load_error.is_some() {
            self.tosec_action_error = Some(
                "Not changing TOSEC release packs: existing pack configuration could not be read."
                    .to_string(),
            );
            return;
        }
        let mut next = self.tosec_packs.to_vec();
        let Some(pack) = next.iter_mut().find(|pack| pack.pack_id == pack_id) else {
            return;
        };
        let normalized = filter.trim().to_ascii_lowercase();
        let mut groups: BTreeMap<TosecSelectionKey, bool> = BTreeMap::new();
        for dat in &pack.dats {
            let deferred = groups.entry(dat.selection_key()).or_insert(false);
            *deferred |= tosec_dat_is_deferred(dat);
        }
        for (key, deferred) in groups {
            if !tosec_group_label_matches(&key.label(), &normalized) {
                continue;
            }
            if enabled {
                if !deferred {
                    pack.set_group(&key, true);
                }
            } else {
                pack.set_group(&key, false);
            }
        }
        if !enabled {
            // So do ticks waiting for catalogues that are not there now.
            for key in pack.groups_with_ticks() {
                if tosec_group_label_matches(&key.label(), &normalized) {
                    pack.set_group(&key, false);
                }
            }
            // The page names those by catalogue, so the filter does too.
            for away in &mut pack.away_dats {
                away.on &= !tosec_group_label_matches(&away.dat.raw_catalogue_name, &normalized);
            }
            if normalized.is_empty() {
                pack.ticked_dats.clear();
            }
        }
        if next == *self.tosec_packs {
            return;
        }
        match save_tosec_packs(&self.tosec_packs_path, &next) {
            Ok(()) => {
                self.tosec_packs = next.into();
                self.ticks_changed = true;
            }
            Err(error) => self.tosec_action_error = Some(error.to_string()),
        }
    }

    fn tosec_managed_store(&self) -> Result<TosecManagedSnapshotStore, String> {
        TosecManagedSnapshotStore::new(self.managed_root.join("tosec-snapshots"))
            .map_err(|error| error.to_string())
    }

    /// Reads what is known of the pack in use again. Its file holds every
    /// catalogue of the pack (hundreds of megabytes) and is checked whole, so
    /// that is never done on this thread. The view stays as it was until then.
    fn refresh_tosec_managed_view(&mut self) {
        self.start_reading_managed_view();
        if cfg!(test) {
            self.wait_managed_view();
        }
    }

    fn start_reading_managed_view(&mut self) {
        let store = self.tosec_managed_store();
        let config_path = self.config_path.clone();
        let before = self.tosec_managed_view.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tosec-pack-in-use".into())
            .spawn(move || {
                let _ = sender.send(read_managed_view(store, &config_path, before));
            });
        match spawned {
            // An earlier reading that is still running is of no use any more.
            Ok(_) => self.tosec_managed_reading = Some(receiver),
            Err(error) => {
                self.tosec_managed_view.error =
                    Some(format!("The pack in use could not be read: {error}"));
            }
        }
    }

    /// Takes over what was read. While it is read, no pack is offered and no
    /// prepared one is taken into use: that depends on the one in use.
    fn poll_managed_view(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(reading) = self.tosec_managed_reading.as_ref() else {
            return false;
        };
        match reading.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(view) => self.tosec_managed_view = view,
            Err(TryRecvError::Disconnected) => {
                self.tosec_managed_view.error = Some("The pack in use could not be read.".into());
            }
        }
        self.tosec_managed_reading = None;
        true
    }

    fn wait_managed_view(&mut self) {
        if let Some(reading) = self.tosec_managed_reading.take()
            && let Ok(view) = reading.recv()
        {
            self.tosec_managed_view = view;
        }
    }

    fn stage_tosec_selection(&mut self, pack_id: &str) {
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
        let Some(pack) = self.tosec_packs.iter().find(|pack| pack.pack_id == pack_id) else {
            return;
        };
        if pack.selected_dats().next().is_none() {
            // Expected state, not a failure: the screen disables the button and
            // says "Tick at least one group of catalogues first."
            return;
        }
        // The saved list is only trusted once a fresh, complete listing of the
        // folder matches it; that is what makes `scan_complete: true` true.
        if let Err(error) =
            archivefs_core::dat::tosec_release_pack::verify_persisted_pack_is_complete(pack)
        {
            self.tosec_managed_error = Some(error);
            self.tosec_action_error = self.tosec_managed_error.clone();
            self.refresh_tosec_managed_view();
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let result = self.tosec_managed_store().and_then(|store| {
            let mut candidate = store
                .stage_saved_pack(pack, now)
                .map_err(|error| error.to_string())?;
            candidate
                .look_up_catalogues_in_use(&self.config_path)
                .map_err(|error| error.to_string())?;
            let preview = store
                .preview_activation(&candidate)
                .map_err(|error| error.to_string())?;
            Ok((candidate, preview))
        });
        match result {
            Ok((candidate, preview)) => {
                self.tosec_managed_preview = Some(TosecManagedPreviewView {
                    release_identifier: preview.release_identifier,
                    release_version: preview.release_version,
                    dat_count: preview.dat_count,
                    selected_group_count: preview.selected_group_count,
                    total_snapshot_bytes: preview.total_snapshot_bytes,
                    differs_from_active: preview.differs_from_active,
                    revision_comparison: preview.revision_comparison,
                    unusable: candidate.unusable_text(),
                    by_release: candidate.by_release.clone(),
                });
                self.tosec_managed_staged = Some(candidate);
                self.ticks_changed = false;
            }
            Err(error) => {
                self.tosec_managed_error = Some(error);
                self.tosec_action_error = self.tosec_managed_error.clone();
            }
        }
        self.refresh_tosec_managed_view();
    }

    fn activate_tosec_snapshot(&mut self, pack_id: &str) {
        self.start_tosec_activation(pack_id);
    }

    fn reload_registry_after_tosec_activation(
        &mut self,
        outcome: archivefs_core::dat::tosec_release_pack::TosecRegistrationOutcome,
        pack_id: &str,
    ) {
        self.tosec_last_apply = Some(TosecApplyView {
            pack_id: pack_id.to_string(),
            registered: outcome.registered.len(),
            already_registered: outcome.already_registered.len(),
            removed: outcome.removed.len(),
            deferred: outcome.deferred.len(),
            conflicts: outcome.conflicts.len(),
            failed: outcome.failed.len(),
        });
        match load_dat_sources_config_with_revision(&self.config_path) {
            Ok((config, revision)) => {
                let (registry, problems) = DatSourceRegistry::from_config(&config);
                self.saved = registry.clone();
                self.saved_revision = Some(revision);
                self.draft = registry;
                self.load_problems = problems;
            }
            Err(error) => {
                self.tosec_action_error = Some(format!(
                    "TOSEC snapshot activated, but the local catalogue list could not be reloaded: {error}"
                ))
            }
        }
        if !outcome.failed.is_empty() {
            self.tosec_action_error = Some(format!(
                "{} managed TOSEC catalogue(s) could not be registered; the active snapshot remains intact.",
                outcome.failed.len()
            ));
        } else if !outcome.conflicts.is_empty() {
            self.tosec_action_error = Some(format!(
                "{} managed TOSEC DAT(s) conflicted with existing sources; those entries were preserved.",
                outcome.conflicts.len()
            ));
        }
    }

    /// Starts the only network-capable managed-DAT operation. This is called
    /// solely from an explicit page action, never while loading or rendering.
    fn start_managed_dat_operation(
        &mut self,
        source_id: ManagedDatSourceId,
        operation: ManagedDatOperation,
    ) {
        if self.is_busy() || self.managed_load_error.is_some() {
            return;
        }
        let descriptor = match self.managed_sources.descriptors().and_then(|descriptors| {
            descriptors
                .into_iter()
                .find(|descriptor| descriptor.source_id() == &source_id)
                .ok_or_else(|| {
                    archivefs_core::ArchiveFsError::Config(
                        "managed DAT source is not configured".to_string(),
                    )
                })
        }) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.managed_action_error = Some(error.to_string());
                return;
            }
        };
        let source_key = managed_source_key(&source_id);
        if operation == ManagedDatOperation::Update
            && !matches!(
                self.managed_statuses.get(&source_key),
                Some(ManagedDatStatusView::UpdateAvailable { .. })
            )
        {
            return;
        }
        self.managed_action_error = None;
        self.managed_statuses.insert(
            source_key,
            match operation {
                ManagedDatOperation::Check => ManagedDatStatusView::Checking,
                ManagedDatOperation::Update => ManagedDatStatusView::Updating,
            },
        );
        let managed_root = self.managed_root.clone();
        let (sender, messages) = sync_channel(1);
        let worker_source_id = source_id.clone();
        std::thread::spawn(move || {
            let now_unix_seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let options = ManagedDatUpdateOptions::new(managed_root, now_unix_seconds);
            let transport = HttpsManagedDatTransport::default();
            let result = match operation {
                ManagedDatOperation::Check => {
                    check_managed_dat_update(&descriptor, &options, &transport)
                }
                ManagedDatOperation::Update => {
                    update_managed_dat(&descriptor, &options, &transport)
                }
            };
            let _ = sender.send(ManagedDatJobMessage {
                source_id: worker_source_id,
                result,
            });
        });
        self.managed_job = Some(RunningManagedDatJob {
            source_id,
            messages,
        });
    }

    /// Drains one terminal managed-DAT operation and refreshes only the
    /// display state. The core operation itself has already atomically
    /// preserved or promoted the snapshot before this point.
    fn poll_managed_dat_job(&mut self) -> bool {
        let Some(job) = self.managed_job.as_mut() else {
            return false;
        };
        match job.messages.try_recv() {
            Ok(message) => {
                if let Some((dat_source_id, upstream_revision)) =
                    managed_update_stale_mark_target(&message.source_id, &message.result)
                {
                    self.mark_dat_source_stale_after_update(
                        &dat_source_id,
                        Some(&upstream_revision),
                    );
                }
                let status = match message.result {
                    Ok(outcome) => managed_dat_status_from_outcome(outcome),
                    Err(error) => ManagedDatStatusView::Failed {
                        detail: error.to_string(),
                    },
                };
                self.managed_statuses
                    .insert(managed_source_key(&message.source_id), status);
                self.managed_job = None;
                self.start_catalogue_check();
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.managed_statuses.insert(
                    managed_source_key(&job.source_id),
                    ManagedDatStatusView::Failed {
                        detail: "Managed DAT worker stopped before reporting a result".to_string(),
                    },
                );
                self.managed_job = None;
                true
            }
        }
    }

    fn mark_dat_source_stale_after_update(
        &mut self,
        source_id: &str,
        current_revision: Option<&str>,
    ) {
        let Some(database_path) = self.database_path.clone() else {
            return;
        };
        if let Err(error) = mark_dat_source_stale(&database_path, source_id, current_revision) {
            self.managed_action_error = Some(format!(
                "Managed DAT updated, but existing audit results could not be marked stale: {error}"
            ));
        }
    }

    /// The DAT `<version>` and ecosystem the most recent successful
    /// validation *this session* recorded for `source_id`, if any. Used
    /// only to (a) decide canonical vs Arcade coverage and (b) supply the
    /// "current revision" for the core's currentness check. Never re-parses
    /// anything.
    fn session_validated_version_and_ecosystem(
        &self,
        source_id: &str,
    ) -> (
        Option<String>,
        Option<archivefs_core::dat::model::DatEcosystem>,
    ) {
        let Some(report) = self.validations.get(source_id) else {
            return (None, None);
        };
        for file in &report.files {
            if let DatFileOutcome::Parsed {
                ecosystem, version, ..
            } = &file.outcome
            {
                return (version.clone(), Some(*ecosystem));
            }
        }
        (None, None)
    }

    /// Reads one source's DAT coverage from the authoritative core
    /// aggregation and caches it. Synchronous: this is a bounded database
    /// read (one/two `GROUP BY`-shaped queries plus one small scoped scan),
    /// the same shape as [`Self::mark_dat_source_stale_after_update`]. It
    /// never parses a DAT, never opens a ROM, never hashes, never starts an
    /// audit.
    fn load_coverage(&mut self, id: &str) {
        let Some(database_path) = self.database_path.clone() else {
            self.coverage_cache.insert(
                id.to_string(),
                CoverageCacheEntry {
                    result: Err(
                        "No library database is configured, so coverage cannot be read."
                            .to_string(),
                    ),
                    missing_names: Vec::new(),
                    missing_next_offset: 0,
                    missing_has_more: false,
                },
            );
            return;
        };
        let Some(entry) = self.draft.get(id).cloned() else {
            return;
        };
        let platform = entry.platform.clone();
        let configured = entry.enabled;

        // The inventory metadata row (if any) tells us the recorded
        // ecosystem and revision without a re-parse. A fresher signal from
        // this session's own validation overrides both.
        let (session_version, session_ecosystem) = self.session_validated_version_and_ecosystem(id);

        let outcome = archivefs_core::Database::open_or_create(&database_path).and_then(
            |database| -> archivefs_core::Result<(CoverageCacheEntry, ())> {
                let meta = database.expected_dat_inventory_meta(id)?;
                let recorded_ecosystem = meta.as_ref().and_then(|meta| meta.ecosystem);
                let recorded_revision = meta.as_ref().and_then(|meta| meta.source_revision.clone());
                // Absence of a fresher session signal is not drift: fall
                // back to the recorded revision so an untouched source reads
                // as current, not stale.
                let current_revision = session_version.clone().or(recorded_revision);
                let ecosystem = session_ecosystem.or(recorded_ecosystem);
                let arcade = ecosystem.map(is_arcade_ecosystem).unwrap_or(false);

                let platform_for_scope = platform.clone().unwrap_or_default();
                let scope = archivefs_core::dat::coverage::CoverageSourceScope {
                    source_platform: platform.as_deref(),
                    current_source_revision: current_revision.as_deref(),
                    configured,
                };

                if arcade {
                    let coverage =
                        database.arcade_dat_set_coverage(&platform_for_scope, id, scope)?;
                    Ok((
                        CoverageCacheEntry {
                            result: Ok(CoverageCoreOutcome::Arcade(Box::new(coverage))),
                            missing_names: Vec::new(),
                            missing_next_offset: 0,
                            missing_has_more: false,
                        },
                        (),
                    ))
                } else {
                    let coverage =
                        database.platform_dat_coverage(&platform_for_scope, id, scope)?;
                    // Pre-fetch the first page of missing identities so
                    // "View missing games" is instant. Bounded.
                    let (missing_names, missing_has_more) = match coverage.missing_count {
                        Some(missing) if missing > 0 => {
                            let page = database.missing_dat_canonical_identities(
                                &platform_for_scope,
                                id,
                                scope,
                                MISSING_PAGE_SIZE,
                                0,
                            )?;
                            let has_more = page.len() as u32 == MISSING_PAGE_SIZE;
                            (page, has_more)
                        }
                        _ => (Vec::new(), false),
                    };
                    Ok((
                        CoverageCacheEntry {
                            result: Ok(CoverageCoreOutcome::Canonical(Box::new(coverage))),
                            missing_names: missing_names.clone(),
                            missing_next_offset: missing_names.len() as u32,
                            missing_has_more,
                        },
                        (),
                    ))
                }
            },
        );

        let cache_entry = match outcome {
            Ok((entry, ())) => entry,
            Err(error) => CoverageCacheEntry {
                result: Err(format!("Coverage could not be read: {error}")),
                missing_names: Vec::new(),
                missing_next_offset: 0,
                missing_has_more: false,
            },
        };
        self.coverage_cache.insert(id.to_string(), cache_entry);
    }

    /// Fetches the next bounded page of missing canonical identities for a
    /// source whose coverage is already loaded.
    fn load_more_coverage_missing(&mut self, id: &str) {
        let Some(database_path) = self.database_path.clone() else {
            return;
        };
        let Some(entry) = self.draft.get(id).cloned() else {
            return;
        };
        let Some(cache) = self.coverage_cache.get(id) else {
            return;
        };
        if !cache.missing_has_more {
            return;
        }
        let offset = cache.missing_next_offset;
        let platform = entry.platform.clone().unwrap_or_default();
        let configured = entry.enabled;
        let (session_version, _) = self.session_validated_version_and_ecosystem(id);

        let result =
            archivefs_core::Database::open_or_create(&database_path).and_then(|database| {
                let meta = database.expected_dat_inventory_meta(id)?;
                let recorded_revision = meta.and_then(|meta| meta.source_revision);
                let current_revision = session_version.or(recorded_revision);
                let scope = archivefs_core::dat::coverage::CoverageSourceScope {
                    source_platform: entry.platform.as_deref(),
                    current_source_revision: current_revision.as_deref(),
                    configured,
                };
                database.missing_dat_canonical_identities(
                    &platform,
                    id,
                    scope,
                    MISSING_PAGE_SIZE,
                    offset,
                )
            });

        if let Ok(page) = result
            && let Some(cache) = self.coverage_cache.get_mut(id)
        {
            let has_more = page.len() as u32 == MISSING_PAGE_SIZE;
            cache.missing_next_offset += page.len() as u32;
            cache.missing_names.extend(page);
            cache.missing_has_more = has_more;
        }
    }

    /// Swaps a managed source's current and previous local snapshot.
    /// Synchronous and offline: unlike Check/Update this never spawns the
    /// network worker thread, never constructs an
    /// [`archivefs_core::dat::updates::HttpsManagedDatTransport`], and never
    /// builds a [`ManagedDatUpdateOptions`] - there is no request to make.
    /// The core call re-validates both snapshots exist and are owned before
    /// touching anything, so a missing or corrupt object is reported as a
    /// failure here rather than partially applied.
    fn rollback_managed_dat(&mut self, source_id: ManagedDatSourceId) {
        if self.is_busy() || self.managed_load_error.is_some() {
            return;
        }
        let descriptor = match self.managed_sources.descriptors().and_then(|descriptors| {
            descriptors
                .into_iter()
                .find(|descriptor| descriptor.source_id() == &source_id)
                .ok_or_else(|| {
                    archivefs_core::ArchiveFsError::Config(
                        "managed DAT source is not configured".to_string(),
                    )
                })
        }) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.managed_action_error = Some(error.to_string());
                return;
            }
        };
        self.managed_action_error = None;
        let source_key = managed_source_key(&source_id);
        match rollback_managed_dat_to_previous(&self.managed_root, &descriptor) {
            Ok(_state) => {
                self.managed_statuses
                    .insert(source_key, ManagedDatStatusView::RolledBack);
            }
            Err(error) => {
                self.managed_statuses.insert(
                    source_key,
                    ManagedDatStatusView::Failed {
                        detail: error.to_string(),
                    },
                );
            }
        }
    }

    /// Remembers, before a system is chosen for a catalogue without one,
    /// whether EmuWiz may still set it by itself.
    fn note_before_choice(&mut self, id: &str) {
        // One only cleared here, and not saved, still has the earlier note.
        let still_saved = self
            .saved
            .get(id)
            .is_some_and(|entry| entry.platform.is_some());
        if let Some(entry) = self.draft.get(id)
            && entry.platform.is_none()
            && !still_saved
        {
            self.declined_before_choice
                .insert(id.to_string(), entry.automatic_system_declined);
        }
    }

    /// [`Self::assign_platform_now`] for the saved list shown as
    /// `display_name` (Rename Games's "Use it"): refused when no saved list,
    /// or more than one, has that name. Take it back with an empty system.
    pub(crate) fn assign_named_list(
        &mut self,
        display_name: &str,
        platform: &str,
    ) -> Result<String, String> {
        let ids: Vec<String> = self
            .saved
            .entries()
            .iter()
            .filter(|entry| entry.display_name == display_name)
            .map(|entry| entry.id.clone())
            .collect();
        match ids.as_slice() {
            [id] => {
                let id = id.clone();
                self.note_before_choice(&id);
                self.assign_platform_now(&id, platform, false)
            }
            [] => Err(format!(
                "Not saved: no catalogue named {display_name} is in your setup."
            )),
            _ => Err(format!(
                "Not saved: more than one catalogue is named {display_name}; choose it in DAT Catalogues."
            )),
        }
    }

    /// Saves only `id`'s system assignment, through the same registry writer
    /// as Save. Refuses an unknown system, a catalogue not yet saved, or one
    /// already assigned to another system unless `replaces`; on any failure
    /// nothing changes.
    fn assign_platform_now(
        &mut self,
        id: &str,
        platform: &str,
        replaces: bool,
    ) -> Result<String, String> {
        if self.load_error.is_some() {
            return Err("Not saved: the existing catalogue list could not be read.".into());
        }
        // An empty system takes back a choice the person made here: the
        // catalogue goes back to having no system.
        let clearing = platform.is_empty();
        if !clearing && archivefs_core::canonical_platform_for_alias(platform) != Some(platform) {
            return Err(format!("Not saved: {platform} is not a known system."));
        }
        let mut next = self.saved.clone();
        let Some(entry) = next.get_mut(id) else {
            return Err(
                "Not saved: this catalogue is not in your saved setup yet. Use Save setup first."
                    .into(),
            );
        };
        if clearing {
            let declined = self.declined_before_choice.get(id).copied();
            let take_back = |entry: &mut DatSourceEntry| {
                entry.set_platform_by_person(None);
                // Undo is no "no" to a system that proves itself later.
                if let Some(declined) = declined {
                    entry.automatic_system_declined = declined;
                }
            };
            if !entry.platform_chosen_by_person {
                // Chosen beside other changes, and not saved yet.
                if entry.platform.is_none()
                    && let Some(draft) = self.draft.get_mut(id)
                    && draft.platform_chosen_by_person
                {
                    take_back(draft);
                    let name = draft.display_name.clone();
                    self.declined_before_choice.remove(id);
                    return Ok(format!("{name} is without a system again."));
                }
                return Err(
                    "Nothing to undo: you did not choose a system for this catalogue.".into(),
                );
            }
            take_back(entry);
            let name = entry.display_name.clone();
            self.save_checked(&next)
                .map_err(|error| format!("{} Nothing was changed.", not_saved(&error)))?;
            self.take_saved(next);
            if let Some(draft) = self.draft.get_mut(id) {
                take_back(draft);
            }
            self.declined_before_choice.remove(id);
            // What was saved with it meanwhile rested on the choice.
            self.mark_results_stale_in_background(vec![id.to_string()]);
            return Ok(format!("Saved: {name} is no longer used for a system."));
        }
        if !replaces
            && entry.platform.as_deref().is_some_and(|current| {
                archivefs_core::canonical_platform_for_alias(current) != Some(platform)
            })
        {
            return Err("Not saved: this catalogue is already assigned to another system.".into());
        }
        let was_without = entry.platform.is_none();
        let declined = entry.automatic_system_declined;
        entry.set_platform_by_person(Some(platform.to_string()));
        let name = entry.display_name.clone();
        self.save_checked(&next)
            .map_err(|error| format!("{} Nothing was changed.", not_saved(&error)))?;
        self.take_saved(next);
        if was_without {
            self.declined_before_choice.insert(id.to_string(), declined);
        }
        if let Some(draft) = self.draft.get_mut(id) {
            draft.set_platform_by_person(Some(platform.to_string()));
        }
        Ok(format!("Saved: {name} is now used for {platform}."))
    }

    fn save(&mut self) {
        if self.load_error.is_some() {
            self.save_state = DatSaveState::Failed(
                "Not saving: the existing catalogue list could not be read, and overwriting it \
                 would discard it."
                    .to_string(),
            );
            return;
        }
        self.save_registry(self.draft.clone(), &[]);
    }

    /// Saves `next` as the catalogue list, marks the results of the lists it
    /// changes for another look, and says whether it was saved. `same_file`
    /// names lists returning with exactly the file their results came from.
    fn save_registry(&mut self, next: DatSourceRegistry, same_file: &[String]) -> bool {
        let stale_sources = next
            .entries()
            .iter()
            .filter_map(|after| {
                let should_stale = self
                    .saved
                    .get(&after.id)
                    .map(|before| source_requires_dat_identity_stale_mark(before, after))
                    .unwrap_or_else(|| !same_file.contains(&after.id));
                should_stale.then_some(after.id.clone())
            })
            .collect::<Vec<_>>();
        // The same list for another system: what was found with it for the
        // former one does not count, although its content is the same.
        let other_system: Vec<String> = stale_sources
            .iter()
            .filter(|id| {
                let (before, after) = (self.saved.get(id), next.get(id));
                before.zip(after).is_some_and(|(before, after)| {
                    before.display_name == after.display_name
                        && before.platform.is_some()
                        && after.platform.is_some()
                        && before.platform != after.platform
                })
            })
            .cloned()
            .collect();
        // Lists an import replaced and gave no place of their own. One the
        // person took off is recorded as that; its results end with it.
        let by_person = |id: &String| {
            next.removals()
                .iter()
                .any(|removal| next.removal_took(&removal.batch, id))
        };
        let let_go: Vec<String> = self
            .saved
            .entries()
            .iter()
            .filter(|entry| entry.enabled && next.get(&entry.id).is_none())
            .map(|entry| entry.id.clone())
            .filter(|id| !by_person(id))
            .collect();
        let signalled = self.identity_enrichment_generation;
        match self.save_checked(&next) {
            Ok(()) => {
                let before = self.saved.clone();
                self.take_saved(next);
                self.remember_way_back(&before);
                self.save_state = DatSaveState::Saved;
                if !stale_sources.is_empty() {
                    // The same list with new contents.
                    self.signal_identification_since(signalled);
                }
                let replaced: Vec<String> = stale_sources.into_iter().chain(let_go).collect();
                // Only a list that was in use can leave results that stand:
                // not one switched off, nor one removed whose id is another's.
                let ended = (replaced.iter())
                    .filter(|id| {
                        self.taking_back || !before.get(id).is_some_and(|list| list.enabled)
                    })
                    .cloned()
                    .collect();
                self.suggested.takes_back(ended);
                self.mark_results_stale(&replaced);
                if !other_system.is_empty() {
                    self.mark_results_stale_in_background(other_system);
                }
                true
            }
            Err(error) => {
                self.save_state = DatSaveState::Failed(error);
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn draft_for_tests(&mut self, id: &str, path: &Path, platform: &str) {
        let entry = self.draft.get_mut(id).unwrap();
        entry.path = path.to_path_buf();
        entry.set_platform_by_person(Some(platform.to_string()));
    }

    /// Lets every game whose saved result came from one of these catalogues be
    /// checked again. Other results are not touched.
    fn mark_results_stale(&mut self, source_ids: &[String]) {
        let Some(database_path) = self.database_path.clone() else {
            return;
        };
        if source_ids.is_empty() {
            return;
        }
        // A test sees the library as it is once the worker is through.
        if cfg!(test) {
            let result = carry_over_then_mark(
                &database_path,
                &self.saved,
                &self.managed_config_path,
                &self.managed_root,
                source_ids,
                &self.suggested.taken_back(),
            );
            return self.results_marked(result);
        }
        self.carry_results_over_in_background(source_ids.to_vec());
    }

    /// Carries the saved results over to the lists just saved, then marks the
    /// rest, on a worker. If EmuWiz ends meanwhile, the next start finishes it.
    fn carry_results_over_in_background(&mut self, source_ids: Vec<String>) {
        let Some(database_path) = self.database_path.clone() else {
            return;
        };
        self.suggested.carrying(&self.config_path, &source_ids);
        // One at a time, each with the lists as they are then: an earlier one
        // that ended last would carry results over to lists already replaced.
        if self.carrying.is_some() {
            self.carry_next.extend(source_ids);
            return;
        }
        let lists = self.saved.clone();
        let (managed, root) = (self.managed_config_path.clone(), self.managed_root.clone());
        let ids = source_ids.clone();
        let taken_back = self.suggested.taken_back();
        self.carrying = self.work_on_results(source_ids, move || {
            carry_over_then_mark(&database_path, &lists, &managed, &root, &ids, &taken_back)
        });
    }

    fn work_on_results(
        &mut self,
        source_ids: Vec<String>,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> Option<MarkingStale> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-results".to_string())
            .spawn(move || {
                let _ = sender.send(work());
            });
        match spawned {
            Ok(_) => Some((source_ids, receiver)),
            // Left for the next start.
            Err(error) => {
                self.results_marked(Err(error.to_string()));
                None
            }
        }
    }

    /// The same on a worker: the library may be busy with a check, and the
    /// window must not wait for it. Identification looks again afterwards.
    fn mark_results_stale_in_background(&mut self, source_ids: Vec<String>) {
        let Some(database_path) = self.database_path.clone() else {
            return;
        };
        // If EmuWiz is closed meanwhile, the next start finishes it.
        self.suggested.marking(&self.config_path, &source_ids);
        if self.carrying.is_some() {
            self.mark_next.extend(source_ids);
            return;
        }
        let ids = source_ids.clone();
        let work =
            self.work_on_results(source_ids, move || results_stale_for(&database_path, &ids));
        self.marking_stale.extend(work);
    }

    fn poll_marking_stale(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let mut answers = Vec::new();
        let mut still_runs = |(ids, receiver): &mut MarkingStale| {
            let answer = match receiver.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(answer) => answer,
                Err(TryRecvError::Disconnected) => Err("the work stopped early".to_string()),
            };
            answers.push((std::mem::take(ids), answer));
            false
        };
        self.marking_stale.retain_mut(&mut still_runs);
        if self.carrying.as_mut().is_some_and(|work| !still_runs(work)) {
            self.carrying = None;
        }
        let changed = !answers.is_empty();
        for (ids, answer) in answers {
            if answer.is_ok() {
                let running = &self.marking_stale;
                let (carrying, next) = (&self.carrying, &self.carry_next);
                let mark_next = &self.mark_next;
                let done = |id: &String| {
                    ids.contains(id)
                        && !next.contains(id)
                        && !mark_next.contains(id)
                        && !carrying.iter().any(|(more, _)| more.contains(id))
                        && !running.iter().any(|(more, _)| more.contains(id))
                };
                self.suggested.marked(&self.config_path, done);
            }
            self.results_marked(answer);
            self.identity_enrichment_generation += 1;
        }
        if self.carrying.is_none() && !self.carry_next.is_empty() {
            let next = std::mem::take(&mut self.carry_next);
            self.carry_results_over_in_background(next.into_iter().collect());
        }
        if self.carrying.is_none() && !self.mark_next.is_empty() {
            let next = std::mem::take(&mut self.mark_next);
            self.mark_results_stale_in_background(next.into_iter().collect());
        }
        changed
    }

    fn results_marked(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.action_error = Some(self.suggested.not_marked(&error));
        }
    }

    /// The catalogue list now on disk. When other lists are in use than
    /// before (one imported, replaced, removed, switched on or off, or given
    /// or losing its system), identification looks again now, not only after
    /// the next start.
    fn take_saved(&mut self, registry: DatSourceRegistry) {
        let changed = catalogues_in_use(&self.saved) != catalogues_in_use(&registry);
        self.saved = registry;
        if changed {
            self.identity_enrichment_generation += 1;
        }
    }

    /// Asks identification to look again, once, whether or not the save made
    /// since `before` already did.
    fn signal_identification_since(&mut self, before: u64) {
        if self.identity_enrichment_generation == before {
            self.identity_enrichment_generation += 1;
        }
    }

    /// Writes the health that checks just run recorded on the draft into the
    /// saved catalogue list, and nothing else: edits the person made stay
    /// unsaved drafts, and no result is marked for another look. A validation
    /// result (Checked time, entry count, health) therefore survives a restart
    /// without a Save press, like the expected list its check stored. When the
    /// settings file changed meanwhile or cannot be written, the result stays
    /// an unsaved change as before and the last saved state is untouched.
    fn record_validation_results(&mut self) {
        if self.load_error.is_some() || self.saved_revision.is_none() {
            return;
        }
        let ids: Vec<String> = self.validations.keys().cloned().collect();
        let mut next = self.saved.clone();
        let mut any = false;
        for id in ids {
            let (Some(drafted), Some(entry)) = (self.draft.get(&id), next.get_mut(&id)) else {
                continue;
            };
            if entry.health != drafted.health {
                entry.set_health(drafted.health.clone());
                any = true;
            }
        }
        if !any {
            return;
        }
        // The same rule as a Save: a check that found a catalogue changed
        // lets every game decided by its older contents be looked at again.
        let stale_sources = next
            .entries()
            .iter()
            .filter(|after| {
                self.saved
                    .get(&after.id)
                    .is_some_and(|before| source_requires_dat_identity_stale_mark(before, after))
            })
            .map(|after| after.id.clone())
            .collect::<Vec<_>>();
        let signalled = self.identity_enrichment_generation;
        if self.save_checked(&next).is_ok() {
            self.take_saved(next);
            if !stale_sources.is_empty() {
                self.signal_identification_since(signalled);
            }
            let off = (stale_sources.iter())
                .filter(|id| !self.saved.get(id).is_some_and(|list| list.enabled))
                .cloned()
                .collect();
            self.suggested.takes_back(off);
            self.mark_results_stale(&stale_sources);
        }
    }

    /// Saves `registry` only if the settings file is still exactly what this
    /// page last read or wrote, and remembers the new revision.
    fn save_checked(&mut self, registry: &DatSourceRegistry) -> Result<(), String> {
        let Some(revision) = self.saved_revision.as_ref() else {
            return Err(
                "the existing catalogue list could not be read, and overwriting it would discard it"
                    .to_string(),
            );
        };
        let revision = save_dat_sources_config_if_unchanged(
            &self.config_path,
            revision,
            &registry.to_config(),
        )
        .map_err(|error| error.to_string())?;
        self.saved_revision = Some(revision);
        Ok(())
    }

    /// Re-reads the settings from disk, discarding unsaved edits on this
    /// page. Offered after a save is refused because the file changed.
    fn reload_setup(&mut self) {
        if self.is_busy() {
            return;
        }
        match load_dat_sources_config_with_revision(&self.config_path) {
            Ok((config, revision)) => {
                let (registry, problems) = DatSourceRegistry::from_config(&config);
                self.take_saved(registry.clone());
                self.saved_revision = Some(revision);
                self.list_changes_read();
                self.draft = registry;
                self.load_problems = problems;
                self.load_error = None;
                self.save_state = DatSaveState::Idle;
                // Undo is read from the saved receipts, so it stays
                // available after a reload.
                self.recognition_message = None;
            }
            Err(error) => self.load_error = Some(error.to_string()),
        }
    }

    /// The recognition summary for the catalogues as they are on this page.
    fn recognition_view(&self) -> RecognitionView {
        use archivefs_core::dat::sources::recognition::last_undoable_apply;
        let recognition = self.file_looks.recognition(&self.storage, &self.draft);
        RecognitionView {
            rows: recognition.rows,
            safe: recognition.safe,
            undo: last_undoable_apply(&self.saved),
            message: self.recognition_message.clone(),
            checks_finished: self.recognition_checks_finished,
        }
    }

    /// "Apply all safe matches": sets exactly the previewed systems, all or
    /// nothing, after re-checking the settings file and every catalogue.
    fn apply_recognised(
        &mut self,
        preview: Vec<archivefs_core::dat::sources::recognition::SafeMatch>,
    ) {
        self.recognition_message = Some(self.try_apply_recognised(preview));
    }

    fn try_apply_recognised(
        &mut self,
        preview: Vec<archivefs_core::dat::sources::recognition::SafeMatch>,
    ) -> Result<String, String> {
        if self.is_busy() {
            return Err("Nothing was changed: wait for the current check to finish.".into());
        }
        let Some(revision) = self.saved_revision.clone() else {
            return Err("Nothing was changed: your catalogue list could not be read.".into());
        };
        let applied = archivefs_core::dat::sources::recognition::apply_safe_matches(
            &self.config_path,
            &revision,
            &self.draft,
            &preview,
        )
        .map_err(|refusal| refusal.to_string())?;
        self.saved_revision = Some(applied.revision.clone());
        // Apply writes catalogue settings and Undo receipts only. It never
        // opens the library database: saved verification for a catalogue
        // whose file changed is rejected when it is read, because the
        // catalogue's current SHA-256 no longer matches the one saved with
        // the evidence (see `ConfiguredCatalogue::check_saved_identity`).
        for item in &applied.applied {
            if let (Some(saved), Some(draft)) = (
                applied.registry.get(&item.source_id),
                self.draft.get_mut(&item.source_id),
            ) {
                draft.platform = saved.platform.clone();
                draft.platform_recognised_from = saved.platform_recognised_from.clone();
                draft.recognition_receipt = saved.recognition_receipt.clone();
                draft.platform_chosen_by_person = saved.platform_chosen_by_person;
                draft.platform_from_suggestion = saved.platform_from_suggestion;
                draft.automatic_system_declined = saved.automatic_system_declined;
            }
        }
        self.take_saved(applied.registry);
        let count = applied.applied.len();
        Ok(format!(
            "Set the system for {count} catalogue{}. Nothing else was changed, and no game was read or checked.",
            if count == 1 { "" } else { "s" }
        ))
    }

    fn undo_recognised(&mut self) {
        self.recognition_message = Some(self.try_undo_recognised());
    }

    fn try_undo_recognised(&mut self) -> Result<String, String> {
        use archivefs_core::dat::sources::recognition::{last_undoable_apply, undo_apply};
        if self.is_busy() {
            return Err("Nothing was changed: wait for the current check to finish.".into());
        }
        let Some(last) = last_undoable_apply(&self.saved) else {
            return Err("There is nothing to undo.".into());
        };
        let Some(revision) = self.saved_revision.clone() else {
            return Err("Nothing was changed: your catalogue list could not be read.".into());
        };
        let undone =
            undo_apply(&self.config_path, &revision, &last.batch).map_err(
                |refusal| match refusal {
                    archivefs_core::dat::sources::recognition::ApplyRefusal::NothingToApply => {
                        "There is nothing to undo.".to_string()
                    }
                    other => other.to_string(),
                },
            )?;
        self.saved_revision = Some(undone.revision.clone());
        let from_batch: Vec<String> = self
            .draft
            .entries()
            .iter()
            .filter(|entry| {
                entry
                    .recognition_receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.batch == last.batch)
            })
            .map(|entry| entry.id.clone())
            .collect();
        // Take what Undo saved for every catalogue in the batch, as Apply
        // does: one left alone (changed since) also lost its recognised
        // label on disk, and the draft must not write it back.
        for id in from_batch {
            if let (Some(saved), Some(draft)) = (undone.registry.get(&id), self.draft.get_mut(&id))
            {
                draft.platform = saved.platform.clone();
                draft.platform_recognised_from = saved.platform_recognised_from.clone();
                draft.recognition_receipt = saved.recognition_receipt.clone();
                draft.platform_chosen_by_person = saved.platform_chosen_by_person;
                draft.platform_from_suggestion = saved.platform_from_suggestion;
                draft.automatic_system_declined = saved.automatic_system_declined;
            }
        }
        self.take_saved(undone.registry);
        let count = undone.cleared.len();
        let mut message = format!(
            "Undone: {count} catalogue{} no longer {} a system set.",
            if count == 1 { "" } else { "s" },
            if count == 1 { "has" } else { "have" }
        );
        if !undone.left_alone.is_empty() {
            message.push_str(&format!(
                " {} changed since then and {} left as {}: {}.",
                undone.left_alone.len(),
                if undone.left_alone.len() == 1 {
                    "was"
                } else {
                    "were"
                },
                if undone.left_alone.len() == 1 {
                    "it is"
                } else {
                    "they are"
                },
                undone.left_alone.join(", ")
            ));
        }
        Ok(message)
    }

    /// Adds a DAT the person chose, checks it, and saves it when the check
    /// passes. The save is only automatic when the page had no other unsaved
    /// edits, so nothing unrelated is ever written along with it.
    fn import_catalogue_file(&mut self, path: PathBuf) {
        self.import_under_name(path, None);
    }

    /// `name`: what the person called it, when the file's name says nothing.
    fn import_under_name(&mut self, path: PathBuf, name: Option<String>) {
        if self.is_busy() {
            return;
        }
        let was_clean = !self.is_dirty();
        let id = self.draft.suggest_id(&path);
        self.add(path, DatSourceKind::File);
        if self.action_error.is_some() {
            return;
        }
        if let (Some(name), Some(entry)) = (name, self.draft.get_mut(&id)) {
            entry.display_name = name;
        }
        self.start_validate(id.clone());
        if was_clean && self.job.is_some() {
            self.import_autosave = Some(id);
        }
    }

    /// After an imported catalogue's check: keeps it only when it passed.
    fn finish_import_autosave(&mut self) {
        let Some(id) = self.import_autosave.take() else {
            return;
        };
        let passed = self.validations.get(&id).is_some_and(|report| {
            matches!(
                report.state,
                DatHealthState::Valid | DatHealthState::ValidWithWarnings
            )
        });
        if passed && self.draft.get(&id).is_some() {
            self.save();
            self.last_import = Some(id);
        }
    }

    fn start_validate(&mut self, id: String) {
        if self.is_busy() {
            return;
        }
        let Some(entry) = self.draft.get(&id).cloned() else {
            return;
        };
        self.action_error = None;
        let (sender, messages) = sync_channel(PROGRESS_QUEUE_DEPTH);
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = self.limits;
        let name = entry.display_name.clone();
        let platform_display = authoritative_platform(&entry);
        let database_path = self.database_path.clone();

        std::thread::spawn(move || {
            send_progress(&sender, JobMessage::Progress(format!("Reading {name}…")));
            let (report, expected) = validate_dat_source(&entry, limits);
            persist_expected_inventory_if_valid(
                database_path.as_deref(),
                &report,
                &expected,
                &sender,
            );
            let _ = sender.send(JobMessage::Validated(Box::new(report)));
        });

        self.job = Some(RunningJob {
            kind: JobKind::Validate,
            source_id: id,
            cancel,
            cancel_requested: false,
            messages,
            latest: "Starting…".to_string(),
            started_at: Instant::now(),
            audit_progress: None,
            platform_display,
            bulk: None,
        });
    }

    /// Validates every currently configured source, sequentially, on one
    /// worker thread reusing [`validate_dat_source`] unchanged - the same
    /// authority [`Self::start_validate`] uses, run once per source instead
    /// of once. A no-op while any job is already running, exactly like
    /// [`Self::start_validate`].
    fn start_validate_all(&mut self) {
        self.arcade_setup_pending = false;
        self.start_validate_matching(false);
    }

    /// The one guided arcade step: see [`DatSourcesPageAction::SetUpArcadeVerification`].
    pub(crate) fn set_up_arcade_verification(&mut self) {
        if self.is_busy() {
            return;
        }
        // The check and the save below write the whole catalogue list, so
        // unrelated unsaved edits must never ride along with them.
        if self.is_dirty() {
            self.recognition_message = Some(Err(
                "Nothing was changed: you have unsaved catalogue changes. Save or discard them first, then set up arcade verification."
                    .to_string(),
            ));
            self.recognition_checks_finished += 1;
            return;
        }
        self.arcade_setup_pending = true;
        self.start_validate_matching(true);
        if self.job.is_none() {
            // Everything was already checked: go straight to the assignment.
            self.finish_arcade_setup();
        }
    }

    /// After the check: gives a valid MAME arcade catalogue the Arcade system
    /// (only that, through the journaled apply) and saves what the check
    /// recorded, so "needs checking" does not come back.
    fn finish_arcade_setup(&mut self) {
        self.arcade_setup_pending = false;
        let arcade: Vec<_> = archivefs_core::dat::sources::recognition::safe_matches(&self.draft)
            .into_iter()
            .filter(|item| item.platform == "Arcade")
            .collect();
        let applied = if arcade.is_empty() {
            Ok(String::new())
        } else {
            self.try_apply_recognised(arcade)
        };
        // A refused apply stops here: nothing further is saved.
        if let Err(error) = applied {
            self.recognition_message = Some(Err(error));
            self.recognition_checks_finished += 1;
            return;
        }
        self.save();
        self.recognition_message = Some(
            if let DatSaveState::Failed(error) = self.save_state.clone() {
                Err(error)
            } else if !self.has_usable_arcade_catalogue() {
                Err("No usable MAME catalogue was found. Add or enable a MAME catalogue, then set up arcade verification again."
                .to_string())
            } else {
                Ok("Arcade catalogues checked and saved.".to_string())
            },
        );
        self.recognition_checks_finished += 1;
    }

    /// An enabled MAME catalogue with a readable current header that is set
    /// to Arcade: the only state in which arcade setup has really worked.
    fn has_usable_arcade_catalogue(&self) -> bool {
        self.draft.entries().iter().any(|entry| {
            entry.enabled
                && entry.kind == DatSourceKind::File
                && entry
                    .platform
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case("Arcade"))
                && entry.display_name.to_ascii_lowercase().contains("mame")
                && entry.health.current_header().is_some()
                && !self.is_stale_now(entry)
        })
    }

    /// Whether a catalogue's file is another than the one that was checked, as
    /// far as its drive has said. Never waits.
    fn is_stale_now(&self, entry: &DatSourceEntry) -> bool {
        let look = self.storage.stat_shown(&entry.path, true).known();
        look.and_then(Bounded::answered).is_some_and(|file| {
            entry
                .health
                .is_stale_now(entry.kind, file.size, file.modified)
        })
    }

    /// Checks every catalogue, or (`only_unchecked`) just those whose header
    /// has not been recorded yet, such as catalogues just imported. Runs in
    /// the same bounded background job, with progress and Stop.
    fn start_validate_matching(&mut self, only_unchecked: bool) {
        if self.is_busy() {
            return;
        }
        self.action_error = None;
        self.last_validate_all_summary = None;
        let entries: Vec<DatSourceEntry> = self
            .draft
            .sorted_all()
            .into_iter()
            .filter(|entry| {
                !only_unchecked
                    || (entry.kind == DatSourceKind::File
                        && (entry.health.current_header().is_none() || self.is_stale_now(entry)))
            })
            .cloned()
            .collect();
        let total = entries.len();
        if total == 0 {
            // Nothing to schedule: report the (empty) summary immediately
            // rather than spawning a worker and a job for no sources.
            self.last_validate_all_summary = Some(ValidateAllSummary::default());
            return;
        }
        let (sender, messages) = sync_channel(PROGRESS_QUEUE_DEPTH);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let limits = self.limits;
        let database_path = self.database_path.clone();

        std::thread::spawn(move || {
            for entry in entries {
                // Checked between sources, never mid-parse: `validate_dat_source`
                // has no cancellation contract of its own (see the comment on
                // `RunningJobView::cancellable` for a single Validate), so the
                // source already being read always finishes; only sources not
                // yet started are ever skipped.
                if worker_cancel.load(Ordering::Relaxed) {
                    return;
                }
                if sender
                    .send(JobMessage::ValidatingNext {
                        id: entry.id.clone(),
                        display_name: entry.display_name.clone(),
                    })
                    .is_err()
                {
                    // The page dropped the receiver (the job was abandoned) -
                    // stop working rather than validating sources nobody will
                    // ever see the result of.
                    return;
                }
                let (report, expected) = validate_dat_source(&entry, limits);
                persist_expected_inventory_if_valid(
                    database_path.as_deref(),
                    &report,
                    &expected,
                    &sender,
                );
                if sender
                    .send(JobMessage::Validated(Box::new(report)))
                    .is_err()
                {
                    return;
                }
            }
            let _ = sender.send(JobMessage::ValidateAllFinished);
        });

        self.job = Some(RunningJob {
            kind: JobKind::ValidateAll,
            source_id: String::new(),
            cancel,
            cancel_requested: false,
            messages,
            latest: format!("Starting… (0 of {total})"),
            started_at: Instant::now(),
            audit_progress: None,
            platform_display: None,
            bulk: Some(BulkValidationProgress {
                total,
                completed: 0,
                valid: 0,
                changed: 0,
                failed: 0,
            }),
        });
    }

    fn start_audit(&mut self, id: String, scan_root: PathBuf) {
        if self.is_busy() {
            return;
        }
        let Some(entry) = self.draft.get(&id).cloned() else {
            return;
        };
        let platform_display = authoritative_platform(&entry);
        let canonical_platform = entry
            .platform
            .as_deref()
            .and_then(|platform| archivefs_core::canonical_platform_for_alias(platform));
        // The audit is annotated with the effective DAT policy so multi-
        // candidate verdicts can be shown in the user's preferred order. The
        // policy is resolved now, from the draft, by the core resolver; the
        // worker thread only reads the resolution.
        let policy = resolve(
            self.draft.policy(),
            canonical_platform,
            participating_sources(&self.draft, canonical_platform),
        );
        let request = DatAuditRequest {
            source_id: entry.id.clone(),
            source_display_name: entry.display_name.clone(),
            dat_path: entry.path.clone(),
            dat_kind: entry.kind,
            scan_root,
            limits: self.limits,
            policy: Some(policy),
            platform: canonical_platform.map(str::to_string),
        };
        self.start_audit_request(request, id, platform_display, None);
    }

    fn start_selected_catalogue_audit(&mut self, reference: CatalogueRef, scan_root: PathBuf) {
        if self.is_busy() {
            return;
        }
        let inputs = archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
            local_registry: &self.draft,
            managed_sources: &self.managed_sources,
            managed_root: &self.managed_root,
            limits: self.limits,
        };
        let resolved =
            match archivefs_core::dat::catalogue_selection::resolve_catalogue(&reference, inputs) {
                Ok(resolved) => resolved,
                Err(error) => {
                    self.audit_error =
                        Some(format!("could not resolve the selected catalogue: {error}"));
                    return;
                }
            };
        let canonical_platform = resolved
            .assigned_platform
            .as_deref()
            .and_then(archivefs_core::canonical_platform_for_alias);
        let policy = resolve(
            self.draft.policy(),
            canonical_platform,
            participating_sources(&self.draft, canonical_platform),
        );
        let request = resolved.to_dat_audit_request(scan_root, self.limits, Some(policy));
        self.start_audit_request(
            request,
            reference.token(),
            resolved.assigned_platform.clone(),
            None,
        );
    }

    fn start_audit_request(
        &mut self,
        request: DatAuditRequest,
        source_id: String,
        platform_display: Option<String>,
        confirmed: Option<RemoteCount>,
    ) {
        self.remote_offer = None;
        self.last_audit_run = Some(AuditRun::One {
            request: Box::new(request.clone()),
            source_id: source_id.clone(),
            platform_display: platform_display.clone(),
        });
        self.audit = None;
        // The old audit's corrections are not offered beside a new check.
        self.platform_corrections.drop_preview();
        self.identity_enrichment_completed = false;
        self.identity_enrichment = None;
        self.audit_error = None;
        self.audit_elapsed_seconds = None;
        self.rename_plan = None;
        self.rename_plan_error = None;
        self.review_decisions.clear();
        self.abandon_apply_work();
        self.audit_generation = self.audit_generation.wrapping_add(1);
        let generation = self.audit_generation;
        let (sender, messages) = sync_channel(PROGRESS_QUEUE_DEPTH);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let trusted = self.trusted.clone();
        let database_path = self.database_path.clone();
        let history = self.transaction_dir.clone();
        std::thread::spawn(move || {
            let report_sender = sender.clone();
            let targets = audit_targets_for(
                request.platform.as_deref(),
                &request.scan_root,
                database_path.as_deref(),
                confirmed,
            );
            let outcome = run_dat_audit_with_targets(
                &request,
                &trusted,
                &worker_cancel,
                &|progress| {
                    send_progress(&report_sender, JobMessage::AuditProgress(progress));
                },
                audit_cache_config(),
                &targets,
            );
            let _ = match outcome {
                Ok(outcome) => {
                    let (save_result, enrichment) = save_result::persist_audit(
                        database_path.as_deref(),
                        &outcome,
                        generation,
                        &worker_cancel,
                    );
                    // Read-only: corrections change nothing until the person
                    // applies them from the preview.
                    let corrections = database_path
                        .as_deref()
                        .and_then(|path| archivefs_core::Database::open_or_create(path).ok())
                        .and_then(|db| db.preview_platform_corrections(&outcome, generation).ok())
                        .filter(|preview| !preview.candidates.is_empty())
                        .map(Box::new);
                    if sender
                        .send(JobMessage::SaveResult {
                            generation: Some(generation),
                            result: save_result,
                        })
                        .is_err()
                    {
                        return;
                    }
                    // Build the read-only rename plan from the finished audit.
                    // This is cheap (no re-scan, no hashing) but cancellable and
                    // runs on the worker, never on the UI thread.
                    send_progress(
                        &sender,
                        JobMessage::Progress("Building rename plan…".to_string()),
                    );
                    let mut plan_notice = None;
                    let plan = build_rename_plan(
                        &outcome,
                        &RenamePlanContext { generation },
                        &worker_cancel,
                    )
                    .ok()
                    .map(|mut plan| {
                        plan_notice = rename_guard::block_reserved_proposals(&mut plan, &history);
                        Box::new(plan)
                    });
                    sender.send(JobMessage::Audited {
                        generation,
                        outcome: Box::new(outcome),
                        enrichment,
                        corrections,
                        plan,
                        plan_notice,
                    })
                }
                Err(archivefs_core::dat::sources::audit_run::DatAuditError::Cancelled) => {
                    sender.send(JobMessage::Cancelled)
                }
                Err(error) => sender.send(audit_failure(error)),
            };
        });

        self.job = Some(RunningJob {
            kind: JobKind::Audit,
            source_id,
            cancel,
            cancel_requested: false,
            messages,
            latest: "Starting…".to_string(),
            started_at: Instant::now(),
            audit_progress: Some(AuditProgressTracker::new()),
            platform_display,
            bulk: None,
        });
    }

    /// Only for exactly the files and size the person confirmed: an offer
    /// that has changed since asks again.
    fn audit_with_remote(&mut self, confirmed: RemoteCount) {
        if self.is_busy() || self.remote_offer != Some(confirmed) {
            return;
        }
        match self.last_audit_run.clone() {
            Some(AuditRun::One {
                request,
                source_id,
                platform_display,
            }) => self.start_audit_request(*request, source_id, platform_display, Some(confirmed)),
            Some(AuditRun::Combined(scan_root)) => {
                self.start_combined_audit(scan_root, Some(confirmed))
            }
            None => {}
        }
    }

    /// Starts the normal Identify & Rename audit.  The source list is built
    /// entirely from already-enabled local entries and locally validated
    /// managed *current* snapshots; it performs no check, download, or source
    /// configuration mutation.
    fn start_combined_audit(&mut self, scan_root: PathBuf, confirmed: Option<RemoteCount>) {
        if self.is_busy() {
            return;
        }
        self.remote_offer = None;
        self.last_audit_run = Some(AuditRun::Combined(scan_root.clone()));
        let sources = self.combined_audit_sources();
        if sources.is_empty() {
            self.audit_error = Some(
                "No enabled, installed game DAT catalogues are available. Add a local DAT or install a managed game catalogue first."
                    .to_string(),
            );
            return;
        }
        self.audit = None;
        self.identity_enrichment_completed = false;
        self.identity_enrichment = None;
        self.audit_error = None;
        self.audit_elapsed_seconds = None;
        self.rename_plan = None;
        self.rename_plan_error = None;
        self.review_decisions.clear();
        self.abandon_apply_work();
        self.audit_generation = self.audit_generation.wrapping_add(1);
        let generation = self.audit_generation;
        let (sender, messages) = sync_channel(PROGRESS_QUEUE_DEPTH);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let trusted = self.trusted.clone();
        let source_count = sources.len();
        let request = CombinedDatAuditRequest {
            sources,
            scan_root,
            limits: self.limits,
        };

        let history = self.transaction_dir.clone();
        std::thread::spawn(move || {
            let report_sender = sender.clone();
            let outcome = run_combined_dat_audit_with_targets(
                &request,
                &trusted,
                &worker_cancel,
                &|progress| {
                    send_progress(&report_sender, JobMessage::AuditProgress(progress));
                },
                audit_cache_config(),
                // Identify & Rename looks at games only: artwork and manuals
                // beside them are counted, never hashed.
                &folder_walk(confirmed),
            );
            let _ = match outcome {
                Ok(outcome) => {
                    if sender
                        .send(JobMessage::SaveResult {
                            generation: Some(generation),
                            result: save_result::combined_result(&outcome, &request.sources),
                        })
                        .is_err()
                    {
                        return;
                    }
                    send_progress(
                        &sender,
                        JobMessage::Progress("Building combined rename plan…".to_string()),
                    );
                    let mut plan_notice = None;
                    let plan = build_rename_plan(
                        &outcome,
                        &RenamePlanContext { generation },
                        &worker_cancel,
                    )
                    .ok()
                    .map(|mut plan| {
                        plan_notice = rename_guard::block_reserved_proposals(&mut plan, &history);
                        Box::new(plan)
                    });
                    sender.send(JobMessage::Audited {
                        generation,
                        outcome: Box::new(outcome),
                        enrichment: None,
                        corrections: None,
                        plan,
                        plan_notice,
                    })
                }
                Err(archivefs_core::dat::sources::audit_run::DatAuditError::Cancelled) => {
                    sender.send(JobMessage::Cancelled)
                }
                Err(error) => sender.send(audit_failure(error)),
            };
        });

        self.job = Some(RunningJob {
            kind: JobKind::Audit,
            source_id: "all-enabled-evidence".to_string(),
            cancel,
            cancel_requested: false,
            messages,
            latest: format!("Starting with {source_count} evidence catalogue(s)…"),
            started_at: Instant::now(),
            audit_progress: Some(AuditProgressTracker::new()),
            platform_display: None,
            bulk: None,
        });
    }

    fn combined_audit_sources(&self) -> Vec<CombinedDatAuditSource> {
        let mut sources: Vec<CombinedDatAuditSource> = self
            .draft
            .entries()
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| CombinedDatAuditSource {
                source_id: entry.id.clone(),
                source_display_name: entry.display_name.clone(),
                dat_path: entry.path.clone(),
                dat_kind: entry.kind,
                platform: entry
                    .platform
                    .as_deref()
                    .and_then(archivefs_core::canonical_platform_for_alias)
                    .map(str::to_string),
            })
            .collect();

        for config in self.managed_sources.entries() {
            let mut one = ManagedDatSources::new();
            if one
                .add_mame_software_list(config.authoritative_name.clone(), config.update_policy)
                .is_ok()
                && let Ok(mut resolved) = resolve_managed_dat_sources(&one, &self.managed_root)
                && let Some(source) = resolved.pop().and_then(|resolved| resolved.current)
            {
                sources.push(combined_source_from_managed(
                    source,
                    format!("MAME software list: {}", config.authoritative_name),
                ));
            }
        }
        // BIOS DATs are deliberately absent.  They describe firmware, never
        // game identity, and must not enter a rename plan.
        for config in self.managed_sources.redump_games_entries() {
            let mut one = ManagedDatSources::new();
            if one
                .add_redump_games(config.system, config.update_policy)
                .is_ok()
                && let Ok(mut resolved) = resolve_redump_games_sources(&one, &self.managed_root)
                && let Some(source) = resolved.pop().and_then(|resolved| resolved.current)
            {
                sources.push(combined_source_from_managed(
                    source,
                    format!("Redump game DAT: {}", redump_game_label(config.system)),
                ));
            }
        }
        let mut fbneo_sources = ManagedDatSources::new();
        if let Some(config) = self.managed_sources.fbneo_entry()
            && fbneo_sources.add_fbneo(config.update_policy).is_ok()
            && let Ok(Some((_config, _descriptor, _state, Some(source), _previous))) =
                resolve_fbneo_source(&fbneo_sources, &self.managed_root)
        {
            sources.push(combined_source_from_managed(
                source,
                "FBNeo managed DAT".to_string(),
            ));
        }
        sources.sort_by(|left, right| left.source_id.cmp(&right.source_id));
        sources
    }

    /// The validation report for one source, if it has been validated this
    /// session.
    pub(crate) fn validation(&self, id: &str) -> Option<&DatValidationReport> {
        self.validations.get(id)
    }

    /// Builds the view model. Pure: no I/O beyond a metadata check for
    /// staleness, no clock beyond formatting a stored timestamp (and the
    /// running job's elapsed time, read from the instant the job started).
    pub(crate) fn view(&self) -> DatSourcesPageView {
        let kept = self.take_kept();
        self.keep(kept.clone());
        self.view_of(kept, None)
    }

    fn view_of(
        &self,
        kept: kept::Kept,
        romm_summary: Option<crate::romm_source::VerifyRommSummary>,
    ) -> DatSourcesPageView {
        let kept::Kept {
            rows,
            recognition,
            managed_rows,
            redump_bios_rows,
            redump_game_rows,
            fbneo_rows,
            update_health,
            authority_rows,
            coverage_sources,
            unresolved,
            pending_consequences,
            removals_wait,
            policy,
            dirty,
        } = kept;
        DatSourcesPageView {
            update_all_report: self.update_all.report.clone(),
            update_all_running: self.update_all.job.is_some(),
            catalogue_coverage: self.update_all.coverage.clone(),
            coverage_loading: self.coverage_loading(),
            system_tallies: self.system_tallies.clone(),
            coverage_unreadable: self.update_all.coverage_unreadable,
            pack_notice: self.update_all.pack_notice.clone(),
            lists_import: self.update_all.lists_import.clone(),
            unfinished_imports: self.unfinished_imports(),
            pack_undo_available: self.update_all.pack_undo_available,
            recommended_preview: self.update_all.confirm_recommended,
            update_health,
            authority_rows,
            managed_rows,
            redump_bios_rows,
            redump_game_rows,
            fbneo_rows,
            managed_load_error: self.managed_load_error.clone(),
            managed_action_error: self.managed_action_error.clone(),
            tosec_packs: self.tosec_packs_view(),
            tosec_load_error: self.tosec_load_error.clone(),
            tosec_action_error: self.tosec_action_error.clone(),
            tosec_last_apply: self.tosec_last_apply.clone(),
            tosec_managed: TosecManagedLifecycleView {
                staged_preview: self.shown_preview(),
                being_read: self.tosec_managed_reading.is_some(),
                ..self.tosec_managed_view.clone()
            },
            no_intro_question: self.no_intro_question.clone(),
            no_intro_replaced: self.no_intro_replaced,
            no_intro_selected_pack: self.no_intro_selected_pack.as_ref().and_then(|path| {
                self.storage
                    .stat(path, true)
                    .known()?
                    .answered()
                    .map(|facts| {
                        (
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "selected ZIP".to_string()),
                            facts.size,
                        )
                    })
            }),
            no_intro_staged: self.no_intro_staged.clone(),
            no_intro_staged_comparison: self.no_intro_staged_comparison,
            no_intro_delta: self.no_intro_delta.clone(),
            no_intro_installed: self.no_intro_installed.clone(),
            no_intro_in_use: self.no_intro_in_use(),
            no_intro_status: self.no_intro_status.clone(),
            no_intro_status_error: self.no_intro_status_error.clone(),
            no_intro_checking: self.no_intro_checking(),
            no_intro_action_error: self.no_intro_action_error.clone(),
            no_intro_import_status: self.no_intro_import_status,
            unresolved,
            load_problems: self.load_problems.clone(),
            dirty,
            config_path: self.config_path.clone(),
            save_state: self.save_state.clone(),
            platform_assignment: self.platform_assignment.clone(),
            suggested: self.suggested_view(),
            ready_pack: self.ready_pack(),
            removals_wait,
            recognition,
            last_import: self.last_import.clone(),
            added_lists: self.added_lists.clone(),
            put_back: self.put_back_lines(),
            save_results: self.save_results.values().cloned().collect(),
            load_error: self.load_error.clone(),
            action_error: self.action_error.clone(),
            pending_consequences,
            background_busy: self.is_busy(),
            last_validate_all_summary: self.last_validate_all_summary,
            running: self.job.as_ref().map(|job| RunningJobView {
                // Empty for `ValidateAll`: there is no one source name to
                // quote in the heading (`RunningJobView::heading` reads this
                // as "no subject" and omits the quoted part). The source
                // currently being read is still shown, in `detail`.
                source_id: match job.kind {
                    JobKind::ValidateAll => String::new(),
                    JobKind::Validate | JobKind::Audit => job.source_id.clone(),
                },
                what: match job.kind {
                    JobKind::Validate => "Validating",
                    JobKind::ValidateAll => "Validating all sources",
                    JobKind::Audit => "Auditing",
                },
                detail: job.latest.clone(),
                // A single Validate is bounded by `DatLimits` and finishes on
                // its own; offering a Cancel that the parser does not check
                // would be a button that lies. `ValidateAll` is different: it
                // is this page's own sequential loop over sources, checked
                // between each one, so Cancel is real here even though the
                // source already being read still finishes.
                cancellable: matches!(job.kind, JobKind::Audit | JobKind::ValidateAll),
                cancellation_requested: job.cancel_requested,
                // The elapsed clock is read here rather than at poll time so
                // the running card keeps ticking between progress messages; it
                // is still a pure function of state with no I/O.
                progress: job
                    .audit_progress
                    .as_ref()
                    .map(|tracker| tracker.view(job.started_at.elapsed().as_secs())),
                platform_display: job.platform_display.clone(),
            }),
            catalogue_work: self.tosec_job.as_ref().map(|job| {
                let asked = job.cancel.as_ref();
                RunningJobView {
                    source_id: String::new(),
                    what: "Working on your catalogues",
                    detail: job.detail.clone(),
                    cancellable: asked.is_some(),
                    cancellation_requested: asked.is_some_and(|c| c.load(Ordering::Relaxed)),
                    progress: None,
                    platform_display: None,
                }
            }),
            library_folders: self.library_folders.clone(),
            audit: self
                .audit
                .as_ref()
                .map(|outcome| Box::new(audit_view(outcome, self.audit_elapsed_seconds))),
            audit_error: self.audit_error.clone(),
            remote_offer: self.remote_offer,
            identity_enrichment: self.identity_enrichment.clone(),
            platform_corrections: self.platform_corrections.view(),
            policy,
            rename_plan: self.rename_plan_view(),
            rename_apply: self.rename_apply_view(),
            coverage_sources,
            romm_summary,
            rows,
        }
    }

    fn authority_projection_view(
        &self,
        redump_game_rows: &[ManagedDatSourceRowView],
        fbneo_rows: &[ManagedDatSourceRowView],
    ) -> Vec<AuthorityProjectionRow> {
        let mut facts = Vec::new();
        for entry in self.draft.sorted_all() {
            let Some(platform) = entry
                .platform
                .as_deref()
                .and_then(archivefs_core::canonical_platform_for_alias)
                .map(str::to_string)
            else {
                continue;
            };
            let Some(ecosystem) = self.validation(&entry.id).and_then(|report| {
                report.files.iter().find_map(|file| match &file.outcome {
                    DatFileOutcome::Parsed { ecosystem, .. } => Some(*ecosystem),
                    DatFileOutcome::Failed { .. } => None,
                })
            }) else {
                continue;
            };
            let managed = matches!(
                entry.ownership,
                archivefs_core::dat::sources::DatSourceOwnership::EmuWizManaged
                    | archivefs_core::dat::sources::DatSourceOwnership::ImportedTosecReleasePack { .. }
            );
            facts.push(AuthorityEvidenceFact {
                platform: Some(platform),
                source:
                    archivefs_core::dat::coverage_expectations::ExpectedAuthoritativeSource::Dat(
                        ecosystem,
                    ),
                active: entry.enabled,
                managed,
                freshness: if entry.enabled {
                    archivefs_core::identity_source::freshness::DatFreshnessState::Unknown
                } else {
                    archivefs_core::identity_source::freshness::DatFreshnessState::NeverChecked
                },
            });
        }

        if let Some(report) = &self.no_intro_status {
            for platform in &report.platforms {
                if let Some(canonical_platform) = &platform.canonical_platform {
                    facts.push(AuthorityEvidenceFact {
                        platform: Some(canonical_platform.clone()),
                        source: archivefs_core::dat::coverage_expectations::ExpectedAuthoritativeSource::Dat(
                            archivefs_core::dat::model::DatEcosystem::NoIntro,
                        ),
                        active: platform.current_snapshot_sha256.is_some(),
                        managed: true,
                        freshness: platform.freshness,
                    });
                }
            }
        }

        for (system, row) in archivefs_core::dat::updates::RedumpGameSystem::all()
            .iter()
            .copied()
            .zip(redump_game_rows)
        {
            let platform = archivefs_core::canonical_platform_for_alias(&format!(
                "{:?}",
                system.canonical_platform()
            ));
            facts.push(AuthorityEvidenceFact {
                platform: platform.map(str::to_string),
                source:
                    archivefs_core::dat::coverage_expectations::ExpectedAuthoritativeSource::Dat(
                        archivefs_core::dat::model::DatEcosystem::Redump,
                    ),
                active: row.installed,
                managed: true,
                freshness: managed_row_freshness(row),
            });
        }
        if let Some(row) = fbneo_rows.first() {
            facts.push(AuthorityEvidenceFact {
                platform: Some("Arcade".to_string()),
                source:
                    archivefs_core::dat::coverage_expectations::ExpectedAuthoritativeSource::Dat(
                        archivefs_core::dat::model::DatEcosystem::FBNeo,
                    ),
                active: row.installed,
                managed: true,
                freshness: managed_row_freshness(row),
            });
        }

        let mut platforms = BTreeSet::from_iter([
            "Game Boy".to_string(),
            "PS2".to_string(),
            "Arcade".to_string(),
            "ScummVM".to_string(),
            "Amiga".to_string(),
            "Philips CD-i".to_string(),
        ]);
        platforms.extend(facts.iter().filter_map(|fact| fact.platform.clone()));
        platforms
            .into_iter()
            .map(|platform| project_platform(Some(&platform), &facts))
            .collect()
    }

    /// One [`SourceCoverageEntry`] per configured DAT source, folding in
    /// whatever has been read into [`Self::coverage_cache`]. Pure: no
    /// database access here - the read already happened in
    /// [`Self::load_coverage`].
    fn coverage_sources_view(&self) -> Vec<SourceCoverageEntry> {
        self.draft
            .sorted_all()
            .into_iter()
            .map(|entry| {
                let load = match self.coverage_cache.get(&entry.id) {
                    None => CoverageLoad::NotOpened,
                    Some(cache) => match &cache.result {
                        Err(message) => CoverageLoad::Failed(message.clone()),
                        Ok(CoverageCoreOutcome::Canonical(coverage)) => {
                            let missing = MissingListView {
                                names: cache.missing_names.clone(),
                                has_more: cache.missing_has_more,
                            };
                            CoverageLoad::Ready(CoverageUnitView::Canonical(Box::new(
                                project_canonical(coverage, missing),
                            )))
                        }
                        Ok(CoverageCoreOutcome::Arcade(coverage)) => CoverageLoad::Ready(
                            CoverageUnitView::Arcade(Box::new(project_arcade(coverage))),
                        ),
                    },
                };
                SourceCoverageEntry {
                    source_id: entry.id.clone(),
                    source_label: entry.display_name.clone(),
                    platform: entry.platform.clone(),
                    enabled: entry.enabled,
                    load,
                }
            })
            .collect()
    }

    /// Resolves typed managed configuration only against local state/object
    /// files. This uses no transport and never creates state, so rendering the
    /// page cannot check or download anything.
    fn managed_rows_view(&self) -> Vec<ManagedDatSourceRowView> {
        let mut rows: Vec<_> = self
            .managed_sources
            .entries()
            .iter()
            .filter_map(|config| {
                let descriptor = config.descriptor().ok()?;
                // Resolve each configured source independently: malformed or
                // missing local state for one source must not hide another
                // known-good managed snapshot.
                let mut one_source = ManagedDatSources::new();
                if one_source
                    .add_mame_software_list(config.authoritative_name.clone(), config.update_policy)
                    .is_err()
                {
                    return Some(self.managed_row_view_without_state(
                        &descriptor,
                        Some("Managed source configuration is invalid".to_string()),
                    ));
                }
                match resolve_managed_dat_sources(&one_source, &self.managed_root) {
                    Ok(mut sources) => sources.pop().map(|source| {
                        self.managed_row_from_parts(
                            source.descriptor,
                            ManagedDatProvider::MameSoftwareList,
                            mame_list_system_name(&source.config.authoritative_name),
                            true,
                            source.config.update_policy,
                            source.state.as_ref(),
                            source.current.as_ref(),
                            source.previous.as_ref(),
                            None,
                        )
                    }),
                    Err(error) => Some(self.managed_row_view_without_state(
                        &descriptor,
                        Some(format!("Managed state could not be resolved: {error}")),
                    )),
                }
            })
            .collect();
        rows.sort_by_key(|row| row.source_label.to_lowercase());
        rows
    }

    // Each parameter is one already-resolved fact about a single managed DAT
    // row; they are assembled here into one view struct. Grouping them into
    // a parameter struct would just relocate the same fields without making
    // the one call site clearer.
    #[allow(clippy::too_many_arguments)]
    fn managed_row_from_parts(
        &self,
        descriptor: ManagedDatSourceDescriptor,
        provider: ManagedDatProvider,
        source_label: String,
        configured: bool,
        update_policy: ManagedDatUpdatePolicy,
        state: Option<&ManagedDatState>,
        current: Option<&ManagedDatReadOnlySource>,
        previous: Option<&ManagedDatReadOnlySource>,
        resolution_error: Option<String>,
    ) -> ManagedDatSourceRowView {
        let source_id = descriptor.source_id().clone();
        let key = managed_source_key(&source_id);
        let authoritative_name = if descriptor.expected_softwarelist_name().is_empty() {
            source_label.clone()
        } else {
            descriptor.expected_softwarelist_name().to_string()
        };
        let status = self.managed_statuses.get(&key).cloned().unwrap_or_else(|| {
            if !configured {
                ManagedDatStatusView::NotInstalled
            } else if current.is_some() {
                ManagedDatStatusView::Idle
            } else {
                ManagedDatStatusView::NotInstalled
            }
        });
        let status = if provider == ManagedDatProvider::RedumpGames
            && redump_game_from_source_key(&source_id.source_key).is_some_and(|system| {
                !archivefs_core::dat::updates::redump_games_automatic_download_permitted(system)
            }) {
            ManagedDatStatusView::ManualOnly
        } else {
            status
        };
        ManagedDatSourceRowView {
            source_id: source_id.clone(),
            provider,
            source_label,
            authoritative_name,
            configured,
            update_policy,
            installed: current.is_some(),
            current_revision: state.and_then(|state| state.upstream_revision.clone()),
            last_checked: state
                .and_then(|state| state.last_checked_at_unix_seconds)
                .map(format_unix_timestamp),
            last_checked_unix: state.and_then(|state| {
                state
                    .last_checked_at_unix_seconds
                    .max(state.retrieved_at_unix_seconds)
            }),
            previous_revision: state.and_then(|state| state.previous_upstream_revision.clone()),
            previous_retrieved: state
                .and_then(|state| state.previous_retrieved_at_unix_seconds)
                .map(format_unix_timestamp),
            // Gated on the already-resolved, already-ownership-checked
            // `previous` source rather than merely `state.previous_snapshot`
            // being `Some`: a previous snapshot named in state but missing
            // or corrupt on disk fails the whole row's resolution earlier
            // (see `resolve_managed_dat_sources`), so by the time this runs,
            // `previous.is_some()` already means the object is real.
            rollback_available: previous.is_some(),
            update_enabled: matches!(status, ManagedDatStatusView::UpdateAvailable { .. }),
            busy: self
                .managed_job
                .as_ref()
                .is_some_and(|job| job.source_id == source_id),
            status: resolution_error
                .map_or(status, |detail| ManagedDatStatusView::Failed { detail }),
            technical: ManagedDatTechnicalView {
                sha256: state.map(|state| state.sha256.clone()),
                etag: state.and_then(|state| state.etag.clone()),
                last_modified: state.and_then(|state| state.last_modified.clone()),
                current_path: current.map(|current| current.path().display().to_string()),
                previous_snapshot: state
                    .and_then(|state| state.previous_snapshot.as_ref())
                    .map(|snapshot| snapshot.sha256.clone()),
                previous_path: previous.map(|previous| previous.path().display().to_string()),
            },
        }
    }

    fn managed_row_view_without_state(
        &self,
        descriptor: &ManagedDatSourceDescriptor,
        error: Option<String>,
    ) -> ManagedDatSourceRowView {
        self.managed_row_from_parts(
            descriptor.clone(),
            ManagedDatProvider::MameSoftwareList,
            mame_list_system_name(descriptor.expected_softwarelist_name()),
            true,
            ManagedDatUpdatePolicy::Manual,
            None,
            None,
            None,
            error,
        )
    }

    fn redump_bios_rows_view(&self) -> Vec<ManagedDatSourceRowView> {
        [
            RedumpBiosSystem::PlayStation,
            RedumpBiosSystem::PlayStation2,
            RedumpBiosSystem::Xbox,
        ]
        .into_iter()
        .map(|system| self.redump_bios_row_view(system))
        .collect()
    }

    fn redump_bios_row_view(&self, system: RedumpBiosSystem) -> ManagedDatSourceRowView {
        let descriptor = ManagedDatSourceDescriptor::redump_bios(system)
            .expect("closed Redump BIOS systems must have valid descriptors");
        let configured = self
            .managed_sources
            .redump_bios_entries()
            .iter()
            .find(|entry| entry.system == system);
        let policy = configured
            .map(|entry| entry.update_policy)
            .unwrap_or(ManagedDatUpdatePolicy::Manual);
        let mut one = ManagedDatSources::new();
        if configured.is_some() && one.add_redump_bios(system, policy).is_ok() {
            match resolve_redump_bios_sources(&one, &self.managed_root) {
                Ok(mut sources) => {
                    let source = sources.pop().expect("one configured Redump BIOS source");
                    return self.managed_row_from_parts(
                        source.descriptor,
                        ManagedDatProvider::RedumpBios,
                        redump_bios_label(system).to_owned(),
                        true,
                        policy,
                        source.state.as_ref(),
                        source.current.as_ref(),
                        source.previous.as_ref(),
                        None,
                    );
                }
                Err(error) => {
                    return self.managed_row_from_parts(
                        descriptor,
                        ManagedDatProvider::RedumpBios,
                        redump_bios_label(system).to_owned(),
                        true,
                        policy,
                        None,
                        None,
                        None,
                        Some(format!("Managed state could not be resolved: {error}")),
                    );
                }
            }
        }
        self.managed_row_from_parts(
            descriptor,
            ManagedDatProvider::RedumpBios,
            redump_bios_label(system).to_owned(),
            false,
            policy,
            None,
            None,
            None,
            None,
        )
    }

    fn redump_game_rows_view(&self) -> Vec<ManagedDatSourceRowView> {
        RedumpGameSystem::all()
            .iter()
            .copied()
            .map(|system| self.redump_game_row_view(system))
            .collect()
    }

    fn redump_game_row_view(&self, system: RedumpGameSystem) -> ManagedDatSourceRowView {
        let descriptor = ManagedDatSourceDescriptor::redump_games(system)
            .expect("closed Redump game systems must have valid descriptors");
        let configured = self
            .managed_sources
            .redump_games_entries()
            .iter()
            .find(|entry| entry.system == system);
        let policy = configured
            .map(|entry| entry.update_policy)
            .unwrap_or(ManagedDatUpdatePolicy::Manual);
        let mut one = ManagedDatSources::new();
        if configured.is_some() && one.add_redump_games(system, policy).is_ok() {
            match resolve_redump_games_sources(&one, &self.managed_root) {
                Ok(mut sources) => {
                    let source = sources.pop().expect("one configured Redump game source");
                    return self.managed_row_from_parts(
                        source.descriptor,
                        ManagedDatProvider::RedumpGames,
                        redump_game_label(system).to_owned(),
                        true,
                        policy,
                        source.state.as_ref(),
                        source.current.as_ref(),
                        source.previous.as_ref(),
                        None,
                    );
                }
                Err(error) => {
                    return self.managed_row_from_parts(
                        descriptor,
                        ManagedDatProvider::RedumpGames,
                        redump_game_label(system).to_owned(),
                        true,
                        policy,
                        None,
                        None,
                        None,
                        Some(format!("Managed state could not be resolved: {error}")),
                    );
                }
            }
        }
        self.managed_row_from_parts(
            descriptor,
            ManagedDatProvider::RedumpGames,
            redump_game_label(system).to_owned(),
            false,
            policy,
            None,
            None,
            None,
            None,
        )
    }

    fn fbneo_rows_view(&self) -> Vec<ManagedDatSourceRowView> {
        let descriptor = ManagedDatSourceDescriptor::fbneo()
            .expect("the fixed FBNeo descriptor must remain valid");
        let configured = self.managed_sources.fbneo_entry();
        if configured.is_none() {
            return vec![self.managed_row_from_parts(
                descriptor,
                ManagedDatProvider::Fbneo,
                "Local FBNeo DAT".to_string(),
                false,
                ManagedDatUpdatePolicy::Manual,
                None,
                None,
                None,
                None,
            )];
        }
        let mut sources = ManagedDatSources::new();
        let policy = configured.expect("checked above").update_policy;
        if sources.add_fbneo(policy).is_err() {
            return Vec::new();
        }
        match resolve_fbneo_source(&sources, &self.managed_root) {
            Ok(Some((_config, descriptor, state, current, previous))) => {
                vec![self.managed_row_from_parts(
                    descriptor,
                    ManagedDatProvider::Fbneo,
                    "Local FBNeo DAT".to_string(),
                    true,
                    policy,
                    state.as_ref(),
                    current.as_ref(),
                    previous.as_ref(),
                    None,
                )]
            }
            Ok(None) => Vec::new(),
            Err(error) => vec![self.managed_row_from_parts(
                ManagedDatSourceDescriptor::fbneo().expect("fixed FBNeo descriptor"),
                ManagedDatProvider::Fbneo,
                "Local FBNeo DAT".to_string(),
                true,
                policy,
                None,
                None,
                None,
                Some(format!("Managed state could not be resolved: {error}")),
            )],
        }
    }

    fn tosec_packs_view(&self) -> Vec<TosecPackView> {
        self.tosec_packs.view()
    }

    /// Builds the apply/recovery view. Pure: it renders the core's built
    /// transaction, the worker's outcome, and the recovered journals.
    fn rename_apply_view(&self) -> RenameApplyView {
        let review = self.apply_review.as_ref().map(|transaction| {
            let count = transaction.entries.len();
            ApplyReviewView {
                transaction: transaction.clone(),
                rows: transaction
                    .entries
                    .iter()
                    .map(|entry| ApplyReviewRow {
                        current_basename: entry.original_basename.clone(),
                        proposed_basename: entry.proposed_basename.clone(),
                    })
                    .collect(),
                kept: self.apply_kept.clone(),
                trusted_root: self
                    .trusted
                    .roots()
                    .first()
                    .map(|root| root.to_string_lossy().into_owned()),
                required_phrase: (count > TYPED_CONFIRMATION_THRESHOLD)
                    .then(|| typed_confirmation_phrase(count)),
            }
        });
        let outcome = self.apply_outcome.as_ref().map(|outcome| {
            ApplyOutcomeView::from_summary(
                &outcome.summary,
                outcome.transaction.transaction_id.clone(),
                outcome.transaction.state,
                outcome
                    .transaction
                    .entries
                    .iter()
                    .map(|entry| ApplyRowView {
                        current_basename: entry.original_basename.clone(),
                        proposed_basename: entry.proposed_basename.clone(),
                        state: entry.state,
                        failure_reason: entry.failure_reason.clone(),
                    })
                    .collect(),
            )
        });
        let rollback_result = self.rollback_result.as_ref().map(|result| match result {
            RollbackResult::FullyRolledBack => RollbackResultView {
                label: "Fully rolled back",
                detail: "every applied rename was reversed and confirmed.".to_string(),
            },
            RollbackResult::PartiallyRolledBack {
                rolled_back,
                failed,
            } => RollbackResultView {
                label: "Partially rolled back",
                detail: format!(
                    "{} rename(s) reversed; {} could not be: {}",
                    rolled_back.len(),
                    failed.len(),
                    failed
                        .iter()
                        .map(|(path, reason)| format!("{} ({reason})", path.display()))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            },
            RollbackResult::RollbackFailed { failed } => RollbackResultView {
                label: "Rollback failed",
                detail: failed
                    .iter()
                    .map(|(path, reason)| format!("{} ({reason})", path.display()))
                    .collect::<Vec<_>>()
                    .join("; "),
            },
        });
        let cleanup_answers = self.recovery_cleanup.results(&self.recovery_transactions);
        let recovery = self
            .recovery_transactions
            .iter()
            .map(|transaction| {
                let exact_resume = self.exact_resume_status(transaction);
                let cleanup = cleanup_answers
                    .get(&transaction.transaction_id)
                    .copied()
                    .unwrap_or(RecoveryCleanupClassification::Uncertain);
                RecoveryTransactionView::from_facts(transaction, exact_resume, cleanup)
            })
            .collect();
        let resume_result = self.resume_result.as_ref().map(|outcome| ResumeResultView {
            transaction_id: outcome.transaction.transaction_id.clone(),
            headline: match outcome.result {
                archivefs_core::dat::rename_apply::ExactResumeResult::Completed => {
                    "Exact resume completed".to_string()
                }
                archivefs_core::dat::rename_apply::ExactResumeResult::AlreadyComplete => {
                    "Transaction was already complete".to_string()
                }
                archivefs_core::dat::rename_apply::ExactResumeResult::Interrupted => {
                    "Exact resume stopped safely".to_string()
                }
            },
            result: format!(
                "{} of {} operation(s) are now applied.",
                outcome
                    .transaction
                    .entries
                    .iter()
                    .filter(|entry| entry.state == EntryState::Applied)
                    .count(),
                outcome.transaction.entries.len()
            ),
        });
        RenameApplyView {
            review,
            outcome,
            apply_error: self.apply_error.clone(),
            subset_available: self.subset_available,
            rollback_result,
            rollback_error: self.rollback_error.clone(),
            resume_result,
            resume_error: self.resume_error.clone(),
            apply_running: self.apply_running,
            rollback_running: self.rollback_running,
            resume_running: self.resume_running,
            recovery,
            recovery_note: self
                .journal_dir_unavailable
                .is_none()
                .then(|| self.earlier_renames.note())
                .flatten(),
            journal_dir: self.transaction_dir.to_string_lossy().into_owned(),
            recovery_resolution_error: self.recovery_resolution_error.clone(),
            recovery_archive_error: self.recovery_archive_error.clone(),
            recovery_archive_confirm: self.recovery_archive_confirm.clone(),
            recovery_archive_outcome: self.recovery_archive_outcome.clone(),
        }
    }

    fn exact_resume_status(
        &self,
        transaction: &archivefs_core::dat::rename_apply::RenameTransaction,
    ) -> ExactResumeStatusView {
        let Some(plan) = self.rename_plan.as_ref() else {
            return ExactResumeStatusView::NeedsCurrentPlan;
        };
        let digest =
            archivefs_core::dat::rename_apply::compute_plan_digest(plan, &self.apply_approved);
        match inspect_exact_resume(transaction, plan.generation, &digest) {
            ExactResumeInspection::Available { .. } => ExactResumeStatusView::Available,
            ExactResumeInspection::AlreadyComplete => ExactResumeStatusView::AlreadyComplete,
            ExactResumeInspection::UnavailableLegacy => ExactResumeStatusView::UnavailableLegacy,
            ExactResumeInspection::Refused(_) => ExactResumeStatusView::Refused,
        }
    }

    /// Builds the rename-planning section view from the stored plan and the
    /// session-only review decisions. Renders the core's output; nothing here
    /// re-derives or re-ranks.
    fn rename_plan_view(&self) -> Option<RenamePlanView> {
        let Some(plan) = self.rename_plan.as_ref() else {
            // A plan build that failed is still worth showing, so the user
            // learns why rather than the section silently vanishing.
            return self.rename_plan_error.as_ref().map(|error| RenamePlanView {
                generation: self.audit_generation,
                scan_root: String::new(),
                scan_root_short: String::new(),
                platform_display: None,
                source_display_name: String::new(),
                counts: archivefs_core::dat::rename_plan::RenamePlanCounts::default(),
                audited_total: 0,
                verified_total: 0,
                truncated: false,
                rows: Vec::new(),
                error: Some(error.clone()),
            });
        };
        let rows = plan
            .proposals
            .iter()
            .map(|proposal| RenamePlanRowView {
                source_path: proposal.source_path.clone(),
                current_basename: proposal.current_basename.clone(),
                proposed_basename: proposal.proposed_basename.clone(),
                platform_display: proposal.platform_display.clone(),
                source_display_name: proposal.source_display_name.clone(),
                game_name: proposal.game_name.clone(),
                rom_name: proposal.rom_name.clone(),
                verdict_label: proposal.verdict_label.clone(),
                content: content_technical_view(
                    &proposal.content_classification,
                    &proposal.original_metadata,
                ),
                state: proposal.state,
                object_kind_label: proposal.object_kind.label(),
                explanations: proposal.explanations.clone(),
                ambiguity_reason: proposal.ambiguity_reason.clone(),
                collision_detail: proposal.collision.as_ref().map(|collision| {
                    if collision.colliding_is_symlink {
                        format!("{} (the colliding path is a symlink)", collision.detail)
                    } else {
                        collision.detail.clone()
                    }
                }),
                blockers: proposal.blockers.clone(),
                extension_preserved: proposal.extension_status
                    == Some(archivefs_core::dat::rename_plan::ExtensionStatus::Preserved),
                sanitisation_notes: proposal.sanitisation_notes.clone(),
                decision: self
                    .review_decisions
                    .get(&proposal.source_path.to_string_lossy().into_owned())
                    .copied(),
            })
            .collect();
        Some(RenamePlanView {
            generation: plan.generation,
            scan_root: plan.scan_root.clone(),
            scan_root_short: shorten_path(&plan.scan_root),
            platform_display: plan.platform_display.clone(),
            source_display_name: plan.source_display_name.clone(),
            counts: plan.counts,
            audited_total: plan.audited_total,
            verified_total: plan.verified_total,
            truncated: plan.truncated,
            rows,
            error: self.rename_plan_error.clone(),
        })
    }

    /// Builds the DAT Matching Policy section view, resolving the effective
    /// policy for the scope being edited through the core resolver.
    fn policy_view(&self) -> DatPolicyView {
        // The scope the user selected can outlive the source whose platform
        // offered it: if that platform is no longer available (every source
        // for it removed), fall back to the global scope rather than showing
        // a scope with nothing to inspect.
        let scope = match &self.policy_scope {
            Some(platform) if self.scope_is_available(platform) => Some(platform.clone()),
            _ => None,
        };
        let config = self.draft.policy();
        let effective = resolve(
            config,
            scope.as_deref(),
            participating_sources(&self.draft, scope.as_deref()),
        );

        let scopes_available = self.policy_scopes_available();
        let scope_label = match &scope {
            None => "All platforms".to_string(),
            Some(platform) => archivefs_core::platform::display_name_for(platform).to_string(),
        };

        // The lists shown for editing are the scope's *authored* lists - what
        // is actually persisted there - not the resolved ones. The Effective
        // Policy Summary below is where the resolved (possibly inherited)
        // values appear, so editing a platform scope starts from an empty
        // override and never silently copies the whole global list into it.
        let region_preferences = authored_region_list(config, &scope)
            .into_iter()
            .filter_map(|value| {
                RegionId::parse(&value).map(|region| PolicyPreferenceRowView {
                    value: region.as_str().to_string(),
                    label: region.label().to_string(),
                    position: 0,
                })
            })
            .enumerate()
            .map(|(index, mut row)| {
                row.position = index + 1;
                row
            })
            .collect();
        let language_preferences = authored_language_list(config, &scope)
            .into_iter()
            .filter_map(|value| {
                LanguagePreference::parse(&value).map(|preference| PolicyPreferenceRowView {
                    value: preference.as_str().to_string(),
                    label: preference.label().to_string(),
                    position: 0,
                })
            })
            .enumerate()
            .map(|(index, mut row)| {
                row.position = index + 1;
                row
            })
            .collect();

        let problems = validate_policy_config(config)
            .into_iter()
            .map(|problem| problem.message)
            .collect();

        let summary = effective_summary_view(&effective, &scope);
        DatPolicyView {
            scope,
            scope_label,
            scopes_available,
            region_preferences,
            language_preferences,
            revision_policy: effective.revision_policy,
            clone_policy: effective.clone_policy,
            content_selection: effective.content_selection,
            effective: summary,
            problems,
            editable: self.load_error.is_none(),
        }
    }

    /// Whether `platform` is still offered as a policy scope: some source is
    /// assigned to it.
    fn scope_is_available(&self, platform: &str) -> bool {
        self.draft.entries().iter().any(|entry| {
            entry
                .platform
                .as_deref()
                .and_then(archivefs_core::canonical_platform_for_alias)
                == Some(platform)
        })
    }

    /// The platforms a policy scope can target: every platform some source is
    /// assigned to, canonicalised, deduplicated, sorted by display name.
    fn policy_scopes_available(&self) -> Vec<PolicyScopeOption> {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for entry in self.draft.entries() {
            if let Some(platform) = &entry.platform
                && let Some(canonical) = archivefs_core::canonical_platform_for_alias(platform)
            {
                seen.insert(canonical.to_string(), canonical.to_string());
            }
        }
        let mut options: Vec<PolicyScopeOption> = seen
            .into_values()
            .map(|platform| PolicyScopeOption {
                id: Some(platform.clone()),
                label: archivefs_core::platform::display_name_for(&platform).to_string(),
            })
            .collect();
        options.sort_by(|a, b| a.label.cmp(&b.label));
        options
    }

    fn row_view(&self, entry: &DatSourceEntry, saved: Option<&DatSourceEntry>) -> DatSourceRowView {
        let changed = match saved {
            None => true,
            Some(saved) => saved != entry,
        };
        let validation = self.validation(&entry.id);
        // Read the cached groups when the report landed through a validation
        // run; fall back to deriving them on demand so test-injected reports
        // (which bypass the poll path) still render.
        let groups = self
            .diagnostic_groups
            .get(&entry.id)
            .cloned()
            .unwrap_or_else(|| {
                validation
                    .map(|report| group_diagnostics(&entry.id, report))
                    .unwrap_or_default()
            });
        let incomplete_load = validation.is_some_and(|report| report.truncated);
        let dat_files_read = incomplete_load.then(|| validation.unwrap().files.len() as u64);
        let dat_files_total = incomplete_load
            .then(|| {
                validation
                    .and_then(|report| report.total_dat_files)
                    .map(|n| n as u64)
            })
            .flatten();
        let mame_replacement_available = mame_replacement_contract(entry).is_some();
        // Never waits: a drive that has not answered says nothing yet.
        let look = self.file_looks.look(&self.storage, &self.draft, entry);
        // Until it is looked at, it is as it was last checked.
        let there = matches!(look, None | Some(Bounded::Answered(_)));
        let is_no_file = match &look {
            Some(Bounded::Answered(facts)) => !facts.is_file(),
            Some(Bounded::Absent) => true,
            _ => false,
        };
        let file = look.and_then(Bounded::answered);
        let health_stale = file.is_some_and(|facts| {
            entry
                .health
                .is_stale_now(entry.kind, facts.size, facts.modified)
        });
        let without_discs = entry
            .platform
            .as_deref()
            .and_then(archivefs_core::canonical_platform_for_alias)
            .is_some_and(archivefs_core::platform::comes_without_discs);
        let audit_readiness = if health_stale {
            Some("This DAT has changed since it was validated. Validate it again to refresh source health, or Audit to check games against its current bytes.".to_string())
        } else if entry.health.last_validated_unix_seconds.is_none() {
            Some(if without_discs {
                "Not validated yet. Validate to inspect the catalogue, or Audit to check games."
            } else {
                "Not validated yet. Validate to inspect the catalogue, or Audit to check games and save verified disc order."
            }.to_string())
        } else if !without_discs && self.validated_awaiting_audit.contains(&entry.id) {
            Some("Validated. Next: Audit your library against this catalogue to save verified disc order.".to_string())
        } else {
            None
        };
        let current_file_missing_or_invalid = mame_replacement_available
            && (matches!(
                entry.health.state(),
                DatHealthState::Invalid | DatHealthState::Unreadable
            ) || is_no_file
                || health_stale);
        DatSourceRowView {
            arcade_verification: simple::arcade_label(entry, there && !is_no_file && !health_stale),
            id: entry.id.clone(),
            display_name: entry.display_name.clone(),
            path: entry.path.to_string_lossy().into_owned(),
            kind_label: entry.kind.label(),
            enabled: entry.enabled,
            platform_display: entry.platform_display(),
            platform_id: entry.platform.clone(),
            platform_unresolved: !entry.platform_is_resolved(),
            formats: entry.health.formats.clone().unwrap_or_default(),
            health_state: entry.health.state(),
            health_detail: entry.health.detail.clone(),
            last_validated: entry
                .health
                .last_validated_unix_seconds
                .map(format_unix_timestamp),
            health_stale,
            audit_readiness,
            entry_count: entry.health.entry_count,
            rom_count: entry.health.rom_count,
            changed,
            busy: self
                .job
                .as_ref()
                .is_some_and(|job| job.source_id == entry.id),
            detail: self.validation(&entry.id).map(inspect_view),
            groups,
            incomplete_load,
            dat_files_read,
            dat_files_total,
            // The full warning details are kept inline on this card; nothing is
            // recorded in History & Logs today, so nothing points there.
            history_link_available: false,
            mame_replacement_available,
            current_file_missing_or_invalid,
            mame_replacement_checking: self
                .mame_replacement_job
                .as_ref()
                .is_some_and(|job| job.source_id == entry.id),
            mame_replacement_candidate: self
                .mame_replacement_candidate
                .as_ref()
                .filter(|candidate| candidate.source_id == entry.id)
                .cloned(),
            // Filled in by the page view, from the recognition it shows.
            catalogue_use: CatalogueUse::default(),
            named_system: None,
            told_apart: None,
            covers: None,
            system_by_person: entry.platform_chosen_by_person,
            use_unsaved: saved.is_none_or(|saved| {
                (saved.enabled, &saved.path, &saved.platform)
                    != (entry.enabled, &entry.path, &entry.platform)
            }),
        }
    }

    /// Plain-language description of what saving would do, one line per change.
    fn pending_consequences(&self, rows: &[DatSourceRowView]) -> Vec<String> {
        if !self.is_dirty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let (listed, drafted) = (by_id(&self.saved), by_id(&self.draft));
        for row in rows.iter().filter(|row| row.changed) {
            match listed.get(row.id.as_str()) {
                None => out.push(format!(
                    "'{}' will be added to EmuWiz, using {}.",
                    row.display_name, row.path
                )),
                Some(saved) => {
                    if saved.enabled != row.enabled {
                        out.push(if row.enabled {
                            format!("'{}' will be used again.", row.display_name)
                        } else {
                            format!(
                                "'{}' will be disabled but kept in your catalogue list.",
                                row.display_name
                            )
                        });
                    }
                    if saved.platform != self.draft.get(&row.id).and_then(|e| e.platform.clone()) {
                        out.push(match &row.platform_display {
                            Some(platform) => format!(
                                "'{}' will be treated as {a_platform} catalogue.",
                                row.display_name,
                                a_platform = archivefs_core::platform::with_article(platform)
                            ),
                            None => format!(
                                "'{}' will no longer be tied to one platform.",
                                row.display_name
                            ),
                        });
                    }
                    if saved.health
                        != self
                            .draft
                            .get(&row.id)
                            .map(|e| e.health.clone())
                            .unwrap_or_default()
                    {
                        out.push(format!(
                            "'{}' will record the result of the check just run.",
                            row.display_name
                        ));
                    }
                }
            }
        }
        // Removals: named from the saved side, since they are gone from the draft.
        for saved in self.saved.sorted_all() {
            if !drafted.contains_key(saved.id.as_str()) {
                out.push(format!(
                    "'{}' will be removed from EmuWiz. The file at {} is not deleted.",
                    saved.display_name,
                    saved.path.display()
                ));
            }
        }
        if out.is_empty() {
            out.push("The catalogue list will be saved with your changes.".to_string());
        }
        out
    }
}

/// Reads the persisted No-Intro lifecycle registry once at page-load time.
/// The report is already a core-owned, read-only projection; this helper only
/// locates the app-owned store and never parses a DAT or changes lifecycle
/// state. An unreadable registry is kept distinct from "no current pack".
fn load_no_intro_lifecycle_status() -> (
    Option<archivefs_core::identity_source::no_intro::ManagedNoIntroStatusReport>,
    Option<String>,
) {
    let root = match archivefs_core::app_dirs::data_path("no_intro_pack") {
        Ok(root) => root,
        Err(error) => {
            return (
                None,
                Some(format!("Could not locate No-Intro status: {error}")),
            );
        }
    };
    match load_no_intro_snapshots_in_use_at(&root) {
        Ok(snapshots) => (Some(report_no_intro_lifecycle(&snapshots)), None),
        Err(error) => (None, Some(error.to_string())),
    }
}

fn combined_source_from_managed(
    source: ManagedDatReadOnlySource,
    source_display_name: String,
) -> CombinedDatAuditSource {
    CombinedDatAuditSource {
        source_id: format!(
            "managed:{:?}:{}",
            source.source_id().provider,
            source.source_id().source_key
        ),
        source_display_name,
        dat_path: source.path().to_path_buf(),
        dat_kind: DatSourceKind::File,
        platform: None,
    }
}

/// Turns a validation report into the Inspect panel's rows.
fn inspect_view(report: &DatValidationReport) -> InspectView {
    InspectView {
        files: report
            .files
            .iter()
            .map(|file| match &file.outcome {
                DatFileOutcome::Parsed {
                    format,
                    ecosystem,
                    name,
                    version,
                    entry_count,
                    rom_count,
                    diagnostics,
                } => {
                    let errors: Vec<String> = diagnostics
                        .iter()
                        .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
                        .map(|diagnostic| diagnostic.message.clone())
                        .collect();
                    let warnings: Vec<String> = diagnostics
                        .iter()
                        .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
                        .map(|diagnostic| diagnostic.message.clone())
                        .collect();
                    let notes: Vec<String> = diagnostics
                        .iter()
                        .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Note)
                        .map(|diagnostic| diagnostic.message.clone())
                        .collect();
                    InspectFileView {
                        file_name: file.file_name.clone(),
                        status: if !errors.is_empty() {
                            "Failed"
                        } else if warnings.is_empty() {
                            "OK"
                        } else {
                            "OK, with warnings"
                        },
                        detail: {
                            let mut parts = vec![
                                format.label().to_string(),
                                ecosystem.label().to_string(),
                                format!("{entry_count} entries, {rom_count} ROMs"),
                            ];
                            if let Some(name) = name {
                                parts.insert(
                                    0,
                                    match version {
                                        Some(version) => format!("{name} ({version})"),
                                        None => name.clone(),
                                    },
                                );
                            }
                            parts.join(" · ")
                        },
                        errors,
                        warnings,
                        notes,
                    }
                }
                DatFileOutcome::Failed { error } => InspectFileView {
                    file_name: file.file_name.clone(),
                    status: "Failed",
                    detail: error.clone(),
                    errors: Vec::new(),
                    warnings: Vec::new(),
                    notes: Vec::new(),
                },
            })
            .collect(),
        duplicate_identities: report
            .duplicate_identities
            .iter()
            .map(|duplicate| {
                format!(
                    "'{}' is claimed by {}",
                    duplicate.identity,
                    duplicate.file_names.join(" and ")
                )
            })
            .collect(),
        skipped: report
            .skipped
            .iter()
            .map(|skipped| format!("{}: {}", skipped.file_name, skipped.reason))
            .collect(),
        truncated: report.truncated,
    }
}

fn describe(progress: &DatAuditProgress) -> String {
    match progress {
        DatAuditProgress::ReadingCatalogue { file_name } => {
            format!("Reading catalogue {file_name}…")
        }
        DatAuditProgress::CatalogueReady { entries, roms } => {
            format!("Catalogue ready: {entries} entries, {roms} ROMs")
        }
        DatAuditProgress::Scanning {
            files_found,
            current_dir,
        } => match current_dir {
            // The full directory is never put into the detail line: only a
            // shortened form, so no private path leaks into text that could be
            // logged.
            Some(dir) => format!(
                "Looking for files… {files_found} so far · in {}",
                shorten_path(dir)
            ),
            None => format!("Looking for files… {files_found} so far"),
        },
        DatAuditProgress::Hashing {
            index,
            total,
            file_name,
        } => format!("Checking {index} of {total}: {file_name}"),
        DatAuditProgress::Comparing { files } => {
            format!("Comparing {files} files against the catalogue…")
        }
    }
}

/// Turns a core outcome into rows, without adding or merging any category. The
/// in-memory outcome is the only input; nothing is re-scanned to build this.
/// The audit cache the worker uses: the user's default, except in this
/// crate's own tests, which must never read or write the real cache.
fn audit_cache_config() -> archivefs_core::dat::sources::audit_cache::AuditCacheConfig {
    use archivefs_core::dat::sources::audit_cache::AuditCacheConfig;
    if cfg!(test) {
        AuditCacheConfig::Disabled
    } else {
        AuditCacheConfig::Default
    }
}

/// What the audit actually looked at, in plain words.
fn population_note(outcome: &DatAuditOutcome) -> String {
    let mut note = checked_population_note(outcome);
    if outcome.population.remote_skipped > 0 {
        if !note.is_empty() {
            note.push(' ');
        }
        note.push_str(&format!(
            "{} file(s) on network or archive-mounted storage were skipped, not read.",
            outcome.population.remote_skipped
        ));
    }
    note
}

fn checked_population_note(outcome: &DatAuditOutcome) -> String {
    use archivefs_core::dat::sources::audit_targets::AuditPopulationBasis;
    let population = &outcome.population;
    match population.basis {
        AuditPopulationBasis::Catalogue => {
            let mut note = format!(
                "Checked {} catalogued game{}.",
                population.catalogue_rows,
                if population.catalogue_rows == 1 {
                    ""
                } else {
                    "s"
                }
            );
            if population.companion_files > 0 {
                note.push_str(&format!(
                    " {} disc track file(s) named by catalogued disc images were included.",
                    population.companion_files
                ));
            }
            if population.catalogue_rows_unavailable > 0 {
                note.push_str(&format!(
                    " {} catalogue entr{} not on disk, so {} not checked.",
                    population.catalogue_rows_unavailable,
                    if population.catalogue_rows_unavailable == 1 {
                        "y was"
                    } else {
                        "ies were"
                    },
                    if population.catalogue_rows_unavailable == 1 {
                        "it was"
                    } else {
                        "they were"
                    },
                ));
            }
            note.push_str(" Artwork, manuals and other files beside the games were not read.");
            note
        }
        AuditPopulationBasis::FolderWalk if population.support_files_skipped > 0 => format!(
            "{} artwork, manual or metadata file(s) in the folder were not read.",
            population.support_files_skipped
        ),
        AuditPopulationBasis::FolderWalk => String::new(),
    }
}

fn folder_walk(
    confirmed: Option<RemoteCount>,
) -> archivefs_core::dat::sources::audit_targets::AuditTargets {
    use archivefs_core::dat::sources::audit_targets::AuditTargets;
    confirmed.map_or(
        AuditTargets::FolderWalkGamesOnly,
        AuditTargets::FolderWalkGamesOnlyWithRemote,
    )
}

/// The files the last audit skipped on remote storage, and the deliberate
/// way to read them: the number of files and the size come first.
fn show_remote_offer(ui: &mut egui::Ui, view: &DatSourcesPageView) -> Option<DatSourcesPageAction> {
    let count = view.remote_offer.filter(|_| view.running.is_none())?;
    let size = count.size_text();
    let asking = egui::Id::new(("remote-audit-confirm", count.games, count.bytes));
    let mut action = None;
    widgets::card(ui, |ui| {
        ui.strong(format!(
            "{} file(s) skipped: on network or archive-mounted storage ({size})",
            count.games
        ));
        ui.label("They were not read, so they neither failed nor are unmatched. You can check one game from its own page.");
        if !ui.data(|data| data.get_temp(asking).unwrap_or(false)) {
            if ui.button("Include them…").clicked() {
                ui.data_mut(|data| data.insert_temp(asking, true));
            }
            return;
        }
        ui.label(format!(
            "This checks the folder again and reads {} more file(s), about {size}, over the network or from mounted archives. It can take long and use that much download.",
            count.games
        ));
        ui.horizontal(|ui| {
            if ui
                .button(format!("Read {} file(s) ({size})", count.games))
                .clicked()
            {
                ui.data_mut(|data| data.insert_temp(asking, false));
                action = Some(DatSourcesPageAction::AuditWithRemote { confirmed: count });
            }
            if ui.button("Not now").clicked() {
                ui.data_mut(|data| data.insert_temp(asking, false));
            }
        });
    });
    action
}

/// The files a platform audit verifies: the catalogue's game units assigned
/// to that platform inside the scan folder, never unclassified files or
/// whatever else sits beside them.
/// Falls back to the games-only folder walk (which still skips known support files) when
/// no platform is assigned, for Arcade (whose sets and CHDs need the walk), or
/// when the catalogue cannot be read.
fn audit_targets_for(
    platform: Option<&str>,
    scan_root: &std::path::Path,
    database_path: Option<&std::path::Path>,
    confirmed: Option<RemoteCount>,
) -> archivefs_core::dat::sources::audit_targets::AuditTargets {
    use archivefs_core::dat::sources::audit_targets::{
        AuditTargets, RemoteFiles, catalogue_audit_targets_with,
    };
    // One file the person pointed at is their own choice.
    let remote = if scan_root.is_file() {
        RemoteFiles::Read
    } else {
        confirmed.map_or(RemoteFiles::Skip, RemoteFiles::Confirmed)
    };
    let (Some(platform), Some(database_path)) = (platform, database_path) else {
        return folder_walk(confirmed);
    };
    if platform == "Arcade" || !database_path.exists() {
        return folder_walk(confirmed);
    }
    let Ok(database) = archivefs_core::Database::open_read_only(database_path) else {
        return folder_walk(confirmed);
    };
    let Ok(archives) =
        archivefs_core::record_standing::load_current_archives(&database, database_path)
    else {
        return folder_walk(confirmed);
    };
    // Only this platform's rows. A row with no platform, or another platform,
    // is not read or hashed: it could never be in this catalogue, so checking
    // it guesses a catalogue for it. (An audit with no platform selected is
    // the folder walk above; dedicated discovery of unclassified files is not
    // part of a platform audit.)
    let rows = archives
        .into_iter()
        .filter(|archive| {
            archive
                .platform
                .as_deref()
                .and_then(archivefs_core::canonical_platform_for_alias)
                == Some(platform)
        })
        .map(|archive| archive.absolute_path);
    AuditTargets::Catalogue(catalogue_audit_targets_with(rows, scan_root, remote))
}

fn audit_view(outcome: &DatAuditOutcome, elapsed_seconds: Option<u64>) -> AuditResultView {
    let summary = &outcome.report.summary;
    // Every category the core counts, each with the meaning the core documents
    // for it. Zero counts are kept: "0 ambiguous" is a result, and hiding it
    // would make the reader wonder whether it was checked.
    let categories = vec![
        AuditCategoryView {
            label: "Exact",
            count: summary.exact,
            meaning: "A cryptographic hash (SHA-256, SHA-1 or MD5) matched exactly one catalogue entry.",
        },
        AuditCategoryView {
            label: "Exact (multiple)",
            count: summary.exact_multiple,
            meaning: "A cryptographic hash matched several catalogue entries; all are listed.",
        },
        AuditCategoryView {
            label: "Probable",
            count: summary.probable,
            meaning: "CRC32 (with size, where known) matched one entry. A 32-bit checksum is weaker evidence than a hash.",
        },
        AuditCategoryView {
            label: "Probable (multiple)",
            count: summary.probable_multiple,
            meaning: "CRC32 matched several entries. Deliberately not called exact: a 32-bit collision is as likely as a real duplicate.",
        },
        AuditCategoryView {
            label: "Filename only",
            count: summary.filename_only,
            meaning: "The name is in the catalogue and no hash was available. This says a name matched, not that this file did.",
        },
        AuditCategoryView {
            label: "Ambiguous",
            count: summary.ambiguous,
            meaning: "Candidates exist but the evidence disagrees - for example a CRC32 match whose size does not fit.",
        },
        AuditCategoryView {
            label: "Not in catalogue",
            count: summary.not_in_dat,
            meaning: "Hashes were compared and matched nothing. The file is not in this catalogue.",
        },
        AuditCategoryView {
            label: "No usable evidence",
            count: summary.no_evidence,
            meaning: "No hash could be compared and the name matched nothing.",
        },
    ];

    let content_by_path: std::collections::HashMap<_, _> = outcome
        .content
        .matches
        .iter()
        .map(|matched| (matched.local_path.as_str(), matched))
        .collect();
    let evidence_by_path: std::collections::HashMap<_, Vec<_>> = outcome
        .evidence_sources
        .iter()
        .fold(std::collections::HashMap::new(), |mut by_path, evidence| {
            by_path
                .entry(evidence.local_path.as_str())
                .or_default()
                .push(evidence.source_display_name.as_str());
            by_path
        });
    let entries: Vec<AuditEntryView> = outcome
        .report
        .entries
        .iter()
        .take(MAX_AUDIT_ENTRIES_SHOWN)
        .map(|entry| {
            let content = content_by_path
                .get(entry.local_path.as_str())
                .map(|matched| {
                    matched
                        .candidates
                        .iter()
                        .map(|candidate| {
                            content_technical_view(
                                &candidate.classification,
                                &candidate.original_metadata,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            AuditEntryView {
                file_name: entry.local_filename.clone(),
                verdict: entry.verdict.label(),
                detail: verdict_detail(&entry.verdict),
                evidence_sources: evidence_by_path
                    .get(entry.local_path.as_str())
                    .map(|sources| {
                        let mut sources = sources.clone();
                        sources.sort_unstable();
                        sources.dedup();
                        sources.into_iter().map(str::to_string).collect()
                    })
                    .unwrap_or_default(),
                content,
            }
        })
        .collect();
    let entries_truncated = outcome.report.entries.len().saturating_sub(entries.len());

    AuditResultView {
        source_display_name: outcome.source_display_name.clone(),
        source_id: outcome.source_id.clone(),
        dat_path: outcome.dat_path.clone(),
        scan_root: outcome.scan_root.clone(),
        scan_root_short: shorten_path(&outcome.scan_root),
        catalogue_names: outcome.catalogue_names.clone(),
        catalogue_entries: outcome.catalogue_entries,
        headline: outcome.headline(),
        elapsed_seconds,
        categories,
        entries,
        entries_truncated,
        archives: outcome
            .archives
            .iter()
            .map(|archive| ArchiveAuditView {
                archive_name: archive
                    .archive_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| archive.archive_path.display().to_string()),
                completion: archive_completion_label(&archive.completion),
                members: archive
                    .members
                    .iter()
                    .map(|member| ArchiveMemberAuditView {
                        index: member.evidence.index,
                        name: member.evidence.member_name_display.clone(),
                        status: archive_member_status_label(&member.evidence.status),
                        verdict: member
                            .verdict
                            .as_ref()
                            .map(|verdict| verdict.label().to_string()),
                        detail: member
                            .verdict
                            .as_ref()
                            .map(verdict_detail)
                            .unwrap_or_default(),
                        evidence_sources: {
                            let mut sources = member
                                .evidence_sources
                                .iter()
                                .map(|source| source.source_display_name.clone())
                                .collect::<Vec<_>>();
                            sources.sort();
                            sources.dedup();
                            sources
                        },
                    })
                    .collect(),
            })
            .collect(),
        unhashed: outcome
            .unhashed
            .iter()
            .map(|file| (file.file_name.clone(), file.detail.clone()))
            .collect(),
        unreadable_catalogues: outcome.unreadable_catalogues.clone(),
        truncated: outcome.truncated,
        files_scanned: outcome.files_scanned,
        population_note: population_note(outcome),
        content_selection: outcome.content.selection,
        content_summary: outcome.content.catalogue,
        policy: outcome.policy.as_ref().map(audit_policy_view),
        completion: dat_completion_view(outcome),
    }
}

fn archive_completion_label(
    completion: &archivefs_core::dat::archive::ArchivePassCompletion,
) -> String {
    use archivefs_core::dat::archive::{ArchivePassCompletion, ArchivePassStopReason};
    match completion {
        ArchivePassCompletion::Complete => "Complete archive pass".to_string(),
        ArchivePassCompletion::Incomplete { reason } => match reason {
            ArchivePassStopReason::Cancelled => "Incomplete: cancelled".to_string(),
            ArchivePassStopReason::MemberRefused { index, .. } => {
                format!("Incomplete: stopped at member #{index}")
            }
            ArchivePassStopReason::RunLogicalBudget => {
                "Incomplete: audit decode budget reached".to_string()
            }
            ArchivePassStopReason::OuterFileChanged => {
                "Incomplete: archive changed while it was read".to_string()
            }
            ArchivePassStopReason::SourceError { detail } => {
                format!("Incomplete: {detail}")
            }
        },
    }
}

fn archive_member_status_label(
    status: &archivefs_core::dat::archive::ArchiveMemberStatus,
) -> String {
    use archivefs_core::dat::archive::ArchiveMemberStatus;
    match status {
        ArchiveMemberStatus::HashComplete => "Decoded + hashed".to_string(),
        ArchiveMemberStatus::EmptyFile => "Empty member".to_string(),
        ArchiveMemberStatus::NestedArchive => "Nested archive refused".to_string(),
        ArchiveMemberStatus::Encrypted => "Encrypted member refused".to_string(),
        ArchiveMemberStatus::UnsupportedCodec { method } => {
            format!("Unsupported codec: {method}")
        }
        ArchiveMemberStatus::RefusedLimits { reason } => format!("Refused: {reason}"),
        ArchiveMemberStatus::Corrupt { detail } => format!("Corrupt: {detail}"),
        ArchiveMemberStatus::NotVerified { reason } => format!("Not verified: {reason}"),
    }
}

fn content_technical_view(
    classification: &DatContentClassification,
    metadata: &archivefs_core::dat::classification::DatOriginalMetadata,
) -> ContentTechnicalView {
    ContentTechnicalView {
        classification: classification.class.label().to_string(),
        confidence: classification.confidence.label().to_string(),
        evidence: classification
            .evidence
            .iter()
            .map(|item| {
                let upstream = item
                    .original_value
                    .as_deref()
                    .map(|value| format!(" — upstream: {value}"))
                    .unwrap_or_default();
                format!("{} ({}){upstream}", item.kind.label(), item.rule)
            })
            .collect(),
        original_metadata: metadata
            .fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        classifier_version: classification.classifier_version.clone(),
    }
}

/// Turns the core policy annotation into rows, without re-ranking anything:
/// the resolution the core produced is rendered as-is.
fn audit_policy_view(
    policy: &archivefs_core::dat::sources::audit_run::DatAuditPolicyOutcome,
) -> AuditPolicyView {
    let mut notes = Vec::new();
    for note in policy.notes.iter() {
        notes.push(AuditPolicyNoteView {
            file_name: std::path::Path::new(&note.local_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| note.local_path.clone()),
            verdict_label: note.verdict_label.clone(),
            ranked: note
                .resolution
                .entries
                .iter()
                .map(|entry| format!("{}. {}", entry.position, entry.candidate.label()))
                .collect(),
            explanations: note.resolution.explanations.clone(),
            decided: note.resolution.decided,
            winner: note
                .resolution
                .winner_index
                .and_then(|index| note.resolution.entries.get(index))
                .map(|entry| entry.candidate.label()),
            ambiguous: note.resolution.ambiguous,
            ambiguity_reason: note.resolution.ambiguity_reason.clone(),
        });
    }
    AuditPolicyView {
        source_ordering: policy.source_ordering.clone(),
        notes,
        notes_truncated: None,
    }
}

fn verdict_detail(verdict: &archivefs_core::dat::audit::AuditVerdict) -> String {
    use archivefs_core::dat::audit::AuditVerdict as V;
    match verdict {
        V::Exact {
            game_name,
            algorithm,
            ..
        } => format!("{game_name} ({algorithm})"),
        V::ExactMultipleCandidates {
            algorithm,
            count,
            game_names,
        }
        | V::ProbableMultipleCandidates {
            algorithm,
            count,
            game_names,
        } => format!(
            "{count} candidates by {algorithm}: {}",
            game_names.join(", ")
        ),
        V::Probable { game_name, .. } | V::FilenameOnly { game_name, .. } => game_name.clone(),
        V::Ambiguous { detail } => detail.clone(),
        V::NotInDat | V::NoUsableEvidence => String::new(),
    }
}

/// A stored Unix timestamp as a date and time, in UTC.
///
/// Hand-rolled rather than pulling in a date library for one label: the build
/// has no date dependency, and the only requirement here is that the value be
/// readable and unambiguous.
pub(crate) fn format_unix_timestamp(seconds: u64) -> String {
    let days_total = (seconds / 86_400) as i64;
    let time_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days_total);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        time_of_day / 3_600,
        (time_of_day % 3_600) / 60
    )
}

/// Days since 1970-01-01 to a civil date. Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------
// Unsubmitted UI state
// ---------------------------------------------------------------------------

/// Text and disclosures that are not policy.
///
/// Deliberately not part of [`DatSourcesPageState`]: an open picker and a
/// half-chosen audit folder are not preferences, and neither belongs in
/// something whose difference from disk defines the unsaved-change state.
#[derive(Default)]
pub(crate) struct DatSourcesPageUi {
    pub(crate) system_search: String,
    pub(crate) system_filter: your_systems::Filter,
    /// The system whose lists are shown under the table.
    pub(crate) system_lists: Option<String>,
    /// `None`: the Advanced catalogue section starts closed (open in tests).
    pub(crate) advanced_open: Option<bool>,
    /// "Details" on the one-line outcome of the last folder check asked for
    /// the Advanced section to be opened at once.
    pub(crate) open_advanced_now: bool,
    pub(crate) simple: simple::SimpleCheckUi,
    /// Session-local destination naming profile for rename previews. Linux is
    /// the implicit default so existing users retain their current behaviour.
    pub(crate) portability_target: Option<PortabilityTarget>,
    pub(crate) catalogue_picker: DatCataloguePickerState,
    pub(crate) selected_catalogue: Option<CatalogueRef>,
    pub(crate) open_catalogue_picker: bool,
    /// Session-only bulk disclosure choices for the two large DAT lists.
    /// `None` leaves individual card state alone; explicit actions set the
    /// whole list to compact or expanded browsing.
    pub(crate) local_sources_expanded: Option<bool>,
    /// Counts "Expand all" and "Collapse all". Each starts every row anew, the
    /// rows out of view too, which are not drawn to be told.
    local_sources_all_changed: u32,
    pub(crate) managed_sources_expanded: Option<bool>,
    /// Large local DAT registries are platform-first by default. These are
    /// session-only disclosure choices; the registry itself is unchanged.
    pub(crate) show_all_local_dat_sources: bool,
    pub(crate) show_unassigned_local_dat_sources: bool,
    /// Session-only practical navigation for long local DAT registries.
    pub(crate) local_source_query: String,
    /// Scroll to the list once, as if its matches were asked for.
    pub(crate) go_to_local_source: bool,
    /// The system of the game the page was opened for.
    pub(crate) for_system: Option<String>,
    /// The page still goes down to the list, which is sliding open.
    goes_to_list: bool,
    /// When the page last jumped to the list; see [`keep_jump`].
    jumped_at: Option<f64>,
    pub(crate) local_source_status: LocalDatStatusFilter,
    /// The catalogues the status asks a system for, by id, with the systems
    /// their headers name. `None` before they are counted.
    pub(crate) needs_system: Option<BTreeMap<String, Vec<String>>>,
    /// They are being counted anew; until then the last ones are shown.
    pub(crate) counting_again: bool,
    /// The catalogue a system was last chosen for in that list. What became of
    /// the choice, and Undo, are shown in its place there.
    pub(crate) system_chosen_for: Option<String>,
    /// The systems it was offered: after Undo it is back at once, before the
    /// catalogues are counted again.
    systems_offered: Vec<String>,
    /// What is under the pointer stays there; see [`in_place`].
    in_place: in_place::InPlace,
    /// Those that one button sets together are listed too; see
    /// [`suggested::folded`].
    pub(crate) one_by_one: bool,
    /// Which source's detail disclosure is open.
    pub(crate) open_inspect: Option<String>,
    /// Which source's platform picker is open.
    pub(crate) open_platform_picker: Option<String>,
    pub(crate) platform_query: String,
    /// Which source's audit target chooser is open.
    pub(crate) open_audit_picker: Option<String>,
    /// Whether the normal all-enabled Identify & Rename target chooser is
    /// open. It is transient UI only and never starts a scan by itself.
    pub(crate) open_combined_audit_picker: bool,
    pub(crate) quick_review_open: bool,
    /// Quick Rename keeps large recovery histories compact until explicitly
    /// expanded by the user.
    pub(crate) quick_recovery_expanded: bool,
    /// Whether Quick Rename's success summary is showing the itemized
    /// per-file "View details" disclosure. Reset whenever a new apply
    /// outcome replaces the one it was open for.
    pub(crate) quick_success_details_open: bool,
    /// Which source is awaiting removal confirmation.
    pub(crate) confirm_remove: Option<String>,
    /// Typed MAME software-list name for the deliberately narrow managed
    /// source add flow. There is intentionally no URL/provider field.
    pub(crate) managed_mame_name: String,
    pub(crate) confirm_remove_managed: Option<ManagedDatSourceId>,
    /// Which managed source is awaiting rollback-to-previous confirmation.
    pub(crate) confirm_rollback_managed: Option<ManagedDatSourceId>,
    pub(crate) open_managed_technical: Option<ManagedDatSourceId>,
    /// Per-pack free-text group filter. It limits rendering only; persisted
    /// selection remains the typed System/Category/Media key.
    pub(crate) tosec_group_filter: BTreeMap<String, String>,
    /// Zero-based page of the filtered group list, per pack.
    pub(crate) tosec_group_page: BTreeMap<String, usize>,
    pub(crate) tosec_bulk_confirm: Option<TosecBulkConfirm>,
    pub(crate) show_tosec_raw: BTreeSet<String>,
    /// Which diagnostic group's drill-down is open, as the group's stable id.
    /// One group expands at a time; expanding another collapses this one.
    pub(crate) open_diagnostic: Option<String>,
    /// Which rename-plan rows' review choices are open (source path).
    pub(crate) plan_review_open: Option<String>,
    /// Which rename-plan filter is active.
    pub(crate) plan_filter: RenamePlanFilter,
    /// 0-based page of the rename-plan rows list currently shown, so a
    /// large plan (Game Boy's proven 1839 actionable entries) never
    /// renders every row of the current filter's list at once. Selection
    /// itself (`review_decisions`, on [`DatSourcesPageState`]) is keyed by
    /// path and is unaffected by which page is on screen.
    pub(crate) plan_page: usize,
    /// The typed confirmation phrase for a large apply batch.
    pub(crate) plan_typed_confirmation: String,
    /// Whether the advanced recovery surface is narrowed to stale records.
    pub(crate) recovery_stale_review_open: bool,
    /// Which source's "Collection coverage" panel is expanded. Opening one
    /// triggers a single bounded coverage read; only one is open at a time.
    pub(crate) open_coverage: Option<String>,
    /// Which sources' "View missing games" drill-down lists are showing.
    pub(crate) coverage_missing_open: BTreeSet<String>,
}

impl DatSourcesPageUi {
    /// Whether the list of installed catalogues shows `row` now.
    fn lists(&self, row: &DatSourceRowView) -> bool {
        // "Only those with a system" would hide exactly those
        // that need a system.
        let needs_system = self.local_source_status == LocalDatStatusFilter::NeedsSystem;
        local_dat_row_listed(
            row,
            self.show_all_local_dat_sources || needs_system,
            self.show_unassigned_local_dat_sources,
            &self.local_source_query,
            self.local_source_status,
        ) && (!needs_system || self.needs_a_system(row))
    }

    /// Whether the status asks a system for `row` and none is chosen yet.
    fn needs_a_system(&self, row: &DatSourceRowView) -> bool {
        row.platform_display.is_none() && self.systems_for(&row.id).is_some()
    }

    /// The systems the status offers for a catalogue it asks one for.
    fn systems_for(&self, id: &str) -> Option<&Vec<String>> {
        let asked = self.needs_system.as_ref()?;
        asked.get(id).or_else(|| {
            (self.system_chosen_for.as_deref() == Some(id) && !self.systems_offered.is_empty())
                .then_some(&self.systems_offered)
        })
    }

    /// Remembers that a system was just chosen for `id` in the list.
    fn chose_a_system_for(&mut self, id: &str) {
        self.systems_offered = self.systems_for(id).cloned().unwrap_or_default();
        self.system_chosen_for = Some(id.to_string());
    }

    /// Whether `row` has the system that was last chosen in the list: what
    /// became of it is shown where the row was.
    fn shows_choice(&self, row: &DatSourceRowView) -> bool {
        self.local_source_status == LocalDatStatusFilter::NeedsSystem
            && self.system_chosen_for.as_ref() == Some(&row.id)
            && row.platform_id.is_some()
            && row.system_by_person
    }

    /// Shows the catalogues the status asks a system for, and only those.
    pub(crate) fn show_needs_system(&mut self) {
        self.local_source_query.clear();
        self.local_source_status = LocalDatStatusFilter::NeedsSystem;
        self.one_by_one = false;
        self.system_chosen_for = None;
        self.show_unassigned_local_dat_sources = true;
        self.go_to_local_source = true;
    }

    /// Shows this one catalogue of the list, open and marked, and scrolls to
    /// it. Details must be open for it to be seen.
    pub(crate) fn show_entry(&mut self, id: &str) {
        self.local_source_query = id.to_string();
        self.local_source_status = LocalDatStatusFilter::All;
        self.go_to_local_source = true;
    }

    /// Forgets every unsubmitted choice.
    pub(crate) fn clear(&mut self) {
        self.simple = simple::SimpleCheckUi::default();
        self.local_sources_expanded = None;
        self.selected_catalogue = None;
        self.open_catalogue_picker = false;
        self.managed_sources_expanded = None;
        self.open_inspect = None;
        self.open_platform_picker = None;
        self.platform_query.clear();
        self.local_source_query.clear();
        self.go_to_local_source = false;
        self.local_source_status = LocalDatStatusFilter::All;
        self.open_audit_picker = None;
        self.open_combined_audit_picker = false;
        self.quick_review_open = false;
        self.quick_recovery_expanded = false;
        self.quick_success_details_open = false;
        self.confirm_remove = None;
        self.managed_mame_name.clear();
        self.confirm_remove_managed = None;
        self.confirm_rollback_managed = None;
        self.open_managed_technical = None;
        self.tosec_group_filter.clear();
        self.tosec_group_page.clear();
        self.tosec_bulk_confirm = None;
        self.show_tosec_raw.clear();
        self.open_diagnostic = None;
        self.plan_review_open = None;
        self.plan_page = 0;
        self.plan_typed_confirmation.clear();
        self.recovery_stale_review_open = false;
        self.open_coverage = None;
        self.coverage_missing_open.clear();
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// The normal DAT view is useful only when it starts with sources that can
/// affect the user's configured library. Unassigned sources are retained and
/// remain one click away; unresolved assignments and real validation warnings
/// stay visible so this filter cannot hide a safety-relevant problem.
pub(crate) fn local_dat_row_visible(
    row: &DatSourceRowView,
    show_all: bool,
    show_unassigned: bool,
) -> bool {
    show_all
        || row.platform_display.is_some()
        || row.platform_unresolved
        || show_unassigned
        || row.current_file_missing_or_invalid
        || matches!(
            row.health_state,
            DatHealthState::ValidWithWarnings
                | DatHealthState::Invalid
                | DatHealthState::Unreadable
        )
}

/// Whether the "Installed DATs" list shows `row`. A typed search reaches
/// every catalogue, including unassigned ones the relevant-only view hides:
/// someone searching for a catalogue by name, path or id must find it.
pub(crate) fn local_dat_row_listed(
    row: &DatSourceRowView,
    show_all: bool,
    show_unassigned: bool,
    query: &str,
    status: LocalDatStatusFilter,
) -> bool {
    (!query.trim().is_empty() || local_dat_row_visible(row, show_all, show_unassigned))
        && local_dat_row_matches_filter(row, query, status)
}

/// `Some(true)` on the first frame a search changes to a non-empty text, or
/// when its matches were asked for, so the collapsed list holding them opens;
/// `None` otherwise, leaving the list as the person left it.
fn local_dat_search_opens_list(ui: &egui::Ui, query: &str, show_matches: bool) -> Option<bool> {
    let id = egui::Id::new("local-dat-search-last-query");
    let query = query.trim().to_string();
    let last = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    let changed = last != query;
    if changed {
        ui.data_mut(|d| d.insert_temp(id, query.clone()));
    }
    (show_matches || changed && !query.is_empty()).then_some(true)
}

/// Lets a jump win over a wheel that was turned before it. The wheel rolls on
/// for a moment, and what is left of it would end the jump on the way: whoever
/// scrolls and clicks at once would not see the list. After the jump itself a
/// new turn of the wheel counts again.
fn keep_jump(ui: &egui::Ui, jumped_at: &mut Option<f64>, jumps_now: bool) {
    const JUMP: f64 = 0.3;
    const ROLLS_ON: f64 = 1.0;
    ui.input_mut(|input| {
        if jumps_now {
            *jumped_at = Some(input.time);
        }
        let Some(at) = *jumped_at else {
            return;
        };
        let since = input.time - at;
        let turned = input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::MouseWheel { .. }));
        if since > ROLLS_ON || since > JUMP && turned {
            *jumped_at = None;
        } else {
            input.smooth_scroll_delta = egui::Vec2::ZERO;
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LocalDatStatusFilter {
    #[default]
    All,
    Ready,
    NeedsAttention,
    Unassigned,
    /// Those of [`DatSourcesPageUi::needs_system`].
    NeedsSystem,
}

pub(crate) fn local_dat_row_matches_filter(
    row: &DatSourceRowView,
    query: &str,
    status: LocalDatStatusFilter,
) -> bool {
    let query = query.trim().to_lowercase();
    let text_matches = query.is_empty()
        || row.display_name.to_lowercase().contains(&query)
        || row.id.to_lowercase() == query
        || row.path.to_lowercase().contains(&query)
        || row
            .platform_display
            .as_deref()
            .unwrap_or("unassigned")
            .to_lowercase()
            .contains(&query);
    let status_matches = match status {
        LocalDatStatusFilter::All => true,
        LocalDatStatusFilter::Ready => {
            row.enabled
                && !row.health_stale
                && matches!(
                    row.health_state,
                    DatHealthState::Valid | DatHealthState::ValidWithWarnings
                )
                && !row.current_file_missing_or_invalid
        }
        LocalDatStatusFilter::NeedsAttention => {
            row.health_stale
                || row.current_file_missing_or_invalid
                || matches!(
                    row.health_state,
                    DatHealthState::Invalid | DatHealthState::Unreadable
                )
        }
        LocalDatStatusFilter::Unassigned | LocalDatStatusFilter::NeedsSystem => {
            row.platform_display.is_none()
        }
    };
    text_matches && status_matches
}

/// The parts of the page's one "Technical details".
const IDENTITY_PROGRAMS: &str = "Game lists from your MAME and ScummVM programs";
const OWNED_AND_MISSING: &str = "What you have and what is missing, by system";

/// Draws the whole page and returns at most one requested action.
pub(crate) fn show_dat_sources_page(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    your_systems::show(ui, view, ui_state);
    let front = front::show(ui, view, ui_state);
    let front = front.or(front::show_list(ui, view, ui_state));
    front.or(show_dat_details(ui, view, ui_state))
}

/// What few people need: behind Details.
fn show_dat_details(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;

    if let Some(all_action) = update_all::show(ui, view) {
        action = Some(all_action);
    }
    if let Some(health_action) = update_health::show(ui, view) {
        action = Some(health_action);
    }
    verify_summary::show(ui, view);
    // What a check the person just ran found stays in sight; the full block is
    // under Advanced.
    if let Some(audit) = &view.audit {
        ui.horizontal_wrapped(|ui| {
            ui.label(last_check_line(audit));
            if ui.small_button("Details").clicked() {
                ui_state.open_advanced_now = true;
            }
        });
    }
    if let Some(running) = view.running.as_ref().or(view.catalogue_work.as_ref())
        && let Some(job_action) = show_running_job(ui, running)
    {
        action = Some(job_action);
    }

    // Everyday use is the Catalogues card above; per-source management, TOSEC
    // pack groups and policy are detail, kept one click away. (Page tests
    // render it open unless they say otherwise.)
    egui::CollapsingHeader::new("Advanced catalogue management")
        .id_salt("advanced-catalogue-management")
        .default_open(ui_state.advanced_open.unwrap_or(cfg!(test)))
        .open(std::mem::take(&mut ui_state.open_advanced_now).then_some(true))
        .show(ui, |ui| {
            ui.add_space(12.0);
            // Specialist checks and per-pack detail: not needed to get
            // catalogues, use them and see what was identified.
            if let Some(verify_action) = show_single_catalogue_verify_section(ui, view, ui_state) {
                action = Some(verify_action);
            }
            if view.audit.is_some() {
                show_last_folder(ui, view);
                ui.add_space(12.0);
            }
            if action.is_none()
                && let Some(coverage_action) = show_dat_coverage_section(ui, view, ui_state)
            {
                action = Some(coverage_action);
            }
            egui::CollapsingHeader::new("Your No-Intro packs")
                .default_open(cfg!(test))
                .show(ui, |ui| {
                    verify_summary::show_no_intro(ui, view);
                    if let Some(asked) = show_no_intro_details(ui, view) {
                        action = Some(asked);
                    }
                    ui.add_space(10.0);
                });
            if action.is_some() {
                ui.ctx().request_repaint();
            }
            ui.add_space(12.0);
            if action.is_none()
                && let Some(managed_action) = show_managed_dat_sources_section(ui, view, ui_state)
            {
                action = Some(managed_action);
            }

            ui.add_space(12.0);
            if action.is_none()
                && let Some(tosec_action) = show_tosec_release_packs_section(ui, view, ui_state)
            {
                action = Some(tosec_action);
            }

            // The policy section is always shown: its preferences and the Effective
            // Policy Summary are meaningful even before any source is registered.
            if action.is_none()
                && let Some(policy_action) = show_dat_policy_section(ui, &view.policy)
            {
                action = Some(policy_action);
            }
        });

    if let Some(offer) = show_remote_offer(ui, view)
        && action.is_none()
    {
        action = Some(offer);
    }
    if let Some(error) = &view.audit_error {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            "Audit could not run",
            error,
            widgets::StatusTone::Blocked,
        );
    }
    if action.is_none()
        && let Some(corrections) = &view.platform_corrections
        && let Some(corrections_action) = platform_corrections_panel::show(ui, corrections)
    {
        action = Some(DatSourcesPageAction::PlatformCorrections(
            corrections_action,
        ));
    }
    if let Some(enrichment) = &view.identity_enrichment {
        ui.add_space(8.0);
        if enrichment.conflicts > 0 {
            let mut detail = String::new();
            for conflict in enrichment.conflict_details.iter().take(3) {
                if !detail.is_empty() {
                    detail.push('\n');
                }
                let evidence = conflict
                    .evidence
                    .iter()
                    .map(|item| {
                        format!(
                            "{}: {}",
                            item.source.label(),
                            archivefs_core::platform::display_name_for(&item.platform)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                detail.push_str(&format!("{evidence} — Review required"));
            }
            if enrichment.conflict_details.len() > 3 {
                detail.push_str(&format!(
                    "\n…and {} more conflict(s)",
                    enrichment.conflict_details.len() - 3
                ));
            }
            widgets::banner(
                ui,
                "Platform conflict",
                &detail,
                widgets::StatusTone::Warning,
            );
        } else if enrichment.applied > 0 {
            widgets::banner(
                ui,
                "Platform identity enriched",
                &format!(
                    "{} library item(s) received verified DAT platform provenance. No ROM files or links were changed.",
                    enrichment.applied
                ),
                widgets::StatusTone::Success,
            );
        }
    }
    if let Some(audit) = &view.audit {
        ui.add_space(10.0);
        show_audit_result(ui, audit);
    }

    // The read-only rename-planning section, shown when the latest audit
    // produced a plan. It only ever displays and records review decisions.
    if let Some(plan) = &view.rename_plan
        && action.is_none()
        && let Some(plan_action) = show_rename_plan_section(ui, plan, ui_state)
    {
        action = Some(plan_action);
    }

    // Rename planning and journal/recovery history belong to Identify & Rename
    // and History & Logs. DAT Sources remains a catalogue-management surface;
    // keeping settled rename transactions out of this page prevents unrelated
    // old smoke-test records from looking like DAT health warnings. The data is
    // retained and the task-oriented Identify & Rename page still renders it.

    if !view.load_problems.is_empty() || !view.unresolved.is_empty() {
        ui.add_space(10.0);
        show_kept_but_not_understood(ui, view);
    }

    action
}

/// The list of catalogues, with its search inside.
fn show_catalogue_list(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let searching = !ui_state.local_source_query.trim().is_empty();
    let show_matches = std::mem::take(&mut ui_state.go_to_local_source);
    keep_jump(ui, &mut ui_state.jumped_at, show_matches);
    ui.add_space(6.0);

    let has_mame_recovery = view
        .rows
        .iter()
        .any(|row| row.mame_replacement_available && row.current_file_missing_or_invalid);
    let installed = egui::CollapsingHeader::new("The list of catalogues")
        // Keep the established small-source workflow expanded; the wall of
        // rows is the large-registry case this wrapper is meant to contain.
        // A broken MAME source is different: its recovery action must be
        // visible without making the user discover two disclosure controls.
        .default_open(view.rows.len() < 10 || has_mame_recovery)
        // A new search opens the list its matches are in; the person can
        // still close it again without the search reopening it every frame.
        .open(local_dat_search_opens_list(
            ui,
            &ui_state.local_source_query,
            show_matches,
        ))
        .show(ui, |ui| {
    ui.horizontal_wrapped(|ui| {
        ui.label("Find a catalogue");
        ui.text_edit_singleline(&mut ui_state.local_source_query)
            .on_hover_text("Searches the name, the place, the system and the catalogue's id.");
        ui.label("Show");
        egui::ComboBox::from_id_salt("local_dat_status_filter")
            .selected_text(match ui_state.local_source_status {
                LocalDatStatusFilter::All => "All",
                LocalDatStatusFilter::Ready => "Ready",
                LocalDatStatusFilter::NeedsAttention => "Needs attention",
                LocalDatStatusFilter::Unassigned => "Without a system",
                LocalDatStatusFilter::NeedsSystem => "Needs a system",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut ui_state.local_source_status,
                    LocalDatStatusFilter::All,
                    "All",
                );
                ui.selectable_value(
                    &mut ui_state.local_source_status,
                    LocalDatStatusFilter::Ready,
                    "Ready",
                );
                ui.selectable_value(
                    &mut ui_state.local_source_status,
                    LocalDatStatusFilter::NeedsAttention,
                    "Needs attention",
                );
                ui.selectable_value(
                    &mut ui_state.local_source_status,
                    LocalDatStatusFilter::Unassigned,
                    "Without a system",
                );
                ui.selectable_value(
                    &mut ui_state.local_source_status,
                    LocalDatStatusFilter::NeedsSystem,
                    "Needs a system",
                );
            });
    });
    if searching {
        let matches = view.rows.iter().filter(|row| ui_state.lists(row)).count();
        if matches > 0 {
            ui.strong(if matches == 1 {
                "1 catalogue matches, with or without a system.".to_string()
            } else {
                format!("{matches} catalogues match, with or without a system.")
            });
        }
    }
    let needs_system = ui_state.local_source_status == LocalDatStatusFilter::NeedsSystem;
    // Moves on only after the parts are drawn, so it is taken out meanwhile.
    let mut in_place = std::mem::take(&mut ui_state.in_place);
    in_place.begin(ui, show_matches || ui_state.jumped_at.is_some());
    if needs_system
        && let Some(undo) = in_place.part(
            ui,
            "needs a system",
            |ui| show_needs_system_line(ui, view, ui_state),
            Option::is_some,
        )
        && action.is_none()
    {
        action = Some(undo);
    }
    if let Some(undo) = in_place.part(
        ui,
        "undo for all",
        |ui| suggested::show_undo(ui, view),
        Option::is_some,
    ) && action.is_none()
    {
        action = Some(undo);
    }
    // They are about the whole list, and would push the few that are asked
    // about out of the window. "Show all" brings them back.
    if !needs_system {
    ui.label(egui::RichText::new("Catalogues you added. They stay on this computer, and EmuWiz does not update them by itself.").color(theme::muted(ui)).small());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(if view.rows.len() == 1 { "1 catalogue".to_string() } else { format!("{} catalogues", view.rows.len()) }).strong());
        // A long list opens without the catalogues that have no system. These
        // two also decide what the ownership part of Details lists.
        if ui
            .button(if ui_state.show_all_local_dat_sources {
                "Only those with a system"
            } else {
                "Show all catalogues"
            })
            .clicked()
        {
            ui_state.show_all_local_dat_sources = !ui_state.show_all_local_dat_sources;
        }
        if ui
            .button(if ui_state.show_unassigned_local_dat_sources {
                "Hide those without a system"
            } else {
                "Show those without a system"
            })
            .clicked()
        {
            ui_state.show_unassigned_local_dat_sources =
                !ui_state.show_unassigned_local_dat_sources;
        }
        if ui.button("Expand all").clicked() {
            ui_state.local_sources_expanded = Some(true);
            ui_state.local_sources_all_changed += 1;
        }
        if ui.button("Collapse all").clicked() {
            ui_state.local_sources_expanded = Some(false);
            ui_state.local_sources_all_changed += 1;
        }
    });
    if !view.rows.is_empty() {
        ui.horizontal(|ui| {
            if action.is_none()
                && widgets::action_button(
                    ui,
                    "Validate all",
                    widgets::ActionStyle::Secondary,
                    !view.background_busy,
                )
                .clicked()
            {
                action = Some(DatSourcesPageAction::ValidateAll);
            }
        });
        ui.add_space(6.0);
    }
    }
    if let Some(summary) = &view.last_validate_all_summary {
        show_validate_all_summary(ui, summary);
        ui.add_space(8.0);
    }
    if view.is_empty() {
        widgets::empty_state(
            ui,
            &crate::ui::icons::with_icon(crate::ui::icons::VERIFY, "No catalogues yet"),
            "Catalogues are optional: your games can be played without one. Add a catalogue \
             only if you want EmuWiz to confirm exactly which release each file is. Nothing is \
             downloaded and nothing is changed.",
            None,
        );
    } else {
        let folded = suggested::folded(view, ui_state);
        let visible_rows = view
            .rows
            .iter()
            .filter(|row| {
                ui_state.lists(row) && !folded.contains(&row.id) || ui_state.shows_choice(row)
            })
            .collect::<Vec<_>>();
        // The line above the list says it when none needs a system.
        if visible_rows.is_empty() && !(needs_system && !searching) {
            ui.label(
                egui::RichText::new(if searching {
                    "No installed catalogue matches this search."
                } else {
                    "No catalogue here has a system. Press Show all catalogues to see the rest."
                })
                .color(theme::muted(ui))
                .small(),
            );
        }
        // Catalogues that share a name are told apart by their id.
        let mut names = std::collections::HashSet::new();
        let shared_names: std::collections::HashSet<&str> = view
            .rows
            .iter()
            .map(|row| row.display_name.as_str())
            .filter(|name| !names.insert(*name))
            .collect();
        let listed = visible_rows.len();
        for row in visible_rows {
            let open = ui_state
                .local_sources_expanded
                .unwrap_or(view.rows.len() < 10 || row.current_file_missing_or_invalid);
            let title = if let Some(apart) = &row.told_apart {
                format!("{} · {} · {apart}", row.display_name, row.kind_label)
            } else if shared_names.contains(row.display_name.as_str()) {
                format!("{} · {} · id {}", row.display_name, row.kind_label, row.id)
            } else {
                format!("{} · {}", row.display_name, row.kind_label)
            };
            let title = if needs_system {
                format!("{title} · no system set yet")
            } else {
                title
            };
            // The one the page was opened for stands out and is open.
            let asked_for = row.id == ui_state.local_source_query;
            let mut frame = egui::Frame::NONE;
            if asked_for {
                frame = frame
                    .stroke(ui.visuals().selection.stroke)
                    .inner_margin(6.0);
            }
            // With the buttons for its system a row is higher.
            let name = (
                row.id.as_str(),
                ui_state.local_sources_all_changed,
                needs_system,
            );
            let waiting = action.is_none();
            let draw = |ui: &mut egui::Ui| {
                long_list::row(ui, listed, name, |ui| {
                if ui_state.shows_choice(row) {
                    if let Some(pressed) = show_chosen_system(ui, view, row) {
                        action.get_or_insert(pressed);
                    }
                    ui.add_space(8.0);
                    return;
                }
                frame.show(ui, |ui| {
                    egui::CollapsingHeader::new(title)
                        .id_salt(("local-dat-source", row.id.as_str()))
                        .default_open(open)
                        .open((asked_for && show_matches).then_some(true))
                        .show(ui, |ui| {
                            if action.is_none()
                                && let Some(row_action) = show_source_row(ui, row, view, ui_state)
                            {
                                action = Some(if needs_system {
                                    if matches!(row_action, DatSourcesPageAction::SetPlatform { .. })
                                    {
                                        ui_state.chose_a_system_for(&row.id);
                                    }
                                    save_chosen_system_now(view, row, row_action)
                                } else {
                                    row_action
                                });
                            }
                        });
                    if needs_system
                        && action.is_none()
                        && let Some(systems) = ui_state.systems_for(&row.id)
                        && let Some(platform) = show_named_systems(ui, &row.id, systems)
                    {
                        let chosen = DatSourcesPageAction::SetPlatform {
                            id: row.id.clone(),
                            platform: Some(platform),
                        };
                        ui_state.chose_a_system_for(&row.id);
                        action = Some(save_chosen_system_now(view, row, chosen));
                    }
                    if needs_system
                        && ui_state.system_chosen_for.as_ref() == Some(&row.id)
                        && let Some(again) = show_choice_answer(ui, view)
                    {
                        action.get_or_insert(again);
                    }
                });
                ui.add_space(8.0);
                });
                waiting && action.is_some()
            };
            in_place.part(ui, &row.id, draw, |pressed| *pressed);
        }
    }
    in_place.end(ui);
    ui_state.in_place = in_place;
    });
    // While the list slides open the page is too short to go all the way.
    ui_state.goes_to_list |= show_matches;
    if ui_state.goes_to_list {
        installed
            .header_response
            .scroll_to_me(Some(egui::Align::TOP));
        ui_state.goes_to_list = installed.openness < 1.0 && !installed.header_response.clicked();
    }
    // The way back is not hidden in a closed list, also after a new start.
    if installed.body_returned.is_none()
        && !view.suggested.said_above
        && let Some(undo) = suggested::show_undo(ui, view)
        && action.is_none()
    {
        action = Some(undo);
    }

    action
}

/// The "Collection coverage" section: how much of each platform's catalogue
/// the library covers, per source. Every number comes from the authoritative
/// core aggregation via [`DatSourcesPageState::load_coverage`]; this function
/// only lays it out and maps the panel's requests onto page actions.
fn show_dat_coverage_section(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let request = show_coverage_section(
        ui,
        &view.coverage_sources,
        &mut ui_state.open_coverage,
        &mut ui_state.coverage_missing_open,
        ui_state.show_all_local_dat_sources,
        ui_state.show_unassigned_local_dat_sources,
    )?;
    Some(match request {
        CoveragePanelRequest::Load { source_id } => {
            DatSourcesPageAction::LoadCoverage { id: source_id }
        }
        CoveragePanelRequest::Refresh { source_id } => {
            DatSourcesPageAction::RefreshCoverage { id: source_id }
        }
        CoveragePanelRequest::LoadMoreMissing { source_id } => {
            DatSourcesPageAction::LoadMoreCoverageMissing { id: source_id }
        }
        CoveragePanelRequest::Validate { source_id } => {
            DatSourcesPageAction::Validate { id: source_id }
        }
    })
}

fn show_authority_projection_section(
    ui: &mut egui::Ui,
    rows: &[AuthorityProjectionRow],
    no_intro_checking: bool,
) {
    egui::CollapsingHeader::new("Which catalogue each system should have")
        // Keep the existing DAT management cards visible in the initial
        // viewport; the projection is available on demand without changing
        // the established page hierarchy.
        .default_open(false)
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(
                    "What EmuWiz expects for each system. A catalogue can be in use and still be out of date.",
                )
                .color(theme::muted(ui))
                .small(),
            );
            if no_intro_checking {
                ui.label(no_intro_check::CHECKING);
                return;
            }
            for row in rows {
                widgets::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(&row.platform);
                        let (label, tone) = authority_coverage_presentation(row.coverage);
                        widgets::status_badge(ui, label, tone);
                    });
                    if row.expected_sources.is_empty() {
                        ui.label(egui::RichText::new(&row.reason).color(theme::muted(ui)));
                    } else {
                        for source in &row.expected_sources {
                            let role = match source.role {
                                archivefs_core::dat::coverage_expectations::CoverageSourceRole::Primary => "Primary",
                                archivefs_core::dat::coverage_expectations::CoverageSourceRole::Secondary => "Secondary",
                                archivefs_core::dat::coverage_expectations::CoverageSourceRole::Supplementary => "Supplementary",
                            };
                            let active = if source.active { "active" } else { "inactive" };
                            let managed = if source.managed { "managed" } else { "user-managed" };
                            ui.label(format!(
                                "{role}: {} · {active} · {managed} · {}",
                                source.label,
                                freshness_label(source.freshness)
                            ));
                        }
                        ui.label(egui::RichText::new(&row.reason).color(theme::muted(ui)).small());
                    }
                });
            }
        });
}

fn authority_coverage_presentation(
    state: archivefs_core::dat::coverage_expectations::PlatformCoverageState,
) -> (&'static str, widgets::StatusTone) {
    use archivefs_core::dat::coverage_expectations::PlatformCoverageState;
    match state {
        PlatformCoverageState::Covered => ("Covered", widgets::StatusTone::Success),
        PlatformCoverageState::ExpectedButMissing => {
            ("Expected — missing", widgets::StatusTone::Warning)
        }
        PlatformCoverageState::ExpectedButInactive => {
            ("Expected — inactive", widgets::StatusTone::Pending)
        }
        PlatformCoverageState::ExpectedButStale => {
            ("Expected — stale", widgets::StatusTone::Warning)
        }
        PlatformCoverageState::ExpectedButUnmanaged => {
            ("Expected — unmanaged", widgets::StatusTone::Info)
        }
        PlatformCoverageState::NoExpectedSource => {
            ("No expected source", widgets::StatusTone::Info)
        }
        PlatformCoverageState::UnknownPlatform => {
            ("Unknown platform", widgets::StatusTone::Blocked)
        }
    }
}

/// What the last check of a folder against a catalogue found.
/// One line: which folder was last checked and how many files matched.
fn last_check_line(audit: &AuditResultView) -> String {
    let matched: usize = audit
        .categories
        .iter()
        .filter(|category| category.label != "Not in catalogue")
        .map(|category| category.count)
        .sum();
    format!(
        "Last folder check: {} · {matched} matched a catalogue.",
        audit.source_display_name
    )
}

fn show_last_folder(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    ui.strong("The last folder you checked");
    let Some(audit) = &view.audit else {
        ui.label("You have not checked a folder since EmuWiz was started. To compare one with a catalogue, choose Verify Games below.");
        return;
    };
    ui.label(format!(
        "{} · {}",
        audit.source_display_name, audit.scan_root_short
    ));
    ui.horizontal_wrapped(|ui| {
        for category in &audit.categories {
            let label = if category.label == "Not in catalogue" {
                "No match"
            } else {
                category.label
            };
            ui.label(format!("{label}: {}", category.count))
                .on_hover_text(category.meaning);
        }
    });
    ui.weak("These are the results from that check. Files changed since then are not in it; check the folder again to include them.");
}

/// Explicit one-catalogue Verify entry point. The existing all-enabled
/// combined audit below is deliberately untouched. Aggregate folders take
/// the legacy folder-audit action because the shared resolver refuses to
/// pretend that a folder is one DAT.
fn show_single_catalogue_verify_section(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let folded = egui::CollapsingHeader::new("Verify with one catalogue").default_open(cfg!(test));
    folded.show(ui, |ui| {
        ui.label("Pick one installed catalogue, then the game folder to check. Checking only reads your games; changes always need a separate preview and your approval.");
        if view.audit.is_none() {
            show_last_folder(ui, view);
        }
        if widgets::action_button(
            ui,
            if ui_state.open_catalogue_picker {
                "Close catalogue picker"
            } else {
                "Verify Games…"
            },
            widgets::ActionStyle::Primary,
            true,
        )
        .clicked()
        {
            ui_state.open_catalogue_picker = !ui_state.open_catalogue_picker;
            if ui_state.open_catalogue_picker {
                ui_state.catalogue_picker.ensure_loaded();
            }
        }
        if !ui_state.open_catalogue_picker {
            return;
        }
        if ui_state.catalogue_picker.poll() || ui_state.catalogue_picker.loading {
            ui.ctx().request_repaint();
        }
        let _ = ui_state.catalogue_picker.show(
            ui,
            DatCatalogueWorkflow::Verify,
            &mut ui_state.selected_catalogue,
        );
        let Some(reference) = ui_state.selected_catalogue.as_ref() else {
            return;
        };
        ui.add_space(6.0);
        ui.label(egui::RichText::new("2. Choose what to check").strong());
        for folder in &view.library_folders {
            if widgets::action_button(
                ui,
                format!("Verify against {}", friendly_folder_label(folder)),
                widgets::ActionStyle::Quiet,
                true,
            )
            .clicked()
                && action.is_none()
            {
                if let Some(source_id) = aggregate_source_id(ui_state, reference) {
                    action = Some(DatSourcesPageAction::Audit {
                        id: source_id,
                        scan_root: folder.clone(),
                    });
                } else {
                    action = Some(DatSourcesPageAction::VerifyCatalogue {
                        reference: reference.clone(),
                        scan_root: folder.clone(),
                    });
                }
            }
        }
        let clicked = widgets::action_button(
            ui,
            "Choose another folder…",
            widgets::ActionStyle::Quiet,
            true,
        )
        .clicked();
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of(format!("{reference:?}"))
            .pick_folder_if(ui.ctx(), clicked)
        {
            if let Some(source_id) = aggregate_source_id(ui_state, reference) {
                action = Some(DatSourcesPageAction::Audit {
                    id: source_id,
                    scan_root: path,
                });
            } else {
                action = Some(DatSourcesPageAction::VerifyCatalogue {
                    reference: reference.clone(),
                    scan_root: path,
                });
            }
        }
    });
    action
}

fn aggregate_source_id(ui_state: &DatSourcesPageUi, reference: &CatalogueRef) -> Option<String> {
    let CatalogueRef::Local { source_id, member } = reference else {
        return None;
    };
    if member.is_some() {
        return None;
    }
    ui_state
        .catalogue_picker
        .summaries()
        .iter()
        .find(|summary| {
            &summary.reference == reference
                && matches!(
                    summary.availability,
                    CatalogueAvailability::AggregateFolder { .. }
                )
        })
        .map(|_| source_id.clone())
}

/// What EmuWiz knows of the imported No-Intro packs, and the way back to an
/// earlier one. Packs are added at the top of the page.
fn show_no_intro_details(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let action = show_no_intro_lifecycle_status(ui, view);
    if let Some(staged) = &view.no_intro_staged {
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            ui.strong("The pack that was read, but is not used");
            ui.label(format!(
                "{} · {} catalogue(s)",
                no_intro_classification_label(staged.classification),
                staged.accepted.len()
            ));
            if let Some(delta) = &view.no_intro_delta {
                ui.label(format!(
                    "Compared with the one you use: {} games added, {} removed, {} changed, {} renamed.",
                    delta.entries_added,
                    delta.entries_removed,
                    delta.entries_changed,
                    delta.renamed_canonical_entries,
                ));
            }
            if !staged.rejected.is_empty() {
                ui.collapsing("Files in the pack that could not be used", |ui| {
                    for member in &staged.rejected {
                        ui.label(format!("{}: {}", member.member, member.reason));
                    }
                });
            }
        });
    }
    if let Some(installed) = &view.no_intro_installed {
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            ui.label(egui::RichText::new("Installed No-Intro snapshot").strong());
            ui.label(format!(
                "{} · {} valid DAT(s) · snapshot hash {}…",
                no_intro_classification_label(installed.classification),
                installed.accepted.len(),
                installed.pack_sha256.chars().take(12).collect::<String>()
            ));
            ui.label("Installed revision: version signals retained in each DAT. Remote update status is unknown until you check DAT-o-MATIC and import a candidate.");
            ui.label("This is evidence metadata only; it does not imply a complete commercial-game collection.");
            if view.no_intro_import_status == Some(NoIntroPackImportStatus::Unchanged) {
                ui.label("The selected pack is already installed (Unchanged).");
            }
        });
    }
    action
}

/// Compact projection of the managed No-Intro lifecycle.  This deliberately
/// reports imported state, not remote freshness: EmuWiz does not query
/// DAT-o-MATIC and cannot honestly claim that a source is "up to date".
fn show_no_intro_lifecycle_status(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    if view.no_intro_checking {
        ui.label(no_intro_check::CHECKING);
        return None;
    }
    let Some(report) = &view.no_intro_status else {
        if let Some(error) = &view.no_intro_status_error {
            ui.label(
                egui::RichText::new(format!("Managed status unavailable: {error}"))
                    .color(widgets::StatusTone::Warning.color(ui))
                    .small(),
            );
        }
        return None;
    };
    ui.add_space(6.0);
    ui.label(egui::RichText::new("Managed No-Intro sources").strong());
    if report.platforms.is_empty() {
        ui.label(
            egui::RichText::new("No imported snapshot yet.")
                .color(theme::muted(ui))
                .small(),
        );
    }
    for platform in &report.platforms {
        let (label, tone) = match platform.health {
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::Healthy => (
                "Installed snapshot · update status unknown",
                widgets::StatusTone::Success,
            ),
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::Conflict => {
                ("Needs review / conflict", widgets::StatusTone::Warning)
            }
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::Invalid => {
                ("Invalid snapshot", widgets::StatusTone::Blocked)
            }
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::NoCurrent => {
                ("No current snapshot", widgets::StatusTone::Pending)
            }
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::Stale => {
                ("Superseded snapshot", widgets::StatusTone::Warning)
            }
            archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth::Unknown => {
                ("Status unknown", widgets::StatusTone::Pending)
            }
        };
        ui.horizontal(|ui| {
            ui.label(
                platform
                    .canonical_platform
                    .as_deref()
                    .unwrap_or(&platform.platform_key),
            );
            widgets::status_badge(ui, label, tone);
        });
        if let Some(imported) = platform.imported_at_unix_seconds {
            ui.label(
                egui::RichText::new(format!(
                    "Imported {} · variant details available in inspection",
                    format_unix_timestamp(imported)
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
        if let Some(hash) = &platform.current_pack_sha256 {
            ui.label(
                egui::RichText::new(format!(
                    "Snapshot {}…",
                    hash.chars().take(12).collect::<String>()
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
        for coverage in &platform.coverage {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    coverage.family,
                    coverage.variant.label()
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
        if platform.rollback_available
            && widgets::action_button(
                ui,
                "Restore previous snapshot",
                widgets::ActionStyle::Quiet,
                !view.background_busy,
            )
            .clicked()
        {
            action = Some(DatSourcesPageAction::RollbackNoIntroPack);
        }
    }
    if let Some(status) = view.no_intro_import_status {
        let message = match status {
            NoIntroPackImportStatus::Unchanged => "Already imported — no changes.",
            NoIntroPackImportStatus::Updated => "Updated to the newly imported snapshot.",
        };
        ui.label(
            egui::RichText::new(message)
                .color(widgets::StatusTone::Success.color(ui))
                .small(),
        );
    }
    action
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} bytes")
    }
}

fn no_intro_classification_label(classification: NoIntroPackClassification) -> &'static str {
    match classification {
        NoIntroPackClassification::Standard => "Standard No-Intro",
        NoIntroPackClassification::Aftermarket => "Aftermarket / Love Pack",
        NoIntroPackClassification::Bios => "No-Intro BIOS",
        NoIntroPackClassification::Mixed => "Mixed No-Intro pack",
        NoIntroPackClassification::Unknown => "No-Intro pack with unknown variant",
    }
}

/// What is being done, with the pack's file or folder name: two may follow
/// each other.
fn no_intro_pack_work(doing: &str, source: Option<&Path>) -> String {
    let name = source
        .and_then(Path::file_name)
        .map(|name| format!(" \"{}\"", name.to_string_lossy()))
        .unwrap_or_default();
    format!("{doing} the No-Intro pack{name}. The window stays usable.")
}

fn inspection_from_import_report(
    report: &archivefs_core::identity_source::no_intro::NoIntroPackImportReport,
) -> NoIntroPackInspection {
    NoIntroPackInspection {
        pack_sha256: report.pack_sha256.clone(),
        classification: NoIntroPackClassification::from_variants(
            report.accepted.iter().map(|source| source.variant),
        ),
        accepted: report
            .accepted
            .iter()
            .map(
                |source| archivefs_core::identity_source::no_intro::NoIntroPackMemberInspection {
                    member: source.artifact_name.clone(),
                    system_name: source.system_name.clone(),
                    variant: source.variant,
                    upstream_version: source.upstream_version.clone(),
                    artifact_sha256: source.artifact_sha256.clone(),
                    entry_count: source.entry_count,
                    rom_count: source.rom_count,
                },
            )
            .collect(),
        rejected: report.rejected.clone(),
    }
}

fn choose_local_dat_file(context: &egui::Context, clicked: bool, title: &str) -> Option<PathBuf> {
    crate::ui::picker::Dialog::new()
        .of(title)
        .set_title(title)
        .add_filter("DAT catalogues", &["dat", "xml"])
        .pick_file_if(context, clicked)
}

/// One line of the compact evidence-readiness list: a Ready/Missing badge
/// plus the underlying count, so a normal user sees at a glance which
/// evidence a scan will use without opening DAT Sources or choosing a DAT
/// by hand.
fn show_evidence_readiness_row(ui: &mut egui::Ui, label: &str, count: usize, detail: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).strong());
        if count > 0 {
            widgets::status_badge(ui, "Ready", widgets::StatusTone::Success);
        } else {
            widgets::status_badge(ui, "Not configured", widgets::StatusTone::Pending);
        }
    });
    ui.label(egui::RichText::new(detail).color(theme::muted(ui)).small());
}

/// Draws the task-oriented entry point for evidence-backed library renaming.
///
/// This intentionally reuses the same `DatSourcesPageState` actions and
/// read-only audit/plan/apply pipeline as the advanced DAT Sources page. It
/// does not infer a catalogue from a folder name or a file extension: it uses
/// every enabled local catalogue and installed managed *game* snapshot, then
/// preserves the exact agreeing source provenance. The user chooses only a
/// library folder (or one regular file). The resulting plan still requires an
/// explicit review and apply.
pub(crate) fn show_identify_rename_page(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;

    widgets::page_header_with_icon(
        ui,
        crate::ui::icons::VERIFY,
        "Identify & Rename",
        "Identify files from enabled evidence catalogues, review canonical names, then apply only the changes you approve.",
    );
    widgets::banner(
        ui,
        "No filename guessing",
        "A rename is suggested only after an exact cryptographic DAT match. Unmatched, ambiguous, unsupported, and conflicting files stay untouched.",
        widgets::StatusTone::Info,
    );
    ui.add_space(8.0);

    save_result::show(ui, &view.save_results);

    if let Some(running) = &view.running
        && let Some(job_action) = show_running_job(ui, running)
    {
        action = Some(job_action);
    }
    if let Some(offer) = show_remote_offer(ui, view)
        && action.is_none()
    {
        action = Some(offer);
    }
    if let Some(error) = &view.audit_error {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            "Identification could not run",
            error,
            widgets::StatusTone::Blocked,
        );
    }

    // WHDLoad is identified only by the exact display name EmuWiz itself
    // assigns on import (`add_whdload_catalogue`) - never by platform, so
    // this stays a UI-only evidence-category split, not a per-platform rule.
    let whdload_enabled = view
        .rows
        .iter()
        .filter(|row| row.enabled && row.display_name == "WHDLoad / Retroplay catalogue")
        .count();
    let local_enabled = view
        .rows
        .iter()
        .filter(|row| row.enabled && row.display_name != "WHDLoad / Retroplay catalogue")
        .count();
    let mame_installed = view.managed_rows.iter().filter(|row| row.installed).count();
    let redump_installed = view
        .redump_game_rows
        .iter()
        .filter(|row| row.installed)
        .count();
    let selected_tosec: usize = view
        .tosec_packs
        .iter()
        .map(|pack| pack.selected_dat_count)
        .sum();
    widgets::section_header(
        ui,
        "Available evidence",
        Some(
            "One scan compares each file with every eligible installed catalogue. BIOS DATs are excluded. DAT Sources is where you add or change any of these; nothing here needs a manual per-scan choice.",
        ),
    );
    widgets::card(ui, |ui| {
        show_evidence_readiness_row(
            ui,
            "No-Intro / Local DATs",
            local_enabled,
            &format!("{local_enabled} enabled local catalogue(s)"),
        );
        show_evidence_readiness_row(
            ui,
            "TOSEC",
            selected_tosec,
            &format!("{selected_tosec} selected TOSEC DAT(s)"),
        );
        show_evidence_readiness_row(
            ui,
            "Redump",
            redump_installed,
            &format!("{redump_installed} installed game catalogue(s)"),
        );
        show_evidence_readiness_row(
            ui,
            "Arcade verification data",
            simple::arcade_ready_count(view),
            "Imported Arcade verification data works without an installed MAME program.",
        );
        widgets::technical_details(ui, "mame-software-lists", |ui| {
            show_evidence_readiness_row(
                ui,
                "MAME software lists",
                mame_installed,
                "These check computer and console software separately; they are not needed for Arcade verification.",
            );
        });
        show_evidence_readiness_row(
            ui,
            "WHDLoad",
            whdload_enabled,
            &format!("{whdload_enabled} enabled WHDLoad catalogue(s)"),
        );
        ui.separator();
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Choose what to identify").strong());
        ui.label(
            egui::RichText::new(
                "Choose one configured library folder or a regular file. The audit is read-only.",
            )
            .color(theme::muted(ui))
            .small(),
        );
        ui.add_space(4.0);
        // TOSEC and WHDLoad are valid audit inputs too. Keep the gate aligned
        // with `combined_audit_sources`, otherwise a user who has enabled
        // only the BBC's TOSEC evidence can never reach the folder picker.
        let can_scan = !view.background_busy
            && local_enabled + selected_tosec + whdload_enabled + mame_installed + redump_installed
                > 0;
        if widgets::action_button(
            ui,
            if ui_state.open_combined_audit_picker {
                "Cancel library choice"
            } else {
                "Choose library or file…"
            },
            widgets::ActionStyle::Primary,
            can_scan,
        )
        .clicked()
            && action.is_none()
        {
            ui_state.open_combined_audit_picker = !ui_state.open_combined_audit_picker;
        }
        if ui_state.open_combined_audit_picker
            && action.is_none()
            && let Some(audit_action) = show_combined_audit_target_picker(ui, view)
        {
            action = Some(audit_action);
        }
    });

    if let Some(audit) = &view.audit {
        ui.add_space(10.0);
        show_audit_result(ui, audit);
    }
    if let Some(plan) = &view.rename_plan
        && action.is_none()
        && let Some(plan_action) = show_rename_plan_section(ui, plan, ui_state)
    {
        action = Some(plan_action);
    }
    if action.is_none()
        && let Some(apply_action) = show_rename_apply_section(ui, &view.rename_apply, ui_state)
    {
        action = Some(apply_action);
    }

    if matches!(action, Some(DatSourcesPageAction::AuditAllEnabled { .. })) {
        ui_state.open_combined_audit_picker = false;
    }
    action
}

/// Draws the plain-language front door onto the same Identify & Rename state.
/// It intentionally keeps the technical plan hidden until the user asks to
/// review it; all scanning, selection, transaction, journal and apply actions
/// remain the existing production actions above.
pub(crate) fn show_quick_rename_page(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::page_header_with_icon(
        ui,
        crate::ui::icons::CLEAN_UP,
        "Quick Rename",
        "Safely identify and rename games using verified catalogue evidence.",
    );
    widgets::banner(
        ui,
        "Your files are safe",
        "Scanning is read-only. Renaming still requires review, fresh safety checks, and a recovery journal.",
        widgets::StatusTone::Info,
    );

    save_result::show(ui, &view.save_results);

    if let Some(running) = &view.running
        && let Some(job_action) = show_running_job(ui, running)
    {
        action = Some(job_action);
    }
    if let Some(offer) = show_remote_offer(ui, view)
        && action.is_none()
    {
        action = Some(offer);
    }
    if let Some(error) = &view.audit_error {
        widgets::banner(
            ui,
            "Scan could not run",
            error,
            widgets::StatusTone::Blocked,
        );
    }

    // Recovery transactions, split three ways so the simple workflow only
    // ever force-shows history that is genuinely about *this* folder:
    //   A) unresolved (non-`Applied`) AND for the current target -> shown
    //      directly, since it genuinely blocks trusting this folder's state.
    //   B) unresolved but for some OTHER folder/library entirely -> not a
    //      reason to interrupt this one; collapsed with (C) below.
    //   C) settled/`Applied` -> optional rollback history regardless of
    //      folder; always collapsed.
    // The current target is the best folder identity actually available:
    // a completed plan's `scan_root`, falling back to the last audit's own
    // `scan_root` if the plan failed to build. Before either exists there
    // is no current target to compare against at all - matching nothing is
    // not the same as *proven* irrelevant, so every unresolved transaction
    // stays in group (A) rather than being guessed into (B).
    if let Some(note) = view.rename_apply.recovery_note {
        ui.add_space(10.0);
        ui.label(note);
    }
    if action.is_none() && !view.rename_apply.recovery.is_empty() {
        let current_root: Option<&str> = view
            .rename_plan
            .as_ref()
            .map(|plan| plan.scan_root.as_str())
            .or_else(|| view.audit.as_ref().map(|audit| audit.scan_root.as_str()));
        let mut blocking = Vec::new();
        let mut other = Vec::new();
        for recovery in &view.rename_apply.recovery {
            // Truthfully interrupted (`state.needs_recovery()`) AND not
            // already resolved (`resolution.is_none()`) AND for this
            // folder: only that combination genuinely still needs a
            // decision right now. An acknowledged "Leave untouched" moves
            // here regardless of folder, exactly like settled history.
            if recovery.state.needs_recovery()
                && recovery.resolution.is_none()
                && current_root
                    .is_none_or(|root| transaction_targets_root(&recovery.source_scan_root, root))
            {
                blocking.push(recovery.clone());
            } else {
                other.push(recovery.clone());
            }
        }
        if !blocking.is_empty() {
            let undo_available = view
                .rename_apply
                .recovery
                .iter()
                .filter(|recovery| recovery.presentation.actions.undo)
                .count();
            ui.add_space(10.0);
            widgets::banner(
                ui,
                "Action needed to finish a previous change",
                &format!(
                    "Action needed: {} · Undo available: {}. Resolve the action-needed transaction{} before Quick Rename can safely continue in this folder.",
                    blocking.len(),
                    undo_available,
                    if blocking.len() == 1 { "" } else { "s" },
                ),
                widgets::StatusTone::Warning,
            );
            egui::CollapsingHeader::new(format!(
                "Undo or continue an interrupted rename ({})",
                blocking.len()
            ))
            .id_salt("quick-rename-blocking-recovery")
            .default_open(true)
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(
                        "Expand this section to review rollback and recovery actions.",
                    )
                    .color(theme::muted(ui))
                    .small(),
                );
                ui.add_space(4.0);
                if let Some(recovery_action) = show_recovery_transactions(
                    ui,
                    &blocking,
                    view.rename_apply.rollback_running,
                    view.rename_apply.resume_running,
                ) {
                    action = Some(recovery_action);
                }
            });
        }
        if action.is_none() && !other.is_empty() {
            ui.add_space(10.0);
            let recovery_total = other.len();
            egui::CollapsingHeader::new(format!("View recovery/history ({})", other.len()))
                .id_salt("quick_rename_history")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Transactions for other folders, and settled transactions still \
                             eligible for rollback.",
                        )
                        .color(theme::muted(ui))
                        .small(),
                    );
                    ui.add_space(4.0);
                    if other
                        .iter()
                        .any(|recovery| recovery.state == TransactionState::Applied)
                        && ui.button("Hide settled history").clicked()
                    {
                        action = Some(DatSourcesPageAction::HideSettledRecoveryHistory);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} previous change{} need attention",
                            recovery_total,
                            if recovery_total == 1 { "" } else { "s" }
                        ));
                        let undo_count = other
                            .iter()
                            .filter(|recovery| recovery.presentation.actions.undo)
                            .count();
                        if undo_count > 0 {
                            ui.label(format!("{undo_count} can be undone"));
                        }
                    });
                    let visible_count = if ui_state.quick_recovery_expanded {
                        recovery_total
                    } else {
                        recovery_total.min(3)
                    };
                    let toggle_label = if ui_state.quick_recovery_expanded {
                        "Show fewer".to_string()
                    } else {
                        format!("Show all {recovery_total}")
                    };
                    if recovery_total > 3 && ui.button(toggle_label).clicked() {
                        ui_state.quick_recovery_expanded = !ui_state.quick_recovery_expanded;
                    }
                    if let Some(recovery_action) = show_recovery_transactions(
                        ui,
                        &other[..visible_count],
                        view.rename_apply.rollback_running,
                        view.rename_apply.resume_running,
                    ) {
                        action = Some(recovery_action);
                    }
                });
        }
        if let Some(error) = &view.rename_apply.recovery_resolution_error {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Your choice could not be saved",
                error,
                widgets::StatusTone::Blocked,
            );
        }
    }

    let showing_confirmation_or_success =
        view.rename_apply.review.is_some() || view.rename_apply.outcome.is_some();

    if action.is_none()
        && !showing_confirmation_or_success
        && view.rename_plan.is_none()
        && view.rename_apply.review.is_none()
    {
        widgets::card(ui, |ui| {
            ui.label(egui::RichText::new("Library").strong());
            ui.label(
                egui::RichText::new(
                    "EmuWiz will use every enabled, applicable evidence catalogue automatically.",
                )
                .color(theme::muted(ui))
                .small(),
            );
            if widgets::action_button(
                ui,
                if ui_state.open_combined_audit_picker {
                    "Cancel library choice"
                } else {
                    "Choose library or folder…"
                },
                widgets::ActionStyle::Primary,
                !view.background_busy,
            )
            .clicked()
            {
                ui_state.open_combined_audit_picker = !ui_state.open_combined_audit_picker;
            }
            if ui_state.open_combined_audit_picker
                && let Some(picker_action) = show_combined_audit_target_picker(ui, view)
            {
                action = Some(picker_action);
            }
        });
    }

    if let Some(plan) = &view.rename_plan {
        let safe = plan.counts.suggested;
        let canonical = plan.counts.already_canonical;
        let unsupported = plan.counts.unsupported;
        let ambiguous = plan.counts.ambiguous;
        let conflicts = plan.counts.conflicts;
        let unresolved = ambiguous + conflicts + plan.counts.blocked;
        // Metadata and other non-game files (for example RomM's
        // gamelist.xml, artwork and manuals) remain in Details but are not
        // presented as game candidates in this normal-user summary.
        let candidate_count = plan.rows.len().saturating_sub(
            plan.counts.excluded_by_content_policy + plan.counts.unclassified_content,
        );

        // The summary card and its buttons are the starting point of the
        // simple workflow; once a confirmation or a result is on screen,
        // Quick Rename shows exactly one thing at a time so the user is
        // never looking at two conflicting next steps.
        if action.is_none() && !showing_confirmation_or_success {
            ui.add_space(10.0);
            widgets::card(ui, |ui| {
                ui.label(
                    egui::RichText::new(format!("{candidate_count} game archive(s) found"))
                        .strong(),
                );
                ui.label(format!("{safe} safe renames"));
                ui.label(format!("{canonical} verified correct"));
                ui.label(
                    egui::RichText::new(QUICK_RENAME_VERIFIED_CORRECT_EXPLANATION)
                        .color(theme::muted(ui))
                        .small(),
                );
                ui.label(format!("{unsupported} verified but unsupported"));
                ui.label(format!("{unresolved} unresolved / no safe rename"));
                if unresolved > 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "Unresolved breakdown: {} conflicts · {} ambiguous · {} blocked",
                            conflicts, ambiguous, plan.counts.blocked
                        ))
                        .color(theme::muted(ui))
                        .small(),
                    );
                    ui.label(
                        egui::RichText::new(QUICK_RENAME_UNRESOLVED_EXPLANATION)
                            .color(theme::muted(ui))
                            .small(),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::action_button(
                        ui,
                        "Review changes",
                        widgets::ActionStyle::Secondary,
                        safe > 0,
                    )
                    .clicked()
                    {
                        ui_state.quick_review_open = true;
                    }
                    if widgets::action_button(
                        ui,
                        format!("Rename {safe} verified files"),
                        widgets::ActionStyle::Primary,
                        safe > 0,
                    )
                    .clicked()
                    {
                        // One click does everything: select every currently
                        // safe/actionable proposal, then build the exact
                        // same production transaction the advanced planner
                        // builds. See `DatSourcesPageAction::QuickRenamePrepareApply`.
                        ui_state.quick_success_details_open = false;
                        action = Some(DatSourcesPageAction::QuickRenamePrepareApply);
                    }
                    if unresolved > 0 {
                        if ui.button("Get missing evidence").clicked() {
                            action = Some(DatSourcesPageAction::OpenDatSources);
                        }
                        if ui.button("See unresolved files").clicked() {
                            ui_state.quick_review_open = true;
                        }
                    }
                    // Always available, not only after a completed apply:
                    // covers a scan with zero safe renames, or simply
                    // deciding not to proceed with this folder - the user
                    // is never forced to navigate away and back to pick a
                    // different library.
                    if widgets::action_button(
                        ui,
                        "Rename another library",
                        widgets::ActionStyle::Quiet,
                        true,
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::ResetQuickRenameSession);
                    }
                });
                if unresolved > 0 {
                    ui.label(
                        egui::RichText::new(
                            "Some files need more evidence or are not safe to rename.",
                        )
                        .color(theme::muted(ui))
                        .small(),
                    );
                }
                if let Some(notice) = &plan.error {
                    ui.colored_label(theme::WARNING, notice);
                }
                if conflicts > 0 {
                    ui.label(
                        egui::RichText::new(QUICK_RENAME_CONFLICT_EXPLANATION)
                            .color(theme::muted(ui))
                            .small(),
                    );
                }
            });
        }

        // "Review changes" is the deliberately separate advanced route: it
        // is the full Identify & Rename planner (filters, per-row Accept/
        // Ignore/Needs review, "Planning only" terminology and all), never
        // required for the simple path above.
        if ui_state.quick_review_open {
            if ui.button("‹ Back to Quick Rename summary").clicked() {
                ui_state.quick_review_open = false;
            }
            if action.is_none()
                && let Some(plan_action) = show_rename_plan_section(ui, plan, ui_state)
            {
                action = Some(plan_action);
            }
            if action.is_none()
                && let Some(apply_action) =
                    show_rename_apply_review_and_outcome(ui, &view.rename_apply, ui_state)
            {
                action = Some(apply_action);
            }
        } else {
            // The simple path's own confirmation and success cards - no
            // planner terminology, no row-by-row selection, no trusted-root
            // or transaction-ID detail.
            if action.is_none()
                && let Some(review) = &view.rename_apply.review
                && let Some(confirm_action) = show_quick_rename_confirmation(
                    ui,
                    review,
                    unsupported,
                    ambiguous,
                    conflicts,
                    &view.rename_apply,
                    ui_state,
                )
            {
                action = Some(confirm_action);
            }
            if action.is_none()
                && let Some(outcome) = &view.rename_apply.outcome
                && let Some(success_action) = show_quick_rename_success(ui, outcome, ui_state)
            {
                action = Some(success_action);
            }
        }
    }
    // Rollback feedback is rendered at the page level, not nested under
    // `rename_plan` - a user can roll back a settled transaction straight
    // from the recovery/history section above without ever having loaded a
    // plan (or scanned) in this session, and the result must still be
    // visible. Suppressed only in the exact case where
    // `show_rename_apply_review_and_outcome` already rendered this same
    // data above (the advanced `Review changes` route, which is only ever
    // reachable once a plan exists) - never suppressed merely because
    // `quick_review_open` happens to be `true` while no plan is loaded,
    // since that combination shows nothing in the advanced branch either.
    if action.is_none() && !(ui_state.quick_review_open && view.rename_plan.is_some()) {
        if let Some(result) = &view.rename_apply.rollback_result {
            widgets::banner(
                ui,
                result.label,
                &result.detail,
                match result.label {
                    "Fully rolled back" => widgets::StatusTone::Success,
                    _ => widgets::StatusTone::Warning,
                },
            );
        }
        if let Some(error) = &view.rename_apply.rollback_error {
            widgets::banner(
                ui,
                "Rollback could not run",
                error,
                widgets::StatusTone::Blocked,
            );
        }
    }
    if action.is_none()
        && !ui_state.quick_review_open
        && ui.button("Open advanced Identify & Rename").clicked()
    {
        action = Some(DatSourcesPageAction::OpenAdvancedIdentifyRename);
    }
    if matches!(action, Some(DatSourcesPageAction::AuditAllEnabled { .. })) {
        ui_state.open_combined_audit_picker = false;
    }
    action
}

fn show_managed_dat_sources_section(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::section_header(
        ui,
        "Managed DAT Sources",
        Some(
            "Managed MAME, Redump, and FBNeo sources. Checks and imports happen only after you click an action.",
        ),
    );
    let managed_count = view.managed_rows.len()
        + view.redump_bios_rows.len()
        + view.redump_game_rows.len()
        + view.fbneo_rows.len();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("{managed_count} source(s)")).strong());
        if ui.button("Expand all").clicked() {
            ui_state.managed_sources_expanded = Some(true);
        }
        if ui.button("Collapse all").clicked() {
            ui_state.managed_sources_expanded = Some(false);
        }
    });

    if let Some(error) = &view.managed_load_error {
        widgets::banner(
            ui,
            "Managed source configuration not read",
            error,
            widgets::StatusTone::Blocked,
        );
        ui.add_space(6.0);
    }
    if let Some(error) = &view.managed_action_error {
        widgets::banner(
            ui,
            "Managed source action could not be completed",
            error,
            widgets::StatusTone::Blocked,
        );
        ui.add_space(6.0);
    }

    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Add MAME software list").strong());
        ui.label(
            egui::RichText::new(
                "Enter the authoritative MAME software-list name. EmuWiz uses its fixed built-in MAME contract; URLs and providers are not configurable here.",
            )
            .color(theme::muted(ui))
            .small(),
        );
        ui.horizontal(|ui| {
            ui.label("Software-list name:");
            ui.text_edit_singleline(&mut ui_state.managed_mame_name);
            let enabled = !view.background_busy
                && view.managed_load_error.is_none()
                && !ui_state.managed_mame_name.trim().is_empty();
            if widgets::action_button(
                ui,
                "Add managed source",
                widgets::ActionStyle::Primary,
                enabled,
            )
            .clicked()
            {
                action = Some(DatSourcesPageAction::AddManagedMameSoftwareList {
                    authoritative_name: ui_state.managed_mame_name.trim().to_string(),
                });
                ui_state.managed_mame_name.clear();
            }
        });
    });
    ui.add_space(8.0);

    widgets::section_header(
        ui,
        "FBNeo DAT",
        Some(
            "Import an explicit local FBNeo DAT. EmuWiz does not download or poll an FBNeo provider.",
        ),
    );
    for row in &view.fbneo_rows {
        let default_open = managed_count < 10 || row.configured;
        egui::CollapsingHeader::new(managed_row_title(row))
            .id_salt(("managed-dat-source", row.source_id.clone()))
            .default_open(default_open)
            .open(ui_state.managed_sources_expanded)
            .show(ui, |ui| {
                if action.is_none()
                    && let Some(row_action) = show_managed_dat_source_row(ui, row, view, ui_state)
                {
                    action = Some(row_action);
                }
            });
        ui.add_space(8.0);
    }

    for row in &view.managed_rows {
        let default_open = managed_count < 10 || row.configured;
        egui::CollapsingHeader::new(managed_row_title(row))
            .id_salt(("managed-dat-source", row.source_id.clone()))
            .default_open(default_open)
            .open(ui_state.managed_sources_expanded)
            .show(ui, |ui| {
                if action.is_none()
                    && let Some(row_action) = show_managed_dat_source_row(ui, row, view, ui_state)
                {
                    action = Some(row_action);
                }
            });
        ui.add_space(8.0);
    }
    ui.add_space(4.0);
    widgets::section_header(
        ui,
        "Redump BIOS DATs",
        Some("Fixed Redump firmware metadata sources. No URLs or provider settings are exposed."),
    );
    for row in &view.redump_bios_rows {
        let default_open = managed_count < 10 || row.configured;
        egui::CollapsingHeader::new(managed_row_title(row))
            .id_salt(("managed-dat-source", row.source_id.clone()))
            .default_open(default_open)
            .open(ui_state.managed_sources_expanded)
            .show(ui, |ui| {
                if action.is_none()
                    && let Some(row_action) = show_managed_dat_source_row(ui, row, view, ui_state)
                {
                    action = Some(row_action);
                }
            });
        ui.add_space(8.0);
    }
    widgets::section_header(
        ui,
        "Redump Game/Disc DATs",
        Some("Redump authority mappings are shown separately from verified remote acquisition."),
    );
    for row in &view.redump_game_rows {
        let default_open = managed_count < 10 || row.configured;
        egui::CollapsingHeader::new(managed_row_title(row))
            .id_salt(("managed-dat-source", row.source_id.clone()))
            .default_open(default_open)
            .open(ui_state.managed_sources_expanded)
            .show(ui, |ui| {
                if action.is_none()
                    && let Some(row_action) = show_managed_dat_source_row(ui, row, view, ui_state)
                {
                    action = Some(row_action);
                }
            });
        ui.add_space(8.0);
    }
    action
}

fn show_managed_dat_source_row(
    ui: &mut egui::Ui,
    row: &ManagedDatSourceRowView,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let busy = view.background_busy;
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&row.source_label).strong());
            let (label, tone) = managed_dat_status_presentation(&row.status);
            widgets::status_badge(ui, label, tone);
            if row.busy {
                crate::gui_v2::busy_symbol::show(ui);
            }
        });
        ui.label(match row.provider {
            ManagedDatProvider::MameSoftwareList => format!(
                "{} (MAME calls it {})",
                managed_provider_label(row.provider),
                row.authoritative_name
            ),
            provider => managed_provider_label(provider).to_owned(),
        });
        ui.label(
            egui::RichText::new(if row.configured {
                format!(
                    "Configured · {} updates",
                    managed_update_policy_label(row.update_policy)
                )
            } else {
                "Not configured".to_string()
            })
            .color(theme::muted(ui))
            .small(),
        );
        let remote_acquisition = row.provider != ManagedDatProvider::RedumpGames
            || redump_game_from_source_key(&row.source_id.source_key).is_some_and(|system| {
                archivefs_core::dat::updates::redump_games_automatic_download_permitted(system)
            });
        if row.provider == ManagedDatProvider::RedumpGames && !remote_acquisition {
            ui.label(
                egui::RichText::new(
                    "Redump does not allow automatic downloads: download its list in your browser, then Import it.",
                )
                .color(theme::muted(ui))
                .small(),
            );
        }
        if !row.configured {
            ui.horizontal(|ui| {
                if remote_acquisition {
                    let add_label =
                        format!("Enable {}", managed_provider_short_label(row.provider));
                    if widgets::action_button(ui, &add_label, widgets::ActionStyle::Primary, !busy)
                        .clicked()
                        && action.is_none()
                    {
                        action = managed_add_action(row);
                    }
                } else {
                    ui.label(
                        egui::RichText::new("Use local DAT import when available")
                            .color(theme::muted(ui))
                            .small(),
                    );
                }
                if remote_acquisition {
                    let _ =
                        widgets::action_button(ui, "Check", widgets::ActionStyle::Secondary, false);
                    let _ =
                        widgets::action_button(ui, "Update", widgets::ActionStyle::Primary, false);
                }
            });
            return;
        }
        ui.label(
            egui::RichText::new(if row.installed {
                "Installed"
            } else {
                "Not installed"
            })
            .color(theme::muted(ui)),
        );
        if let Some(revision) = &row.current_revision {
            ui.label(
                egui::RichText::new(format!("Current revision: {revision}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        if let Some(last_checked) = &row.last_checked {
            ui.label(
                egui::RichText::new(format!("Last checked: {last_checked}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        } else {
            ui.label(
                egui::RichText::new("Last checked: Never")
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        if row.rollback_available {
            ui.label(egui::RichText::new("Revision history").strong());
            let previous_revision = row
                .previous_revision
                .as_deref()
                .unwrap_or("unknown revision");
            let previous_retrieved = row
                .previous_retrieved
                .as_deref()
                .unwrap_or("acquisition time not recorded");
            ui.label(
                egui::RichText::new(format!(
                    "Previous revision available: {previous_revision} ({previous_retrieved})"
                ))
                .color(theme::muted(ui))
                .small(),
            );
        } else {
            ui.label(egui::RichText::new("Revision history").strong());
            ui.label(
                egui::RichText::new("No previous local revision available")
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        match &row.status {
            ManagedDatStatusView::UpdateAvailable { upstream_revision } => {
                ui.label(
                    egui::RichText::new(format!("Available revision: {upstream_revision}"))
                        .color(theme::muted(ui))
                        .small(),
                );
            }
            ManagedDatStatusView::RateLimited {
                retry_after_seconds: Some(seconds),
            } => {
                ui.label(
                    egui::RichText::new(format!("Retry after: {seconds}s"))
                        .color(theme::muted(ui))
                        .small(),
                );
            }
            ManagedDatStatusView::Failed { detail } => {
                ui.label(
                    egui::RichText::new(detail)
                        .color(widgets::StatusTone::Blocked.color(ui))
                        .small(),
                );
            }
            _ => {}
        }

        if remote_acquisition
            && ManagedDatUpdatePolicy::automatic_possible(row.provider)
            && row.update_policy != ManagedDatUpdatePolicy::Disabled
        {
            let mut automatic = row.update_policy == ManagedDatUpdatePolicy::Automatic;
            if ui
                .add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut automatic, MANAGED_AUTOMATIC_TOGGLE),
                )
                .changed()
                && action.is_none()
            {
                action = Some(DatSourcesPageAction::SetManagedUpdatePolicy {
                    source_id: row.source_id.clone(),
                    policy: if automatic {
                        ManagedDatUpdatePolicy::Automatic
                    } else {
                        ManagedDatUpdatePolicy::Manual
                    },
                });
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if widgets::action_button(
                ui,
                "Check",
                widgets::ActionStyle::Secondary,
                !busy && row.configured && remote_acquisition,
            )
            .clicked()
                && action.is_none()
            {
                action = Some(managed_dat_action(
                    row.source_id.clone(),
                    ManagedDatOperation::Check,
                ));
            }
            if widgets::action_button(
                ui,
                "Update",
                widgets::ActionStyle::Primary,
                !busy && row.configured && row.update_enabled && remote_acquisition,
            )
            .clicked()
                && action.is_none()
            {
                action = Some(managed_dat_action(
                    row.source_id.clone(),
                    ManagedDatOperation::Update,
                ));
            }
            if row.configured
                && widgets::action_button(
                    ui,
                    "Roll back to previous",
                    widgets::ActionStyle::Secondary,
                    !busy && row.rollback_available,
                )
                .clicked()
            {
                ui_state.confirm_rollback_managed = Some(row.source_id.clone());
            }
            if row.configured
                && widgets::action_button(ui, "Remove", widgets::ActionStyle::Quiet, !busy)
                    .clicked()
            {
                ui_state.confirm_remove_managed = Some(row.source_id.clone());
            }
            let technical_open = ui_state.open_managed_technical.as_ref() == Some(&row.source_id);
            if widgets::action_button(
                ui,
                if technical_open {
                    "Hide details"
                } else {
                    "Technical details"
                },
                widgets::ActionStyle::Quiet,
                true,
            )
            .clicked()
            {
                ui_state.open_managed_technical = if technical_open {
                    None
                } else {
                    Some(row.source_id.clone())
                };
            }
        });

        if ui_state.confirm_remove_managed.as_ref() == Some(&row.source_id) {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Remove this managed source configuration?",
                "This removes only the configured source. Existing managed snapshots are retained and no game files are touched.",
                widgets::StatusTone::Warning,
            );
            ui.horizontal(|ui| {
                if widgets::action_button(
                    ui,
                    "Remove configuration",
                    widgets::ActionStyle::Primary,
                    !busy,
                )
                .clicked()
                    && action.is_none()
                {
                    action = managed_remove_action(row);
                    ui_state.confirm_remove_managed = None;
                }
                if widgets::action_button(ui, "Keep it", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    ui_state.confirm_remove_managed = None;
                }
            });
        }

        if ui_state.confirm_rollback_managed.as_ref() == Some(&row.source_id) {
            ui.add_space(6.0);
            let previous_revision = row
                .previous_revision
                .as_deref()
                .unwrap_or("unknown revision");
            widgets::banner(
                ui,
                "Roll back to the previous local revision?",
                &format!(
                    "This switches the active DAT back to the previous locally retained \
                     revision ({previous_revision}). Nothing is downloaded. The revision \
                     currently active becomes the new previous, so rolling back again restores \
                     it."
                ),
                widgets::StatusTone::Warning,
            );
            ui.horizontal(|ui| {
                if widgets::action_button(
                    ui,
                    "Roll back",
                    widgets::ActionStyle::Primary,
                    !busy && row.rollback_available,
                )
                .clicked()
                    && action.is_none()
                {
                    action = Some(DatSourcesPageAction::RollbackManagedDat {
                        source_id: row.source_id.clone(),
                    });
                    ui_state.confirm_rollback_managed = None;
                }
                if widgets::action_button(ui, "Keep current", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    ui_state.confirm_rollback_managed = None;
                }
            });
        }

        if ui_state.open_managed_technical.as_ref() == Some(&row.source_id) {
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Technical details").strong());
            managed_dat_technical_line(ui, "SHA-256", row.technical.sha256.as_deref());
            managed_dat_technical_line(ui, "ETag", row.technical.etag.as_deref());
            managed_dat_technical_line(ui, "Last-Modified", row.technical.last_modified.as_deref());
            managed_dat_technical_line(ui, "Current object", row.technical.current_path.as_deref());
            managed_dat_technical_line(
                ui,
                "Previous snapshot (not active)",
                row.technical.previous_snapshot.as_deref(),
            );
            managed_dat_technical_line(
                ui,
                "Previous object (not active)",
                row.technical.previous_path.as_deref(),
            );
        }
    });
    action
}

fn managed_source_key(source_id: &ManagedDatSourceId) -> String {
    format!("{:?}:{}", source_id.provider, source_id.source_key)
}

/// The ordinary name of the system a MAME list is for. Where EmuWiz does not
/// know the system it says so, with MAME's own short name.
fn mame_list_system_name(list: &str) -> String {
    archivefs_core::dat::managed_sources::mame_list_shown_system(list).map_or_else(
        || format!("System not known to EmuWiz (\u{201c}{list}\u{201d})"),
        |system| archivefs_core::platform::display_name_for(system).to_owned(),
    )
}

/// "Nintendo Game Boy Color · MAME software list": the system first.
fn managed_row_title(row: &ManagedDatSourceRowView) -> String {
    let provider = managed_provider_label(row.provider);
    if row.provider == ManagedDatProvider::Fbneo {
        row.source_label.clone()
    } else {
        format!("{} · {provider}", row.source_label)
    }
}

fn managed_provider_label(provider: ManagedDatProvider) -> &'static str {
    match provider {
        ManagedDatProvider::MameSoftwareList => "MAME software list",
        ManagedDatProvider::RedumpBios => "Redump BIOS DAT",
        ManagedDatProvider::RedumpGames => "Redump game/disc DAT",
        ManagedDatProvider::Fbneo => "FBNeo DAT",
    }
}

fn managed_provider_short_label(provider: ManagedDatProvider) -> &'static str {
    match provider {
        ManagedDatProvider::MameSoftwareList => "MAME source",
        ManagedDatProvider::RedumpBios => "BIOS source",
        ManagedDatProvider::RedumpGames => "game/disc source",
        ManagedDatProvider::Fbneo => "FBNeo source",
    }
}

/// The switch on each configured source EmuWiz can fetch. Check and Update
/// stay available either way.
const MANAGED_AUTOMATIC_TOGGLE: &str = "Update automatically (checked about once a week)";

fn managed_update_policy_label(policy: ManagedDatUpdatePolicy) -> &'static str {
    match policy {
        ManagedDatUpdatePolicy::Disabled => "disabled",
        ManagedDatUpdatePolicy::Manual => "manual",
        ManagedDatUpdatePolicy::Automatic => "automatic",
    }
}

fn managed_add_action(row: &ManagedDatSourceRowView) -> Option<DatSourcesPageAction> {
    match row.provider {
        ManagedDatProvider::MameSoftwareList => None,
        ManagedDatProvider::Fbneo => Some(DatSourcesPageAction::AddManagedFbneo),
        ManagedDatProvider::RedumpBios => redump_bios_from_source_key(&row.source_id.source_key)
            .map(|system| DatSourcesPageAction::AddManagedRedumpBios { system }),
        ManagedDatProvider::RedumpGames => redump_game_from_source_key(&row.source_id.source_key)
            .map(|system| DatSourcesPageAction::AddManagedRedumpGames { system }),
    }
}

fn managed_remove_action(row: &ManagedDatSourceRowView) -> Option<DatSourcesPageAction> {
    match row.provider {
        ManagedDatProvider::MameSoftwareList => {
            Some(DatSourcesPageAction::RemoveManagedMameSoftwareList {
                authoritative_name: row.authoritative_name.clone(),
            })
        }
        ManagedDatProvider::RedumpBios => redump_bios_from_source_key(&row.source_id.source_key)
            .map(|system| DatSourcesPageAction::RemoveManagedRedumpBios { system }),
        ManagedDatProvider::RedumpGames => redump_game_from_source_key(&row.source_id.source_key)
            .map(|system| DatSourcesPageAction::RemoveManagedRedumpGames { system }),
        ManagedDatProvider::Fbneo => Some(DatSourcesPageAction::RemoveManagedFbneo),
    }
}

fn redump_bios_from_source_key(key: &str) -> Option<RedumpBiosSystem> {
    match key {
        "playstation" => Some(RedumpBiosSystem::PlayStation),
        "playstation2" => Some(RedumpBiosSystem::PlayStation2),
        "xbox" => Some(RedumpBiosSystem::Xbox),
        _ => None,
    }
}

fn redump_game_from_source_key(key: &str) -> Option<RedumpGameSystem> {
    RedumpGameSystem::all()
        .iter()
        .copied()
        .find(|system| system.source_key() == key)
}

fn redump_bios_label(system: RedumpBiosSystem) -> &'static str {
    match system {
        RedumpBiosSystem::PlayStation => "PlayStation",
        RedumpBiosSystem::PlayStation2 => "PlayStation 2",
        RedumpBiosSystem::Xbox => "Xbox",
    }
}

fn redump_game_label(system: RedumpGameSystem) -> &'static str {
    match system {
        RedumpGameSystem::PlayStation => "PlayStation",
        RedumpGameSystem::PlayStation2 => "PlayStation 2",
        RedumpGameSystem::PlayStation3 => "PlayStation 3",
        RedumpGameSystem::PlayStation4 => "PlayStation 4",
        RedumpGameSystem::Psp => "PlayStation Portable",
        RedumpGameSystem::Saturn => "Sega Saturn",
        RedumpGameSystem::Dreamcast => "Dreamcast",
        RedumpGameSystem::SegaCd => "Sega CD / Mega CD",
        RedumpGameSystem::GameCube => "GameCube",
        RedumpGameSystem::Wii => "Wii",
        RedumpGameSystem::WiiU => "Wii U",
        RedumpGameSystem::Xbox => "Xbox",
        RedumpGameSystem::Xbox360 => "Xbox 360",
        RedumpGameSystem::ThreeDo => "3DO",
        RedumpGameSystem::Pcfx => "PC-FX",
        RedumpGameSystem::PcEngineCd => "PC Engine CD / TurboGrafx-CD",
        RedumpGameSystem::NeoGeoCd => "Neo Geo CD",
    }
}

fn tosec_pack_view(pack: &PersistedTosecPack) -> TosecPackView {
    let mut groups: BTreeMap<TosecSelectionKey, (usize, usize, BTreeSet<String>)> = BTreeMap::new();
    let mut deferred_count = 0;
    for dat in &pack.dats {
        let key = dat.selection_key();
        let deferred = tosec_dat_is_deferred(dat);
        if deferred {
            deferred_count += 1;
        }
        let entry = groups.entry(key).or_default();
        entry.0 += 1;
        entry.1 += usize::from(deferred);
        entry.2.insert(dat.raw_category_label.clone());
    }
    // Groups with something on, and in those the catalogues that are off.
    let on: BTreeSet<TosecSelectionKey> = pack
        .selected_dats()
        .map(TosecPackDat::selection_key)
        .collect();
    let mut left_off: BTreeMap<TosecSelectionKey, Vec<String>> = BTreeMap::new();
    for dat in pack.dats.iter().filter(|dat| !pack.is_ticked(dat)) {
        let key = dat.selection_key();
        if on.contains(&key) {
            left_off
                .entry(key)
                .or_default()
                .push(dat.raw_catalogue_name.clone());
        }
    }
    TosecPackView {
        pack_id: pack.pack_id.clone(),
        root_path: pack.root_path.clone(),
        availability: pack.availability(),
        imported_at: format_unix_timestamp(pack.imported_unix_seconds),
        dat_count: pack.dats.len(),
        selected_dat_count: pack.selected_dats().count(),
        news: pack.news.clone(),
        gone: pack.waiting_ticks(),
        groups: Arc::new(
            groups
                .into_iter()
                .map(
                    |(key, (dat_count, deferred_count, raw_categories))| TosecSelectionGroupView {
                        selected: on.contains(&key) && !left_off.contains_key(&key),
                        left_off: left_off.remove(&key).unwrap_or_default(),
                        key,
                        dat_count,
                        deferred_count,
                        raw_categories: raw_categories.into_iter().collect(),
                    },
                )
                .collect(),
        ),
        deferred_count,
    }
}

fn tosec_dat_is_deferred(dat: &TosecPackDat) -> bool {
    let upper = dat.raw_catalogue_name.to_ascii_uppercase();
    upper.starts_with("TOSEC-ISO") || upper.starts_with("TOSEC-PIX")
}

/// Rows drawn per page. This bounds rendering only; paging and bulk actions
/// reach every matching group.
const MAX_TOSEC_GROUPS_RENDERED: usize = 200;
/// Partly-on groups explained above the list; each also keeps its own row.
const MAX_MIXED_GROUPS_SHOWN: usize = 10;

/// The one group filter: shared by the list and by bulk selection so "matching"
/// means the same thing in both.
fn tosec_group_label_matches(label: &str, normalized_filter: &str) -> bool {
    normalized_filter.is_empty() || label.to_ascii_lowercase().contains(normalized_filter)
}

/// A bulk Enable/Disable waiting for the person's confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TosecBulkConfirm {
    pub(crate) pack_id: String,
    pub(crate) filter: String,
    pub(crate) enabled: bool,
    pub(crate) groups: usize,
}

/// Bulk confirmation is skipped for a handful of groups.
const TOSEC_BULK_CONFIRM_MIN: usize = 5;

fn show_tosec_release_packs_section(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::section_header(
        ui,
        "TOSEC Release Packs",
        Some(
            "Read-only inventories of extracted TOSEC packs. Enable only the System / Category / Media groups you want, then apply them to Local DAT Sources.",
        ),
    );
    if let Some(error) = &view.tosec_load_error {
        widgets::banner(
            ui,
            "TOSEC pack configuration not read",
            error,
            widgets::StatusTone::Blocked,
        );
    }
    // An import's reason is shown once, with its button, at the top.
    if let Some(error) = view.tosec_action_error.as_ref().filter(|error| {
        !view
            .unfinished_imports
            .iter()
            .any(|one| one.reason == **error)
    }) {
        widgets::banner(
            ui,
            "TOSEC release-pack action could not be completed",
            error,
            widgets::StatusTone::Blocked,
        );
    }
    if let Some(error) = &view.tosec_managed.error {
        widgets::banner(
            ui,
            "TOSEC managed snapshot unavailable",
            error,
            widgets::StatusTone::Blocked,
        );
    }
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Managed TOSEC snapshot").strong());
        if let Some(hash) = &view.tosec_managed.active_sha256 {
            ui.label(format!(
                "Installed release: {} · {} DAT(s) · Status: update status unknown until a downloaded release is compared",
                view.tosec_managed
                    .active_release
                    .as_deref()
                    .unwrap_or("unversioned release"),
                view.tosec_managed.active_dat_count
            ));
            ui.label(
                egui::RichText::new(format!("Snapshot SHA-256: {hash}"))
                    .color(theme::muted(ui))
                    .small(),
            );
            if let Some(source) = &view.tosec_managed.active_source_path {
                ui.label(
                    egui::RichText::new(format!(
                        "Original source (provenance only): {}",
                        source.display()
                    ))
                    .color(theme::muted(ui))
                    .small(),
                );
            }
        } else {
            ui.label(if view.tosec_managed.being_read {
                "The pack in use is being read\u{2026}"
            } else {
                "No active managed TOSEC snapshot."
            });
        }
        if let Some(preview) = &view.tosec_managed.staged_preview {
            ui.separator();
            let (comparison, tone) = match preview.revision_comparison {
                TosecRevisionComparison::NoActiveRelease => (
                    "Ready to activate: first installed release",
                    widgets::StatusTone::Pending,
                ),
                TosecRevisionComparison::Newer => (
                    "A newer release is ready to use",
                    widgets::StatusTone::Success,
                ),
                TosecRevisionComparison::Same => {
                    ("Same release as installed", widgets::StatusTone::Pending)
                }
                TosecRevisionComparison::Older => (
                    "Older release: activation blocked",
                    widgets::StatusTone::Warning,
                ),
                TosecRevisionComparison::Unknown => (
                    "Revision unknown: review before activation",
                    widgets::StatusTone::Warning,
                ),
            };
            widgets::status_badge(ui, comparison, tone);
            if !preview.unusable.is_empty() {
                ui.label(&preview.unusable);
            }
            if let Some(chosen) = show_recognised_by_release(ui, preview, view.background_busy) {
                action = Some(chosen);
            }
            ui.label(format!(
                "Ready to use: {} · {} catalogue(s) · {} selected group(s) · {} bytes",
                preview
                    .release_version
                    .as_deref()
                    .unwrap_or(&preview.release_identifier),
                preview.dat_count,
                preview.selected_group_count,
                preview.total_snapshot_bytes
            ));
            ui.label(if preview.differs_from_active {
                "This differs from the release in use. Starting to use it is your choice."
            } else {
                "This is the same as the release in use."
            });
            let activation_allowed = !matches!(
                preview.revision_comparison,
                TosecRevisionComparison::Older | TosecRevisionComparison::Same
            );
            if widgets::action_button(
                ui,
                "Start using this release",
                widgets::ActionStyle::Primary,
                !view.background_busy && activation_allowed,
            )
            .clicked()
                && action.is_none()
            {
                action = Some(DatSourcesPageAction::ActivateTosecSnapshot {
                    pack_id: preview.release_identifier.clone(),
                });
            }
        }
        if !view.tosec_managed.history_sha256.is_empty() {
            ui.separator();
            ui.label(format!(
                "{} previous immutable snapshot(s) retained for rollback.",
                view.tosec_managed.history_sha256.len()
            ));
            for hash in &view.tosec_managed.history_sha256 {
                if widgets::action_button(
                    ui,
                    format!("Rollback to {hash}"),
                    widgets::ActionStyle::Quiet,
                    !view.background_busy,
                )
                .clicked()
                    && action.is_none()
                {
                    action =
                        Some(DatSourcesPageAction::RollbackTosecSnapshot { hash: hash.clone() });
                }
            }
        }
    });
    if let Some(last) = &view.tosec_last_apply {
        widgets::banner(
            ui,
            "TOSEC selection applied",
            &format!(
                "{}: {} registered, {} already registered, {} deferred, {} conflicts, {} failed, {} removed after deselection.",
                last.pack_id,
                last.registered,
                last.already_registered,
                last.deferred,
                last.conflicts,
                last.failed,
                last.removed
            ),
            if last.failed == 0 && last.conflicts == 0 {
                widgets::StatusTone::Success
            } else {
                widgets::StatusTone::Warning
            },
        );
    }
    for pack in &view.tosec_packs {
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&pack.pack_id).strong());
                let (status, tone) = match pack.availability {
                    PackAvailability::Available => ("Available", widgets::StatusTone::Success),
                    PackAvailability::Missing => ("Pack missing", widgets::StatusTone::Blocked),
                };
                widgets::status_badge(ui, status, tone);
            });
            ui.label(
                egui::RichText::new(pack.root_path.display().to_string())
                    .color(theme::muted(ui))
                    .small(),
            );
            ui.label(
                egui::RichText::new(format!("Imported {}", pack.imported_at))
                    .color(theme::muted(ui))
                    .small(),
            );
            if !pack.news.is_empty() {
                ui.strong("Since your last choices");
                for line in &pack.news {
                    ui.label(format!("{line}."));
                }
            }
            if pack.deferred_count > 0 {
                ui.label(egui::RichText::new(format!("{} TOSEC-ISO / TOSEC-PIX catalogue(s) are visible but deferred and will not be registered.", pack.deferred_count)).color(widgets::StatusTone::Warning.color(ui)).small());
            }
            let filter = ui_state
                .tosec_group_filter
                .entry(pack.pack_id.clone())
                .or_default();
            ui.horizontal(|ui| {
                ui.label("Filter groups:");
                ui.text_edit_singleline(filter);
                let mut show_raw = ui_state.show_tosec_raw.contains(&pack.pack_id);
                if ui
                    .checkbox(&mut show_raw, "Show raw TOSEC details")
                    .changed()
                {
                    if show_raw {
                        ui_state.show_tosec_raw.remove(&pack.pack_id);
                    } else {
                        ui_state.show_tosec_raw.insert(pack.pack_id.clone());
                    }
                }
            });
            let filter_text = filter.trim().to_string();
            let normalized_filter = filter_text.to_ascii_lowercase();
            let matching: Vec<_> = pack
                .groups
                .iter()
                .filter(|group| tosec_group_label_matches(&group.key.label(), &normalized_filter))
                .collect();
            let can_edit =
                !view.background_busy && pack.availability == PackAvailability::Available;
            let enable_count = matching
                .iter()
                .filter(|group| !group.selected && group.deferred_count == 0)
                .count();
            let disable_count = matching
                .iter()
                .filter(|group| group.selected || !group.left_off.is_empty())
                .count()
                + pack
                    .gone
                    .iter()
                    .filter(|name| tosec_group_label_matches(name, &normalized_filter))
                    .count();
            let gone = archivefs_core::dat::tosec_release_pack::suggest::gone_text(&pack.gone);
            if !gone.is_empty() {
                ui.label(format!("{gone}."));
            }
            for group in matching
                .iter()
                .filter(|group| !group.left_off.is_empty())
                .take(MAX_MIXED_GROUPS_SHOWN)
            {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{}: {}.",
                        group.key.label(),
                        archivefs_core::dat::tosec_release_pack::suggest::mixed_text(
                            &group.left_off
                        )
                    ));
                    if widgets::action_button(
                        ui,
                        "Turn on the whole group",
                        widgets::ActionStyle::Secondary,
                        can_edit && group.deferred_count == 0,
                    )
                    .clicked()
                        && action.is_none()
                    {
                        action = Some(DatSourcesPageAction::SetTosecSelection {
                            pack_id: pack.pack_id.clone(),
                            key: group.key.clone(),
                            enabled: true,
                        });
                    }
                });
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(if pack.selected_dat_count == 0 {
                    format!(
                        "{} DATs found · 0 selected. Choose which groups you want to use.",
                        pack.dat_count
                    )
                } else {
                    format!(
                        "{} DATs found · {} selected",
                        pack.dat_count, pack.selected_dat_count
                    )
                })
                .strong(),
            );
            let scope = if normalized_filter.is_empty() {
                "all".to_string()
            } else {
                format!("{} matching", matching.len())
            };
            ui.horizontal_wrapped(|ui| {
                let enable_label = if normalized_filter.is_empty() {
                    format!("Enable all {enable_count}")
                } else {
                    format!("Enable all {enable_count} matching")
                };
                let disable_label = if normalized_filter.is_empty() {
                    format!("Disable all {disable_count}")
                } else {
                    format!("Disable all {disable_count} matching")
                };
                for (label, count, enabled) in [
                    (enable_label, enable_count, true),
                    (disable_label, disable_count, false),
                ] {
                    if widgets::action_button(
                        ui,
                        &label,
                        widgets::ActionStyle::Secondary,
                        can_edit && count > 0,
                    )
                    .clicked()
                        && action.is_none()
                    {
                        if count < TOSEC_BULK_CONFIRM_MIN {
                            action = Some(DatSourcesPageAction::SetTosecSelectionMatching {
                                pack_id: pack.pack_id.clone(),
                                filter: filter_text.clone(),
                                enabled,
                            });
                        } else {
                            ui_state.tosec_bulk_confirm = Some(TosecBulkConfirm {
                                pack_id: pack.pack_id.clone(),
                                filter: filter_text.clone(),
                                enabled,
                                groups: count,
                            });
                        }
                    }
                }
            });
            ui.label(
                egui::RichText::new(format!(
                    "Bulk buttons act on {scope} groups, including ones not drawn on this page. They change only EmuWiz's DAT selection."
                ))
                .color(theme::muted(ui))
                .small(),
            );
            let pending_confirm = ui_state
                .tosec_bulk_confirm
                .clone()
                .filter(|confirm| confirm.pack_id == pack.pack_id);
            if let Some(confirm) = pending_confirm {
                widgets::card(ui, |ui| {
                    let verb = if confirm.enabled { "Enable" } else { "Disable" };
                    ui.strong(format!(
                        "{verb} {} matching TOSEC group{}?",
                        confirm.groups,
                        if confirm.groups == 1 { "" } else { "s" }
                    ));
                    ui.label("This changes only EmuWiz's DAT selection. No game files will be modified, and nothing is added until you press Add selected catalogues.");
                    ui.horizontal(|ui| {
                        if widgets::action_button(
                            ui,
                            &format!("{verb} {} groups", confirm.groups),
                            widgets::ActionStyle::Primary,
                            can_edit,
                        )
                        .clicked()
                            && action.is_none()
                        {
                            action = Some(DatSourcesPageAction::SetTosecSelectionMatching {
                                pack_id: confirm.pack_id.clone(),
                                filter: confirm.filter.clone(),
                                enabled: confirm.enabled,
                            });
                            ui_state.tosec_bulk_confirm = None;
                        }
                        if ui.button("Cancel").clicked() {
                            ui_state.tosec_bulk_confirm = None;
                        }
                    });
                });
            }
            // Paging bounds rendering only; every matching group stays reachable.
            let pages = matching.len().div_ceil(MAX_TOSEC_GROUPS_RENDERED).max(1);
            let page_slot = ui_state
                .tosec_group_page
                .entry(pack.pack_id.clone())
                .or_default();
            *page_slot = (*page_slot).min(pages - 1);
            let page = *page_slot;
            let start = page * MAX_TOSEC_GROUPS_RENDERED;
            let end = (start + MAX_TOSEC_GROUPS_RENDERED).min(matching.len());
            for group in matching.iter().skip(start).take(MAX_TOSEC_GROUPS_RENDERED) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} · {} DAT(s)",
                        group.key.label(),
                        group.dat_count
                    ));
                    if group.deferred_count > 0 {
                        ui.label(
                            egui::RichText::new("deferred")
                                .color(widgets::StatusTone::Warning.color(ui))
                                .small(),
                        );
                    }
                    let button = if group.selected { "Disable" } else { "Enable" };
                    let toggle_enabled = can_edit && (group.deferred_count == 0 || group.selected);
                    if group.deferred_count > 0 && !group.selected {
                        ui.label(
                            egui::RichText::new("Deferred by current TOSEC support")
                                .color(theme::muted(ui))
                                .small(),
                        );
                    } else if widgets::action_button(
                        ui,
                        button,
                        widgets::ActionStyle::Secondary,
                        toggle_enabled,
                    )
                    .clicked()
                        && action.is_none()
                    {
                        action = Some(DatSourcesPageAction::SetTosecSelection {
                            pack_id: pack.pack_id.clone(),
                            key: group.key.clone(),
                            enabled: !group.selected,
                        });
                    }
                });
                if ui_state.show_tosec_raw.contains(&pack.pack_id) {
                    ui.label(
                        egui::RichText::new(format!(
                            "Raw category: {}",
                            group.raw_categories.join("; ")
                        ))
                        .color(theme::muted(ui))
                        .small(),
                    );
                }
            }
            if matching.len() > MAX_TOSEC_GROUPS_RENDERED {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "Showing {}–{end} of {} matching groups",
                            start + 1,
                            matching.len()
                        ))
                        .color(theme::muted(ui))
                        .small(),
                    );
                    if ui
                        .add_enabled(page > 0, egui::Button::new("Previous 200"))
                        .clicked()
                    {
                        ui_state
                            .tosec_group_page
                            .insert(pack.pack_id.clone(), page - 1);
                    }
                    if ui
                        .add_enabled(page + 1 < pages, egui::Button::new("Show next 200"))
                        .clicked()
                    {
                        ui_state
                            .tosec_group_page
                            .insert(pack.pack_id.clone(), page + 1);
                    }
                });
            }
            ui.add_space(4.0);
            if view.tosec_managed.active_dat_count > 0 {
                ui.label(
                    egui::RichText::new(format!(
                        "{} DATs ready for verification",
                        view.tosec_managed.active_dat_count
                    ))
                    .color(widgets::StatusTone::Success.color(ui))
                    .small(),
                );
            }
            if pack.selected_dat_count == 0 {
                ui.label(
                    egui::RichText::new("Tick at least one group of catalogues first.")
                        .color(theme::muted(ui))
                        .small(),
                );
            }
            ui.horizontal(|ui| {
                if widgets::action_button(
                    ui,
                    if pack.selected_dat_count == 0 {
                        "Add selected catalogues".to_string()
                    } else {
                        format!("Add {} selected catalogues", pack.selected_dat_count)
                    }
                    .as_str(),
                    widgets::ActionStyle::Primary,
                    !view.background_busy
                        && pack.availability == PackAvailability::Available
                        && pack.selected_dat_count > 0,
                )
                .clicked()
                    && action.is_none()
                {
                    action = Some(DatSourcesPageAction::ApplyTosecSelection {
                        pack_id: pack.pack_id.clone(),
                    });
                }
                if widgets::action_button(
                    ui,
                    "Remove pack configuration",
                    widgets::ActionStyle::Quiet,
                    !view.background_busy,
                )
                .clicked()
                    && action.is_none()
                {
                    action = Some(DatSourcesPageAction::RemoveTosecReleasePack {
                        pack_id: pack.pack_id.clone(),
                    });
                }
            });
        });
    }
    if view.tosec_packs.is_empty() {
        widgets::empty_state(
            ui,
            "No TOSEC release packs configured",
            "Choose an extracted local pack to inventory it. Nothing is registered until you explicitly enable groups and apply them.",
            None,
        );
    }
    action
}

fn managed_dat_technical_line(ui: &mut egui::Ui, label: &str, value: Option<&str>) {
    ui.label(
        egui::RichText::new(format!("{label}: {}", value.unwrap_or("Not recorded")))
            .color(theme::muted(ui))
            .small(),
    );
}

fn managed_dat_status_presentation(status: &ManagedDatStatusView) -> (&str, widgets::StatusTone) {
    match status {
        ManagedDatStatusView::NotInstalled => ("Not installed", widgets::StatusTone::Pending),
        ManagedDatStatusView::Idle => ("Ready", widgets::StatusTone::Info),
        ManagedDatStatusView::Checking => ("Checking…", widgets::StatusTone::Pending),
        ManagedDatStatusView::UpdateAvailable { .. } => {
            ("Update available", widgets::StatusTone::Warning)
        }
        ManagedDatStatusView::UpToDate => ("Up to date", widgets::StatusTone::Success),
        ManagedDatStatusView::Updating => ("Updating…", widgets::StatusTone::Pending),
        ManagedDatStatusView::Updated => ("Updated successfully", widgets::StatusTone::Success),
        ManagedDatStatusView::RolledBack => (
            "Rolled back to previous revision",
            widgets::StatusTone::Success,
        ),
        ManagedDatStatusView::Offline => (
            "Offline — existing DAT remains available",
            widgets::StatusTone::Warning,
        ),
        ManagedDatStatusView::RateLimited { .. } => (
            "Rate limited — try again later",
            widgets::StatusTone::Warning,
        ),
        ManagedDatStatusView::Disabled => ("Manual updates disabled", widgets::StatusTone::Pending),
        ManagedDatStatusView::ManualOnly => (
            "Add manually: download it from the provider, then Import",
            widgets::StatusTone::Pending,
        ),
        ManagedDatStatusView::Failed { .. } => ("Update failed", widgets::StatusTone::Blocked),
    }
}

/// What became of the catalogue just imported: in use for its system, or the
/// question which system it is for, on the page where it was imported.
fn show_last_import(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let row = view
        .last_import
        .as_deref()
        .and_then(|id| view.rows.iter().find(|row| row.id == id))?;
    ui.add_space(6.0);
    ui.push_id("last_import", |ui| {
        if row.catalogue_use == CatalogueUse::InUse && !row.use_unsaved {
            ui.label(format!(
                "\u{201c}{}\u{201d} is now used for {}.",
                row.display_name,
                row.platform_display.as_deref().unwrap_or("its system"),
            ));
            return None;
        }
        ui.label(format!(
            "\u{201c}{}\u{201d} was imported.",
            row.display_name
        ));
        if let Some(Err(error)) = &view.platform_assignment {
            ui.colored_label(widgets::StatusTone::Warning.color(ui), error);
        }
        // Saved in the same press: nothing else is waiting for Save.
        show_platform_control(ui, row, ui_state)
            .map(|chosen| save_chosen_system_now(view, row, chosen))
    })
    .inner
}

/// A system chosen for a catalogue without one is saved in the same press,
/// unless other edits wait for Save.
fn save_chosen_system_now(
    view: &DatSourcesPageView,
    row: &DatSourceRowView,
    chosen: DatSourcesPageAction,
) -> DatSourcesPageAction {
    match chosen {
        DatSourcesPageAction::SetPlatform {
            id,
            platform: Some(platform),
        } if !view.dirty && row.platform_id.is_none() => {
            DatSourcesPageAction::AssignPlatformNow { id, platform }
        }
        other => other,
    }
}

/// Which catalogues the list shows after "Choose the system", what waits for
/// Save, and the way back to all of them.
fn show_needs_system_line(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let count = |listed: &dyn Fn(&DatSourceRowView) -> bool| {
        view.rows.iter().filter(|row| listed(row)).count()
    };
    let shown = count(&|row| ui_state.lists(row));
    let all = count(&|row| ui_state.needs_a_system(row));
    let folded = !suggested::folded(view, ui_state).is_empty();
    ui.horizontal_wrapped(|ui| {
        ui.strong(match all {
            _ if view.load_error.is_some() => {
                "Your catalogue list could not be read. Nothing was changed.".to_string()
            }
            0 if ui_state.needs_system.is_none() => {
                "EmuWiz is still counting which catalogues need a system.".to_string()
            }
            0 if ui_state
                .needs_system
                .as_ref()
                .is_some_and(BTreeMap::is_empty) =>
            {
                "No catalogue needs a system any more.".to_string()
            }
            // The rest were given one here; the count follows.
            0 => "No other catalogue needs a system.".to_string(),
            _ if shown < all => {
                format!("Showing {shown} of the {all} catalogues that need a system.")
            }
            1 => "Showing the 1 catalogue that needs a system.".to_string(),
            n if folded => format!("{n} catalogues need a system."),
            n => format!("Showing the {n} catalogues that need a system."),
        });
        if ui_state.counting_again && ui_state.needs_system.is_some() {
            ui.weak("Counting again\u{2026}");
        }
        if ui.button("Show all").clicked() {
            ui_state.local_source_query.clear();
            ui_state.local_source_status = LocalDatStatusFilter::All;
            ui_state.show_all_local_dat_sources = true;
        }
    });
    // Said at its row, when that is in the list.
    let at_its_row = view.rows.iter().any(|row| {
        ui_state.system_chosen_for.as_ref() == Some(&row.id)
            && (ui_state.lists(row) || ui_state.shows_choice(row))
    });
    if !at_its_row && let Some(again) = show_choice_answer(ui, view) {
        return Some(again);
    }
    if view.dirty {
        let changed = view.rows.iter().filter(|row| row.changed).count() + view.removals_wait;
        let mut waits = match changed {
            0 | 1 => "Another change waits for Save".to_string(),
            n => format!("{n} changes wait for Save"),
        };
        match view.removals_wait {
            0 => {}
            1 if changed == 1 => waits.push_str(", a removal"),
            n => waits.push_str(&format!(", {n} of them a removal")),
        }
        let save = ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{waits}. A system chosen here is saved together with that."
            ));
            ui.button("Save now").clicked()
        });
        if save.inner {
            return Some(DatSourcesPageAction::Save);
        }
        if let DatSaveState::Failed(error) = &view.save_state {
            ui.colored_label(widgets::StatusTone::Warning.color(ui), not_saved(error));
            if let Some(again) = show_read_again(ui, view, error) {
                return Some(again);
            }
        }
    }
    suggested::show(ui, view, ui_state)
}

/// Why a save was refused, as one sentence.
fn not_saved(error: &str) -> String {
    let why = error.strip_prefix("Not saving: ").unwrap_or(error);
    format!("Not saved: {}.", why.trim_end_matches('.'))
}

/// The way out when the list on disk is not the one this page read. Any other
/// refusal passes by itself or is not helped by reading: no button that would
/// throw the waiting changes away for nothing.
fn show_read_again(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    error: &str,
) -> Option<DatSourcesPageAction> {
    if !error.contains(&DatSourcesSaveError::ChangedElsewhere.to_string()) {
        return None;
    }
    let label = if view.dirty {
        "Read the list again, without these changes"
    } else {
        "Read the list again"
    };
    ui.horizontal_wrapped(|ui| {
        let again = ui.add_enabled(!view.background_busy, egui::Button::new(label));
        if view.background_busy {
            ui.weak("Possible when the work on the catalogues that runs now is done.");
        }
        again.clicked()
    })
    .inner
    .then_some(DatSourcesPageAction::ReloadSetup)
}

/// What became of the last choice or its Undo: refused, with a way on, or done.
fn show_choice_answer(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    match view.platform_assignment.as_ref()? {
        Ok(done) => {
            ui.label(done);
            None
        }
        Err(error) => {
            ui.colored_label(widgets::StatusTone::Warning.color(ui), error);
            show_read_again(ui, view, error)
        }
    }
}

/// In place of a row: which system was chosen for it, with Undo.
fn show_chosen_system(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    row: &DatSourceRowView,
) -> Option<DatSourcesPageAction> {
    if let Some(Err(_)) = &view.platform_assignment
        && let Some(again) = show_choice_answer(ui, view)
    {
        return Some(again);
    }
    let undo = ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "\u{201c}{}\u{201d}{} {} for {}.",
            row.display_name,
            row.told_apart
                .as_ref()
                .map(|apart| format!(" ({apart})"))
                .unwrap_or_default(),
            if row.use_unsaved {
                "is used after Save"
            } else {
                "is now used"
            },
            row.platform_display.as_deref().unwrap_or("its system"),
        ));
        ui.button("Undo").clicked()
    });
    undo.inner.then(|| {
        // No system: only this choice is taken back, saved at once if it was
        // saved. Other changes stay as they are.
        DatSourcesPageAction::AssignPlatformNow {
            id: row.id.clone(),
            platform: String::new(),
        }
    })
}

/// One button for each system the catalogue's header names.
fn show_named_systems(ui: &mut egui::Ui, id: &str, systems: &[String]) -> Option<String> {
    let mut chosen = None;
    ui.push_id(("named-systems", id), |ui| {
        ui.horizontal_wrapped(|ui| {
            for system in systems {
                let name = archivefs_core::platform::display_name_for(system);
                if ui.button(format!("Use it for {name}")).clicked() {
                    chosen = Some(system.clone());
                }
            }
        });
    });
    chosen
}

/// The catalogues whose own header does not name TOSEC, each of which the
/// person can leave out.
fn show_recognised_by_release(
    ui: &mut egui::Ui,
    preview: &TosecManagedPreviewView,
    busy: bool,
) -> Option<DatSourcesPageAction> {
    if preview.by_release.is_empty() {
        return None;
    }
    let mut action = None;
    ui.label(format!(
        "{} catalogue(s) were recognised by the release they came with: they don't say themselves that they are from TOSEC. If you don't trust one, leave it out.",
        preview.by_release.len()
    ));
    egui::CollapsingHeader::new("Recognised by the release they came with")
        .id_salt("tosec-recognised-by-release")
        .default_open(cfg!(test))
        .show(ui, |ui| {
            for path in &preview.by_release {
                ui.push_id(path, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Leave out"))
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::LeaveOutTosecCatalogue {
                                pack_id: preview.release_identifier.clone(),
                                relative_path: path.clone(),
                            });
                        }
                        ui.label(path.file_stem().unwrap_or_default().to_string_lossy());
                    });
                });
            }
        });
    action
}

/// The final tally banner for the last completed (or cancelled) "Validate
/// all" run. Shown until the next run replaces it or a Revert discards it.
fn show_validate_all_summary(ui: &mut egui::Ui, summary: &ValidateAllSummary) {
    let checked = summary.total.saturating_sub(summary.skipped);
    let tone = if summary.failed > 0 {
        widgets::StatusTone::Warning
    } else if summary.total == 0 {
        widgets::StatusTone::Info
    } else {
        widgets::StatusTone::Success
    };
    let title = if summary.total == 0 {
        "Validate all: nothing to validate".to_string()
    } else if summary.skipped > 0 {
        format!(
            "Validate all: stopped after {checked} of {} sources",
            summary.total
        )
    } else {
        format!("Validate all: {checked} source(s) checked")
    };
    let detail = if summary.total == 0 {
        "No DAT sources are configured.".to_string()
    } else {
        let mut detail = format!(
            "{} valid, {} changed, {} failed",
            summary.valid, summary.changed, summary.failed
        );
        if summary.skipped > 0 {
            detail.push_str(&format!(", {} skipped (cancelled)", summary.skipped));
        }
        detail
    };
    widgets::banner(ui, &title, &detail, tone);
}

fn show_running_job(ui: &mut egui::Ui, running: &RunningJobView) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            crate::gui_v2::busy_symbol::show(ui);
            ui.label(egui::RichText::new(running.heading()).strong());
            if running.cancellation_requested {
                // Cancel has been pressed; the button is gone and the wording
                // says so. The job stays busy until the worker confirms.
                widgets::status_badge(ui, "Stopping…", widgets::StatusTone::Warning);
            } else if running.cancellable
                && widgets::action_button(ui, "Cancel", widgets::ActionStyle::Secondary, true)
                    .clicked()
            {
                action = Some(DatSourcesPageAction::CancelJob);
            }
        });
        ui.label(egui::RichText::new(&running.detail).color(theme::muted(ui)));
        if let Some(platform) = &running.platform_display {
            // Shown only when the source's assigned platform is authoritative;
            // never guessed from the path.
            ui.label(
                egui::RichText::new(format!("Platform: {platform}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        if let Some(progress) = &running.progress {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(progress.line()).color(theme::muted(ui)));
            if let Some(path) = &progress.current_path {
                ui.label(
                    egui::RichText::new(format!("In: {path}"))
                        .color(theme::muted(ui))
                        .small(),
                );
            }
            // No ETA while stopping: the run is ending, so a remaining-time is
            // meaningless, and the frozen estimate must not keep being shown
            // next to "Stopping…".
            if !running.cancellation_requested
                && let Some(eta) = progress.eta_line()
            {
                ui.label(egui::RichText::new(eta).color(theme::muted(ui)).small());
            }
        }
    });
    ui.add_space(8.0);
    action
}

fn show_source_row(
    ui: &mut egui::Ui,
    row: &DatSourceRowView,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let busy_elsewhere = view.background_busy;

    widgets::card(ui, |ui| {
        // Keep the source identity and its state at the top of the card. The
        // path and parser details are useful, but they should not compete with
        // the answer to “what is this, and can I use it?”. Wrapping also keeps
        // the header usable at the narrowest supported desktop width.
        ui.horizontal_wrapped(|ui| {
            let mut enabled = row.enabled;
            if ui.checkbox(&mut enabled, "").changed() {
                action = Some(DatSourcesPageAction::SetEnabled {
                    id: row.id.clone(),
                    enabled,
                });
            }
            ui.label(egui::RichText::new(&row.display_name).strong());
            if !row.enabled {
                widgets::status_badge(ui, "Disabled", widgets::StatusTone::Pending);
            }
            widgets::status_badge(ui, health_label(row), row_health_tone(row));
            if row.changed {
                widgets::status_badge(ui, "Changed", widgets::StatusTone::Warning);
            }
        });

        if row.mame_replacement_available {
            ui.add_space(6.0);
            if row.current_file_missing_or_invalid {
                widgets::banner(
                    ui,
                    "Current file missing or invalid",
                    "Choose a local MAME DAT. EmuWiz checks it before changing this source.",
                    widgets::StatusTone::Warning,
                );
            }
            let clicked = widgets::action_button(
                ui,
                "Choose replacement DAT…",
                widgets::ActionStyle::Secondary,
                !busy_elsewhere,
            )
            .clicked();
            if action.is_none() {
                let picked = crate::ui::picker::Dialog::new()
                    .of(&row.id)
                    .set_title("Choose replacement MAME DAT")
                    .add_filter("MAME DAT", &["dat", "xml"])
                    .pick_file_if(ui.ctx(), clicked);
                action = stage_mame_replacement_pick(&row.id, picked);
            }
            if row.mame_replacement_checking {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking replacement DAT…");
                });
            }
            if let Some(candidate) = &row.mame_replacement_candidate {
                show_mame_replacement_candidate(ui, candidate, &mut action);
            }
        }

        widgets::technical_details(ui, ("local_dat_source", row.id.as_str()), |ui| {
            ui.label(egui::RichText::new(format!("Source ID: {}", row.id)).monospace());
            ui.label(egui::RichText::new(format!("Type: {}", row.kind_label)).small());
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Location: {}", row.path))
                        .color(theme::muted(ui))
                        .small()
                        .monospace(),
                )
                .wrap(),
            );
            let format_line = if row.formats.is_empty() {
                "Parser format: not checked yet".to_string()
            } else {
                format!("Parser format: {}", row.formats.join(", "))
            };
            ui.label(format_line);
        });

        if let Some(detail) = &row.health_detail {
            ui.label(detail);
        }
        if let Some(when) = &row.last_validated {
            ui.label(
                egui::RichText::new(if row.health_stale {
                    format!("Checked {when} — the file has changed since, so this is out of date.")
                } else {
                    format!("Checked {when}")
                })
                .color(if row.health_stale {
                    widgets::StatusTone::Warning.color(ui)
                } else {
                    theme::muted(ui)
                })
                .small(),
            );
        }

        // An incomplete catalogue load is a distinct, prominent result: the
        // safety limit stopped the check part-way, so the verdict covers only
        // part of the folder and nothing may imply all of it was read.
        if row.incomplete_load {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Incomplete catalogue load",
                &row.incomplete_load_line().unwrap_or_default(),
                widgets::StatusTone::Warning,
            );
        }

        show_diagnostics_summary(ui, row, ui_state);

        // Points at the existing Validate button below; never validates by
        // itself. A list in use needs no step: EmuWiz checks games against it
        // by itself, and saves the disc order while it does.
        if let Some(readiness) = row
            .audit_readiness
            .as_ref()
            .filter(|_| !row.in_use_as_checked())
        {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().warn_fg_color, readiness);
        }

        ui.add_space(6.0);
        if action.is_none()
            && let Some(platform_action) = show_platform_control(ui, row, ui_state)
        {
            action = Some(platform_action);
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if widgets::action_button(
                ui,
                "Validate",
                widgets::ActionStyle::Secondary,
                !busy_elsewhere,
            )
            .clicked()
                && action.is_none()
            {
                action = Some(DatSourcesPageAction::Validate { id: row.id.clone() });
            }
            let inspecting = ui_state.open_inspect.as_deref() == Some(row.id.as_str());
            if widgets::action_button(
                ui,
                if inspecting {
                    "Hide details"
                } else {
                    "Inspect"
                },
                widgets::ActionStyle::Quiet,
                true,
            )
            .clicked()
            {
                ui_state.open_inspect = if inspecting {
                    None
                } else {
                    Some(row.id.clone())
                };
            }
            let auditing = ui_state.open_audit_picker.as_deref() == Some(row.id.as_str());
            if widgets::action_button(
                ui,
                if auditing {
                    "Cancel audit setup"
                } else {
                    "Audit…"
                },
                widgets::ActionStyle::Secondary,
                !busy_elsewhere,
            )
            .clicked()
            {
                ui_state.open_audit_picker = if auditing { None } else { Some(row.id.clone()) };
            }
            if widgets::action_button(ui, "Remove", widgets::ActionStyle::Quiet, !busy_elsewhere)
                .clicked()
            {
                ui_state.confirm_remove = Some(row.id.clone());
            }
        });

        if ui_state.confirm_remove.as_deref() == Some(row.id.as_str()) {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Remove this source?",
                &format!(
                    "EmuWiz will stop using '{}'. The file at {} is not deleted, and no ROM \
                     is touched.",
                    row.display_name, row.path
                ),
                widgets::StatusTone::Warning,
            );
            ui.horizontal(|ui| {
                if widgets::action_button(
                    ui,
                    "Remove from EmuWiz",
                    widgets::ActionStyle::Primary,
                    true,
                )
                .clicked()
                    && action.is_none()
                {
                    action = Some(DatSourcesPageAction::Remove { id: row.id.clone() });
                }
                if widgets::action_button(ui, "Keep it", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    ui_state.confirm_remove = None;
                }
            });
        }

        if ui_state.open_audit_picker.as_deref() == Some(row.id.as_str())
            && action.is_none()
            && let Some(audit_action) = show_audit_target_picker(ui, row, view)
        {
            action = Some(audit_action);
        }

        if ui_state.open_inspect.as_deref() == Some(row.id.as_str()) {
            ui.add_space(6.0);
            show_inspect(ui, row);
        }
    });

    // Once the removal or the audit has been asked for, the disclosure has done
    // its job and stays open on a row that may no longer exist.
    if let Some(requested) = &action {
        match requested {
            DatSourcesPageAction::Remove { .. } => ui_state.confirm_remove = None,
            DatSourcesPageAction::Audit { .. } => ui_state.open_audit_picker = None,
            _ => {}
        }
    }
    action
}

fn stage_mame_replacement_pick(
    source_id: &str,
    picked: Option<PathBuf>,
) -> Option<DatSourcesPageAction> {
    picked.map(|path| DatSourcesPageAction::ChooseMameReplacement {
        id: source_id.to_string(),
        path,
    })
}

fn show_mame_replacement_candidate(
    ui: &mut egui::Ui,
    candidate: &MameReplacementCandidate,
    action: &mut Option<DatSourcesPageAction>,
) {
    ui.add_space(6.0);
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Replacement DAT review").strong());
        ui.label(format!("Filename: {}", candidate.file_name));
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("Full path: {}", candidate.path.display()))
                    .monospace()
                    .small(),
            )
            .wrap(),
        );
        ui.label(format!(
            "Size: {}",
            candidate
                .size_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "Unavailable".to_string())
        ));
        ui.label(format!(
            "Detected ecosystem: {}",
            candidate
                .ecosystem
                .map(DatEcosystem::label)
                .unwrap_or("Unavailable")
        ));
        ui.label(format!(
            "Detected MAME version: {}",
            candidate.version.as_deref().unwrap_or("Unavailable")
        ));
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "SHA-256: {}",
                    candidate.sha256.as_deref().unwrap_or("Unavailable")
                ))
                .monospace()
                .small(),
            )
            .wrap(),
        );
        widgets::banner(
            ui,
            if candidate.is_valid() {
                "Readable MAME DAT, not used yet"
            } else {
                "Cannot use this DAT"
            },
            candidate.validation_result(),
            if candidate.is_valid() {
                widgets::StatusTone::Success
            } else {
                widgets::StatusTone::Blocked
            },
        );
        ui.horizontal_wrapped(|ui| {
            if widgets::action_button(
                ui,
                "Use this DAT",
                widgets::ActionStyle::Primary,
                candidate.is_valid(),
            )
            .clicked()
                && action.is_none()
            {
                *action = Some(DatSourcesPageAction::UseMameReplacement {
                    id: candidate.source_id.clone(),
                });
            }
            if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked()
                && action.is_none()
            {
                *action = Some(DatSourcesPageAction::CancelMameReplacement {
                    id: candidate.source_id.clone(),
                });
            }
        });
    });
}

/// For a readable catalogue no system uses: "Valid" would read as finished,
/// and no game is checked against it.
pub(crate) fn not_used_yet_label(state: DatHealthState) -> &'static str {
    if state == DatHealthState::ValidWithWarnings {
        "Readable with warnings, not used yet"
    } else {
        "Readable, not used yet"
    }
}

/// For a list the game check cannot use whatever system it is given.
const NO_CHECKSUMS: &str =
    "EmuWiz can\u{2019}t check games against it: it has no MD5 or SHA-1 checksums for game files.";

const NOTED_EARLIER: &str =
    "The last check noted something in this catalogue. Validate shows what it was.";

/// The file ends too early: games are missing from it, so it does matter.
const CUT_OFF: &str = "document_truncated";

/// What the last check noted about a list that is in use, one short sentence
/// for each kind. `None` for a note this build has no plain words for.
fn noted_in_plain_words(code: &str) -> Option<&'static str> {
    Some(match code {
        CUT_OFF => "The file ends too early, so games may be missing from it. Download it again.",
        "checksum_dropped" => {
            "Some checksums in it are damaged. EmuWiz leaves those out and uses the rest."
        }
        "nodump_with_hash" => {
            "Some entries are marked as never copied properly. EmuWiz does not use those."
        }
        "rom_missing_name" => "Some entries have no file name.",
        "description_truncated" | "game_description_truncated" => {
            "Some descriptions in it are very long and were shortened."
        }
        "entity_unresolved_text" | "entity_unrecognized" | "entity_unresolved_attribute" => {
            "Some names in it contain characters EmuWiz can\u{2019}t read."
        }
        "unsafe_or_unknown_doctype_ignored" => {
            "It names a description file EmuWiz does not know. That is not needed."
        }
        _ => return None,
    })
}

/// In use, and nothing is wrong with it that a person has to know at a glance.
fn quietly_in_use(row: &DatSourceRowView) -> bool {
    row.in_use_as_checked()
        && row.groups_of(DiagnosticSeverity::Error).is_empty()
        && !row.groups.iter().any(|group| group.code == CUT_OFF)
}

/// Green only when nothing was noted, or all of it is known and harmless.
/// After a start only the verdict is known: the file may be cut off.
fn row_health_tone(row: &DatSourceRowView) -> widgets::StatusTone {
    if quietly_in_use(row) {
        let noted = row.groups_of(DiagnosticSeverity::Warning);
        let harmless = !noted.is_empty()
            && noted
                .iter()
                .all(|group| noted_in_plain_words(group.code).is_some());
        if row.health_state == DatHealthState::Valid || harmless {
            widgets::StatusTone::Success
        } else {
            widgets::StatusTone::Pending
        }
    } else {
        health_tone(row.health_state)
    }
}

fn health_label(row: &DatSourceRowView) -> String {
    if quietly_in_use(row) {
        return "In use".to_string();
    }
    if row.readable_but_unused() {
        return not_used_yet_label(row.health_state).to_string();
    }
    if row.health_stale {
        format!("{} (out of date)", row.health_state.label())
    } else {
        row.health_state.label().to_string()
    }
}

/// Warnings and parser notes, each with a count, a concise inline summary, and
/// an expandable list, drawn directly on the source card so the health badge is
/// never the only thing the user can see.
///
/// Warnings are worth investigating; parser notes are expected behaviour and
/// are never presented as if something is wrong.
/// The pluralised, type-oriented label for a severity, as used in the section
/// badge: "error type", "warning type", "parser-note type".
fn severity_type_label(severity: DiagnosticSeverity, types: usize) -> String {
    let base = match severity {
        DiagnosticSeverity::Error => "error type",
        DiagnosticSeverity::Warning => "warning type",
        DiagnosticSeverity::Note => "parser-note type",
    };
    if types == 1 {
        base.to_string()
    } else {
        format!("{base}s")
    }
}

/// "line 3:12" / "line 3" / "Location unavailable", from what the parser
/// actually recorded. Never invents a location the parser did not provide.
fn format_location(line: Option<usize>, column: Option<usize>) -> String {
    match (line, column) {
        (Some(line), Some(column)) => format!("line {line}:{column}"),
        (Some(line), None) => format!("line {line}"),
        _ => "Location unavailable".to_string(),
    }
}

/// One group's drill-down: the verbatim message, the counts, and a bounded
/// occurrence list with safe filenames and parser-provided locations.
fn show_diagnostic_group(
    ui: &mut egui::Ui,
    group: &DiagnosticGroupView,
    ui_state: &mut DatSourcesPageUi,
) {
    let open = ui_state.open_diagnostic.as_deref() == Some(group.id.as_str());
    ui.horizontal_top(|ui| {
        ui.label(egui::RichText::new("•").color(theme::muted(ui)));
        ui.vertical(|ui| {
            // The original diagnostic message, preserved verbatim.
            ui.add(egui::Label::new(&group.message).wrap());
            ui.label(
                egui::RichText::new(format!(
                    "{} occurrence{} · affects {} DAT file{}",
                    group.occurrence_count,
                    if group.occurrence_count == 1 { "" } else { "s" },
                    group.affected_file_count,
                    if group.affected_file_count == 1 {
                        ""
                    } else {
                        "s"
                    },
                ))
                .color(theme::muted(ui))
                .small(),
            );
            let toggle = if open {
                "Hide locations"
            } else {
                "View locations"
            };
            if widgets::action_button(ui, toggle, widgets::ActionStyle::Quiet, true).clicked() {
                ui_state.open_diagnostic = if open { None } else { Some(group.id.clone()) };
            }
            if open {
                for occurrence in &group.occurrences {
                    ui.horizontal_top(|ui| {
                        ui.label(
                            egui::RichText::new(format_location(
                                occurrence.line,
                                occurrence.column,
                            ))
                            .color(theme::muted(ui))
                            .small()
                            .monospace(),
                        );
                        ui.label(egui::RichText::new(&occurrence.file_name).small());
                    });
                }
                if group.occurrences_truncated {
                    ui.label(
                        egui::RichText::new(format!(
                            "… and {} more occurrence(s)",
                            group.occurrence_count - group.occurrences.len()
                        ))
                        .color(theme::muted(ui))
                        .small(),
                    );
                }
            }
        });
    });
}

/// Diagnostics grouped by type, drawn directly on the source card so the health
/// badge is never the only thing the user can see.
///
/// Each severity (Errors, Warnings, Parser notes) is one section showing how
/// many distinct types and total occurrences there are, followed by one row per
/// diagnostic type. Expanding a row reveals its locations. One row expands at a
/// time; parser notes carry the reassurance that no action is needed.
fn show_diagnostics_summary(
    ui: &mut egui::Ui,
    row: &DatSourceRowView,
    ui_state: &mut DatSourcesPageUi,
) {
    if row.groups.is_empty() {
        // Only the verdict is kept from one start to the next, not what it was
        // for, and that is not left out.
        if row.in_use_as_checked() && row.health_state == DatHealthState::ValidWithWarnings {
            ui.label(
                egui::RichText::new(NOTED_EARLIER)
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        return;
    }

    // Occurrence lists are deliberately bounded for rendering, so never use
    // their length for the headline. The stored occurrence totals remain
    // exact even for very large folders.
    let error_issues = row.diagnostic_occurrences(DiagnosticSeverity::Error);
    let attention_issues = error_issues + row.diagnostic_occurrences(DiagnosticSeverity::Warning);
    if attention_issues > 0 {
        // An Error means core marked the source Invalid ("part of what they
        // asked for is unusable" - see `dat/sources/validation.rs`), which is
        // not the same claim as "still works, some files were skipped". Say
        // so truthfully instead of reassuring the user past a real problem.
        let has_errors = error_issues > 0;
        ui.add_space(6.0);
        if row.in_use_as_checked() && !has_errors {
            // It works, so each thing noted is said in words instead of being
            // counted; what has no plain words stays under the details.
            let mut said: Vec<&str> = Vec::new();
            for group in row.groups_of(DiagnosticSeverity::Warning) {
                if let Some(words) = noted_in_plain_words(group.code)
                    && !said.contains(&words)
                {
                    said.push(words);
                    let color = if group.code == CUT_OFF {
                        widgets::StatusTone::Warning.color(ui)
                    } else {
                        theme::muted(ui)
                    };
                    ui.label(egui::RichText::new(words).color(color).small());
                }
            }
            if said.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "The catalogue works. What the check noted is under the details.",
                    )
                    .color(theme::muted(ui))
                    .small(),
                );
            }
        } else {
            widgets::status_badge(
                ui,
                format!(
                    "{attention_issues} catalogue issue{} found",
                    if attention_issues == 1 { "" } else { "s" }
                ),
                if has_errors {
                    widgets::StatusTone::Blocked
                } else {
                    widgets::StatusTone::Warning
                },
            );
            ui.label(
                egui::RichText::new(if has_errors {
                    "Some files could not be used and need your attention."
                } else {
                    "The catalogue still works. Files that could not be used were skipped."
                })
                .color(theme::muted(ui))
                .small(),
            );
        }
    }

    egui::CollapsingHeader::new("What happened?")
        .id_salt(("dat-diagnostics-summary", row.id.as_str()))
        .default_open(false)
        .show(ui, |ui| {
            let notes = row.diagnostic_occurrences(DiagnosticSeverity::Note);
            if notes > 0 {
                ui.label(format!(
                    "{notes} additional catalogue note{} recorded. No action is needed for these.",
                    if notes == 1 { "" } else { "s" }
                ));
            }
            widgets::technical_details(
                ui,
                ("dat-parser-technical-details", row.id.as_str()),
                |ui| {
                    for severity in [
                        DiagnosticSeverity::Error,
                        DiagnosticSeverity::Warning,
                        DiagnosticSeverity::Note,
                    ] {
                        let groups = row.groups_of(severity);
                        if groups.is_empty() {
                            continue;
                        }
                        let types = row.diagnostic_types(severity);
                        let occurrences = row.diagnostic_occurrences(severity);
                        let tone = match severity {
                            DiagnosticSeverity::Error => widgets::StatusTone::Blocked,
                            DiagnosticSeverity::Warning => widgets::StatusTone::Warning,
                            DiagnosticSeverity::Note => widgets::StatusTone::Info,
                        };
                        widgets::status_badge(
                            ui,
                            format!(
                                "{types} {}, {occurrences} occurrence{}",
                                severity_type_label(severity, types),
                                if occurrences == 1 { "" } else { "s" }
                            ),
                            tone,
                        );
                        for group in groups {
                            ui.add_space(2.0);
                            show_diagnostic_group(ui, group, ui_state);
                        }
                    }
                },
            );
        });

    if row.history_link_available {
        // Only ever drawn when the full details really are recorded in
        // History & Logs; today they are kept inline, so this is off.
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Full details are recorded in History & Logs.")
                .color(theme::muted(ui))
                .small(),
        );
    }
}

fn health_tone(state: DatHealthState) -> widgets::StatusTone {
    match state {
        // Never rendered as healthy or failed: it is neither.
        DatHealthState::NotChecked => widgets::StatusTone::Pending,
        DatHealthState::Valid => widgets::StatusTone::Success,
        DatHealthState::ValidWithWarnings => widgets::StatusTone::Warning,
        DatHealthState::Invalid | DatHealthState::Unreadable => widgets::StatusTone::Blocked,
    }
}

/// The platform assignment, using the same canonical registry the rest of the
/// GUI picks from, so an assignment can only ever name a platform the resolver
/// will actually match.
fn show_platform_control(
    ui: &mut egui::Ui,
    row: &DatSourceRowView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let is_open = ui_state.open_platform_picker.as_deref() == Some(row.id.as_str());

    ui.horizontal(|ui| {
        ui.label("Platform:");
        match &row.platform_display {
            Some(platform) => {
                ui.label(egui::RichText::new(platform).strong());
                if row.platform_unresolved {
                    ui.label(
                        egui::RichText::new("(not recognised by this build; kept as written)")
                            .color(widgets::StatusTone::Warning.color(ui))
                            .small(),
                    );
                }
            }
            None => {
                ui.label(
                    egui::RichText::new(if row.kind_label == DatSourceKind::Folder.label() {
                        "not set"
                    } else {
                        "not set, so no games are checked against it yet"
                    })
                    .color(theme::muted(ui)),
                );
            }
        }
        if widgets::action_button(
            ui,
            if is_open {
                "Cancel"
            } else if row.platform_display.is_some() {
                "Change…"
            } else {
                "Choose its system…"
            },
            widgets::ActionStyle::Quiet,
            true,
        )
        .clicked()
        {
            ui_state.open_platform_picker = if is_open { None } else { Some(row.id.clone()) };
            ui_state.platform_query.clear();
        }
        if row.platform_display.is_some()
            && widgets::action_button(ui, "Clear", widgets::ActionStyle::Quiet, true).clicked()
        {
            action = Some(DatSourcesPageAction::SetPlatform {
                id: row.id.clone(),
                platform: None,
            });
        }
    });

    if let CatalogueUse::Refused { says } = &row.catalogue_use {
        ui.colored_label(
            widgets::StatusTone::Warning.color(ui),
            format!(
                "EmuWiz can\u{2019}t use it for {}. The catalogue says: {says}.",
                row.platform_display.as_deref().unwrap_or("this system"),
            ),
        );
        if let Some(platform) = row.named_system {
            let name = archivefs_core::platform::display_name_for(platform);
            if ui.button(format!("Use it for {name}")).clicked() {
                action = Some(DatSourcesPageAction::UseNamedSystem {
                    id: row.id.clone(),
                    platform: platform.to_string(),
                });
            }
        }
    }

    if row.catalogue_use == CatalogueUse::NoChecksums {
        ui.colored_label(widgets::StatusTone::Warning.color(ui), NO_CHECKSUMS);
    }

    if !is_open || action.is_some() {
        return action;
    }

    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Find a platform:");
            ui.add(
                egui::TextEdit::singleline(&mut ui_state.platform_query)
                    .hint_text("e.g. PlayStation 2")
                    .desired_width(220.0),
            );
        });
        let choices = platform_choices(&ui_state.platform_query);
        let total = platform_choice_count(&ui_state.platform_query);
        if choices.is_empty() {
            ui.label(egui::RichText::new("No platform matches.").color(theme::muted(ui)));
            return;
        }
        // Compact selectable rows instead of one full-width button per
        // match: the current platform (if it happens to be among the
        // matches) is highlighted, same as any other selectable-row list
        // in this app, rather than reading as a wall of identical buttons.
        for (id, display_name) in &choices {
            let is_current = row.platform_display.as_deref() == Some(*display_name);
            if ui.selectable_label(is_current, *display_name).clicked() && action.is_none() {
                action = Some(DatSourcesPageAction::SetPlatform {
                    id: row.id.clone(),
                    platform: Some((*id).to_string()),
                });
            }
        }
        if total > choices.len() {
            ui.label(
                egui::RichText::new(format!(
                    "Showing {} of {total} matches. Type to narrow the search.",
                    choices.len()
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
    });

    if action.is_some() {
        ui_state.open_platform_picker = None;
        ui_state.platform_query.clear();
    }
    action
}

/// How many platform choices the picker shows at once.
pub(crate) const MAX_PLATFORM_CHOICES: usize = 12;

/// Canonical platforms matching `query`, drawn strictly from the same registry
/// `canonical_platform_for_alias` resolves against.
pub(crate) fn platform_choices(query: &str) -> Vec<(&'static str, &'static str)> {
    let needle = query.trim().to_lowercase();
    archivefs_core::platform::canonical_ids()
        .into_iter()
        .map(|id| (id, archivefs_core::platform::display_name_for(id)))
        .filter(|(id, display_name)| {
            needle.is_empty()
                || display_name.to_lowercase().contains(&needle)
                || id.to_lowercase().contains(&needle)
        })
        .take(MAX_PLATFORM_CHOICES)
        .collect()
}

/// How many canonical platforms match `query`, so the picker can say "showing
/// 12 of 30" honestly rather than implying the 12 are all there is.
pub(crate) fn platform_choice_count(query: &str) -> usize {
    let needle = query.trim().to_lowercase();
    archivefs_core::platform::canonical_ids()
        .into_iter()
        .filter(|id| {
            needle.is_empty()
                || archivefs_core::platform::display_name_for(id)
                    .to_lowercase()
                    .contains(&needle)
                || id.to_lowercase().contains(&needle)
        })
        .count()
}

/// A friendly name for a library folder button: its own name first, with the
/// full path shown as muted secondary text. Deep configured paths read as
/// giant buttons otherwise; a beginner recognises "GameCube" faster than
/// "/media/archives/library/GameCube".
fn friendly_folder_label(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| folder.display().to_string())
}

fn show_combined_audit_target_picker(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    ui.add_space(6.0);
    widgets::section_header(
        ui,
        "Check which files?",
        Some(
            "Every candidate is read once and compared against all available evidence. Nothing is renamed, moved, or written.",
        ),
    );
    if view.library_folders.is_empty() {
        ui.label(
            egui::RichText::new(
                "No library folders are configured. Choose another folder or one regular file.",
            )
            .color(theme::muted(ui)),
        );
    } else {
        for folder in &view.library_folders {
            if widgets::action_button(
                ui,
                format!("Use {}", friendly_folder_label(folder)),
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
                && action.is_none()
            {
                action = Some(DatSourcesPageAction::AuditAllEnabled {
                    scan_root: folder.clone(),
                });
            }
            ui.label(
                egui::RichText::new(folder.display().to_string())
                    .color(theme::muted(ui))
                    .small(),
            );
        }
    }
    let clicked = widgets::action_button(
        ui,
        "Choose another folder…",
        widgets::ActionStyle::Quiet,
        true,
    )
    .clicked();
    if action.is_none()
        && let Some(path) = crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), clicked)
    {
        action = Some(DatSourcesPageAction::AuditAllEnabled { scan_root: path });
    }
    let clicked =
        widgets::action_button(ui, "Choose one file…", widgets::ActionStyle::Quiet, true).clicked();
    if action.is_none()
        && let Some(path) = crate::ui::picker::Dialog::new()
            .set_title("Choose one file to identify")
            .pick_file_if(ui.ctx(), clicked)
    {
        action = Some(DatSourcesPageAction::AuditAllEnabled { scan_root: path });
    }
    action
}

fn show_audit_target_picker(
    ui: &mut egui::Ui,
    row: &DatSourceRowView,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    ui.add_space(6.0);
    widgets::card(ui, |ui| {
        widgets::section_header(
            ui,
            "Check which files?",
            Some(
                "Choose a folder, or one regular file for a small evidence check. Nothing is \
                 renamed, moved, or written.",
            ),
        );
        if view.library_folders.is_empty() {
            ui.label(
                egui::RichText::new(
                    "No library source folders are configured, so there is nothing to offer here. \
                     Choose a folder instead.",
                )
                .color(theme::muted(ui)),
            );
        }
        for folder in &view.library_folders {
            // A two-line button: the friendly name first, the full path muted
            // underneath. Clicking anywhere on it starts the audit.
            let friendly = friendly_folder_label(folder);
            let full = folder.display().to_string();
            let clicked = egui::Frame::new()
                .fill(theme::card_fill(ui))
                .stroke(theme::border(ui))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(format!("Library folder: {friendly}")).strong(),
                        );
                        ui.label(egui::RichText::new(full).color(theme::muted(ui)).small());
                    });
                })
                .response
                .interact(egui::Sense::click());
            if clicked.clicked() && action.is_none() {
                action = Some(DatSourcesPageAction::Audit {
                    id: row.id.clone(),
                    scan_root: folder.clone(),
                });
            }
        }
        let clicked = widgets::action_button(
            ui,
            "Choose another folder…",
            widgets::ActionStyle::Quiet,
            true,
        )
        .clicked();
        if action.is_none()
            && let Some(path) = crate::ui::picker::Dialog::new()
                .of(&row.id)
                .set_title("Choose a folder to check")
                .pick_folder_if(ui.ctx(), clicked)
        {
            action = Some(DatSourcesPageAction::Audit {
                id: row.id.clone(),
                scan_root: path,
            });
        }
        let clicked =
            widgets::action_button(ui, "Choose one file…", widgets::ActionStyle::Quiet, true)
                .clicked();
        if action.is_none()
            && let Some(path) = crate::ui::picker::Dialog::new()
                .of(&row.id)
                .set_title("Choose one file to check")
                .pick_file_if(ui.ctx(), clicked)
        {
            action = Some(DatSourcesPageAction::Audit {
                id: row.id.clone(),
                scan_root: path,
            });
        }
    });
    action
}

fn show_inspect(ui: &mut egui::Ui, row: &DatSourceRowView) {
    widgets::card(ui, |ui| {
        widgets::section_header(ui, "Source details", None);
        let mut rows: Vec<(&str, String)> = vec![
            ("ID", row.id.clone()),
            ("Kind", row.kind_label.to_string()),
            ("Path", row.path.clone()),
            (
                "Enabled",
                if row.enabled { "yes" } else { "no" }.to_string(),
            ),
            ("Health", row.health_state.label().to_string()),
        ];
        if let Some(platform) = &row.platform_display {
            rows.push(("Platform", platform.clone()));
        }
        if !row.formats.is_empty() {
            rows.push(("Formats", row.formats.join(", ")));
        }
        if let Some(count) = row.entry_count {
            rows.push(("Catalogue entries", count.to_string()));
        }
        if let Some(count) = row.rom_count {
            rows.push(("Catalogue ROMs", count.to_string()));
        }
        if let Some(when) = &row.last_validated {
            rows.push(("Last checked", when.clone()));
        }
        for (label, value) in rows {
            if label == "Path" {
                ui.label(egui::RichText::new("Path:").color(theme::muted(ui)));
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(value)
                            .color(theme::muted(ui))
                            .small()
                            .monospace(),
                    )
                    .wrap(),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(format!("{label}:")).color(theme::muted(ui)));
                    ui.label(value);
                });
            }
        }
        if !row.health_state.is_checked() {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "This source has not been checked yet, so nothing above describes its \
                     contents. Use Validate to read it.",
                )
                .color(theme::muted(ui))
                .small(),
            );
        }

        let Some(detail) = &row.detail else {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Run Validate to see the individual DAT files, their formats, and anything \
                     the parser had to say.",
                )
                .color(theme::muted(ui))
                .small(),
            );
            return;
        };

        ui.add_space(8.0);
        widgets::section_header(ui, "DAT files read", None);
        for file in &detail.files {
            ui.horizontal_top(|ui| {
                widgets::status_badge(
                    ui,
                    file.status,
                    if file.status == "Failed" {
                        widgets::StatusTone::Blocked
                    } else if file.status == "OK" {
                        widgets::StatusTone::Success
                    } else {
                        widgets::StatusTone::Warning
                    },
                );
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&file.file_name).strong());
                    ui.label(
                        egui::RichText::new(&file.detail)
                            .color(theme::muted(ui))
                            .small(),
                    );
                    for error in file.errors.iter().take(20) {
                        ui.label(
                            egui::RichText::new(format!("error: {error}"))
                                .color(widgets::StatusTone::Blocked.color(ui))
                                .small(),
                        );
                    }
                    for warning in file.warnings.iter().take(20) {
                        ui.label(
                            egui::RichText::new(format!("warning: {warning}"))
                                .color(widgets::StatusTone::Warning.color(ui))
                                .small(),
                        );
                    }
                    for note in file.notes.iter().take(20) {
                        ui.label(
                            egui::RichText::new(format!("note: {note}"))
                                .color(theme::muted(ui))
                                .small(),
                        );
                    }
                });
            });
        }

        if !detail.duplicate_identities.is_empty() {
            ui.add_space(6.0);
            widgets::section_header(
                ui,
                "Conflicting catalogue identities",
                Some(
                    "More than one file claims to be the same catalogue. Both are still read; \
                     EmuWiz does not pick one for you.",
                ),
            );
            for line in &detail.duplicate_identities {
                ui.label(line);
            }
        }

        if !detail.skipped.is_empty() {
            ui.add_space(6.0);
            widgets::section_header(
                ui,
                "Files not used",
                Some("Looked at and left alone, so nothing is missed silently."),
            );
            for line in detail.skipped.iter().take(50) {
                ui.label(egui::RichText::new(line).small());
            }
        }

        if detail.truncated {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Partial listing",
                "This folder holds more DAT files than one check reads. Split it, or register the \
                 subfolders separately, for a complete picture.",
                widgets::StatusTone::Warning,
            );
        }
    });
}

/// The policy annotation of an audit: which candidates the user's preferences
/// prefer for each multi-candidate file, and what the policy could not decide.
///
/// This is display of the core's resolution - nothing here ranks, and the
/// verdicts themselves are never touched.
fn show_audit_policy_notes(ui: &mut egui::Ui, policy: &AuditPolicyView) {
    if policy.notes.is_empty() {
        return;
    }
    widgets::section_header(
        ui,
        "Policy preference",
        Some(
            "Your DAT matching preferences, applied to the files whose hash matched several \
             catalogue entries. Nothing is renamed or changed; this is the preferred order only.",
        ),
    );
    ui.label(
        egui::RichText::new(format!(
            "Sources consulted: {}",
            if policy.source_ordering.is_empty() {
                "none".to_string()
            } else {
                policy.source_ordering.join(" -> ")
            }
        ))
        .color(theme::muted(ui))
        .small(),
    );
    for note in &policy.notes {
        ui.add_space(4.0);
        ui.horizontal_top(|ui| {
            ui.label(egui::RichText::new(note.file_name.clone()).strong());
            ui.label(
                egui::RichText::new(note.verdict_label.clone())
                    .color(theme::muted(ui))
                    .small(),
            );
        });
        for line in &note.ranked {
            ui.label(egui::RichText::new(line.clone()).small().monospace());
        }
        for line in &note.explanations {
            ui.label(
                egui::RichText::new(format!("• {line}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        if let Some(winner) = &note.winner {
            ui.label(
                egui::RichText::new(format!("Preferred: {winner}"))
                    .color(theme::success(ui))
                    .small(),
            );
        }
        if note.ambiguous {
            ui.label(
                egui::RichText::new(format!(
                    "Ambiguous: {}",
                    note.ambiguity_reason
                        .as_deref()
                        .unwrap_or("the policy cannot decide")
                ))
                .color(theme::warning(ui))
                .small(),
            );
        }
    }
}

/// The DAT Matching Policy section: preference editors plus the Effective
/// Policy Summary. Every value drawn here comes from the core resolver; the
/// drawing code only turns actions into edits.
fn show_dat_policy_section(
    ui: &mut egui::Ui,
    view: &DatPolicyView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(10.0);
    widgets::section_header(
        ui,
        "Matching preferences (DAT matching policy)",
        Some(
            "These preferences decide which verified candidate EmuWiz prefers when more than one \
             valid match exists. They do not enable or disable DATs. Nothing here renames, \
             moves, deletes or rewrites a file.",
        ),
    );

    widgets::card(ui, |ui| {
        if !view.editable {
            ui.label(
                egui::RichText::new(
                    "The catalogue list could not be read, so these preferences cannot be edited until that \
                     is fixed.",
                )
                .color(theme::muted(ui)),
            );
            return;
        }

        // Scope selector: which platform the preferences and summary apply to.
        ui.horizontal(|ui| {
            ui.label("Editing preferences for:");
            egui::ComboBox::from_id_salt("dat-policy-scope")
                .selected_text(&view.scope_label)
                .show_ui(ui, |ui| {
                    for option in &view.scopes_available {
                        if ui
                            .selectable_label(option.id == view.scope, &option.label)
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::SelectPolicyScope {
                                scope: option.id.clone(),
                            });
                        }
                    }
                });
        });
        ui.label(
            egui::RichText::new(match view.scope {
                None => "Editing: Global defaults".to_string(),
                Some(_) => format!("Editing: {} settings", view.scope_label),
            })
            .color(theme::muted(ui))
            .small(),
        );
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            ui.label("Show:");
            egui::ComboBox::from_id_salt("dat-policy-content")
                .selected_text(view.content_selection.label())
                .show_ui(ui, |ui| {
                    for policy in ContentSelectionPolicy::ALL {
                        if ui
                            .selectable_label(view.content_selection == policy, policy.label())
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::SetContentSelection {
                                scope: view.scope.clone(),
                                policy,
                            });
                        }
                    }
                });
        });
        ui.label(
            egui::RichText::new(GAMES_ONLY_EXPLANATION)
                .color(theme::muted(ui))
                .small(),
        );
        ui.add_space(10.0);

        if let Some(policy_action) = show_region_preference_editor(ui, view) {
            action = Some(policy_action);
        }
        ui.add_space(10.0);
        if let Some(policy_action) = show_language_preference_editor(ui, view) {
            action = Some(policy_action);
        }
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            ui.label("Revision policy:");
            egui::ComboBox::from_id_salt("dat-policy-revision")
                .selected_text(view.revision_policy.label())
                .show_ui(ui, |ui| {
                    for policy in RevisionPolicy::ALL {
                        if ui
                            .selectable_label(view.revision_policy == policy, policy.label())
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::SetRevisionPolicy {
                                scope: view.scope.clone(),
                                policy,
                            });
                        }
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label("Parent/clone handling:");
            egui::ComboBox::from_id_salt("dat-policy-clone")
                .selected_text(view.clone_policy.label())
                .show_ui(ui, |ui| {
                    for policy in ClonePolicy::ALL {
                        if ui
                            .selectable_label(view.clone_policy == policy, policy.label())
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::SetClonePolicy {
                                scope: view.scope.clone(),
                                policy,
                            });
                        }
                    }
                });
        });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(SAFE_PROMISE)
                .color(theme::muted(ui))
                .small(),
        );

        if !view.problems.is_empty() {
            ui.add_space(8.0);
            widgets::banner(
                ui,
                "Policy file kept as written",
                &format!(
                    "{} These values are preserved but not applied until fixed by hand or by a \
                     newer build.",
                    view.problems.join(" ")
                ),
                widgets::StatusTone::Warning,
            );
        }
    });

    ui.add_space(10.0);
    show_effective_policy_summary(ui, view);

    action
}

/// One ordered preference list with move/remove, plus an "Add" affordance.
fn show_preference_rows(
    ui: &mut egui::Ui,
    rows: &[PolicyPreferenceRowView],
    move_action: impl Fn(usize, i32) -> DatSourcesPageAction,
    remove_action: impl Fn(usize) -> DatSourcesPageAction,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    for row in rows {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{}.", row.position)).monospace());
            ui.label(&row.label);
            if row.position > 1
                && ui
                    .add_enabled(true, egui::Button::new("⬆").small())
                    .on_hover_text("Move up")
                    .clicked()
            {
                action = Some(move_action(row.position - 1, -1));
            }
            if row.position < rows.len()
                && ui
                    .add_enabled(true, egui::Button::new("⬇").small())
                    .on_hover_text("Move down")
                    .clicked()
            {
                action = Some(move_action(row.position - 1, 1));
            }
            if ui
                .add_enabled(true, egui::Button::new("Remove").small())
                .on_hover_text("Remove from the preference list")
                .clicked()
            {
                action = Some(remove_action(row.position - 1));
            }
        });
    }
    action
}

fn show_region_preference_editor(
    ui: &mut egui::Ui,
    view: &DatPolicyView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Preferred regions").strong());
        if view.region_preferences.is_empty() {
            ui.label(
                egui::RichText::new("Any region — no preference")
                    .color(theme::muted(ui))
                    .small(),
            );
        }
    });
    ui.label(
        egui::RichText::new(
            "When several regions of a game are verified, prefer them in this order.",
        )
        .color(theme::muted(ui))
        .small(),
    );
    if let Some(policy_action) = show_preference_rows(
        ui,
        &view.region_preferences,
        |index, delta| DatSourcesPageAction::MoveRegion {
            scope: view.scope.clone(),
            index,
            delta,
        },
        |index| DatSourcesPageAction::RemoveRegion {
            scope: view.scope.clone(),
            index,
        },
    ) {
        action = Some(policy_action);
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Add:").color(theme::muted(ui)));
        for region in RegionId::ALL {
            let present = view
                .region_preferences
                .iter()
                .any(|row| row.value == region.as_str());
            if !present && ui.add(egui::Button::new(region.label()).small()).clicked() {
                action = Some(DatSourcesPageAction::AddRegion {
                    scope: view.scope.clone(),
                    region,
                });
            }
        }
        // "Any region" clears the ordering back to no preference.
        if !view.region_preferences.is_empty()
            && ui
                .add(egui::Button::new("Any region").small())
                .on_hover_text("Clear the region preference so every region is treated as equal.")
                .clicked()
        {
            action = Some(DatSourcesPageAction::ClearRegion {
                scope: view.scope.clone(),
            });
        }
    });
    action
}

fn show_language_preference_editor(
    ui: &mut egui::Ui,
    view: &DatPolicyView,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Preferred languages").strong());
        if view.language_preferences.is_empty() {
            ui.label(
                egui::RichText::new("Any language — no preference")
                    .color(theme::muted(ui))
                    .small(),
            );
        }
    });
    ui.label(
        egui::RichText::new(
            "When several languages of a game are verified, prefer them in this order. \
             Multi-language matches any entry with more than one language tag; Original matches \
             the release region's own language.",
        )
        .color(theme::muted(ui))
        .small(),
    );
    if let Some(policy_action) = show_preference_rows(
        ui,
        &view.language_preferences,
        |index, delta| DatSourcesPageAction::MoveLanguage {
            scope: view.scope.clone(),
            index,
            delta,
        },
        |index| DatSourcesPageAction::RemoveLanguage {
            scope: view.scope.clone(),
            index,
        },
    ) {
        action = Some(policy_action);
    }
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Add:").color(theme::muted(ui)));
        let present: Vec<&str> = view
            .language_preferences
            .iter()
            .map(|row| row.value.as_str())
            .collect();
        egui::ComboBox::from_id_salt("dat-policy-add-language")
            .selected_text("Choose a language…")
            .width(220.0)
            .show_ui(ui, |ui| {
                if !present.contains(&"multi")
                    && ui
                        .selectable_label(false, LanguagePreference::MultiLanguage.label())
                        .clicked()
                {
                    action = Some(DatSourcesPageAction::AddLanguage {
                        scope: view.scope.clone(),
                        preference: LanguagePreference::MultiLanguage,
                    });
                }
                if !present.contains(&"original")
                    && ui
                        .selectable_label(false, LanguagePreference::OriginalLanguage.label())
                        .clicked()
                {
                    action = Some(DatSourcesPageAction::AddLanguage {
                        scope: view.scope.clone(),
                        preference: LanguagePreference::OriginalLanguage,
                    });
                }
                for language in LanguageId::ALL {
                    let present = present.contains(&language.as_str());
                    if !present && ui.selectable_label(false, language.label()).clicked() {
                        action = Some(DatSourcesPageAction::AddLanguage {
                            scope: view.scope.clone(),
                            preference: LanguagePreference::Language(language),
                        });
                    }
                }
            });
        // "Any language" clears the ordering back to no preference.
        if !view.language_preferences.is_empty()
            && ui
                .add(egui::Button::new("Any language").small())
                .on_hover_text(
                    "Clear the language preference so every language is treated as equal.",
                )
                .clicked()
        {
            action = Some(DatSourcesPageAction::ClearLanguage {
                scope: view.scope.clone(),
            });
        }
    });
    action
}

/// The Effective Policy Summary: the resolved policy for the current scope,
/// where each value came from, and the source consultation order.
fn show_effective_policy_summary(ui: &mut egui::Ui, view: &DatPolicyView) {
    widgets::section_header(
        ui,
        "Effective policy",
        Some(
            "What will actually be applied, after any platform overrides. Resolved by the same \
             core the CLI uses.",
        ),
    );
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new(format!("Platform: {}", view.effective.platform)).strong());
        ui.add_space(4.0);
        if view.effective.source_ordering.is_empty() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Sources consulted:").strong());
                ui.label(
                    egui::RichText::new("none enabled for this scope")
                        .color(theme::muted(ui))
                        .small(),
                );
            });
        } else {
            // A broad scope (e.g. "All platforms") legitimately consults
            // every enabled source - for a large local registry (431 in the
            // real case that motivated this) that is a wall of rows with no
            // relation to the current task, exactly the usability problem
            // this page's "Show all DATs"/"Show unassigned" split already
            // solved for the source lists above. The count stays visible;
            // the itemised order is one click away, collapsed by default.
            ui.label(
                egui::RichText::new(format!(
                    "Sources consulted: {} (by priority)",
                    view.effective.source_ordering.len()
                ))
                .strong(),
            );
            widgets::technical_details(ui, ("effective-policy-sources", &view.scope), |ui| {
                for source in &view.effective.source_ordering {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}. {} (priority {})",
                            source.consulted_position, source.display_name, source.priority
                        ))
                        .small(),
                    );
                }
            });
        }
        ui.add_space(4.0);
        summary_row(ui, "Region preference", &view.effective.region);
        summary_row(ui, "Language preference", &view.effective.language);
        summary_row(ui, "Revision rule", &view.effective.revision);
        summary_row(ui, "Clone rule", &view.effective.clone);
        summary_row(ui, "Show", &view.effective.content);
        ui.add_space(6.0);
        ui.separator();
        ui.label(egui::RichText::new("Where each value comes from").strong());
        for (field, scope) in &view.effective.source_of {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(field).small());
                ui.label(egui::RichText::new(scope).color(theme::muted(ui)).small());
            });
        }
    });
}

fn summary_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("{label}:")).strong());
        ui.label(value);
    });
}

/// A human-facing summary of what a rename transaction did, leading with
/// the action and result rather than a raw transaction ID - e.g.
/// `Renamed "old.zip" -> "new.zip"` for a single entry, or `Renamed 12
/// files` for many. Built once, purely from the same
/// `TransactionEntry::original_basename`/`proposed_basename` the journal
/// already records - never a new persisted field, never a change to the
/// journal format.
fn rename_transaction_human_summary(entries: &[TransactionEntry]) -> String {
    match entries {
        [] => "No files".to_string(),
        [only] => format!(
            "Renamed \"{}\" -> \"{}\"",
            only.original_basename, only.proposed_basename
        ),
        many => format!("Renamed {} files", many.len()),
    }
}

/// The human-facing state word for a rename transaction's primary summary
/// line - deliberately coarser than [`TransactionState::label`] (which
/// keeps its full technical granularity for Technical details): any
/// state that is not a settled `Applied` or `RolledBack` means something
/// is unresolved and needs a person to look at it, not one of five
/// different in-progress/failure words a normal user has no use for on
/// the primary line.
#[cfg(test)]
fn recovery_human_state_label(state: TransactionState) -> &'static str {
    match state {
        TransactionState::Applied => "Applied",
        TransactionState::Finalised => "Finalised",
        TransactionState::RolledBack => "Rolled back",
        TransactionState::Finalising
        | TransactionState::Planned
        | TransactionState::Applying
        | TransactionState::ApplyFailed
        | TransactionState::RollingBack
        | TransactionState::RollbackFailed => "Needs attention",
    }
}

/// The tone of a proposal-state badge.
fn plan_state_tone(state: ProposalState) -> widgets::StatusTone {
    match state {
        ProposalState::Suggested => widgets::StatusTone::Success,
        ProposalState::AlreadyCanonical => widgets::StatusTone::Info,
        ProposalState::Ambiguous => widgets::StatusTone::Warning,
        ProposalState::Conflict => widgets::StatusTone::Warning,
        ProposalState::Unsupported => widgets::StatusTone::Info,
        ProposalState::Blocked | ProposalState::UnclassifiedContent => widgets::StatusTone::Blocked,
        ProposalState::ExcludedByContentPolicy => widgets::StatusTone::Info,
    }
}

/// Whether a recovery transaction's audited folder (`transaction_scan_root`,
/// recorded verbatim from
/// [`archivefs_core::dat::rename_apply::RenameTransaction::source_scan_root`])
/// is the same folder as - or an ancestor/descendant of - `current_root`.
///
/// Plain path-component comparison only: no `canonicalize`, no symlink
/// resolution, no guessing across differently-spelled-but-equivalent paths.
/// An empty or otherwise unreadable scan root is never trusted to mean
/// "unrelated" - the caller must not guess relevance it cannot prove.
fn transaction_targets_root(transaction_scan_root: &str, current_root: &str) -> bool {
    if transaction_scan_root.trim().is_empty() {
        return true;
    }
    let transaction_path = Path::new(transaction_scan_root);
    let current_path = Path::new(current_root);
    transaction_path == current_path
        || current_path.starts_with(transaction_path)
        || transaction_path.starts_with(current_path)
}

/// Renders one card per recovery/crash-recovery transaction. Shared by the
/// advanced planner (every transaction, always shown directly) and Quick
/// Rename (split into a directly-shown "blocking" subset and a collapsed
/// "settled/other-folder" subset - see `show_quick_rename_page`).
fn show_recovery_transactions(
    ui: &mut egui::Ui,
    recoveries: &[RecoveryTransactionView],
    rollback_running: bool,
    resume_running: bool,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    widgets::card(ui, |ui| {
        for recovery in recoveries {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&recovery.human_summary).strong());
                let tone = match recovery.presentation.tone {
                    presentation::Tone::Warning => widgets::StatusTone::Warning,
                    presentation::Tone::Info => widgets::StatusTone::Info,
                    presentation::Tone::Muted => widgets::StatusTone::Pending,
                    presentation::Tone::Technical => widgets::StatusTone::Blocked,
                };
                widgets::status_badge(ui, recovery.presentation.headline, tone);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Recovery:").small());
                widgets::status_badge(
                    ui,
                    recovery.exact_resume.label(),
                    recovery.exact_resume.tone(),
                );
            });
            // The raw transaction ID and exact applied/total counts are
            // developer-facing detail, not meaningful to a normal user
            // deciding whether to roll back - moved behind Technical
            // details, same as History & Logs already does for its own
            // transaction IDs. `transaction_id` is unique per real
            // transaction, so it alone is a safe, stable per-row salt.
            widgets::technical_details(
                ui,
                ("rename_recovery_technical_detail", &recovery.transaction_id),
                |ui| {
                    widgets::copyable_value(ui, "Transaction ID", &recovery.transaction_id);
                    ui.label(format!(
                        "State: {} ({} applied of {})",
                        recovery.state.label(),
                        recovery.applied_count,
                        recovery.total_count
                    ));
                },
            );
            if let RecoveryCleanupClassification::Stale(reason) = recovery.cleanup {
                ui.label(
                    egui::RichText::new(
                        "This recovery record no longer matches the files on disk. Nothing will be changed.",
                    )
                    .strong(),
                );
                ui.label(
                    egui::RichText::new(format!("Reason: {}", reason.label()))
                        .small()
                        .color(theme::muted(ui)),
                );
                ui.horizontal_wrapped(|ui| {
                    if widgets::action_button(
                        ui,
                        "Archive this record",
                        widgets::ActionStyle::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::ArchiveStaleRecovery {
                            id: recovery.transaction_id.clone(),
                        });
                    }
                    let _ = widgets::action_button(
                        ui,
                        "Keep in history",
                        widgets::ActionStyle::Quiet,
                        true,
                    );
                });
            } else {
                ui.label(
                    egui::RichText::new(recovery.presentation.detail)
                        .color(theme::muted(ui))
                        .small(),
                );
                if recovery.presentation.tier != Tier::TechnicalInvalid {
                    ui.horizontal_wrapped(|ui| {
                        if recovery.presentation.actions.resume
                            && recovery.resume_action_available
                            && widgets::action_button(
                                ui,
                                if resume_running {
                                    "Resuming…"
                                } else {
                                    "Resume approved transaction"
                                },
                                widgets::ActionStyle::Primary,
                                !resume_running && !rollback_running,
                            )
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::ResumeTransaction {
                                id: recovery.transaction_id.clone(),
                            });
                        }
                        if recovery.presentation.actions.undo {
                            let rollback_label = if recovery.state == TransactionState::Applied {
                                "Roll back transaction"
                            } else {
                                "Roll back completed steps"
                            };
                            if widgets::action_button(
                                ui,
                                rollback_label,
                                widgets::ActionStyle::Destructive,
                                !rollback_running && !resume_running,
                            )
                            .clicked()
                            {
                                action = Some(DatSourcesPageAction::RecoveryChoice {
                                    id: recovery.transaction_id.clone(),
                                    choice: RecoveryChoice::RollBack,
                                });
                            }
                        }
                        if recovery.presentation.tier == Tier::NeedsAttention
                            && recovery.resolution.is_none()
                            && widgets::action_button(
                                ui,
                                "Leave untouched",
                                widgets::ActionStyle::Quiet,
                                !rollback_running && !resume_running,
                            )
                            .clicked()
                        {
                            action = Some(DatSourcesPageAction::RecoveryChoice {
                                id: recovery.transaction_id.clone(),
                                choice: RecoveryChoice::LeaveUntouched,
                            });
                        }
                    });
                }
            }
            ui.add_space(6.0);
        }
    });
    action
}

/// Explicit confirmation for the Recovery surface's bulk archive action. The
/// ids are frozen by the page state before this dialog is drawn and are
/// rechecked by the core before the visibility sidecar is written.
fn show_recovery_archive_confirmation(
    ui: &mut egui::Ui,
    ids: &[String],
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let mut open = true;
    let mut cancel = false;
    let mut confirm = false;
    egui::Window::new("Archive stale recovery records?")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} old recovery record{} can no longer be resumed or rolled back.",
                    ids.len(),
                    if ids.len() == 1 { "" } else { "s" }
                ))
                .strong(),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Archive hides these records from the active recovery surface only. It does \
                     not change game files, transaction contents, or execution state.",
                )
                .color(theme::muted(ui)),
            );
            ui.add_space(6.0);
            for id in ids {
                ui.label(egui::RichText::new(id).monospace().small());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Keep in history").clicked() {
                    cancel = true;
                }
                if ui
                    .add(egui::Button::new("Archive all stale records").fill(theme::danger(ui)))
                    .clicked()
                {
                    confirm = true;
                }
            });
        });
    if cancel || !open {
        action = Some(DatSourcesPageAction::CancelArchiveAllStaleRecovery);
    } else if confirm {
        action = Some(DatSourcesPageAction::ConfirmArchiveAllStaleRecovery);
    }
    action
}

/// The gated apply and crash-recovery section.
///
/// This is the only place the advanced planner offers a rename: an
/// explicitly approved, actionable batch is built by the core, shown
/// read-only, confirmed (with a typed phrase for large batches), and
/// executed by the core executor on a worker thread. The GUI never calls
/// `std::fs::rename`. Quick Rename's own simple confirmation/success cards
/// (`show_quick_rename_confirmation`, `show_quick_rename_success`) render
/// the exact same [`RenameApplyView`] data through friendlier UI instead of
/// calling this - see `show_quick_rename_page`.
fn show_rename_apply_section(
    ui: &mut egui::Ui,
    apply: &RenameApplyView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;

    if let Some(ids) = &apply.recovery_archive_confirm
        && let Some(archive_action) = show_recovery_archive_confirmation(ui, ids)
    {
        action = Some(archive_action);
    }

    if let Some(result) = &apply.resume_result {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            &result.headline,
            &result.result,
            widgets::StatusTone::Success,
        );
    }
    if let Some(error) = &apply.resume_error {
        ui.add_space(8.0);
        widgets::failure_summary(
            ui,
            "exact_resume_error",
            "Exact resume was not completed",
            Some("No fresh plan was rebuilt and the current safety checks remain authoritative."),
            error,
        );
    }

    if let Some(note) = apply.recovery_note {
        ui.add_space(10.0);
        ui.label(note);
    }
    // Transactions found on disk first: a settled `Applied` batch is offered
    // for rollback, and an interrupted batch is surfaced for crash recovery -
    // never auto-resumed.
    if !apply.recovery.is_empty() {
        ui.add_space(10.0);
        widgets::section_header(ui, "Rename transactions", None);
        let stale_count = apply
            .recovery
            .iter()
            .filter(|transaction| transaction.cleanup.is_stale())
            .count();
        widgets::card(ui, |ui| {
            ui.label(egui::RichText::new("Needs attention").strong());
            ui.label(format!(
                "resumable: {}",
                apply
                    .recovery
                    .iter()
                    .filter(|transaction| {
                        transaction.resume_action_available
                            || matches!(transaction.exact_resume, ExactResumeStatusView::Available)
                    })
                    .count()
            ));
            ui.label(format!(
                "rollbackable: {}",
                apply
                    .recovery
                    .iter()
                    .filter(|transaction| !transaction.cleanup.is_stale())
                    .count()
            ));
            ui.label(format!("stale/non-actionable: {stale_count}"));
            if stale_count > 0 {
                ui.horizontal_wrapped(|ui| {
                    if widgets::action_button(
                        ui,
                        "Review stale records",
                        widgets::ActionStyle::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        ui_state.recovery_stale_review_open = true;
                    }
                    if widgets::action_button(
                        ui,
                        "Archive all stale records",
                        widgets::ActionStyle::Primary,
                        apply.recovery_archive_error.is_none(),
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::OpenArchiveAllStaleRecovery);
                    }
                });
            }
            if let Some(error) = &apply.recovery_archive_error {
                ui.label(
                    egui::RichText::new(format!(
                        "Archive state is unavailable; records stay visible: {error}"
                    ))
                    .small()
                    .color(theme::muted(ui)),
                );
            }
        });
        if let Some(outcome) = &apply.recovery_archive_outcome {
            if outcome.rejected.is_empty() {
                widgets::banner(
                    ui,
                    "Stale records archived",
                    &format!(
                        "{} record{} hidden from the active recovery view. Nothing on disk was changed.",
                        outcome.archived,
                        if outcome.archived == 1 {
                            " was"
                        } else {
                            "s were"
                        }
                    ),
                    widgets::StatusTone::Success,
                );
            } else {
                widgets::failure_summary(
                    ui,
                    "rename_archive_recovery_result",
                    "Some stale records stayed visible",
                    Some("Records that became actionable or uncertain were not archived."),
                    &outcome.rejected.join("\n"),
                );
            }
        }
        let recovery_to_show: Vec<RecoveryTransactionView> = if ui_state.recovery_stale_review_open
        {
            apply
                .recovery
                .iter()
                .filter(|transaction| transaction.cleanup.is_stale())
                .cloned()
                .collect()
        } else {
            apply.recovery.clone()
        };
        if ui_state.recovery_stale_review_open {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Reviewing stale/non-actionable records")
                        .color(theme::muted(ui))
                        .small(),
                );
                if ui.button("Show all recovery records").clicked() {
                    ui_state.recovery_stale_review_open = false;
                }
            });
        }
        if let Some(recovery_action) = show_recovery_transactions(
            ui,
            &recovery_to_show,
            apply.rollback_running,
            apply.resume_running,
        ) {
            action = Some(recovery_action);
        }
        if let Some(error) = &apply.recovery_resolution_error {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Your choice could not be saved",
                error,
                widgets::StatusTone::Blocked,
            );
        }
    }

    if action.is_none()
        && let Some(review_action) = show_rename_apply_review_and_outcome(ui, apply, ui_state)
    {
        action = Some(review_action);
    }
    action
}

/// "N kept their file name: <why> (names)": approved files that are not
/// renamed, named and never counted as renames.
fn kept_review_line(review: &ApplyReviewView) -> Option<String> {
    if review.kept.is_empty() {
        return None;
    }
    let names: Vec<&str> = review
        .kept
        .iter()
        .take(3)
        .map(|(name, _)| name.as_str())
        .collect();
    let more = review.kept.len().saturating_sub(names.len());
    let mut reasons: Vec<&str> = review.kept.iter().map(|(_, why)| *why).collect();
    reasons.sort_unstable();
    reasons.dedup();
    let why = match reasons.as_slice() {
        [one] => format!(": {one}"),
        _ => String::new(),
    };
    Some(format!(
        "{} kept their file name{why} ({}{}).",
        review.kept.len(),
        names.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    ))
}

/// The review/confirm/outcome/rollback body of the apply section, without
/// the recovery-transaction cards above it - split out so Quick Rename's
/// simple path can show its own recovery split (see `show_quick_rename_page`)
/// while still reaching this exact technical rendering for its "Review
/// changes" (advanced) route, unchanged from what the advanced planner has
/// always shown.
fn show_rename_apply_review_and_outcome(
    ui: &mut egui::Ui,
    apply: &RenameApplyView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    if let Some(review) = &apply.review {
        ui.add_space(10.0);
        widgets::section_header(
            ui,
            "Review approved renames",
            Some("Nothing is renamed until you confirm. The renames stay inside the trusted root."),
        );
        widgets::card(ui, |ui| {
            if let Some(root) = &review.trusted_root {
                ui.label(
                    egui::RichText::new(format!("Trusted root: {root}"))
                        .color(theme::muted(ui))
                        .small(),
                );
            }
            ui.label(
                egui::RichText::new(format!("{} rename(s) to apply", review.rows.len())).strong(),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .min_scrolled_height(220.0)
                .id_salt("dat-apply-review-rows")
                .show(ui, |ui| {
                    for row in &review.rows {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(&row.current_basename).monospace());
                            ui.label(egui::RichText::new("›").color(theme::muted(ui)));
                            ui.label(egui::RichText::new(&row.proposed_basename).monospace());
                        });
                    }
                });
            if let Some(line) = kept_review_line(review) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(line).color(theme::muted(ui)));
            }
            ui.add_space(6.0);
            if let Some(phrase) = &review.required_phrase {
                ui.label(
                    egui::RichText::new(format!("Type {phrase} to confirm:"))
                        .color(theme::warning(ui))
                        .small(),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut ui_state.plan_typed_confirmation)
                        .hint_text(phrase)
                        .id_salt("dat-apply-typed-confirmation"),
                );
                ui.add_space(4.0);
            }
            if apply.apply_running {
                ui.label(egui::RichText::new("Applying…").color(theme::muted(ui)));
            } else {
                let typed = ui_state.plan_typed_confirmation.clone();
                let can_confirm = match &review.required_phrase {
                    Some(phrase) => typed.trim() == *phrase,
                    None => true,
                };
                ui.horizontal(|ui| {
                    if widgets::action_button(
                        ui,
                        "Apply approved renames",
                        widgets::ActionStyle::Destructive,
                        can_confirm,
                    )
                    .clicked()
                    {
                        action = Some(DatSourcesPageAction::ConfirmApply {
                            typed: typed.clone(),
                        });
                    }
                    if apply.subset_available
                        && widgets::action_button(
                            ui,
                            "Apply only the independently safe subset",
                            widgets::ActionStyle::Secondary,
                            can_confirm,
                        )
                        .clicked()
                    {
                        action = Some(DatSourcesPageAction::ConfirmApplySafeSubset { typed });
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true)
                        .clicked()
                    {
                        action = Some(DatSourcesPageAction::CancelApplyReview);
                    }
                });
            }
        });
    }

    if let Some(error) = &apply.apply_error {
        ui.add_space(8.0);
        widgets::banner(ui, "Apply did not run", error, widgets::StatusTone::Blocked);
    }

    if let Some(outcome) = &apply.outcome {
        ui.add_space(10.0);
        widgets::section_header(
            ui,
            "Rename transaction",
            Some(&format!(
                "requested {} · applied {} · skipped {} · failed {} · {}",
                outcome.requested,
                outcome.applied,
                outcome.skipped,
                outcome.failed,
                outcome.state.label()
            )),
        );
        widgets::card(ui, |ui| {
            ui.label(
                egui::RichText::new(format!("Transaction: {}", outcome.transaction_id))
                    .color(theme::muted(ui))
                    .small(),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .min_scrolled_height(220.0)
                .id_salt("dat-apply-outcome-rows")
                .show(ui, |ui| {
                    for row in &outcome.rows {
                        ui.horizontal(|ui| {
                            widgets::status_badge(ui, row.state.label(), apply_row_tone(row.state));
                            ui.label(egui::RichText::new(&row.current_basename).monospace());
                            ui.label(egui::RichText::new("›").color(theme::muted(ui)));
                            ui.label(egui::RichText::new(&row.proposed_basename).monospace());
                        });
                        if let Some(reason) = &row.failure_reason {
                            ui.label(
                                egui::RichText::new(reason)
                                    .color(theme::warning(ui))
                                    .small(),
                            );
                        }
                    }
                });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if widgets::action_button(
                    ui,
                    "Roll back transaction",
                    widgets::ActionStyle::Destructive,
                    !apply.rollback_running && outcome.applied > 0,
                )
                .clicked()
                {
                    action = Some(DatSourcesPageAction::RollbackTransaction {
                        id: outcome.transaction_id.clone(),
                    });
                }
                if widgets::action_button(ui, "Dismiss", widgets::ActionStyle::Quiet, true)
                    .clicked()
                {
                    action = Some(DatSourcesPageAction::ClearApplyOutcome);
                }
            });
        });
    }

    if let Some(result) = &apply.rollback_result {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            result.label,
            &result.detail,
            match result.label {
                "Fully rolled back" => widgets::StatusTone::Success,
                _ => widgets::StatusTone::Warning,
            },
        );
    }

    if let Some(error) = &apply.rollback_error {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            "Rollback could not run",
            error,
            widgets::StatusTone::Blocked,
        );
    }

    action
}

fn apply_row_tone(state: EntryState) -> widgets::StatusTone {
    match state {
        EntryState::Applied | EntryState::RolledBack => widgets::StatusTone::Success,
        EntryState::Skipped => widgets::StatusTone::Info,
        EntryState::ApplyFailed | EntryState::RollbackFailed => widgets::StatusTone::Blocked,
        _ => widgets::StatusTone::Info,
    }
}

/// Whether a skip/failure reason names a collision specifically (the
/// destination already existing, a case-only collision, or two proposals
/// landing on the same target) rather than some other preflight refusal
/// (source vanished, became a symlink, moved outside the trusted root, …).
/// Display-only bucketing for Quick Rename's success summary - it reads an
/// already-decided [`PreflightFailure::reason`] string, never re-derives or
/// weakens the refusal itself.
fn is_collision_reason(reason: &str) -> bool {
    // Deliberately narrow: every other preflight refusal (source vanished,
    // became a symlink, left the trusted root, a stale generation, …) must
    // keep counting as an ordinary skip, not a collision.
    archivefs_core::dat::rename_apply::preflight::says_name_is_taken(reason)
}

/// Quick Rename's compact confirmation card - the "simple confirmation"
/// step for its normal path. Renders exactly the [`ApplyReviewView`] the
/// advanced planner's `show_rename_apply_review_and_outcome` also shows
/// (same `build_transaction`, same typed-phrase safety gate for large
/// batches via `required_phrase`, same safe-subset offer after a hard
/// conflict), just without planner terminology, a trusted-root path, or a
/// full old->new file listing. Confirming issues the exact same
/// [`DatSourcesPageAction::ConfirmApply`] / `ConfirmApplySafeSubset` the
/// advanced path uses; nothing here calls `std::fs::rename`.
fn show_quick_rename_confirmation(
    ui: &mut egui::Ui,
    review: &ApplyReviewView,
    unsupported: usize,
    ambiguous: usize,
    conflicts: usize,
    apply: &RenameApplyView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let count = review.rows.len();
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        ui.label(
            egui::RichText::new(format!(
                "Ready to rename {count} verified file{}.",
                if count == 1 { "" } else { "s" }
            ))
            .strong(),
        );
        ui.add_space(4.0);
        if let Some(line) = kept_review_line(review) {
            ui.label(line);
        }
        if unsupported > 0 {
            ui.label(format!(
                "{unsupported} unsupported file{} will remain unchanged.",
                if unsupported == 1 { "" } else { "s" }
            ));
        }
        ui.label(format!("{ambiguous} ambiguous."));
        ui.label(format!(
            "{conflicts} conflict{}.",
            if conflicts == 1 { "" } else { "s" }
        ));
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("A recovery journal will be created.")
                .color(theme::muted(ui))
                .small(),
        );
        ui.add_space(8.0);
        if let Some(phrase) = &review.required_phrase {
            ui.label(egui::RichText::new(format!("Type {phrase} to confirm:")).small());
            ui.add(
                egui::TextEdit::singleline(&mut ui_state.plan_typed_confirmation)
                    .hint_text(phrase)
                    .id_salt("quick-rename-typed-confirmation"),
            );
            ui.add_space(4.0);
        }
        if apply.apply_running {
            ui.label(egui::RichText::new("Renaming…").color(theme::muted(ui)));
        } else {
            let typed = ui_state.plan_typed_confirmation.clone();
            let can_confirm = match &review.required_phrase {
                Some(phrase) => typed.trim() == *phrase,
                None => true,
            };
            ui.horizontal(|ui| {
                if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked()
                {
                    action = Some(DatSourcesPageAction::CancelApplyReview);
                }
                if widgets::action_button(
                    ui,
                    "Rename files",
                    widgets::ActionStyle::Destructive,
                    can_confirm,
                )
                .clicked()
                {
                    action = Some(DatSourcesPageAction::ConfirmApply {
                        typed: typed.clone(),
                    });
                }
                if apply.subset_available
                    && widgets::action_button(
                        ui,
                        "Rename the safe subset only",
                        widgets::ActionStyle::Secondary,
                        can_confirm,
                    )
                    .clicked()
                {
                    action = Some(DatSourcesPageAction::ConfirmApplySafeSubset { typed });
                }
            });
        }
    });
    if let Some(error) = &apply.apply_error {
        ui.add_space(8.0);
        widgets::banner(
            ui,
            "Rename did not run",
            error,
            widgets::StatusTone::Blocked,
        );
    }
    action
}

/// Quick Rename's compact success card - shown once its own (non-advanced)
/// confirmation has been applied. Reads the same [`ApplyOutcomeView`] the
/// advanced planner's technical "Rename transaction" card shows; the
/// itemized per-file rows and rollback control are unchanged, just tucked
/// behind "View details" instead of always on screen.
fn show_quick_rename_success(
    ui: &mut egui::Ui,
    outcome: &ApplyOutcomeView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let collisions = outcome
        .rows
        .iter()
        .filter(|row| {
            row.state == EntryState::Skipped
                && row
                    .failure_reason
                    .as_deref()
                    .is_some_and(is_collision_reason)
        })
        .count();
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new(outcome.headline()).strong().size(18.0));
        ui.add_space(6.0);
        ui.label(format!(
            "{} file{} renamed",
            outcome.applied,
            if outcome.applied == 1 { "" } else { "s" }
        ));
        ui.label(format!("{} left unchanged", outcome.skipped));
        ui.label(format!("{} failed", outcome.failed));
        if outcome.unresolved > 0 || outcome.pending > 0 {
            ui.label(format!(
                "{} unresolved (in flight), {} not attempted",
                outcome.unresolved, outcome.pending
            ));
        }
        for line in &outcome.recovery {
            ui.label(egui::RichText::new(format!("Recovery needed: {line}")).strong());
        }
        ui.label(format!(
            "{collisions} collision{}",
            if collisions == 1 { "" } else { "s" }
        ));
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Recovery journal saved.")
                .color(theme::muted(ui))
                .small(),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if widgets::action_button(
                ui,
                "Rename another library",
                widgets::ActionStyle::Primary,
                true,
            )
            .clicked()
            {
                action = Some(DatSourcesPageAction::ResetQuickRenameSession);
            }
            if widgets::action_button(ui, "Done", widgets::ActionStyle::Secondary, true).clicked() {
                action = Some(DatSourcesPageAction::ClearApplyOutcome);
            }
            let label = if ui_state.quick_success_details_open {
                "Hide details"
            } else {
                "View details"
            };
            if widgets::action_button(ui, label, widgets::ActionStyle::Secondary, true).clicked() {
                ui_state.quick_success_details_open = !ui_state.quick_success_details_open;
            }
        });
        if ui_state.quick_success_details_open {
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .min_scrolled_height(220.0)
                .id_salt("quick-rename-outcome-rows")
                .show(ui, |ui| {
                    for row in &outcome.rows {
                        ui.horizontal(|ui| {
                            widgets::status_badge(ui, row.state.label(), apply_row_tone(row.state));
                            ui.label(egui::RichText::new(&row.current_basename).monospace());
                            ui.label(egui::RichText::new("›").color(theme::muted(ui)));
                            ui.label(egui::RichText::new(&row.proposed_basename).monospace());
                        });
                        if let Some(reason) = &row.failure_reason {
                            ui.label(
                                egui::RichText::new(reason)
                                    .color(theme::warning(ui))
                                    .small(),
                            );
                        }
                    }
                });
            ui.add_space(6.0);
            if outcome.applied > 0
                && widgets::action_button(
                    ui,
                    "Roll back these renames",
                    widgets::ActionStyle::Destructive,
                    true,
                )
                .clicked()
            {
                action = Some(DatSourcesPageAction::RollbackTransaction {
                    id: outcome.transaction_id.clone(),
                });
            }
        }
    });
    action
}

/// The read-only rename-planning section.
///
/// Everything here displays the core plan; the only user actions are review
/// decisions (session-only, never touching a file) and copying a proposed
/// name. There is no Rename/Apply/Execute/Move/Delete control of any kind.
fn show_rename_plan_section(
    ui: &mut egui::Ui,
    plan: &RenamePlanView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let mut action = None;
    let target = ui_state
        .portability_target
        .unwrap_or(PortabilityTarget::Linux);
    ui.add_space(10.0);
    widgets::section_header(ui, "Rename planning", None);

    widgets::banner(ui, "Planning only", SAFE_PROMISE, widgets::StatusTone::Info);
    ui.label(
        egui::RichText::new(PLAN_ONLY_PROMISE)
            .color(theme::muted(ui))
            .small(),
    );

    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Destination naming profile").strong());
            for candidate in [
                PortabilityTarget::Linux,
                PortabilityTarget::WindowsNtfs,
                PortabilityTarget::FatExfat,
            ] {
                let selected = target == candidate;
                if ui
                    .selectable_label(selected, portability_target_label(candidate))
                    .on_hover_text(portability_target_help(candidate))
                    .clicked()
                {
                    ui_state.portability_target = Some(candidate);
                    action = Some(DatSourcesPageAction::SetPortabilityTarget { target: candidate });
                }
            }
        });
        ui.label(
            egui::RichText::new(portability_target_help(target))
                .color(theme::muted(ui))
                .small(),
        );
        let (portability_changes, _) = portability_assessment_for_plan(plan, target);
        if portability_changes > 0 {
            widgets::banner(
                ui,
                "Portability review",
                &format!(
                    "{portability_changes} name(s) require portability changes for {}.",
                    portability_target_label(target)
                ),
                widgets::StatusTone::Warning,
            );
        } else {
            ui.label(
                egui::RichText::new(format!(
                    "All proposed names are portable for {}.",
                    portability_target_label(target)
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!(
                "Source '{}' · {} · {} of {} audited files verified",
                plan.source_display_name,
                plan.scan_root_short,
                plan.verified_total,
                plan.audited_total
            ))
            .color(theme::muted(ui))
            .small(),
        );
        if let Some(platform) = &plan.platform_display {
            ui.label(
                egui::RichText::new(format!("Platform: {platform}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        }
        if plan.truncated {
            ui.add_space(4.0);
            widgets::banner(
                ui,
                "Partial plan",
                "The audit hit a ceiling, so this plan covers part of the folder.",
                widgets::StatusTone::Warning,
            );
        }
        if let Some(error) = &plan.error {
            ui.add_space(4.0);
            // With a plan it is the notice about a damaged History record.
            let title = if plan.not_produced() {
                "Plan not produced"
            } else {
                "A History record needs a look"
            };
            widgets::banner(ui, title, error, widgets::StatusTone::Warning);
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} suggested · {} already canonical · {} ambiguous · {} conflicts · {} \
                     unsupported · {} blocked · {} not selected · {} unknown",
                    plan.counts.suggested,
                    plan.counts.already_canonical,
                    plan.counts.ambiguous,
                    plan.counts.conflicts,
                    plan.counts.unsupported,
                    plan.counts.blocked,
                    plan.counts.excluded_by_content_policy,
                    plan.counts.unclassified_content
                ))
                .small(),
            );
        });
        if ui_state.plan_filter == RenamePlanFilter::Conflicts && plan.counts.conflicts > 0 {
            ui.label(
                egui::RichText::new(QUICK_RENAME_CONFLICT_EXPLANATION)
                    .color(theme::muted(ui))
                    .small(),
            );
        }

        // Filter row: which states are shown. Filters only change what is
        // drawn; they never decide anything about the plan.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Show:").color(theme::muted(ui)));
            for filter in RenamePlanFilter::ALL {
                let selected = ui_state.plan_filter == filter;
                if ui.selectable_label(selected, filter.label()).clicked() {
                    ui_state.plan_filter = filter;
                    ui_state.plan_page = 0;
                }
            }
        });
    });

    ui.add_space(8.0);
    widgets::card(ui, |ui| {
        widgets::section_header(
            ui,
            "Proposed changes",
            Some(
                "Review each current name and proposed destination before selecting anything for apply.",
            ),
        );
        let visible: Vec<&RenamePlanRowView> = plan
            .rows
            .iter()
            .filter(|row| ui_state.plan_filter.matches(row))
            .collect();
        if visible.is_empty() {
            ui.label(
                egui::RichText::new("No proposals match this filter.").color(theme::muted(ui)),
            );
            return;
        }
        let (start, end, page_count) = rename_plan_page_bounds(visible.len(), ui_state.plan_page);
        ui_state.plan_page = ui_state.plan_page.min(page_count - 1);
        if page_count > 1 {
            ui.horizontal_wrapped(|ui| {
                let at_first_page = ui_state.plan_page == 0;
                if ui
                    .add_enabled(!at_first_page, egui::Button::new("‹ Previous page"))
                    .clicked()
                {
                    ui_state.plan_page -= 1;
                }
                ui.label(format!(
                    "Page {} of {page_count} · showing {}-{} of {}",
                    ui_state.plan_page + 1,
                    start + 1,
                    end,
                    visible.len()
                ));
                let at_last_page = ui_state.plan_page + 1 >= page_count;
                if ui
                    .add_enabled(!at_last_page, egui::Button::new("Next page ›"))
                    .clicked()
                {
                    ui_state.plan_page += 1;
                }
            });
            ui.add_space(4.0);
        }
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .min_scrolled_height(360.0)
            .id_salt("dat-rename-plan-rows")
            .show(ui, |ui| {
                for row in &visible[start..end] {
                    ui.push_id(("dat-rename-plan-row", &row.source_path), |ui| {
                        widgets::card(ui, |ui| show_rename_plan_row(ui, row, &mut action));
                    });
                    ui.add_space(6.0);
                }
            });
    });

    if !plan.rows.is_empty() {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let approved_count = plan
                .rows
                .iter()
                .filter(|row| {
                    row.state == ProposalState::Suggested
                        && row.decision == Some(ReviewDecision::AcceptedForReview)
                })
                .count();
            if approved_count > 0 {
                if widgets::action_button(
                    ui,
                    format!("Apply approved renames ({approved_count})"),
                    widgets::ActionStyle::Destructive,
                    true,
                )
                .on_hover_text("Review and confirm before anything is renamed")
                .clicked()
                {
                    action = Some(DatSourcesPageAction::BeginApplyReview);
                }
                ui.add_space(8.0);
            }
            let actionable_count = plan
                .rows
                .iter()
                .filter(|row| row.state == ProposalState::Suggested)
                .count();
            if widgets::action_button(
                ui,
                format!("Select all verified actionable ({actionable_count})"),
                widgets::ActionStyle::Secondary,
                actionable_count > 0,
            )
            .on_hover_text(
                "Accept every Suggested proposal for review, across every page and filter. \
                 Unmatched, ambiguous, unsupported, conflicting, and blocked rows are never \
                 selected.",
            )
            .clicked()
            {
                action = Some(DatSourcesPageAction::SelectAllActionable);
            }
            ui.add_space(8.0);
            if widgets::action_button(
                ui,
                "Clear selection",
                widgets::ActionStyle::Quiet,
                !plan.rows.is_empty(),
            )
            .clicked()
            {
                action = Some(DatSourcesPageAction::ClearReviewDecisions);
            }
        });
    }

    action
}

fn show_rename_plan_row_details(ui: &mut egui::Ui, row: &RenamePlanRowView) {
    ui.horizontal_wrapped(|ui| {
        widgets::status_badge(ui, row.state.label(), plan_state_tone(row.state));
        let current = egui::RichText::new(row.current_basename.clone()).monospace();
        ui.label(if row.state == ProposalState::Suggested {
            current.strong()
        } else {
            current
        });
    });
    ui.add_space(4.0);
    if widgets::path_value(ui, "From", &row.source_path) {
        ui.ctx().copy_text(row.source_path.display().to_string());
    }
    match &row.proposed_basename {
        Some(proposed) => {
            if let Some(parent) = row.source_path.parent() {
                let destination = parent.join(proposed);
                if widgets::path_value(ui, "To", &destination) {
                    ui.ctx().copy_text(destination.display().to_string());
                }
            } else if widgets::copyable_value(ui, "To", proposed) {
                ui.ctx().copy_text(proposed.clone());
            }
            if row.extension_preserved {
                ui.label(
                    egui::RichText::new("extension preserved")
                        .color(theme::muted(ui))
                        .small(),
                );
            }
        }
        None => {
            ui.label(
                egui::RichText::new("no proposed name")
                    .color(theme::muted(ui))
                    .small(),
            );
        }
    }
    if let Some(platform) = &row.platform_display {
        ui.label(
            egui::RichText::new(format!("{platform} · {}", row.source_display_name))
                .color(theme::muted(ui))
                .small(),
        );
    } else {
        ui.label(
            egui::RichText::new(row.source_display_name.clone())
                .color(theme::muted(ui))
                .small(),
        );
    }
    if let Some(game) = &row.game_name {
        ui.label(
            egui::RichText::new(format!(
                "Matched: {game}{} · {}",
                row.rom_name
                    .as_deref()
                    .filter(|rom| *rom != game)
                    .map(|rom| format!(" ({rom})"))
                    .unwrap_or_default(),
                row.verdict_label
            ))
            .color(theme::muted(ui))
            .small(),
        );
    }
    show_content_technical_details(
        ui,
        ("rename_plan_row_technical_details", &row.source_path),
        &row.content,
    );
    if !row.explanations.is_empty() {
        ui.add_space(2.0);
        for line in &row.explanations {
            ui.label(
                egui::RichText::new(format!("• {line}"))
                    .color(theme::muted(ui))
                    .small(),
            );
        }
    }
    if let Some(reason) = &row.ambiguity_reason {
        ui.label(
            egui::RichText::new(format!("Ambiguous: {reason}"))
                .color(theme::warning(ui))
                .small(),
        );
    }
    if let Some(detail) = &row.collision_detail {
        ui.label(
            egui::RichText::new(format!("Conflict: {detail}"))
                .color(theme::warning(ui))
                .small(),
        );
    }
    for blocker in &row.blockers {
        ui.label(
            egui::RichText::new(format!("Blocked: {blocker}"))
                .color(theme::danger(ui))
                .small(),
        );
    }
    for note in &row.sanitisation_notes {
        ui.label(
            egui::RichText::new(note.clone())
                .color(theme::muted(ui))
                .small(),
        );
    }
    if let Some(decision) = row.decision {
        ui.label(
            egui::RichText::new(format!("Your decision: {}", decision.label()))
                .color(theme::success(ui))
                .small(),
        );
    }
}

fn show_rename_plan_row(
    ui: &mut egui::Ui,
    row: &RenamePlanRowView,
    action: &mut Option<DatSourcesPageAction>,
) {
    show_rename_plan_row_details(ui, row);
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if let Some(proposed) = &row.proposed_basename
            && ui
                .add(egui::Button::new("Copy name").small())
                .on_hover_text("Copy the proposed filename to the clipboard")
                .clicked()
        {
            ui.ctx().copy_text(proposed.clone());
        }
        if ui
            .add(egui::Button::new("Needs review").small())
            .on_hover_text("Mark this proposal as needing manual review")
            .clicked()
        {
            *action = Some(DatSourcesPageAction::SetReviewDecision {
                path: row.source_path.to_string_lossy().into_owned(),
                decision: Some(ReviewDecision::NeedsManualReview),
            });
        }
        if ui
            .add(egui::Button::new("Ignore").small())
            .on_hover_text("Ignore this proposal for now")
            .clicked()
        {
            *action = Some(DatSourcesPageAction::SetReviewDecision {
                path: row.source_path.to_string_lossy().into_owned(),
                decision: Some(ReviewDecision::Ignored),
            });
        }
        if ui
            .add(egui::Button::new("Accept").small())
            .on_hover_text("Keep this proposal for a future review/apply stage")
            .clicked()
        {
            *action = Some(DatSourcesPageAction::SetReviewDecision {
                path: row.source_path.to_string_lossy().into_owned(),
                decision: Some(ReviewDecision::AcceptedForReview),
            });
        }
        if row.decision.is_some()
            && ui
                .add(egui::Button::new("Clear").small())
                .on_hover_text("Clear your decision; nothing on disk changes")
                .clicked()
        {
            *action = Some(DatSourcesPageAction::SetReviewDecision {
                path: row.source_path.to_string_lossy().into_owned(),
                decision: None,
            });
        }
    });
}

/// Renders unhashed (name-only) audit files grouped by reason, so a run with
/// thousands of symlink refusals shows one exact-count summary instead of
/// thousands of repeated lines. Raw details stay available via "Show all".
fn show_unhashed_groups(ui: &mut egui::Ui, unhashed: &[(String, String)]) {
    const EXAMPLES: usize = 10;
    let mut groups: std::collections::BTreeMap<&str, Vec<&(String, String)>> =
        std::collections::BTreeMap::new();
    for file in unhashed.iter() {
        groups.entry(file.1.as_str()).or_default().push(file);
    }
    // Most common reason first.
    let mut order: Vec<&str> = groups.keys().copied().collect();
    order.sort_by_key(|detail| std::cmp::Reverse(groups[*detail].len()));
    for detail in order {
        let files = &groups[detail];
        let count = files.len();
        let heading = if detail.contains("symlink") {
            format!("{count} symlinks could not be hashed")
        } else {
            format!("{count} files could not be hashed")
        };
        ui.label(egui::RichText::new(heading).strong());
        ui.label(egui::RichText::new(detail).color(theme::muted(ui)).small());
        ui.label(
            egui::RichText::new(format!(
                "Example{}: {}",
                if count == 1 { "" } else { "s" },
                files
                    .iter()
                    .take(EXAMPLES)
                    .map(|file| file.0.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .color(theme::muted(ui))
            .small(),
        );
        if count > EXAMPLES {
            egui::CollapsingHeader::new(format!("Show all {count}"))
                .id_salt(("dat-audit-unhashed", detail))
                .default_open(false)
                .show(ui, |ui| {
                    for file in files {
                        ui.label(egui::RichText::new(&file.0).monospace().small());
                    }
                });
        }
    }
    ui.label(
        egui::RichText::new(
            "These files were compared by name only, so their matches are not verified by \
             content.",
        )
        .color(theme::muted(ui))
        .small(),
    );
}

/// The compact completion summary: a progress bar, the state badge, the
/// verified/total/percent line, and missing/extra counts up front; revision,
/// provider, and any caveat are one disclosure away rather than always on
/// screen. Never recomputes anything - every number here already lives on
/// `completion`.
fn show_dat_completion(ui: &mut egui::Ui, completion: &DatCompletionView) {
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            widgets::status_badge(ui, completion.state.label(), completion.state.tone());
            let headline = match completion.percent {
                Some(percent) => format!(
                    "Verified {} / {} · {}%",
                    format_count(completion.verified as u64),
                    format_count(completion.total as u64),
                    format_percent(percent)
                ),
                // `total == 0`: no denominator to report a count or percent
                // against - see `dat_completion_view`'s `Unknown` branch.
                None => "Not enough information to measure completion".to_string(),
            };
            ui.label(egui::RichText::new(headline).strong());
            if completion.no_intro_complete_badge {
                widgets::status_badge(
                    ui,
                    "Complete against selected No-Intro DAT",
                    widgets::StatusTone::Success,
                );
            }
        });
        if let Some(percent) = completion.percent {
            ui.add(
                egui::ProgressBar::new((percent / 100.0).clamp(0.0, 1.0) as f32).show_percentage(),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(missing) = completion.missing {
                ui.label(
                    egui::RichText::new(format!("Missing: {}", format_count(missing as u64)))
                        .color(theme::muted(ui)),
                );
            }
            if completion.extra_local_files > 0 {
                ui.label(
                    egui::RichText::new(format!(
                        "Extra (not in this catalogue): {}",
                        format_count(completion.extra_local_files as u64)
                    ))
                    .color(theme::muted(ui)),
                );
            }
        });
        ui.label(
            egui::RichText::new(format!("Against: {}", completion.source_title))
                .color(theme::muted(ui))
                .small(),
        );
        if let Some(caveat) = &completion.caveat {
            ui.add_space(4.0);
            widgets::banner(
                ui,
                "This may understate completion",
                caveat,
                widgets::StatusTone::Warning,
            );
        }
        widgets::technical_details(
            ui,
            ("dat_completion_details", &completion.source_title),
            |ui| {
                if let Some(provider) = &completion.provider {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Provider:").color(theme::muted(ui)));
                        ui.label(provider);
                    });
                }
                if let Some(revision) = &completion.revision {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Revision/snapshot:").color(theme::muted(ui)));
                        widgets::copyable_value(ui, "Revision", revision);
                    });
                }
                if completion.provider.is_none() && completion.revision.is_none() {
                    ui.label(
                        egui::RichText::new(
                            "This DAT's header did not carry a provider or revision string.",
                        )
                        .color(theme::muted(ui))
                        .small(),
                    );
                }
            },
        );
    });
}

fn format_percent(percent: f64) -> String {
    format!("{percent:.2}")
}

/// `12438` -> `"12,438"`. Grouped by thousands for a count that can
/// realistically run into five or six digits (a large No-Intro catalogue),
/// where an ungrouped number is hard to read at a glance.
fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (position, digit) in digits.chars().rev().enumerate() {
        if position > 0 && position % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped.chars().rev().collect()
}

fn show_audit_result(ui: &mut egui::Ui, audit: &AuditResultView) {
    widgets::section_header(ui, "Audit result", Some(&audit.headline));
    widgets::card(ui, |ui| {
        ui.label(
            egui::RichText::new(format!(
                "Source '{}' ({}) · checked {} · {} files read",
                audit.source_display_name,
                audit.source_id,
                audit.scan_root_short,
                audit.files_scanned
            ))
            .color(theme::muted(ui)),
        );
        if !audit.population_note.is_empty() {
            ui.label(egui::RichText::new(&audit.population_note).color(theme::muted(ui)));
        }
        ui.label(
            egui::RichText::new(format!(
                "Catalogue: {} ({} entries) from {}",
                audit.catalogue_names.join(", "),
                audit.catalogue_entries,
                audit.dat_path
            ))
            .color(theme::muted(ui))
            .small(),
        );
        ui.label(
            egui::RichText::new(format!(
                "Show: {} · full catalogue {} · games {} · compilations {} · required multidisc parts {} · non-game {} · unknown {}",
                audit.content_selection.label(),
                audit.content_summary.total,
                audit.content_summary.games,
                audit.content_summary.game_compilations,
                audit.content_summary.required_multidisc_parts,
                audit.content_summary.non_game,
                audit.content_summary.unknown,
            ))
            .color(theme::muted(ui))
            .small(),
        );
        if let Some(elapsed) = audit.elapsed_seconds {
            ui.label(
                egui::RichText::new(format!("Completed in {}", format_elapsed(elapsed)))
                    .color(theme::muted(ui))
                    .small(),
            );
        }

        if let Some(completion) = &audit.completion {
            ui.add_space(8.0);
            widgets::section_header(
                ui,
                "Collection completion",
                Some("How much of this DAT catalogue the audit verified in your collection."),
            );
            show_dat_completion(ui, completion);
        }
        ui.add_space(6.0);

        for category in &audit.categories {
            ui.horizontal_top(|ui| {
                ui.label(
                    egui::RichText::new(format!("{:>6}", category.count))
                        .monospace()
                        .strong(),
                );
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(category.label).strong());
                    ui.label(
                        egui::RichText::new(category.meaning)
                            .color(theme::muted(ui))
                            .small(),
                    );
                });
            });
        }

        if audit.truncated {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Partial result",
                "The folder held more files than one audit run reads, so this covers part of it. \
                 Audit a smaller folder for a complete answer.",
                widgets::StatusTone::Warning,
            );
        }
        if !audit.unreadable_catalogues.is_empty() {
            ui.add_space(6.0);
            widgets::banner(
                ui,
                "Some catalogues were not read",
                &audit.unreadable_catalogues.join("\n"),
                widgets::StatusTone::Warning,
            );
        }
        if !audit.unhashed.is_empty() {
            ui.add_space(6.0);
            widgets::section_header(
                ui,
                "Compared by name only",
                Some(
                    "These files could not be read for hashing, so any match below rests on the \
                     name alone.",
                ),
            );
            show_unhashed_groups(ui, &audit.unhashed);
        }

        if let Some(policy) = &audit.policy {
            ui.add_space(6.0);
            show_audit_policy_notes(ui, policy);
        }
    });

    ui.add_space(8.0);
    widgets::card(ui, |ui| {
        widgets::section_header(ui, "Files", None);
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .min_scrolled_height(320.0)
            .id_salt("dat-audit-entries")
            .show(ui, |ui| {
                for entry in &audit.entries {
                    ui.horizontal_top(|ui| {
                        ui.label(egui::RichText::new(entry.verdict).monospace().small());
                        ui.vertical(|ui| {
                            ui.label(&entry.file_name);
                            if !entry.detail.is_empty() {
                                ui.label(
                                    egui::RichText::new(&entry.detail)
                                        .color(theme::muted(ui))
                                        .small(),
                                );
                            }
                            if !entry.evidence_sources.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Verified by: {}",
                                        entry.evidence_sources.join(" · ")
                                    ))
                                    .color(theme::muted(ui))
                                    .small(),
                                );
                            }
                            for (content_index, content) in entry.content.iter().enumerate() {
                                show_content_technical_details(
                                    ui,
                                    (
                                        "audit_entry_technical_details",
                                        &entry.file_name,
                                        content_index,
                                    ),
                                    content,
                                );
                            }
                        });
                    });
                }
            });
        if audit.entries_truncated > 0 {
            ui.label(
                egui::RichText::new(format!(
                    "{} more files are counted in the summary above but not listed here.",
                    audit.entries_truncated
                ))
                .color(theme::muted(ui))
                .small(),
            );
        }
    });

    if !audit.archives.is_empty() {
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::section_header(
                ui,
                "Archive members",
                Some(
                    "Read-only ZIP/7z/LHA evidence. A complete ZIP/7z with one exact game member, or a WHDLoad LHA with one exact slave match, can rename only its outer container; member paths are never changed.",
                ),
            );
            for archive in &audit.archives {
                ui.label(egui::RichText::new(&archive.archive_name).strong());
                ui.label(
                    egui::RichText::new(&archive.completion)
                        .color(theme::muted(ui))
                        .small(),
                );
                for member in &archive.members {
                    ui.horizontal_top(|ui| {
                        ui.label(
                            egui::RichText::new(format!("#{:04}", member.index))
                                .monospace()
                                .small(),
                        );
                        ui.vertical(|ui| {
                            ui.label(&member.name);
                            let identity = member
                                .verdict
                                .as_deref()
                                .map(|verdict| format!(" · DAT: {verdict}"))
                                .unwrap_or_default();
                            ui.label(
                                egui::RichText::new(format!("{}{identity}", member.status))
                                    .color(theme::muted(ui))
                                    .small(),
                            );
                            if !member.detail.is_empty() {
                                ui.label(
                                    egui::RichText::new(&member.detail)
                                        .color(theme::muted(ui))
                                        .small(),
                                );
                            }
                            if !member.evidence_sources.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Verified by: {}",
                                        member.evidence_sources.join(" · ")
                                    ))
                                    .color(theme::muted(ui))
                                    .small(),
                                );
                            }
                        });
                    });
                }
            }
        });
    }
}

/// Root cause of the widespread duplicate-widget-ID warning on DAT
/// Sources: this `CollapsingHeader` used to have no `id_salt` at all, and
/// this function is called once per row from two of the busiest loops on
/// the page - every rename-plan row (`show_rename_plan_row`, one call per
/// file in a plan that can hold hundreds) and every audit-entry content
/// item (the "Files" list under an audit result). With no salt, every one
/// of those calls - across every row, both loops, and however many rows
/// happen to be on screen at once - resolved to the exact same literal-
/// text-derived ID, hashing to the exact same widget ID, which is why one
/// specific number kept recurring "everywhere": it was not one collision,
/// it was every row's identical disclosure colliding with every other
/// row's. `id_salt` is now required from the caller, scoped to that row's
/// own stable identity.
fn show_content_technical_details(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    content: &ContentTechnicalView,
) {
    egui::CollapsingHeader::new("Technical classification details")
        .id_salt(id_salt)
        .default_open(false)
        .show(ui, |ui| {
            ui.label(format!("Classification: {}", content.classification));
            ui.label(format!("Confidence: {}", content.confidence));
            ui.label(format!("Classifier: {}", content.classifier_version));
            for evidence in &content.evidence {
                ui.label(format!("Evidence: {evidence}"));
            }
            if content.original_metadata.is_empty() {
                ui.label("Original metadata: none supplied by this DAT export");
            } else {
                for (field, value) in &content.original_metadata {
                    ui.label(format!("Original {field}: {value}"));
                }
            }
        });
}

fn show_kept_but_not_understood(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    widgets::section_header(
        ui,
        "Kept but not recognised",
        Some(
            "These saved catalogue settings name something this build does not know about. \
             They are preserved exactly as written, and saving from this page does not remove \
             them.",
        ),
    );
    widgets::card(ui, |ui| {
        for problem in &view.load_problems {
            ui.horizontal_top(|ui| {
                widgets::status_badge(ui, "Ignored", widgets::StatusTone::Warning);
                ui.add(egui::Label::new(problem).wrap());
            });
        }
        for row in &view.unresolved {
            ui.horizontal_top(|ui| {
                widgets::status_badge(ui, "Kept", widgets::StatusTone::Info);
                ui.add(egui::Label::new(&row.explanation).wrap());
            });
        }
    });
}

impl ArchiveFsApp {
    /// Draws the DAT Sources page and applies whatever it asked for.
    ///
    /// Loaded on first visit rather than at startup, for the same reason Cheat
    /// Sources is. A path that cannot be resolved (no `HOME`) is reported in
    /// place instead of failing the whole page.
    ///
    /// The library folders offered as audit targets, and the trusted roots the
    /// hashing policy uses, both come from the same `Config` the rest of the
    /// build reads. A missing or unreadable config is not fatal here: it means
    /// no folders are offered and no symlink may be followed, which are the
    /// safe answers rather than an error the user cannot act on from this page.
    pub(crate) fn show_dat_sources_page(&mut self, ui: &mut egui::Ui) {
        self.show_dat_sources_page_mode(ui, false, front::DatPagePart::All);
    }

    /// Land in the platform-first Check My Games flow already on `platform`.
    pub(crate) fn open_platform_check(&mut self, platform: &str) {
        let platform = archivefs_core::canonical_platform_for_alias(platform).unwrap_or(platform);
        self.view = MainView::CheckGames;
        self.sources_ui
            .dat_sources_ui
            .simple
            .select_platform(platform);
    }

    /// Shares loading, background-job polling, action dispatch, and history
    /// recording between the advanced catalogue page and the task-oriented
    /// Identify & Rename workflow. The two views deliberately use the same
    /// state and core actions; neither gets a private rename implementation.
    pub(crate) fn show_identify_rename_page(&mut self, ui: &mut egui::Ui) {
        self.show_dat_sources_page_mode(ui, true, front::DatPagePart::All);
    }

    /// Loads the DAT sources page state from the saved registry if it is not
    /// loaded yet. `Err` only when the settings folder cannot be located; a
    /// missing or unreadable registry still loads (as the page's own
    /// incomplete-load state), exactly as opening the page would.
    pub(crate) fn ensure_dat_sources_page_loaded(&mut self) -> archivefs_core::Result<()> {
        if self.sources_ui.dat_sources_page.is_some() {
            return Ok(());
        }
        let path = archivefs_core::dat::sources::default_dat_sources_config_path()?;
        self.load_dat_sources_page(path);
        Ok(())
    }

    /// Loads the DAT sources page state from the registry at `path`.
    pub(crate) fn load_dat_sources_page(&mut self, path: PathBuf) {
        let config = Config::load_default().ok();
        let library_folders = config
            .as_ref()
            .map(|config| config.source_folders.clone())
            .unwrap_or_default();
        let trusted = config
            .as_ref()
            .map(archivefs_core::safe_read::TrustedRoots::from_config)
            .unwrap_or_else(archivefs_core::safe_read::TrustedRoots::none);
        self.sources_ui.dat_sources_page = Some(
            dat_sources_page::DatSourcesPageState::load(path, library_folders, trusted)
                .with_database_path(database_state_path(&self.database_state))
                .with_background_recovery_checks(),
        );
    }

    /// Where arcade verification stands, from the saved registry - the same
    /// rows the platform Check page reads. `NoCatalogue` when the registry has
    /// not been loaded.
    pub(crate) fn arcade_setup_state(&self) -> simple::ArcadeSetupState {
        self.sources_ui
            .dat_sources_page
            .as_ref()
            .map_or(simple::ArcadeSetupState::NoCatalogue, |page| {
                simple::arcade_setup_state(&page.view())
            })
    }

    /// Where arcade verification stands, worked out from the saved registry in a state of its own.
    /// For a worker: the page it serves must never wait for the registry's lists to be looked at.
    /// It starts nothing in the background and writes nothing.
    pub(crate) fn arcade_setup_state_apart() -> simple::ArcadeSetupState {
        let Ok(path) = archivefs_core::dat::sources::default_dat_sources_config_path() else {
            return simple::ArcadeSetupState::NoCatalogue;
        };
        let config = Config::load_default().ok();
        let library_folders = config
            .as_ref()
            .map(|config| config.source_folders.clone())
            .unwrap_or_default();
        let trusted = config
            .as_ref()
            .map(archivefs_core::safe_read::TrustedRoots::from_config)
            .unwrap_or_else(archivefs_core::safe_read::TrustedRoots::none);
        let state = dat_sources_page::DatSourcesPageState::load(path, library_folders, trusted);
        simple::arcade_setup_state(&state.view())
    }

    pub(crate) fn show_dat_sources_page_mode(
        &mut self,
        ui: &mut egui::Ui,
        identify_rename: bool,
        part: front::DatPagePart,
    ) {
        let with_details = matches!(part, front::DatPagePart::All | front::DatPagePart::Details);
        let simple_check = self.view == MainView::CheckGames;
        if self.sources_ui.dat_sources_page.is_none() {
            let path = match archivefs_core::dat::sources::default_dat_sources_config_path() {
                Ok(path) => path,
                Err(error) => {
                    if simple_check {
                        widgets::banner(
                            ui,
                            "Your setup could not be opened",
                            "EmuWiz cannot find its settings folder, so checking is unavailable for now. Your game files have not changed. Return Home; check that your user account's settings folder is accessible, then reopen EmuWiz.",
                            widgets::StatusTone::Blocked,
                        );
                        widgets::technical_details(ui, "simple-settings-location", |ui| {
                            ui.label(error.to_string());
                        });
                        return;
                    }
                    widgets::banner(
                        ui,
                        "Registry location unknown",
                        &format!(
                            "{error}. DAT sources cannot be read or saved without a home \
                             directory."
                        ),
                        widgets::StatusTone::Blocked,
                    );
                    return;
                }
            };
            self.load_dat_sources_page(path);
        }

        let Some(page) = self.sources_ui.dat_sources_page.as_mut() else {
            return;
        };
        // Drained before the view is built, so the view stays a pure function
        // of state. A running job repaints continuously; an idle page does not.
        self.sources_ui.dat_sources_ui.simple.verification.poll();
        page.native_verification_busy = self.sources_ui.dat_sources_ui.simple.verification.busy();
        let verification_saved =
            std::mem::take(&mut self.sources_ui.dat_sources_ui.simple.verification.saved);
        // The guided arcade step asked for from a game card or the Identify
        // chip: run it once the page is idle, exactly as its own button would.
        if simple_check && self.sources_ui.arcade_setup_requested && !page.is_busy() {
            self.sources_ui.arcade_setup_requested = false;
            page.set_up_arcade_verification();
        }
        let dat_changed = page.poll() || verification_saved;
        if dat_changed && !page.is_busy() {
            self.sources_ui.dat_sources_ui.catalogue_picker.invalidate();
            self.sources_ui.dat_authority.invalidate();
            self.needs_attention.invalidate();
        }
        page.look_again(ui.ctx(), dat_changed);
        if page.no_intro_checking() || page.coverage_loading() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if simple_check {
            self.sources_ui
                .dat_sources_ui
                .catalogue_picker
                .ensure_loaded_with(crate::dat_catalogue_picker::CatalogueInventorySnapshot {
                    local_registry: page.draft.clone(),
                    managed_sources: page.managed_sources.clone(),
                    managed_root: page.managed_root.clone(),
                });
        }
        let view = page.lend_view(self.romm_ui.verify_summary);
        let assignment_action = if simple_check
            || matches!(
                part,
                front::DatPagePart::Details | front::DatPagePart::System | front::DatPagePart::List
            ) {
            None
        } else {
            simple::assignment_prompt(ui, &view, &mut self.sources_ui.dat_sources_ui.simple)
        };
        let action = if simple_check {
            simple::show_with_inputs(
                ui,
                &view,
                &mut self.sources_ui.dat_sources_ui,
                page.database_path.clone(),
                page.trusted.clone(),
            )
        } else if identify_rename {
            if self.sources_ui.quick_rename_mode {
                dat_sources_page::show_quick_rename_page(
                    ui,
                    &view,
                    &mut self.sources_ui.dat_sources_ui,
                )
            } else {
                dat_sources_page::show_identify_rename_page(
                    ui,
                    &view,
                    &mut self.sources_ui.dat_sources_ui,
                )
            }
        } else {
            let ui_state = &mut self.sources_ui.dat_sources_ui;
            match part {
                front::DatPagePart::All => show_dat_sources_page(ui, &view, ui_state),
                front::DatPagePart::Systems => {
                    your_systems::show(ui, &view, ui_state);
                    None
                }
                front::DatPagePart::Front => front::show(ui, &view, ui_state),
                front::DatPagePart::List => front::show_list(ui, &view, ui_state),
                front::DatPagePart::System => front::show_system(ui, &view, ui_state),
                front::DatPagePart::Details => show_dat_details(ui, &view, ui_state),
            }
        };
        let mut added = None;
        let mut lists = Vec::new();
        if !identify_rename && !simple_check && with_details {
            let registry = page.config_path.with_file_name("custom_dat_sources.json");
            let custom = page.managed_root.join("custom");
            let busy = page.is_busy();
            added = page.custom.show(ui, registry.clone(), custom.clone(), busy);
            lists = page.libretro.show(ui, registry, custom);
            if let Some(state_path) = page.automatic_catalogues_path() {
                page.auto_card.show(ui, &state_path, &page.config_path);
            }
            // One entry for everything technical, each part under its own name.
            widgets::technical_details(ui, "dat-page-technical", |ui| {
                show_authority_projection_section(ui, &view.authority_rows, view.no_intro_checking);
                egui::CollapsingHeader::new(IDENTITY_PROGRAMS).show(ui, |ui| {
                    self.sources_ui.identity_providers.show(ui);
                });
                egui::CollapsingHeader::new(OWNED_AND_MISSING).show(ui, |ui| {
                    self.sources_ui
                        .dat_authority
                        .show(ui, database_state_path(&self.database_state));
                });
                ui.label(READ_ONLY_PROMISE);
                ui.label(format!("Supported catalogue formats: {SUPPORTED_FORMATS}"));
                ui.label(format!(
                    "Catalogue settings file: {}",
                    view.config_path.display()
                ));
            });
        }
        page.give_back(view);
        if let Some(read) = added {
            page.import_under_name(read.path, Some(read.name));
        }
        for path in lists {
            page.apply(DatSourcesPageAction::AddFile { path });
        }
        let action = action.or(assignment_action);
        if let Some(action) = action {
            // Source-card verification joins the same bounded Preview/Confirm
            // journey. Arcade retains its existing set-oriented audit action.
            let native_selection = native_verification::source_card_selection(
                &action,
                &page.draft,
                self.sources_ui.dat_sources_ui.catalogue_picker.summaries(),
                identify_rename,
            );
            if let Some((reference, platform, collection)) = native_selection {
                self.sources_ui
                    .dat_sources_ui
                    .simple
                    .open_verification(reference, platform, collection);
                self.view = MainView::CheckGames;
                ui.ctx().request_repaint();
                return;
            }
            self.sources_ui.dat_sources_ui.catalogue_picker.invalidate();
            if let DatSourcesPageAction::ViewPlatformGames { platform } = &action {
                self.view = MainView::Library;
                self.library_tab = crate::LibraryTab::Archives;
                self.library_ui.library_filters.platform = Some(platform.clone());
                self.tools_overlay = crate::ToolsOverlay::None;
            }
            let open_dat_sources = matches!(
                action,
                dat_sources_page::DatSourcesPageAction::OpenDatSources
            );
            let open_advanced = matches!(
                action,
                dat_sources_page::DatSourcesPageAction::OpenAdvancedIdentifyRename
            );
            self.sources_ui.dat_authority.invalidate();
            self.needs_attention.invalidate();
            if matches!(action, dat_sources_page::DatSourcesPageAction::Revert) {
                self.sources_ui.dat_sources_ui.clear();
            }
            page.apply(action);
            if open_dat_sources {
                self.sources_ui.quick_rename_mode = false;
                self.view = MainView::DatSources;
            } else if open_advanced {
                self.sources_ui.quick_rename_mode = false;
            }
        }
        // Surface apply/rollback outcomes into History & Logs, without private
        // paths (the journal keeps those, never the general log).
        for record in page.drain_history_records() {
            let entry = match record.action {
                dat_sources_page::RenameHistoryAction::Apply => HistoryEntry::new(
                    ActivityAction::DatRenameApply,
                    None,
                    ActivityOutcome::Completed,
                    format!("{}: {}", record.transaction_id, record.message),
                ),
                dat_sources_page::RenameHistoryAction::Rollback => HistoryEntry::new(
                    ActivityAction::DatRenameRollback,
                    None,
                    ActivityOutcome::Completed,
                    format!("{}: {}", record.transaction_id, record.message),
                ),
            };
            self.history.record(entry);
        }
        let reload_enriched_catalogue = page.take_identity_enrichment_completed();
        if reload_enriched_catalogue {
            self.start_database_action(ui.ctx().clone(), false);
        }
    }
}

#[cfg(test)]
mod tests;

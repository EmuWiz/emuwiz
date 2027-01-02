//! Running a read-only DAT audit over a folder of local files.
//!
//! [`crate::dat::audit`] compares *known evidence* against an index and never
//! touches a file. This module is what produces that evidence for a real
//! library: it walks a folder, hashes what it finds, and hands the results to
//! the existing audit. Every verdict a run reports comes from
//! [`crate::dat::audit::audit_files`] unchanged - no category is added here,
//! and none is reinterpreted.
//!
//! # Read-only, and provably so
//!
//! The only filesystem calls in this module are `read_dir`, `symlink_metadata`,
//! and [`crate::identity_source::hashing::hash_file_reporting`], which opens
//! read-only through [`crate::safe_read`]. There is no create, write, rename,
//! remove, truncate, permission change, or symlink operation anywhere in the
//! module, and nothing is written beside the files being scanned. An audit
//! leaves a library byte-for-byte as it found it.
//!
//! # Bounded and cancellable
//!
//! - The walk stops at [`MAX_SCAN_DEPTH`] directories deep and
//!   [`MAX_SCAN_ENTRIES_EXAMINED`] directory entries. Files are hashed in
//!   [`MAX_SCAN_FILES`] sized chunks, so large libraries are not partial.
//! - Files are hashed in fixed chunks, so memory is flat regardless of how big
//!   a disc image is.
//! - The cancellation flag is checked before every file and inside every chunk,
//!   so stopping a run over a large library takes effect within one chunk
//!   rather than at the end.
//! - Progress is reported through a callback the caller supplies. The callback
//!   runs on the worker thread and must not block; a GUI sends one bounded
//!   channel message and returns.
//!
//! # What "no hash" means in a verdict
//!
//! A file too large for automatic hashing, or one the read policy refuses, is
//! still audited - by name only - and is listed separately in
//! [`DatAuditOutcome::unhashed`] with the reason. That distinction matters: a
//! `FilenameOnly` verdict for a file nobody hashed says a *name* is in the
//! catalogue, not that this file is, and the report has to be able to say which
//! of the two happened.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;

use super::audit_cache::{AuditCacheConfig, AuditCacheMetrics, AuditHashCache};
use super::audit_targets::{AuditPopulation, AuditPopulationBasis, AuditTargets, RemoteFiles};
use super::{DatSourceKind, validation};
use crate::dat::archive::lha::{LhaError, LhaProvider};
use crate::dat::archive::lha_header::LhaEntryKind;
use crate::dat::archive::limits::{
    ArchiveLimits, MAX_ARCHIVE_RUN_LOGICAL_BYTES, MEMBER_COUNT, too_many_files,
};
use crate::dat::archive::rar::{RarArchiveSource, RarError, RarProvider};
use crate::dat::archive::sevenz::SevenZArchiveSource;
use crate::dat::archive::zip::ZipArchiveSource;
use crate::dat::archive::{
    ArchiveMemberEvidence, ArchiveMemberSource, ArchiveMemberSourceError, ArchiveMemberStatus,
    ArchivePassCompletion, ArchivePassOutcome, ArchivePassStopReason, ArchiveRunBudget,
};
use crate::dat::audit::{
    AuditEntry, AuditReport, AuditSummary, AuditVerdict, KnownFileEvidence, audit_files, audit_one,
};
use crate::dat::classification::{
    ContentEligibility, ContentSelectionPolicy, DatContentClassification, DatContentSummary,
    DatOriginalMetadata, summarize,
};
use crate::dat::dependency::resolve::{CollectionEvidence, resolve_collection};
use crate::dat::disk_audit::{DatDiskAudit, audit_chd_disk, is_chd_path};
use crate::dat::index::{
    DatDiskIndex, DatIndex, DatMemberKey, DatRomRef, MemberLocation, SharedRomRef,
};
use crate::dat::limits::DatLimits;
use crate::dat::model::{DatEcosystem, DatGameEntry, DatPackingPolicy, ParsedDat};
use crate::dat::parsers::parse_dat_file;
use crate::dat::policy::candidate::candidate_for_rom;
use crate::dat::policy::evaluate::{CandidateResolution, EffectiveDatPolicy, rank_candidates};
use crate::dat::set::{SetResolution, classify_archive_sets, classify_disk_only_sets};
use crate::identity_source::hashing::{HashRefusal, hash_file_reporting};
use crate::identity_source::no_intro::NoIntroVariant;
use crate::safe_read::TrustedRoots;

/// How deep the scan descends below the chosen folder.
///
/// A ROM library is normally two or three levels - platform, maybe publisher,
/// then files. Eight leaves generous room for an unusual arrangement while
/// keeping the walk finite on a tree that has been made pathological.
pub const MAX_SCAN_DEPTH: usize = 8;

/// [`DatAuditOutcome::source_id`] for a combined multi-source audit
/// (`run_combined_dat_audit`) - synthetic, never a real configured DAT
/// source id. Anything keying persistence off a per-entry DAT source
/// (`crate::dat::library_identity_projection`) must refuse this value
/// rather than attribute a match to it.
pub const COMBINED_AUDIT_SOURCE_ID: &str = "combined-enabled-dat-sources";

/// How many files are processed in one bounded hashing chunk.
///
/// This is no longer a whole-audit ceiling: every chunk contributes to one
/// deterministic logical result. The final report retains one row per
/// candidate for planning, while active hashing work remains bounded.
pub const MAX_SCAN_FILES: usize = 25_000;

/// How many directory entries the walk will examine, DAT-relevant or not.
pub const MAX_SCAN_ENTRIES_EXAMINED: usize = 200_000;

/// What the audit is being run against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatAuditRequest {
    pub source_id: String,
    pub source_display_name: String,
    pub dat_path: PathBuf,
    pub dat_kind: DatSourceKind,
    /// One local regular file, or a folder of local files, to compare against
    /// the catalogue. A single-file target is useful for a deliberately
    /// bounded evidence check before auditing a whole collection.
    pub scan_root: PathBuf,
    pub limits: DatLimits,
    /// The effective DAT policy, when the caller wants multi-candidate
    /// verdicts annotated with the user's preference order.
    ///
    /// `None` (the default) makes the audit behave exactly as it did before
    /// policy existed: every verdict is reported, none is preferred.
    pub policy: Option<EffectiveDatPolicy>,
    /// The audited source's canonical platform id, when assigned and
    /// recognised. Carried for provenance so a rename plan derived from the
    /// outcome can report the platform without re-reading the registry.
    pub platform: Option<String>,
}

/// One enabled, locally readable catalogue participating in a combined audit.
///
/// Callers construct this only from an existing local registry entry or a
/// validated managed snapshot projection.  It deliberately carries no URL or
/// remote-provider authority: combined auditing is wholly local and read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinedDatAuditSource {
    pub source_id: String,
    pub source_display_name: String,
    pub dat_path: PathBuf,
    pub dat_kind: DatSourceKind,
    /// A canonical platform when this source was explicitly assigned one.
    /// `None` is retained honestly; a DAT header alone is not promoted to a
    /// platform assignment here.
    pub platform: Option<String>,
}

/// A read-only request to compare one library target with every enabled local
/// and managed game catalogue the caller supplies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinedDatAuditRequest {
    pub sources: Vec<CombinedDatAuditSource>,
    pub scan_root: PathBuf,
    pub limits: DatLimits,
}

/// One exact catalogue observation retained for a combined-match result.
///
/// Agreement is represented by several observations with the same canonical
/// game/ROM identity.  Disagreement never gets collapsed to a first source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatAuditEvidenceSource {
    pub local_path: String,
    pub source_id: String,
    pub source_display_name: String,
    pub platform: Option<String>,
    /// Parsed catalogue facts for this exact contributing source.  These are
    /// per-source because a combined audit must never attribute a candidate
    /// to the synthetic aggregate catalogue.
    pub catalogue_ecosystem: Option<DatEcosystem>,
    pub catalogue_variant: Option<NoIntroVariant>,
    pub catalogue_revision: Option<String>,
    pub catalogue_names: Vec<String>,
    pub dat_path: String,
    pub game_name: String,
    pub rom_name: String,
    pub algorithm: String,
}

/// A file that was audited without hash evidence, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnhashedFile {
    pub path: String,
    pub file_name: String,
    /// A stable reason code from [`HashRefusal::code`].
    pub code: String,
    pub detail: String,
}

/// Progress from a running audit.
///
/// Every variant is cheap to construct: a run over 20,000 files must not spend
/// its time building progress messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatAuditProgress {
    /// Reading the catalogue itself.
    ReadingCatalogue { file_name: String },
    /// The catalogue is indexed and the walk is about to start.
    CatalogueReady { entries: usize, roms: usize },
    /// Walking the folder, before any hashing. `files_found` is how many have
    /// been collected so far; `current_dir` is the directory currently being
    /// walked, as full text for the display layer to shorten - never as a path
    /// that must be shown verbatim.
    Scanning {
        files_found: usize,
        current_dir: Option<String>,
    },
    /// Hashing one file. `index` is 1-based over `total`.
    Hashing {
        index: usize,
        total: usize,
        file_name: String,
    },
    /// Comparing the collected evidence against the index.
    Comparing { files: usize },
}

/// Why an audit could not produce a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatAuditError {
    /// The DAT source's own path was refused.
    DatPath(String),
    /// The folder to audit was refused.
    ScanPath(String),
    /// Every DAT file in the source failed to parse.
    NoCatalogue(String),
    /// There was nothing to compare.
    NothingToAudit(String),
    /// Every file found is on network or archive-mounted storage, which a
    /// check of many files does not read unless the person asks for it.
    OnlyRemote {
        files: usize,
        bytes: u64,
    },
    /// A DAT declared a packing-policy marker (e.g. RomVault's
    /// `<romvault forcepacking="..." />`) this crate does not recognise.
    /// Refused rather than guessed - see [`DatPackingPolicy::Unrecognized`].
    UnrecognizedPackingPolicy(String),
    /// Two or more DAT files merged into one source (a folder source)
    /// declared different, incompatible packing policies. Refused rather
    /// than picking one arbitrarily.
    ConflictingPackingPolicy,
    Cancelled,
}

impl std::fmt::Display for DatAuditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DatPath(detail) => write!(f, "the DAT source could not be read: {detail}"),
            Self::ScanPath(detail) => write!(f, "the folder could not be read: {detail}"),
            Self::NoCatalogue(detail) => write!(f, "no usable catalogue: {detail}"),
            Self::NothingToAudit(detail) => write!(f, "{detail}"),
            Self::OnlyRemote { files, bytes } => write!(
                f,
                "nothing was read: all {files} files here ({:.2} GiB) are on network or \
                 archive-mounted storage, which a check of many files skips",
                *bytes as f64 / (1u64 << 30) as f64
            ),
            Self::UnrecognizedPackingPolicy(value) => write!(
                f,
                "DAT declares an unrecognised packing policy (forcepacking=\"{value}\"); \
                 an explicit manual choice is required before auditing"
            ),
            Self::ConflictingPackingPolicy => write!(
                f,
                "the DAT files in this source declare conflicting packing policies; \
                 an explicit manual choice is required before auditing"
            ),
            Self::Cancelled => write!(f, "the audit was cancelled"),
        }
    }
}

impl std::error::Error for DatAuditError {}

/// Everything one audit run produced.
///
/// Provenance is part of the result, not something a caller has to remember:
/// the source ID, its display name, the catalogue path, and the catalogue
/// headers the run actually read are all carried here, so a report can say
/// which source produced it long after the page state has moved on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatAuditOutcome {
    pub source_id: String,
    pub source_display_name: String,
    pub dat_path: String,
    pub scan_root: String,
    /// The catalogue headers read, for provenance. One per DAT file that
    /// parsed.
    pub catalogue_names: Vec<String>,
    pub catalogue_entries: usize,
    pub catalogue_roms: usize,
    /// How the candidate files were chosen: a folder walk (with support files
    /// skipped) or exactly the catalogue's game units. Lets a result say what
    /// was and was not checked.
    pub population: AuditPopulation,
    /// The first parsed DAT file's `<version>` header text, when present.
    /// This is the closest thing most DAT publishers (No-Intro, Redump, ...)
    /// have to a revision/snapshot identifier, so completion UI can say
    /// precisely which catalogue snapshot "100%" is measured against. `None`
    /// for a combined multi-source audit (`run_combined_dat_audit`), which
    /// has no single header to report.
    #[serde(default)]
    pub catalogue_version: Option<String>,
    /// Exact single-file catalogue bytes consumed by this run. Folder and
    /// combined sources deliberately have no single digest or inventory.
    pub catalogue_sha256: Option<String>,
    #[serde(skip_serializing)]
    pub catalogue_inventory: Option<crate::dat::expected_inventory::ExpectedDatInventoryProjection>,
    /// The first parsed DAT file's `<author>` header text, when present.
    #[serde(default)]
    pub catalogue_author: Option<String>,
    /// The first parsed DAT file's `<homepage>` header text, when present.
    /// Several No-Intro DATs put the provider name itself here rather than a
    /// URL.
    #[serde(default)]
    pub catalogue_homepage: Option<String>,
    /// The first parsed DAT file's detected ecosystem - already-classified
    /// provenance ([`DatEcosystem`] detection runs at parse time from the
    /// header and naming conventions this crate already trusts), not a new
    /// text heuristic. `None` for a combined multi-source audit.
    #[serde(default)]
    pub catalogue_ecosystem: Option<DatEcosystem>,
    /// Set for a TOSEC list of X68000 disks that EmuWiz itself downloaded,
    /// going by its own record of that download.
    #[serde(skip)]
    pub downloaded_disks: Option<crate::dat::dim_contents::DownloadedDisks>,
    /// A No-Intro representation stated by the DAT header and classified by
    /// the existing importer. `None` means this is not a No-Intro catalogue;
    /// `Some(Unknown)` is an inspected No-Intro catalogue whose header did
    /// not state a known representation.
    #[serde(default)]
    pub catalogue_variant: Option<NoIntroVariant>,
    /// Orthogonal content classification. It never changes `report` or its
    /// counts; it controls only downstream selection eligibility.
    pub content: DatAuditContentOutcome,
    /// DAT files in a folder source that did not parse and so contributed
    /// nothing to the index.
    pub unreadable_catalogues: Vec<String>,
    pub report: AuditReport,
    /// Exact source observations for combined audits.  Ordinary one-source
    /// audits retain an empty list, preserving their existing model.
    #[serde(default)]
    pub evidence_sources: Vec<DatAuditEvidenceSource>,
    /// Archive-member evidence is deliberately separate from the flat
    /// physical-file report. In particular, rename planning consumes only
    /// `report` and cannot turn a member name into a filesystem rename.
    #[serde(default)]
    pub archives: Vec<DatArchiveAudit>,
    /// Stage 1 set-completeness resolutions derived from `archives`, bound to
    /// the exact `ParsedDat` instance this run indexed - see
    /// `dat::set`'s "Runtime DAT binding" doc. Also deliberately separate
    /// from `report`: never consumed by rename planning.
    #[serde(default)]
    pub sets: Vec<SetResolution>,
    pub unhashed: Vec<UnhashedFile>,
    pub files_scanned: usize,
    pub bytes_hashed: u64,
    /// Decoded archive-member bytes hashed in addition to `bytes_hashed`.
    #[serde(default)]
    pub archive_bytes_hashed: u64,
    /// The walk hit a ceiling, so this is part of the folder and not all of it.
    pub truncated: bool,
    /// The policy annotation, present only when the request supplied a policy.
    pub policy: Option<DatAuditPolicyOutcome>,
    /// The audited source's canonical platform id, when assigned and
    /// recognised. Provenance for consumers like the rename plan.
    pub platform: Option<String>,
    #[serde(default)]
    pub cache: AuditCacheMetrics,
    /// The exact per-file hashes `report.entries`' verdicts were decided
    /// from, keyed by the same `local_path` string `AuditEntry` uses.
    /// Retained only so a later persistence/projection step (see
    /// `crate::dat::library_identity_projection`) can snapshot the audited
    /// hash state without hashing anything again - never re-derived,
    /// re-hashed, or recomputed. Absent for a file with no computed hash
    /// (filename-only evidence, or a file that could not be hashed - see
    /// [`Self::unhashed`]).
    #[serde(default)]
    pub known_hashes: std::collections::BTreeMap<String, AuditedFileHashes>,
    /// Every loose `.cue` in `report`, judged as a whole disc: the sheet and
    /// each file it references. A sheet's own match never stands for the
    /// disc; only [`LooseDiscAudit::verified_game`] does.
    #[serde(default)]
    pub loose_discs: Vec<LooseDiscAudit>,
}

/// One loose CUE sheet and every file it references, judged together by the
/// existing set classifier against the catalogue this run indexed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LooseDiscAudit {
    /// Same spelling as the sheet's `AuditEntry::local_path`.
    pub cue_path: String,
    /// Fingerprints bound to the bytes that were hashed (taken immediately
    /// before and after reading): the sheet first, then each referenced file
    /// in reference order. Empty when not every file was hashed.
    pub members: Vec<crate::identity_source::hashing::FileFingerprint>,
    /// The one catalogue entry every file matched exactly, with no required
    /// file missing. `None` means the disc is not verified.
    pub verified_game: Option<String>,
    /// Why the disc is not verified.
    pub detail: Option<String>,
}

/// The hash fields [`crate::dat::audit::KnownFileEvidence`] already computed
/// for one file, retained on [`DatAuditOutcome`] verbatim - a separate type
/// (rather than reusing `KnownFileEvidence` directly) only so this module
/// does not need to add `PartialEq`/`Serialize` to a type owned by
/// `crate::dat::audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AuditedFileHashes {
    /// Existing before/after hash or cache-lookup proof for these bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<crate::identity_source::hashing::FileFingerprint>,
    pub size_bytes: Option<u64>,
    pub crc32: Option<String>,
    pub md5: Option<String>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    /// S03-05: set only when this file matched a catalogue after a verified
    /// header was ignored. The whole-file fields above are unchanged and
    /// remain the file's identity; this records the headerless comparison
    /// separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_removal: Option<crate::dat::header_match::HeaderRemovalMatch>,
}

impl From<&KnownFileEvidence> for AuditedFileHashes {
    fn from(evidence: &KnownFileEvidence) -> Self {
        Self {
            fingerprint: None,
            size_bytes: evidence.size_bytes,
            crc32: evidence.crc32.clone(),
            md5: evidence.md5.clone(),
            sha1: evidence.sha1.clone(),
            sha256: evidence.sha256.clone(),
            header_removal: None,
        }
    }
}

/// Builds the `local_path -> hashes` map [`DatAuditOutcome::known_hashes`]
/// carries, from the same `known` evidence slice that already produced
/// `report` - no additional hashing.
fn known_hashes_by_path(
    known: &[KnownFileEvidence],
    fingerprints: &std::collections::BTreeMap<
        String,
        crate::identity_source::hashing::FileFingerprint,
    >,
) -> std::collections::BTreeMap<String, AuditedFileHashes> {
    known
        .iter()
        .map(|evidence| {
            let mut hashes = AuditedFileHashes::from(evidence);
            hashes.fingerprint = fingerprints.get(&evidence.filepath).cloned();
            (evidence.filepath.clone(), hashes)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatArchiveAudit {
    pub archive_path: PathBuf,
    /// Identity of the exact outer object whose completed member pass produced
    /// this evidence. Missing for failed/incomplete opens and legacy fixtures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_identity: Option<crate::dat::rename_apply::ObjectIdentity>,
    pub format: String,
    pub total_members: usize,
    pub completion: ArchivePassCompletion,
    pub members: Vec<DatArchiveMemberAudit>,
    /// A deliberately narrow whole-archive identity produced only by a
    /// combined audit: one hash-complete member, one exact agreed identity,
    /// and a complete, stable archive pass. It is separate from `sets`, whose
    /// stronger multi-member completeness contract is bound to one DAT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combined_identity: Option<CombinedArchiveIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatArchiveMemberAudit {
    pub evidence: ArchiveMemberEvidence,
    /// DAT identity, when decoded bytes were hash-complete and the outer file
    /// remained the same object for the full pass. `None` is not ambiguity;
    /// the accompanying member status explains why matching was not attempted.
    pub verdict: Option<AuditVerdict>,
    /// Positional DAT candidates from the strongest matching cryptographic
    /// lookup. Empty means legacy evidence and retains the verdict-name
    /// fallback; filename-only evidence is never placed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_refs: Vec<DatRomRef>,
    /// Exact agreeing catalogue observations from a combined audit. Normal
    /// one-catalogue archive audits leave this empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_sources: Vec<DatAuditEvidenceSource>,
}

/// The safe single-content-member identity of an outer ZIP/7z archive.
///
/// This does not claim a multi-file DAT set is complete. It only authorizes
/// preserving the container extension while naming the archive after one
/// member whose decoded bytes have an exact, non-conflicting DAT identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CombinedArchiveIdentity {
    pub game_name: String,
    pub rom_name: String,
    pub member_name: String,
    pub evidence_sources: Vec<DatAuditEvidenceSource>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DatAuditContentOutcome {
    pub selection: ContentSelectionPolicy,
    pub catalogue: DatContentSummary,
    /// Classification for matched local files. Unmatched files remain in the
    /// ordinary audit report and are not assigned a fabricated content class.
    pub matches: Vec<DatContentMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatContentMatch {
    pub local_path: String,
    pub candidates: Vec<DatContentCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatContentCandidate {
    pub game_name: String,
    pub rom_name: String,
    pub classification: DatContentClassification,
    pub eligibility: ContentEligibility,
    pub original_metadata: DatOriginalMetadata,
}

impl DatAuditOutcome {
    /// One line describing what was compared, for a status row.
    pub fn headline(&self) -> String {
        format!(
            "{} files compared against {} catalogue entries from '{}'",
            self.report.summary.total, self.catalogue_entries, self.source_display_name
        )
    }
}

/// The policy annotation an audit carries when a policy was supplied.
///
/// This never changes a verdict. Every verdict the core produced stands as it
/// is; the annotation only adds, for each file whose hash matched several
/// catalogue entries, the user's *preference order* over those already-valid
/// candidates, plus the consultation order of the sources involved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatAuditPolicyOutcome {
    /// The sources consulted for this platform, in order. For a single-source
    /// audit this is just that source and its peers for the same platform.
    pub source_ordering: Vec<String>,
    /// One note per file with a multi-candidate verdict that was ranked.
    pub notes: Vec<DatPolicyNote>,
}

/// One file's policy ranking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatPolicyNote {
    pub local_path: String,
    /// The verdict this note accompanies (`Exact (multiple)`, …).
    pub verdict_label: String,
    pub resolution: CandidateResolution,
}

/// Runs a read-only audit.
///
/// `trusted` is passed straight to the hashing policy: it decides whether a
/// symlinked ROM may be followed, exactly as it does everywhere else in the
/// build. Pass [`TrustedRoots::none`] to refuse every symlink.
///
/// `on_progress` runs on the calling thread between units of work.
pub fn run_dat_audit(
    request: &DatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<DatAuditOutcome, DatAuditError> {
    run_dat_audit_with_cache(
        request,
        trusted,
        cancel,
        on_progress,
        AuditCacheConfig::convenience_default(),
    )
}

pub fn run_dat_audit_with_cache(
    request: &DatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    cache_config: AuditCacheConfig,
) -> Result<DatAuditOutcome, DatAuditError> {
    run_dat_audit_with_targets(
        request,
        trusted,
        cancel,
        on_progress,
        cache_config,
        &AuditTargets::FolderWalk,
    )
}

/// A catalogue read, parsed and indexed once, ready to compare files with.
struct PreparedCatalogue {
    names: Vec<String>,
    unreadable: Vec<String>,
    sha256: Option<String>,
    inventory: Option<crate::dat::expected_inventory::ExpectedDatInventoryProjection>,
    packing_policy: DatPackingPolicy,
    index: DatIndex,
    disk_index: DatDiskIndex,
    entries: usize,
    roms: usize,
    version: Option<String>,
    author: Option<String>,
    homepage: Option<String>,
    ecosystem: Option<DatEcosystem>,
    variant: Option<NoIntroVariant>,
    content_selection: ContentSelectionPolicy,
    content: DatContentSummary,
    games: Vec<DatGameEntry>,
}

/// How many listed files the catalogues kept for one check may hold together.
/// Past it a catalogue is read again for each block, as before, so that a
/// system with very large lists does not fill the memory.
const KEPT_CATALOGUE_ROMS: usize = 400_000;

#[derive(Default)]
struct KeptCatalogues {
    by_path: std::collections::HashMap<PathBuf, std::rc::Rc<PreparedCatalogue>>,
    roms: usize,
    /// Time spent preparing catalogues since this was last asked, and how
    /// much of it went to ones that are not kept and cost it again each time.
    preparing: Duration,
    preparing_again: Duration,
}

#[cfg(test)]
thread_local! {
    /// A test's own [`KEPT_CATALOGUE_ROMS`].
    pub(crate) static KEPT_ROMS_FOR_TEST: std::cell::Cell<usize> =
        const { std::cell::Cell::new(KEPT_CATALOGUE_ROMS) };
}

#[cfg(test)]
fn kept_catalogue_roms() -> usize {
    KEPT_ROMS_FOR_TEST.get()
}

#[cfg(not(test))]
fn kept_catalogue_roms() -> usize {
    KEPT_CATALOGUE_ROMS
}

thread_local! {
    static KEPT: std::cell::RefCell<Option<KeptCatalogues>> = const { std::cell::RefCell::new(None) };
}

/// While this is alive, the audits of this thread prepare each catalogue once
/// and use it again for the next files. Only for a run whose catalogues are
/// its own private copies, which nothing changes under it.
pub(crate) struct KeepingCatalogues(());

impl KeepingCatalogues {
    pub(crate) fn begin() -> Self {
        KEPT.with_borrow_mut(|kept| *kept = Some(KeptCatalogues::default()));
        Self(())
    }

    /// Nothing prepared so far is used again.
    pub(crate) fn forget(&self) {
        KEPT.with_borrow_mut(|kept| {
            if let Some(kept) = kept {
                kept.by_path.clear();
                kept.roms = 0;
            }
        });
    }

    /// How long catalogues were prepared since this was last asked: all of
    /// it, and the part that the next files will cost again.
    pub(crate) fn take_preparing(&self) -> (Duration, Duration) {
        KEPT.with_borrow_mut(|kept| {
            kept.as_mut().map_or_else(Default::default, |kept| {
                (
                    std::mem::take(&mut kept.preparing),
                    std::mem::take(&mut kept.preparing_again),
                )
            })
        })
    }
}

impl Drop for KeepingCatalogues {
    fn drop(&mut self) {
        KEPT.with_borrow_mut(|kept| *kept = None);
    }
}

/// [`prepare_catalogue`], or what it gave earlier in this run.
fn prepared_catalogue(
    request: &DatAuditRequest,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<std::rc::Rc<PreparedCatalogue>, DatAuditError> {
    let may_keep = request.dat_kind == DatSourceKind::File && request.policy.is_none();
    if may_keep
        && let Some(kept) = KEPT.with_borrow(|kept| {
            kept.as_ref()
                .and_then(|kept| kept.by_path.get(&request.dat_path).cloned())
        })
    {
        return Ok(kept);
    }
    let began = std::time::Instant::now();
    let prepared = std::rc::Rc::new(prepare_catalogue(request, cancel, on_progress)?);
    let took = began.elapsed();
    KEPT.with_borrow_mut(|kept| {
        let Some(kept) = kept else { return };
        kept.preparing += took;
        if may_keep && kept.roms.saturating_add(prepared.roms) <= kept_catalogue_roms() {
            kept.roms += prepared.roms;
            kept.by_path
                .insert(request.dat_path.clone(), prepared.clone());
        } else {
            kept.preparing_again += took;
        }
    });
    Ok(prepared)
}

fn prepare_catalogue(
    request: &DatAuditRequest,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<PreparedCatalogue, DatAuditError> {
    // ---- 1. Read the catalogue ------------------------------------------
    let dat_files = match request.dat_kind {
        DatSourceKind::File => {
            validation::validate_dat_path(&request.dat_path, DatSourceKind::File)
                .map_err(|refusal| DatAuditError::DatPath(refusal.detail()))?;
            vec![request.dat_path.clone()]
        }
        DatSourceKind::Folder => {
            validation::discover_dat_files(&request.dat_path)
                .map_err(|refusal| DatAuditError::DatPath(refusal.detail()))?
                .files
        }
    };

    if dat_files.is_empty() {
        return Err(DatAuditError::NoCatalogue(
            "the source contains no DAT files".to_string(),
        ));
    }

    let mut catalogue_names = Vec::new();
    let mut unreadable_catalogues = Vec::new();
    let mut merged: Option<ParsedDat> = None;
    // One packing policy per DAT file that parsed - resolved to a single
    // effective policy below, once every file in this source has been
    // read. Kept separate from `merged.source.packing_policy` because a
    // folder source can merge several DAT files, and this crate must
    // never silently pick one of several declared policies (see
    // `DatAuditError::ConflictingPackingPolicy`).
    let mut packing_policies: Vec<DatPackingPolicy> = Vec::new();
    let mut catalogue_sha256 = None;
    let mut catalogue_inventory = None;

    for path in &dat_files {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        let file_name = file_name_of(path);
        on_progress(DatAuditProgress::ReadingCatalogue {
            file_name: file_name.clone(),
        });
        let parsed = if request.dat_kind == DatSourceKind::File {
            crate::dat::parsers::parse_dat_file_bound(path, request.limits)
                .map(|(parsed, sha256)| (parsed, Some(sha256)))
        } else {
            parse_dat_file(path, request.limits).map(|parsed| (parsed, None))
        };
        match parsed {
            Ok((parsed, sha256)) => {
                if sha256.is_some()
                    && !parsed.warnings.iter().any(|warning| {
                        warning.severity == crate::dat::parser::DiagnosticSeverity::Error
                    })
                {
                    catalogue_inventory = Some(
                        crate::dat::expected_inventory::project_expected_dat_inventory(
                            &parsed.dat.games,
                        ),
                    );
                }
                catalogue_sha256 = sha256;
                catalogue_names.push(
                    parsed
                        .dat
                        .source
                        .name
                        .clone()
                        .unwrap_or_else(|| file_name.clone()),
                );
                packing_policies.push(parsed.dat.source.packing_policy.clone());
                match merged.as_mut() {
                    // Several DAT files in one folder source become one index:
                    // the user registered the folder as a single source, so a
                    // file matching any catalogue in it is a match for the
                    // source. Collisions between them are not hidden - the
                    // index keeps every candidate, and the audit reports the
                    // multiple-candidate verdicts it already has for that.
                    Some(target) => {
                        target.games.extend(parsed.dat.games);
                        target.source.entry_count = target
                            .source
                            .entry_count
                            .saturating_add(parsed.dat.source.entry_count);
                        target.source.rom_count = target
                            .source
                            .rom_count
                            .saturating_add(parsed.dat.source.rom_count);
                    }
                    None => merged = Some(parsed.dat),
                }
            }
            Err(error) => {
                unreadable_catalogues.push(format!("{file_name}: {error}"));
            }
        }
    }

    // Resolve one effective packing policy for the whole source, failing
    // closed rather than guessing - see requirement 4 of this feature's
    // design: unknown or conflicting packing metadata must never be
    // silently treated as `Standard` (or any other policy).
    let effective_packing_policy = match packing_policies.split_first() {
        None => DatPackingPolicy::Standard,
        Some((first, rest)) => {
            if rest.iter().all(|policy| policy == first) {
                first.clone()
            } else {
                return Err(DatAuditError::ConflictingPackingPolicy);
            }
        }
    };
    if let DatPackingPolicy::Unrecognized(value) = &effective_packing_policy {
        return Err(DatAuditError::UnrecognizedPackingPolicy(value.clone()));
    }

    let Some(mut catalogue) = merged else {
        return Err(DatAuditError::NoCatalogue(unreadable_catalogues.join("; ")));
    };

    let index = DatIndex::build(&catalogue);
    let disk_index = DatDiskIndex::build(&catalogue);
    let catalogue_entries = catalogue.source.entry_count;
    let catalogue_roms = catalogue.source.rom_count;
    // Carried straight from the header of the first DAT file this source
    // parsed - never reparsed, never guessed. For a folder source merging
    // several DAT files, this is deliberately the first file's header only:
    // `entry_count`/`rom_count` above are summed across every file, but a
    // revision/provider string is not meaningfully summable, and showing the
    // first is more honest than blending several into one string.
    let catalogue_version = catalogue.source.version.clone();
    let catalogue_author = catalogue.source.author.clone();
    let catalogue_homepage = catalogue.source.homepage.clone();
    let catalogue_ecosystem = Some(catalogue.source.ecosystem);
    let catalogue_variant = no_intro_variant_for_catalogue(&catalogue);
    let content_selection = request
        .policy
        .as_ref()
        .map(|policy| policy.content_selection)
        .unwrap_or(ContentSelectionPolicy::AllEntries);
    let catalogue_content = summarize(&catalogue.games, content_selection);
    // Always retained now, not just when a policy is supplied: this is the
    // exact parsed instance `index` (above) was built from, and
    // `audit_archives` below binds `dat::set`'s completeness classification
    // to this same instance rather than letting anything reparse the DAT
    // file independently - see `dat::set`'s "Runtime DAT binding" doc. The
    // policy-ranking path further down reads the identical `Vec`, not a
    // second copy.
    let catalogue_games = std::mem::take(&mut catalogue.games);
    drop(catalogue);
    Ok(PreparedCatalogue {
        names: catalogue_names,
        unreadable: unreadable_catalogues,
        sha256: catalogue_sha256,
        inventory: catalogue_inventory,
        packing_policy: effective_packing_policy,
        index,
        disk_index,
        entries: catalogue_entries,
        roms: catalogue_roms,
        version: catalogue_version,
        author: catalogue_author,
        homepage: catalogue_homepage,
        ecosystem: catalogue_ecosystem,
        variant: catalogue_variant,
        content_selection,
        content: catalogue_content,
        games: catalogue_games,
    })
}

/// As [`run_dat_audit_with_cache`], but the caller chooses the candidate
/// population: [`AuditTargets::FolderWalk`] walks the scan folder (skipping
/// known support files), [`AuditTargets::Catalogue`] verifies exactly the
/// supplied catalogue game units. See [`super::audit_targets`].
pub fn run_dat_audit_with_targets(
    request: &DatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    cache_config: AuditCacheConfig,
    targets: &AuditTargets,
) -> Result<DatAuditOutcome, DatAuditError> {
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }

    // ---- 1. Read the catalogue (or take the one this run prepared) -------
    let prepared = prepared_catalogue(request, cancel, on_progress)?;
    let index = &prepared.index;
    let disk_index = &prepared.disk_index;
    let catalogue_games = &prepared.games;
    let effective_packing_policy = prepared.packing_policy.clone();
    let content_selection = prepared.content_selection;
    let catalogue_content = prepared.content;
    let catalogue_names = prepared.names.clone();
    let unreadable_catalogues = prepared.unreadable.clone();
    let catalogue_sha256 = prepared.sha256.clone();
    let catalogue_inventory = prepared.inventory.clone();
    let catalogue_entries = prepared.entries;
    let catalogue_roms = prepared.roms;
    let catalogue_version = prepared.version.clone();
    let catalogue_author = prepared.author.clone();
    let catalogue_homepage = prepared.homepage.clone();
    let catalogue_ecosystem = prepared.ecosystem;
    let catalogue_variant = prepared.variant;

    on_progress(DatAuditProgress::CatalogueReady {
        entries: catalogue_entries,
        roms: catalogue_roms,
    });

    // ---- 2-3. Walk and hash once ----------------------------------------
    let mut cache = AuditHashCache::from_config(&cache_config);
    // An `.rvz` is compared by the disc inside it (see `dat::rvz_disc`).
    let rvz_discs = crate::dat::rvz_disc::lists_discs(catalogue_games);
    let hashed = collect_loose_file_evidence(
        &request.scan_root,
        targets,
        trusted,
        cancel,
        on_progress,
        true,
        rvz_discs,
        &mut cache,
    )?;
    let population = hashed.population;
    let scan = hashed.scan;
    let known = hashed.known;
    let mut unhashed = hashed.unhashed;
    let bytes_hashed = hashed.bytes_hashed;
    let fingerprints = hashed.fingerprints;

    // ---- 3.5 CHD disk evidence --------------------------------------------
    // Deliberately not folded into step 3's loop: a CHD's DAT identity is its
    // header's `overall_sha1` field, not a hash of the `.chd` file's own
    // bytes, so this reads a bounded header instead of hashing the file. See
    // `dat::disk_audit`'s module doc for why this never touches `DatIndex`
    // (the ROM hash index) or `KnownFileEvidence`/`audit_one`.
    let mut disk_evidence: Vec<DatDiskAudit> = Vec::new();
    for path in scan
        .files
        .iter()
        .filter(|path| path.to_str().is_some() && is_chd_path(path))
    {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        disk_evidence.push(audit_chd_disk(path, trusted, disk_index));
    }
    // Mirrors `ArchivePassCompletion`: either an intentional ceiling
    // (`truncated`) or a silent traversal error (`!scan_complete` - an
    // unreadable directory, a directory-entry read failure, or a
    // `file_type()` failure) means some required disk's true presence is
    // unknown, so a set that actually declares one cannot be safely called
    // `Complete` (R8 for disks, scoped per-set - see `dat::set`'s "R9" doc).
    // An encoding refusal also leaves presence unobserved. In particular,
    // skipped CHDs/archives cannot prove a disk or provider is missing.
    let disk_scan_complete = !scan.truncated
        && scan.scan_complete
        && !unhashed
            .iter()
            .any(|item| item.code == "non-utf8-source-path");

    // ---- 4. Compare ------------------------------------------------------
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    on_progress(DatAuditProgress::Comparing { files: known.len() });
    // RAR outer hashes are retained in `known_hashes` as the freshness
    // baseline for safe member projection, but are never treated as loose
    // DAT ROM evidence. This preserves the archive trust boundary.
    let report_known = if effective_packing_policy == DatPackingPolicy::FileOnly {
        known.clone()
    } else {
        known
            .iter()
            .filter(|evidence| !is_rar_path(Path::new(&evidence.filepath)))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut report = audit_files(&report_known, index);
    // S03-05 for the one-catalogue audit, which is what library verification
    // saves and the name review plans from. Same verified-header rules as the
    // combined audit; only a file that matched nothing is looked at again.
    let header_matches = match_one_catalogue_after_header_removal(
        &mut report.entries,
        &fingerprints,
        index,
        request.platform.as_deref(),
        trusted,
        cancel,
        &mut unhashed,
    );
    unhashed.extend(match_raw_disks_with_dim_images(
        &mut report.entries,
        &known,
        &fingerprints,
        index,
        request.platform.as_deref(),
        trusted,
        cancel,
    ));
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    // A CHD CD image against a Redump catalogue: every track is hashed as
    // Redump hashed its `.bin` and the disc is judged as a whole (see
    // `dat::chd_track_audit`). Other catalogues identify a CHD by its header
    // (step 3.5), never by these track hashes.
    let mut chd_known = std::collections::BTreeMap::new();
    // Joined to the report only after the content and policy notes, which
    // pair report entries with `known` evidence by position.
    let mut chd_entries = Vec::new();
    let redump = catalogue_ecosystem == Some(DatEcosystem::Redump);
    if redump || rvz_discs || crate::dat::chd_track_audit::lists_disc_files(catalogue_games) {
        let chds: Vec<&PathBuf> = scan
            .files
            .iter()
            .filter(|path| {
                path.to_str().is_some()
                    && (is_chd_path(path) || (rvz_discs && crate::dat::rvz_disc::is_rvz(path)))
            })
            .collect();
        for (at, path) in chds.iter().enumerate() {
            on_progress(DatAuditProgress::Hashing {
                index: at + 1,
                total: chds.len(),
                file_name: file_name_of(path),
            });
            let audit = if redump && is_chd_path(path) {
                crate::dat::chd_track_audit::audit_chd_tracks
            } else {
                crate::dat::chd_track_audit::audit_chd_files
            };
            let judged = audit(
                path,
                trusted,
                catalogue_games,
                index,
                cancel,
                // Screening (a run-private hash cache) may reuse a recent read
                // of the same unchanged disc; every other run reads it afresh.
                matches!(cache_config, AuditCacheConfig::At(_)),
            )
            .map_err(|_| DatAuditError::Cancelled)?;
            let local_path = path.to_string_lossy().into_owned();
            if judged.not_read && !unhashed.iter().any(|known| known.path == local_path) {
                unhashed.push(UnhashedFile {
                    detail: "the disc could not be read completely; it is read again later".into(),
                    ..crate::dat::dim_contents::not_read_again(path)
                });
            }
            chd_entries.push(AuditEntry {
                local_path: local_path.clone(),
                local_filename: file_name_of(path),
                verdict: judged.verdict,
            });
            if let Some(hashes) = judged.hashes {
                chd_known.insert(local_path, hashes);
            }
        }
        crate::dat::chd_track_audit::save_kept_reads();
    }
    // `forcepacking="fileonly"` (see `DatPackingPolicy::FileOnly`): the
    // archive file itself is the hashed DAT item, already matched above
    // through `known`/`report` (loose-file evidence already includes each
    // ZIP/7z outer file's own whole-file hash - see
    // `collect_loose_file_evidence`'s `include_archive_outers = true` a
    // few lines up). Member enumeration must never run for this policy -
    // not merely "no matches expected", but actually skipped, so a
    // fileonly archive's members are never opened for identity/audit
    // matching at all.
    let (archives, archive_bytes_hashed, mut sets) =
        if effective_packing_policy == DatPackingPolicy::FileOnly {
            (Vec::new(), 0_u64, Vec::new())
        } else {
            audit_archives(
                &scan.files,
                trusted,
                cancel,
                index,
                &disk_evidence,
                disk_scan_complete,
                catalogue_games,
                &request.source_id,
            )?
        };

    let mut archives = archives;
    let mut normalized = match_zip_members_after_header_removal(
        &mut archives,
        index,
        request.platform.as_deref(),
        trusted,
        cancel,
    );
    normalized.extend(match_zipped_raw_disks_with_dim_images(
        &mut archives,
        index,
        request.platform.as_deref(),
        trusted,
        cancel,
        &mut unhashed,
    ));
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    // Set resolutions were classified from the whole-member verdicts; an
    // archive whose members changed must be reclassified, or an incomplete
    // multi-ROM set would have no (partial) resolution to block projection.
    for archive in archives
        .iter()
        .filter(|a| normalized.contains(&a.archive_path))
    {
        sets.retain(|set| set.archive_path != archive.archive_path);
        sets.extend(classify_archive_sets(
            archive,
            &disk_evidence,
            disk_scan_complete,
            catalogue_games,
            &request.source_id,
        ));
    }

    // Disk-only sets (a game declaring `<disk>`s and zero `<rom>`s) are never
    // reached through the per-archive ROM-evidence path above, so classify
    // them once from the run-wide CHD evidence through the same classifier.
    sets.extend(classify_disk_only_sets(
        &disk_evidence,
        disk_scan_complete,
        catalogue_games,
        &request.source_id,
    ));

    // ---- 4b. Resolve dependencies (Stage 2d) -----------------------------
    // Runs only now, because a dependency is satisfied by evidence that may
    // live in a completely different archive than the set it belongs to -
    // a clone's borrowed ROM sits in the parent's archive, a device's ROMs in
    // the device's, a delta CHD's parent in any `.chd` under the scan root.
    // Resolving during the archive walk would mean answering "is the provider
    // present?" before the provider had been looked at.
    //
    // `collection_scan_complete` is the switch that stops this stage
    // asserting an absence it could not have observed: any ceiling, traversal
    // error, or unfinished archive pass turns every "not found anywhere"
    // conclusion into `EvidenceUnavailable` instead of `Missing`. Positive
    // verifications are unaffected, so this can only ever weaken a negative.
    let collection_scan_complete = disk_scan_complete
        && archives
            .iter()
            .all(|archive| matches!(archive.completion, ArchivePassCompletion::Complete));
    let dependency_evidence = CollectionEvidence::build(
        &archives,
        &disk_evidence,
        catalogue_games,
        collection_scan_complete,
    );
    // Downgrade-only: this can preserve or weaken a set's state, never
    // promote one. See `dat::dependency::apply_dependency_state`.
    resolve_collection(&mut sets, catalogue_games, &dependency_evidence);

    // An exact whole-file checksum on a `.lha`/`.lzh` is strong evidence of
    // which bytes the file holds, not proof that the package is safely
    // understood. Same rule as the combined audit (`unaccounted_lha_paths`):
    // when the bounded LHA pass does not account for the package, a
    // hash-based match loses authority. The outer hashes stay in
    // `known_hashes` and the reason stays visible in `archives` (completion and
    // member statuses); nothing claims the contents were member-verified.
    // `forcepacking="fileonly"` never opens members, so it has no pass to ask.
    let unaccounted = unaccounted_lha_paths(&archives);
    if !unaccounted.is_empty() {
        for entry in &mut report.entries {
            if unaccounted.contains(Path::new(&entry.local_path))
                && matches!(
                    entry.verdict,
                    AuditVerdict::Exact { .. }
                        | AuditVerdict::ExactMultipleCandidates { .. }
                        | AuditVerdict::Probable { .. }
                        | AuditVerdict::ProbableMultipleCandidates { .. }
                )
            {
                entry.verdict = AuditVerdict::NoUsableEvidence;
            }
        }
        report.summary = combined_summary(&report.entries);
    }

    withhold_unexamined_archive_negatives(&mut report.entries, &archives);
    report.summary = combined_summary(&report.entries);
    let loose_discs = audit_loose_cue_discs(
        &report,
        &known,
        &fingerprints,
        index,
        catalogue_games,
        &request.source_id,
    );
    let content_matches = annotate_content_matches(&report, &known, index, content_selection);

    // ---- 5. Annotate multi-candidate verdicts with the policy -------------
    // The policy only *ranks already valid candidates*: the audit's verdicts
    // are untouched, and a preference note is added exactly for the files
    // whose cryptographic hash matched several catalogue entries.
    let policy = request.policy.as_ref().map(|policy| {
        annotate_with_policy(
            &report,
            &known,
            index,
            catalogue_games,
            policy,
            &request.source_id,
        )
    });
    if !chd_entries.is_empty() {
        report.entries.extend(chd_entries);
        report.summary = combined_summary(&report.entries);
    }

    let downloaded_disks = super::super::dim_contents::is_x68000(request.platform.as_deref())
        .then(|| {
            super::super::dim_contents::DownloadedDisks::recorded(
                &request.dat_path,
                catalogue_sha256.as_deref()?,
            )
        })
        .flatten();
    let outcome = DatAuditOutcome {
        source_id: request.source_id.clone(),
        source_display_name: request.source_display_name.clone(),
        dat_path: request.dat_path.to_string_lossy().into_owned(),
        scan_root: request.scan_root.to_string_lossy().into_owned(),
        catalogue_names,
        catalogue_entries,
        catalogue_roms,
        population,
        catalogue_version,
        catalogue_sha256,
        catalogue_inventory,
        catalogue_author,
        catalogue_homepage,
        catalogue_ecosystem,
        downloaded_disks,
        catalogue_variant,
        content: DatAuditContentOutcome {
            selection: content_selection,
            catalogue: catalogue_content,
            matches: content_matches,
        },
        unreadable_catalogues,
        files_scanned: scan.files.len(),
        truncated: scan.truncated,
        report,
        evidence_sources: Vec::new(),
        archives,
        sets,
        unhashed,
        bytes_hashed,
        archive_bytes_hashed,
        policy,
        platform: request.platform.clone(),
        cache: {
            let _ = cache.save();
            cache.metrics.clone()
        },
        known_hashes: {
            let mut known_hashes = known_hashes_by_path(&known, &fingerprints);
            for (path, header_match) in header_matches {
                if let Some(hashes) = known_hashes.get_mut(&path) {
                    hashes.header_removal = Some(header_match);
                }
            }
            known_hashes.extend(chd_known);
            known_hashes
        },
        loose_discs,
    };
    Ok(outcome)
}

/// S03-05 for ZIP members, under the same rules as loose files: only a
/// hash-complete, non-nested member of a completely examined ZIP whose verdict
/// is `NotInDat` and whose extension belongs to the header platform is
/// re-read (privately, in memory, selected by its audited name, size, SHA-1
/// and CRC32) and compared by the bytes after its verified header. The
/// member's whole headered hashes stay its evidence; the verdict's algorithm
/// says the header was ignored. Several candidates become `Ambiguous`.
fn match_zip_members_after_header_removal(
    archives: &mut [DatArchiveAudit],
    index: &DatIndex,
    platform: Option<&str>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> std::collections::HashSet<PathBuf> {
    use crate::dat::header_match::{
        HeaderHashOutcome, extension_fits_kind, hash_zip_member_after_header,
        header_kind_for_platform, headerless_algorithm_label,
    };
    let mut normalized = std::collections::HashSet::new();
    let Some(kind) = platform.and_then(header_kind_for_platform) else {
        return normalized;
    };
    for archive in archives.iter_mut() {
        if archive.format != "zip" || !matches!(archive.completion, ArchivePassCompletion::Complete)
        {
            continue;
        }
        for member in archive.members.iter_mut() {
            if cancelled(cancel) {
                return normalized;
            }
            if !matches!(member.verdict, Some(AuditVerdict::NotInDat))
                || member.evidence.is_nested_archive
                || !member.evidence.is_hash_complete()
                || !extension_fits_kind(Path::new(&member.evidence.member_name_display), kind)
            {
                continue;
            }
            let (Some(hashes), Ok(name)) = (
                member.evidence.hashes.as_ref(),
                std::str::from_utf8(&member.evidence.member_name_raw),
            ) else {
                continue;
            };
            let HeaderHashOutcome::Hashed(header_match) = hash_zip_member_after_header(
                &archive.archive_path,
                name,
                hashes,
                member.evidence.logical_size,
                trusted,
                cancel,
                kind,
            ) else {
                continue;
            };
            let headerless =
                KnownFileEvidence::new(archive.archive_path.to_string_lossy().into_owned(), name)
                    .with_size(header_match.headerless_size)
                    .with_crc32(header_match.headerless_crc32.clone())
                    .with_md5(header_match.headerless_md5.clone())
                    .with_sha1(header_match.headerless_sha1.clone());
            let headerless_verdict = audit_one(&headerless, index);
            let headerless_refs = matched_refs_for_verdict(&headerless_verdict, &headerless, index);
            member.verdict = match headerless_verdict {
                AuditVerdict::Exact {
                    game_name,
                    rom_name,
                    algorithm,
                } => Some(AuditVerdict::Exact {
                    game_name,
                    rom_name,
                    algorithm: headerless_algorithm_label(algorithm),
                }),
                AuditVerdict::Ambiguous { detail } => Some(AuditVerdict::Ambiguous {
                    detail: format!("after header removal: {detail}"),
                }),
                AuditVerdict::ExactMultipleCandidates {
                    count, game_names, ..
                } => Some(AuditVerdict::Ambiguous {
                    detail: format!(
                        "after header removal: {count} catalogue entries match ({})",
                        game_names.join(", ")
                    ),
                }),
                _ => continue,
            };
            // Positional refs come from the headerless lookup, so set
            // classification sees the same slots the verdict names.
            member.matched_refs = headerless_refs;
            normalized.insert(archive.archive_path.clone());
        }
    }
    normalized
}

/// Raw X68000 disks that matched nothing, compared as the DIM image the
/// catalogue lists (see [`crate::dat::dim_contents`]).
fn match_raw_disks_with_dim_images(
    entries: &mut [AuditEntry],
    known: &[KnownFileEvidence],
    fingerprints: &std::collections::BTreeMap<
        String,
        crate::identity_source::hashing::FileFingerprint,
    >,
    index: &DatIndex,
    platform: Option<&str>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Vec<UnhashedFile> {
    use crate::dat::dim_contents::{compare, is_x68000, not_read_again, raw_disk_name, read_file};
    let mut unread = Vec::new();
    if !is_x68000(platform) {
        return unread;
    }
    let known: std::collections::HashMap<&str, &KnownFileEvidence> = known
        .iter()
        .map(|evidence| (evidence.filepath.as_str(), evidence))
        .collect();
    for entry in entries.iter_mut() {
        if cancelled(cancel) {
            return unread;
        }
        let path = Path::new(&entry.local_path);
        if !matches!(entry.verdict, AuditVerdict::NotInDat) || !raw_disk_name(path) {
            continue;
        }
        let (Some(evidence), Some(fingerprint)) = (
            known.get(entry.local_path.as_str()),
            fingerprints.get(&entry.local_path),
        ) else {
            continue;
        };
        let (Some(size), Some(crc32)) = (evidence.size_bytes, evidence.crc32.as_deref()) else {
            continue;
        };
        if let Some((verdict, _)) = compare(path, size, crc32, index, |hashes| {
            read_file(path, trusted, cancel, fingerprint, hashes)
        }) {
            if matches!(verdict, AuditVerdict::NoUsableEvidence) {
                unread.push(not_read_again(path));
            }
            entry.verdict = verdict;
        }
    }
    unread
}

/// The same for the disks inside ZIP archives, streamed in memory. Returns
/// the archives whose members changed; `unread` gets the ones with a disk that
/// could not be read again.
fn match_zipped_raw_disks_with_dim_images(
    archives: &mut [DatArchiveAudit],
    index: &DatIndex,
    platform: Option<&str>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    unread: &mut Vec<UnhashedFile>,
) -> std::collections::HashSet<PathBuf> {
    use crate::dat::archive::limits::ArchiveLimits;
    use crate::dat::archive::zip::{ZipMemberRequest, stream_zip_member_into};
    use crate::dat::dim_contents::{compare, is_x68000, not_read_again};
    let mut changed = std::collections::HashSet::new();
    if !is_x68000(platform) {
        return changed;
    }
    for archive in archives.iter_mut() {
        if archive.format != "zip" || !matches!(archive.completion, ArchivePassCompletion::Complete)
        {
            continue;
        }
        for member in archive.members.iter_mut() {
            if cancelled(cancel) {
                return changed;
            }
            if !matches!(member.verdict, Some(AuditVerdict::NotInDat))
                || member.evidence.is_nested_archive
                || !member.evidence.is_hash_complete()
            {
                continue;
            }
            let (Some(hashes), Ok(name)) = (
                member.evidence.hashes.as_ref(),
                std::str::from_utf8(&member.evidence.member_name_raw),
            ) else {
                continue;
            };
            let size = member.evidence.logical_size;
            let request = ZipMemberRequest {
                member_name: Some(name.to_string()),
                require_exact_name: true,
                size_bytes: Some(size),
                sha1: Some(hashes.sha1.clone()),
                crc32: Some(hashes.crc32.clone()),
            };
            let found = compare(Path::new(name), size, &hashes.crc32, index, |with_header| {
                stream_zip_member_into(
                    &archive.archive_path,
                    trusted,
                    &ArchiveLimits::default(),
                    cancel,
                    &request,
                    with_header,
                )
                .is_ok()
            });
            if let Some((verdict, evidence)) = found {
                if matches!(verdict, AuditVerdict::NoUsableEvidence) {
                    let failed = not_read_again(&archive.archive_path);
                    if !unread.contains(&failed) {
                        unread.push(failed);
                    }
                }
                member.matched_refs = matched_refs_for_verdict(&verdict, &evidence, index);
                member.verdict = Some(verdict);
                changed.insert(archive.archive_path.clone());
            }
        }
    }
    changed
}

/// A file whose second read, for the bytes after its header, failed.
fn header_not_read_again(path: &Path) -> UnhashedFile {
    UnhashedFile {
        detail: "the game could not be read again to compare it without its header; it is read \
                 again later"
            .into(),
        ..crate::dat::dim_contents::not_read_again(path)
    }
}

/// S03-05 for one catalogue. `platform` is the request's platform: the
/// catalogue's assigned system, or the system library verification proved
/// from the catalogue's own header. Without one, or for a platform with no
/// header transform, nothing is looked at. A single exact headerless match
/// becomes `Exact` with a "... after header removal" algorithm; several
/// candidates become `Ambiguous`; anything else leaves the verdict alone.
fn match_one_catalogue_after_header_removal(
    entries: &mut [AuditEntry],
    fingerprints: &std::collections::BTreeMap<
        String,
        crate::identity_source::hashing::FileFingerprint,
    >,
    index: &DatIndex,
    platform: Option<&str>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    unread: &mut Vec<UnhashedFile>,
) -> std::collections::BTreeMap<String, crate::dat::header_match::HeaderRemovalMatch> {
    use crate::dat::header_match::{
        HeaderHashOutcome, extension_fits_kind, hash_after_header, header_kind_for_platform,
        headerless_algorithm_label,
    };
    let mut matches = std::collections::BTreeMap::new();
    let Some(kind) = platform.and_then(header_kind_for_platform) else {
        return matches;
    };
    for entry in entries.iter_mut() {
        if cancelled(cancel) {
            break;
        }
        if !matches!(entry.verdict, AuditVerdict::NotInDat) {
            continue;
        }
        let path = Path::new(&entry.local_path);
        if !extension_fits_kind(path, kind) {
            continue;
        }
        let Some(fingerprint) = fingerprints.get(&entry.local_path) else {
            continue;
        };
        let header_match = match hash_after_header(path, trusted, cancel, kind, fingerprint) {
            HeaderHashOutcome::Hashed(found) => found,
            HeaderHashOutcome::Rejected(_) => continue,
            HeaderHashOutcome::Refused => {
                // Not read is not "in no catalogue".
                entry.verdict = AuditVerdict::NoUsableEvidence;
                unread.push(header_not_read_again(path));
                continue;
            }
        };
        let headerless = KnownFileEvidence::new(entry.local_path.clone(), &entry.local_filename)
            .with_size(header_match.headerless_size)
            .with_crc32(header_match.headerless_crc32.clone())
            .with_md5(header_match.headerless_md5.clone())
            .with_sha1(header_match.headerless_sha1.clone());
        match audit_one(&headerless, index) {
            AuditVerdict::Exact {
                game_name,
                rom_name,
                algorithm,
            } => {
                entry.verdict = AuditVerdict::Exact {
                    game_name,
                    rom_name,
                    algorithm: headerless_algorithm_label(algorithm),
                };
                matches.insert(entry.local_path.clone(), header_match);
            }
            AuditVerdict::Ambiguous { detail } => {
                entry.verdict = AuditVerdict::Ambiguous {
                    detail: format!("after header removal: {detail}"),
                };
            }
            AuditVerdict::ExactMultipleCandidates {
                count, game_names, ..
            } => {
                entry.verdict = AuditVerdict::Ambiguous {
                    detail: format!(
                        "after header removal: {count} catalogue entries match ({})",
                        game_names.join(", ")
                    ),
                };
            }
            _ => {}
        }
    }
    matches
}

/// The one shared local scan/hash pass used by both one-catalogue and
/// combined-catalogue audits. It deliberately excludes CHD and RAR outer
/// bytes from loose-ROM evidence for the same reasons documented in
/// [`run_dat_audit`]: those formats have their own bounded evidence paths and
/// must not gain a coincidental raw-container match. Combined audits also
/// keep ZIP/7z outer bytes out until their member/set rules can merge several
/// catalogues safely. A `.lha` is deliberately different: established
/// WHDLoad catalogues such as the Retroplay-derived ClrMamePro DAT record the
/// complete LHA package's size and cryptographic checksums. Its outer bytes
/// are therefore valid catalogue evidence, provided a bounded LHA pass later
/// confirms that the exact package is structurally safe. ZIP/7z outer files
/// remain visible as unhashed, non-actionable report rows rather than
/// disappearing from the result.
struct HashedLocalScan {
    population: super::audit_targets::AuditPopulation,
    scan: LocalScan,
    known: Vec<KnownFileEvidence>,
    unhashed: Vec<UnhashedFile>,
    bytes_hashed: u64,
    /// The fingerprint each hashed file had while it was read (a cache hit is
    /// observed as it is used), keyed like `KnownFileEvidence::filepath`.
    fingerprints:
        std::collections::BTreeMap<String, crate::identity_source::hashing::FileFingerprint>,
}

#[allow(clippy::too_many_arguments)]
fn collect_loose_file_evidence(
    scan_root: &Path,
    targets: &AuditTargets,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    include_archive_outers: bool,
    // `.rvz` files are left to the check of the disc inside them.
    rvz_discs: bool,
    cache: &mut AuditHashCache,
) -> Result<HashedLocalScan, DatAuditError> {
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    let (mut scan, mut population) = match targets {
        AuditTargets::FolderWalk
        | AuditTargets::FolderWalkGamesOnly
        | AuditTargets::FolderWalkGamesOnlyWithRemote(_) => {
            let skip_support = !matches!(targets, AuditTargets::FolderWalk);
            let scan = scan_local_files(scan_root, cancel, on_progress, skip_support)?;
            let population = AuditPopulation {
                basis: AuditPopulationBasis::FolderWalk,
                support_files_skipped: scan.support_files_skipped,
                ..AuditPopulation::default()
            };
            (scan, population)
        }
        AuditTargets::Catalogue(catalogue) => {
            on_progress(DatAuditProgress::Scanning {
                files_found: catalogue.files.len(),
                current_dir: None,
            });
            // The population is defined by the catalogue, so the "walk" is
            // complete by construction and nothing was cut off by a ceiling.
            let scan = LocalScan {
                files: catalogue.files.clone(),
                support_files_skipped: 0,
                truncated: false,
                scan_complete: true,
            };
            let population = AuditPopulation {
                basis: AuditPopulationBasis::Catalogue,
                catalogue_rows: catalogue.catalogue_rows,
                catalogue_rows_unavailable: catalogue.catalogue_rows_unavailable,
                companion_files: catalogue.companion_files,
                ..AuditPopulation::default()
            };
            (scan, population)
        }
    };
    // A check of many files never reads network or archive-mounted storage
    // by itself. One file the person pointed at is their own choice.
    let remote = match targets {
        AuditTargets::Catalogue(catalogue) => catalogue.remote.clone(),
        _ if scan_root.is_file() => RemoteFiles::Read,
        AuditTargets::FolderWalkGamesOnlyWithRemote(count) => RemoteFiles::Confirmed(*count),
        AuditTargets::FolderWalk | AuditTargets::FolderWalkGamesOnly => RemoteFiles::Skip,
    };
    if remote != RemoteFiles::Read {
        let (kept, skipped): (Vec<PathBuf>, Vec<PathBuf>) =
            scan.files.iter().cloned().partition(|path| {
                // A disc sheet goes with its tracks: without one of them it
                // could only be judged wrongly.
                remote.allows(path)
                    && crate::catalogue_reconciliation::descriptor_companions(path)
                        .is_none_or(|(_, tracks)| tracks.iter().all(|track| remote.allows(track)))
            });
        let mut count = super::audit_targets::RemoteCount::default();
        for path in &skipped {
            count.add(
                std::fs::metadata(path)
                    .map_or(0, |m| super::audit_targets::read_volume(path, m.len())),
            );
        }
        if remote != RemoteFiles::Confirmed(count) {
            scan.files = kept;
            population.remote_skipped = count.games;
            population.remote_skipped_bytes = count.bytes;
        }
        if population.remote_skipped > 0 {
            // What was not read says nothing about what is missing.
            scan.scan_complete = false;
            if scan.files.is_empty() {
                return Err(DatAuditError::OnlyRemote {
                    files: population.remote_skipped,
                    bytes: population.remote_skipped_bytes,
                });
            }
        }
    }
    if scan.files.is_empty() {
        return Err(DatAuditError::NothingToAudit(match targets {
            AuditTargets::FolderWalk
            | AuditTargets::FolderWalkGamesOnly
            | AuditTargets::FolderWalkGamesOnlyWithRemote(_) => {
                format!("no files were found in {}", scan_root.display())
            }
            AuditTargets::Catalogue(catalogue) => format!(
                "no catalogued games for this platform are available in {} ({} catalogue entries are not on disk). Scan the folder first, or reconnect the drive.",
                scan_root.display(),
                catalogue.catalogue_rows_unavailable
            ),
        }));
    }

    let total = scan.files.len();
    cache.metrics.scanned_candidates = total;
    let mut known = Vec::with_capacity(total);
    let mut unhashed = Vec::new();
    let mut fingerprints = std::collections::BTreeMap::new();
    let mut bytes_hashed = 0_u64;
    for (chunk_start, chunk) in scan_chunks(&scan.files).enumerate() {
        let chunk_start = chunk_start * MAX_SCAN_FILES;
        for (offset, path) in chunk.iter().enumerate() {
            let position = chunk_start + offset;
            if cancelled(cancel) {
                return Err(DatAuditError::Cancelled);
            }
            // Evidence stores paths as UTF-8 strings. Never let a lossy path
            // name a different source object in downstream repair planning.
            if path.to_str().is_none() {
                unhashed.push(UnhashedFile {
                    path: format!("{path:?}"),
                    file_name: file_name_of(path),
                    code: "non-utf8-source-path".to_string(),
                    detail: "non-UTF-8 source path cannot be represented exactly by DAT repair evidence; no repair candidate was created".to_string(),
                });
                continue;
            }
            let defer_container = is_chd_path(path)
                || (rvz_discs && crate::dat::rvz_disc::is_rvz(path))
                || (!include_archive_outers
                    && (is_zip_path(path) || is_sevenz_path(path) || is_rar_path(path)));
            if defer_container {
                let file_name = file_name_of(path);
                if !include_archive_outers {
                    // RAR joined ZIP/7z here once `audit_combined_archives`
                    // gained its own RAR member pass (see that function's doc);
                    // only CHD's dedicated disk-evidence path remains genuinely
                    // unmerged into combined evidence.
                    let detail = if is_zip_path(path) || is_sevenz_path(path) || is_rar_path(path) {
                        "Outer container bytes are not identity evidence; decoded member evidence is checked separately."
                    } else {
                        "Combined evidence does not yet merge this container's specialised identity path; it was left non-actionable."
                    };
                    unhashed.push(UnhashedFile {
                        path: path.to_string_lossy().into_owned(),
                        file_name: file_name.clone(),
                        code: "combined-container-deferred".to_string(),
                        detail: detail.to_string(),
                    });
                    // Retain a physical-file row. With no digest it can reach at
                    // most FilenameOnly and the rename planner never promotes
                    // that weak result to an action.
                    known.push(KnownFileEvidence::new(
                        path.to_string_lossy().into_owned(),
                        file_name,
                    ));
                }
                continue;
            }
            let file_name = file_name_of(path);
            cache.metrics.cache_eligible += 1;
            on_progress(DatAuditProgress::Hashing {
                index: position + 1,
                total,
                file_name: file_name.clone(),
            });
            let evidence = KnownFileEvidence::new(path.to_string_lossy().into_owned(), &file_name);
            // A cache hit counts only when the file was the same object just
            // before and just after the lookup; that bracketing fingerprint is
            // the one recorded for it. Otherwise the file is hashed afresh.
            // The cache entry itself matches only on an identical change
            // time, so a same-size rewrite with a restored mtime misses.
            let before = crate::identity_source::hashing::FileFingerprint::observe(path);
            let hit = cache.lookup(path).filter(|_| {
                before.is_some()
                    && crate::identity_source::hashing::FileFingerprint::observe(path) == before
            });
            match hit {
                Some(hashes) => {
                    if let Some(fingerprint) = before {
                        fingerprints.insert(evidence.filepath.clone(), fingerprint);
                    }
                    known.push(
                        evidence
                            .with_size(hashes.size_bytes)
                            .with_crc32(hashes.crc32)
                            .with_md5(hashes.md5)
                            .with_sha1(hashes.sha1),
                    )
                }
                None => match hash_file_reporting(path, trusted, Some(cancel), &|_| {}) {
                    Ok(hashes) => {
                        fingerprints.insert(evidence.filepath.clone(), hashes.fingerprint.clone());
                        bytes_hashed = bytes_hashed.saturating_add(hashes.bytes_hashed);
                        cache.metrics.files_hashed += 1;
                        cache.insert(
                            path,
                            &hashes.fingerprint,
                            hashes.crc32.clone(),
                            hashes.md5.clone(),
                            hashes.sha1.clone(),
                        );
                        known.push(
                            evidence
                                .with_size(hashes.fingerprint.size_bytes)
                                .with_crc32(hashes.crc32)
                                .with_md5(hashes.md5)
                                .with_sha1(hashes.sha1),
                        );
                    }
                    Err(HashRefusal::Cancelled) => return Err(DatAuditError::Cancelled),
                    Err(refusal) => {
                        unhashed.push(UnhashedFile {
                            path: path.to_string_lossy().into_owned(),
                            file_name,
                            code: refusal.code().to_string(),
                            detail: refusal.detail(),
                        });
                        known.push(evidence);
                    }
                },
            }
        }
    }
    Ok(HashedLocalScan {
        fingerprints,
        population,
        scan,
        known,
        unhashed,
        bytes_hashed,
    })
}

/// Runs one bounded scan/hash pass and compares each resulting evidence object
/// with every supplied catalogue index. Loose files, whole-package LHA
/// evidence, and bounded ZIP/7z member evidence use the same merge rules.
/// CHD, RAR, and archive-set identity stay on their existing dedicated
/// one-catalogue paths until their multi-catalogue merge rules are equally
/// explicit. They are never promoted through a raw container hash here.
pub fn run_combined_dat_audit(
    request: &CombinedDatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<DatAuditOutcome, DatAuditError> {
    run_combined_dat_audit_with_cache(
        request,
        trusted,
        cancel,
        on_progress,
        AuditCacheConfig::convenience_default(),
    )
}

pub fn run_combined_dat_audit_with_cache(
    request: &CombinedDatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    cache_config: AuditCacheConfig,
) -> Result<DatAuditOutcome, DatAuditError> {
    run_combined_dat_audit_with_targets(
        request,
        trusted,
        cancel,
        on_progress,
        cache_config,
        &AuditTargets::FolderWalk,
    )
}

/// Combined-catalogue audit with a caller-chosen candidate population; see
/// [`run_dat_audit_with_targets`].
pub fn run_combined_dat_audit_with_targets(
    request: &CombinedDatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    cache_config: AuditCacheConfig,
    targets: &AuditTargets,
) -> Result<DatAuditOutcome, DatAuditError> {
    if request.sources.is_empty() {
        return Err(DatAuditError::NoCatalogue(
            "no enabled, installed DAT catalogues are available".to_string(),
        ));
    }

    let mut loaded = Vec::new();
    let mut unreadable_catalogues = Vec::new();
    let mut catalogue_names = Vec::new();
    let mut catalogue_entries = 0_usize;
    let mut catalogue_roms = 0_usize;
    for source in &request.sources {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        match load_combined_catalogue(source, request.limits, on_progress) {
            Ok(catalogue) => {
                catalogue_entries = catalogue_entries.saturating_add(catalogue.entries);
                catalogue_roms = catalogue_roms.saturating_add(catalogue.roms);
                catalogue_names.extend(catalogue.names.iter().cloned());
                loaded.push(catalogue);
            }
            Err(detail) => {
                unreadable_catalogues.push(format!("{}: {detail}", source.source_display_name))
            }
        }
    }
    if loaded.is_empty() {
        return Err(DatAuditError::NoCatalogue(unreadable_catalogues.join("; ")));
    }

    on_progress(DatAuditProgress::CatalogueReady {
        entries: catalogue_entries,
        roms: catalogue_roms,
    });
    let mut cache = AuditHashCache::from_config(&cache_config);
    let hashed = collect_loose_file_evidence(
        &request.scan_root,
        targets,
        trusted,
        cancel,
        on_progress,
        false,
        false,
        &mut cache,
    )?;
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    on_progress(DatAuditProgress::Comparing {
        files: hashed.known.len(),
    });

    let mut entries = Vec::with_capacity(hashed.known.len());
    let mut evidence_sources = Vec::new();
    let mut content_matches = Vec::new();
    for known in &hashed.known {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        let combined = merge_combined_evidence(known, &loaded);
        if let Some(content) = combined.content {
            content_matches.push(content);
        }
        evidence_sources.extend(combined.evidence);
        entries.push(AuditEntry {
            local_path: known.filepath.clone(),
            local_filename: std::path::Path::new(&known.filepath)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| known.filename.clone()),
            verdict: combined.verdict,
        });
    }
    let mut unread = Vec::new();
    let header_matches = match_after_header_removal(
        &mut entries,
        &mut evidence_sources,
        &hashed,
        &loaded,
        trusted,
        cancel,
        &mut unread,
    );
    if cancelled(cancel) {
        return Err(DatAuditError::Cancelled);
    }
    // An exact whole-package LHA match is meaningful only after the bounded
    // LHA reader has confirmed that the package is structurally safe.  Keep
    // this set narrow: an unmatched LHA does not trigger a costly member walk
    // merely because it happens to have an `.lha` extension.
    let exact_lha_paths: std::collections::BTreeSet<PathBuf> = entries
        .iter()
        .filter(|entry| {
            is_lha_path(Path::new(&entry.local_path))
                && matches!(entry.verdict, AuditVerdict::Exact { .. })
        })
        .map(|entry| PathBuf::from(&entry.local_path))
        .collect();
    let (archives, archive_bytes_hashed) = audit_combined_archives(
        &hashed.scan.files,
        trusted,
        cancel,
        &loaded,
        &exact_lha_paths,
    )?;

    // Never let a whole-package checksum turn malformed LHA bytes into a
    // rename proposal.  The catalogue establishes identity; the bounded LHA
    // pass establishes that the claimed package is actually a safe LHA.  A
    // failed pass remains visible in `archives`, but loses exact-match
    // authority in the flat report and rename planner.
    let unsafe_exact_lha_paths = unaccounted_lha_paths(&archives);
    if !unsafe_exact_lha_paths.is_empty() {
        for entry in &mut entries {
            if unsafe_exact_lha_paths.contains(Path::new(&entry.local_path)) {
                entry.verdict = AuditVerdict::NoUsableEvidence;
            }
        }
        evidence_sources
            .retain(|evidence| !unsafe_exact_lha_paths.contains(Path::new(&evidence.local_path)));
        content_matches
            .retain(|content| !unsafe_exact_lha_paths.contains(Path::new(&content.local_path)));
    }
    withhold_unexamined_archive_negatives(&mut entries, &archives);
    let report = AuditReport {
        summary: combined_summary(&entries),
        entries,
    };

    let outcome = DatAuditOutcome {
        source_id: COMBINED_AUDIT_SOURCE_ID.to_string(),
        source_display_name: "All enabled evidence catalogues".to_string(),
        dat_path: "multiple local and managed DAT catalogues".to_string(),
        scan_root: request.scan_root.to_string_lossy().into_owned(),
        catalogue_names,
        catalogue_entries,
        catalogue_roms,
        population: hashed.population,
        // Several catalogues are merged here - no single header to report,
        // so completion UI correctly finds no revision context and does not
        // claim one.
        catalogue_version: None,
        catalogue_sha256: None,
        catalogue_inventory: None,
        catalogue_author: None,
        catalogue_homepage: None,
        catalogue_ecosystem: None,
        downloaded_disks: None,
        catalogue_variant: None,
        content: DatAuditContentOutcome {
            selection: ContentSelectionPolicy::AllEntries,
            catalogue: DatContentSummary::default(),
            matches: content_matches,
        },
        unreadable_catalogues,
        report,
        evidence_sources,
        archives,
        sets: Vec::new(),
        unhashed: {
            let mut unhashed = hashed.unhashed;
            unhashed.append(&mut unread);
            unhashed
        },
        files_scanned: hashed.scan.files.len(),
        bytes_hashed: hashed.bytes_hashed,
        archive_bytes_hashed,
        truncated: hashed.scan.truncated,
        policy: None,
        platform: None,
        cache: {
            let _ = cache.save();
            cache.metrics.clone()
        },
        known_hashes: {
            let mut known_hashes = known_hashes_by_path(&hashed.known, &hashed.fingerprints);
            for (path, header_match) in header_matches {
                if let Some(hashes) = known_hashes.get_mut(&path) {
                    hashes.header_removal = Some(header_match);
                }
            }
            known_hashes
        },
        // A combined audit is never persisted as library identity.
        loose_discs: Vec::new(),
    };
    Ok(outcome)
}

/// S03-05: a second look at files that matched nothing by whole-file hash.
///
/// Only a file whose verdict is `NotInDat`, whose extension belongs to the
/// platform of a catalogue explicitly assigned that platform, and whose header
/// verifies (magic, no competing magic, declared length equals actual length)
/// is compared again - by the bytes after the header, against only the
/// catalogues of that platform. A single exact match becomes an `Exact`
/// verdict whose algorithm names the header removal; its whole-file identity
/// is untouched and the headerless hashes are returned for recording
/// separately. Several candidates or a disagreement stay non-actionable, and
/// rejected or unreadable headers leave the verdict exactly as it was.
fn match_after_header_removal(
    entries: &mut [AuditEntry],
    evidence_sources: &mut Vec<DatAuditEvidenceSource>,
    hashed: &HashedLocalScan,
    loaded: &[LoadedCombinedCatalogue],
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    unread: &mut Vec<UnhashedFile>,
) -> std::collections::BTreeMap<String, crate::dat::header_match::HeaderRemovalMatch> {
    use crate::dat::header_match::{
        HeaderHashOutcome, extension_fits_kind, hash_after_header, header_kind_for_platform,
        headerless_algorithm_label,
    };
    let mut matches = std::collections::BTreeMap::new();
    let mut groups: Vec<(
        crate::header_normalization::HeaderNormalizationKind,
        Vec<&LoadedCombinedCatalogue>,
    )> = Vec::new();
    for catalogue in loaded {
        let Some(kind) = catalogue
            .source
            .platform
            .as_deref()
            .and_then(header_kind_for_platform)
        else {
            continue;
        };
        match groups.iter_mut().find(|(existing, _)| *existing == kind) {
            Some((_, members)) => members.push(catalogue),
            None => groups.push((kind, vec![catalogue])),
        }
    }
    if groups.is_empty() {
        return matches;
    }
    for entry in entries.iter_mut() {
        if cancelled(cancel) {
            break;
        }
        if !matches!(entry.verdict, AuditVerdict::NotInDat) {
            continue;
        }
        let path = Path::new(&entry.local_path);
        let Some(fingerprint) = hashed.fingerprints.get(&entry.local_path) else {
            continue;
        };
        let Some((kind, catalogues)) = groups
            .iter()
            .find(|(kind, _)| extension_fits_kind(path, *kind))
        else {
            continue;
        };
        let header_match = match hash_after_header(path, trusted, cancel, *kind, fingerprint) {
            HeaderHashOutcome::Hashed(found) => found,
            HeaderHashOutcome::Rejected(_) => continue,
            HeaderHashOutcome::Refused => {
                // Not read is not "in no catalogue".
                entry.verdict = AuditVerdict::NoUsableEvidence;
                unread.push(header_not_read_again(path));
                continue;
            }
        };
        let headerless = KnownFileEvidence::new(entry.local_path.clone(), &entry.local_filename)
            .with_size(header_match.headerless_size)
            .with_crc32(header_match.headerless_crc32.clone())
            .with_md5(header_match.headerless_md5.clone())
            .with_sha1(header_match.headerless_sha1.clone());
        let merged = merge_combined_evidence_over(&headerless, catalogues);
        match merged.verdict {
            AuditVerdict::Exact {
                game_name,
                rom_name,
                algorithm,
            } => {
                let label = headerless_algorithm_label(algorithm);
                entry.verdict = AuditVerdict::Exact {
                    game_name,
                    rom_name,
                    algorithm: label,
                };
                evidence_sources.extend(merged.evidence.into_iter().map(|mut evidence| {
                    evidence.algorithm = label.to_string();
                    evidence
                }));
                matches.insert(entry.local_path.clone(), header_match);
            }
            AuditVerdict::Ambiguous { detail } => {
                entry.verdict = AuditVerdict::Ambiguous {
                    detail: format!("after header removal: {detail}"),
                };
            }
            AuditVerdict::ExactMultipleCandidates {
                count, game_names, ..
            } => {
                entry.verdict = AuditVerdict::Ambiguous {
                    detail: format!(
                        "after header removal: {count} catalogue entries match ({})",
                        game_names.join(", ")
                    ),
                };
            }
            _ => {}
        }
    }
    matches
}

struct LoadedCombinedCatalogue {
    source: CombinedDatAuditSource,
    index: DatIndex,
    names: Vec<String>,
    entries: usize,
    roms: usize,
    ecosystem: DatEcosystem,
    variant: Option<NoIntroVariant>,
    revision: Option<String>,
    /// Whether this catalogue could supply the legacy, internal-slave LHA
    /// evidence path.  This is only a performance gate; every positive match
    /// is still cryptographically checked by `merge_combined_evidence`.
    may_match_lha_slave: bool,
    /// `(game, file)` where that one file is not, or may not be, the whole game.
    not_whole: std::collections::HashSet<(String, String)>,
}

fn load_combined_catalogue(
    source: &CombinedDatAuditSource,
    limits: DatLimits,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<LoadedCombinedCatalogue, String> {
    let dat_files = match source.dat_kind {
        DatSourceKind::File => {
            validation::validate_dat_path(&source.dat_path, DatSourceKind::File)
                .map_err(|refusal| refusal.detail())?;
            vec![source.dat_path.clone()]
        }
        DatSourceKind::Folder => {
            validation::discover_dat_files(&source.dat_path)
                .map_err(|refusal| refusal.detail())?
                .files
        }
    };
    if dat_files.is_empty() {
        return Err("contains no DAT files".to_string());
    }
    let mut names = Vec::new();
    let mut merged: Option<ParsedDat> = None;
    let mut failures = Vec::new();
    for path in dat_files {
        let file_name = file_name_of(&path);
        on_progress(DatAuditProgress::ReadingCatalogue {
            file_name: file_name.clone(),
        });
        match parse_dat_file(&path, limits) {
            Ok(parsed) => {
                names.push(parsed.dat.source.name.clone().unwrap_or(file_name));
                match merged.as_mut() {
                    Some(existing) => {
                        existing.games.extend(parsed.dat.games);
                        existing.source.entry_count = existing
                            .source
                            .entry_count
                            .saturating_add(parsed.dat.source.entry_count);
                        existing.source.rom_count = existing
                            .source
                            .rom_count
                            .saturating_add(parsed.dat.source.rom_count);
                    }
                    None => merged = Some(parsed.dat),
                }
            }
            Err(error) => failures.push(format!("{file_name}: {error}")),
        }
    }
    let Some(parsed) = merged else {
        return Err(failures.join("; "));
    };
    let may_match_lha_slave = parsed.games.iter().flat_map(|game| &game.roms).any(|rom| {
        Path::new(&rom.name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("slave"))
    });
    let not_whole = parsed
        .games
        .iter()
        .filter(|game| {
            game.unsupported_structure
                || game.roms.len() > 1
                || !game.disks.is_empty()
                || !game.parts.is_empty()
        })
        .flat_map(|game| {
            let files = game.roms.iter();
            files.map(|rom| (game.name.clone(), rom.name.clone()))
        })
        .collect();
    Ok(LoadedCombinedCatalogue {
        source: source.clone(),
        entries: parsed.source.entry_count,
        roms: parsed.source.rom_count,
        ecosystem: parsed.source.ecosystem,
        variant: no_intro_variant_for_catalogue(&parsed),
        revision: parsed.source.version.clone(),
        index: DatIndex::build(&parsed),
        names,
        may_match_lha_slave,
        not_whole,
    })
}

fn no_intro_variant_for_catalogue(catalogue: &ParsedDat) -> Option<NoIntroVariant> {
    (catalogue.source.ecosystem == DatEcosystem::NoIntro)
        .then(|| NoIntroVariant::detect(&catalogue.source.name, &catalogue.source.description))
}

struct CombinedEvidenceResult {
    verdict: AuditVerdict,
    evidence: Vec<DatAuditEvidenceSource>,
    content: Option<DatContentMatch>,
}

fn merge_combined_evidence(
    known: &KnownFileEvidence,
    catalogues: &[LoadedCombinedCatalogue],
) -> CombinedEvidenceResult {
    let refs: Vec<&LoadedCombinedCatalogue> = catalogues.iter().collect();
    merge_combined_evidence_over(known, &refs)
}

fn merge_combined_evidence_over(
    known: &KnownFileEvidence,
    catalogues: &[&LoadedCombinedCatalogue],
) -> CombinedEvidenceResult {
    let mut exact = Vec::new();
    let mut source_ambiguities = Vec::new();
    let mut list_ambiguities: Vec<String> = Vec::new();
    let mut non_exact = Vec::new();
    let per_catalogue: Vec<AuditVerdict> = catalogues
        .iter()
        .map(|catalogue| audit_one(known, &catalogue.index))
        .collect();
    for (catalogue, verdict) in catalogues.iter().zip(per_catalogue.iter()) {
        match verdict {
            AuditVerdict::Exact {
                game_name,
                rom_name,
                algorithm,
            } => exact.push((catalogue, game_name.clone(), rom_name.clone(), *algorithm)),
            AuditVerdict::ExactMultipleCandidates { count, .. } => {
                let text = format!(
                    "{} has {count} exact candidates",
                    catalogue.source.source_display_name
                );
                if crate::database::names_games_by_short_code(Some(catalogue.ecosystem)) {
                    list_ambiguities.push(text);
                } else {
                    source_ambiguities.push(text);
                }
            }
            verdict => non_exact.push(verdict.clone()),
        }
    }
    // A software list only supports: when a catalogue that is no software list
    // matched exactly, the list's own doubts (several entries for the same
    // bytes, a bad dump mark) never block that match. Alone, they still do.
    let another_names_it = exact
        .iter()
        .any(|(source, ..)| !crate::database::names_games_by_short_code(Some(source.ecosystem)));
    if !another_names_it {
        source_ambiguities.append(&mut list_ambiguities);
    }
    if !source_ambiguities.is_empty() {
        let evidence = exact
            .iter()
            .map(|(source, game, rom, algorithm)| {
                evidence_source(source, known, game, rom, algorithm)
            })
            .collect();
        return CombinedEvidenceResult {
            verdict: AuditVerdict::Ambiguous {
                detail: source_ambiguities.join("; "),
            },
            evidence,
            content: None,
        };
    }
    // S03-03 across catalogues: one catalogue verifying the bytes while
    // another says those exact bytes are a known bad dump (or a placeholder)
    // is a disagreement about dump status, not an Exact match that happens to
    // have a dissenting neighbour. Report it; never let Exact win by default.
    let unverifiable_only: std::collections::BTreeSet<String> = catalogues
        .iter()
        .zip(per_catalogue.iter())
        .filter(|(_, verdict)| matches!(verdict, AuditVerdict::Ambiguous { .. }))
        .filter(|(catalogue, _)| {
            !(another_names_it
                && crate::database::names_games_by_short_code(Some(catalogue.ecosystem)))
        })
        .filter_map(|(catalogue, _)| {
            let collected = crate::dat::audit::collect_crypto_candidates(known, &catalogue.index);
            (collected.consistent.is_empty() && !collected.unverifiable.is_empty()).then(|| {
                format!(
                    "{}: only unverifiable record(s) {}",
                    catalogue.source.source_display_name,
                    collected.unverifiable_detail()
                )
            })
        })
        .collect();
    if !exact.is_empty() && !unverifiable_only.is_empty() {
        let details = exact
            .iter()
            .map(|(source, game, rom, _)| {
                format!("{}: {game} / {rom}", source.source.source_display_name)
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .chain(unverifiable_only)
            .collect::<Vec<_>>()
            .join("; ");
        return CombinedEvidenceResult {
            verdict: AuditVerdict::Ambiguous {
                detail: format!("catalogues disagree on dump status: {details}"),
            },
            evidence: Vec::new(),
            content: None,
        };
    }
    // A MAME software list only supports: it never names a game and never
    // contradicts another catalogue. When any catalogue that is no software
    // list matched exactly, only those decide the name and any disagreement;
    // the lists stay as supporting evidence. When only lists matched, they
    // decide among themselves, as before.
    let supporting = exact.clone();
    let deciding: Vec<_> = {
        let named: Vec<_> = exact
            .iter()
            .filter(|(source, ..)| {
                !crate::database::names_games_by_short_code(Some(source.ecosystem))
            })
            .cloned()
            .collect();
        if named.is_empty() {
            exact.clone()
        } else {
            named
        }
    };
    let exact = deciding;
    let named = named_by(&exact);
    let Some((first_source, first_game, first_rom, first_algorithm)) =
        named.and_then(|index| exact.get(index)).or(exact.first())
    else {
        // Keep useful non-exact diagnostics, but never allow a filename-only
        // result from one catalogue to eclipse hash evidence from another.
        // S03-06: catalogues that each reach a *different* Probable identity
        // are a disagreement to report, not a race won by whichever source
        // was configured first.
        let probable_identities = non_exact
            .iter()
            .filter_map(|verdict| match verdict {
                AuditVerdict::Probable {
                    game_name,
                    rom_name,
                } => Some((game_name.as_str(), rom_name.as_str())),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>();
        let probable_disagreement = (probable_identities.len() > 1).then(|| {
            let details = catalogues
                .iter()
                .zip(per_catalogue.iter())
                .filter_map(|(catalogue, verdict)| match verdict {
                    AuditVerdict::Probable {
                        game_name,
                        rom_name,
                    } => Some(format!(
                        "{}: {game_name} / {rom_name}",
                        catalogue.source.source_display_name
                    )),
                    _ => None,
                })
                // Sorted so the explanation itself is configuration-order
                // independent, exactly like the verdict.
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join("; ");
            AuditVerdict::Ambiguous {
                detail: format!("probable (CRC32) catalogues disagree: {details}"),
            }
        });
        let verdict = non_exact
            .iter()
            .find(|verdict| matches!(verdict, AuditVerdict::Ambiguous { .. }))
            .cloned()
            .or(probable_disagreement)
            .or_else(|| {
                non_exact
                    .iter()
                    .find(|verdict| matches!(verdict, AuditVerdict::Probable { .. }))
                    .cloned()
            })
            .or_else(|| {
                non_exact
                    .iter()
                    .find(|verdict| {
                        matches!(verdict, AuditVerdict::ProbableMultipleCandidates { .. })
                    })
                    .cloned()
            })
            .or_else(|| {
                non_exact
                    .iter()
                    .find(|verdict| matches!(verdict, AuditVerdict::NotInDat))
                    .cloned()
            })
            .unwrap_or(AuditVerdict::NoUsableEvidence);
        return CombinedEvidenceResult {
            verdict,
            evidence: Vec::new(),
            content: None,
        };
    };
    let same_identity = named.is_some();
    let known_platform = exact
        .iter()
        .filter_map(|(source, _, _, _)| source.source.platform.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    if !same_identity || known_platform.len() > 1 {
        let details = exact
            .iter()
            .map(|(source, game, rom, _)| {
                let platform = source
                    .source
                    .platform
                    .as_deref()
                    .unwrap_or("platform not assigned");
                format!(
                    "{}: {game} / {rom} ({platform})",
                    source.source.source_display_name
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return CombinedEvidenceResult {
            verdict: AuditVerdict::Ambiguous {
                detail: format!("exact catalogues disagree: {details}"),
            },
            evidence: Vec::new(),
            content: None,
        };
    }
    let evidence = supporting
        .iter()
        .map(|(source, game, rom, algorithm)| evidence_source(source, known, game, rom, algorithm))
        .collect();
    let content = combined_content_match(known, first_source, first_game, first_rom);
    CombinedEvidenceResult {
        verdict: AuditVerdict::Exact {
            game_name: first_game.clone(),
            rom_name: first_rom.clone(),
            algorithm: first_algorithm,
        },
        evidence,
        content,
    }
}

/// Which of the catalogues that matched the same bytes names them: the first
/// when all agree. Names that differ only by a release number in front agree
/// too, when each was matched by SHA-1 or SHA-256; then it is the plain one.
/// `None` when they disagree.
fn named_by<T>(exact: &[(T, String, String, &'static str)]) -> Option<usize> {
    use crate::dat::release_names::plain_name;
    let (_, first_game, first_rom, _) = exact.first()?;
    if exact
        .iter()
        .all(|(_, game, rom, _)| game == first_game && rom == first_rom)
    {
        return Some(0);
    }
    if !exact.iter().all(|(.., by)| by.starts_with("SHA-")) {
        return None;
    }
    let games: Vec<&str> = exact.iter().map(|(_, game, ..)| game.as_str()).collect();
    let roms: Vec<&str> = exact.iter().map(|(_, _, rom, _)| rom.as_str()).collect();
    let (game, rom) = (games[plain_name(&games)?], roms[plain_name(&roms)?]);
    (0..exact.len()).find(|&index| games[index] == game && roms[index] == rom)
}

fn evidence_source(
    source: &LoadedCombinedCatalogue,
    known: &KnownFileEvidence,
    game_name: &str,
    rom_name: &str,
    algorithm: &str,
) -> DatAuditEvidenceSource {
    DatAuditEvidenceSource {
        local_path: known.filepath.clone(),
        source_id: source.source.source_id.clone(),
        source_display_name: source.source.source_display_name.clone(),
        platform: source.source.platform.clone(),
        catalogue_ecosystem: Some(source.ecosystem),
        catalogue_variant: source.variant,
        catalogue_revision: source.revision.clone(),
        catalogue_names: source.names.clone(),
        dat_path: source.source.dat_path.to_string_lossy().into_owned(),
        game_name: game_name.to_string(),
        rom_name: rom_name.to_string(),
        algorithm: algorithm.to_string(),
    }
}

fn combined_content_match(
    known: &KnownFileEvidence,
    catalogue: &LoadedCombinedCatalogue,
    game_name: &str,
    rom_name: &str,
) -> Option<DatContentMatch> {
    let candidate = catalogue
        .index
        .lookup_filename(rom_name)
        .iter()
        .find(|candidate| candidate.game_name == game_name && candidate.rom_name == rom_name)?;
    Some(DatContentMatch {
        local_path: known.filepath.clone(),
        candidates: vec![DatContentCandidate {
            game_name: candidate.game_name.clone(),
            rom_name: candidate.rom_name.clone(),
            classification: candidate.content_classification.as_ref().clone(),
            eligibility: ContentSelectionPolicy::AllEntries
                .eligibility(&candidate.content_classification),
            original_metadata: candidate.original_metadata.as_ref().clone(),
        }],
    })
}

/// Runs the existing bounded ZIP/7z/RAR member readers once, then applies
/// the same exact-agreement merge used for loose files to each decoded
/// member.
///
/// RAR reuses its existing single-catalogue seam entirely unchanged - the
/// same [`RarProvider`] discovery, the same [`RarArchiveSource::open`], the
/// same [`RAR_OPEN_TIMEOUT`]/[`RAR_MEMBER_TIMEOUT`] envelopes, the same
/// refusal rules (RAR4, solid, encrypted, multivolume, split members, SFX,
/// symlinks/hardlinks, duplicate paths, alternate streams, zero-size
/// members, malformed listing all still refuse inside `rar.rs` itself,
/// completely untouched by this function). RAR streams every bounded
/// member; exact attribution is performed by each catalogue's ordinary
/// checksum index. LHA uses the optional,
/// fd-pinned local 7-Zip backend and is opened only when an exact whole-LHA
/// catalogue record already matched, or when an enabled catalogue explicitly
/// contains `.slave` records for the optional internal-evidence path. ZIP
/// and 7z are fully in-process; every accepted format nevertheless
/// implements the same [`ArchiveMemberSource`] safety contract.
fn audit_combined_archives(
    files: &[PathBuf],
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    catalogues: &[LoadedCombinedCatalogue],
    exact_lha_paths: &std::collections::BTreeSet<PathBuf>,
) -> Result<(Vec<DatArchiveAudit>, u64), DatAuditError> {
    let mut archives = Vec::new();
    let mut bytes_hashed = 0_u64;
    let mut run_budget = ArchiveRunBudget::new(MAX_ARCHIVE_RUN_LOGICAL_BYTES);

    let mut rar_provider: Option<Result<RarProvider, RarError>> = None;
    let mut lha_provider: Option<Result<LhaProvider, LhaError>> = None;
    let may_match_lha_slave = catalogues
        .iter()
        .any(|catalogue| catalogue.may_match_lha_slave);
    for path in files.iter().filter(|path| {
        path.to_str().is_some()
            && (is_zip_path(path)
                || is_sevenz_path(path)
                || is_rar_path(path)
                || (is_lha_path(path) && (exact_lha_paths.contains(*path) || may_match_lha_slave)))
    }) {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        let format_guess = if is_zip_path(path) {
            "zip"
        } else if is_sevenz_path(path) {
            "7z"
        } else if is_rar_path(path) {
            "rar"
        } else {
            "lha"
        };
        if is_rar_path(path) && rar_provider.is_none() {
            rar_provider = Some(RarProvider::discover(RAR_DISCOVERY_TIMEOUT));
        }
        if is_lha_path(path) && lha_provider.is_none() {
            lha_provider = Some(LhaProvider::discover(LHA_DISCOVERY_TIMEOUT));
        }
        let identity_before = crate::dat::rename_apply::capture_identity(path).ok();
        let mut source: Box<dyn ArchiveMemberSource> = match if is_zip_path(path) {
            ZipArchiveSource::open(path, trusted, ArchiveLimits::default(), cancel)
                .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
        } else if is_sevenz_path(path) {
            SevenZArchiveSource::open(path, trusted, ArchiveLimits::default(), cancel)
                .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
        } else if is_rar_path(path) {
            match rar_provider.as_ref() {
                Some(Ok(provider)) => RarArchiveSource::open(
                    path,
                    provider,
                    ArchiveLimits::default(),
                    RAR_OPEN_TIMEOUT,
                    RAR_MEMBER_TIMEOUT,
                    cancel,
                )
                .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>),
                Some(Err(error)) => Err(ArchiveMemberSourceError::Unsupported {
                    detail: format!("no capable RAR backend is available: {error}"),
                }),
                None => Err(ArchiveMemberSourceError::Unsupported {
                    detail: "RAR backend was not probed for this run".to_string(),
                }),
            }
        } else {
            match lha_provider.as_ref() {
                Some(Ok(provider)) => provider
                    .open(path, trusted, ArchiveLimits::default(), LHA_MEMBER_TIMEOUT)
                    .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
                    .map_err(lha_open_error),
                Some(Err(error)) => Err(ArchiveMemberSourceError::Unsupported {
                    detail: format!("no capable LHA backend is available: {error}"),
                }),
                None => Err(ArchiveMemberSourceError::Unsupported {
                    detail: "LHA backend was not probed for this run".to_string(),
                }),
            }
        } {
            Ok(source) => source,
            Err(ArchiveMemberSourceError::Cancelled) => return Err(DatAuditError::Cancelled),
            Err(error) => {
                archives.push(DatArchiveAudit {
                    archive_path: path.clone(),
                    outer_identity: None,
                    format: format_guess.to_string(),
                    total_members: 0,
                    completion: ArchivePassCompletion::Incomplete {
                        reason: ArchivePassStopReason::SourceError {
                            detail: open_failure(&error),
                        },
                    },
                    members: Vec::new(),
                    combined_identity: None,
                });
                continue;
            }
        };

        let mut pass = source.verify_all(cancel, &mut run_budget);
        let identity_after = crate::dat::rename_apply::capture_identity(path).ok();
        let stable_outer_identity = identity_before.filter(|before| {
            identity_after
                .as_ref()
                .is_some_and(|after| crate::dat::rename_apply::identity_matches(before, after))
        });
        if stable_outer_identity.is_none() {
            pass.completion = ArchivePassCompletion::Incomplete {
                reason: ArchivePassStopReason::OuterFileChanged,
            };
        }
        let outer_changed = matches!(
            pass.completion,
            ArchivePassCompletion::Incomplete {
                reason: ArchivePassStopReason::OuterFileChanged
            }
        );
        let members = pass
            .members
            .into_iter()
            .map(|evidence| {
                if let (false, ArchiveMemberStatus::HashComplete, Some(hashes)) =
                    (outer_changed, &evidence.status, evidence.hashes.as_ref())
                {
                    bytes_hashed = bytes_hashed.saturating_add(evidence.logical_size);
                    let known = KnownFileEvidence::new(
                        format!("{}::#{}", path.display(), evidence.index),
                        &evidence.member_name_display,
                    )
                    .with_size(evidence.logical_size)
                    .with_crc32(&hashes.crc32)
                    .with_md5(&hashes.md5)
                    .with_sha1(&hashes.sha1)
                    .with_sha256(&hashes.sha256);
                    let combined = merge_combined_evidence(&known, catalogues);
                    DatArchiveMemberAudit {
                        evidence,
                        verdict: Some(combined.verdict),
                        matched_refs: Vec::new(),
                        evidence_sources: combined.evidence,
                    }
                } else {
                    DatArchiveMemberAudit {
                        evidence,
                        verdict: None,
                        matched_refs: Vec::new(),
                        evidence_sources: Vec::new(),
                    }
                }
            })
            .collect();
        let mut archive = DatArchiveAudit {
            archive_path: path.clone(),
            outer_identity: stable_outer_identity,
            format: source.archive_format().to_string(),
            total_members: pass.total_members,
            completion: pass.completion,
            members,
            combined_identity: None,
        };
        // One file is the whole game only where a catalogue that lists it says
        // so. (A WHDLoad package is known by its slave, never by a disk.)
        archive.combined_identity = combined_archive_identity(&archive).filter(|identity| {
            archive.format == "lha"
                || identity.evidence_sources.iter().any(|source| {
                    let entry = (source.game_name.clone(), source.rom_name.clone());
                    catalogues.iter().any(|catalogue| {
                        catalogue.source.source_id == source.source_id
                            && !catalogue.not_whole.contains(&entry)
                    })
                })
        });
        archives.push(archive);
    }
    Ok((archives, bytes_hashed))
}

/// The first combined-archive naming rule is deliberately narrower than the
/// existing single-DAT set-completeness rule: ZIP/7z accepts only a complete,
/// stable archive with exactly one decoded member and one agreed exact
/// identity. A WHDLoad LHA package is a deliberate exception: it may contain
/// supporting files and several disks, but can identify its outer package
/// when exactly one safe, cryptographically matched `.slave` member names a
/// game and no other exact member contradicts that game. Metadata, nested
/// archives, partial passes, and conflicting game identities stay visible but
/// non-actionable.
fn combined_archive_identity(archive: &DatArchiveAudit) -> Option<CombinedArchiveIdentity> {
    if !matches!(archive.completion, ArchivePassCompletion::Complete)
        || archive.outer_identity.is_none()
        || archive.members.iter().any(|member| {
            member.evidence.is_nested_archive
                || !safe_archive_member_name(&member.evidence.member_name_display)
        })
    {
        return None;
    }
    if archive.format == "lha" {
        return combined_lha_package_identity(archive);
    }
    let mut complete_members = archive
        .members
        .iter()
        .filter(|member| matches!(member.evidence.status, ArchiveMemberStatus::HashComplete));
    let member = complete_members.next()?;
    if complete_members.next().is_some() {
        return None;
    }
    let AuditVerdict::Exact {
        game_name,
        rom_name,
        ..
    } = member.verdict.as_ref()?
    else {
        return None;
    };
    (!member.evidence_sources.is_empty()).then(|| CombinedArchiveIdentity {
        game_name: game_name.clone(),
        rom_name: rom_name.clone(),
        member_name: member.evidence.member_name_display.clone(),
        evidence_sources: member.evidence_sources.clone(),
    })
}

/// WHDLoad packages normally contain disks, documentation, icons, and one or
/// more slaves.  The primary Retroplay-derived catalogue path is an exact
/// whole-package `.lha` checksum, evaluated as ordinary loose-file evidence
/// before this function is reached.  This is the deliberately narrower
/// secondary path for a catalogue that explicitly records internal slaves.
/// Requiring a one-member archive would reject every legitimate package, but
/// a filename is still not an identity. Any exact member resolving to a
/// different game makes the whole package ambiguous rather than choosing the
/// slave by convention.
fn combined_lha_package_identity(archive: &DatArchiveAudit) -> Option<CombinedArchiveIdentity> {
    let mut identity: Option<(&str, &str, &DatArchiveMemberAudit)> = None;
    // A slave of which it is not proven what it is was not read, and may be
    // another game's. (A link is none: it leads to a member that is there.)
    let unproven = LhaEntryKind::Unknown("").refusal_reason();
    if archive.members.iter().any(|member| {
        let name = member.evidence.member_name_display.to_ascii_lowercase();
        (name.ends_with(".slave") || name.ends_with(".islave"))
            && matches!(member.evidence.status, ArchiveMemberStatus::NotVerified { reason } if Some(reason) == unproven)
    }) {
        return None;
    }
    for member in &archive.members {
        let Some(AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        }) = member.verdict.as_ref()
        else {
            continue;
        };
        if member.evidence_sources.is_empty() {
            return None;
        }
        if member
            .evidence
            .member_name_display
            .rsplit_once('.')
            .is_none_or(|(_, extension)| !extension.eq_ignore_ascii_case("slave"))
        {
            // An exact non-slave is harmless only when it independently
            // agrees with the one exact slave's game.  A disk archive can
            // otherwise be a multi-title compilation.
            if let Some((known_game, _, _)) = identity
                && known_game != game_name
            {
                return None;
            }
            continue;
        }
        // The trusted catalogue must itself call the exact member a slave.
        // A malicious package cannot turn an unrelated exact disk/ROM record
        // into WHDLoad package authority merely by giving its member a
        // `.slave` extension.
        if rom_name
            .rsplit_once('.')
            .is_none_or(|(_, extension)| !extension.eq_ignore_ascii_case("slave"))
        {
            return None;
        }
        match identity {
            Some((known_game, known_rom, _))
                if known_game != game_name || known_rom != rom_name =>
            {
                return None;
            }
            Some(_) => return None,
            None => identity = Some((game_name, rom_name, member)),
        }
    }
    let (game_name, rom_name, member) = identity?;
    // A slave was found after a prior exact non-slave. Check that that earlier
    // member did not name another game; the loop cannot decide this until the
    // slave identity exists.
    if archive.members.iter().any(|candidate| {
        matches!(
            candidate.verdict.as_ref(),
            Some(AuditVerdict::Exact { game_name: other, .. }) if other != game_name
        )
    }) {
        return None;
    }
    Some(CombinedArchiveIdentity {
        game_name: game_name.to_string(),
        rom_name: rom_name.to_string(),
        member_name: member.evidence.member_name_display.clone(),
        evidence_sources: member.evidence_sources.clone(),
    })
}

/// Archive readers never extract members to disk, but an unsafe member name
/// still must not become part of an actionable outer-archive identity. This
/// keeps the combined result safe if a later consumer ever surfaces member
/// names more directly and makes the no-traversal contract explicit here.
pub(crate) fn safe_archive_member_name(name: &str) -> bool {
    !name.contains('\\')
        && Path::new(name).components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

/// Whether the bounded LHA inspection accounts for the whole package.
///
/// "Exact archive bytes" and "safe, complete archive understanding" are
/// separate facts. A DAT that records the whole `.lha` file makes the outer
/// checksum strong evidence of *which bytes* these are, but it says nothing
/// about whether EmuWiz can safely read the package. Authority for such a
/// whole-file match is kept only when the pass finished against a stable outer
/// file and no member is one the LHA policy refuses (link-like, special,
/// unknown, corrupt, unsupported method, over a limit). Nested-archive members
/// are not recursed into but are not unsafe either.
///
/// This is the single decision rule shared by the single-source and combined
/// audits so the two cannot drift.
fn lha_package_is_accounted_for(archive: &DatArchiveAudit) -> bool {
    matches!(archive.completion, ArchivePassCompletion::Complete)
        && archive.outer_identity.is_some()
        && !archive.members.iter().any(|member| {
            matches!(
                member.evidence.status,
                ArchiveMemberStatus::NotVerified { .. }
                    | ArchiveMemberStatus::Corrupt { .. }
                    | ArchiveMemberStatus::UnsupportedCodec { .. }
                    | ArchiveMemberStatus::RefusedLimits { .. }
            )
        })
}

/// Archive paths whose LHA package is NOT accounted for, so a whole-file
/// checksum match on them must not stay authoritative.
fn unaccounted_lha_paths(archives: &[DatArchiveAudit]) -> std::collections::BTreeSet<&Path> {
    archives
        .iter()
        .filter(|archive| archive.format == "lha" && !lha_package_is_accounted_for(archive))
        .map(|archive| archive.archive_path.as_path())
        .collect()
}

/// An outer checksum mismatch says nothing definitive about unread content.
/// A complete pass can still contain encrypted, refused or corrupt members.
/// File-only DATs deliberately have no member pass and are left unchanged.
pub(crate) fn unexamined_archive_paths(
    archives: &[DatArchiveAudit],
) -> std::collections::BTreeSet<&Path> {
    archives
        .iter()
        .filter(|archive| {
            archive.outer_identity.is_none()
                || !matches!(archive.completion, ArchivePassCompletion::Complete)
                || archive.members.len() != archive.total_members
                || archive.members.iter().any(|member| {
                    member.evidence.is_nested_archive
                        || !safe_archive_member_name(&member.evidence.member_name_display)
                        || match member.evidence.status {
                            ArchiveMemberStatus::HashComplete => member.evidence.hashes.is_none(),
                            ArchiveMemberStatus::EmptyFile => member.evidence.logical_size != 0,
                            _ => true,
                        }
                })
        })
        .map(|archive| archive.archive_path.as_path())
        .collect()
}

fn withhold_unexamined_archive_negatives(entries: &mut [AuditEntry], archives: &[DatArchiveAudit]) {
    let unexamined = unexamined_archive_paths(archives);
    for entry in entries {
        if matches!(entry.verdict, AuditVerdict::NotInDat)
            && unexamined.contains(Path::new(&entry.local_path))
        {
            entry.verdict = AuditVerdict::NoUsableEvidence;
        }
    }
}

fn combined_summary(entries: &[AuditEntry]) -> AuditSummary {
    let mut summary = AuditSummary {
        total: entries.len(),
        ..AuditSummary::default()
    };
    for entry in entries {
        match entry.verdict {
            AuditVerdict::Exact { .. } => summary.exact += 1,
            AuditVerdict::ExactMultipleCandidates { .. } => summary.exact_multiple += 1,
            AuditVerdict::Probable { .. } => summary.probable += 1,
            AuditVerdict::ProbableMultipleCandidates { .. } => summary.probable_multiple += 1,
            AuditVerdict::FilenameOnly { .. } => summary.filename_only += 1,
            AuditVerdict::Ambiguous { .. } => summary.ambiguous += 1,
            AuditVerdict::NotInDat => summary.not_in_dat += 1,
            AuditVerdict::NoUsableEvidence => summary.no_evidence += 1,
        }
    }
    summary
}

/// How long one RAR-backend capability probe (`RarProvider::discover`) may
/// take. Run at most once per [`audit_archives`] call - see its "RAR
/// backend discovery" note.
const RAR_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one RAR archive-listing/relisting child may take.
const RAR_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one RAR member-extraction child may take.
const RAR_MEMBER_TIMEOUT: Duration = Duration::from_secs(120);
/// LHA is decoded only through an optional locally installed 7-Zip backend;
/// probe it once when an audit actually sees an `.lha`/`.lzh` package.
const LHA_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// A WHDLoad package can legitimately contain several floppy images, so allow
/// the same supervised per-member envelope as the optional RAR backend.
const LHA_MEMBER_TIMEOUT: Duration = Duration::from_secs(120);

/// Why an archive could not be opened, as the report keeps it.
fn open_failure(error: &ArchiveMemberSourceError) -> String {
    match error {
        ArchiveMemberSourceError::RefusedLimits { reason } if *reason == MEMBER_COUNT => {
            too_many_files()
        }
        other => format!("{other:?}"),
    }
}

fn lha_open_error(error: LhaError) -> ArchiveMemberSourceError {
    match error {
        LhaError::Cancelled => ArchiveMemberSourceError::Cancelled,
        LhaError::RefusedLimits { reason } => ArchiveMemberSourceError::RefusedLimits { reason },
        LhaError::TooManyMembers { .. } => ArchiveMemberSourceError::RefusedLimits {
            reason: MEMBER_COUNT,
        },
        LhaError::BackendNotFound | LhaError::Unsupported { .. } => {
            ArchiveMemberSourceError::Unsupported {
                detail: error.to_string(),
            }
        }
        LhaError::Corrupt { .. } | LhaError::Listing { .. } | LhaError::SizeMismatch { .. } => {
            ArchiveMemberSourceError::Corrupt {
                detail: error.to_string(),
            }
        }
        LhaError::Open { .. }
        | LhaError::Timeout
        | LhaError::ProcessOutputLimit { .. }
        | LhaError::BackendFailure { .. } => ArchiveMemberSourceError::Open {
            detail: error.to_string(),
        },
    }
}

/// Opens the right [`ArchiveMemberSource`] for `path`'s extension.
///
/// Returned as `Box<dyn ArchiveMemberSource>` precisely so the caller below
/// does not need to know which format it is holding: the trait is
/// object-safe for exactly this reason (see its doc). Dispatch is by
/// extension only - this never sniffs file contents to pick a format.
///
/// `rar_provider` and `lha_provider` are `None` only when their respective
/// extension is not being opened. When an optional local backend was probed
/// and no capable decoder exists, that discovery failure (never a panic,
/// never a silent skip) is returned as [`ArchiveMemberSourceError::Unsupported`].
#[allow(clippy::too_many_arguments)]
fn open_archive_source(
    path: &Path,
    trusted: &TrustedRoots,
    limits: ArchiveLimits,
    cancel: &AtomicBool,
    rar_provider: Option<&Result<RarProvider, RarError>>,
    lha_provider: Option<&Result<LhaProvider, LhaError>>,
) -> Result<Box<dyn ArchiveMemberSource>, ArchiveMemberSourceError> {
    if is_zip_path(path) {
        ZipArchiveSource::open(path, trusted, limits, cancel)
            .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
    } else if is_sevenz_path(path) {
        SevenZArchiveSource::open(path, trusted, limits, cancel)
            .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
    } else if is_rar_path(path) {
        let provider = match rar_provider {
            Some(Ok(provider)) => provider,
            Some(Err(error)) => {
                return Err(ArchiveMemberSourceError::Unsupported {
                    detail: format!("no capable RAR backend is available: {error}"),
                });
            }
            None => {
                return Err(ArchiveMemberSourceError::Unsupported {
                    detail: "RAR backend was not probed for this run".to_string(),
                });
            }
        };
        RarArchiveSource::open(
            path,
            provider,
            limits,
            RAR_OPEN_TIMEOUT,
            RAR_MEMBER_TIMEOUT,
            cancel,
        )
        .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
    } else if is_lha_path(path) {
        let provider = match lha_provider {
            Some(Ok(provider)) => provider,
            Some(Err(error)) => {
                return Err(ArchiveMemberSourceError::Unsupported {
                    detail: format!("no capable LHA backend is available: {error}"),
                });
            }
            None => {
                return Err(ArchiveMemberSourceError::Unsupported {
                    detail: "LHA backend was not probed for this run".to_string(),
                });
            }
        };
        provider
            .open(path, trusted, limits, LHA_MEMBER_TIMEOUT)
            .map(|source| Box::new(source) as Box<dyn ArchiveMemberSource>)
            .map_err(lha_open_error)
    } else {
        Err(ArchiveMemberSourceError::Unsupported {
            detail: "unrecognised archive extension".to_string(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn audit_archives(
    files: &[PathBuf],
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    index: &DatIndex,
    disk_evidence: &[DatDiskAudit],
    disk_scan_complete: bool,
    games: &[DatGameEntry],
    source_id: &str,
) -> Result<(Vec<DatArchiveAudit>, u64, Vec<SetResolution>), DatAuditError> {
    let mut archives = Vec::new();
    let mut bytes_hashed = 0_u64;
    let mut sets = Vec::new();
    let mut run_budget = ArchiveRunBudget::new(MAX_ARCHIVE_RUN_LOGICAL_BYTES);
    // RAR backend discovery (a real child-process spawn + capability parse,
    // unlike ZIP/7z which never need external-binary discovery at all) runs
    // at most once per audit run, lazily, and only if a `.rar` is actually
    // present - never probed when a library has none, so RAR support being
    // absent costs nothing when it is never used.
    let mut rar_provider: Option<Result<RarProvider, RarError>> = None;
    let mut lha_provider: Option<Result<LhaProvider, LhaError>> = None;

    for path in files.iter().filter(|path| {
        path.to_str().is_some()
            && (is_zip_path(path) || is_sevenz_path(path) || is_rar_path(path) || is_lha_path(path))
    }) {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        // The format label for a source-open failure is inferred from the
        // extension alone, since no `ArchiveMemberSource` exists yet to ask.
        let format_guess = if is_zip_path(path) {
            "zip"
        } else if is_sevenz_path(path) {
            "7z"
        } else if is_rar_path(path) {
            "rar"
        } else {
            "lha"
        };
        if is_rar_path(path) && rar_provider.is_none() {
            rar_provider = Some(RarProvider::discover(RAR_DISCOVERY_TIMEOUT));
        }
        if is_lha_path(path) && lha_provider.is_none() {
            lha_provider = Some(LhaProvider::discover(LHA_DISCOVERY_TIMEOUT));
        }
        let identity_before = super::archive_reads::identity(path);
        // Another catalogue of this screening had the same content unpacked.
        let recalled = identity_before
            .as_ref()
            .and_then(|identity| super::archive_reads::recall(path, identity));
        let unpacked = match recalled {
            Some(kept) => Ok((kept, true)),
            None => {
                type Unpacked =
                    Result<(&'static str, ArchivePassOutcome), ArchiveMemberSourceError>;
                let mut unpack = || -> Unpacked {
                    #[cfg(test)]
                    if let Some(pretended) = super::archive_reads::PRETEND
                        .with_borrow(|pretend| pretend.as_ref().and_then(|as_if| as_if(path)))
                    {
                        super::archive_reads::UNPACKED.with(|count| count.set(count.get() + 1));
                        return pretended.map(|pass| (format_guess, pass));
                    }
                    let mut source = open_archive_source(
                        path,
                        trusted,
                        ArchiveLimits::default(),
                        cancel,
                        rar_provider.as_ref(),
                        lha_provider.as_ref(),
                    )?;
                    #[cfg(test)]
                    super::archive_reads::UNPACKED.with(|count| count.set(count.get() + 1));
                    let pass = source.verify_all(cancel, &mut run_budget);
                    Ok((source.archive_format(), pass))
                };
                // Only these two are unpacked by a program that is given up
                // on when it takes too long.
                let unpacked = if is_rar_path(path) || is_lha_path(path) {
                    super::archive_reads::noted_when_long(
                        path,
                        |read| match read {
                            Ok((_, pass)) => super::archive_reads::cut_by_a_timeout(pass),
                            Err(error) => super::archive_reads::timed_out(&open_failure(error)),
                        },
                        unpack,
                    )
                } else {
                    unpack()
                };
                unpacked
                    .or_else(|error| {
                        // Kept for the other lists like any other timeout.
                        let detail = open_failure(&error);
                        if !super::archive_reads::timed_out(&detail) {
                            return Err(error);
                        }
                        let nothing = ArchivePassOutcome {
                            members: Vec::new(),
                            total_members: 0,
                            completion: ArchivePassCompletion::Incomplete {
                                reason: ArchivePassStopReason::SourceError { detail },
                            },
                        };
                        Ok((format_guess, nothing))
                    })
                    .map(|unpacked| (unpacked, false))
            }
        };
        let ((format, mut pass), was_recalled) = match unpacked {
            Ok(unpacked) => unpacked,
            Err(ArchiveMemberSourceError::Cancelled) => return Err(DatAuditError::Cancelled),
            Err(error) => {
                archives.push(DatArchiveAudit {
                    archive_path: path.clone(),
                    outer_identity: None,
                    format: format_guess.to_string(),
                    total_members: 0,
                    completion: ArchivePassCompletion::Incomplete {
                        reason: ArchivePassStopReason::SourceError {
                            detail: open_failure(&error),
                        },
                    },
                    members: Vec::new(),
                    combined_identity: None,
                });
                continue;
            }
        };

        // Nothing was read since the proof when the result was recalled.
        let identity_after = if was_recalled {
            identity_before.clone()
        } else {
            super::archive_reads::identity(path)
        };
        let stable_outer_identity = identity_before.filter(|before| {
            identity_after
                .as_ref()
                .is_some_and(|after| crate::dat::rename_apply::identity_matches(before, after))
        });
        match &stable_outer_identity {
            Some(identity) if !was_recalled => {
                super::archive_reads::keep(path, identity, format, &pass);
            }
            Some(_) => {}
            None => {
                pass.completion = ArchivePassCompletion::Incomplete {
                    reason: ArchivePassStopReason::OuterFileChanged,
                };
            }
        }
        let outer_changed = matches!(
            pass.completion,
            ArchivePassCompletion::Incomplete {
                reason: ArchivePassStopReason::OuterFileChanged
            }
        );
        let members = pass
            .members
            .into_iter()
            .map(|evidence| {
                // A hash-complete member without hashes cannot be matched and
                // must not panic the audit: the source contract is checked
                // here rather than asserted, so a future format implementation
                // that breaks it degrades to "not matched", never to a crash.
                let (verdict, matched_refs) =
                    if let (false, ArchiveMemberStatus::HashComplete, Some(hashes)) =
                        (outer_changed, &evidence.status, evidence.hashes.as_ref())
                    {
                        bytes_hashed = bytes_hashed.saturating_add(evidence.logical_size);
                        let known = KnownFileEvidence::new(
                            format!("{}::#{}", path.display(), evidence.index),
                            &evidence.member_name_display,
                        )
                        .with_size(evidence.logical_size)
                        .with_crc32(&hashes.crc32)
                        .with_md5(&hashes.md5)
                        .with_sha1(&hashes.sha1)
                        .with_sha256(&hashes.sha256);
                        let verdict = audit_one(&known, index);
                        let matched_refs = matched_refs_for_verdict(&verdict, &known, index);
                        (Some(verdict), matched_refs)
                    } else {
                        (None, Vec::new())
                    };
                DatArchiveMemberAudit {
                    evidence,
                    verdict,
                    matched_refs,
                    evidence_sources: Vec::new(),
                }
            })
            .collect();
        let archive_audit = DatArchiveAudit {
            archive_path: path.clone(),
            outer_identity: stable_outer_identity,
            format: format.to_string(),
            total_members: pass.total_members,
            completion: pass.completion,
            members,
            combined_identity: None,
        };
        // `games` is the exact parsed instance `index` (above) was built
        // from - see dat::set's "Runtime DAT binding" doc for why this must
        // never be an independently re-parsed slice.
        sets.extend(classify_archive_sets(
            &archive_audit,
            disk_evidence,
            disk_scan_complete,
            games,
            source_id,
        ));
        archives.push(archive_audit);

        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
    }
    Ok((archives, bytes_hashed, sets))
}

fn is_zip_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

fn is_sevenz_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("7z"))
}

fn is_rar_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rar"))
}

fn is_lha_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("lha") || extension.eq_ignore_ascii_case("lzh")
        })
}

fn annotate_content_matches(
    report: &AuditReport,
    known: &[KnownFileEvidence],
    index: &DatIndex,
    selection: ContentSelectionPolicy,
) -> Vec<DatContentMatch> {
    report
        .entries
        .iter()
        .zip(known.iter())
        .filter_map(|(entry, evidence)| {
            let refs: Vec<DatRomRef> = match &entry.verdict {
                AuditVerdict::Exact { .. } | AuditVerdict::ExactMultipleCandidates { .. } => {
                    verified_candidate_refs(evidence, index)
                }
                AuditVerdict::Probable { .. } | AuditVerdict::ProbableMultipleCandidates { .. } => {
                    evidence
                        .crc32
                        .as_deref()
                        .and_then(|crc| crate::dat::audit::normalise_for_lookup(crc, "CRC32"))
                        .map(|crc| {
                            index
                                .lookup_crc32(&crc)
                                .iter()
                                .filter(|candidate| {
                                    !crate::dat::audit::cryptographic_hash_disagrees(
                                        evidence, candidate,
                                    ) && evidence
                                        .size_bytes
                                        .is_none_or(|size| candidate.size_bytes == Some(size))
                                })
                                .map(SharedRomRef::to_owned_ref)
                                .collect()
                        })
                        .unwrap_or_default()
                }
                AuditVerdict::FilenameOnly { .. } => index
                    .lookup_filename(&evidence.filename)
                    .iter()
                    .map(SharedRomRef::to_owned_ref)
                    .collect(),
                AuditVerdict::Ambiguous { .. }
                | AuditVerdict::NotInDat
                | AuditVerdict::NoUsableEvidence => Vec::new(),
            };
            (!refs.is_empty()).then(|| DatContentMatch {
                local_path: entry.local_path.clone(),
                candidates: refs
                    .into_iter()
                    .map(|candidate| DatContentCandidate {
                        game_name: candidate.game_name.clone(),
                        rom_name: candidate.rom_name.clone(),
                        eligibility: selection.eligibility(&candidate.content_classification),
                        classification: candidate.content_classification.as_ref().clone(),
                        original_metadata: candidate.original_metadata.as_ref().clone(),
                    })
                    .collect(),
            })
        })
        .collect()
}

/// Builds the policy annotation for an audit.
///
/// For every entry whose verdict is `ExactMultipleCandidates`, the matching
/// catalogue ROMs are turned into policy candidates and ranked. The verdict
/// itself is never replaced - `Exact (multiple)` still says what it says - the
/// note just shows the user's preferred order over that already-valid set.
fn annotate_with_policy(
    report: &AuditReport,
    known: &[KnownFileEvidence],
    index: &DatIndex,
    games: &[crate::dat::model::DatGameEntry],
    policy: &EffectiveDatPolicy,
    audited_source_id: &str,
) -> DatAuditPolicyOutcome {
    let source_ordering: Vec<String> = policy
        .source_ordering
        .iter()
        .map(|source| source.display_name.clone())
        .collect();

    // All candidates come from the audited source's own catalogue. Its id and
    // priority are what the ranking attributes them to, so the candidate
    // participates (its source must be in the ordering) and any priority
    // explanation is honest.
    let audited_source = policy
        .source_ordering
        .iter()
        .find(|source| source.id == audited_source_id);

    let mut notes = Vec::new();
    for (entry, evidence) in report.entries.iter().zip(known.iter()) {
        if !matches!(entry.verdict, AuditVerdict::ExactMultipleCandidates { .. }) {
            continue;
        }
        let refs = verified_candidate_refs(evidence, index);
        if refs.len() < 2 {
            continue;
        }
        let candidates: Vec<crate::dat::policy::DatCandidate> = refs
            .iter()
            .filter_map(|rom_ref| {
                let key = rom_ref.key();
                let game = games.get(key.game_index)?;
                let rom = rom_for_key(games, key)?;
                Some(candidate_for_rom(
                    game,
                    rom,
                    audited_source_id,
                    audited_source.map(|source| source.priority).unwrap_or(0),
                ))
            })
            .collect();
        if candidates.len() < 2 {
            continue;
        }
        let resolution = rank_candidates(candidates, policy);
        notes.push(DatPolicyNote {
            local_path: entry.local_path.clone(),
            verdict_label: entry.verdict.label().to_string(),
            resolution,
        });
    }

    DatAuditPolicyOutcome {
        source_ordering,
        notes,
    }
}

fn rom_for_key(
    games: &[DatGameEntry],
    key: DatMemberKey,
) -> Option<&crate::dat::model::DatRomEntry> {
    let game = games.get(key.game_index)?;
    match key.location {
        MemberLocation::TopLevel { rom_index } => game.roms.get(rom_index),
        MemberLocation::DataArea {
            part_index,
            data_area_index,
            member_index,
        } => game
            .parts
            .get(part_index)?
            .data_areas
            .get(data_area_index)?
            .roms
            .get(member_index),
    }
}

/// The candidate catalogue ROMs the file's cryptographic hashes matched, in
/// catalogue order.
///
/// This is deliberately the same collection the verdict uses
/// ([`crate::dat::audit::collect_crypto_candidates`]): every shared algorithm
/// is consulted and the union reported, so the policy annotation and the
/// persisted matched references can never disagree with the verdict about
/// what matched, and a record that publishes only a weaker hash is never
/// hidden (S03-01). `nodump`/`baddump` records are excluded exactly as the
/// verdict excludes them (S03-03).
fn verified_candidate_refs(known: &KnownFileEvidence, index: &DatIndex) -> Vec<DatRomRef> {
    crate::dat::audit::collect_crypto_candidates(known, index)
        .consistent
        .iter()
        .map(SharedRomRef::to_owned_ref)
        .collect()
}

/// Judges each loose `.cue` in `report` as one disc. The sheet and every file
/// it references become the members of a one-disc "archive" handed to the
/// existing set classifier, with verdicts and catalogue positions computed
/// exactly as for archive members. The disc is verified only when the
/// classifier finds one entry `Complete` and every member matched that entry.
fn audit_loose_cue_discs(
    report: &AuditReport,
    known: &[KnownFileEvidence],
    fingerprints: &std::collections::BTreeMap<
        String,
        crate::identity_source::hashing::FileFingerprint,
    >,
    index: &DatIndex,
    games: &[DatGameEntry],
    source_id: &str,
) -> Vec<LooseDiscAudit> {
    let known_by_path: std::collections::BTreeMap<&str, &KnownFileEvidence> = known
        .iter()
        .map(|evidence| (evidence.filepath.as_str(), evidence))
        .collect();
    report
        .entries
        .iter()
        .filter(|entry| {
            Path::new(&entry.local_path)
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
                })
        })
        .map(|entry| {
            let refused = |detail: String| LooseDiscAudit {
                cue_path: entry.local_path.clone(),
                members: Vec::new(),
                verified_game: None,
                detail: Some(detail),
            };
            let cue = Path::new(&entry.local_path);
            let gdi = cue
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gdi"));
            let resolved = if gdi {
                crate::ingestion::gdi::resolve_gdi_all_tracks(cue).map_err(|e| e.to_string())
            } else {
                crate::ingestion::cue_bin::resolve_cue_all_files_lenient(cue)
                    .and_then(|all| all.into_iter().collect::<Result<Vec<_>, _>>())
                    .map_err(|e| e.to_string())
            };
            let companions = match resolved {
                Ok(canonical) => canonical,
                Err(error) => return refused(error),
            };
            // The resolver returns canonical paths; audit entries use the
            // walk's spelling, so map back through the sheet's folder.
            let parent = cue.parent().unwrap_or(Path::new(""));
            let Ok(canonical_parent) = std::fs::canonicalize(parent) else {
                return refused("the sheet's folder could not be read".into());
            };
            let mut paths = vec![entry.local_path.clone()];
            for canonical in companions {
                let Ok(relative) = canonical.strip_prefix(&canonical_parent) else {
                    return refused("a referenced file leaves the sheet's folder".into());
                };
                paths.push(parent.join(relative).to_string_lossy().into_owned());
            }
            let mut members = Vec::with_capacity(paths.len());
            let mut evidence = Vec::with_capacity(paths.len());
            for (position, path) in paths.iter().enumerate() {
                let (Some(file), Some(fingerprint)) =
                    (known_by_path.get(path.as_str()), fingerprints.get(path))
                else {
                    return refused(format!("{path} was not hashed in this audit"));
                };
                let verdict = audit_one(file, index);
                let matched_refs = matched_refs_for_verdict(&verdict, file, index);
                members.push(fingerprint.clone());
                evidence.push(DatArchiveMemberAudit {
                    evidence: ArchiveMemberEvidence {
                        archive_path: cue.to_path_buf(),
                        member_name_raw: file.filename.as_bytes().to_vec(),
                        member_name_display: file.filename.clone(),
                        index: position,
                        logical_size: file.size_bytes.unwrap_or_default(),
                        is_nested_archive: false,
                        status: ArchiveMemberStatus::HashComplete,
                        hashes: Some(crate::dat::archive::ArchiveMemberHashes {
                            crc32: file.crc32.clone().unwrap_or_default(),
                            md5: file.md5.clone().unwrap_or_default(),
                            sha1: file.sha1.clone().unwrap_or_default(),
                            sha256: file.sha256.clone().unwrap_or_default(),
                        }),
                    },
                    verdict: Some(verdict),
                    matched_refs,
                    evidence_sources: Vec::new(),
                });
            }
            let disc = DatArchiveAudit {
                archive_path: cue.to_path_buf(),
                outer_identity: None,
                format: if gdi { "gdi" } else { "cue" }.into(),
                total_members: evidence.len(),
                completion: ArchivePassCompletion::Complete,
                members: evidence,
                combined_identity: None,
            };
            let resolutions = classify_archive_sets(&disc, &[], true, games, source_id);
            let every_member_matched = |game: &str| {
                disc.members.iter().all(|member| {
                    !member.matched_refs.is_empty()
                        && member.matched_refs.iter().all(|r| r.game_name == game)
                })
            };
            match resolutions.as_slice() {
                [one]
                    if one.state == crate::dat::set::SetState::Complete
                        && every_member_matched(&one.identity.game_name) =>
                {
                    LooseDiscAudit {
                        cue_path: entry.local_path.clone(),
                        members,
                        verified_game: Some(one.identity.game_name.clone()),
                        detail: None,
                    }
                }
                [one] => {
                    let game = &one.identity.game_name;
                    // Name the files that differ: those of this disc the
                    // catalogue does not recognise for the entry, and the
                    // entry's files this disc does not have.
                    let differing: Vec<String> = disc
                        .members
                        .iter()
                        .filter(|member| {
                            member.matched_refs.is_empty()
                                || member.matched_refs.iter().any(|r| &r.game_name != game)
                        })
                        .map(|member| member.evidence.member_name_display.clone())
                        .collect();
                    let absent: Vec<&String> = one
                        .members_required
                        .iter()
                        .filter(|name| !one.members_verified.contains(name))
                        .collect();
                    let mut detail = format!(
                        "the disc does not match {game}: {} of {} required files matched",
                        one.members_verified.len(),
                        one.members_required.len()
                    );
                    if !differing.is_empty() {
                        detail.push_str(&format!(
                            "; differing or unrecognised on disc: {}",
                            differing.join(", ")
                        ));
                    }
                    if !absent.is_empty() {
                        detail.push_str(&format!(
                            "; catalogue files not matched: {}",
                            absent
                                .iter()
                                .map(|name| name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    LooseDiscAudit {
                        cue_path: entry.local_path.clone(),
                        members,
                        verified_game: None,
                        detail: Some(detail),
                    }
                }
                [] => LooseDiscAudit {
                    cue_path: entry.local_path.clone(),
                    members,
                    verified_game: None,
                    detail: Some("no file of the disc matched the catalogue exactly".into()),
                },
                _ => LooseDiscAudit {
                    cue_path: entry.local_path.clone(),
                    members,
                    verified_game: None,
                    detail: Some("the disc's files match more than one catalogue entry".into()),
                },
            }
        })
        .collect()
}

fn matched_refs_for_verdict(
    verdict: &AuditVerdict,
    known: &KnownFileEvidence,
    index: &DatIndex,
) -> Vec<DatRomRef> {
    match verdict {
        AuditVerdict::Exact { .. } | AuditVerdict::ExactMultipleCandidates { .. } => {
            verified_candidate_refs(known, index)
        }
        // S03-03: a hash that agrees only with `nodump`/`baddump` records is
        // refused as identity (the verdict is `Ambiguous`), but the records
        // it agrees with are still the honest attribution of these bytes.
        // Set classification needs them to explain "this set is a known bad
        // dump" instead of losing the member entirely. The verdict itself is
        // what grants verification, and it does not.
        AuditVerdict::Ambiguous { .. } => {
            let collected = crate::dat::audit::collect_crypto_candidates(known, index);
            if collected.consistent.is_empty() {
                collected
                    .unverifiable
                    .iter()
                    .map(|(record, _)| record.to_owned_ref())
                    .collect()
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

struct LocalScan {
    files: Vec<PathBuf>,
    /// Known support files (artwork, manuals, metadata) the walk did not take
    /// as candidates. See [`super::audit_targets`].
    support_files_skipped: usize,
    /// The scan hit a configured traversal ceiling (`MAX_SCAN_DEPTH` or
    /// `MAX_SCAN_ENTRIES_EXAMINED`) and stopped early by design. The file
    /// chunk size is not a scan ceiling.
    truncated: bool,
    /// The scan encountered a traversal error - an unreadable directory, a
    /// directory-entry read failure, or a `file_type()` failure - and
    /// silently skipped whatever that entry might have been, rather than
    /// hitting a ceiling on purpose. Deliberately a separate concept from
    /// `truncated`: a ceiling is an intentional, reported stopping point: an
    /// unreadable subtree is missing candidates nobody chose to skip, and a
    /// caller deciding whether it can trust "nothing required was missed"
    /// needs to tell the two apart.
    scan_complete: bool,
}

/// Walks a folder target, or accepts one regular-file target, collecting files
/// in a deterministic order.
///
/// Symlinked *directories* are not descended into: following one can produce a
/// cycle, and a folder that links elsewhere is asking the scan to leave the
/// tree the user chose. Symlinked *files* are collected and left to the read
/// policy, which is the one place in the build that decides whether a link may
/// be followed - duplicating that decision here would be a second, divergent
/// answer to the same question.
fn scan_local_files(
    root: &Path,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    skip_support: bool,
) -> Result<LocalScan, DatAuditError> {
    // Production always uses the real filesystem; only tests inject a
    // failure, and only for one directory they name, to prove the
    // bookkeeping below without depending on chmod (root bypasses
    // permission checks, so a chmod-based test behaves differently under
    // CI-as-root) or an unreproducible TOCTOU race against the real OS.
    scan_local_files_impl(root, cancel, on_progress, &|_| false, skip_support)
}

fn scan_local_files_impl(
    root: &Path,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
    inject_read_dir_failure: &dyn Fn(&Path) -> bool,
    skip_support: bool,
) -> Result<LocalScan, DatAuditError> {
    if crate::dat::rename_apply::is_private_recovery_root(root) {
        return Err(DatAuditError::ScanPath(
            "Recovery holding data requires operator review; it is not a game scan root".into(),
        ));
    }
    if !root.is_absolute() {
        return Err(DatAuditError::ScanPath(
            "the folder path is not absolute".to_string(),
        ));
    }
    let metadata = std::fs::symlink_metadata(root)
        .map_err(|error| DatAuditError::ScanPath(format!("{}: {error}", root.display())))?;
    if metadata.is_file() {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        on_progress(DatAuditProgress::Scanning {
            files_found: 1,
            current_dir: root
                .parent()
                .map(|parent| parent.to_string_lossy().into_owned()),
        });
        return Ok(LocalScan {
            files: vec![root.to_path_buf()],
            support_files_skipped: 0,
            truncated: false,
            scan_complete: true,
        });
    }
    if !metadata.is_dir() {
        return Err(DatAuditError::ScanPath(format!(
            "{} is not a folder or regular file",
            root.display()
        )));
    }

    let mut files: Vec<PathBuf> = Vec::new();
    let mut support_skipped = 0usize;
    let mut truncated = false;
    let mut scan_complete = true;
    let mut examined = 0usize;
    // Breadth-first over an explicit queue rather than recursion, so depth is a
    // number this function controls instead of a property of the call stack.
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));

    while let Some((directory, depth)) = queue.pop_front() {
        if cancelled(cancel) {
            return Err(DatAuditError::Cancelled);
        }
        if inject_read_dir_failure(&directory) {
            scan_complete = false;
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&directory) else {
            // An unreadable subdirectory is skipped, not fatal: one permission
            // problem deep in a library should not throw away the rest of the
            // audit. It does mean this walk cannot claim to have seen every
            // candidate, though - a required disk (or ROM) could be exactly
            // what sits behind the door that would not open.
            scan_complete = false;
            continue;
        };

        let mut children: Vec<PathBuf> = Vec::new();
        for entry in read_dir {
            let Ok(entry) = entry else {
                // A directory-entry read failure loses that one candidate
                // the same way an unreadable directory does.
                scan_complete = false;
                continue;
            };
            examined += 1;
            if examined > MAX_SCAN_ENTRIES_EXAMINED {
                truncated = true;
                break;
            }
            let Ok(file_type) = entry.file_type() else {
                scan_complete = false;
                continue;
            };
            let path = entry.path();
            if crate::dat::rename_apply::is_private_recovery_path(&path) {
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_SCAN_DEPTH {
                    children.push(path);
                } else {
                    truncated = true;
                }
            } else if file_type.is_file() || file_type.is_symlink() {
                if skip_support && super::audit_targets::is_support_file(&path) {
                    support_skipped += 1;
                } else {
                    files.push(path);
                }
            }
        }

        // Sorted per directory so the walk order is stable across runs and
        // across filesystems; `read_dir` order is not defined.
        children.sort();
        for child in children {
            queue.push_back((child, depth + 1));
        }

        on_progress(DatAuditProgress::Scanning {
            files_found: files.len(),
            current_dir: Some(directory.to_string_lossy().into_owned()),
        });
        if truncated && examined >= MAX_SCAN_ENTRIES_EXAMINED {
            break;
        }
    }

    files.sort();
    Ok(LocalScan {
        files,
        support_files_skipped: support_skipped,
        truncated,
        scan_complete,
    })
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn scan_chunks(files: &[PathBuf]) -> impl Iterator<Item = &[PathBuf]> {
    files.chunks(MAX_SCAN_FILES)
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

#[cfg(test)]
mod nested_member_evidence_tests {
    use std::collections::HashMap;

    use super::*;
    use crate::dat::model::{ChecksumAlgorithm, DatChecksum};

    #[test]
    fn exact_crypto_verdict_preserves_nested_candidate_refs_but_filename_only_does_not() {
        let digest = "1111111111111111111111111111111111111111";
        let key = DatMemberKey {
            game_index: 0,
            location: MemberLocation::DataArea {
                part_index: 1,
                data_area_index: 2,
                member_index: 3,
            },
        };
        let candidate = DatRomRef {
            game_index: 0,
            game_name: "Software".to_string(),
            rom_index: 3,
            member_key: key,
            rom_name: "nested.bin".to_string(),
            size_bytes: Some(4),
            checksums: vec![DatChecksum::parse(ChecksumAlgorithm::Sha1, digest).unwrap()],
            status: None,
            merge: None,
            content_classification: Default::default(),
            original_metadata: Default::default(),
            clone_of: None,
        };
        let index = DatIndex {
            parts_of_a_set: Default::default(),
            by_crc32: HashMap::new(),
            by_md5: HashMap::new(),
            by_sha1: HashMap::from([(digest.to_string(), vec![SharedRomRef::new(candidate)])]),
            by_sha256: HashMap::new(),
            by_filename: HashMap::new(),
            game_clone_of: HashMap::new(),
        };
        let known = KnownFileEvidence::new("archive.zip::#0", "nested.bin")
            .with_size(4)
            .with_sha1(digest);
        let exact = AuditVerdict::Exact {
            game_name: "Software".to_string(),
            rom_name: "nested.bin".to_string(),
            algorithm: "SHA-1",
        };

        let matched = matched_refs_for_verdict(&exact, &known, &index);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].key(), key);

        let filename_only = AuditVerdict::FilenameOnly {
            game_name: "Software".to_string(),
            rom_name: "nested.bin".to_string(),
        };
        assert!(matched_refs_for_verdict(&filename_only, &known, &index).is_empty());
    }
    /// S03-03: a member whose hash agrees only with a `baddump` record keeps
    /// that record as its attribution while the verdict refuses to verify it.
    #[test]
    fn bad_dump_attribution_keeps_the_catalogue_record_without_verifying_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.dat");
        let sha1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        std::fs::write(&path, format!(r#"<datafile><header><name>Synthetic</name></header>
          <game name="Bad"><rom name="bad.bin" size="4" sha1="{sha1}" status="baddump"/></game></datafile>"#)).unwrap();
        let parsed = crate::dat::parsers::parse_dat_file(&path, Default::default())
            .unwrap()
            .dat;
        let index = DatIndex::build(&parsed);
        let known = KnownFileEvidence::new("/synthetic/file.bin", "file.bin").with_sha1(sha1);
        let verdict = audit_one(&known, &index);
        assert!(
            matches!(verdict, AuditVerdict::Ambiguous { .. }),
            "{verdict:?}"
        );
        assert!(verified_candidate_refs(&known, &index).is_empty());
        let refs = matched_refs_for_verdict(&verdict, &known, &index);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].game_name, "Bad");
        assert_eq!(refs[0].status.as_deref(), Some("baddump"));
        // An ordinary conflict carries no attribution.
        let conflict = AuditVerdict::Ambiguous { detail: "x".into() };
        let other = KnownFileEvidence::new("/synthetic/other.bin", "other.bin")
            .with_sha1("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert!(matched_refs_for_verdict(&conflict, &other, &index).is_empty());
    }

    #[test]
    fn conflicting_crypto_candidates_never_return_as_verified_identity_refs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.dat");
        let sha1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let md5_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let md5_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        std::fs::write(&path, format!(r#"<datafile><header><name>Synthetic</name></header>
          <game name="Bad"><rom name="bad.bin" size="4" sha1="{sha1}" md5="{md5_a}"/></game>
          <game name="Good"><rom name="good.bin" size="4" sha1="{sha1}" md5="{md5_b}"/></game></datafile>"#)).unwrap();
        let parsed = crate::dat::parsers::parse_dat_file(&path, Default::default())
            .unwrap()
            .dat;
        let index = DatIndex::build(&parsed);
        for held_sha1 in [sha1.to_string(), format!(" {} ", sha1.to_uppercase())] {
            let known = KnownFileEvidence::new("/synthetic/file.bin", "file.bin")
                .with_sha1(held_sha1)
                .with_md5(md5_b);
            let refs = verified_candidate_refs(&known, &index);
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].game_name, "Good");
            assert_eq!(refs[0].key().game_index, 1);
            let verdict = audit_one(&known, &index);
            assert!(
                matches!(verdict, AuditVerdict::Exact { ref game_name, .. } if game_name == "Good")
            );
            assert_eq!(matched_refs_for_verdict(&verdict, &known, &index), refs);
        }
        let only_sha1 = KnownFileEvidence::new("/synthetic/file.bin", "file.bin")
            .with_sha1(format!(" {} ", sha1.to_uppercase()));
        let both = verified_candidate_refs(&only_sha1, &index);
        assert_eq!(both.len(), 2); // Missing MD5 is not a contradiction.
        let contradictory = KnownFileEvidence::new("/synthetic/file.bin", "file.bin")
            .with_sha1(sha1)
            .with_md5("cccccccccccccccccccccccccccccccc");
        assert!(verified_candidate_refs(&contradictory, &index).is_empty());
    }
    #[test]
    fn probable_annotations_do_not_reintroduce_rejected_crc_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.dat");
        std::fs::write(&path, r#"<datafile><header><name>Synthetic</name></header>
          <game name="Bad"><rom name="bad.bin" size="4" crc="abcdef01" sha1="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"/></game>
          <game name="Good"><rom name="good.bin" size="4" crc="abcdef01"/></game></datafile>"#).unwrap();
        let parsed = crate::dat::parsers::parse_dat_file(&path, Default::default())
            .unwrap()
            .dat;
        let index = DatIndex::build(&parsed);
        for crc in ["abcdef01", " ABCDEF01 "] {
            let known = [
                KnownFileEvidence::new("/synthetic/contradictory.bin", "contradictory.bin")
                    .with_size(4)
                    .with_crc32(crc)
                    .with_sha1("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
                KnownFileEvidence::new("/synthetic/crc-only.bin", "crc-only.bin")
                    .with_size(4)
                    .with_crc32(crc),
            ];
            let report = crate::dat::audit::audit_files(&known, &index);
            assert!(
                matches!(&report.entries[0].verdict, AuditVerdict::Probable { game_name, .. } if game_name == "Good")
            );
            assert_eq!(report.summary.probable, 1);
            assert_eq!(report.summary.probable_multiple, 1);
            assert_eq!(report.summary.exact, 0);
            let annotations = annotate_content_matches(
                &report,
                &known,
                &index,
                ContentSelectionPolicy::default(),
            );
            assert_eq!(annotations.len(), 2);
            assert_eq!(annotations[0].local_path, known[0].filepath);
            assert_eq!(
                annotations[0].candidates.len(),
                1,
                "rejected strong evidence must not reappear in annotation"
            );
            assert_eq!(annotations[0].candidates[0].game_name, "Good");
            assert_eq!(annotations[1].local_path, known[1].filepath);
            assert_eq!(
                annotations[1].candidates.len(),
                2,
                "missing SHA-1 does not reject either candidate"
            );
        }
    }
}

#[cfg(test)]
mod local_scan_traversal_tests {
    use super::*;

    fn no_progress(_: DatAuditProgress) {}

    /// A deterministic, portable, non-chmod stand-in for a real traversal
    /// error (an unreadable directory, a directory-entry read failure, a
    /// `file_type()` failure): `chmod`-based fixtures behave differently
    /// under CI running as root (root bypasses the permission check the test
    /// depends on), and racing a real `read_dir` failure against the OS is
    /// not reproducible. `scan_local_files_impl`'s injection hook exercises
    /// exactly the same `scan_complete = false` bookkeeping a real failure
    /// would, without depending on either.
    #[test]
    fn an_injected_read_dir_failure_marks_the_scan_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("unreadable");
        std::fs::create_dir(&broken).unwrap();
        std::fs::write(dir.path().join("ordinary.rom"), b"test").unwrap();
        std::fs::write(broken.join("hidden.rom"), b"test").unwrap();

        let cancel = AtomicBool::new(false);
        let scan = scan_local_files_impl(
            dir.path(),
            &cancel,
            &no_progress,
            &|path| path == broken,
            false,
        )
        .unwrap();

        assert!(
            !scan.scan_complete,
            "an injected traversal failure must mark the scan incomplete"
        );
        assert!(
            !scan.truncated,
            "a traversal error is not the same concept as hitting a ceiling"
        );
        assert!(
            scan.files.iter().any(|f| f.ends_with("ordinary.rom")),
            "files outside the failed directory are still collected"
        );
        assert!(
            !scan.files.iter().any(|f| f.ends_with("hidden.rom")),
            "the file behind the failed directory is genuinely lost, not silently found anyway"
        );
    }

    #[test]
    fn a_clean_traversal_with_no_injected_failure_is_scan_complete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ordinary.rom"), b"test").unwrap();

        let cancel = AtomicBool::new(false);
        let scan =
            scan_local_files_impl(dir.path(), &cancel, &no_progress, &|_| false, false).unwrap();

        assert!(scan.scan_complete);
        assert!(!scan.truncated);
    }

    #[test]
    fn a_regular_file_target_is_a_complete_one_file_scan() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("one.st");
        std::fs::write(&file, b"test").unwrap();

        let cancel = AtomicBool::new(false);
        let scan = scan_local_files_impl(&file, &cancel, &no_progress, &|_| false, false).unwrap();

        assert_eq!(scan.files, vec![file]);
        assert!(scan.scan_complete);
        assert!(!scan.truncated);
    }

    #[test]
    fn more_than_one_chunk_is_processed_without_duplicates_or_omissions() {
        let files: Vec<PathBuf> = (0..(MAX_SCAN_FILES * 2 + 17))
            .map(|index| PathBuf::from(format!("/synthetic/{index:05}.rom")))
            .collect();

        let chunks: Vec<&[PathBuf]> = scan_chunks(&files).collect();
        let flattened: Vec<PathBuf> = chunks
            .iter()
            .flat_map(|chunk| chunk.iter().cloned())
            .collect();

        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), MAX_SCAN_FILES);
        assert_eq!(chunks[1].len(), MAX_SCAN_FILES);
        assert_eq!(chunks[2].len(), 17);
        assert_eq!(flattened, files);
    }
}

#[cfg(test)]
mod combined_audit_tests {
    use super::*;
    use std::io::Write;

    use crate::identity_source::hashing::Crc32;
    use md5::Md5;
    use sha1::{Digest, Sha1};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    const TEST_SHA1: &str = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";

    fn dat(game: &str, rom: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Fixture</name><author>No-Intro</author></header><game name="{game}"><rom name="{rom}" size="4" sha1="{TEST_SHA1}"/></game></datafile>"#
        )
    }

    fn dat_entries(entries: &[(&str, &str, &[u8])]) -> String {
        let games = entries
            .iter()
            .map(|(game, rom, bytes)| {
                format!(
                    r#"<game name="{game}"><rom name="{rom}" size="{}" sha1="{}"/></game>"#,
                    bytes.len(),
                    Sha1::digest(bytes)
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                )
            })
            .collect::<String>();
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Fixture</name><author>No-Intro</author></header>{games}</datafile>"#
        )
    }

    /// A minimal real-world-shaped WHDLoad catalogue record.  The published
    /// Retroplay-derived catalogue is ClrMamePro and checks the outer `.lha`
    /// package, not a slave or an unpacked disk member.
    fn whdload_package_dat(game: &str, package_name: &str, bytes: &[u8]) -> String {
        let mut md5 = Md5::new();
        md5.update(bytes);
        let md5 = md5
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let sha1 = Sha1::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!(
            r#"clrmamepro (
 name "Commodore - Amiga - WHDLoad"
 description "Commodore - Amiga - WHDLoad"
 date "2026-07-05"
 author "MrV2K"
 comment "Retroplay"
)
game (
 name "{game}"
 description "{game}"
 rom ( name "{package_name}" size "{}" crc "{}" md5 "{md5}" sha1 "{sha1}" )
)"#,
            bytes.len(),
            Crc32::of(bytes),
        )
    }

    fn source(path: PathBuf, id: &str) -> CombinedDatAuditSource {
        CombinedDatAuditSource {
            source_id: id.to_string(),
            source_display_name: format!("Catalogue {id}"),
            dat_path: path,
            dat_kind: DatSourceKind::File,
            platform: None,
        }
    }

    fn run(sources: Vec<CombinedDatAuditSource>, root: PathBuf) -> DatAuditOutcome {
        // `Disabled`, never `Default`: this helper backs most of this
        // module's combined-audit tests, and must never read or write the
        // real EmuWiz application-data cache.
        run_combined_dat_audit_with_cache(
            &CombinedDatAuditRequest {
                sources,
                scan_root: root,
                limits: DatLimits::default(),
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap()
    }

    fn software_list_dat(game: &str, title: &str, rom: &str, bytes: &[u8]) -> String {
        let sha1 = Sha1::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!(
            r#"<?xml version="1.0"?><softwarelist name="gx4000" description="Amstrad GX4000"><software name="{game}"><description>{title}</description><year>1990</year><publisher>Ocean</publisher><part name="cart" interface="gx4000_cart"><dataarea name="rom" size="{}"><rom name="{rom}" size="{}" sha1="{sha1}"/></dataarea></part></software></softwarelist>"#,
            bytes.len(),
            bytes.len()
        )
    }

    /// A MAME software list only supports: with another catalogue that names
    /// the file the list neither names it nor makes the catalogues "disagree";
    /// alone it still verifies. Two ordinary catalogues that really disagree
    /// still end as Ambiguous.
    #[test]
    fn a_software_list_never_names_a_file_nor_contradicts_another_catalogue() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"barbarian two";
        std::fs::write(games.join("Barbarian II (1990)(Ocean).bin"), bytes).unwrap();
        let named = tree.path().join("named.dat");
        std::fs::write(
            &named,
            dat_entries(&[("Barbarian II", "Barbarian II.bin", bytes)]),
        )
        .unwrap();
        let other = tree.path().join("other.dat");
        std::fs::write(
            &other,
            dat_entries(&[("Barbarian 2", "Barbarian 2.bin", bytes)]),
        )
        .unwrap();
        let list = tree.path().join("gx4000.xml");
        std::fs::write(
            &list,
            software_list_dat("barb2", "Barbarian II", "barb2.bin", bytes),
        )
        .unwrap();
        let verdict_of = |outcome: &DatAuditOutcome| outcome.report.entries[0].verdict.clone();

        let both = run(
            vec![source(list.clone(), "list"), source(named.clone(), "named")],
            games.clone(),
        );
        match verdict_of(&both) {
            AuditVerdict::Exact { game_name, .. } => assert_eq!(game_name, "Barbarian II"),
            other => panic!("the list must not contradict the named catalogue: {other:?}"),
        }
        assert_eq!(both.evidence_sources.len(), 2, "the list stays as evidence");

        let alone = run(vec![source(list, "list")], games.clone());
        assert!(
            matches!(verdict_of(&alone), AuditVerdict::Exact { .. }),
            "{:?}",
            verdict_of(&alone)
        );

        let disagree = run(vec![source(named, "named"), source(other, "other")], games);
        assert!(
            matches!(verdict_of(&disagree), AuditVerdict::Ambiguous { .. }),
            "{:?}",
            verdict_of(&disagree)
        );
    }

    /// The list verifies by SHA-1 and an ordinary catalogue has the file only by
    /// CRC32: the probable answer neither names nor contradicts, so the combined
    /// verdict is still an exact match (from the list).
    #[test]
    fn a_crc_only_catalogue_does_not_spoil_a_list_that_verified_by_sha1() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"barbarian two";
        std::fs::write(games.join("Barbarian II (1990)(Ocean).bin"), bytes).unwrap();
        let crc = tree.path().join("crc.dat");
        std::fs::write(
            &crc,
            crc_only_dat("Barbarian II", "Barbarian II.bin", bytes),
        )
        .unwrap();
        let list = tree.path().join("gx4000.xml");
        std::fs::write(
            &list,
            software_list_dat("barb2", "Barbarian II", "barb2.bin", bytes),
        )
        .unwrap();
        let both = run(vec![source(crc, "crc"), source(list, "list")], games);
        assert!(
            matches!(both.report.entries[0].verdict, AuditVerdict::Exact { .. }),
            "{:?}",
            both.report.entries[0].verdict
        );
    }

    /// A list that is itself unsure (the same bytes under two entries) never
    /// blocks a match another catalogue verified; alone it still does.
    #[test]
    fn a_lists_own_doubt_never_blocks_a_match_another_catalogue_verified() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"barbarian two";
        std::fs::write(games.join("Barbarian II (1990)(Ocean).bin"), bytes).unwrap();
        let named = tree.path().join("named.dat");
        std::fs::write(
            &named,
            dat_entries(&[("Barbarian II", "Barbarian II.bin", bytes)]),
        )
        .unwrap();
        let one = software_list_dat("barb2", "Barbarian II", "barb2.bin", bytes);
        // The same list says the same bytes twice, under another short name.
        let two = one.replace(
            "</softwarelist>",
            &software_list_dat("barb2a", "Barbarian II (alt)", "barb2a.bin", bytes)
                .split("<software ")
                .nth(1)
                .map(|entry| format!("<software {}", entry.replace("</softwarelist>", "")))
                .unwrap(),
        ) + "</softwarelist>";
        let list = tree.path().join("gx4000.xml");
        std::fs::write(&list, two).unwrap();
        let verdict_of = |outcome: &DatAuditOutcome| outcome.report.entries[0].verdict.clone();

        let both = run(
            vec![source(list.clone(), "list"), source(named, "named")],
            games.clone(),
        );
        assert!(
            matches!(verdict_of(&both), AuditVerdict::Exact { .. }),
            "{:?}",
            verdict_of(&both)
        );
        let alone = run(vec![source(list, "list")], games);
        assert!(
            !matches!(verdict_of(&alone), AuditVerdict::Exact { .. }),
            "{:?}",
            verdict_of(&alone)
        );
    }

    // Only unix files are fingerprinted for the cache (see audit_cache).
    #[cfg(unix)]
    #[test]
    fn combined_audit_reuses_persistent_cache_without_changing_evidence() {
        let tree = tempfile::tempdir().unwrap();
        let dat_path = tree.path().join("fixture.dat");
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let game_path = games.join("game.rom");
        let cache_path = tree.path().join("audit-cache.json");
        let bytes = b"test";
        std::fs::write(&dat_path, dat_entries(&[("Game", "game.rom", bytes)])).unwrap();
        std::fs::write(&game_path, bytes).unwrap();
        let request = CombinedDatAuditRequest {
            sources: vec![source(dat_path, "fixture")],
            scan_root: games,
            limits: DatLimits::default(),
        };

        let first = run_combined_dat_audit_with_cache(
            &request,
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::At(cache_path.clone()),
        )
        .unwrap();
        assert_eq!(first.cache.cache_eligible, 1);
        assert_eq!(first.cache.cache_hits, 0);
        assert_eq!(first.cache.files_hashed, 1);
        assert!(cache_path.exists());

        let second = run_combined_dat_audit_with_cache(
            &request,
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::At(cache_path),
        )
        .unwrap();
        assert_eq!(second.cache.cache_eligible, 1);
        assert_eq!(second.cache.cache_hits, 1);
        assert_eq!(second.cache.files_hashed, 0);
        assert_eq!(first.report, second.report);
        assert_eq!(first.evidence_sources, second.evidence_sources);

        let disabled = run_combined_dat_audit_with_cache(
            &request,
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap();
        assert_eq!(first.report, disabled.report);
        assert_eq!(first.evidence_sources, disabled.evidence_sources);
    }

    fn crc_only_dat(game: &str, rom: &str, bytes: &[u8]) -> String {
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Fixture</name></header><game name="{game}"><rom name="{rom}" size="{}" crc="{}"/></game></datafile>"#,
            bytes.len(),
            crate::identity_source::hashing::Crc32::of(bytes)
        )
    }

    /// S03-06: two catalogues whose CRC32-only records name different games
    /// for the same bytes disagree. The combined verdict must say so in
    /// either configuration order, never adopt the first catalogue's Probable.
    #[test]
    fn s03_06_combined_probable_disagreement_is_ambiguous_in_either_order() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"same bytes";
        std::fs::write(games.join("thing.rom"), bytes).unwrap();
        let first = tree.path().join("first.dat");
        let second = tree.path().join("second.dat");
        std::fs::write(&first, crc_only_dat("Alpha", "alpha.rom", bytes)).unwrap();
        std::fs::write(&second, crc_only_dat("Beta", "beta.rom", bytes)).unwrap();

        let forward = run(
            vec![source(first.clone(), "one"), source(second.clone(), "two")],
            games.clone(),
        );
        let reverse = run(vec![source(second, "two"), source(first, "one")], games);
        for outcome in [&forward, &reverse] {
            assert_eq!(outcome.report.entries.len(), 1);
            match &outcome.report.entries[0].verdict {
                AuditVerdict::Ambiguous { detail } => {
                    assert!(detail.contains("Alpha / alpha.rom"), "{detail}");
                    assert!(detail.contains("Beta / beta.rom"), "{detail}");
                }
                other => panic!("expected a catalogue disagreement, got {other:?}"),
            }
            assert!(outcome.evidence_sources.is_empty());
        }
        assert_eq!(forward.report, reverse.report);
    }

    /// The release number in front of a name is no disagreement; anything
    /// else, or a match by MD5 alone, is.
    #[test]
    fn a_release_number_in_one_catalogue_leaves_the_plain_name() {
        let row = |game: &str, by: &'static str| ((), game.to_string(), format!("{game}.nds"), by);
        for number in ["2921", "x476", "z002", "xB14"] {
            let (plain, numbered) = ("Game (USA)", format!("{number} - Game (USA)"));
            let sha = |game: &str| row(game, "SHA-1");
            assert_eq!(named_by(&[sha(plain), sha(&numbered)]), Some(0));
            assert_eq!(named_by(&[sha(&numbered), sha(plain)]), Some(1));
            assert_eq!(named_by(&[sha(&numbered), sha("Game (Europe)")]), None);
            assert_eq!(named_by(&[row(&numbered, "MD5"), sha(plain)]), None);
        }
        assert_eq!(
            named_by(&[row("Game", "MD5"), row("Game", "SHA-1")]),
            Some(0)
        );
        assert_eq!(named_by::<()>(&[]), None);
    }

    /// S03-03 across catalogues: a good record in one DAT and a `baddump`
    /// record with the same hash in another is a dump-status disagreement,
    /// never an Exact match, in either configuration order.
    #[test]
    fn s03_03_exact_in_one_catalogue_and_baddump_in_another_is_ambiguous() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"disputed bytes";
        std::fs::write(games.join("thing.rom"), bytes).unwrap();
        let sha1 = Sha1::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let good = tree.path().join("good.dat");
        let bad = tree.path().join("bad.dat");
        std::fs::write(&good, dat_entries(&[("Game", "game.rom", bytes)])).unwrap();
        std::fs::write(&bad, format!(
            r#"<?xml version="1.0"?><datafile><header><name>Fixture</name></header><game name="Game"><rom name="game.rom" size="{}" sha1="{sha1}" status="baddump"/></game></datafile>"#,
            bytes.len()
        )).unwrap();
        let forward = run(
            vec![source(good.clone(), "one"), source(bad.clone(), "two")],
            games.clone(),
        );
        let reverse = run(vec![source(bad, "two"), source(good, "one")], games);
        for outcome in [&forward, &reverse] {
            match &outcome.report.entries[0].verdict {
                AuditVerdict::Ambiguous { detail } => {
                    assert!(detail.contains("dump status"), "{detail}");
                    assert!(detail.contains("baddump"), "{detail}");
                }
                other => panic!("expected a dump-status disagreement, got {other:?}"),
            }
            assert!(outcome.evidence_sources.is_empty());
        }
        assert_eq!(forward.report, reverse.report);
    }

    /// Catalogues whose Probable verdicts agree still yield one Probable.
    #[test]
    fn s03_06_agreeing_probable_catalogues_stay_probable() {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let bytes = b"same bytes";
        std::fs::write(games.join("thing.rom"), bytes).unwrap();
        let first = tree.path().join("first.dat");
        let second = tree.path().join("second.dat");
        std::fs::write(&first, crc_only_dat("Alpha", "alpha.rom", bytes)).unwrap();
        std::fs::write(&second, crc_only_dat("Alpha", "alpha.rom", bytes)).unwrap();
        let outcome = run(vec![source(first, "one"), source(second, "two")], games);
        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Probable { ref game_name, .. } if game_name == "Alpha"
        ));
    }

    /// S03-02 / D3-02: a warm cache must not turn a same-size in-place
    /// rewrite with a restored mtime into a verified Exact match.
    #[cfg(unix)]
    #[test]
    fn combined_audit_rehashes_a_same_size_rewrite_with_restored_mtime() {
        let tree = tempfile::tempdir().unwrap();
        let dat_path = tree.path().join("fixture.dat");
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let game_path = games.join("game.rom");
        let cache_path = tree.path().join("audit-cache.json");
        std::fs::write(&dat_path, dat_entries(&[("Game", "game.rom", b"test")])).unwrap();
        std::fs::write(&game_path, b"test").unwrap();
        let request = CombinedDatAuditRequest {
            sources: vec![source(dat_path, "fixture")],
            scan_root: games,
            limits: DatLimits::default(),
        };
        let audit = || {
            run_combined_dat_audit_with_cache(
                &request,
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                &|_| {},
                AuditCacheConfig::At(cache_path.clone()),
            )
            .unwrap()
        };
        let warm = audit();
        assert!(matches!(
            warm.report.entries[0].verdict,
            AuditVerdict::Exact { .. }
        ));

        crate::dat::sources::audit_cache::rewrite_in_place_keeping_mtime(&game_path, b"tesT");

        let after = audit();
        assert_eq!(after.cache.cache_hits, 0, "stale hashes were reused");
        assert_eq!(after.cache.files_hashed, 1);
        assert!(
            !matches!(after.report.entries[0].verdict, AuditVerdict::Exact { .. }),
            "changed bytes reported as {:?}",
            after.report.entries[0].verdict
        );
        let cold = run(request.sources.clone(), request.scan_root.clone());
        assert_eq!(after.report, cold.report);
    }

    fn write_zip(path: &Path, members: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        for (name, bytes) in members {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    fn write_7z(path: &Path, member_name: &str, bytes: &[u8]) {
        let mut entry = sevenz_rust2::ArchiveEntry::new();
        entry.name = member_name.to_string();
        entry.has_stream = true;
        entry.size = bytes.len() as u64;
        let mut writer =
            sevenz_rust2::ArchiveWriter::new(std::fs::File::create(path).unwrap()).unwrap();
        writer
            .push_archive_entry(entry, Some(std::io::Cursor::new(bytes)))
            .unwrap();
        writer.finish().unwrap();
    }

    fn write_lha(path: &Path, members: &[(&str, &[u8])]) {
        let mut archive = Vec::new();
        for (name, bytes) in members {
            assert!(name.len() <= u8::MAX as usize);
            let header_size = name.len() + 23;
            assert!(header_size <= u8::MAX as usize);
            let start = archive.len();
            archive.extend([header_size as u8, 0]);
            archive.extend_from_slice(b"-lh0-");
            archive.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            archive.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            archive.extend_from_slice(&0_u32.to_le_bytes());
            archive.extend([0x20, 0, name.len() as u8]);
            archive.extend_from_slice(name.as_bytes());
            archive.extend_from_slice(&lha_crc16(bytes).to_le_bytes());
            archive.push(0);
            archive[start + 1] = archive[start + 2..]
                .iter()
                .take(header_size)
                .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
            archive.extend_from_slice(bytes);
        }
        archive.push(0);
        std::fs::write(path, archive).unwrap();
    }

    fn lha_crc16(bytes: &[u8]) -> u16 {
        let mut crc = 0_u16;
        for byte in bytes {
            crc ^= u16::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xa001
                } else {
                    crc >> 1
                };
            }
        }
        crc
    }

    fn lha_available() -> bool {
        LhaProvider::discover(Duration::from_secs(10)).is_ok()
    }

    #[test]
    fn one_exact_source_is_verified_without_writing_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let rom_path = dir.path().join("messy-name.bin");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&rom_path, b"test").unwrap();
        let before = std::fs::read(&rom_path).unwrap();

        let outcome = run(vec![source(dat_path, "no-intro")], rom_path.clone());

        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Exact { .. }
        ));
        assert_eq!(outcome.evidence_sources.len(), 1);
        assert_eq!(outcome.evidence_sources[0].source_id, "no-intro");
        assert_eq!(std::fs::read(&rom_path).unwrap(), before);
    }

    #[test]
    fn agreeing_exact_catalogues_preserve_both_provenances() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let rom = dir.path().join("source.bin");
        std::fs::write(&first, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&second, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&rom, b"test").unwrap();

        let outcome = run(vec![source(first, "one"), source(second, "two")], rom);

        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Exact { .. }
        ));
        assert_eq!(outcome.evidence_sources.len(), 2);
        assert_eq!(outcome.evidence_sources[0].source_id, "one");
        assert_eq!(outcome.evidence_sources[1].source_id, "two");
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        assert!(
            plan.proposals[0]
                .source_display_name
                .contains("Catalogue one")
        );
        assert!(
            plan.proposals[0]
                .source_display_name
                .contains("Catalogue two")
        );
    }

    #[test]
    fn conflicting_exact_catalogues_are_ambiguous_and_non_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let rom = dir.path().join("source.bin");
        std::fs::write(&first, dat("Game A", "a.bin")).unwrap();
        std::fs::write(&second, dat("Game B", "b.bin")).unwrap();
        std::fs::write(&rom, b"test").unwrap();

        let outcome = run(vec![source(first, "one"), source(second, "two")], rom);

        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Ambiguous { .. }
        ));
        assert!(outcome.evidence_sources.is_empty());
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn agreeing_names_with_conflicting_explicit_platforms_are_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let rom = dir.path().join("source.bin");
        std::fs::write(&first, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&second, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&rom, b"test").unwrap();

        let mut first_source = source(first, "one");
        first_source.platform = Some("nintendo-nes".to_string());
        let mut second_source = source(second, "two");
        second_source.platform = Some("sega-mega-drive".to_string());
        let outcome = run(vec![first_source, second_source], rom);

        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Ambiguous { .. }
        ));
        assert!(outcome.evidence_sources.is_empty());
    }

    #[test]
    fn no_match_remains_unmatched() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let rom = dir.path().join("source.bin");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&rom, b"other").unwrap();

        let outcome = run(vec![source(dat_path, "one")], rom);

        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::NotInDat
        ));
    }

    #[test]
    fn combined_archive_outer_is_visible_but_never_raw_hash_matched_or_planned() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("source.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        // It need not be a valid archive: the combined loose slice must not
        // inspect outer bytes as though they were a ROM.
        std::fs::write(&archive, b"test").unwrap();

        let outcome = run(vec![source(dat_path, "one")], archive);

        assert_eq!(outcome.report.entries.len(), 1);
        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::NoUsableEvidence
        ));
        assert_eq!(outcome.unhashed.len(), 1);
        assert_eq!(outcome.unhashed[0].code, "combined-container-deferred");
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn one_member_zip_exact_match_produces_a_safe_outer_rename_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("random-name.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&archive, &[("game.bin", b"test")]);
        let before = std::fs::read(&archive).unwrap();

        let outcome = run(vec![source(dat_path, "one")], archive.clone());

        assert_eq!(outcome.archives.len(), 1);
        let identity = outcome.archives[0].combined_identity.as_ref().unwrap();
        assert_eq!(identity.game_name, "Canonical Game");
        assert_eq!(identity.rom_name, "canonical.bin");
        assert_eq!(identity.evidence_sources.len(), 1);
        assert_eq!(std::fs::read(&archive).unwrap(), before);
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        assert!(plan.proposals[0].is_outer_archive);
        assert_eq!(
            plan.proposals[0].proposed_basename.as_deref(),
            Some("Canonical Game.zip")
        );
    }

    #[test]
    fn one_member_zip_preserves_agreeing_multi_source_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let archive = dir.path().join("random.zip");
        std::fs::write(&first, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&second, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&archive, &[("game.bin", b"test")]);

        let outcome = run(vec![source(first, "one"), source(second, "two")], archive);

        let identity = outcome.archives[0].combined_identity.as_ref().unwrap();
        assert_eq!(identity.evidence_sources.len(), 2);
    }

    #[test]
    fn conflicting_archive_member_evidence_is_non_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let archive = dir.path().join("random.zip");
        std::fs::write(&first, dat("Game A", "a.bin")).unwrap();
        std::fs::write(&second, dat("Game B", "b.bin")).unwrap();
        write_zip(&archive, &[("game.bin", b"test")]);

        let outcome = run(vec![source(first, "one"), source(second, "two")], archive);

        assert!(outcome.archives[0].combined_identity.is_none());
        assert!(matches!(
            outcome.archives[0].members[0].verdict,
            Some(AuditVerdict::Ambiguous { .. })
        ));
    }

    #[test]
    fn multi_member_zip_is_non_actionable_even_when_one_member_matches() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("bundle.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&archive, &[("game.bin", b"test"), ("readme.txt", b"notes")]);

        let outcome = run(vec![source(dat_path, "one")], archive);

        assert!(outcome.archives[0].combined_identity.is_none());
    }

    #[test]
    fn multi_member_zip_with_two_exact_games_is_non_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("two.dat");
        let archive = dir.path().join("two-games.zip");
        std::fs::write(
            &dat_path,
            dat_entries(&[
                ("Game A", "a.bin", b"first"),
                ("Game B", "b.bin", b"second"),
            ]),
        )
        .unwrap();
        write_zip(&archive, &[("a.bin", b"first"), ("b.bin", b"second")]);

        let outcome = run(vec![source(dat_path, "one")], archive);

        assert!(outcome.archives[0].combined_identity.is_none());
        assert!(
            outcome.archives[0]
                .members
                .iter()
                .all(|member| matches!(member.verdict, Some(AuditVerdict::Exact { .. })))
        );
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        // Both members are genuinely verified (exact, combined-audit
        // evidence), so this must not vanish from the plan entirely - but it
        // stays non-actionable: two hash-complete members can never be a
        // single outer-rename identity.
        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(
            plan.proposals[0].state,
            crate::dat::rename_plan::ProposalState::Unsupported
        );
        assert!(!plan.proposals[0].actionable);
        assert_eq!(plan.counts.suggested, 0);
    }

    #[test]
    fn unmatched_or_corrupt_zip_never_gets_an_outer_identity() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let unmatched = dir.path().join("unmatched.zip");
        let corrupt = dir.path().join("corrupt.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&unmatched, &[("game.bin", b"other")]);
        std::fs::write(&corrupt, b"not a zip").unwrap();

        let unmatched_outcome = run(vec![source(dat_path.clone(), "one")], unmatched);
        assert!(unmatched_outcome.archives[0].combined_identity.is_none());
        let corrupt_outcome = run(vec![source(dat_path, "one")], corrupt);
        assert!(corrupt_outcome.archives[0].combined_identity.is_none());
        assert!(!matches!(
            corrupt_outcome.archives[0].completion,
            ArchivePassCompletion::Complete
        ));
    }

    #[test]
    fn nested_zip_member_is_non_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("nested.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&archive, &[("inner.zip", b"test")]);

        let outcome = run(vec![source(dat_path, "one")], archive);

        assert!(outcome.archives[0].combined_identity.is_none());
    }

    #[test]
    fn traversal_named_member_is_never_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("unsafe.zip");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_zip(&archive, &[("../game.bin", b"test")]);

        let outcome = run(vec![source(dat_path, "one")], archive);

        assert!(outcome.archives[0].combined_identity.is_none());
    }

    #[test]
    fn one_member_7z_exact_match_is_shown_but_the_file_keeps_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("random.7z");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        write_7z(&archive, "game.bin", b"test");

        let outcome = run(vec![source(dat_path, "one")], archive);
        let identity = outcome.archives[0].combined_identity.as_ref().unwrap();
        assert_eq!(identity.game_name, "Canonical Game");
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        // Owner decision (26 Nov 2026): a 7z keeps its file name.
        assert_eq!(plan.proposals[0].proposed_basename, None);
        assert!(!plan.proposals[0].actionable);
    }

    #[test]
    fn whdload_clrmamepro_whole_package_hash_proposes_an_lha_rename() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("whdload.dat");
        let archive = dir.path().join("messy-name.lha");
        write_lha(
            &archive,
            &[
                ("Game/Game.Slave", b"a WHDLoad slave"),
                ("Game/Disk.1", b"game data"),
            ],
        );
        let bytes = std::fs::read(&archive).unwrap();
        std::fs::write(
            &dat_path,
            whdload_package_dat("Canonical WHDLoad Game", "Canonical_v1.0_0001.lha", &bytes),
        )
        .unwrap();

        let outcome = run(vec![source(dat_path, "whdload-catalogue")], archive.clone());
        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Exact { .. }
        ));
        assert_eq!(outcome.evidence_sources.len(), 1);
        assert_eq!(
            outcome.evidence_sources[0].game_name,
            "Canonical WHDLoad Game"
        );
        assert_eq!(
            outcome.evidence_sources[0].rom_name,
            "Canonical_v1.0_0001.lha"
        );
        assert!(matches!(
            outcome.archives[0].completion,
            ArchivePassCompletion::Complete
        ));
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(
            plan.proposals[0].proposed_basename.as_deref(),
            Some("Canonical_v1.0_0001.lha")
        );
        assert_eq!(std::fs::read(&archive).unwrap(), bytes);
    }

    #[test]
    fn exact_outer_hash_cannot_promote_a_corrupt_lha_package() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("whdload.dat");
        let archive = dir.path().join("broken.lha");
        let bytes = b"not an LHA package";
        std::fs::write(&archive, bytes).unwrap();
        std::fs::write(
            &dat_path,
            whdload_package_dat("Incorrectly catalogued bytes", "broken.lha", bytes),
        )
        .unwrap();

        let outcome = run(vec![source(dat_path, "whdload-catalogue")], archive);
        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::NoUsableEvidence
        ));
        assert!(matches!(
            outcome.archives[0].completion,
            ArchivePassCompletion::Incomplete { .. }
        ));
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn exact_outer_hash_cannot_promote_an_lha_whose_member_the_policy_refuses() {
        use crate::dat::archive::lha_header::fixtures::{Entry, archive};
        if !lha_available() {
            return;
        }
        // The bounded pass completes, but the only member is a link disguised
        // with a file-like method: the package is not safely accounted for.
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("whdload.dat");
        let path = dir.path().join("linked.lha");
        let mut link = Entry::amiga_link("Game.rom", 0x61, "Other.rom").level(1);
        link.method = *b"-lh0-";
        link.payload = b"rom bytes".to_vec();
        let bytes = archive(&[link]);
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(
            &dat_path,
            whdload_package_dat("Linked package", "linked.lha", &bytes),
        )
        .unwrap();
        let outcome = run(vec![source(dat_path, "whdload-catalogue")], path);
        assert!(matches!(
            outcome.archives[0].completion,
            ArchivePassCompletion::Complete
        ));
        assert!(matches!(
            outcome.archives[0].members[0].evidence.status,
            ArchiveMemberStatus::NotVerified { .. }
        ));
        assert!(matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::NoUsableEvidence
        ));
    }

    /// A file whose name cannot be proven is not read. The package is known by
    /// its slave all the same, unless the unread file is a slave itself; and
    /// its own checksum never makes a partly read package verified.
    #[test]
    fn an_unread_file_never_helps_a_whdload_package_to_an_identity() {
        use crate::dat::archive::lha_header::fixtures::{Entry, archive};
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let slave = b"validated WHDLoad slave fixture";
        let slaves = dir.path().join("slaves.dat");
        std::fs::write(
            &slaves,
            dat_entries(&[("Game A", "Game/Game.Slave", slave)]),
        )
        .unwrap();
        let latin = |name: &[u8]| {
            let mut entry = Entry::amiga("x", b"unread").level(1);
            entry.name = name.to_vec();
            entry
        };
        let link = Entry::amiga_link("Game/Link.Slave", 0x61, "Game.Slave").level(1);
        for (unread, known) in [
            (latin(b"Game/Espa\xf1ol"), true),
            (latin(b"Game/Espa\xf1ol.Slave"), false),
            (link, true),
        ] {
            let game = Entry::amiga("Game/Game.Slave", slave).level(1);
            let bytes = archive(&[unread, game]);
            let path = dir.path().join("package.lha");
            std::fs::write(&path, &bytes).unwrap();
            let outcome = run(vec![source(slaves.clone(), "slaves")], path.clone());
            let identity = outcome.archives[0].combined_identity.as_ref();
            assert_eq!(
                identity.map(|i| i.game_name.as_str()),
                known.then_some("Game A")
            );
            let whole = dir.path().join("whole.dat");
            std::fs::write(
                &whole,
                whdload_package_dat("Package", "package.lha", &bytes),
            )
            .unwrap();
            let outcome = run(vec![source(whole, "whdload-catalogue")], path);
            assert!(matches!(
                outcome.report.entries[0].verdict,
                AuditVerdict::NoUsableEvidence
            ));
        }
    }

    #[test]
    fn whdload_lha_with_exact_slave_evidence_proposes_an_outer_rename() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("whdload.dat");
        let archive = dir.path().join("Superfrog_v1.2_0035.lha");
        let slave = b"validated WHDLoad slave fixture";
        write_lha(
            &archive,
            &[
                ("Game/Game.Slave", slave),
                ("Game/ReadMe", b"supporting text"),
            ],
        );
        std::fs::write(
            &dat_path,
            dat_entries(&[("Canonical WHDLoad Game", "Game/Game.Slave", slave)]),
        )
        .unwrap();
        let before = std::fs::read(&archive).unwrap();

        let outcome = run(vec![source(dat_path, "whdload-catalogue")], archive.clone());
        let identity = outcome.archives[0].combined_identity.as_ref().unwrap();
        assert_eq!(identity.game_name, "Canonical WHDLoad Game");
        assert_eq!(identity.member_name, "Game/Game.Slave");
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(
            plan.proposals[0].proposed_basename.as_deref(),
            Some("Canonical WHDLoad Game.lha")
        );
        assert_eq!(std::fs::read(&archive).unwrap(), before);
    }

    #[test]
    fn whdload_filename_without_exact_slave_evidence_is_not_actionable() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("whdload.dat");
        let archive = dir.path().join("Superfrog_v1.2_0035.lha");
        write_lha(&archive, &[("Game/Game.Slave", b"not catalogued")]);
        std::fs::write(
            &dat_path,
            dat_entries(&[("Superfrog", "Game/Game.Slave", b"different bytes")]),
        )
        .unwrap();

        let outcome = run(vec![source(dat_path, "whdload-catalogue")], archive);
        assert!(outcome.archives[0].combined_identity.is_none());
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn slave_named_member_cannot_repurpose_an_exact_non_slave_catalogue_record() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("disk.dat");
        let archive = dir.path().join("lookalike.lha");
        let bytes = b"exact bytes but not a WHDLoad slave catalogue record";
        write_lha(&archive, &[("Game/Game.Slave", bytes)]);
        std::fs::write(
            &dat_path,
            dat_entries(&[("Different Representation", "Game/Disk.1", bytes)]),
        )
        .unwrap();

        let outcome = run(vec![source(dat_path, "disk-catalogue")], archive);
        // A catalogue without any `.slave` record cannot identify an
        // internal WHDLoad slave, so the bounded reader is not even opened.
        // That performance gate must still leave the package non-actionable.
        assert!(outcome.archives.is_empty());
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn corrupt_lha_stays_visible_and_non_actionable() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dat_path = dir.path().join("one.dat");
        let archive = dir.path().join("broken.lha");
        std::fs::write(&dat_path, dat("Canonical Game", "canonical.bin")).unwrap();
        std::fs::write(&archive, b"not an LHA archive").unwrap();

        let outcome = run(vec![source(dat_path, "one")], archive);
        // No whole-package or slave-capable catalogue record exists, so a
        // corrupt LHA is left visible as an unmatched file without launching
        // the optional decompressor. The exact-outer-hash test above proves a
        // corrupt package can never become actionable when a catalogue does
        // claim its bytes.
        assert!(outcome.archives.is_empty());
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn whdload_lha_conflicting_catalogues_and_unsafe_member_are_non_actionable() {
        if !lha_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.dat");
        let second = dir.path().join("second.dat");
        let conflict = dir.path().join("conflict.lha");
        let unsafe_path = dir.path().join("unsafe.lha");
        let slave = b"same slave";
        write_lha(&conflict, &[("Game/Game.Slave", slave)]);
        write_lha(&unsafe_path, &[("../Game.Slave", slave)]);
        std::fs::write(&first, dat_entries(&[("Game A", "Game/Game.Slave", slave)])).unwrap();
        std::fs::write(
            &second,
            dat_entries(&[("Game B", "Game/Game.Slave", slave)]),
        )
        .unwrap();

        let conflict_outcome = run(
            vec![source(first.clone(), "one"), source(second, "two")],
            conflict,
        );
        assert!(conflict_outcome.archives[0].combined_identity.is_none());
        let unsafe_outcome = run(vec![source(first, "one")], unsafe_path);
        assert!(unsafe_outcome.archives[0].combined_identity.is_none());
        assert!(matches!(
            unsafe_outcome.archives[0].members[0].evidence.status,
            ArchiveMemberStatus::NotVerified {
                reason: "unsafe member path"
            }
        ));
    }

    // ---- S03-05: header-aware matching (NES, Atari Lynx, Atari 7800) -------

    fn sha1_of(bytes: &[u8]) -> String {
        use sha1::digest::Digest;
        let digest = sha1::Sha1::digest(bytes);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Deterministic, non-trivial payload so a wrong offset changes the hash.
    fn payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn nes_file(prg: u8, chr: u8, body_len: usize) -> (Vec<u8>, Vec<u8>) {
        let mut header = vec![0_u8; 16];
        header[..4].copy_from_slice(b"NES\x1a");
        header[4] = prg;
        header[5] = chr;
        let body = payload(body_len, 7);
        ([header, body.clone()].concat(), body)
    }

    fn lynx_file(pages: u16) -> (Vec<u8>, Vec<u8>) {
        let mut header = vec![0_u8; 64];
        header[..4].copy_from_slice(b"LYNX");
        header[4..6].copy_from_slice(&pages.to_le_bytes());
        let body = payload(usize::from(pages) * 256, 3);
        ([header, body.clone()].concat(), body)
    }

    fn a7800_file(body_len: u32) -> (Vec<u8>, Vec<u8>) {
        let mut header = vec![0_u8; 128];
        header[1..10].copy_from_slice(b"ATARI7800");
        header[49..53].copy_from_slice(&body_len.to_be_bytes());
        let body = payload(body_len as usize, 5);
        ([header, body.clone()].concat(), body)
    }

    fn headerless_dat(entries: &[(&str, &str, &[u8])]) -> String {
        let games: String = entries
            .iter()
            .map(|(game, rom, bytes)| {
                format!(
                    r#"<game name="{game}"><rom name="{rom}" size="{}" crc="{}" sha1="{}"/></game>"#,
                    bytes.len(),
                    Crc32::of(bytes),
                    sha1_of(bytes)
                )
            })
            .collect();
        format!(
            r#"<?xml version="1.0"?><datafile><header><name>Fixture</name></header>{games}</datafile>"#
        )
    }

    /// One file in a scan folder, one catalogue. Returns the outcome and the
    /// file's path.
    fn header_case(
        file_name: &str,
        bytes: &[u8],
        dat_entries: &[(&str, &str, &[u8])],
        platform: Option<&str>,
    ) -> (DatAuditOutcome, PathBuf, tempfile::TempDir) {
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let path = games.join(file_name);
        std::fs::write(&path, bytes).unwrap();
        let dat = tree.path().join("catalogue.dat");
        std::fs::write(&dat, headerless_dat(dat_entries)).unwrap();
        let mut catalogue = source(dat, "one");
        catalogue.platform = platform.map(str::to_string);
        (run(vec![catalogue], games), path, tree)
    }

    fn only_verdict(outcome: &DatAuditOutcome) -> &AuditVerdict {
        assert_eq!(outcome.report.entries.len(), 1);
        &outcome.report.entries[0].verdict
    }

    #[test]
    fn s03_05_headered_nes_matches_after_header_removal_and_keeps_full_file_identity() {
        let (full, body) = nes_file(1, 1, 16 * 1024 + 8 * 1024);
        let (outcome, path, _tree) = header_case(
            "game.nes",
            &full,
            &[("Game (USA)", "Game (USA).nes", &body)],
            Some("NES"),
        );
        let AuditVerdict::Exact {
            game_name,
            rom_name,
            algorithm,
        } = only_verdict(&outcome)
        else {
            panic!("expected an exact match, got {:?}", only_verdict(&outcome));
        };
        assert_eq!(game_name, "Game (USA)");
        assert_eq!(rom_name, "Game (USA).nes");
        assert_eq!(*algorithm, "SHA-1 after header removal");

        let hashes = &outcome.known_hashes[&path.to_string_lossy().into_owned()];
        let removal = hashes.header_removal.as_ref().expect("recorded separately");
        assert_eq!(removal.transform_id, "ines-header-strip-16");
        assert_eq!(removal.header_len, 16);
        assert_eq!(removal.headerless_size, body.len() as u64);
        assert_eq!(removal.headerless_sha1, sha1_of(&body));
        // The whole-file identity is the headered file's, untouched.
        assert_eq!(hashes.sha1.as_deref(), Some(sha1_of(&full).as_str()));
        assert_eq!(hashes.size_bytes, Some(full.len() as u64));
        assert!(hashes.fingerprint.is_some());
        // Read-only: the ROM on disk is byte-identical.
        assert_eq!(std::fs::read(&path).unwrap(), full);
        // Evidence provenance names the header removal, not a plain SHA-1.
        assert_eq!(outcome.evidence_sources.len(), 1);
        assert_eq!(
            outcome.evidence_sources[0].algorithm,
            "SHA-1 after header removal"
        );

        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        let proposal = &plan.proposals[0];
        assert_eq!(
            proposal.proposed_basename.as_deref(),
            Some("Game (USA).nes")
        );
        assert!(
            proposal
                .verdict_label
                .contains("matched after header removal"),
            "{}",
            proposal.verdict_label
        );
        assert!(
            proposal
                .explanations
                .iter()
                .any(|line| line.contains("Matched after header removal")),
            "{:?}",
            proposal.explanations
        );
        // Bound to the whole-file fingerprint the audit took.
        assert_eq!(proposal.audited_fingerprint, hashes.fingerprint);
    }

    #[test]
    fn s03_05_lynx_and_atari_7800_headers_match_after_removal() {
        let (lynx, lynx_body) = lynx_file(512);
        let (outcome, _, _tree) = header_case(
            "cart.lnx",
            &lynx,
            &[("Cart (USA)", "Cart (USA).lnx", &lynx_body)],
            Some("Atari Lynx"),
        );
        assert!(matches!(
            only_verdict(&outcome),
            AuditVerdict::Exact {
                algorithm: "SHA-1 after header removal",
                ..
            }
        ));
        assert_eq!(
            outcome
                .known_hashes
                .values()
                .next()
                .unwrap()
                .header_removal
                .as_ref()
                .unwrap()
                .header_len,
            64
        );

        let (a78, a78_body) = a7800_file(32 * 1024);
        let (outcome, _, _tree) = header_case(
            "cart.a78",
            &a78,
            &[("Cart (USA)", "Cart (USA).a78", &a78_body)],
            Some("Atari7800"),
        );
        assert!(matches!(
            only_verdict(&outcome),
            AuditVerdict::Exact {
                algorithm: "SHA-1 after header removal",
                ..
            }
        ));
        assert_eq!(
            outcome
                .known_hashes
                .values()
                .next()
                .unwrap()
                .header_removal
                .as_ref()
                .unwrap()
                .header_len,
            128
        );
    }

    #[test]
    fn s03_05_unassigned_or_wrong_platform_catalogue_never_claims_a_headered_file() {
        let (full, body) = nes_file(1, 0, 16 * 1024);
        let entries: &[(&str, &str, &[u8])] = &[("Game (USA)", "Game (USA).nes", &body)];
        for platform in [
            None,
            Some("Atari Lynx"),
            Some("Atari7800"),
            Some("Game Boy"),
        ] {
            let (outcome, path, _tree) = header_case("game.nes", &full, entries, platform);
            assert_eq!(
                only_verdict(&outcome),
                &AuditVerdict::NotInDat,
                "platform {platform:?}"
            );
            assert!(
                outcome.known_hashes[&path.to_string_lossy().into_owned()]
                    .header_removal
                    .is_none()
            );
        }
    }

    #[test]
    fn s03_05_wrong_extension_for_the_platform_is_not_matched() {
        let (full, body) = nes_file(1, 0, 16 * 1024);
        let (outcome, _, _tree) = header_case(
            "game.gb",
            &full,
            &[("Game (USA)", "Game (USA).nes", &body)],
            Some("NES"),
        );
        assert_eq!(only_verdict(&outcome), &AuditVerdict::NotInDat);
    }

    #[test]
    fn s03_05_malformed_and_misleading_headers_are_rejected() {
        // (label, bytes, headerless body the DAT lists)
        let (good, body) = nes_file(1, 0, 16 * 1024);
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        // Declares two PRG banks but only one follows: length mismatch.
        let (mut wrong_len, _) = nes_file(2, 0, 16 * 1024);
        wrong_len[4] = 2;
        cases.push(("declared length differs from actual", wrong_len));
        // Trailing junk after a correct payload: the declared length no longer
        // equals the payload, so it is not guessed at.
        let mut trailing = good.clone();
        trailing.extend_from_slice(&[0xAA; 64]);
        cases.push(("trailing bytes", trailing));
        // Zero PRG banks.
        let (mut zero_prg, _) = nes_file(1, 0, 16 * 1024);
        zero_prg[4] = 0;
        cases.push(("zero PRG banks", zero_prg));
        // NES 2.0 marker: size encoding not interpreted.
        let mut nes2 = good.clone();
        nes2[7] = 0b0000_1000;
        cases.push(("NES 2.0 revision", nes2));
        // Magic missing: the right extension and the right payload, no header.
        let mut no_magic = good.clone();
        no_magic[0] = b'X';
        cases.push(("magic missing", no_magic));
        // Truncated inside the header.
        cases.push(("shorter than the header", good[..10].to_vec()));
        for (label, bytes) in cases {
            let (outcome, path, _tree) = header_case(
                "game.nes",
                &bytes,
                &[("Game (USA)", "Game (USA).nes", &body)],
                Some("NES"),
            );
            assert_eq!(only_verdict(&outcome), &AuditVerdict::NotInDat, "{label}");
            assert!(
                outcome
                    .known_hashes
                    .get(&path.to_string_lossy().into_owned())
                    .is_none_or(|hashes| hashes.header_removal.is_none()),
                "{label}"
            );
        }
    }

    #[test]
    fn s03_05_a_lynx_header_with_a_wrong_declared_size_is_rejected() {
        let (mut lynx, body) = lynx_file(512);
        lynx[4..6].copy_from_slice(&511_u16.to_le_bytes());
        let (outcome, _, _tree) = header_case(
            "cart.lnx",
            &lynx,
            &[("Cart (USA)", "Cart (USA).lnx", &body)],
            Some("Atari Lynx"),
        );
        assert_eq!(only_verdict(&outcome), &AuditVerdict::NotInDat);
    }

    #[test]
    fn s03_05_a_headerless_file_still_matches_by_whole_file_without_a_removal_record() {
        let (_, body) = nes_file(1, 0, 16 * 1024);
        let (outcome, path, _tree) = header_case(
            "game.nes",
            &body,
            &[("Game (USA)", "Game (USA).nes", &body)],
            Some("NES"),
        );
        assert!(matches!(
            only_verdict(&outcome),
            AuditVerdict::Exact {
                algorithm: "SHA-1",
                ..
            }
        ));
        assert!(
            outcome.known_hashes[&path.to_string_lossy().into_owned()]
                .header_removal
                .is_none()
        );
    }

    #[test]
    fn s03_05_ambiguous_headerless_matches_stay_non_actionable() {
        let (full, body) = nes_file(1, 0, 16 * 1024);
        // Two catalogue entries share the headerless bytes.
        let (outcome, _, _tree) = header_case(
            "game.nes",
            &full,
            &[
                ("Game A (USA)", "Game A (USA).nes", &body),
                ("Game B (USA)", "Game B (USA).nes", &body),
            ],
            Some("NES"),
        );
        assert!(
            matches!(only_verdict(&outcome), AuditVerdict::Ambiguous { detail } if detail.starts_with("after header removal")),
            "{:?}",
            only_verdict(&outcome)
        );
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(plan.proposals.is_empty(), "never a rename proposal");
    }

    #[test]
    fn s03_05_a_trainer_header_matches_after_removal() {
        let mut header = vec![0_u8; 16];
        header[..4].copy_from_slice(b"NES\x1a");
        header[4] = 1;
        header[6] = 0b100;
        let body = payload(512 + 16 * 1024, 11);
        let full = [header, body.clone()].concat();
        let (outcome, _, _tree) = header_case(
            "game.nes",
            &full,
            &[("Game (USA)", "Game (USA).nes", &body)],
            Some("NES"),
        );
        assert!(matches!(
            only_verdict(&outcome),
            AuditVerdict::Exact {
                algorithm: "SHA-1 after header removal",
                ..
            }
        ));
    }

    #[test]
    fn s03_05_a_7800_header_with_a_wrong_declared_size_is_rejected() {
        let (mut a78, body) = a7800_file(32 * 1024);
        a78[49..53].copy_from_slice(&(32 * 1024 - 1_u32).to_be_bytes());
        let (outcome, _, _tree) = header_case(
            "cart.a78",
            &a78,
            &[("Cart (USA)", "Cart (USA).a78", &body)],
            Some("Atari7800"),
        );
        assert_eq!(only_verdict(&outcome), &AuditVerdict::NotInDat);
    }

    #[test]
    fn s03_05_a_header_matched_proposal_is_refused_once_the_file_changes() {
        let (full, body) = nes_file(1, 0, 16 * 1024);
        let (outcome, path, _tree) = header_case(
            "game.nes",
            &full,
            &[("Game (USA)", "Game (USA).nes", &body)],
            Some("NES"),
        );
        let plan = crate::dat::rename_plan::build_rename_plan(
            &outcome,
            &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.proposals.len(), 1);
        // Change the headered file after the audit, keeping the header intact.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut changed = full.clone();
        *changed.last_mut().unwrap() ^= 0xFF;
        std::fs::write(&path, &changed).unwrap();
        let approved: std::collections::BTreeSet<String> =
            [path.to_string_lossy().into_owned()].into_iter().collect();
        let error = crate::dat::rename_apply::build_transaction(&plan, &approved, 1).unwrap_err();
        assert!(
            matches!(
                error,
                crate::dat::rename_apply::ApplyError::SourceChangedSinceAudit(ref changed)
                    if changed.len() == 1
            ),
            "{error:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            changed,
            "nothing was renamed"
        );
    }

    #[test]
    fn s03_05_a_baddump_in_one_catalogue_makes_the_headerless_match_ambiguous() {
        let (full, body) = nes_file(1, 0, 16 * 1024);
        let tree = tempfile::tempdir().unwrap();
        let games = tree.path().join("games");
        std::fs::create_dir(&games).unwrap();
        std::fs::write(games.join("game.nes"), &full).unwrap();
        let good = tree.path().join("good.dat");
        let bad = tree.path().join("bad.dat");
        std::fs::write(
            &good,
            headerless_dat(&[("Game (USA)", "Game (USA).nes", &body)]),
        )
        .unwrap();
        std::fs::write(
            &bad,
            headerless_dat(&[("Game (USA)", "Game (USA).nes", &body)])
                .replace("<rom ", r#"<rom status="baddump" "#),
        )
        .unwrap();
        let mut one = source(good, "one");
        one.platform = Some("NES".to_string());
        let mut two = source(bad, "two");
        two.platform = Some("NES".to_string());
        let outcome = run(vec![one, two], games);
        assert!(
            matches!(only_verdict(&outcome), AuditVerdict::Ambiguous { detail }
                if detail.starts_with("after header removal")),
            "{:?}",
            only_verdict(&outcome)
        );
    }

    /// A mounted archive that returns other bytes on the second read: the
    /// game was not read, which is not "in no catalogue".
    #[test]
    fn s03_05_an_unreliable_second_read_is_not_a_missing_game() {
        use crate::identity_source::hashing::FileFingerprint;
        use crate::identity_source::mounted_reads::{pretend, stored_zip};
        let (right, _) = nes_file(1, 0, 16 * 1024);
        let mut wrong = right.clone();
        *wrong.last_mut().unwrap() ^= 1;
        let tree = tempfile::tempdir().unwrap();
        let (view, zip) = (tree.path().join("view"), tree.path().join("games.zip"));
        std::fs::create_dir(&view).unwrap();
        stored_zip(&zip, &[("game.nes", &right)]);
        pretend(&view, &zip);
        let path = view.join("game.nes");
        let dat = tree.path().join("catalogue.dat");
        std::fs::write(&dat, headerless_dat(&[("Other", "Other.nes", b"other")])).unwrap();
        let index = DatIndex::build(&parse_dat_file(&dat, DatLimits::default()).unwrap().dat);
        let verdict = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let name = path.to_str().unwrap().to_string();
            let mut entries = vec![AuditEntry {
                local_path: name.clone(),
                local_filename: "game.nes".into(),
                verdict: AuditVerdict::NotInDat,
            }];
            let seen = [(name, FileFingerprint::observe(&path).unwrap())].into();
            let mut unread = Vec::new();
            match_one_catalogue_after_header_removal(
                &mut entries,
                &seen,
                &index,
                Some("NES"),
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                &mut unread,
            );
            (entries.remove(0).verdict, unread.len())
        };
        assert_eq!(verdict(&right), (AuditVerdict::NotInDat, 0));
        assert_eq!(verdict(&wrong), (AuditVerdict::NoUsableEvidence, 1));
    }

    #[test]
    fn s03_05_a_changed_file_is_never_matched() {
        // The audited fingerprint binds the headerless hash to the same
        // bytes: a file rewritten after the audit fingerprint is refused.
        use crate::dat::header_match::{HeaderHashOutcome, hash_after_header};
        use crate::header_normalization::HeaderNormalizationKind;
        let (full, _) = nes_file(1, 0, 16 * 1024);
        let tree = tempfile::tempdir().unwrap();
        let path = tree.path().join("game.nes");
        std::fs::write(&path, &full).unwrap();
        let audited = crate::identity_source::hashing::FileFingerprint::observe(&path).unwrap();
        let mut changed = full.clone();
        changed.push(0);
        std::fs::write(&path, &changed).unwrap();
        assert_eq!(
            hash_after_header(
                &path,
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                HeaderNormalizationKind::INes16,
                &audited,
            ),
            HeaderHashOutcome::Refused
        );
    }
}

#[cfg(test)]
mod rar_dispatch_tests {
    use super::*;

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// `Box<dyn ArchiveMemberSource>` is not `Debug` (the trait does not
    /// require it), so `Result::unwrap_err` cannot be used directly on
    /// `open_archive_source`'s return value.
    fn expect_error(
        result: Result<Box<dyn ArchiveMemberSource>, ArchiveMemberSourceError>,
    ) -> ArchiveMemberSourceError {
        match result {
            Ok(_) => panic!("expected an error, got a constructed ArchiveMemberSource"),
            Err(error) => error,
        }
    }

    #[test]
    fn is_rar_path_is_case_insensitive_and_extension_only() {
        assert!(is_rar_path(Path::new("game.rar")));
        assert!(is_rar_path(Path::new("game.RAR")));
        assert!(is_rar_path(Path::new("game.Rar")));
        assert!(!is_rar_path(Path::new("game.zip")));
        assert!(!is_rar_path(Path::new("game.7z")));
        assert!(!is_rar_path(Path::new("game.rar.bak")));
        assert!(!is_rar_path(Path::new("rar")));
    }

    #[test]
    fn a_rar_path_is_never_dispatched_to_zip_or_sevenz() {
        // `open_archive_source`'s three branches are mutually exclusive by
        // construction (`if`/`else if`/`else if`), so a `.rar` path can only
        // ever reach the RAR branch - proven here by giving it no RAR
        // provider at all and confirming the failure is the RAR-specific
        // "not probed" refusal, not a ZIP/7z parser error (which would mean
        // it fell through to the wrong branch).
        let error = expect_error(open_archive_source(
            Path::new("/nonexistent/does-not-matter.rar"),
            &TrustedRoots::none(),
            ArchiveLimits::default(),
            &no_cancel(),
            None,
            None,
        ));
        assert_eq!(
            error,
            ArchiveMemberSourceError::Unsupported {
                detail: "RAR backend was not probed for this run".to_string()
            }
        );
    }

    #[test]
    fn a_rar_path_with_a_failed_discovery_refuses_as_unsupported_never_corrupt() {
        // Provider-unavailable must never be reported as archive corruption
        // or bad ROM data - it is reported as `Unsupported`, the same
        // fail-closed shape `audit_archives` already turns into
        // `ArchivePassCompletion::Incomplete { SourceError }` for any format,
        // never `Complete`.
        let discovery = Err(RarError::BackendNotFound);
        let error = expect_error(open_archive_source(
            Path::new("/nonexistent/does-not-matter.rar"),
            &TrustedRoots::none(),
            ArchiveLimits::default(),
            &no_cancel(),
            Some(&discovery),
            None,
        ));
        assert!(matches!(
            error,
            ArchiveMemberSourceError::Unsupported { .. }
        ));
    }

    #[test]
    fn a_missing_provider_is_not_treated_as_a_missing_file() {
        // Even a path that does not exist on disk must fail with the RAR
        // "no provider" reason, not an I/O error - `open_archive_source`
        // resolves the provider *before* touching the filesystem for RAR,
        // exactly mirroring how ZIP/7z fail on a bad path only after their
        // own `open_bounded_read`.
        let error = expect_error(open_archive_source(
            Path::new("/definitely/does/not/exist/anywhere.rar"),
            &TrustedRoots::none(),
            ArchiveLimits::default(),
            &no_cancel(),
            None,
            None,
        ));
        assert_eq!(
            error,
            ArchiveMemberSourceError::Unsupported {
                detail: "RAR backend was not probed for this run".to_string()
            }
        );
    }
}

#[cfg(test)]
mod r2_hygiene_tests {
    use super::*;
    #[test]
    fn r2_private_recovery_entries_are_excluded_from_game_and_duplicate_scan() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game.bin");
        std::fs::write(&game, b"game").unwrap();
        let held = root.path().join(".emuwiz-r2-holding/tx");
        std::fs::create_dir_all(&held).unwrap();
        std::fs::hard_link(&game, held.join("0.held")).unwrap();
        let report = scan_local_files_impl(
            root.path(),
            &AtomicBool::new(false),
            &|_| {},
            &|_| false,
            false,
        )
        .unwrap();
        assert_eq!(report.files, vec![game]);
        #[cfg(unix)]
        {
            let alias = root.path().join("ordinary-name");
            std::os::unix::fs::symlink(held.parent().unwrap(), &alias).unwrap();
            assert!(
                scan_local_files_impl(
                    &alias.join("tx"),
                    &AtomicBool::new(false),
                    &|_| {},
                    &|_| false,
                    false
                )
                .is_err()
            );
        }
        assert!(
            scan_local_files_impl(&held, &AtomicBool::new(false), &|_| {}, &|_| false, false)
                .is_err()
        );
    }
}

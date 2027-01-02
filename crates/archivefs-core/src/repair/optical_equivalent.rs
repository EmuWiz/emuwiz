//! Evidence-backed equivalent-content review for the narrow optical
//! fingerprint supported by [`crate::optical_fingerprint`].
//!
//! This is deliberately a review adapter, not a second disc parser.  CUE
//! layout and CHD content are fingerprinted by the existing optical modules
//! (one cooked data track, or every track of a multi-track disc);
//! this module only groups matching fingerprints and sends the complete
//! CUE/BIN representation through the shared journaled Repair engine.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::sources::now_unix;
use crate::ingestion::cue_bin::resolve_cue_layout;
use crate::optical_fingerprint::{
    CanonicalOpticalFingerprint, OpticalDiscStructure, OpticalExclusionKind,
    OpticalFingerprintComparison, OpticalFingerprintError, OpticalRepresentation, OpticalTrackMode,
    compare_optical_fingerprints, fingerprint_chd, fingerprint_cue_bin_exact,
};
use crate::optical_track_fingerprint::{fingerprint_chd_tracks, fingerprint_cue_bin_tracks};
use crate::repair::exact_duplicate::hash_full_file_sha256;
use crate::repair::execute::{
    RepairApplyExecution, RepairExecutionError, RepairExecutionOptions, RepairTransactionResult,
    apply_repair_transaction, build_repair_transaction, rollback_repair_transaction,
};
use crate::repair::plan::{RepairPlan, RepairPlanId, build_repair_plan};
use crate::repair::proposal::{
    RepairAction, RepairEvidence, RepairEvidenceKind, RepairProposal, RepairProposalId, SafetyState,
};
use crate::safe_read::TrustedRoots;

pub const OPTICAL_EQUIVALENT_SCAN_VERSION: &str = "optical-equivalent-content-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpticalEquivalentFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub physical_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpticalEquivalentRepresentation {
    pub kind: OpticalRepresentation,
    pub files: Vec<OpticalEquivalentFile>,
    pub fingerprint: CanonicalOpticalFingerprint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpticalEquivalentGroup {
    /// The copy proposed to set aside: a CUE/BIN set, or (its `kind` says
    /// which) a second CHD that holds the same disc as [`Self::chd`].
    pub cue_bin: OpticalEquivalentRepresentation,
    /// The copy that stays.
    pub chd: OpticalEquivalentRepresentation,
    pub structure: OpticalDiscStructure,
    pub canonical_sha256: String,
    pub preferred: PathBuf,
    pub quarantine_candidates: Vec<PathBuf>,
    pub projected_savings: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpticalExcludedCandidate {
    pub path: PathBuf,
    /// The refusal as the reader raised it (kept for logs and tests).
    pub reason: String,
    /// Which of the three groups the refusal belongs to.
    pub kind: OpticalExclusionKind,
    /// The refusal in plain words for the window.
    pub plain_reason: String,
}

/// A refusal on its way into [`OpticalExcludedCandidate`].
struct Refusal {
    reason: String,
    kind: OpticalExclusionKind,
    plain_reason: String,
}

impl From<OpticalFingerprintError> for Refusal {
    fn from(error: OpticalFingerprintError) -> Self {
        Self {
            reason: error.to_string(),
            kind: error.exclusion_kind(),
            plain_reason: error.plain_reason(),
        }
    }
}

impl From<crate::ingestion::cue_bin::CueError> for Refusal {
    fn from(error: crate::ingestion::cue_bin::CueError) -> Self {
        OpticalFingerprintError::Cue(error).into()
    }
}

/// A file that could not be opened or hashed as a plain file.
fn unreadable(reason: String) -> Refusal {
    Refusal {
        plain_reason: format!("The file could not be read ({reason})."),
        reason,
        kind: OpticalExclusionKind::CouldNotBeRead,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpticalEquivalentScanReport {
    pub groups: Vec<OpticalEquivalentGroup>,
    pub excluded: Vec<OpticalExcludedCandidate>,
    pub files_examined: usize,
}

impl OpticalEquivalentScanReport {
    pub fn projected_savings(&self) -> u64 {
        self.groups
            .iter()
            .map(|group| group.projected_savings)
            .sum()
    }
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
}

fn safe_physical_file(
    path: &Path,
    trusted: &TrustedRoots,
) -> Result<OpticalEquivalentFile, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("not a regular non-symlink file".into());
    }
    let identity = hash_full_file_sha256(path, trusted, None).map_err(|error| error.to_string())?;
    Ok(OpticalEquivalentFile {
        path: path.to_path_buf(),
        size_bytes: identity.size_bytes,
        physical_sha256: identity.sha256,
    })
}

/// A subchannel file (`.sbi`, `.sub`) kept beside a disc's files under the
/// same name. It is part of that copy, is not compared, and would be left
/// behind when the copy is set aside, so such a copy takes no part.
fn refuse_subchannel_file_beside(files: &[OpticalEquivalentFile]) -> Result<(), Refusal> {
    for file in files {
        let (Some(folder), Some(stem)) = (file.path.parent(), file.path.file_stem()) else {
            continue;
        };
        let entries = fs::read_dir(folder).map_err(|error| unreadable(error.to_string()))?;
        for entry in entries {
            let beside = entry.map_err(|error| unreadable(error.to_string()))?.path();
            if matches!(extension(&beside).as_deref(), Some("sbi" | "sub"))
                && beside
                    .file_stem()
                    .is_some_and(|other| other.eq_ignore_ascii_case(stem))
            {
                let name = beside.file_name().unwrap_or_default().to_string_lossy();
                return Err(Refusal {
                    reason: format!("the subchannel file {name} belongs to this copy"),
                    kind: OpticalExclusionKind::NotSupportedForComparison,
                    plain_reason: format!(
                        "This copy has a separate subchannel file ({name}), which EmuWiz does not compare yet."
                    ),
                });
            }
        }
    }
    Ok(())
}

/// A refusal that only says "not this narrow form": the disc may still be
/// compared track by track.
fn other_form(error: &OpticalFingerprintError) -> bool {
    error.exclusion_kind() == OpticalExclusionKind::NotSupportedForComparison
}

/// A one-track `MODE1/2048` sheet keeps its cooked fingerprint. Every other
/// sheet (several tracks, audio, stored pregaps, raw or MODE2 data) is hashed
/// track by track, and all of its files belong to the representation.
fn inspect_cue(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<OpticalEquivalentRepresentation, Refusal> {
    let layout = resolve_cue_layout(path)?;
    let cooked = fingerprint_cue_bin_exact(path).and_then(|fingerprint| {
        layout
            .supported_single_mode1_2048()
            .map(|_| fingerprint)
            .map_err(OpticalFingerprintError::Cue)
    });
    let fingerprint = match cooked {
        Err(error) if other_form(&error) => fingerprint_cue_bin_tracks(path, cancel)?,
        other => other?,
    };
    let mut files = vec![safe_physical_file(path, trusted).map_err(unreadable)?];
    for track in &layout.tracks {
        if !files.iter().any(|file| file.path == track.path) {
            files.push(safe_physical_file(&track.path, trusted).map_err(unreadable)?);
        }
    }
    refuse_subchannel_file_beside(&files)?;
    Ok(OpticalEquivalentRepresentation {
        kind: OpticalRepresentation::CueBin,
        files,
        fingerprint,
    })
}

/// A CHD with one cooked-comparable data track keeps that fingerprint; any
/// other CD or GD-ROM CHD is hashed track by track.
fn inspect_chd(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<OpticalEquivalentRepresentation, Refusal> {
    let fingerprint = match fingerprint_chd(path) {
        Err(error) if other_form(&error) => fingerprint_chd_tracks(path, cancel)?,
        other => other?,
    };
    let files = vec![safe_physical_file(path, trusted).map_err(unreadable)?];
    refuse_subchannel_file_beside(&files)?;
    Ok(OpticalEquivalentRepresentation {
        kind: OpticalRepresentation::Chd,
        files,
        fingerprint,
    })
}

/// The same CHD hashed track by track, for a sheet that was (a one-track
/// raw sheet beside a CHD whose first fingerprint is the cooked one).
fn chd_by_tracks(
    chd: &OpticalEquivalentRepresentation,
    cancel: Option<&AtomicBool>,
) -> Option<OpticalEquivalentRepresentation> {
    let fingerprint = fingerprint_chd_tracks(&chd.fingerprint.source, cancel).ok()?;
    Some(OpticalEquivalentRepresentation {
        fingerprint,
        ..chd.clone()
    })
}

/// The fingerprint taken again, the way the recorded one was taken.
fn fingerprint_again(
    recorded: &CanonicalOpticalFingerprint,
) -> Result<CanonicalOpticalFingerprint, OpticalFingerprintError> {
    match (recorded.structure.track_mode, recorded.representation) {
        (OpticalTrackMode::Mode1_2048, OpticalRepresentation::CueBin) => {
            fingerprint_cue_bin_exact(&recorded.source)
        }
        (OpticalTrackMode::Mode1_2048, OpticalRepresentation::Chd) => {
            fingerprint_chd(&recorded.source)
        }
        (OpticalTrackMode::RawTracks, OpticalRepresentation::CueBin) => {
            fingerprint_cue_bin_tracks(&recorded.source, None)
        }
        (OpticalTrackMode::RawTracks, OpticalRepresentation::Chd) => {
            fingerprint_chd_tracks(&recorded.source, None)
        }
    }
}

impl OpticalEquivalentGroup {
    /// Two CHDs hold the same disc; nothing proves one better than the
    /// other. This is the same group with the other CHD kept, for a person
    /// who prefers that one. [None] for a CUE/BIN set and its CHD.
    pub fn keeping_the_other_chd(&self) -> Option<Self> {
        (self.cue_bin.kind == OpticalRepresentation::Chd)
            .then(|| group_of(&self.chd, &self.cue_bin))
    }
}

fn group_for(
    cue_bin: &OpticalEquivalentRepresentation,
    chd: &OpticalEquivalentRepresentation,
) -> Option<OpticalEquivalentGroup> {
    if compare_optical_fingerprints(&cue_bin.fingerprint, &chd.fingerprint)
        != OpticalFingerprintComparison::Equivalent
    {
        return None;
    }
    Some(group_of(cue_bin, chd))
}

/// The group of two representations already proven to match: `chd` stays,
/// `cue_bin` (which may be a second CHD) is proposed to set aside.
fn group_of(
    cue_bin: &OpticalEquivalentRepresentation,
    chd: &OpticalEquivalentRepresentation,
) -> OpticalEquivalentGroup {
    let preferred = chd.fingerprint.source.clone();
    let quarantine_candidates = cue_bin
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let projected_savings = cue_bin.files.iter().map(|file| file.size_bytes).sum();
    OpticalEquivalentGroup {
        cue_bin: cue_bin.clone(),
        chd: chd.clone(),
        structure: cue_bin.fingerprint.structure.clone(),
        canonical_sha256: cue_bin.fingerprint.canonical_sha256.clone(),
        preferred,
        quarantine_candidates,
        projected_savings,
    }
}

/// Scans only `.cue` and `.chd` files.  Unsupported or malformed candidates
/// are retained as exclusions and never become equivalent groups.
pub fn scan_optical_equivalent_duplicates(
    candidates: &[PathBuf],
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> OpticalEquivalentScanReport {
    let mut report = OpticalEquivalentScanReport::default();
    let mut cues = Vec::new();
    let mut chds = Vec::new();
    for path in candidates {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let Some(kind) = extension(path) else {
            continue;
        };
        let inspected = match kind.as_str() {
            "cue" => inspect_cue(path, trusted, cancel),
            "chd" => inspect_chd(path, trusted, cancel),
            _ => continue,
        };
        // A disc the stop interrupted was not refused: it was not looked at.
        if inspected.is_err() && cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        match inspected {
            Ok(value) => {
                report.files_examined += 1;
                if value.kind == OpticalRepresentation::CueBin {
                    cues.push(value);
                } else {
                    chds.push(value);
                }
            }
            Err(refusal) => report.excluded.push(OpticalExcludedCandidate {
                path: path.clone(),
                reason: refusal.reason,
                kind: refusal.kind,
                plain_reason: refusal.plain_reason,
            }),
        }
    }
    let mut seen = BTreeMap::<String, bool>::new();
    for cue in &cues {
        for chd in &chds {
            // A one-track raw sheet is hashed track by track; a CHD of the
            // same length whose first fingerprint is the cooked one is
            // hashed the same way before the two are compared.
            let raw_sheet = cue.fingerprint.structure.track_mode == OpticalTrackMode::RawTracks;
            let cooked_chd = chd.fingerprint.structure.track_mode == OpticalTrackMode::Mode1_2048;
            let by_tracks = (raw_sheet
                && cooked_chd
                && cue.fingerprint.structure.track_count == 1
                && cue.fingerprint.structure.logical_sector_count
                    == chd.fingerprint.structure.logical_sector_count)
                .then(|| chd_by_tracks(chd, cancel))
                .flatten();
            let chd = by_tracks.as_ref().unwrap_or(chd);
            if let Some(group) = group_for(cue, chd) {
                let key = format!(
                    "{}:{}",
                    cue.fingerprint.source.display(),
                    chd.fingerprint.source.display()
                );
                if seen.insert(key, true).is_none() {
                    report.groups.push(group);
                }
            }
        }
    }
    // Two CHDs that hold the same disc (the same one under two names, or
    // compressed twice). The first of a set stays; each later one forms a
    // group with it, so that no CHD is both kept in one group and set aside
    // in another.
    let mut first_of: Vec<&OpticalEquivalentRepresentation> = Vec::new();
    for chd in &chds {
        match first_of.iter().find(|first| {
            compare_optical_fingerprints(&first.fingerprint, &chd.fingerprint)
                == OpticalFingerprintComparison::Equivalent
        }) {
            Some(first) => report.groups.push(group_of(chd, first)),
            None => first_of.push(chd),
        }
    }
    report
}

fn quarantine_destination(
    root: &Path,
    group: &OpticalEquivalentGroup,
    source: &Path,
) -> Result<PathBuf, String> {
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "source has no safe basename".to_string())?;
    Ok(root
        .join(".emuwiz-quarantine")
        .join("optical-equivalent")
        .join(&group.canonical_sha256[..group.canonical_sha256.len().min(16)])
        .join(name))
}

fn optical_proposal_id(content: &str, path: &Path) -> Result<RepairProposalId, String> {
    let bucket = content
        .get(..16)
        .ok_or("optical content identity is incomplete")?;
    let digest = super::identity::content_path_digest(content, path);
    RepairProposalId::new(format!("optical-equivalent-{bucket}-sha256-{digest}"))
        .ok_or_else(|| "could not create optical proposal id".to_string())
}

fn build_optical_plan(
    group: &OpticalEquivalentGroup,
    root: &Path,
    trusted: &TrustedRoots,
) -> Result<RepairPlan, String> {
    let mut proposals = Vec::new();
    for file in &group.cue_bin.files {
        let live = safe_physical_file(&file.path, trusted)?;
        if live != *file {
            return Err(format!("'{}' changed since scan", file.path.display()));
        }
        let destination = quarantine_destination(root, group, &file.path)?;
        let identity = capture_identity(&file.path).map_err(|error| error.to_string())?;
        let id = optical_proposal_id(&group.canonical_sha256, &file.path)?;
        proposals.push(RepairProposal {
            id,
            action: RepairAction::MovePath { destination },
            source_path: file.path.clone(),
            reason: format!(
                "{} is equivalent to preferred CHD '{}'",
                if group.cue_bin.kind == OpticalRepresentation::Chd {
                    "This CHD"
                } else {
                    "CUE/BIN representation"
                },
                group.chd.fingerprint.source.display()
            ),
            evidence: vec![RepairEvidence::new(
                RepairEvidenceKind::DuplicateContent,
                format!(
                    "optical structure matches and canonical SHA-256 is {}",
                    group.canonical_sha256
                ),
            )],
            expected_source_identity: Some(identity),
            originating_audit: None,
            safety: SafetyState::Safe,
            blockers: Vec::new(),
            warnings: Vec::new(),
            dat_source_id: None,
            dat_source_display: None,
            game_name: None,
            rom_name: None,
            verdict_label: Some("Equivalent optical content".to_string()),
            match_confident: true,
            is_outer_archive: false,
            is_outer_archive_verified: false,
            survivor_path: None,
        });
    }
    let id = RepairPlanId::new(format!(
        "optical-equivalent-{}",
        &group.canonical_sha256[..16]
    ))
    .ok_or_else(|| "could not create optical repair plan id".to_string())?;
    Ok(build_repair_plan(
        id,
        0,
        now_unix(),
        Some(OPTICAL_EQUIVALENT_SCAN_VERSION.into()),
        proposals,
    ))
}

pub fn apply_optical_equivalent_group(
    group: &OpticalEquivalentGroup,
    root: &Path,
    trusted: TrustedRoots,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<RepairTransactionResult, RepairExecutionError> {
    let fresh_cue = fingerprint_again(&group.cue_bin.fingerprint).map_err(|_error| {
        RepairExecutionError::StaleSource {
            source: group.cue_bin.fingerprint.source.clone(),
        }
    })?;
    let fresh_chd = fingerprint_again(&group.chd.fingerprint).map_err(|_error| {
        RepairExecutionError::StaleSource {
            source: group.chd.fingerprint.source.clone(),
        }
    })?;
    if compare_optical_fingerprints(&fresh_cue, &fresh_chd)
        != OpticalFingerprintComparison::Equivalent
        || fresh_cue != group.cue_bin.fingerprint
        || fresh_chd != group.chd.fingerprint
    {
        return Err(RepairExecutionError::StaleSource {
            source: group.cue_bin.fingerprint.source.clone(),
        });
    }
    for file in group.cue_bin.files.iter().chain(group.chd.files.iter()) {
        let live = safe_physical_file(&file.path, &trusted).map_err(|_| {
            RepairExecutionError::StaleSource {
                source: file.path.clone(),
            }
        })?;
        if live != *file {
            return Err(RepairExecutionError::StaleSource {
                source: file.path.clone(),
            });
        }
    }
    let destination_parent = root
        .join(".emuwiz-quarantine")
        .join("optical-equivalent")
        .join(&group.canonical_sha256[..group.canonical_sha256.len().min(16)]);
    fs::create_dir_all(&destination_parent).map_err(|error| RepairExecutionError::Build {
        detail: format!("could not prepare quarantine directory: {error}"),
    })?;
    let plan = build_optical_plan(group, root, &trusted)
        .map_err(|detail| RepairExecutionError::Build { detail })?;
    let mut transaction = build_repair_transaction(&plan)?;
    apply_repair_transaction(&mut RepairApplyExecution {
        transaction: &mut transaction,
        current_generation: 0,
        options: &RepairExecutionOptions {
            trusted,
            journal_dir: journal_dir.to_path_buf(),
            audit_cache: crate::dat::sources::audit_cache::AuditCacheConfig::Disabled,
        },
        cancel,
    })
}

pub fn rollback_optical_equivalent_group(
    transaction: &mut crate::dat::rename_apply::model::RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<crate::dat::rename_apply::model::RollbackResult, String> {
    rollback_repair_transaction(transaction, journal_dir, cancel)
}

#[cfg(test)]
mod tests;

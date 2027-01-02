//! Transactional, browser-assisted No-Intro pack import.
//!
//! DAT-o-MATIC is intentionally transport-free here: the user supplies a ZIP
//! downloaded through the official site. This module validates the ZIP and
//! its DAT contents, then publishes one content-addressed snapshot. It never
//! performs HTTP, scrapes a page, or interprets a filename as authority.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

mod older_entries;
pub use older_entries::OLDER_ENTRIES;

use super::import::{ImportedNoIntroSource, NoIntroImportError, import_no_intro_dat};
use crate::identity_source::managed_snapshot::{
    ManagedSourceDescriptor, ManagedSourceKind, ManagedSourceMetadata, ManagedSourceReference,
    ManagedSourceStore, ManagedSourceTrust, ValidationReport,
};

/// Official download page for the user/browser handoff. This is metadata
/// only; no request is made by this module.
pub const NO_INTRO_DATOMATIC_DOWNLOAD_PAGE: &str = "https://datomatic.no-intro.org/";
pub const NO_INTRO_PACK_SCHEMA_VERSION: u32 = 1;
pub const NO_INTRO_PACK_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const NO_INTRO_PACK_MAX_MEMBERS: usize = 10_000;
pub const NO_INTRO_PACK_MAX_MEMBER_NAME_BYTES: usize = 4 * 1024;
/// No-Intro's largest list (PlayStation Vita) has 80 MB.
pub const NO_INTRO_PACK_MAX_DAT_BYTES: u64 = 160 * 1024 * 1024;
/// Aggregate decompressed DAT budget.  The official 2026 packs observed in
/// live QA are about 460--466 MiB; 640 MiB leaves bounded headroom while the
/// compressed archive and per-member limits remain unchanged.
pub const NO_INTRO_PACK_MAX_TOTAL_DAT_BYTES: u64 = 640 * 1024 * 1024;
const PACK_DIRECTORY: &str = "no_intro_pack";
const MANAGED_STORE_DIRECTORY: &str = "managed";
const MANAGED_PROVIDER_ID: &str = "no-intro-pack";
const MANAGED_MEDIA_TYPE: &str = "application/vnd.emuwiz.no-intro-snapshot-state";
const MANAGED_PARSER_SCHEMA: &str = "no-intro-managed-snapshot-v2";

#[derive(Debug)]
pub enum NoIntroPackImportError {
    Io {
        path: PathBuf,
        error: io::Error,
    },
    InvalidArchive {
        detail: String,
    },
    LimitExceeded {
        detail: String,
    },
    Traversal {
        member: String,
    },
    CorruptDat {
        member: String,
        error: NoIntroImportError,
    },
    IncompleteDat {
        member: String,
        detail: String,
    },
    State(String),
}

impl fmt::Display for NoIntroPackImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::InvalidArchive { detail } => write!(f, "the ZIP file cannot be used: {detail}"),
            Self::LimitExceeded { detail } => write!(f, "too large to import: {detail}"),
            Self::Traversal { member } => write!(f, "unsafe ZIP member path: {member}"),
            Self::CorruptDat { member, error } => {
                write!(
                    f,
                    "No-Intro DAT member {member} could not be validated: {error}"
                )
            }
            Self::IncompleteDat { member, detail } => {
                write!(f, "No-Intro DAT member {member} is incomplete: {detail}")
            }
            Self::State(detail) => write!(f, "No-Intro pack state error: {detail}"),
        }
    }
}

impl std::error::Error for NoIntroPackImportError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoIntroPackImportStatus {
    Unchanged,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedNoIntroPackMember {
    pub member: String,
    pub reason: String,
    /// It could not be read, and is not merely another provider's.
    #[serde(default)]
    pub damaged: bool,
    /// It is a good list, but the one in use stays.
    #[serde(default)]
    pub yours_stays: bool,
}

#[derive(Debug, Clone)]
pub struct NoIntroPackImportReport {
    pub status: NoIntroPackImportStatus,
    pub pack_sha256: String,
    pub snapshot_path: PathBuf,
    pub accepted: Vec<ImportedNoIntroSource>,
    pub rejected: Vec<RejectedNoIntroPackMember>,
}

/// The result of activating a staged pack.  Activation always invalidates
/// previously calculated verification results; callers must run verification
/// again before presenting the new source as checked.
#[derive(Debug, Clone)]
pub struct NoIntroPackActivationReport {
    pub import: NoIntroPackImportReport,
    pub verification: crate::identity_source::managed_snapshot::VerificationFreshness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoIntroPackComparison {
    NoActiveSnapshot,
    SameSnapshot,
    NewerRevision,
    SameRevision,
    OlderRevision,
    RevisionUnknown,
    DifferentSnapshot,
}

/// Deterministic content comparison between two validated No-Intro packs.
/// Entry continuity is hash-led: a renamed DAT entry with the same strongest
/// ROM checksum is reported as a rename, not as a lost and newly invented ROM.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoIntroPackDelta {
    pub entries_added: usize,
    pub entries_removed: usize,
    pub entries_changed: usize,
    pub hash_changes: usize,
    pub renamed_canonical_entries: usize,
    pub metadata_changes: Vec<String>,
}

impl NoIntroPackDelta {
    pub fn is_unchanged(&self) -> bool {
        self.entries_added == 0
            && self.entries_removed == 0
            && self.entries_changed == 0
            && self.hash_changes == 0
            && self.renamed_canonical_entries == 0
            && self.metadata_changes.is_empty()
    }
}

/// The non-mutating result of validating a user-supplied pack.  This contains
/// only metadata; the staged DAT files are removed before this is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoIntroPackInspection {
    pub pack_sha256: String,
    pub accepted: Vec<NoIntroPackMemberInspection>,
    pub rejected: Vec<RejectedNoIntroPackMember>,
    pub classification: NoIntroPackClassification,
}

/// Metadata for the atomically published pack, suitable for a GUI status
/// card without exposing the stored DAT contents.
pub type NoIntroPackInstalledSummary = NoIntroPackInspection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoIntroPackMemberInspection {
    pub member: String,
    pub system_name: String,
    pub variant: super::import::NoIntroVariant,
    pub upstream_version: Option<String>,
    pub artifact_sha256: String,
    pub entry_count: usize,
    pub rom_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoIntroPackClassification {
    Standard,
    Aftermarket,
    Bios,
    Mixed,
    Unknown,
}

impl NoIntroPackClassification {
    pub fn from_variants(
        variants: impl IntoIterator<Item = super::import::NoIntroVariant>,
    ) -> Self {
        let mut standard = false;
        let mut aftermarket = false;
        let mut bios = false;
        let mut unknown = false;
        for variant in variants {
            match variant {
                super::import::NoIntroVariant::Headered
                | super::import::NoIntroVariant::Headerless => standard = true,
                super::import::NoIntroVariant::Aftermarket => aftermarket = true,
                super::import::NoIntroVariant::Bios => bios = true,
                super::import::NoIntroVariant::Unknown => unknown = true,
            }
        }
        let families = standard as u8 + aftermarket as u8 + bios as u8 + unknown as u8;
        match (families, standard, aftermarket, bios, unknown) {
            (0, _, _, _, _) => Self::Unknown,
            (1, true, false, false, false) => Self::Standard,
            (1, false, true, false, false) => Self::Aftermarket,
            (1, false, false, true, false) => Self::Bios,
            (1, false, false, false, true) => Self::Unknown,
            _ => Self::Mixed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoIntroPackState {
    schema_version: u32,
    pack_sha256: String,
    #[serde(default)]
    pack_sha256s: Vec<String>,
    #[serde(default)]
    snapshot_sha256: Option<String>,
    accepted_members: Vec<NoIntroPackStateMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoIntroPackStagedState {
    schema_version: u32,
    pack_sha256: String,
    snapshot_sha256: String,
    accepted_members: Vec<NoIntroPackStateMember>,
    rejected: Vec<RejectedNoIntroPackMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoIntroPackStateMember {
    member: String,
    artifact_sha256: String,
    system_name: String,
    variant: super::import::NoIntroVariant,
    upstream_version: Option<String>,
    #[serde(default)]
    entry_count: usize,
    #[serde(default)]
    rom_count: usize,
}

fn managed_store(storage_root: &Path) -> Result<ManagedSourceStore, NoIntroPackImportError> {
    let descriptor = ManagedSourceDescriptor {
        provider_id: MANAGED_PROVIDER_ID.to_string(),
        display_name: "No-Intro managed pack lifecycle".to_string(),
        source_kind: ManagedSourceKind::Local,
        source: ManagedSourceReference::LocalPath(PathBuf::from("/emuwiz/no-intro-pack")),
        expected_media_type: MANAGED_MEDIA_TYPE.to_string(),
        maximum_size_bytes: NO_INTRO_PACK_MAX_BYTES,
        attribution_url: None,
        parser_schema_version: MANAGED_PARSER_SCHEMA.to_string(),
        trust: ManagedSourceTrust::Official,
    };
    ManagedSourceStore::new(storage_root.join(MANAGED_STORE_DIRECTORY), descriptor)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

fn encode_managed_state(state: &NoIntroPackState) -> Result<Vec<u8>, NoIntroPackImportError> {
    serde_json::to_vec(state).map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

fn decode_managed_state(bytes: &[u8]) -> Result<NoIntroPackState, NoIntroPackImportError> {
    serde_json::from_slice(bytes).map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

fn active_managed_state(
    storage_root: &Path,
) -> Result<Option<(NoIntroPackState, String)>, NoIntroPackImportError> {
    let store = managed_store(storage_root)?;
    let Some(snapshot) = store
        .active_snapshot()
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?
    else {
        return Ok(None);
    };
    let bytes = store
        .snapshot_bytes(&snapshot)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    Ok(Some((decode_managed_state(&bytes)?, snapshot.sha256)))
}

fn activate_managed_state(
    storage_root: &Path,
    state: &NoIntroPackState,
    expected_active: Option<&str>,
) -> Result<String, NoIntroPackImportError> {
    let store = managed_store(storage_root)?;
    let bytes = encode_managed_state(state)?;
    let staged = store
        .stage_bytes(&bytes, ManagedSourceMetadata::default())
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    let candidate = store
        .validate_candidate(
            staged,
            ValidationReport {
                valid: true,
                summary: "validated No-Intro managed snapshot state".to_string(),
                record_count: Some(state.accepted_members.len() as u64),
                warnings: Vec::new(),
            },
        )
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    let result = store
        .activate_snapshot(&candidate, expected_active)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    Ok(result.active.sha256)
}

#[derive(Debug, Clone, Copy)]
struct PackLimits;

impl PackLimits {
    fn validate_archive(&self, path: &Path, bytes: u64) -> Result<(), NoIntroPackImportError> {
        if bytes > NO_INTRO_PACK_MAX_BYTES {
            return Err(NoIntroPackImportError::LimitExceeded {
                detail: format!("ZIP is {bytes} bytes; maximum is {NO_INTRO_PACK_MAX_BYTES}"),
            });
        }
        if !path.is_absolute() {
            return Err(NoIntroPackImportError::InvalidArchive {
                detail: "pack path must be absolute".to_string(),
            });
        }
        Ok(())
    }
}

/// Imports a user-provided No-Intro ZIP into the production app-data area.
pub fn import_no_intro_pack(
    path: &Path,
) -> Result<NoIntroPackImportReport, NoIntroPackImportError> {
    let root = crate::app_dirs::data_path(PACK_DIRECTORY).map_err(|error| {
        NoIntroPackImportError::State(format!("cannot resolve application data path: {error}"))
    })?;
    import_no_intro_pack_at(path, &root)
}

/// Browser-assisted import seam: validate and retain a candidate, but leave
/// the active source untouched until explicit activation.
pub fn stage_no_intro_pack(path: &Path) -> Result<NoIntroPackImportReport, NoIntroPackImportError> {
    let root = crate::app_dirs::data_path(PACK_DIRECTORY).map_err(|error| {
        NoIntroPackImportError::State(format!("cannot resolve application data path: {error}"))
    })?;
    stage_no_intro_pack_at(path, &root)
}

/// Testable/local-pack seam. `storage_root` is the complete app-owned store
/// for this source and may point at a temporary directory in tests.
pub fn import_no_intro_pack_at(
    path: &Path,
    storage_root: &Path,
) -> Result<NoIntroPackImportReport, NoIntroPackImportError> {
    publish_no_intro_pack_at(path, storage_root, true)
}

/// Validates and publishes a content-addressed candidate without changing
/// the active No-Intro source.  The candidate is retained in a separate
/// staged record until [`activate_staged_no_intro_pack_at`] is called.
pub fn stage_no_intro_pack_at(
    path: &Path,
    storage_root: &Path,
) -> Result<NoIntroPackImportReport, NoIntroPackImportError> {
    publish_no_intro_pack_at(path, storage_root, false)
}

fn publish_no_intro_pack_at(
    path: &Path,
    storage_root: &Path,
    activate: bool,
) -> Result<NoIntroPackImportReport, NoIntroPackImportError> {
    let pack_sha256 = validate_pack(path)?;

    ensure_directory(storage_root)?;
    let state_path = storage_root.join("state.json");
    let managed_active = active_managed_state(storage_root)?;
    let active_state = managed_active
        .as_ref()
        .map(|(state, _)| state.clone())
        .or_else(|| load_state(&state_path).ok());
    if let Some(state) = active_state.as_ref()
        && state.schema_version == NO_INTRO_PACK_SCHEMA_VERSION
        && (state.pack_sha256 == pack_sha256
            || state.pack_sha256s.iter().any(|sha| sha == &pack_sha256))
    {
        let snapshot_path = storage_root.join("snapshots").join(
            state
                .snapshot_sha256
                .as_deref()
                .unwrap_or(&state.pack_sha256),
        );
        if snapshot_is_complete(&snapshot_path, &state.accepted_members) {
            let accepted = load_sources(&snapshot_path, &state.accepted_members)?;
            let report = NoIntroPackImportReport {
                status: NoIntroPackImportStatus::Unchanged,
                pack_sha256,
                snapshot_path,
                accepted,
                rejected: Vec::new(),
            };
            if !activate {
                write_staged_state(storage_root, &report)?;
            }
            return Ok(report);
        }
    }

    let staging = storage_root.join(format!(".staging-{}-{}", std::process::id(), unique_id()));
    let result = build_staged_snapshot(path, &staging);
    let (new_members, mut rejected) = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
    };

    let mut accepted_members = new_members;
    let mut pack_sha256s = vec![pack_sha256.clone()];
    if let Some(previous) = active_state.as_ref()
        && previous.schema_version == NO_INTRO_PACK_SCHEMA_VERSION
    {
        let previous_snapshot = storage_root.join("snapshots").join(
            previous
                .snapshot_sha256
                .as_deref()
                .unwrap_or(&previous.pack_sha256),
        );
        if snapshot_is_complete(&previous_snapshot, &previous.accepted_members) {
            let old_members = &previous.accepted_members;
            let settled = settle_list_by_list(
                &mut accepted_members,
                &mut rejected,
                &staging,
                old_members,
                &previous_snapshot,
            );
            if let Err(error) = settled {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
            // Taken before yours are added: a list you have twice, by its date
            // and by its numbers, stays twice.
            let in_pack: BTreeSet<_> = accepted_members.iter().map(list_key).collect();
            let mut replaced = Vec::new();
            for (index, member) in old_members.iter().enumerate() {
                if in_pack.contains(&list_key(member)) {
                    replaced.push(index);
                    continue;
                }
                let source = previous_snapshot.join("dats").join(format!("{index}.dat"));
                let target_index = accepted_members.len();
                fs::copy(
                    &source,
                    staging.join("dats").join(format!("{target_index}.dat")),
                )
                .map_err(|error| io_error(&source, error))?;
                accepted_members.push(member.clone());
            }
            let kept = older_entries::keep_what_is_only_there(
                &mut accepted_members,
                &staging,
                old_members,
                &previous_snapshot,
                &replaced,
            );
            if let Err(error) = kept {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
            pack_sha256s.extend(previous.pack_sha256s.clone());
            pack_sha256s.push(previous.pack_sha256.clone());
            pack_sha256s.sort();
            pack_sha256s.dedup();
        }
    }
    let snapshot_id = snapshot_id(&accepted_members);
    let snapshot_path = storage_root.join("snapshots").join(&snapshot_id);
    fs::create_dir_all(snapshot_path.parent().unwrap())
        .map_err(|error| io_error(&snapshot_path, error))?;
    if snapshot_path.exists() {
        in_the_order_of(&snapshot_path, &mut accepted_members);
        if !snapshot_matches_members(&snapshot_path, &accepted_members) {
            let _ = fs::remove_dir_all(&staging);
            return Err(NoIntroPackImportError::State(
                "content-addressed snapshot directory already exists but does not match the \
                 imported pack"
                    .to_string(),
            ));
        }
        let _ = fs::remove_dir_all(&staging);
    } else if let Err(error) = fs::rename(&staging, &snapshot_path) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io_error(&snapshot_path, error));
    }

    let state = NoIntroPackState {
        schema_version: NO_INTRO_PACK_SCHEMA_VERSION,
        pack_sha256: pack_sha256.clone(),
        pack_sha256s: pack_sha256s.clone(),
        snapshot_sha256: Some(snapshot_id.clone()),
        accepted_members: accepted_members.clone(),
    };
    let accepted = load_sources(&snapshot_path, &state.accepted_members)?;
    let report = NoIntroPackImportReport {
        status: NoIntroPackImportStatus::Updated,
        pack_sha256: pack_sha256.clone(),
        snapshot_path,
        accepted,
        rejected: rejected.clone(),
    };
    if activate {
        let expected_active = managed_active.as_ref().map(|(_, hash)| hash.as_str());
        activate_managed_state(storage_root, &state, expected_active)?;
        // Keep the pre-managed pointer as a read-only migration mirror for
        // older installations. New reads prefer the provider-neutral store.
        write_active_state(storage_root, &state)?;
        prune_old_snapshots(storage_root, &snapshot_id);
        let _ = super::managed_lifecycle::register_no_intro_pack_at(
            storage_root,
            &pack_sha256,
            &snapshot_id,
            &report.accepted,
            &rejected,
        )?;
    } else {
        write_staged_state(storage_root, &report)?;
    }
    Ok(report)
}

fn list_key(member: &NoIntroPackStateMember) -> (String, String) {
    (member.system_name.clone(), format!("{:?}", member.variant))
}

/// Takes out of a new pack the lists that are not newer than the ones in use,
/// so that using the pack never replaces a list by an older one. Those in use
/// are added again with the ones the pack does not have.
fn settle_list_by_list(
    members: &mut Vec<NoIntroPackStateMember>,
    rejected: &mut Vec<RejectedNoIntroPackMember>,
    staging: &Path,
    mine: &[NoIntroPackStateMember],
    my_snapshot: &Path,
) -> Result<(), NoIntroPackImportError> {
    let file = |snapshot: &Path, index: usize| snapshot.join("dats").join(format!("{index}.dat"));
    // Some packs hold a list twice, by its date and by its release numbers
    // ("#408"): the date decides.
    let best = |all: &[NoIntroPackStateMember], name: &str, variant| {
        all.iter()
            .enumerate()
            .filter(|(_, one)| one.system_name == name && one.variant == variant)
            .filter(|(_, one)| !one.member.starts_with(OLDER_ENTRIES))
            .min_by_key(|(_, one)| {
                let version = one.upstream_version.as_deref();
                version.is_none_or(|version| version.starts_with('#'))
            })
            .map(|(index, _)| index)
    };
    let mut stays: BTreeMap<(String, String), &str> = BTreeMap::new();
    for (index, new) in members.iter().enumerate() {
        if best(members, &new.system_name, new.variant) != Some(index) {
            continue;
        }
        let Some(at) = best(mine, &new.system_name, new.variant) else {
            continue;
        };
        if mine[at].artifact_sha256 == new.artifact_sha256 {
            continue;
        }
        let newer = new
            .upstream_version
            .as_deref()
            .zip(mine[at].upstream_version.as_deref())
            .and_then(|(new, mine)| crate::dat::catalogue_import::compare_revisions(new, mine));
        let why = match newer {
            Some(std::cmp::Ordering::Greater) => continue,
            Some(std::cmp::Ordering::Less) => "yours is newer",
            // What they list decides, when the new one has all of yours.
            _ => {
                let new = crate::dat::catalogue_import::contents(&file(staging, index));
                let mine = crate::dat::catalogue_import::contents(&file(my_snapshot, at));
                match (new, mine) {
                    (Ok(new), Ok(mine)) if new.is_superset(&mine) => continue,
                    _ => "it cannot be said which one is newer, so yours stays",
                }
            }
        };
        stays.insert(list_key(new), why);
    }
    if stays.is_empty() {
        return Ok(());
    }
    let mut kept = Vec::new();
    for (index, member) in std::mem::take(members).into_iter().enumerate() {
        let path = file(staging, index);
        if let Some(why) = stays.get(&list_key(&member)) {
            fs::remove_file(&path).map_err(|error| io_error(&path, error))?;
            rejected.push(RejectedNoIntroPackMember {
                member: member.system_name,
                reason: why.to_string(),
                damaged: false,
                yours_stays: true,
            });
            continue;
        }
        if kept.len() != index {
            fs::rename(&path, file(staging, kept.len())).map_err(|error| io_error(&path, error))?;
        }
        kept.push(member);
    }
    *members = kept;
    Ok(())
}

/// The same lists may have been stored before in another order.
fn in_the_order_of(snapshot: &Path, members: &mut [NoIntroPackStateMember]) {
    for index in 0..members.len() {
        let path = snapshot.join("dats").join(format!("{index}.dat"));
        let Ok(sha) = sha256_file(&path) else {
            return;
        };
        let found = (index..members.len()).find(|at| members[*at].artifact_sha256 == sha);
        if let Some(found) = found {
            members.swap(index, found);
        }
    }
}

fn write_active_state(
    storage_root: &Path,
    state: &NoIntroPackState,
) -> Result<(), NoIntroPackImportError> {
    let body = serde_json::to_string_pretty(state)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    crate::atomic_write_text(&storage_root.join("state.json"), &format!("{body}\n"))
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

fn write_staged_state(
    storage_root: &Path,
    report: &NoIntroPackImportReport,
) -> Result<(), NoIntroPackImportError> {
    let accepted_members = report
        .accepted
        .iter()
        .map(|source| NoIntroPackStateMember {
            member: source.artifact_name.clone(),
            artifact_sha256: source.artifact_sha256.clone(),
            system_name: source.system_name.clone(),
            variant: source.variant,
            upstream_version: source.upstream_version.clone(),
            entry_count: source.entry_count,
            rom_count: source.rom_count,
        })
        .collect();
    let staged = NoIntroPackStagedState {
        schema_version: NO_INTRO_PACK_SCHEMA_VERSION,
        pack_sha256: report.pack_sha256.clone(),
        snapshot_sha256: report
            .snapshot_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| NoIntroPackImportError::State("staged snapshot has no id".into()))?
            .to_string(),
        accepted_members,
        rejected: report.rejected.clone(),
    };
    let body = serde_json::to_string_pretty(&staged)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    crate::atomic_write_text(&storage_root.join("staged.json"), &format!("{body}\n"))
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

/// Activates the staged candidate, if its content-addressed payload is still
/// complete.  No source DAT is rewritten and no network is involved.
pub fn activate_staged_no_intro_pack_at(
    storage_root: &Path,
) -> Result<NoIntroPackActivationReport, NoIntroPackImportError> {
    let staged_path = storage_root.join("staged.json");
    let staged: NoIntroPackStagedState = serde_json::from_str(
        &fs::read_to_string(&staged_path).map_err(|error| io_error(&staged_path, error))?,
    )
    .map_err(|error| NoIntroPackImportError::State(error.to_string()))?;
    if staged.schema_version != NO_INTRO_PACK_SCHEMA_VERSION {
        return Err(NoIntroPackImportError::State(
            "unsupported staged No-Intro pack schema".into(),
        ));
    }
    let snapshot_path = storage_root.join("snapshots").join(&staged.snapshot_sha256);
    if !snapshot_is_complete(&snapshot_path, &staged.accepted_members) {
        return Err(NoIntroPackImportError::State(
            "staged No-Intro snapshot is incomplete".into(),
        ));
    }
    let managed_active = active_managed_state(storage_root)?;
    let previous = managed_active
        .as_ref()
        .map(|(state, _)| state.clone())
        .or_else(|| load_state(&storage_root.join("state.json")).ok());
    let mut pack_sha256s = previous
        .as_ref()
        .map(|state| state.pack_sha256s.clone())
        .unwrap_or_default();
    if let Some(state) = previous.as_ref()
        && !state.pack_sha256.is_empty()
    {
        pack_sha256s.push(state.pack_sha256.clone());
    }
    pack_sha256s.push(staged.pack_sha256.clone());
    pack_sha256s.sort();
    pack_sha256s.dedup();
    let state = NoIntroPackState {
        schema_version: NO_INTRO_PACK_SCHEMA_VERSION,
        pack_sha256: staged.pack_sha256.clone(),
        pack_sha256s,
        snapshot_sha256: Some(staged.snapshot_sha256.clone()),
        accepted_members: staged.accepted_members.clone(),
    };
    let expected_active = managed_active.as_ref().map(|(_, hash)| hash.as_str());
    activate_managed_state(storage_root, &state, expected_active)?;
    // Migration mirror; authoritative active/history state is managed/.
    write_active_state(storage_root, &state)?;
    let accepted = load_sources(&snapshot_path, &state.accepted_members)?;
    let _ = super::managed_lifecycle::register_no_intro_pack_at(
        storage_root,
        &staged.pack_sha256,
        &staged.snapshot_sha256,
        &accepted,
        &staged.rejected,
    )?;
    fs::remove_file(&staged_path).map_err(|error| io_error(&staged_path, error))?;
    Ok(NoIntroPackActivationReport {
        import: NoIntroPackImportReport {
            status: NoIntroPackImportStatus::Updated,
            pack_sha256: staged.pack_sha256,
            snapshot_path,
            accepted,
            rejected: staged.rejected,
        },
        verification: crate::identity_source::managed_snapshot::VerificationFreshness::NeedsRecheck,
    })
}

/// Restores the lifecycle-selected predecessor without deleting the newer
/// snapshot. The returned verification marker is intentionally the same as a
/// fresh activation: ROM verification must be rerun against the restored
/// source.
pub fn rollback_no_intro_pack_at(
    storage_root: &Path,
) -> Result<NoIntroPackActivationReport, NoIntroPackImportError> {
    let store = managed_store(storage_root)?;
    let current = active_managed_state(storage_root)?
        .ok_or_else(|| NoIntroPackImportError::State("no active No-Intro snapshot".into()))?;
    let target_record = store
        .history_snapshots()
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?
        .into_iter()
        .next()
        .ok_or_else(|| {
            NoIntroPackImportError::State("no safe No-Intro rollback is available".into())
        })?;
    let target = decode_managed_state(
        &store
            .snapshot_bytes(&target_record)
            .map_err(|error| NoIntroPackImportError::State(error.to_string()))?,
    )?;
    let members: Vec<_> = target
        .accepted_members
        .iter()
        .map(|member| NoIntroPackStateMember {
            member: member.member.clone(),
            artifact_sha256: member.artifact_sha256.clone(),
            system_name: member.system_name.clone(),
            variant: member.variant,
            upstream_version: member.upstream_version.clone(),
            entry_count: member.entry_count,
            rom_count: member.rom_count,
        })
        .collect();
    let target_snapshot = target
        .snapshot_sha256
        .clone()
        .ok_or_else(|| NoIntroPackImportError::State("rollback target has no snapshot".into()))?;
    let snapshot_path = storage_root.join("snapshots").join(&target_snapshot);
    if !snapshot_is_complete(&snapshot_path, &members) {
        return Err(NoIntroPackImportError::State(
            "rollback target snapshot is incomplete".into(),
        ));
    }
    let state = NoIntroPackState {
        schema_version: NO_INTRO_PACK_SCHEMA_VERSION,
        pack_sha256: target.pack_sha256.clone(),
        pack_sha256s: current.0.pack_sha256s,
        snapshot_sha256: Some(target_snapshot.clone()),
        accepted_members: members,
    };
    activate_managed_state(storage_root, &state, Some(current.1.as_str()))?;
    write_active_state(storage_root, &state)?;
    let accepted = load_sources(&snapshot_path, &state.accepted_members)?;
    let rejected = super::managed_lifecycle::load_no_intro_pack_snapshots_at(storage_root)
        .map_err(|error| NoIntroPackImportError::State(error.to_string()))?
        .into_iter()
        .find(|snapshot| snapshot.pack_sha256 == target.pack_sha256)
        .map(|snapshot| snapshot.rejected)
        .unwrap_or_default();
    let _ = super::managed_lifecycle::register_no_intro_pack_at(
        storage_root,
        &target.pack_sha256,
        &target_snapshot,
        &accepted,
        &rejected,
    )?;
    Ok(NoIntroPackActivationReport {
        import: NoIntroPackImportReport {
            status: NoIntroPackImportStatus::Updated,
            pack_sha256: target.pack_sha256.clone(),
            snapshot_path,
            accepted,
            rejected,
        },
        verification: crate::identity_source::managed_snapshot::VerificationFreshness::NeedsRecheck,
    })
}

/// Compares a staged content-addressed snapshot with the active pointer.
pub fn compare_staged_no_intro_pack_at(
    storage_root: &Path,
) -> Result<Option<NoIntroPackComparison>, NoIntroPackImportError> {
    let staged_path = storage_root.join("staged.json");
    let staged: NoIntroPackStagedState = match fs::read_to_string(&staged_path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|error| NoIntroPackImportError::State(error.to_string()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(&staged_path, error)),
    };
    let Some(active) = active_managed_state(storage_root)?
        .map(|(state, _)| state)
        .or_else(|| load_state(&storage_root.join("state.json")).ok())
    else {
        return Ok(Some(NoIntroPackComparison::NoActiveSnapshot));
    };
    if active.snapshot_sha256.as_deref() == Some(staged.snapshot_sha256.as_str()) {
        return Ok(Some(NoIntroPackComparison::SameSnapshot));
    }

    // Some packs hold a list twice, by its date and by its release numbers
    // ("#408"). Those cannot be compared with each other: the date decides.
    let numbered = |member: &NoIntroPackStateMember| {
        member
            .upstream_version
            .as_deref()
            .is_some_and(|version| version.starts_with('#'))
    };
    let same = |one: &NoIntroPackStateMember, other: &NoIntroPackStateMember| {
        one.system_name == other.system_name && one.variant == other.variant
    };
    let comparable = staged
        .accepted_members
        .iter()
        .filter(|candidate| !candidate.member.starts_with(OLDER_ENTRIES))
        .filter(|candidate| {
            !numbered(candidate)
                || !staged
                    .accepted_members
                    .iter()
                    .any(|other| same(other, candidate) && !numbered(other))
        })
        .filter_map(|candidate| {
            let installed = active
                .accepted_members
                .iter()
                .filter(|member| same(member, candidate))
                .min_by_key(|member| numbered(member) != numbered(candidate))?;
            Some((
                candidate.upstream_version.as_deref()?,
                installed.upstream_version.as_deref()?,
            ))
        })
        .collect::<Vec<_>>();
    if comparable.is_empty() {
        return Ok(Some(NoIntroPackComparison::RevisionUnknown));
    }

    let mut newer = false;
    let mut older = false;
    let mut unknown = false;
    for (candidate, installed) in comparable {
        match crate::dat::catalogue_import::compare_revisions(candidate, installed) {
            Some(std::cmp::Ordering::Greater) => newer = true,
            Some(std::cmp::Ordering::Less) => older = true,
            Some(std::cmp::Ordering::Equal) => {}
            None => unknown = true,
        }
    }
    let comparison = match (newer, older, unknown) {
        (true, false, false) => NoIntroPackComparison::NewerRevision,
        (false, true, false) => NoIntroPackComparison::OlderRevision,
        (false, false, false) => NoIntroPackComparison::SameRevision,
        _ => NoIntroPackComparison::RevisionUnknown,
    };
    Ok(Some(comparison))
}

/// Loads a validated staged candidate without activating it.
pub fn load_staged_no_intro_pack_at(
    storage_root: &Path,
) -> Result<Option<Vec<ImportedNoIntroSource>>, NoIntroPackImportError> {
    let staged_path = storage_root.join("staged.json");
    let staged: NoIntroPackStagedState = match fs::read_to_string(&staged_path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|error| NoIntroPackImportError::State(error.to_string()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(&staged_path, error)),
    };
    let snapshot_path = storage_root.join("snapshots").join(&staged.snapshot_sha256);
    if !snapshot_is_complete(&snapshot_path, &staged.accepted_members) {
        return Err(NoIntroPackImportError::State(
            "staged No-Intro snapshot is incomplete".into(),
        ));
    }
    Ok(Some(load_sources(
        &snapshot_path,
        &staged.accepted_members,
    )?))
}

/// Compares two already validated No-Intro source sets. This function never
/// reads ROMs and never uses filenames as identity when a DAT checksum exists.
pub fn compare_no_intro_sources(
    active: &[ImportedNoIntroSource],
    candidate: &[ImportedNoIntroSource],
) -> NoIntroPackDelta {
    let active_entries = entry_map(active);
    let candidate_entries = entry_map(candidate);
    let active_keys: BTreeSet<_> = active_entries.keys().cloned().collect();
    let candidate_keys: BTreeSet<_> = candidate_entries.keys().cloned().collect();
    let mut delta = NoIntroPackDelta {
        entries_added: candidate_keys.difference(&active_keys).count(),
        entries_removed: active_keys.difference(&candidate_keys).count(),
        ..NoIntroPackDelta::default()
    };
    let mut renamed_hashes = BTreeSet::new();
    for key in active_keys.intersection(&candidate_keys) {
        let (active_name, active_hash) = &active_entries[key];
        let (candidate_name, candidate_hash) = &candidate_entries[key];
        if active_hash != candidate_hash {
            delta.entries_changed += 1;
            delta.hash_changes += 1;
        } else if active_name != candidate_name {
            delta.renamed_canonical_entries += 1;
            renamed_hashes.insert(active_hash.clone());
        }
    }
    let active_by_hash = hash_to_names(&active_entries);
    let candidate_by_hash = hash_to_names(&candidate_entries);
    for hash in active_by_hash
        .keys()
        .filter(|hash| candidate_by_hash.contains_key(*hash))
    {
        if active_by_hash[hash] != candidate_by_hash[hash] && !renamed_hashes.contains(hash) {
            delta.renamed_canonical_entries += 1;
        }
    }
    let active_metadata = metadata_map(active);
    let candidate_metadata = metadata_map(candidate);
    for scope in active_metadata.keys().chain(candidate_metadata.keys()) {
        if active_metadata.get(scope) != candidate_metadata.get(scope)
            && !delta.metadata_changes.contains(scope)
        {
            delta.metadata_changes.push(scope.clone());
        }
    }
    delta.metadata_changes.sort();
    delta
}

fn entry_map(sources: &[ImportedNoIntroSource]) -> BTreeMap<String, (String, String)> {
    let mut entries = BTreeMap::new();
    for source in sources {
        for refs in [
            &source.index.by_sha1,
            &source.index.by_md5,
            &source.index.by_crc32,
            &source.index.by_sha256,
        ] {
            for values in refs.values() {
                for entry in values {
                    let key = format!(
                        "{}|{:?}|{:?}",
                        source.system_name, source.variant, entry.member_key
                    );
                    let hash = entry
                        .checksums
                        .iter()
                        .max_by_key(|checksum| checksum.algorithm)
                        .map(|checksum| {
                            format!("{}:{}", checksum.algorithm.label(), checksum.value)
                        })
                        .unwrap_or_else(|| "no-checksum".into());
                    entries.entry(key).or_insert_with(|| {
                        (format!("{}::{}", entry.game_name, entry.rom_name), hash)
                    });
                }
            }
        }
    }
    entries
}

fn hash_to_names(
    entries: &BTreeMap<String, (String, String)>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut result = BTreeMap::new();
    for (name, hash) in entries.values() {
        result
            .entry(hash.clone())
            .or_insert_with(BTreeSet::new)
            .insert(name.clone());
    }
    result
}

fn metadata_map(
    sources: &[ImportedNoIntroSource],
) -> BTreeMap<String, (Option<String>, usize, usize)> {
    sources
        .iter()
        .map(|source| {
            (
                format!("{}|{:?}", source.system_name, source.variant),
                (
                    source.upstream_version.clone(),
                    source.entry_count,
                    source.rom_count,
                ),
            )
        })
        .collect()
}

/// Compare only the conservative release signals emitted by No-Intro DATs.
/// Numeric versions are compared numerically (not lexically); other values
/// are comparable only when identical. Unknown or mixed signals never claim
/// that a downloaded pack is newer or current.
/// Loads a persisted staged candidate without activating or reparsing the
/// active source. A damaged candidate is reported rather than shown as ready.
pub fn load_staged_no_intro_pack_summary_at(
    storage_root: &Path,
) -> Result<Option<NoIntroPackInspection>, NoIntroPackImportError> {
    let staged_path = storage_root.join("staged.json");
    let staged: NoIntroPackStagedState = match fs::read_to_string(&staged_path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|error| NoIntroPackImportError::State(error.to_string()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(&staged_path, error)),
    };
    let snapshot_path = storage_root.join("snapshots").join(&staged.snapshot_sha256);
    if !snapshot_is_complete(&snapshot_path, &staged.accepted_members) {
        return Err(NoIntroPackImportError::State(
            "staged No-Intro snapshot is incomplete".into(),
        ));
    }
    Ok(Some(NoIntroPackInspection {
        pack_sha256: staged.pack_sha256,
        classification: NoIntroPackClassification::from_variants(
            staged.accepted_members.iter().map(|member| member.variant),
        ),
        accepted: staged
            .accepted_members
            .into_iter()
            .map(|member| NoIntroPackMemberInspection {
                member: member.member,
                system_name: member.system_name,
                variant: member.variant,
                upstream_version: member.upstream_version,
                artifact_sha256: member.artifact_sha256,
                entry_count: member.entry_count,
                rom_count: member.rom_count,
            })
            .collect(),
        rejected: staged.rejected,
    }))
}

/// Validates a pack without publishing a snapshot or changing any managed
/// state. The same bounded ZIP traversal and DAT parser used by import are
/// used here; only the temporary staging directory is created and removed.
pub fn inspect_no_intro_pack_at(
    path: &Path,
) -> Result<NoIntroPackInspection, NoIntroPackImportError> {
    let pack_sha256 = validate_pack(path)?;
    let staging = std::env::temp_dir().join(format!(
        "archivefs-no-intro-inspect-{}-{}",
        std::process::id(),
        unique_id()
    ));
    let result = build_staged_snapshot(path, &staging);
    let (accepted_members, rejected) = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    let inspection = NoIntroPackInspection {
        pack_sha256,
        classification: NoIntroPackClassification::from_variants(
            accepted_members.iter().map(|member| member.variant),
        ),
        accepted: accepted_members
            .iter()
            .map(|member| NoIntroPackMemberInspection {
                member: member.member.clone(),
                system_name: member.system_name.clone(),
                variant: member.variant,
                upstream_version: member.upstream_version.clone(),
                artifact_sha256: member.artifact_sha256.clone(),
                entry_count: member.entry_count,
                rom_count: member.rom_count,
            })
            .collect(),
        rejected,
    };
    let _ = fs::remove_dir_all(&staging);
    Ok(inspection)
}

pub fn inspect_no_intro_pack(path: &Path) -> Result<NoIntroPackInspection, NoIntroPackImportError> {
    inspect_no_intro_pack_at(path)
}

pub fn load_current_no_intro_pack_summary_at(
    storage_root: &Path,
) -> Result<Option<NoIntroPackInstalledSummary>, NoIntroPackImportError> {
    let state = match active_managed_state(storage_root)? {
        Some((state, _)) => state,
        None => match load_state(&storage_root.join("state.json")) {
            Ok(state) => state,
            Err(NoIntroPackImportError::Io { error, .. })
                if error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        },
    };
    if state.schema_version != NO_INTRO_PACK_SCHEMA_VERSION {
        return Err(NoIntroPackImportError::State(format!(
            "unsupported No-Intro pack schema version {}",
            state.schema_version
        )));
    }
    let snapshot = storage_root.join("snapshots").join(
        state
            .snapshot_sha256
            .as_deref()
            .unwrap_or(&state.pack_sha256),
    );
    if !snapshot_is_complete(&snapshot, &state.accepted_members) {
        return Err(NoIntroPackImportError::State(
            "published No-Intro pack snapshot is incomplete".to_string(),
        ));
    }
    Ok(Some(NoIntroPackInspection {
        pack_sha256: state.pack_sha256,
        classification: NoIntroPackClassification::from_variants(
            state.accepted_members.iter().map(|member| member.variant),
        ),
        accepted: state
            .accepted_members
            .iter()
            .map(|member| NoIntroPackMemberInspection {
                member: member.member.clone(),
                system_name: member.system_name.clone(),
                variant: member.variant,
                upstream_version: member.upstream_version.clone(),
                artifact_sha256: member.artifact_sha256.clone(),
                entry_count: member.entry_count,
                rom_count: member.rom_count,
            })
            .collect(),
        rejected: Vec::new(),
    }))
}

pub fn load_current_no_intro_pack_summary()
-> Result<Option<NoIntroPackInstalledSummary>, NoIntroPackImportError> {
    let root = crate::app_dirs::data_path(PACK_DIRECTORY).map_err(|error| {
        NoIntroPackImportError::State(format!("cannot resolve application data path: {error}"))
    })?;
    load_current_no_intro_pack_summary_at(&root)
}

/// Loads the currently published pack after a process restart. The files are
/// re-parsed through the ordinary No-Intro importer, so a damaged snapshot is
/// never silently returned as usable evidence.
pub fn load_current_no_intro_pack_at(
    storage_root: &Path,
) -> Result<Option<Vec<ImportedNoIntroSource>>, NoIntroPackImportError> {
    let state = match active_managed_state(storage_root)? {
        Some((state, _)) => state,
        None => match load_state(&storage_root.join("state.json")) {
            Ok(state) => state,
            Err(NoIntroPackImportError::Io { error, .. })
                if error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        },
    };
    if state.schema_version != NO_INTRO_PACK_SCHEMA_VERSION {
        return Err(NoIntroPackImportError::State(format!(
            "unsupported No-Intro pack schema version {}",
            state.schema_version
        )));
    }
    let snapshot = storage_root.join("snapshots").join(
        state
            .snapshot_sha256
            .as_deref()
            .unwrap_or(&state.pack_sha256),
    );
    if !snapshot_is_complete(&snapshot, &state.accepted_members) {
        return Err(NoIntroPackImportError::State(
            "published No-Intro pack snapshot is incomplete".to_string(),
        ));
    }
    Ok(Some(load_sources(&snapshot, &state.accepted_members)?))
}

pub fn load_current_no_intro_pack()
-> Result<Option<Vec<ImportedNoIntroSource>>, NoIntroPackImportError> {
    let root = crate::app_dirs::data_path(PACK_DIRECTORY).map_err(|error| {
        NoIntroPackImportError::State(format!("cannot resolve application data path: {error}"))
    })?;
    load_current_no_intro_pack_at(&root)
}

fn build_staged_snapshot(
    pack_path: &Path,
    staging: &Path,
) -> Result<(Vec<NoIntroPackStateMember>, Vec<RejectedNoIntroPackMember>), NoIntroPackImportError> {
    fs::create_dir_all(staging.join("dats")).map_err(|error| io_error(staging, error))?;
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut unreadable = None;
    each_list(pack_path, &mut |member, bytes| {
        if !is_dat_name(&member) {
            return Ok(());
        }
        let damaged = |member: &str, reason: String| RejectedNoIntroPackMember {
            member: member.to_string(),
            reason,
            damaged: true,
            yours_stays: false,
        };
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(reason) => {
                rejected.push(damaged(&member, reason));
                return Ok(());
            }
        };
        // Accepted members are stored contiguously: the ones left out have no
        // number in the snapshot.
        let output_path = staging.join("dats").join(format!("{}.dat", accepted.len()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output_path)
            .and_then(|mut output| {
                output.write_all(&bytes)?;
                output.sync_all()
            });
        written.map_err(|error| io_error(&output_path, error))?;
        drop(bytes);
        let problem = match import_no_intro_dat(&output_path) {
            Ok(source)
                if source
                    .dat
                    .source
                    .parse_warnings
                    .iter()
                    .any(|warning| warning.to_ascii_lowercase().contains("truncated")) =>
            {
                NoIntroPackImportError::IncompleteDat {
                    member: member.clone(),
                    detail: "parser reported a truncated document".to_string(),
                }
            }
            Ok(source) => {
                accepted.push(NoIntroPackStateMember {
                    member,
                    artifact_sha256: source.artifact_sha256,
                    system_name: source.system_name,
                    variant: source.variant,
                    upstream_version: source.upstream_version,
                    entry_count: source.entry_count,
                    rom_count: source.rom_count,
                });
                return Ok(());
            }
            Err(NoIntroImportError::NotNoIntro {
                detected_ecosystem, ..
            }) => {
                fs::remove_file(&output_path).map_err(|error| io_error(&output_path, error))?;
                rejected.push(RejectedNoIntroPackMember {
                    member,
                    reason: format!(
                        "content identifies as {}, not No-Intro",
                        detected_ecosystem.label()
                    ),
                    damaged: false,
                    yours_stays: false,
                });
                return Ok(());
            }
            Err(error) => NoIntroPackImportError::CorruptDat {
                member: member.clone(),
                error,
            },
        };
        // One damaged list is left out and named; the others are good.
        fs::remove_file(&output_path).map_err(|error| io_error(&output_path, error))?;
        let reason = match &problem {
            NoIntroPackImportError::CorruptDat { error, .. } => error.to_string(),
            _ => "it ends in the middle".to_string(),
        };
        rejected.push(damaged(&member, reason));
        unreadable.get_or_insert(problem);
        Ok(())
    })?;
    match unreadable {
        Some(problem) if accepted.is_empty() => Err(problem),
        _ => Ok((accepted, rejected)),
    }
}

/// How deep below a chosen folder lists are looked for.
const FOLDER_DEPTH: usize = 6;

/// The .dat, .xml and .zip files below `folder`, by their path in it. Links are not
/// followed.
fn files_in_folder(folder: &Path) -> Result<Vec<(String, PathBuf)>, NoIntroPackImportError> {
    let mut files = Vec::new();
    let mut looked_at = 0;
    let mut folders = vec![(folder.to_path_buf(), 0)];
    while let Some((here, depth)) = folders.pop() {
        for entry in fs::read_dir(&here).map_err(|error| io_error(&here, error))? {
            let entry = entry.map_err(|error| io_error(&here, error))?;
            looked_at += 1;
            if looked_at > NO_INTRO_PACK_MAX_MEMBERS {
                return Err(NoIntroPackImportError::LimitExceeded {
                    detail: format!("the folder holds more than {NO_INTRO_PACK_MAX_MEMBERS} files"),
                });
            }
            let path = entry.path();
            let kind = entry.file_type().map_err(|error| io_error(&path, error))?;
            if kind.is_dir() && depth < FOLDER_DEPTH {
                folders.push((path, depth + 1));
            } else if kind.is_file() && in_a_folder(&path.to_string_lossy()) {
                let member = path.strip_prefix(folder).unwrap_or(&path);
                files.push((member.to_string_lossy().into_owned(), path.clone()));
            }
        }
    }
    files.sort();
    Ok(files)
}

fn is_zip_name(member: &str) -> bool {
    member.to_ascii_lowercase().ends_with(".zip")
}

fn in_a_folder(name: &str) -> bool {
    is_list_name(name) || is_zip_name(name)
}

fn is_list_name(member: &str) -> bool {
    is_dat_name(member) || member.to_ascii_lowercase().ends_with(".xml")
}

/// Reads one list whole, whatever size it says it has.
fn read_list(size: u64, input: io::Result<impl Read>) -> Result<Vec<u8>, String> {
    let too_large = || {
        format!(
            "it is larger than {} MB",
            NO_INTRO_PACK_MAX_DAT_BYTES / (1024 * 1024)
        )
    };
    if size > NO_INTRO_PACK_MAX_DAT_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    input
        .and_then(|input| {
            input
                .take(NO_INTRO_PACK_MAX_DAT_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| format!("it cannot be read: {error}"))?;
    if bytes.len() as u64 > NO_INTRO_PACK_MAX_DAT_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Hands over every .dat and .xml file in `source`, a folder or a ZIP, with
/// its path in there. What a file says about its size is not believed, a path
/// that leads out of a ZIP refuses it all, and nothing is written. One that
/// cannot be read comes with the reason, and the rest follows.
pub(crate) fn each_list(
    source: &Path,
    visit: &mut dyn FnMut(String, Result<Vec<u8>, String>) -> Result<(), NoIntroPackImportError>,
) -> Result<(), NoIntroPackImportError> {
    let mut total = 0_u64;
    let mut take = |member: String, list: Result<Vec<u8>, String>| {
        total = total.saturating_add(list.as_ref().map_or(0, |list| list.len() as u64));
        validate_total_dat_bytes(total)?;
        visit(member, list)
    };
    let metadata = fs::symlink_metadata(source).map_err(|error| io_error(source, error))?;
    if metadata.is_dir() {
        for (member, path) in files_in_folder(source)? {
            let size = fs::symlink_metadata(&path).map_or(0, |file| file.len());
            if is_zip_name(&member) {
                // Redump hands out each list in a ZIP of its own. One that
                // cannot be used is named, and the others follow.
                let mut lists = Vec::new();
                let read = lists_in_zip(&path, size, &mut |inside, list| {
                    lists.push((format!("{member}/{inside}"), list));
                    let held = lists.iter().filter_map(|(_, list)| list.as_ref().ok());
                    validate_total_dat_bytes(held.map(|list| list.len() as u64).sum())
                });
                match read {
                    Ok(()) => {
                        for (member, list) in lists {
                            take(member, list)?;
                        }
                    }
                    Err(why) => take(member, Err(why.to_string()))?,
                }
                continue;
            }
            let file = crate::launch::process_spawn::open_regular_file_nonblocking(&path);
            take(member, read_list(size, file))?;
        }
        return Ok(());
    }
    lists_in_zip(source, metadata.len(), &mut take)
}

type TakeList<'a> =
    &'a mut dyn FnMut(String, Result<Vec<u8>, String>) -> Result<(), NoIntroPackImportError>;

fn lists_in_zip(
    source: &Path,
    size: u64,
    take: TakeList<'_>,
) -> Result<(), NoIntroPackImportError> {
    PackLimits.validate_archive(source, size)?;
    let file = File::open(source).map_err(|error| io_error(source, error))?;
    let mut archive =
        ZipArchive::new(file).map_err(|error| NoIntroPackImportError::InvalidArchive {
            detail: error.to_string(),
        })?;
    if archive.len() > NO_INTRO_PACK_MAX_MEMBERS {
        return Err(NoIntroPackImportError::LimitExceeded {
            detail: format!(
                "archive has {} members; maximum is {NO_INTRO_PACK_MAX_MEMBERS}",
                archive.len()
            ),
        });
    }
    for index in 0..archive.len() {
        let (member, is_dir, size) = {
            let raw = archive.by_index_raw(index).map_err(|error| {
                NoIntroPackImportError::InvalidArchive {
                    detail: error.to_string(),
                }
            })?;
            let member = crate::zip_member_name::owned(raw.name()).map_err(|error| {
                NoIntroPackImportError::InvalidArchive {
                    detail: error.to_string(),
                }
            })?;
            (member, raw.is_dir(), raw.size())
        };
        validate_member_name(&member)?;
        if is_dir || !is_list_name(&member) {
            continue;
        }
        let list = read_list(size, archive.by_index(index).map_err(io::Error::other));
        take(member, list)?;
    }
    Ok(())
}

/// What an unpacked pack is known by: the names and contents of its lists.
fn folder_sha256(folder: &Path) -> Result<String, NoIntroPackImportError> {
    let mut digest = Sha256::new();
    for (member, path) in files_in_folder(folder)? {
        let list = sha256_file(&path).map_err(|error| io_error(&path, error))?;
        digest.update(member.as_bytes());
        digest.update([0]);
        digest.update(list.as_bytes());
        digest.update([0]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn validate_pack(path: &Path) -> Result<String, NoIntroPackImportError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| NoIntroPackImportError::Io {
        path: path.to_path_buf(),
        error,
    })?;
    if metadata.is_dir() {
        return folder_sha256(path);
    }
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(NoIntroPackImportError::InvalidArchive {
            detail: "pack must be a regular, non-symlink file".to_string(),
        });
    }
    PackLimits.validate_archive(path, metadata.len())?;
    sha256_file(path).map_err(|error| NoIntroPackImportError::Io {
        path: path.to_path_buf(),
        error,
    })
}

fn load_sources(
    snapshot: &Path,
    members: &[NoIntroPackStateMember],
) -> Result<Vec<ImportedNoIntroSource>, NoIntroPackImportError> {
    let mut sources = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let path = snapshot.join("dats").join(format!("{index}.dat"));
        let mut source =
            import_no_intro_dat(&path).map_err(|error| NoIntroPackImportError::CorruptDat {
                member: member.member.clone(),
                error,
            })?;
        source.artifact_name = member.member.clone();
        source.artifact_path = path;
        sources.push(source);
    }
    Ok(sources)
}

fn snapshot_is_complete(snapshot: &Path, members: &[NoIntroPackStateMember]) -> bool {
    snapshot.is_dir()
        && members.iter().enumerate().all(|(index, member)| {
            let path = snapshot.join("dats").join(format!("{index}.dat"));
            path.is_file() && sha256_file(&path).is_ok_and(|sha| sha == member.artifact_sha256)
        })
}

fn snapshot_matches_members(snapshot: &Path, members: &[NoIntroPackStateMember]) -> bool {
    snapshot.is_dir()
        && members.iter().enumerate().all(|(index, member)| {
            let path = snapshot.join("dats").join(format!("{index}.dat"));
            path.is_file() && sha256_file(&path).is_ok_and(|sha| sha == member.artifact_sha256)
        })
}

fn snapshot_id(members: &[NoIntroPackStateMember]) -> String {
    let mut hashes: Vec<&str> = members
        .iter()
        .map(|member| member.artifact_sha256.as_str())
        .collect();
    hashes.sort_unstable();
    let mut digest = Sha256::new();
    for hash in hashes {
        digest.update(hash.as_bytes());
        digest.update([0]);
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// Historical snapshots are deliberately retained. A later read-only
// lifecycle classification may identify a safe prune candidate, but this
// import path never deletes content-addressed evidence.
fn prune_old_snapshots(_storage_root: &Path, _current_sha256: &str) {}

fn validate_member_name(member: &str) -> Result<(), NoIntroPackImportError> {
    if member.is_empty() || member.len() > NO_INTRO_PACK_MAX_MEMBER_NAME_BYTES {
        return Err(NoIntroPackImportError::Traversal {
            member: member.to_string(),
        });
    }
    if member.contains('\\') {
        return Err(NoIntroPackImportError::Traversal {
            member: member.to_string(),
        });
    }
    let path = Path::new(member);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(NoIntroPackImportError::Traversal {
            member: member.to_string(),
        });
    }
    Ok(())
}

fn is_dat_name(member: &str) -> bool {
    Path::new(member)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dat"))
}

fn validate_total_dat_bytes(total: u64) -> Result<(), NoIntroPackImportError> {
    if total > NO_INTRO_PACK_MAX_TOTAL_DAT_BYTES {
        return Err(NoIntroPackImportError::LimitExceeded {
            detail: format!("DAT members exceed {NO_INTRO_PACK_MAX_TOTAL_DAT_BYTES} bytes"),
        });
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<(), NoIntroPackImportError> {
    fs::create_dir_all(path).map_err(|error| io_error(path, error))?;
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(NoIntroPackImportError::State(format!(
            "storage path is not a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

/// What the active pack's own record says: its pack and snapshot identity, its
/// catalogues, and when the record was written. Reads the record only.
pub(super) type ActivePackRecord = (
    String,
    String,
    Vec<super::managed_lifecycle::NoIntroPackMemberEvidence>,
    u64,
);

pub(super) fn active_pack_record(
    storage_root: &Path,
) -> Result<Option<ActivePackRecord>, NoIntroPackImportError> {
    let path = storage_root.join("state.json");
    let state = match active_managed_state(storage_root)? {
        Some((state, _)) => state,
        None => match load_state(&path) {
            Ok(state) => state,
            Err(NoIntroPackImportError::Io { error, .. })
                if error.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        },
    };
    let written = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs());
    let members = state
        .accepted_members
        .into_iter()
        .map(
            |member| super::managed_lifecycle::NoIntroPackMemberEvidence {
                source_member_name: member.member,
                system_name: member.system_name,
                variant: member.variant,
                artifact_sha256: member.artifact_sha256,
                upstream_version: member.upstream_version,
            },
        )
        .collect();
    let snapshot = state
        .snapshot_sha256
        .unwrap_or_else(|| state.pack_sha256.clone());
    Ok(Some((state.pack_sha256, snapshot, members, written)))
}

fn load_state(path: &Path) -> Result<NoIntroPackState, NoIntroPackImportError> {
    let text = fs::read_to_string(path).map_err(|error| io_error(path, error))?;
    serde_json::from_str(&text).map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn unique_id() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos())
}

fn io_error(path: &Path, error: io::Error) -> NoIntroPackImportError {
    NoIntroPackImportError::Io {
        path: path.to_path_buf(),
        error,
    }
}

#[cfg(test)]
mod tests;

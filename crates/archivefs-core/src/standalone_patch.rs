//! Bounded, read-only inspection of standalone ROM patch files.
//!
//! This module deliberately stops at an immutable derived-output plan.  It
//! never invokes a patcher, writes the base game, or creates the derivative.
//! Format parsers validate framing and declared sizes without allocating from
//! untrusted output-size fields.

mod representation;
pub use representation::{PatchRepresentationPreflight, preflight_patch_representation};

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dat::archive::external_process::{ProcessError, ProcessLimits, run_supervised};
use crate::patch_output_recovery::{
    PatchOutputIntent, PatchOutputRecoveryError, PreparedPatchOutput, publish_durable_patch_output,
};

pub const MAX_PATCH_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_METADATA_BYTES: usize = 1024 * 1024;
pub const MAX_RECORDS: usize = 1_000_000;
pub const MAX_DECLARED_OUTPUT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Applying is deliberately more conservative than inspection: the first
/// implementation keeps the selected base and staged result bounded in RAM.
pub const MAX_APPLY_BYTES: u64 = 512 * 1024 * 1024;
/// Ceiling for a caller that chooses its own apply limit: one track file of
/// a CD image. The appliers hold the whole base and the whole result in RAM,
/// so one apply at this limit needs about 1.6 GiB. Everything else keeps
/// [`MAX_APPLY_BYTES`].
pub const MAX_OPTICAL_APPLY_BYTES: u64 = 800 * 1024 * 1024;

fn checked_apply_limit(limit: u64) -> Result<u64, StandalonePatchError> {
    if limit == 0 || limit > MAX_OPTICAL_APPLY_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    Ok(limit)
}

/// Wall-clock ceiling for one supervised `xdelta3` decode. Decoding a patch
/// bounded by [`MAX_APPLY_BYTES`] is a seconds-scale operation; a minute is
/// generous for slow storage while still bounding a hostile or looping
/// input.
const XDELTA_TIMEOUT: Duration = Duration::from_secs(60);
/// Resource ceilings for that child. `xdelta3` streams through its window
/// rather than holding the whole target, so the shared 1 GiB address-space
/// default is ample; the CPU budget matches the wall-clock ceiling so a
/// spinning tool is stopped by whichever limit trips first.
const XDELTA_PROCESS_LIMITS: ProcessLimits = ProcessLimits {
    address_space_bytes: 1024 * 1024 * 1024,
    cpu_seconds: 60,
};
/// `xdelta3` writes the decoded bytes to the staging file, so its stdout is
/// diagnostics only. Retaining 1 MiB is far more than it should ever emit.
const XDELTA_STDOUT_LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandalonePatchFormat {
    Ips,
    Bps,
    Ups,
    XdeltaVcdiff,
    Ppf,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchInspectionState {
    Valid,
    Invalid,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchCompatibility {
    Compatible,
    Incompatible,
    ReviewRequired,
    Unknown,
}

/// A representation change that is safe only when the caller has established
/// the platform rule for it.  This is deliberately explicit in the plan and
/// provenance; headers are never silently removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderAdjustment {
    None,
    Strip512ByteCopierHeader,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StandalonePatchInspection {
    pub path: PathBuf,
    pub format: StandalonePatchFormat,
    pub state: PatchInspectionState,
    pub patch_size: u64,
    pub patch_sha256: String,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_crc32: Option<u32>,
    pub target_crc32: Option<u32>,
    pub patch_crc32: Option<u32>,
    pub metadata: Option<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StandalonePatchMatch {
    pub compatibility: PatchCompatibility,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DerivedPatchPlan {
    pub base_path: PathBuf,
    pub patch_path: PathBuf,
    pub output_path: PathBuf,
    pub patch_format: StandalonePatchFormat,
    pub base_sha256: Option<String>,
    pub patch_sha256: String,
    pub expected_source_size: Option<u64>,
    pub expected_output_size: Option<u64>,
    pub expected_output_crc32: Option<u32>,
    pub header_adjustment: HeaderAdjustment,
    pub overwrite_existing: bool,
    pub confirmation_required: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StandalonePatchApplyPlan {
    pub reviewed: DerivedPatchPlan,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StandalonePatchApplyResult {
    pub output_path: PathBuf,
    pub output_size: u64,
    pub output_sha256: String,
    pub provenance: DerivedPatchProvenance,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DerivedPatchProvenance {
    pub base_path: PathBuf,
    pub base_sha256: String,
    pub patch_path: PathBuf,
    pub patch_sha256: String,
    pub format: StandalonePatchFormat,
    pub output_path: PathBuf,
    pub output_sha256: String,
    pub expected_source_crc32: Option<u32>,
    pub expected_output_crc32: Option<u32>,
    pub header_adjustment: HeaderAdjustment,
    pub applied_at_unix_seconds: u64,
    pub application: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StandalonePatchError {
    Io(String),
    TooLarge,
    Malformed(String),
    Unsupported(String),
    UnsafeOutput(String),
    SourceEqualsOutput,
}

impl std::fmt::Display for StandalonePatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(s) => write!(f, "patch I/O error: {s}"),
            Self::TooLarge => write!(f, "patch exceeds the bounded inspection limit"),
            Self::Malformed(s) => write!(f, "malformed patch: {s}"),
            Self::Unsupported(s) => write!(f, "unsupported patch: {s}"),
            Self::UnsafeOutput(s) => write!(f, "unsafe derived output: {s}"),
            Self::SourceEqualsOutput => write!(f, "derived output must differ from the base"),
        }
    }
}
impl std::error::Error for StandalonePatchError {}

pub fn inspect_standalone_patch(
    path: impl AsRef<Path>,
) -> Result<StandalonePatchInspection, StandalonePatchError> {
    inspect_standalone_patch_bytes(path).map(|(inspection, _bytes)| inspection)
}

/// [`inspect_standalone_patch`] plus the exact bytes it inspected, so an
/// applier decodes the bytes whose hash it reviewed rather than a second
/// read of the same path (Night Watch S08-02). The size is checked from
/// the file's own metadata before anything is read into memory.
pub fn inspect_standalone_patch_bytes(
    path: impl AsRef<Path>,
) -> Result<(StandalonePatchInspection, Vec<u8>), StandalonePatchError> {
    let path = path.as_ref().to_path_buf();
    // `metadata` follows a symlink exactly as `fs::read` below does, so the
    // size checked is the size of what would be read.
    let metadata = fs::metadata(&path).map_err(|e| StandalonePatchError::Io(e.to_string()))?;
    if metadata.len() > MAX_PATCH_BYTES as u64 {
        return Err(StandalonePatchError::TooLarge);
    }
    let bytes = fs::read(&path).map_err(|e| StandalonePatchError::Io(e.to_string()))?;
    if bytes.len() > MAX_PATCH_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    let sha = hex_digest(&bytes);
    let (format, state, fields) = parse(&bytes);
    let inspection = StandalonePatchInspection {
        path,
        format,
        state,
        patch_size: bytes.len() as u64,
        patch_sha256: sha,
        source_size: fields.source_size,
        target_size: fields.target_size,
        source_crc32: fields.source_crc32,
        target_crc32: fields.target_crc32,
        patch_crc32: fields.patch_crc32,
        metadata: fields.metadata,
        warnings: fields.warnings,
        error: fields.error,
    };
    Ok((inspection, bytes))
}

/// Match only evidence that can identify the exact source.  `title_or_region`
/// is intentionally not enough for a confident update/apply decision.
pub fn match_patch_source(
    inspection: &StandalonePatchInspection,
    base_bytes: Option<&[u8]>,
    title_or_region: bool,
) -> StandalonePatchMatch {
    match_patch_source_with_header(inspection, base_bytes, title_or_region, false).0
}

/// Match a patch while optionally considering the one supported copier-header
/// rule.  The caller must prove that the platform permits this rule; this
/// function never infers that from a filename or title.
pub fn match_patch_source_with_header(
    inspection: &StandalonePatchInspection,
    base_bytes: Option<&[u8]>,
    title_or_region: bool,
    allow_512_byte_copier_header: bool,
) -> (StandalonePatchMatch, HeaderAdjustment) {
    if !matches!(inspection.state, PatchInspectionState::Valid) {
        return (
            StandalonePatchMatch {
                compatibility: PatchCompatibility::Unknown,
                reason: "patch is not structurally valid".into(),
            },
            HeaderAdjustment::None,
        );
    }
    if let Some(bytes) = base_bytes {
        if inspection
            .source_size
            .is_some_and(|size| size != bytes.len() as u64)
        {
            if allow_512_byte_copier_header
                && bytes.len() >= 512
                && inspection.source_size == Some((bytes.len() - 512) as u64)
            {
                let normalized = &bytes[512..];
                if inspection
                    .source_crc32
                    .is_some_and(|expected| crc32(normalized) == expected)
                {
                    return (StandalonePatchMatch {
                        compatibility: PatchCompatibility::Compatible,
                        reason: "patch expects a headerless source; the selected ROM has a 512-byte copier header".into(),
                    }, HeaderAdjustment::Strip512ByteCopierHeader);
                }
            }
            return (
                StandalonePatchMatch {
                    compatibility: PatchCompatibility::Incompatible,
                    reason: "base size differs from patch source size".into(),
                },
                HeaderAdjustment::None,
            );
        }
        if let Some(expected) = inspection.source_crc32 {
            if crc32(bytes) != expected {
                return (
                    StandalonePatchMatch {
                        compatibility: PatchCompatibility::Incompatible,
                        reason: "base CRC32 differs from patch source checksum".into(),
                    },
                    HeaderAdjustment::None,
                );
            }
            return (
                StandalonePatchMatch {
                    compatibility: PatchCompatibility::Compatible,
                    reason: "base size and embedded source checksum match".into(),
                },
                HeaderAdjustment::None,
            );
        }
    }
    if inspection.source_size.is_none() && inspection.source_crc32.is_none() {
        return (
            StandalonePatchMatch {
                compatibility: if title_or_region {
                    PatchCompatibility::ReviewRequired
                } else {
                    PatchCompatibility::Unknown
                },
                reason: "format does not contain source identity".into(),
            },
            HeaderAdjustment::None,
        );
    }
    (
        StandalonePatchMatch {
            compatibility: PatchCompatibility::ReviewRequired,
            reason: "source checksum must be compared with the selected base bytes".into(),
        },
        HeaderAdjustment::None,
    )
}

pub fn build_derived_patch_plan(
    inspection: &StandalonePatchInspection,
    base_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    approved_output_root: impl AsRef<Path>,
    base_sha256: Option<String>,
) -> Result<DerivedPatchPlan, StandalonePatchError> {
    if !matches!(inspection.state, PatchInspectionState::Valid) {
        return Err(StandalonePatchError::Malformed(
            "cannot plan an invalid patch".into(),
        ));
    }
    let base = base_path.as_ref().to_path_buf();
    let output = output_path.as_ref().to_path_buf();
    if base == output {
        return Err(StandalonePatchError::SourceEqualsOutput);
    }
    let root = approved_output_root.as_ref();
    if !is_safe_child(root, &output) {
        return Err(StandalonePatchError::UnsafeOutput(
            "output is outside the approved derivative root or uses a symlink component".into(),
        ));
    }
    if output.exists() {
        return Err(StandalonePatchError::UnsafeOutput(
            "destination already exists; overwrite is disabled".into(),
        ));
    }
    Ok(DerivedPatchPlan {
        base_path: base,
        patch_path: inspection.path.clone(),
        output_path: output,
        patch_format: inspection.format,
        base_sha256,
        patch_sha256: inspection.patch_sha256.clone(),
        expected_source_size: inspection.source_size,
        expected_output_size: inspection.target_size,
        expected_output_crc32: inspection.target_crc32,
        header_adjustment: HeaderAdjustment::None,
        overwrite_existing: false,
        confirmation_required: true,
        warnings: inspection.warnings.clone(),
    })
}

pub fn build_standalone_patch_apply_plan(
    inspection: &StandalonePatchInspection,
    base_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    approved_output_root: impl AsRef<Path>,
) -> Result<StandalonePatchApplyPlan, StandalonePatchError> {
    build_standalone_patch_apply_plan_with_header(
        inspection,
        base_path,
        output_path,
        approved_output_root,
        HeaderAdjustment::None,
    )
}

pub fn build_standalone_patch_apply_plan_with_header(
    inspection: &StandalonePatchInspection,
    base_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    approved_output_root: impl AsRef<Path>,
    header_adjustment: HeaderAdjustment,
) -> Result<StandalonePatchApplyPlan, StandalonePatchError> {
    build_standalone_patch_apply_plan_within(
        inspection,
        base_path,
        output_path,
        approved_output_root,
        header_adjustment,
        MAX_APPLY_BYTES,
    )
}

/// The same review with a caller-chosen base size limit, at most
/// [`MAX_OPTICAL_APPLY_BYTES`]. Pass the same limit to
/// [`prepare_standalone_patch_output_within`].
pub fn build_standalone_patch_apply_plan_within(
    inspection: &StandalonePatchInspection,
    base_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    approved_output_root: impl AsRef<Path>,
    header_adjustment: HeaderAdjustment,
    limit: u64,
) -> Result<StandalonePatchApplyPlan, StandalonePatchError> {
    let limit = checked_apply_limit(limit)?;
    if !matches!(
        inspection.format,
        StandalonePatchFormat::Ips
            | StandalonePatchFormat::Bps
            | StandalonePatchFormat::Ups
            | StandalonePatchFormat::XdeltaVcdiff
            | StandalonePatchFormat::Ppf
    ) {
        return Err(StandalonePatchError::Unsupported(
            "only IPS, BPS, and UPS application is enabled".into(),
        ));
    }
    let base = fs::read(base_path.as_ref()).map_err(|e| StandalonePatchError::Io(e.to_string()))?;
    if base.len() as u64 > limit {
        return Err(StandalonePatchError::TooLarge);
    }
    let base_sha256 = hex_digest(&base);
    let patch_input = match header_adjustment {
        HeaderAdjustment::None => base.as_slice(),
        HeaderAdjustment::Strip512ByteCopierHeader => base.get(512..).ok_or_else(|| {
            StandalonePatchError::UnsafeOutput(
                "selected ROM has no complete 512-byte header".into(),
            )
        })?,
    };
    if inspection.source_size.is_some() && inspection.source_size != Some(patch_input.len() as u64)
        || inspection
            .source_crc32
            .is_some_and(|expected| crc32(patch_input) != expected)
    {
        return Err(StandalonePatchError::Malformed(
            "selected base does not match the reviewed patch source".into(),
        ));
    }
    if inspection.format == StandalonePatchFormat::Ppf {
        // PPF3 names no source size or checksum, so its validation block and
        // record bounds are checked against the base here, before any output.
        let (current, patch) = inspect_standalone_patch_bytes(&inspection.path)?;
        if current.patch_sha256 != inspection.patch_sha256 {
            return Err(StandalonePatchError::Malformed(
                "patch changed since inspection".into(),
            ));
        }
        walk_ppf3(patch_input, &patch, |_, _| {})?;
    }
    let mut plan = build_derived_patch_plan(
        inspection,
        base_path,
        output_path,
        approved_output_root,
        Some(base_sha256),
    )?;
    plan.header_adjustment = header_adjustment;
    Ok(StandalonePatchApplyPlan { reviewed: plan })
}

pub fn apply_standalone_patch(
    plan: &StandalonePatchApplyPlan,
) -> Result<StandalonePatchApplyResult, StandalonePatchError> {
    let base =
        fs::read(&plan.reviewed.base_path).map_err(|e| StandalonePatchError::Io(e.to_string()))?;
    if base.len() as u64 > MAX_APPLY_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    let base_hash = hex_digest(&base);
    if plan.reviewed.base_sha256.as_deref() != Some(base_hash.as_str()) {
        return Err(StandalonePatchError::Malformed(
            "base changed since review".into(),
        ));
    }
    let (inspection, patch) = inspect_standalone_patch_bytes(&plan.reviewed.patch_path)?;
    if inspection.patch_sha256 != plan.reviewed.patch_sha256 {
        return Err(StandalonePatchError::Malformed(
            "patch changed since review".into(),
        ));
    }
    let patch_input = match plan.reviewed.header_adjustment {
        HeaderAdjustment::None => base.as_slice(),
        HeaderAdjustment::Strip512ByteCopierHeader => base.get(512..).ok_or_else(|| {
            StandalonePatchError::Malformed("selected base has no complete 512-byte header".into())
        })?,
    };
    if inspection
        .source_crc32
        .is_some_and(|expected| crc32(patch_input) != expected)
    {
        return Err(StandalonePatchError::Malformed(
            "base CRC differs from reviewed patch source checksum".into(),
        ));
    }
    let parent = plan
        .reviewed
        .output_path
        .parent()
        .ok_or_else(|| StandalonePatchError::UnsafeOutput("output has no parent".into()))?;
    if !parent.is_dir()
        || fs::symlink_metadata(&plan.reviewed.output_path).is_ok()
        || !is_safe_child(parent, &plan.reviewed.output_path)
    {
        return Err(StandalonePatchError::UnsafeOutput(
            "destination is unavailable or unsafe".into(),
        ));
    }
    let provenance_path = plan.reviewed.output_path.with_file_name(format!(
        "{}.emuwiz-patch.json",
        plan.reviewed
            .output_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("patched-rom")
    ));
    if fs::symlink_metadata(&provenance_path).is_ok() {
        return Err(StandalonePatchError::UnsafeOutput(
            "provenance destination already exists; overwrite is disabled".into(),
        ));
    }
    let mut provenance_result = None;
    let intent = PatchOutputIntent {
        patch_format: inspection.format,
        source_path: plan.reviewed.base_path.clone(),
        source_size: base.len() as u64,
        source_sha256: base_hash,
        patch_path: plan.reviewed.patch_path.clone(),
        patch_size: patch.len() as u64,
        patch_sha256: plan.reviewed.patch_sha256.clone(),
        destination_path: plan.reviewed.output_path.clone(),
        expected_output_size: inspection.target_size,
        provenance_path: provenance_path.clone(),
    };
    let durable = publish_durable_patch_output(
        intent,
        || {
            let (output, application) = match inspection.format {
                StandalonePatchFormat::Ips => (
                    apply_ips(patch_input, &patch)
                        .map_err(|error| PatchOutputRecoveryError::Failed(error.to_string()))?,
                    "EmuWiz IPS applier",
                ),
                StandalonePatchFormat::Bps => (
                    apply_bps(patch_input, &patch)
                        .map_err(|error| PatchOutputRecoveryError::Failed(error.to_string()))?,
                    "EmuWiz BPS applier",
                ),
                StandalonePatchFormat::Ups => (
                    apply_ups(patch_input, &patch)
                        .map_err(|error| PatchOutputRecoveryError::Failed(error.to_string()))?,
                    "EmuWiz UPS applier",
                ),
                StandalonePatchFormat::Ppf => (
                    apply_ppf3(patch_input, &patch)
                        .map_err(|error| PatchOutputRecoveryError::Failed(error.to_string()))?,
                    "EmuWiz PPF3 applier",
                ),
                StandalonePatchFormat::XdeltaVcdiff => (
                    apply_xdelta3(
                        &plan.reviewed.base_path,
                        &plan.reviewed.patch_path,
                        parent,
                        &patch,
                    )
                    .map_err(|error| PatchOutputRecoveryError::Failed(error.to_string()))?,
                    "xdelta3 external applier",
                ),
                _ => {
                    return Err(PatchOutputRecoveryError::Failed(
                        "format is inspection-only".into(),
                    ));
                }
            };
            if output.len() as u64 > MAX_APPLY_BYTES {
                return Err(PatchOutputRecoveryError::Failed(
                    "output exceeds the bounded apply limit".into(),
                ));
            }
            if inspection
                .target_size
                .is_some_and(|size| size != output.len() as u64)
            {
                return Err(PatchOutputRecoveryError::Failed(
                    "output size differs from patch declaration".into(),
                ));
            }
            if inspection
                .target_crc32
                .is_some_and(|crc| crc32(&output) != crc)
            {
                return Err(PatchOutputRecoveryError::Failed(
                    "output CRC mismatch".into(),
                ));
            }
            Ok(PreparedPatchOutput {
                bytes: output,
                application: application.into(),
            })
        },
        |prepared| {
            let output_hash = hex_digest(&prepared.bytes);
            let provenance = DerivedPatchProvenance {
                base_path: plan.reviewed.base_path.clone(),
                base_sha256: current_source_hash(
                    &plan.reviewed.base_path,
                    plan.reviewed.base_sha256.as_deref().ok_or_else(|| {
                        PatchOutputRecoveryError::Failed("review plan has no source hash".into())
                    })?,
                )?,
                patch_path: plan.reviewed.patch_path.clone(),
                patch_sha256: plan.reviewed.patch_sha256.clone(),
                format: inspection.format,
                output_path: plan.reviewed.output_path.clone(),
                output_sha256: output_hash.clone(),
                expected_source_crc32: inspection.source_crc32,
                expected_output_crc32: inspection.target_crc32,
                header_adjustment: plan.reviewed.header_adjustment,
                applied_at_unix_seconds: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs()),
                application: prepared.application.clone(),
            };
            let provenance_json = serde_json::to_vec_pretty(&provenance)
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            let destination_identity =
                hex_digest(plan.reviewed.output_path.to_string_lossy().as_bytes());
            let provenance_stage = provenance_path.with_file_name(format!(
                ".emuwiz-patch-provenance-{}-{}-{}",
                std::process::id(),
                &destination_identity[..16],
                &output_hash[..16]
            ));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&provenance_stage)
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            use std::io::Write;
            file.write_all(&provenance_json)
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            file.sync_all()
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            fs::hard_link(&provenance_stage, &provenance_path)
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            fs::remove_file(&provenance_stage)
                .map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
            provenance_result = Some(provenance);
            Ok(())
        },
    )
    .map_err(map_patch_recovery_error)?;
    Ok(StandalonePatchApplyResult {
        output_path: plan.reviewed.output_path.clone(),
        output_size: durable.output_size,
        output_sha256: durable.output_sha256,
        provenance: provenance_result.ok_or_else(|| {
            StandalonePatchError::Io("durable provenance was not retained".into())
        })?,
    })
}

/// Prepare a bounded patched output without publishing it anywhere.
///
/// HackHash's transactional applier uses this byte-producing primitive and
/// hands the result to the shared transaction executor.  Keeping preparation
/// separate from publication ensures the standalone output publisher cannot
/// accidentally become a second writer for a HackHash apply.
pub fn prepare_standalone_patch_output(
    plan: &StandalonePatchApplyPlan,
) -> Result<PreparedPatchOutput, StandalonePatchError> {
    prepare_standalone_patch_output_within(plan, MAX_APPLY_BYTES)
}

/// The same verified apply with a caller-chosen limit for the base and the
/// result, at most [`MAX_OPTICAL_APPLY_BYTES`]. xdelta keeps its own bound.
pub fn prepare_standalone_patch_output_within(
    plan: &StandalonePatchApplyPlan,
    limit: u64,
) -> Result<PreparedPatchOutput, StandalonePatchError> {
    let limit = checked_apply_limit(limit)?;
    let base =
        fs::read(&plan.reviewed.base_path).map_err(|e| StandalonePatchError::Io(e.to_string()))?;
    if base.len() as u64 > limit {
        return Err(StandalonePatchError::TooLarge);
    }
    let base_hash = hex_digest(&base);
    if plan.reviewed.base_sha256.as_deref() != Some(base_hash.as_str()) {
        return Err(StandalonePatchError::Malformed(
            "base changed since review".into(),
        ));
    }
    let (inspection, patch) = inspect_standalone_patch_bytes(&plan.reviewed.patch_path)?;
    if inspection.patch_sha256 != plan.reviewed.patch_sha256 {
        return Err(StandalonePatchError::Malformed(
            "patch changed since review".into(),
        ));
    }
    let patch_input = match plan.reviewed.header_adjustment {
        HeaderAdjustment::None => base.as_slice(),
        HeaderAdjustment::Strip512ByteCopierHeader => base.get(512..).ok_or_else(|| {
            StandalonePatchError::Malformed("selected base has no complete 512-byte header".into())
        })?,
    };
    if inspection
        .source_crc32
        .is_some_and(|expected| crc32(patch_input) != expected)
    {
        return Err(StandalonePatchError::Malformed(
            "base CRC differs from reviewed patch source checksum".into(),
        ));
    }
    let (output, application) = match inspection.format {
        StandalonePatchFormat::Ips => (
            apply_ips_within(patch_input, &patch, limit)?,
            "EmuWiz IPS applier",
        ),
        StandalonePatchFormat::Bps => (
            apply_bps_within(patch_input, &patch, limit)?,
            "EmuWiz BPS applier",
        ),
        StandalonePatchFormat::Ups => (
            apply_ups_within(patch_input, &patch, limit)?,
            "EmuWiz UPS applier",
        ),
        StandalonePatchFormat::Ppf => (apply_ppf3(patch_input, &patch)?, "EmuWiz PPF3 applier"),
        StandalonePatchFormat::XdeltaVcdiff => (
            apply_xdelta3(
                &plan.reviewed.base_path,
                &plan.reviewed.patch_path,
                plan.reviewed.base_path.parent().ok_or_else(|| {
                    StandalonePatchError::UnsafeOutput("base has no parent".into())
                })?,
                &patch,
            )?,
            "xdelta3 external applier",
        ),
        StandalonePatchFormat::Unknown => {
            return Err(StandalonePatchError::Unsupported(
                "format is inspection-only".into(),
            ));
        }
    };
    if output.len() as u64 > limit {
        return Err(StandalonePatchError::TooLarge);
    }
    if inspection
        .target_size
        .is_some_and(|size| size != output.len() as u64)
    {
        return Err(StandalonePatchError::Malformed(
            "output size differs from patch declaration".into(),
        ));
    }
    if inspection
        .target_crc32
        .is_some_and(|crc| crc32(&output) != crc)
    {
        return Err(StandalonePatchError::Malformed(
            "output CRC mismatch".into(),
        ));
    }
    Ok(PreparedPatchOutput {
        bytes: output,
        application: application.into(),
    })
}

fn current_source_hash(path: &Path, expected: &str) -> Result<String, PatchOutputRecoveryError> {
    let bytes = fs::read(path).map_err(|error| PatchOutputRecoveryError::Io(error.to_string()))?;
    let hash = hex_digest(&bytes);
    if hash != expected {
        return Err(PatchOutputRecoveryError::PreconditionsChanged(
            "source changed before provenance publication".into(),
        ));
    }
    Ok(hash)
}

fn map_patch_recovery_error(error: PatchOutputRecoveryError) -> StandalonePatchError {
    match error {
        PatchOutputRecoveryError::Interrupted(value) => StandalonePatchError::Io(format!(
            "patch output interrupted; recovery journal retained ({value})"
        )),
        PatchOutputRecoveryError::Io(value) => StandalonePatchError::Io(value),
        PatchOutputRecoveryError::InvalidJournal(value) => StandalonePatchError::Io(value),
        PatchOutputRecoveryError::UnknownSchema(value) => {
            StandalonePatchError::Io(format!("unsupported patch-output journal schema: {value}"))
        }
        PatchOutputRecoveryError::PreconditionsChanged(value)
        | PatchOutputRecoveryError::Unsafe(value)
        | PatchOutputRecoveryError::Failed(value) => StandalonePatchError::UnsafeOutput(value),
    }
}

pub(crate) fn apply_ips(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, StandalonePatchError> {
    apply_ips_within(base, patch, MAX_APPLY_BYTES)
}

fn apply_ips_within(
    base: &[u8],
    patch: &[u8],
    limit: u64,
) -> Result<Vec<u8>, StandalonePatchError> {
    if base.len() as u64 > limit || patch.len() > MAX_PATCH_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    // Validate before copying the ROM or applying writes, including calls
    // that did not arrive through the public inspection/plan workflow.
    let (state, fields) = parse_ips(patch);
    if state != PatchInspectionState::Valid {
        return Err(StandalonePatchError::Malformed(
            fields.error.unwrap_or_else(|| "invalid IPS patch".into()),
        ));
    }
    let mut out = base.to_vec();
    let mut p = 5;
    while p < patch.len() {
        if patch[p..].starts_with(b"EOF") {
            p += 3;
            if patch.len() - p == 3 {
                let n = ((patch[p] as usize) << 16)
                    | ((patch[p + 1] as usize) << 8)
                    | patch[p + 2] as usize;
                if n as u64 > limit {
                    return Err(StandalonePatchError::TooLarge);
                };
                out.resize(n, 0)
            } else if p != patch.len() {
                return Err(StandalonePatchError::Malformed("IPS trailing bytes".into()));
            }
            return Ok(out);
        }
        if patch.len() - p < 5 {
            return Err(StandalonePatchError::Malformed(
                "IPS truncated record".into(),
            ));
        }
        let at =
            ((patch[p] as usize) << 16) | ((patch[p + 1] as usize) << 8) | patch[p + 2] as usize;
        let size = u16::from_be_bytes([patch[p + 3], patch[p + 4]]) as usize;
        p += 5;
        let _n = if size == 0 {
            if patch.len() - p < 3 {
                return Err(StandalonePatchError::Malformed("IPS truncated RLE".into()));
            }
            let n = u16::from_be_bytes([patch[p], patch[p + 1]]) as usize;
            p += 2;
            if n == 0 {
                return Err(StandalonePatchError::Malformed("IPS zero RLE".into()));
            }
            let value = patch[p];
            p += 1;
            if at.checked_add(n).is_none() {
                return Err(StandalonePatchError::Malformed(
                    "IPS offset overflow".into(),
                ));
            }
            let end = at + n;
            if end as u64 > limit {
                return Err(StandalonePatchError::TooLarge);
            };
            if end > out.len() {
                out.resize(end, 0);
            }
            for x in &mut out[at..end] {
                *x = value
            }
            continue;
        } else {
            if patch.len() - p < size {
                return Err(StandalonePatchError::Malformed("IPS truncated data".into()));
            }
            if at.checked_add(size).is_none() {
                return Err(StandalonePatchError::Malformed(
                    "IPS offset overflow".into(),
                ));
            }
            let end = at + size;
            if end as u64 > limit {
                return Err(StandalonePatchError::TooLarge);
            };
            if end > out.len() {
                out.resize(end, 0);
            }
            out[at..end].copy_from_slice(&patch[p..p + size]);
            p += size;
            continue;
        };
    }
    Err(StandalonePatchError::Malformed("IPS missing EOF".into()))
}

fn apply_ppf3(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, StandalonePatchError> {
    // Validate every record before allocating the output.
    walk_ppf3(base, patch, |_, _| {})?;
    let mut output = base.to_vec();
    walk_ppf3(base, patch, |destination, bytes| {
        output[destination..destination + bytes.len()].copy_from_slice(bytes);
    })?;
    Ok(output)
}

/// Checks the validation block and every record against `base`, handing each
/// in-bounds record to `write`. Used for review (no output) and for apply.
fn walk_ppf3(
    base: &[u8],
    patch: &[u8],
    mut write: impl FnMut(usize, &[u8]),
) -> Result<(), StandalonePatchError> {
    let header = parse_ppf3_header(patch).map_err(StandalonePatchError::Malformed)?;
    if let Some((image_offset, block)) = header.block_check {
        // The patch carries 1024 bytes of the image it was made for.
        let found = base.get(image_offset..image_offset + PPF3_BLOCK_BYTES);
        if found != Some(block) {
            return Err(StandalonePatchError::Malformed(
                "PPF3 validation block does not match the selected base; the patch was made for a different image".into(),
            ));
        }
    }
    let image_size = base.len() as u64;
    let mut cursor = header.records_start;
    let patch = &patch[..header.records_end];
    let mut records = 0usize;
    while cursor < patch.len() {
        records += 1;
        if records > MAX_RECORDS {
            return Err(StandalonePatchError::Malformed(
                "too many PPF3 records".into(),
            ));
        }
        let offset = u64::from_le_bytes(
            patch
                .get(cursor..cursor + 8)
                .ok_or_else(|| StandalonePatchError::Malformed("truncated PPF3 offset".into()))?
                .try_into()
                .unwrap(),
        );
        let length = *patch
            .get(cursor + 8)
            .ok_or_else(|| StandalonePatchError::Malformed("truncated PPF3 record".into()))?
            as usize;
        cursor += 9;
        let end = cursor
            .checked_add(length)
            .ok_or_else(|| StandalonePatchError::Malformed("PPF3 record length overflow".into()))?;
        let destination_end = offset
            .checked_add(length as u64)
            .ok_or_else(|| StandalonePatchError::Malformed("PPF3 offset overflow".into()))?;
        if destination_end > image_size || end > patch.len() {
            return Err(StandalonePatchError::Malformed(
                "PPF3 record lies outside the source image or patch".into(),
            ));
        }
        let destination = usize::try_from(offset)
            .map_err(|_| StandalonePatchError::Malformed("PPF3 offset is too large".into()))?;
        write(destination, &patch[cursor..end]);
        cursor = end;
        if header.undo {
            cursor = cursor.checked_add(length).ok_or_else(|| {
                StandalonePatchError::Malformed("PPF3 undo length overflow".into())
            })?;
            if cursor > patch.len() {
                return Err(StandalonePatchError::Malformed(
                    "truncated PPF3 undo data".into(),
                ));
            }
        }
    }
    Ok(())
}

const PPF3_HEADER_BYTES: usize = 60;
const PPF3_BLOCK_BYTES: usize = 1024;
const PPF3_DIZ_BEGIN: &[u8] = b"@BEGIN_FILE_ID.DIZ";
const PPF3_DIZ_END: &[u8] = b"@END_FILE_ID.DIZ";
const PPF3_DIZ_MAX_BYTES: usize = 3072;

/// The PPF 3.0 header as its own file-structure document lays it out: magic
/// 0..5, encoding method 5 (2 = PPF3), description 6..56, image type 56,
/// block check 57, undo 58, unused 59, then the optional 1024-byte validation
/// block and the records. There is no image-size field.
struct Ppf3Header<'a> {
    records_start: usize,
    /// Records stop here; an optional FILE_ID.DIZ note follows them.
    records_end: usize,
    undo: bool,
    /// Where in the image the validation block was taken from, and the block.
    block_check: Option<(usize, &'a [u8])>,
}

fn parse_ppf3_header(patch: &[u8]) -> Result<Ppf3Header<'_>, String> {
    if patch.len() < PPF3_HEADER_BYTES || &patch[..5] != b"PPF30" {
        return Err("PPF3 header is truncated or unsupported".into());
    }
    if patch[5] != 2 {
        return Err("PPF3 header names a different encoding method".into());
    }
    let (image_type, block_check, undo) = (patch[56], patch[57], patch[58]);
    if image_type > 1 || block_check > 1 || undo > 1 {
        return Err("PPF3 header flags are not ones this parser knows".into());
    }
    let records_start = PPF3_HEADER_BYTES
        + if block_check == 1 {
            PPF3_BLOCK_BYTES
        } else {
            0
        };
    if records_start > patch.len() {
        return Err("PPF3 block-check data is truncated".into());
    }
    let block_check = (block_check == 1).then(|| {
        // BIN images are checked at 0x9320, PrimoDVD GI images at 0x80A0.
        let image_offset = if image_type == 1 { 0x80A0 } else { 0x9320 };
        (image_offset, &patch[PPF3_HEADER_BYTES..records_start])
    });
    let records_end = ppf3_records_end(patch, records_start)?;
    Ok(Ppf3Header {
        records_start,
        records_end,
        undo: undo == 1,
        block_check,
    })
}

/// A FILE_ID.DIZ note may follow the records: begin marker, at most 3072
/// bytes of text, end marker, then the text length as a little-endian u16.
/// A patch that ends with the end marker must carry the whole note exactly.
fn ppf3_records_end(patch: &[u8], records_start: usize) -> Result<usize, String> {
    let Some(before_length) = patch.len().checked_sub(2) else {
        return Ok(patch.len());
    };
    if !patch[..before_length].ends_with(PPF3_DIZ_END) {
        return Ok(patch.len());
    }
    let text = u16::from_le_bytes([patch[before_length], patch[before_length + 1]]) as usize;
    let begin = before_length
        .checked_sub(PPF3_DIZ_END.len() + text + PPF3_DIZ_BEGIN.len())
        .filter(|begin| *begin >= records_start && text <= PPF3_DIZ_MAX_BYTES)
        .ok_or_else(|| "PPF3 FILE_ID.DIZ note is malformed".to_string())?;
    if &patch[begin..begin + PPF3_DIZ_BEGIN.len()] != PPF3_DIZ_BEGIN {
        return Err("PPF3 FILE_ID.DIZ note is malformed".into());
    }
    Ok(begin)
}

fn apply_xdelta3(
    base_path: &Path,
    patch_path: &Path,
    parent: &Path,
    patch: &[u8],
) -> Result<Vec<u8>, StandalonePatchError> {
    let tool = find_xdelta3().ok_or_else(|| {
        StandalonePatchError::Unsupported(
            "xdelta/VCDIFF application requires a safe xdelta3 executable".into(),
        )
    })?;
    let stage = parent.join(format!(
        ".emuwiz-xdelta-stage-{}-{}",
        std::process::id(),
        patch.len()
    ));
    if stage.exists() || !is_safe_child(parent, &stage) {
        return Err(StandalonePatchError::UnsafeOutput(
            "xdelta staging path is unavailable or unsafe".into(),
        ));
    }
    run_xdelta3_decode(&tool, base_path, patch_path, &stage)?;
    let output = read_xdelta3_stage(&stage);
    let _ = fs::remove_file(&stage);
    output
}

/// Reads the decoded stage only when it is a plain file within
/// [`MAX_APPLY_BYTES`]; the size comes from the stage's own metadata, so an
/// over-long decode is refused before any of it is loaded into memory.
fn read_xdelta3_stage(stage: &Path) -> Result<Vec<u8>, StandalonePatchError> {
    let metadata =
        fs::symlink_metadata(stage).map_err(|error| StandalonePatchError::Io(error.to_string()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(StandalonePatchError::UnsafeOutput(
            "xdelta produced an unsafe staging object".into(),
        ));
    }
    if metadata.len() > MAX_APPLY_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    let output = fs::read(stage).map_err(|error| StandalonePatchError::Io(error.to_string()))?;
    if output.len() as u64 > MAX_APPLY_BYTES {
        return Err(StandalonePatchError::TooLarge);
    }
    Ok(output)
}

/// One supervised `xdelta3 -d -s <base> <patch> <output>` run; structured argv,
/// no shell. `output` must not exist (xdelta3 refuses to overwrite) and is
/// removed again if the run fails. Shared by the standalone and DCP appliers.
pub(crate) fn run_xdelta3_decode(
    tool: &Path,
    base_path: &Path,
    patch_path: &Path,
    stage: &Path,
) -> Result<(), StandalonePatchError> {
    let mut command = Command::new(tool);
    command
        .arg("-d")
        .arg("-s")
        .arg(base_path)
        .arg(patch_path)
        .arg(stage);
    // xdelta3 writes the decoded result to the staging path, so its stdout
    // carries only incidental diagnostics; anything beyond the cap is a
    // misbehaving tool rather than data we need.
    // The child may not write a file larger than the bounded apply limit:
    // `RLIMIT_FSIZE` stops a decode that would amplify a small patch into
    // an unbounded output at the kernel, before it fills the disk
    // (Night Watch S08-03). The stage is also size-checked before it is
    // read back.
    let outcome = run_supervised(
        command,
        XDELTA_PROCESS_LIMITS,
        XDELTA_TIMEOUT,
        XDELTA_STDOUT_LIMIT,
        |_chunk| Ok(()),
        Some(Box::new(|| {
            let limit = libc::rlimit {
                rlim_cur: MAX_APPLY_BYTES,
                rlim_max: MAX_APPLY_BYTES,
            };
            // SAFETY: runs in the forked child before exec; `limit` is an
            // initialised stack value and `setrlimit` is async-signal-safe.
            if unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &limit) } == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })),
    );
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = fs::remove_file(stage);
            return Err(xdelta_process_error(error));
        }
    };
    if !outcome.status.success() {
        let _ = fs::remove_file(stage);
        return Err(StandalonePatchError::Malformed(format!(
            "xdelta3 exited with {}",
            outcome
                .status
                .code()
                .map_or_else(|| "no exit code".into(), |code| code.to_string())
        )));
    }
    Ok(())
}

/// The `xdelta3` this process would use, if a safe one is on `PATH`.
pub(crate) fn locate_xdelta3() -> Option<PathBuf> {
    find_xdelta3()
}

/// Best-effort tool identity (`xdelta3 -V` banner's first line), supervised.
pub(crate) fn xdelta3_version(tool: &Path) -> Option<String> {
    let mut command = Command::new(tool);
    command.arg("-V");
    let outcome = run_supervised(
        command,
        XDELTA_PROCESS_LIMITS,
        Duration::from_secs(10),
        XDELTA_STDOUT_LIMIT,
        |_chunk| Ok(()),
        None,
    )
    .ok()?;
    String::from_utf8_lossy(&outcome.stderr)
        .lines()
        .next()
        .map(|line| line.trim().chars().take(200).collect())
        .filter(|line: &String| !line.is_empty())
}

/// Maps a supervised-run failure onto this module's own error vocabulary.
/// Process internals never reach the caller: each arm keeps only a short,
/// user-facing reason.
fn xdelta_process_error(error: ProcessError) -> StandalonePatchError {
    match error {
        ProcessError::Timeout => StandalonePatchError::Unsupported(format!(
            "xdelta3 exceeded its {}-second time limit",
            XDELTA_TIMEOUT.as_secs()
        )),
        ProcessError::OutputLimitExceeded { limit } => StandalonePatchError::Malformed(format!(
            "xdelta3 emitted more than {limit} bytes of diagnostics"
        )),
        ProcessError::InvalidLimits => {
            StandalonePatchError::Unsupported("xdelta3 resource limits are invalid".into())
        }
        ProcessError::Io { detail } | ProcessError::Sink { detail } => {
            StandalonePatchError::Io(detail)
        }
        ProcessError::Cancelled => StandalonePatchError::Unsupported("xdelta3 was stopped".into()),
        ProcessError::CleanupFailure { detail } => {
            StandalonePatchError::UnsafeOutput(format!("xdelta3 cleanup failed: {detail}"))
        }
    }
}

fn find_xdelta3() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .take(128)
        .map(|dir| dir.join("xdelta3"))
        .find(|candidate| {
            fs::symlink_metadata(candidate).is_ok_and(|metadata| {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return false;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode() & 0o111 != 0
                }
                #[cfg(not(unix))]
                {
                    true
                }
            })
        })
}

pub(crate) fn apply_bps(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, StandalonePatchError> {
    apply_bps_within(base, patch, MAX_APPLY_BYTES)
}

fn apply_bps_within(
    base: &[u8],
    patch: &[u8],
    limit: u64,
) -> Result<Vec<u8>, StandalonePatchError> {
    if patch.len() < 16 {
        return Err(StandalonePatchError::Malformed("BPS truncated".into()));
    }
    let end = patch.len() - 12;
    let mut p = 4;
    let source = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
    let target = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
    let meta = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
    let Some(remaining) = end.checked_sub(p) else {
        return Err(StandalonePatchError::Malformed("BPS truncated".into()));
    };
    if source != base.len() as u64 || target > limit || meta > remaining as u64 {
        return Err(StandalonePatchError::Malformed("BPS size mismatch".into()));
    }
    // The patch's own checksum is checked before a single action is
    // decoded, so a corrupt or hostile body is never interpreted.
    if crc32(&patch[..end + 8]) != u32::from_le_bytes(patch[end + 8..].try_into().unwrap()) {
        return Err(StandalonePatchError::Malformed(
            "BPS patch CRC mismatch".into(),
        ));
    }
    p += meta as usize;
    let mut out = Vec::with_capacity(target as usize);
    let mut sr = 0i64;
    let mut tr = 0i64;
    while p < end {
        let a = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
        let n = (a >> 2)
            .checked_add(1)
            .ok_or_else(|| StandalonePatchError::Malformed("BPS length overflow".into()))?;
        // Every action is bounded by the declared target before it runs,
        // exactly as `parse_bps` bounds it: a TargetCopy declaring a
        // length of 2^40 is refused here, never pushed byte by byte until
        // memory runs out (Night Watch S08-02).
        if n > target - out.len() as u64 {
            return Err(StandalonePatchError::Malformed(
                "BPS output exceeds target".into(),
            ));
        }
        let n = n as usize;
        match a & 3 {
            0 => {
                if out.len().checked_add(n).is_none_or(|e| e > base.len()) {
                    return Err(StandalonePatchError::Malformed(
                        "BPS source read out of bounds".into(),
                    ));
                }
                out.extend_from_slice(&base[out.len()..out.len() + n]);
            }
            1 => {
                if p.checked_add(n).is_none_or(|next| next > end) {
                    return Err(StandalonePatchError::Malformed(
                        "BPS target read truncated".into(),
                    ));
                }
                out.extend_from_slice(&patch[p..p + n]);
                p += n;
            }
            2 => {
                let v = read_var(patch, &mut p)
                    .map_err(|e| StandalonePatchError::Malformed(e.into()))?;
                let d = (v >> 1) as i64;
                sr = if v & 1 == 0 {
                    sr.checked_add(d)
                } else {
                    sr.checked_sub(d)
                }
                .ok_or_else(|| {
                    StandalonePatchError::Malformed("BPS source offset overflow".into())
                })?;
                let at = usize::try_from(sr).map_err(|_| {
                    StandalonePatchError::Malformed("BPS source offset negative".into())
                })?;
                if at.checked_add(n).is_none_or(|e| e > base.len()) {
                    return Err(StandalonePatchError::Malformed(
                        "BPS source copy out of bounds".into(),
                    ));
                }
                out.extend_from_slice(&base[at..at + n]);
                // The spec reads `source[sourceRelativeOffset++]` per byte,
                // so the pointer ends `n` further on and the next record's
                // delta is relative to there.
                sr = sr.checked_add(n as i64).ok_or_else(|| {
                    StandalonePatchError::Malformed("BPS source offset overflow".into())
                })?;
            }
            3 => {
                let v = read_var(patch, &mut p)
                    .map_err(|e| StandalonePatchError::Malformed(e.into()))?;
                let d = (v >> 1) as i64;
                tr = if v & 1 == 0 {
                    tr.checked_add(d)
                } else {
                    tr.checked_sub(d)
                }
                .ok_or_else(|| {
                    StandalonePatchError::Malformed("BPS target offset overflow".into())
                })?;
                let at = usize::try_from(tr).map_err(|_| {
                    StandalonePatchError::Malformed("BPS target offset negative".into())
                })?;
                if at >= out.len() {
                    return Err(StandalonePatchError::Malformed(
                        "BPS target copy out of bounds".into(),
                    ));
                }
                for i in 0..n {
                    let x = *out.get(at + i).ok_or_else(|| {
                        StandalonePatchError::Malformed("BPS target copy out of bounds".into())
                    })?;
                    out.push(x)
                }
                // As for SourceCopy: `target[targetRelativeOffset++]`.
                tr = tr.checked_add(n as i64).ok_or_else(|| {
                    StandalonePatchError::Malformed("BPS target offset overflow".into())
                })?;
            }
            _ => unreachable!(),
        }
        if out.len() as u64 > target {
            return Err(StandalonePatchError::Malformed(
                "BPS output exceeds target".into(),
            ));
        }
    }
    if out.len() as u64 != target {
        return Err(StandalonePatchError::Malformed(
            "BPS output size mismatch".into(),
        ));
    }
    Ok(out)
}

fn apply_ups(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, StandalonePatchError> {
    apply_ups_within(base, patch, MAX_APPLY_BYTES)
}

fn apply_ups_within(
    base: &[u8],
    patch: &[u8],
    limit: u64,
) -> Result<Vec<u8>, StandalonePatchError> {
    if patch.len() < 16 {
        return Err(StandalonePatchError::Malformed("UPS truncated".into()));
    }
    let end = patch.len() - 12;
    let mut p = 4;
    let s = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
    let t = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?;
    if s != base.len() as u64 || t > limit {
        return Err(StandalonePatchError::Malformed("UPS size mismatch".into()));
    }
    if crc32(&patch[..end + 8]) != u32::from_le_bytes(patch[end + 8..].try_into().unwrap()) {
        return Err(StandalonePatchError::Malformed(
            "UPS patch CRC mismatch".into(),
        ));
    }
    let mut out = vec![0; t as usize];
    let initial = base.len().min(out.len());
    out[..initial].copy_from_slice(&base[..initial]);
    let mut at = 0usize;
    while p < end {
        let d = read_var(patch, &mut p).map_err(|e| StandalonePatchError::Malformed(e.into()))?
            as usize;
        at = at
            .checked_add(d)
            .ok_or_else(|| StandalonePatchError::Malformed("UPS offset overflow".into()))?;
        loop {
            let x = *patch
                .get(p)
                .ok_or_else(|| StandalonePatchError::Malformed("UPS truncated XOR".into()))?;
            p += 1;
            if x == 0 {
                at = at
                    .checked_add(1)
                    .ok_or_else(|| StandalonePatchError::Malformed("UPS offset overflow".into()))?;
                break;
            }
            if at >= out.len() {
                return Err(StandalonePatchError::Malformed(
                    "UPS offset out of bounds".into(),
                ));
            }
            out[at] ^= x;
            at += 1;
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Fields {
    source_size: Option<u64>,
    target_size: Option<u64>,
    source_crc32: Option<u32>,
    target_crc32: Option<u32>,
    patch_crc32: Option<u32>,
    metadata: Option<String>,
    warnings: Vec<String>,
    error: Option<String>,
}

fn parse(b: &[u8]) -> (StandalonePatchFormat, PatchInspectionState, Fields) {
    if b.starts_with(b"PATCH") {
        let (s, f) = parse_ips(b);
        return (StandalonePatchFormat::Ips, s, f);
    }
    if b.starts_with(b"BPS1") {
        let (s, f) = parse_bps(b);
        return (StandalonePatchFormat::Bps, s, f);
    }
    if b.starts_with(b"UPS1") {
        let (s, f) = parse_ups(b);
        return (StandalonePatchFormat::Ups, s, f);
    }
    // RFC 3284 section 4.1: 'V', 'C' and 'D' with their most significant
    // bits set, in that order - 0xd6, 0xc3, 0xc4. Real xdelta3 output begins
    // with exactly these bytes; an earlier transposition (0xd6, 0xc4, 0xc3)
    // meant every genuine patch was reported as an unknown format.
    if b.starts_with(&[0xd6, 0xc3, 0xc4]) {
        let (state, fields) = parse_vcdiff_header(b);
        return (StandalonePatchFormat::XdeltaVcdiff, state, fields);
    }
    if b.len() >= 4 && &b[..3] == b"PPF" && (b[3] == b'1' || b[3] == b'2' || b[3] == b'3') {
        if b.starts_with(b"PPF30") {
            return match parse_ppf3_header(b) {
                Ok(header) => (
                    StandalonePatchFormat::Ppf,
                    PatchInspectionState::Valid,
                    Fields {
                        warnings: vec![if header.block_check.is_some() {
                            "PPF3 disc-image patch; it carries a 1024-byte check of the image it was made for".into()
                        } else {
                            "PPF3 disc-image patch; it carries no check of the image it was made for".into()
                        }],
                        ..Default::default()
                    },
                ),
                Err(error) => {
                    let (state, fields) = invalid(StandalonePatchFormat::Ppf, &error);
                    (StandalonePatchFormat::Ppf, state, fields)
                }
            };
        }
        return (
            StandalonePatchFormat::Ppf,
            PatchInspectionState::Unsupported,
            Fields {
                warnings: vec![format!(
                    "PPF{} is recognized but only PPF3 application is supported",
                    b[3] as char
                )],
                error: Some("PPF revision is inspection-only".into()),
                ..Default::default()
            },
        );
    }
    (
        StandalonePatchFormat::Unknown,
        PatchInspectionState::Unsupported,
        Fields {
            error: Some("no supported patch signature".into()),
            ..Default::default()
        },
    )
}

fn parse_vcdiff_header(b: &[u8]) -> (PatchInspectionState, Fields) {
    if b.len() < 5 {
        return invalid(
            StandalonePatchFormat::XdeltaVcdiff,
            "truncated VCDIFF header",
        );
    }
    if b[3] != 0 {
        return invalid(
            StandalonePatchFormat::XdeltaVcdiff,
            "unsupported VCDIFF version",
        );
    }
    // The standard header indicator reserves all but these three feature bits.
    // We do not interpret custom code tables or compressors here; xdelta3 will
    // do so during apply, but malformed headers must not look valid in preview.
    if b[4] & !0x07 != 0 {
        return invalid(
            StandalonePatchFormat::XdeltaVcdiff,
            "invalid VCDIFF header indicator",
        );
    }
    (
        PatchInspectionState::Valid,
        Fields {
            warnings: vec!["VCDIFF structure recognized; source identity is not embedded".into()],
            ..Default::default()
        },
    )
}

fn invalid(_format: StandalonePatchFormat, msg: &str) -> (PatchInspectionState, Fields) {
    (
        PatchInspectionState::Invalid,
        Fields {
            error: Some(msg.into()),
            ..Default::default()
        },
    )
}

fn parse_ips(b: &[u8]) -> (PatchInspectionState, Fields) {
    if b.len() < 8 || !b.starts_with(b"PATCH") {
        return invalid(
            StandalonePatchFormat::Ips,
            "truncated or invalid IPS header",
        );
    }
    let mut f = Fields::default();
    let mut p = 5;
    let mut records = 0;
    let mut max = 0u64;
    while p < b.len() {
        if b[p..].starts_with(b"EOF") {
            p += 3;
            if p < b.len() && b.len() - p != 3 {
                return invalid(StandalonePatchFormat::Ips, "trailing bytes after IPS EOF");
            }
            // The largest hunk end is only a minimum required extent. IPS
            // normally preserves the rest of the selected source; only the
            // explicit EOF-size extension declares an exact output length.
            if b.len() - p == 3 {
                f.target_size =
                    Some(((b[p] as u64) << 16) | ((b[p + 1] as u64) << 8) | b[p + 2] as u64);
            }
            return (PatchInspectionState::Valid, f);
        }
        if b.len() - p < 5 {
            return invalid(StandalonePatchFormat::Ips, "truncated IPS record");
        }
        records += 1;
        if records > MAX_RECORDS {
            return invalid(StandalonePatchFormat::Ips, "too many records");
        }
        let offset = ((b[p] as u64) << 16) | ((b[p + 1] as u64) << 8) | b[p + 2] as u64;
        let size = u16::from_be_bytes([b[p + 3], b[p + 4]]) as u64;
        p += 5;
        let length = if size == 0 {
            if b.len() - p < 3 {
                return invalid(StandalonePatchFormat::Ips, "truncated IPS RLE record");
            }
            let n = u16::from_be_bytes([b[p], b[p + 1]]) as u64;
            p += 3;
            if n == 0 {
                return invalid(StandalonePatchFormat::Ips, "zero-length IPS RLE record");
            }
            n
        } else {
            size
        };
        if size != 0 {
            if b.len() - p < size as usize {
                return invalid(StandalonePatchFormat::Ips, "truncated IPS data");
            }
            p += size as usize;
        }
        max = max.max(offset.saturating_add(length));
        if max > MAX_DECLARED_OUTPUT_BYTES {
            return invalid(StandalonePatchFormat::Ips, "output bound is excessive");
        }
    }
    invalid(StandalonePatchFormat::Ips, "missing IPS EOF")
}

/// The BPS/UPS variable-width integer.
///
/// Both formats use the same encoding, and it is not plain LEB128: the
/// *last* byte is the one with bit 7 **set**, and every continuation adds the
/// running multiplier back in, which is what makes the encoding bijective
/// (`encode` decrements before emitting the next septet). Decoding it as
/// LEB128 - stopping on a clear bit 7 and omitting the bias - silently reads
/// the wrong value and the wrong number of bytes, which is how a well-formed
/// patch could walk the cursor past the footer.
///
/// Patch files are untrusted input, so every step is checked and a malformed
/// integer is an error rather than a wrap or a panic. Ten septets cover the
/// whole u64 range.
pub(crate) fn read_var(b: &[u8], p: &mut usize) -> Result<u64, &'static str> {
    let mut value = 0u64;
    let mut multiplier = 1u64;
    for _ in 0..10 {
        let x = *b.get(*p).ok_or("truncated variable integer")?;
        *p += 1;
        value = value
            .checked_add(
                u64::from(x & 0x7f)
                    .checked_mul(multiplier)
                    .ok_or("variable integer overflow")?,
            )
            .ok_or("variable integer overflow")?;
        if x & 0x80 != 0 {
            return Ok(value);
        }
        multiplier = multiplier
            .checked_mul(0x80)
            .ok_or("variable integer overflow")?;
        value = value
            .checked_add(multiplier)
            .ok_or("variable integer overflow")?;
    }
    Err("variable integer too long")
}

fn parse_bps(b: &[u8]) -> (PatchInspectionState, Fields) {
    let mut f = Fields::default();
    if b.len() < 16 {
        return invalid(StandalonePatchFormat::Bps, "truncated BPS");
    }
    let end = b.len() - 12;
    let mut p = 4;
    let source = match read_var(b, &mut p) {
        Ok(v) => v,
        Err(e) => return invalid(StandalonePatchFormat::Bps, e),
    };
    let target = match read_var(b, &mut p) {
        Ok(v) => v,
        Err(e) => return invalid(StandalonePatchFormat::Bps, e),
    };
    let meta = match read_var(b, &mut p) {
        Ok(v) => v,
        Err(e) => return invalid(StandalonePatchFormat::Bps, e),
    };
    // The three header integers can themselves run into or past the 12-byte
    // footer on a malformed file, so establish how much room is actually
    // left before any of it is used as a length.
    let Some(remaining) = end.checked_sub(p) else {
        return invalid(StandalonePatchFormat::Bps, "truncated BPS header");
    };
    if target > MAX_DECLARED_OUTPUT_BYTES || meta > MAX_METADATA_BYTES as u64 {
        return invalid(StandalonePatchFormat::Bps, "invalid size or metadata");
    }
    if meta > remaining as u64 {
        return invalid(StandalonePatchFormat::Bps, "truncated metadata");
    }
    let meta_len = meta as usize;
    if meta_len > 0 {
        f.metadata = Some(String::from_utf8_lossy(&b[p..p + meta_len]).into_owned());
    }
    p += meta_len;
    let mut output = 0u64;
    let mut records = 0;
    while p < end {
        let a = match read_var(b, &mut p) {
            Ok(v) => v,
            Err(e) => return invalid(StandalonePatchFormat::Bps, e),
        };
        let len = (a >> 2).saturating_add(1);
        if len > target.saturating_sub(output) {
            return invalid(StandalonePatchFormat::Bps, "operations exceed target size");
        }
        match a & 3 {
            0 => {}
            1 => {
                let Ok(len) = usize::try_from(len) else {
                    return invalid(StandalonePatchFormat::Bps, "truncated target data");
                };
                if p.checked_add(len).is_none_or(|next| next > end) {
                    return invalid(StandalonePatchFormat::Bps, "truncated target data");
                }
                p += len;
            }
            2 | 3 => {
                if read_var(b, &mut p).is_err() {
                    return invalid(StandalonePatchFormat::Bps, "truncated copy offset");
                }
            }
            _ => unreachable!(),
        }
        let Some(next_output) = output.checked_add(len) else {
            return invalid(StandalonePatchFormat::Bps, "operations exceed target size");
        };
        output = next_output;
        records += 1;
        if records > MAX_RECORDS {
            return invalid(StandalonePatchFormat::Bps, "too many records");
        }
    }
    f.source_size = Some(source);
    f.target_size = Some(target);
    f.source_crc32 = Some(u32::from_le_bytes(b[end..end + 4].try_into().unwrap()));
    f.target_crc32 = Some(u32::from_le_bytes(b[end + 4..end + 8].try_into().unwrap()));
    f.patch_crc32 = Some(u32::from_le_bytes(b[end + 8..].try_into().unwrap()));
    if crc32(&b[..end + 8]) != f.patch_crc32.unwrap() {
        return invalid(StandalonePatchFormat::Bps, "patch CRC mismatch");
    }
    if output != target {
        return invalid(
            StandalonePatchFormat::Bps,
            "operations do not produce target size",
        );
    }
    (PatchInspectionState::Valid, f)
}

fn parse_ups(b: &[u8]) -> (PatchInspectionState, Fields) {
    let mut f = Fields::default();
    if b.len() < 16 {
        return invalid(StandalonePatchFormat::Ups, "truncated UPS");
    }
    let end = b.len() - 12;
    let mut p = 4;
    let s = match read_var(b, &mut p) {
        Ok(v) => v,
        Err(e) => return invalid(StandalonePatchFormat::Ups, e),
    };
    let t = match read_var(b, &mut p) {
        Ok(v) => v,
        Err(e) => return invalid(StandalonePatchFormat::Ups, e),
    };
    let mut records = 0;
    while p < end {
        if read_var(b, &mut p).is_err() {
            return invalid(StandalonePatchFormat::Ups, "truncated offset");
        }
        let mut terminated = false;
        while p < end {
            let x = b[p];
            p += 1;
            if x == 0 {
                terminated = true;
                break;
            }
        }
        if !terminated {
            return invalid(StandalonePatchFormat::Ups, "truncated XOR record");
        }
        records += 1;
        if records > MAX_RECORDS {
            return invalid(StandalonePatchFormat::Ups, "too many records");
        }
    }
    f.source_size = Some(s);
    f.target_size = Some(t);
    f.source_crc32 = Some(u32::from_le_bytes(b[end..end + 4].try_into().unwrap()));
    f.target_crc32 = Some(u32::from_le_bytes(b[end + 4..end + 8].try_into().unwrap()));
    f.patch_crc32 = Some(u32::from_le_bytes(b[end + 8..].try_into().unwrap()));
    if crc32(&b[..end + 8]) != f.patch_crc32.unwrap() {
        return invalid(StandalonePatchFormat::Ups, "patch CRC mismatch");
    }
    (PatchInspectionState::Valid, f)
}

fn is_safe_child(root: &Path, child: &Path) -> bool {
    if !child.is_absolute() || !root.is_absolute() {
        return false;
    }
    let Ok(rel) = child.strip_prefix(root) else {
        return false;
    };
    if rel.as_os_str().is_empty() {
        return false;
    }
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        if !matches!(c, Component::Normal(_)) {
            return false;
        }
        cur.push(c);
        if cur
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return false;
        }
    }
    true
}
fn hex_digest(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
/// CRC-32 (IEEE) of a buffer, through the shared table-driven implementation.
/// Patch formats checksum whole source and target images with it.
fn crc32(b: &[u8]) -> u32 {
    let mut crc = crate::identity_source::hashing::Crc32::new();
    crc.update(b);
    crc.finish()
}

/// Whether the inspector accepts `patch` as an IPS (`bps == false`) or BPS
/// patch, with its reason when it does not. Lets a patch EmuWiz creates be
/// held to exactly the rules EmuWiz inspects patches by.
pub(crate) fn inspection_refusal(bps: bool, patch: &[u8]) -> Option<String> {
    let (state, fields) = if bps {
        parse_bps(patch)
    } else {
        parse_ips(patch)
    };
    (state != PatchInspectionState::Valid)
        .then(|| fields.error.unwrap_or_else(|| "not a valid patch".into()))
}

#[cfg(test)]
#[path = "standalone_patch/hostile_regression_tests.rs"]
mod hostile_regression_tests;
#[cfg(test)]
#[path = "standalone_patch/ips_tests.rs"]
mod ips_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    /// The reference BPS/UPS encoder from the format specification: septets
    /// little-endian, bit 7 set on the *last* byte, and one subtracted before
    /// each continuation. `read_var` is its exact inverse.
    fn var(mut n: u64) -> Vec<u8> {
        let mut o = Vec::new();
        loop {
            let x = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                o.push(x | 0x80);
                break;
            } else {
                o.push(x);
                n -= 1;
            }
        }
        o
    }
    fn bps(source: u64, target: u64, body: &[u8]) -> Vec<u8> {
        let mut b = b"BPS1".to_vec();
        b.extend(var(source));
        b.extend(var(target));
        b.push(0x80);
        b.extend(body);
        b.extend([0, 0, 0, 0]);
        b.extend([0, 0, 0, 0]);
        let c = crc32(&b);
        b.extend(c.to_le_bytes());
        b
    }
    fn temp_file(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(name);
        fs::File::create(&p).unwrap().write_all(bytes).unwrap();
        (d, p)
    }
    #[test]
    fn variable_width_integers_round_trip_the_reference_encoding() {
        // The regression this pins: `read_var` used to decode these as
        // LEB128 - terminating on a *clear* bit 7 and without the
        // continuation bias - so it returned wrong values and consumed the
        // wrong number of bytes for everything above 0.
        for value in [
            0u64,
            1,
            2,
            126,
            127,
            128,
            129,
            255,
            256,
            16_383,
            16_384,
            1 << 20,
            1 << 32,
            u32::MAX as u64,
        ] {
            let encoded = var(value);
            let mut cursor = 0usize;
            assert_eq!(
                read_var(&encoded, &mut cursor),
                Ok(value),
                "decoding {value} from {encoded:02x?}"
            );
            assert_eq!(cursor, encoded.len(), "cursor after decoding {value}");
        }
    }

    #[test]
    fn a_target_read_action_consumes_its_payload_byte() {
        // The other minimal encoding: action word 1 is a TargetRead of one
        // byte, which takes its output from the patch stream itself.
        let mut body = var(1);
        body.push(0x5a);
        let (_d, p) = temp_file("x.bps", &bps(1, 1, &body));
        let i = inspect_standalone_patch(p).unwrap();
        assert_eq!(i.state, PatchInspectionState::Valid);
        assert_eq!(i.target_size, Some(1));
    }

    #[test]
    fn malformed_bps_never_panics_and_is_reported_invalid() {
        // Each of these used to reach unchecked arithmetic once the header
        // integers pushed the cursor past the 12-byte footer.
        let cases: Vec<Vec<u8>> = vec![
            // A TargetRead whose payload byte is missing.
            bps(1, 1, &var(1)),
            // Header integers that run into the footer: three continuation
            // bytes with no terminator before the trailer.
            {
                let mut b = b"BPS1".to_vec();
                b.extend([0x00, 0x00, 0x00, 0x00]);
                b.extend([0u8; 12]);
                b
            },
            // Metadata longer than the bytes that remain.
            {
                let mut b = b"BPS1".to_vec();
                b.extend(var(1));
                b.extend(var(1));
                b.extend(var(64));
                b.extend([0u8; 12]);
                b
            },
            // Exactly the 16-byte minimum, all zeroes.
            vec![0x42, 0x50, 0x53, 0x31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ];
        for (index, bytes) in cases.into_iter().enumerate() {
            let (_d, path) = temp_file("x.bps", &bytes);
            let inspected = inspect_standalone_patch(path).unwrap();
            assert_eq!(
                inspected.state,
                PatchInspectionState::Invalid,
                "case {index} should be rejected, not accepted"
            );
        }
    }

    /// Builds a BPS action word: mode in the low two bits, `length - 1`
    /// above them, exactly as the format specifies.
    fn action(mode: u64, length: u64) -> Vec<u8> {
        var(((length - 1) << 2) | mode)
    }

    #[test]
    fn source_copy_advances_its_relative_offset_between_records() {
        // Two consecutive SourceCopy records, each with a relative offset
        // delta of zero. The spec advances the source pointer by the copied
        // length, so the second record must continue where the first
        // stopped; a pointer that never advances would copy the first two
        // bytes twice.
        let base = [1u8, 2, 3, 4];
        let mut body = action(2, 2);
        body.extend(var(0));
        body.extend(action(2, 2));
        body.extend(var(0));
        let patch = bps(base.len() as u64, base.len() as u64, &body);
        assert_eq!(apply_bps(&base, &patch).unwrap(), base);
    }

    /// A caller-chosen apply limit is enforced by the appliers themselves
    /// and can never exceed the optical ceiling; the default stays 512 MiB.
    #[test]
    fn a_chosen_apply_limit_is_enforced_and_capped() {
        let base = [7u8; 16];
        let ips = b"PATCH\x00\x00\x04\x00\x01\x09EOF";
        let mut patched = base;
        patched[4] = 9;
        assert_eq!(apply_ips_within(&base, ips, 16).unwrap(), patched);
        assert_eq!(apply_ips(&base, ips).unwrap(), patched);
        assert_eq!(
            apply_ips_within(&base, ips, 15),
            Err(StandalonePatchError::TooLarge)
        );
        let identity = bps(16, 16, &action(0, 16));
        assert_eq!(apply_bps_within(&base, &identity, 16).unwrap(), base);
        assert!(apply_bps_within(&base, &identity, 15).is_err());
        assert_eq!(checked_apply_limit(MAX_OPTICAL_APPLY_BYTES), Ok(800 << 20));
        for refused in [0, MAX_OPTICAL_APPLY_BYTES + 1, u64::MAX] {
            assert_eq!(
                checked_apply_limit(refused),
                Err(StandalonePatchError::TooLarge)
            );
        }
        assert_eq!(MAX_APPLY_BYTES, 512 << 20);
    }

    #[test]
    fn target_copy_advances_its_relative_offset_between_records() {
        // Same rule for TargetCopy, reading from the output built so far.
        // Two records with a zero delta each: the second must continue from
        // where the first stopped, so the tail repeats the whole base rather
        // than its first two bytes twice.
        let base = [1u8, 2, 3, 4];
        let mut body = action(0, 4);
        body.extend(action(3, 2));
        body.extend(var(0));
        body.extend(action(3, 2));
        body.extend(var(0));
        let patch = bps(base.len() as u64, 8, &body);
        assert_eq!(apply_bps(&base, &patch).unwrap(), [1, 2, 3, 4, 1, 2, 3, 4]);
    }

    #[test]
    fn valid_bps_and_hash() {
        // Action word 0: SourceRead, length (0 >> 2) + 1 = 1, no payload -
        // exactly the one output byte the declared target size calls for.
        let body = var(0);
        let (_d, p) = temp_file("x.bps", &bps(1, 1, &body));
        let i = inspect_standalone_patch(p).unwrap();
        assert_eq!(i.format, StandalonePatchFormat::Bps);
        assert_eq!(i.state, PatchInspectionState::Valid);
        assert_eq!(i.source_size, Some(1));
    }
    #[test]
    fn malformed_and_extension_spoofing() {
        let (_d, p) = temp_file("x.bps", b"not-bps");
        let i = inspect_standalone_patch(p).unwrap();
        assert_eq!(i.format, StandalonePatchFormat::Unknown);
        let (_d, p) = temp_file("x.bin", b"BPS1");
        assert_eq!(
            inspect_standalone_patch(p).unwrap().state,
            PatchInspectionState::Invalid
        );
    }
    #[test]
    fn ips_and_ups_and_unknown() {
        let (_d, p) = temp_file("x.ips", b"PATCH\0\0\0\0\x01xEOF");
        assert_eq!(
            inspect_standalone_patch(p).unwrap().state,
            PatchInspectionState::Valid
        );
        let (_d, p) = temp_file("x.ups", b"UPS1\x80\x80\0\0\0\0\0\0\0\0\0\0");
        assert_eq!(
            inspect_standalone_patch(p).unwrap().format,
            StandalonePatchFormat::Ups
        );
    }
    #[test]
    fn plan_is_safe_and_deterministic() {
        let body = var(0);
        let (_d, p) = temp_file("x.bps", &bps(1, 1, &body));
        let i = inspect_standalone_patch(&p).unwrap();
        let root = p.parent().unwrap();
        let base = root.join("base.rom");
        fs::write(&base, [7u8]).unwrap();
        let a = build_derived_patch_plan(&i, &base, root.join("out.rom"), root, None).unwrap();
        let b = build_derived_patch_plan(&i, &base, root.join("out.rom"), root, None).unwrap();
        assert_eq!(a, b);
        assert_eq!(fs::read(&base).unwrap(), [7]);
        assert!(matches!(
            build_derived_patch_plan(&i, &base, &base, root, None),
            Err(StandalonePatchError::SourceEqualsOutput)
        ));
    }
    #[test]
    fn unsafe_output_and_vcdiff_ppf() {
        let (_d, p) = temp_file("x", &[0xd6, 0xc3, 0xc4]);
        let i = inspect_standalone_patch(p).unwrap();
        assert_eq!(i.format, StandalonePatchFormat::XdeltaVcdiff);
        let (_d, p) = temp_file("x.ppf", b"PPF3.0");
        assert_eq!(
            inspect_standalone_patch(p).unwrap().format,
            StandalonePatchFormat::Ppf
        );
    }

    #[test]
    fn vcdiff_magic_matches_rfc3284_and_rejects_the_transposed_order() {
        // RFC 3284 section 4.1: 0xd6 0xc3 0xc4, i.e. "VCD" with each most
        // significant bit set. Derived from the ASCII letters rather than
        // written as a literal, so a future transposition cannot satisfy
        // both this test and the parser at once.
        let rfc_magic = [b'V' | 0x80, b'C' | 0x80, b'D' | 0x80];
        assert_eq!(rfc_magic, [0xd6, 0xc3, 0xc4]);
        let (_dir, path) = temp_file(
            "real.xdelta",
            &[rfc_magic[0], rfc_magic[1], rfc_magic[2], 0, 0],
        );
        let inspection = inspect_standalone_patch(&path).unwrap();
        assert_eq!(inspection.format, StandalonePatchFormat::XdeltaVcdiff);
        assert_eq!(inspection.state, PatchInspectionState::Valid);

        // The historical bug: bytes 2 and 3 swapped. That is not VCDIFF and
        // must never be reported as one again.
        let (_dir, path) = temp_file("transposed.xdelta", &[0xd6, 0xc4, 0xc3, 0]);
        assert_ne!(
            inspect_standalone_patch(&path).unwrap().format,
            StandalonePatchFormat::XdeltaVcdiff,
            "the transposed magic must not be detected as VCDIFF"
        );
    }

    #[test]
    fn ppf3_applies_to_derived_output_and_preserves_source() {
        let temp = tempfile::tempdir().unwrap();
        let base_path = temp.path().join("base with spaces.bin");
        let patch_path = temp.path().join("patch.ppf");
        let output_path = temp.path().join("derived.bin");
        let base = vec![1u8, 2, 3, 4];
        fs::write(&base_path, &base).unwrap();
        let mut patch = ppf3_header(0, false, false);
        patch.extend_from_slice(&1u64.to_le_bytes());
        patch.push(2);
        patch.extend_from_slice(&[9, 8]);
        fs::write(&patch_path, &patch).unwrap();
        let inspection = inspect_standalone_patch(&patch_path).unwrap();
        assert_eq!(inspection.state, PatchInspectionState::Valid);
        let plan =
            build_standalone_patch_apply_plan(&inspection, &base_path, &output_path, temp.path())
                .unwrap();
        let result = apply_standalone_patch(&plan).unwrap();
        assert_eq!(fs::read(&base_path).unwrap(), base);
        assert_eq!(fs::read(&output_path).unwrap(), [1, 9, 8, 4]);
        assert_eq!(result.provenance.application, "EmuWiz PPF3 applier");
        assert_eq!(result.output_sha256, hex_digest(&[1, 9, 8, 4]));
    }

    #[test]
    fn durable_wrapper_publishes_ips_bps_and_ups_outputs() {
        let formats = [
            ("ips", b"PATCH\0\0\0\0\x01xEOF".to_vec(), vec![b'x']),
            (
                "bps",
                {
                    let mut patch = bps(1, 1, &{
                        let mut body = var(1);
                        body.push(b'x');
                        body
                    });
                    let end = patch.len() - 12;
                    patch[end..end + 4].copy_from_slice(&crc32(&[7]).to_le_bytes());
                    patch[end + 4..end + 8].copy_from_slice(&crc32(b"x").to_le_bytes());
                    let patch_crc = crc32(&patch[..end + 8]);
                    patch[end + 8..].copy_from_slice(&patch_crc.to_le_bytes());
                    patch
                },
                vec![b'x'],
            ),
            (
                "ups",
                {
                    let mut patch = b"UPS1".to_vec();
                    patch.extend(var(1));
                    patch.extend(var(1));
                    patch.extend(crc32(&[7]).to_le_bytes());
                    patch.extend(crc32(&[7]).to_le_bytes());
                    let patch_crc = crc32(&patch);
                    patch.extend(patch_crc.to_le_bytes());
                    patch
                },
                vec![7],
            ),
        ];
        for (label, patch_bytes, expected) in formats {
            let temp = tempfile::tempdir().unwrap();
            let base_path = temp.path().join("base.bin");
            let patch_path = temp.path().join(format!("patch.{label}"));
            let output_path = temp.path().join(format!("output-{label}.bin"));
            fs::write(&base_path, [7]).unwrap();
            fs::write(&patch_path, patch_bytes).unwrap();
            let inspection = inspect_standalone_patch(&patch_path).unwrap();
            let plan = build_standalone_patch_apply_plan(
                &inspection,
                &base_path,
                &output_path,
                temp.path(),
            )
            .unwrap();
            apply_standalone_patch(&plan).unwrap();
            assert_eq!(fs::read(&output_path).unwrap(), expected, "{label}");
            assert_eq!(fs::read(&base_path).unwrap(), [7], "{label} mutated source");
            let journals =
                crate::patch_output_recovery::discover_pending_patch_outputs(temp.path());
            assert!(
                journals.0.is_empty(),
                "{label} left pending output recovery"
            );
        }
    }

    #[test]
    fn supervised_process_failures_map_to_safe_patch_errors() {
        // A timeout is a tool/environment limit, not a claim about the patch.
        match xdelta_process_error(ProcessError::Timeout) {
            StandalonePatchError::Unsupported(reason) => {
                assert!(reason.contains("60-second"), "{reason}");
            }
            other => panic!("timeout must stay unsupported, got {other:?}"),
        }
        // A tool flooding stdout is malformed behaviour, and the limit is
        // reported without exposing any process internals.
        match xdelta_process_error(ProcessError::OutputLimitExceeded {
            limit: XDELTA_STDOUT_LIMIT,
        }) {
            StandalonePatchError::Malformed(reason) => {
                assert!(
                    reason.contains(&XDELTA_STDOUT_LIMIT.to_string()),
                    "{reason}"
                );
            }
            other => panic!("output flooding must be malformed, got {other:?}"),
        }
        assert!(matches!(
            xdelta_process_error(ProcessError::Io {
                detail: "spawn refused".into()
            }),
            StandalonePatchError::Io(detail) if detail == "spawn refused"
        ));
        assert!(matches!(
            xdelta_process_error(ProcessError::Sink {
                detail: "refused".into()
            }),
            StandalonePatchError::Io(_)
        ));
        // A failure *during* kill/reap is a safety concern, not a patch fault.
        assert!(matches!(
            xdelta_process_error(ProcessError::CleanupFailure {
                detail: "reap failed".into()
            }),
            StandalonePatchError::UnsafeOutput(_)
        ));
        assert!(matches!(
            xdelta_process_error(ProcessError::InvalidLimits),
            StandalonePatchError::Unsupported(_)
        ));
    }

    #[test]
    fn xdelta_limits_are_finite_and_conservative() {
        assert!(XDELTA_TIMEOUT.as_secs() > 0 && XDELTA_TIMEOUT.as_secs() <= 300);
        // The runtime check the supervisor itself performs.
        assert!(XDELTA_PROCESS_LIMITS.validate().is_ok());
        // The rest are compile-time guarantees: a future edit that removes a
        // ceiling fails the build rather than this test.
        const {
            assert!(XDELTA_PROCESS_LIMITS.cpu_seconds > 0);
            assert!(XDELTA_PROCESS_LIMITS.address_space_bytes <= 1024 * 1024 * 1024);
            assert!(XDELTA_STDOUT_LIMIT > 0 && XDELTA_STDOUT_LIMIT <= 8 * 1024 * 1024);
        }
    }

    #[test]
    fn xdelta_apply_without_a_tool_leaves_source_and_staging_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let base_path = temp.path().join("base.bin");
        let patch_path = temp.path().join("patch.xdelta");
        let base = vec![7u8, 7, 7, 7];
        fs::write(&base_path, &base).unwrap();
        let patch = [0xd6, 0xc4, 0xc3, 0x00];
        fs::write(&patch_path, patch).unwrap();

        let before: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let result = apply_xdelta3(&base_path, &patch_path, temp.path(), &patch);
        // With no xdelta3 on PATH this refuses outright; with one present the
        // truncated patch above still cannot decode. Either way the failure
        // must be clean.
        assert!(result.is_err(), "a 4-byte VCDIFF stub must not apply");
        assert_eq!(fs::read(&base_path).unwrap(), base, "source was mutated");
        let after: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(before, after, "staging residue was left behind");
    }

    /// A PPF 3.0 header built by hand to the format's own document: magic,
    /// encoding method 2, 50 description bytes, image type, block check,
    /// undo, one unused byte; 60 bytes, with no image-size field.
    fn ppf3_header(image_type: u8, block_check: bool, undo: bool) -> Vec<u8> {
        let mut header = b"PPF30".to_vec();
        header.push(2);
        header.extend_from_slice(&[b' '; 50]);
        header.extend_from_slice(&[image_type, block_check as u8, undo as u8, 0]);
        assert_eq!(header.len(), 60);
        header
    }

    fn ppf3_record(offset: u64, data: &[u8], undo: Option<&[u8]>) -> Vec<u8> {
        let mut record = offset.to_le_bytes().to_vec();
        record.push(data.len() as u8);
        record.extend_from_slice(data);
        record.extend_from_slice(undo.unwrap_or_default());
        record
    }

    #[test]
    fn ppf3_follows_the_documented_header_layout() {
        // The document's own example record: offset 0x15F9D0, three bytes.
        let record = ppf3_record(0x15F9D0, &[1, 2, 3], None);
        assert_eq!(
            record,
            [0xD0, 0xF9, 0x15, 0, 0, 0, 0, 0, 3, 1, 2, 3],
            "64-bit little-endian offset, one length byte, then the data"
        );
        let mut base = vec![0u8; 0x9320 + 1024 + 16];
        for (index, byte) in base.iter_mut().enumerate() {
            *byte = index as u8;
        }
        // Undo data follows each record's patch data and is skipped.
        let mut patch = ppf3_header(0, true, true);
        patch.extend_from_slice(&base[0x9320..0x9320 + 1024]);
        assert_eq!(patch.len(), 1084, "records start at 1084 with validation");
        patch.extend(ppf3_record(4, &[0xAA, 0xBB], Some(&[4, 5])));
        patch.extend(ppf3_record(0x9320 + 1024, &[0xCC], Some(&[0])));
        // The optional FILE_ID.DIZ note after the records is not patch data.
        patch.extend_from_slice(b"@BEGIN_FILE_ID.DIZ");
        patch.extend_from_slice(b"note");
        patch.extend_from_slice(b"@END_FILE_ID.DIZ");
        patch.extend_from_slice(&4u16.to_le_bytes());
        let output = apply_ppf3(&base, &patch).unwrap();
        assert_eq!(&output[4..6], [0xAA, 0xBB]);
        assert_eq!(output[0x9320 + 1024], 0xCC);
        let changed = (0..base.len()).filter(|i| base[*i] != output[*i]).count();
        assert_eq!(changed, 3);

        // A different image fails the 1024-byte validation block.
        let mut other = base.clone();
        other[0x9320 + 7] ^= 1;
        assert!(apply_ppf3(&other, &patch).is_err());
        // An image too short to hold the checked block is refused too.
        assert!(apply_ppf3(&base[..0x9320 + 100], &patch).is_err());
        // PrimoDVD GI images are checked at 0x80A0 instead.
        let mut gi = ppf3_header(1, true, false);
        gi.extend_from_slice(&base[0x80A0..0x80A0 + 1024]);
        gi.extend(ppf3_record(0, &[9], None));
        assert_eq!(apply_ppf3(&base, &gi).unwrap()[0], 9);
        gi[56] = 0;
        assert!(apply_ppf3(&base, &gi).is_err());
    }

    #[test]
    fn ppf3_unknown_layouts_fail_closed() {
        let base = [0u8; 64];
        let good = [ppf3_header(0, false, false), ppf3_record(1, &[7], None)].concat();
        assert_eq!(apply_ppf3(&base, &good).unwrap()[1], 7);
        for (position, value) in [(5, 1u8), (56, 2), (57, 2), (58, 2)] {
            let mut patch = good.clone();
            patch[position] = value;
            assert!(apply_ppf3(&base, &patch).is_err(), "byte {position}");
        }
        // The layout this parser used to assume (flags one byte later,
        // records at 61) is not PPF3: its stray byte makes a broken record.
        let mut shifted = ppf3_header(0, false, false);
        shifted.push(0);
        shifted.extend(ppf3_record(1, &[7], None));
        assert!(apply_ppf3(&base, &shifted).is_err());
        // Block check declared but its 1024 bytes are missing.
        assert!(parse_ppf3_header(&ppf3_header(0, true, false)).is_err());
        // A record past the end of the image, and a truncated record.
        let past = [ppf3_header(0, false, false), ppf3_record(64, &[7], None)].concat();
        assert!(apply_ppf3(&base, &past).is_err());
        assert!(apply_ppf3(&base, &good[..good.len() - 1]).is_err());
        // A FILE_ID.DIZ end marker whose length or begin marker is wrong.
        for length in [3u16, 5, 4000] {
            let mut patch = good.clone();
            patch.extend_from_slice(b"@BEGIN_FILE_ID.DIZnote@END_FILE_ID.DIZ");
            patch.extend_from_slice(&length.to_le_bytes());
            assert!(apply_ppf3(&base, &patch).is_err(), "note length {length}");
        }
    }

    #[test]
    fn ppf3_is_checked_against_the_base_at_review() {
        let temp = tempfile::tempdir().unwrap();
        let base_path = temp.path().join("base.bin");
        let patch_path = temp.path().join("patch.ppf");
        fs::write(&base_path, [0u8; 8]).unwrap();
        let patch = [ppf3_header(0, false, false), ppf3_record(8, &[1], None)].concat();
        fs::write(&patch_path, patch).unwrap();
        let inspection = inspect_standalone_patch(&patch_path).unwrap();
        assert_eq!(inspection.state, PatchInspectionState::Valid);
        assert_eq!(inspection.source_size, None, "PPF3 names no image size");
        let output = temp.path().join("out.bin");
        assert!(
            build_standalone_patch_apply_plan(&inspection, &base_path, &output, temp.path())
                .is_err()
        );
        assert!(!output.exists());
    }

    #[test]
    fn ppf3_bounds_and_older_revisions_fail_closed() {
        let (_dir, path) = temp_file("bad.ppf", b"PPF30");
        assert_eq!(
            inspect_standalone_patch(&path).unwrap().state,
            PatchInspectionState::Invalid
        );
        let (_dir, path) = temp_file("old.ppf", b"PPF20");
        assert_eq!(
            inspect_standalone_patch(&path).unwrap().state,
            PatchInspectionState::Unsupported
        );
    }

    #[test]
    fn real_xdelta3_header_bytes_are_detected() {
        // The first 16 bytes emitted by xdelta3 3.0.11 for a synthetic
        // base/target pair: VCDIFF magic, version 0, an indicator byte, then
        // the application header carrying the two local file names. No game
        // data is involved.
        let header: [u8; 16] = [
            0xd6, 0xc3, 0xc4, 0x00, 0x05, 0x02, 0x15, b't', b'a', b'r', b'g', b'e', b't', b'.',
            b'b', b'i',
        ];
        let (_dir, path) = temp_file("from-xdelta3.xdelta", &header);
        let inspection = inspect_standalone_patch(&path).unwrap();
        assert_eq!(inspection.format, StandalonePatchFormat::XdeltaVcdiff);
        assert_eq!(inspection.state, PatchInspectionState::Valid);
    }

    #[test]
    fn real_xdelta3_round_trip_through_emuwiz_apply_path() {
        let temp = tempfile::tempdir().unwrap();
        let base_path = temp.path().join("base with spaces.bin");
        let target_path = temp.path().join("target with spaces.bin");
        let patch_path = temp.path().join("patch with spaces.xdelta");
        let output_path = temp.path().join("output with spaces.bin");
        let base: Vec<u8> = (0..8192).map(|value| (value % 251) as u8).collect();
        let mut target = base.clone();
        target[123..456].fill(0xa5);
        target[7000..7100].copy_from_slice(&[0x5a; 100]);
        fs::write(&base_path, &base).unwrap();
        fs::write(&target_path, &target).unwrap();

        let tool = find_xdelta3().expect(
            "real round-trip test requires xdelta3 on PATH (Ubuntu: apt-get install xdelta3)",
        );
        let status = Command::new(tool)
            .args([
                "-e",
                "-s",
                base_path.to_str().unwrap(),
                target_path.to_str().unwrap(),
                patch_path.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "xdelta3 encoding failed: {status}");

        let inspection = inspect_standalone_patch(&patch_path).unwrap();
        assert_eq!(inspection.format, StandalonePatchFormat::XdeltaVcdiff);
        assert_eq!(inspection.state, PatchInspectionState::Valid);
        let plan =
            build_standalone_patch_apply_plan(&inspection, &base_path, &output_path, temp.path())
                .unwrap();
        let source_sha = hex_digest(&base);
        let result = apply_standalone_patch(&plan).unwrap();

        assert_eq!(result.provenance.application, "xdelta3 external applier");
        assert_eq!(result.provenance.base_sha256, source_sha);
        assert_eq!(result.output_sha256, hex_digest(&target));
        assert_eq!(fs::read(&output_path).unwrap(), target);
        assert_eq!(fs::read(&base_path).unwrap(), base);
        assert!(!temp.path().join(".emuwiz-xdelta-stage").exists());
        assert!(
            !fs::read_dir(temp.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .any(|name| name.to_string_lossy().starts_with(".emuwiz-xdelta-stage-"))
        );

        let collision =
            build_standalone_patch_apply_plan(&inspection, &base_path, &output_path, temp.path());
        assert!(matches!(
            collision,
            Err(StandalonePatchError::UnsafeOutput(reason)) if reason.contains("already exists")
        ));

        let malformed_patch_path = temp.path().join("malformed.xdelta");
        let malformed_output_path = temp.path().join("malformed-output.bin");
        fs::write(&malformed_patch_path, [0xd6, 0xc3, 0xc4, 0, 0]).unwrap();
        let malformed_inspection = inspect_standalone_patch(&malformed_patch_path).unwrap();
        let malformed_plan = build_standalone_patch_apply_plan(
            &malformed_inspection,
            &base_path,
            &malformed_output_path,
            temp.path(),
        )
        .unwrap();
        assert!(apply_standalone_patch(&malformed_plan).is_err());
        assert!(!malformed_output_path.exists());
        assert!(
            !fs::read_dir(temp.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .any(|name| name.to_string_lossy().starts_with(".emuwiz-xdelta-stage-"))
        );
        assert_eq!(fs::read(&base_path).unwrap(), base);
    }

    #[test]
    fn copier_header_match_requires_platform_rule_and_exact_normalized_crc() {
        let base = [0u8; 512]
            .into_iter()
            .chain([1u8, 2, 3])
            .collect::<Vec<_>>();
        let inspection = StandalonePatchInspection {
            path: PathBuf::from("patch.bps"),
            format: StandalonePatchFormat::Bps,
            state: PatchInspectionState::Valid,
            patch_size: 1,
            patch_sha256: "patch".into(),
            source_size: Some(3),
            target_size: Some(3),
            source_crc32: Some(crc32(&[1, 2, 3])),
            target_crc32: None,
            patch_crc32: None,
            metadata: None,
            warnings: Vec::new(),
            error: None,
        };
        let (matching, adjustment) =
            match_patch_source_with_header(&inspection, Some(&base), false, true);
        assert_eq!(matching.compatibility, PatchCompatibility::Compatible);
        assert_eq!(adjustment, HeaderAdjustment::Strip512ByteCopierHeader);
        let (matching, adjustment) =
            match_patch_source_with_header(&inspection, Some(&base), false, false);
        assert_eq!(matching.compatibility, PatchCompatibility::Incompatible);
        assert_eq!(adjustment, HeaderAdjustment::None);
    }

    #[test]
    fn header_transform_applies_to_derived_output_and_keeps_source_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let base_path = temp.path().join("base with header.sfc");
        let output_path = temp.path().join("patched.sfc");
        let base = [0xabu8; 512]
            .into_iter()
            .chain([1u8, 2, 3])
            .collect::<Vec<_>>();
        fs::write(&base_path, &base).unwrap();
        let mut patch = b"BPS1".to_vec();
        patch.extend(var(3));
        patch.extend(var(3));
        patch.extend(var(0));
        let mut body = action(1, 1);
        body.push(b'z');
        body.extend(action(0, 2));
        patch.extend(body);
        patch.extend(crc32(&[1, 2, 3]).to_le_bytes());
        patch.extend(crc32(b"z\x02\x03").to_le_bytes());
        let patch_crc = crc32(&patch);
        patch.extend(patch_crc.to_le_bytes());
        let patch_path = temp.path().join("patch with spaces.bps");
        fs::write(&patch_path, patch).unwrap();
        let inspection = inspect_standalone_patch(&patch_path).unwrap();
        let plan = build_standalone_patch_apply_plan_with_header(
            &inspection,
            &base_path,
            &output_path,
            temp.path(),
            HeaderAdjustment::Strip512ByteCopierHeader,
        )
        .unwrap();
        let result = apply_standalone_patch(&plan).unwrap();
        assert_eq!(fs::read(&base_path).unwrap(), base);
        assert_eq!(fs::read(&output_path).unwrap(), [b'z', 2, 3]);
        assert_eq!(
            result.provenance.header_adjustment,
            HeaderAdjustment::Strip512ByteCopierHeader
        );
        assert_eq!(result.provenance.base_path, base_path);
        assert_eq!(result.provenance.patch_path, patch_path);
        assert_eq!(result.provenance.output_path, output_path);
        assert!(temp.path().join("patched.sfc.emuwiz-patch.json").is_file());
        assert!(result.provenance.applied_at_unix_seconds > 0);
    }
}

#[cfg(test)]
mod crc32_vector_tests {
    /// The definition, one bit at a time: the code this file used before it
    /// switched to the shared table-driven implementation.
    fn bitwise(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn crc32_gives_the_published_answers() {
        assert_eq!(super::crc32(b""), 0);
        assert_eq!(super::crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(
            super::crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414f_a339
        );
    }

    #[test]
    fn crc32_agrees_with_the_bit_at_a_time_definition_at_every_length() {
        let data: Vec<u8> = (0..4099_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for length in (0..=40).chain([255, 256, 257, 4095, 4096, 4097, 4099]) {
            assert_eq!(
                super::crc32(&data[..length]),
                bitwise(&data[..length]),
                "length {length}"
            );
        }
    }
}

//! Reviewed whole-component Saturn patches, preserving a complete CUE tree.
//! IPS/BPS/UPS/PPF3 decoding is exclusively the canonical standalone engine.
//! No SSP, CHD, logical-track rewriting, filesystem rebuilding or launching.
//! Preparation returns the same durable tree receipt used by the DCP adapter;
//! publication/recovery/undo are patch_output_recovery::tree operations.
use crate::optical_patch_tree::{Content, Contents, file_content, refuse, require_free_space};
use crate::patch_output_recovery::tree::{self, PreparedTreePatch, TreePatchPlan};
use crate::saturn_disc_manifest::{
    SaturnDescriptorType, SaturnDiscManifest, SaturnManifestStatus, SaturnTrackMode,
    SaturnTrackType, inspect_saturn_disc,
};
use crate::saturn_patch_readiness::SaturnPatchTarget;
use crate::saturn_zip_disc::UnpackedSaturnZip;
use crate::standalone_patch::{
    HeaderAdjustment, PatchInspectionState, StandalonePatchApplyPlan, StandalonePatchFormat,
    build_standalone_patch_apply_plan_within, inspect_standalone_patch,
    prepare_standalone_patch_output_within,
};
use std::cell::RefCell;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// A whole CD set: a 700 MiB disc with room for multi-file and oversized sets.
/// The tree is hashed and copied in bounded memory.
pub const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_PATCH_BYTES: u64 = 128 * 1024 * 1024;
/// One track file. The canonical appliers hold the file and its patched
/// result in memory together, so an apply at this limit needs about 1.6 GiB.
pub const MAX_COMPONENT_BYTES: u64 = crate::standalone_patch::MAX_OPTICAL_APPLY_BYTES;
/// Exact caller-reviewed relationship, not a readiness label. In particular,
/// an IPS patch has no embedded source identity; the caller must review it.
#[derive(Clone, Debug)]
pub struct SaturnPatchBinding {
    pub manifest: SaturnDiscManifest,
    pub target: SaturnPatchTarget,
    pub patch_sha256: String,
    pub track_number: u32,
    pub disc_ordinal: u32,
    pub patch_disc_ordinal: u32,
}
#[derive(Clone, Debug)]
pub struct SaturnPatchPlan {
    tree: TreePatchPlan,
    source: PathBuf,
    patch: PathBuf,
    patch_content: Content,
    patch_plan: StandalonePatchApplyPlan,
    original: Contents,
    manifest: SaturnDiscManifest,
    target: PathBuf,
    cue: PathBuf,
    /// The copy's CUE sheet: same bytes, named so nobody takes the copy for
    /// the original.
    output_cue: PathBuf,
    allowance: u64,
}
pub fn review_saturn_patch(
    patch: &Path,
    destination: &Path,
    binding: &SaturnPatchBinding,
) -> io::Result<SaturnPatchPlan> {
    review(patch, destination, binding, None, &AtomicBool::new(false))
}
/// As `review_saturn_patch` or, with `unpacked`, `review_saturn_zip_patch`.
/// `cancel` is asked before the patch is tried in memory, the slow part.
pub fn review_saturn_patch_unless(
    cancel: &AtomicBool,
    patch: &Path,
    destination: &Path,
    binding: &SaturnPatchBinding,
    unpacked: Option<&UnpackedSaturnZip>,
) -> io::Result<SaturnPatchPlan> {
    match unpacked {
        Some(unpacked) => review_zip(patch, destination, binding, unpacked, cancel),
        None => review(patch, destination, binding, None, cancel),
    }
}
/// As `review_saturn_patch`, for a disc unpacked from a ZIP. The receipt binds
/// the ZIP itself, not the private working folder, so Undo and publishing
/// again keep working after that folder is gone. `unpacked` must outlive
/// `SaturnPatchPlan::prepare`, which reads the working folder.
pub fn review_saturn_zip_patch(
    patch: &Path,
    destination: &Path,
    binding: &SaturnPatchBinding,
    unpacked: &UnpackedSaturnZip,
) -> io::Result<SaturnPatchPlan> {
    review_zip(
        patch,
        destination,
        binding,
        unpacked,
        &AtomicBool::new(false),
    )
}
fn review_zip(
    patch: &Path,
    destination: &Path,
    binding: &SaturnPatchBinding,
    unpacked: &UnpackedSaturnZip,
    cancel: &AtomicBool,
) -> io::Result<SaturnPatchPlan> {
    if binding.manifest.source_descriptor != unpacked.cue() {
        return Err(refuse("reviewed disc is not the one unpacked from the ZIP"));
    }
    let plan = review(patch, destination, binding, Some(unpacked.zip()), cancel)?;
    // The ZIP bound above is still the one the working folder came from.
    unpacked.require_unchanged()?;
    Ok(plan)
}
fn review(
    patch: &Path,
    destination: &Path,
    binding: &SaturnPatchBinding,
    zip: Option<&Path>,
    cancel: &AtomicBool,
) -> io::Result<SaturnPatchPlan> {
    if binding.disc_ordinal == 0 || binding.disc_ordinal != binding.patch_disc_ordinal {
        return Err(refuse("wrong reviewed disc ordinal"));
    }
    let manifest = &binding.manifest;
    if manifest.descriptor_type != SaturnDescriptorType::Cue
        || !manifest
            .source_descriptor
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
        || !matches!(
            manifest.status,
            SaturnManifestStatus::Complete | SaturnManifestStatus::CompleteWithWarnings
        )
        || manifest.system_id.is_none()
    {
        return Err(refuse(
            "complete native Saturn CUE identity required; CHD/lone BIN refused",
        ));
    }
    let device = &manifest
        .system_id
        .as_ref()
        .ok_or_else(|| refuse("missing System ID"))?
        .fact
        .device_info;
    let native_ordinal = device
        .strip_prefix("CD-")
        .and_then(|s| s.split_once('/'))
        .and_then(|(disc, _)| disc.parse::<u32>().ok());
    if native_ordinal != Some(binding.disc_ordinal) {
        return Err(refuse(
            "native Saturn disc ordinal does not match reviewed patch",
        ));
    }
    if patch
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ssp"))
    {
        return Err(refuse("SSP unsupported"));
    }
    let source = manifest
        .source_descriptor
        .parent()
        .ok_or_else(|| refuse("CUE parent missing"))?
        .to_owned();
    let original = Contents::read(&source, MAX_SOURCE_BYTES)?;
    if patch.starts_with(&source) {
        return Err(refuse("patch must be outside source tree"));
    }
    let patch_content = file_content(patch, MAX_PATCH_BYTES)?;
    if patch_content.sha256 != binding.patch_sha256 {
        return Err(refuse("reviewed patch identity mismatch"));
    }
    let bound = zip.unwrap_or(&source);
    let bound_size = match zip {
        Some(zip) => original.size()?.max(fs::symlink_metadata(zip)?.len()),
        None => original.size()?,
    };
    let allowance = bound_size
        .checked_add(patch_content.size)
        .ok_or_else(|| refuse("input size overflow"))?
        .max(1);
    let tree = TreePatchPlan::review_with_max_total_bytes(
        &[bound.to_owned(), patch.to_owned()],
        destination,
        allowance,
    )?;
    let optical = crate::saturn_patch_readiness::optical::assess(manifest);
    if !optical.refusals.is_empty() {
        return Err(refuse(optical.refusals.join("; ")));
    }
    if manifest
        .tracks
        .iter()
        .enumerate()
        .any(|(index, track)| track.number as usize != index + 1)
    {
        return Err(refuse("CUE tracks must be consecutively ordered from 01"));
    }
    if inspect_saturn_disc(&manifest.source_descriptor).map_err(refuse)? != *manifest {
        return Err(refuse("reviewed CUE/component manifest changed"));
    }
    let (component, sha256) = match &binding.target {
        SaturnPatchTarget::ComponentBin { component, sha256 } => (component, sha256),
        _ => return Err(refuse("explicit whole ComponentBin target required")),
    };
    let target = component.strip_prefix(&source).map_err(refuse)?.to_owned();
    let content = original.file(&target)?;
    if content.sha256 != *sha256
        || content.size > MAX_COMPONENT_BYTES
        || !manifest
            .components
            .iter()
            .any(|c| c.path == *component && c.sha256 == *sha256)
        || !manifest.tracks.iter().any(|t| {
            t.number == binding.track_number
                && t.source_file == *component
                && t.track_type == SaturnTrackType::Data
        })
        || manifest.tracks.iter().any(|t| {
            t.source_file == *component
                && (t.track_type == SaturnTrackType::Audio || t.number != binding.track_number)
        })
    {
        return Err(refuse(
            "wrong component identity/track or ambiguous audio/multi-track component",
        ));
    }
    let inspection = inspect_standalone_patch(patch).map_err(refuse)?;
    if inspection.state != PatchInspectionState::Valid
        || !matches!(
            inspection.format,
            StandalonePatchFormat::Ips
                | StandalonePatchFormat::Bps
                | StandalonePatchFormat::Ups
                | StandalonePatchFormat::Ppf
        )
    {
        return Err(refuse(
            "unsupported or malformed Saturn patch; IPS/BPS/UPS/PPF3 only",
        ));
    }
    if inspection.patch_sha256 != binding.patch_sha256 {
        return Err(refuse("patch changed during review"));
    }
    // Canonical source size/checksum and format constraints.
    let patch_plan = build_standalone_patch_apply_plan_within(
        &inspection,
        component,
        &destination.join(&target),
        destination,
        HeaderAdjustment::None,
        MAX_COMPONENT_BYTES,
    )
    .map_err(refuse)?;
    // Tried here, before anything is copied: a refusal later would leave a
    // whole disc copy behind. The disc and the patch are checked to be these
    // same ones again before the copy is patched.
    if cancel.load(Ordering::Relaxed) {
        return Err(refuse("the check was cancelled"));
    }
    let output =
        prepare_standalone_patch_output_within(&patch_plan, MAX_COMPONENT_BYTES).map_err(refuse)?;
    if output.bytes.len() as u64 != content.size {
        return Err(refuse("patched component length changes optical layout"));
    }
    let unchanged = Content::bytes(&output.bytes) == *content;
    drop(output);
    if unchanged {
        return Err(refuse(
            "This patch changes nothing; the disc may already be patched",
        ));
    }
    original.verify(&source, MAX_SOURCE_BYTES)?;
    let cue = manifest
        .source_descriptor
        .strip_prefix(&source)
        .map_err(refuse)?
        .to_owned();
    let stem = cue
        .file_stem()
        .ok_or_else(|| refuse("CUE name missing"))?
        .to_str()
        .ok_or_else(|| refuse("the CUE's name is not readable text"))?;
    let output_cue = cue.with_file_name(output_cue_name(stem, destination));
    if original.0.contains_key(&output_cue) {
        return Err(refuse("this disc is already a patched copy"));
    }
    let plan = SaturnPatchPlan {
        tree,
        source,
        patch: patch.to_owned(),
        patch_content,
        patch_plan,
        original,
        manifest: manifest.clone(),
        target,
        cue,
        output_cue,
        allowance,
    };
    plan.verify_raw_headers(&plan.source)?;
    Ok(plan)
}
/// The library lists a disc by its sheet's name. A sheet named only "game" or
/// "disc" says nothing, so the copy's sheet then takes the copy's folder name;
/// any other name is kept, since it may say which disc of a set this is.
fn output_cue_name(stem: &str, destination: &Path) -> String {
    const SAYS_NOTHING: [&str; 9] = [
        "game", "disc", "disk", "image", "cd", "cdimage", "track", "data", "saturn",
    ];
    // The longest file name Linux file systems take, in bytes.
    const LONGEST: usize = 255;
    destination
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| SAYS_NOTHING.contains(&&*stem.to_ascii_lowercase()))
        .map(|folder| {
            if folder.contains(" - patched") {
                format!("{folder}.cue")
            } else {
                format!("{folder} - patched.cue")
            }
        })
        .filter(|name| name.len() <= LONGEST)
        .unwrap_or_else(|| format!("{stem} - patched.cue"))
}
impl SaturnPatchPlan {
    pub fn max_total_bytes(&self) -> u64 {
        self.allowance
    }
    fn produce(&self, staging: &Path) -> io::Result<Content> {
        self.original.verify(&self.source, MAX_SOURCE_BYTES)?;
        if file_content(&self.patch, MAX_PATCH_BYTES)? != self.patch_content {
            return Err(refuse("patch changed after review"));
        }
        self.original.copy(&self.source, staging)?;
        // Keep the source SHA and patch identity reviewed before staging. Only
        // relocate the base; never accept the copied bytes as a new baseline.
        let mut plan = self.patch_plan.clone();
        plan.reviewed.base_path = staging.join(&self.target);
        let output =
            prepare_standalone_patch_output_within(&plan, MAX_COMPONENT_BYTES).map_err(refuse)?;
        if output.bytes.len() as u64 != self.original.file(&self.target)?.size {
            return Err(refuse("patched component length changes optical layout"));
        }
        let content = Content::bytes(&output.bytes);
        fs::write(staging.join(&self.target), output.bytes)?;
        fs::rename(staging.join(&self.cue), staging.join(&self.output_cue))?;
        Ok(content)
    }
    fn verify(&self, staging: &Path, patched: &Content) -> io::Result<()> {
        let mut expected = self.original.clone();
        expected
            .0
            .insert(self.target.clone(), Some(patched.clone()));
        let cue = expected.0.remove(&self.cue);
        expected.0.insert(
            self.output_cue.clone(),
            cue.ok_or_else(|| refuse("missing CUE"))?,
        );
        expected.verify(staging, self.allowance)?;
        self.verify_raw_headers(staging)?;
        let actual = inspect_saturn_disc(&staging.join(&self.output_cue)).map_err(refuse)?;
        if actual.descriptor_sha256 != self.manifest.descriptor_sha256
            || actual.system_id != self.manifest.system_id
            || actual.status != self.manifest.status
            || actual.components.len() != self.manifest.components.len()
            || actual.tracks.len() != self.manifest.tracks.len()
        {
            return Err(refuse(
                "Saturn CUE/native identity/layout verification failed",
            ));
        }
        for (before, after) in self.manifest.components.iter().zip(&actual.components) {
            let rel = before.path.strip_prefix(&self.source).map_err(refuse)?;
            if after.path != staging.join(rel)
                || before.size_bytes != after.size_bytes
                || (rel != self.target && before.sha256 != after.sha256)
            {
                return Err(refuse("Saturn component mapping/size/content changed"));
            }
        }
        for (before, after) in self.manifest.tracks.iter().zip(&actual.tracks) {
            let mut expected = before.clone();
            let rel = before
                .source_file
                .strip_prefix(&self.source)
                .map_err(refuse)?;
            expected.source_file = staging.join(rel);
            if rel == self.target {
                expected.data_logical_sha256 = after.data_logical_sha256.clone();
            }
            if expected != *after {
                return Err(refuse(
                    "Saturn track order/mapping/gap/audio/layout changed",
                ));
            }
        }
        Ok(())
    }
    fn verify_raw_headers(&self, staging: &Path) -> io::Result<()> {
        use crate::raw_cd_sector::{
            MODE1_USER_DATA_OFFSET, MODE2_FORM1_USER_DATA_OFFSET, RAW_SECTOR_BYTES,
            RawCdSectorMode, detect_sector_mode,
        };
        let track = self
            .manifest
            .tracks
            .iter()
            .find(|t| t.source_file == self.source.join(&self.target))
            .ok_or_else(|| refuse("missing target track"))?;
        let (header_bytes, mode) = match track.mode {
            SaturnTrackMode::Mode1_2048 => return Ok(()),
            SaturnTrackMode::Mode1_2352 => (MODE1_USER_DATA_OFFSET, RawCdSectorMode::Mode1Raw),
            SaturnTrackMode::Mode2_2352 => {
                (MODE2_FORM1_USER_DATA_OFFSET, RawCdSectorMode::Mode2Raw)
            }
            _ => return Err(refuse("unsupported target sector mode")),
        };
        let mut source = fs::File::open(self.source.join(&self.target))?;
        let mut output = fs::File::open(staging.join(&self.target))?;
        let mut before = [0; RAW_SECTOR_BYTES];
        let mut after = [0; RAW_SECTOR_BYTES];
        for sector in 0..self.original.file(&self.target)?.size / RAW_SECTOR_BYTES as u64 {
            source.read_exact(&mut before)?;
            output.read_exact(&mut after)?;
            if before[..header_bytes] != after[..header_bytes] {
                return Err(refuse("raw sector sync/address/mode/XA subheader changed"));
            }
            if sector >= track.index_01_frame && detect_sector_mode(&before) != Some(mode) {
                return Err(refuse("raw sector mode disagrees with reviewed CUE"));
            }
        }
        Ok(())
    }
    pub fn prepare(&self) -> io::Result<PreparedTreePatch> {
        // The whole set is copied before anything is patched.
        self.prepare_needing(self.original.size()?)
    }
    /// Refuses, before staging exists, when the folder that will hold the
    /// staged copy (the destination's parent) lacks `bytes` of free space.
    fn prepare_needing(&self, bytes: u64) -> io::Result<PreparedTreePatch> {
        let parent = self.tree.destination().parent();
        require_free_space(parent.ok_or_else(|| refuse("no parent"))?, bytes)?;
        let patched = RefCell::new(None);
        tree::prepare(
            &self.tree,
            |staging| {
                *patched.borrow_mut() = Some(self.produce(staging)?);
                Ok(())
            },
            |staging| {
                self.verify(
                    staging,
                    patched
                        .borrow()
                        .as_ref()
                        .ok_or_else(|| refuse("missing patch output proof"))?,
                )
            },
        )
    }
}
#[cfg(test)]
#[path = "saturn_patch_apply_tests.rs"]
pub(crate) mod tests;

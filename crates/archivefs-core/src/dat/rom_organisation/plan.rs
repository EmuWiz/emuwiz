//! Read-only organisation planning.
//!
//! [`build_organisation_plan`] turns a batch of candidates (each with a
//! resolved platform identity) into an [`OrganisationPlan`]. It is strictly
//! read-only: it never creates, moves, renames or deletes anything, and only
//! reads each source's object kind (`symlink_metadata`) to decide eligibility.
//!
//! # Platform safety
//!
//! A candidate may only be Suggested when its platform is resolved strongly
//! enough: a manual assignment, verified DAT evidence, or an accepted strong
//! identity. Unknown platforms and platform conflicts are never organised
//! silently - they are reported as Blocked/Unsupported and the user must
//! resolve them first. Generic paths derive from neutral canonical EmuWiz
//! platform metadata and never require a RomM mapping.

use std::path::{Path, PathBuf};

/// A plan's reason when a file already has the new name (for reading only:
/// pages group by [`super::model::ConflictKind`], never by these words).
pub const DESTINATION_EXISTS: &str = "the destination already exists; nothing is overwritten";

use crate::dat::classification::{
    ContentEligibility, ContentSelectionPolicy, DatContentClassification, DatOriginalMetadata,
};
use crate::dat::rename_apply::preflight::is_safe_basename;
use crate::dat::rename_plan::derive_proposed_basename;
use crate::platform::identity::PlatformIdentityResolution;

use super::model::{OrganisationMode, OrganisationPlan, OrganisationPlanEntry, OrganisationStatus};

/// One source ROM and its resolved platform identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganisationCandidate {
    pub source_path: PathBuf,
    /// The resolved platform identity for this source (from the current
    /// platform identity resolver), or `Unknown`/`Conflict`.
    pub resolution: PlatformIdentityResolution,
    /// The canonical game name *with its extension*, when known (for example
    /// from a RomM record or verified DAT evidence). Falls back to the source
    /// basename when absent, which keeps the name stable and only moves the
    /// file into the platform directory.
    pub canonical_name: Option<String>,
    pub content_classification: Option<DatContentClassification>,
    pub original_metadata: DatOriginalMetadata,
}

/// Everything the planner needs to build one plan.
pub struct OrganisationPlanRequest<'a> {
    pub master_root: &'a Path,
    pub mode: OrganisationMode,
    pub content_policy: ContentSelectionPolicy,
    pub candidates: &'a [OrganisationCandidate],
    /// Bumped by the caller on every plan (re)build; a plan is stale the
    /// moment its generation no longer matches the caller's current one.
    pub generation: u64,
    /// Where checked games whose platform is genuinely unknown go when the
    /// person approves (relative to `master_root`, for example
    /// `Unnamed/Unknown`). `None` keeps every Unknown game Blocked. Platform
    /// conflicts are always Blocked.
    pub unknown_folder: Option<&'a Path>,
    /// Reorganise existing links only: the library's approved folders (its
    /// enabled, registered source folders) that a link's game file must be
    /// inside. `None` refuses every existing link (fail closed).
    pub link_target_roots: Option<&'a [PathBuf]>,
    /// The person's own choice of folder for a platform (platform id to a
    /// folder name directly under `master_root`), for example `nes` because
    /// that is where ES-DE reads those games. Used in place of
    /// [`layout_folder_in`] for that platform only, and only when the name
    /// is one the scanner reads as that platform; anything else blocks the
    /// entry. `None` changes nothing.
    pub preferred_folders: Option<&'a std::collections::BTreeMap<String, String>>,
}

/// [`layout_folder_in`], unless the person chose a folder for this platform.
/// A chosen name must be a single plain folder name that the scanner reads
/// as exactly this platform, so a choice can never send games out of the
/// library folder or into another system's folder.
pub fn layout_folder_with(
    master_root: &Path,
    platform_id: &str,
    preferred: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<String, String> {
    let Some(chosen) = preferred.and_then(|folders| folders.get(platform_id)) else {
        return layout_folder_in(master_root, platform_id);
    };
    let mut parts = Path::new(chosen).components();
    let plain = matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    let reads_as_this_platform = crate::platform::detect::platform_for_folder_name(chosen)
        .is_some_and(|platform| platform.id == platform_id);
    if plain && reads_as_this_platform {
        Ok(chosen.clone())
    } else {
        Err(format!(
            "the chosen folder ({chosen}) is not one EmuWiz reads as this system; choose another"
        ))
    }
}

/// The folder under `master_root` that holds `platform_id` games: an existing
/// direct sub-folder whose name the scanner already reads as that platform
/// (for example `nes`), else the canonical registry folder. Several existing
/// candidates are only accepted when one is the canonical name. Read-only.
pub fn layout_folder_in(master_root: &Path, platform_id: &str) -> Result<String, String> {
    let canonical = crate::platform::canonical_layout_folder(platform_id)
        .ok_or("the resolved platform has no safe canonical EmuWiz folder name")?;
    let mut existing: Vec<String> = std::fs::read_dir(master_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            crate::platform::detect::platform_for_folder_name(name)
                .is_some_and(|platform| platform.id == platform_id)
        })
        .collect();
    existing.sort();
    match existing.as_slice() {
        [] => Ok(canonical),
        [only] => Ok(only.clone()),
        several if several.contains(&canonical) => Ok(canonical),
        several => Err(format!(
            "several existing folders could hold these games ({}); choose one first",
            several.join(", ")
        )),
    }
}

/// The reason an entry is blocked only because its platform is unknown. A
/// disc-set file with this reason takes its set's platform.
pub(crate) const NO_PLATFORM_REASON: &str = "no platform identity could be resolved for this game";

/// Builds a read-only organisation plan, one entry per candidate on its own.
/// Never mutates the filesystem. Disc sets are not grouped here: this is the
/// planner for single-game rechecks and for workflows that move a set with
/// its lead themselves. The bulk Organise preview uses
/// [`build_organisation_plan_reporting`].
pub fn build_organisation_plan(request: &OrganisationPlanRequest<'_>) -> OrganisationPlan {
    let mut ignore = |_: crate::job_progress::JobProgress| {};
    let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
    plan_reporting(request, None, &mut reporter, false)
        .expect("a plan without a cancel flag is never cancelled")
}

/// The bulk Organise preview: [`build_organisation_plan`] with real
/// checkpoints and cooperative cancellation between candidates, and, in Move
/// mode, disc sets moved as a whole ([`super::disc_sets`]). Planning only
/// reads (it stats sources, reads sheets and computes destinations), so
/// `None` - cancelled - means nothing on disk was touched and there is no
/// half-built plan to reason about.
pub fn build_organisation_plan_reporting(
    request: &OrganisationPlanRequest<'_>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Option<OrganisationPlan> {
    plan_reporting(request, cancel, progress, true)
}

fn plan_reporting(
    request: &OrganisationPlanRequest<'_>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
    group_disc_sets: bool,
) -> Option<OrganisationPlan> {
    plan_reporting_with(
        request,
        cancel,
        progress,
        group_disc_sets,
        SourceCapture::Content,
    )
}

fn plan_reporting_with(
    request: &OrganisationPlanRequest<'_>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
    group_disc_sets: bool,
    capture: SourceCapture<'_>,
) -> Option<OrganisationPlan> {
    let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    // A disc set keeps every name (its sheets name the files), so its files
    // are planned under their own names. A linked library links the whole
    // set into one folder the same way (owner 2026-11-23), so each sheet's
    // plain-name references resolve beside its links.
    let sets = if group_disc_sets
        && matches!(
            request.mode,
            OrganisationMode::MoveRealFile | OrganisationMode::BuildLinkedLibrary
        ) {
        let files: Vec<&Path> = request
            .candidates
            .iter()
            .map(|candidate| candidate.source_path.as_path())
            .collect();
        super::disc_sets::detect(&files)
    } else {
        Default::default()
    };
    progress.phase(
        "Analysing files",
        "files",
        Some(request.candidates.len() as u64),
    );
    let mut entries: Vec<OrganisationPlanEntry> = Vec::with_capacity(request.candidates.len());
    for (position, candidate) in request.candidates.iter().enumerate() {
        if stop() {
            return None;
        }
        progress.tick(position as u64);
        entries.push(if sets.contains(&candidate.source_path) {
            let own_name = OrganisationCandidate {
                canonical_name: None,
                ..candidate.clone()
            };
            plan_entry_with(request, &own_name, capture)
        } else {
            plan_entry_with(request, candidate, capture)
        });
    }
    progress.tick(request.candidates.len() as u64);
    if stop() {
        return None;
    }
    super::disc_sets::settle(
        &sets,
        request.master_root,
        request.preferred_folders,
        &mut entries,
    );
    progress.phase("Checking destination conflicts", "files", None);
    detect_collisions(request.master_root, &mut entries);
    super::disc_sets::hold_disc_sets_together(&mut entries);
    if stop() {
        return None;
    }
    progress.phase("Building the preview", "changes", None);
    entries.sort_by(|left, right| {
        (
            left.status_rank(),
            &left.source_path,
            &left.destination_path,
        )
            .cmp(&(
                right.status_rank(),
                &right.source_path,
                &right.destination_path,
            ))
    });
    Some(OrganisationPlan {
        master_root: request.master_root.to_path_buf(),
        mode: request.mode,
        content_policy: request.content_policy,
        classifier_version: crate::dat::classification::CLASSIFIER_VERSION.to_string(),
        generation: request.generation,
        entries,
    })
}

/// How the planner records each source.
#[derive(Clone, Copy)]
pub(crate) enum SourceCapture<'a> {
    /// Read and hash every source now (every planner before evidence-first).
    Content,
    /// Metadata only. Each file's raw SHA-1 from its current saved catalogue
    /// check, by path: a Suggested rename without one is Blocked.
    Snapshot(&'a std::collections::HashMap<PathBuf, String>),
    /// Metadata only, where the storage shows every change to a file; content
    /// everywhere else. Apply reads each file once, and refuses one whose
    /// metadata is not exactly what the preview saw.
    Metadata,
}

/// What a Rename Games preview records about `path`: its metadata, without
/// reading it, where that proves an unchanged file; otherwise its content.
pub(crate) fn capture_for_preview(
    path: &Path,
) -> std::io::Result<(
    crate::dat::rename_apply::model::ObjectIdentity,
    Option<super::model::DeferredCapture>,
)> {
    use crate::dat::rename_apply::identity::{capture_identity, preview_snapshot};
    if crate::identity_source::hashing::storage_shows_every_change(path) {
        let (identity, snapshot) = preview_snapshot(path)?;
        if snapshot.kind == crate::dat::rename_apply::model::ObjectKind::RegularFile {
            // One that cannot be read is said now, not when it is renamed.
            drop(std::fs::File::open(path)?);
            let deferred = super::model::DeferredCapture {
                snapshot,
                expected_raw_sha1: None,
                single_archive: None,
            };
            return Ok((identity, Some(deferred)));
        }
    }
    capture_identity(path).map(|identity| (identity, None))
}

/// [`build_organisation_plan`] for the preview of one renamed game, by
/// [`SourceCapture::Metadata`].
pub(crate) fn build_game_rename_plan(request: &OrganisationPlanRequest<'_>) -> OrganisationPlan {
    let mut ignore = |_: crate::job_progress::JobProgress| {};
    let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
    plan_reporting_with(request, None, &mut reporter, false, SourceCapture::Metadata)
        .expect("a plan without a cancel flag is never cancelled")
}

/// Why an evidence-first preview holds back an otherwise ready rename.
pub const NEEDS_VERIFICATION_REASON: &str = "Needs verification: no current catalogue check \
     records this exact file. Check it again in DAT Catalogues, then preview again.";

/// Standard Bulk Rename preview from saved evidence: [`build_organisation_plan_reporting`]
/// for `RenameInPlace`, except that no file is read. Each source is recorded
/// by its metadata ([`DeferredCapture`](super::model::DeferredCapture)); a
/// Suggested rename also needs the file's raw SHA-1 in `raw_sha1` (from a
/// current, unchanged-file saved check), or it is Blocked as needing
/// verification. Apply then reads each approved file once and refuses it
/// unless both still hold. Every other mode reads content, as before.
pub fn build_rename_plan_from_evidence(
    request: &OrganisationPlanRequest<'_>,
    raw_sha1: &std::collections::HashMap<PathBuf, String>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Option<OrganisationPlan> {
    let capture = if request.mode == OrganisationMode::RenameInPlace {
        SourceCapture::Snapshot(raw_sha1)
    } else {
        SourceCapture::Content
    };
    plan_reporting_with(request, cancel, progress, true, capture)
}

/// Plans one candidate into an entry, classifying the status.
fn plan_entry_with(
    request: &OrganisationPlanRequest<'_>,
    candidate: &OrganisationCandidate,
    capture: SourceCapture<'_>,
) -> OrganisationPlanEntry {
    let raw_sha1 = match capture {
        SourceCapture::Snapshot(raw_sha1) => raw_sha1,
        SourceCapture::Content => {
            let identity =
                crate::dat::rename_apply::identity::capture_identity(&candidate.source_path).ok();
            return plan_entry_from(request, candidate, false, identity);
        }
        SourceCapture::Metadata => {
            let (identity, deferred) = capture_for_preview(&candidate.source_path).ok().unzip();
            // Only Rename Games plans this way, and it asks for the evidence
            // of a 7z or RAR itself, before and at Apply.
            let mut entry = plan_entry_from(request, candidate, true, identity);
            if entry.status == OrganisationStatus::Suggested {
                entry.deferred_capture = deferred.flatten();
            }
            return entry;
        }
    };
    let observed = crate::dat::rename_apply::identity::preview_snapshot(&candidate.source_path);
    let (identity, snapshot) = match observed {
        Ok((identity, snapshot)) => (Some(identity), Some(snapshot)),
        Err(_) => (None, None),
    };
    // A rename in place asks for a 7z's evidence next (`show_bulk_archives`);
    // a move gives none another name.
    let renames = request.mode == OrganisationMode::RenameInPlace;
    let mut entry = plan_entry_from(request, candidate, renames, identity);
    if entry.status == OrganisationStatus::Suggested {
        match (snapshot, raw_sha1.get(&candidate.source_path)) {
            (Some(snapshot), Some(sha1))
                if snapshot.kind == crate::dat::rename_apply::model::ObjectKind::RegularFile =>
            {
                entry.deferred_capture = Some(super::model::DeferredCapture {
                    snapshot,
                    expected_raw_sha1: Some(sha1.to_ascii_lowercase()),
                    single_archive: None,
                });
            }
            _ => {
                // The proposed name stays visible (display only: a Blocked
                // row is never applied), as every other blocked row's does.
                entry.status = OrganisationStatus::Blocked;
                entry.reason = Some(NEEDS_VERIFICATION_REASON.to_string());
            }
        }
    }
    entry
}

fn plan_entry_from(
    request: &OrganisationPlanRequest<'_>,
    candidate: &OrganisationCandidate,
    archives_asked: bool,
    source_identity: Option<crate::dat::rename_apply::model::ObjectIdentity>,
) -> OrganisationPlanEntry {
    let source_basename = candidate
        .source_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let object_kind = source_identity.as_ref().map(|identity| identity.kind);
    let mode = request.mode;

    let blocked = |reason: &str| OrganisationPlanEntry {
        source_identity: source_identity.clone(),
        catalogue_binding: None,
        disc_set: None,
        source_path: candidate.source_path.clone(),
        destination_path: PathBuf::new(),
        platform: None,
        platform_display_name: String::new(),
        platform_source: String::new(),
        slug: None,
        layout_folder: None,
        mode,
        content_classification: candidate.content_classification.clone(),
        original_metadata: candidate.original_metadata.clone(),
        status: OrganisationStatus::Blocked,
        reason: Some(reason.to_string()),
        deferred_capture: None,
        conflict: None,
    };

    let unsupported = |reason: &str, platform: Option<String>, display: &str, source: &str| {
        OrganisationPlanEntry {
            source_identity: source_identity.clone(),
            catalogue_binding: None,
            disc_set: None,
            source_path: candidate.source_path.clone(),
            destination_path: PathBuf::new(),
            platform,
            platform_display_name: display.to_string(),
            platform_source: source.to_string(),
            slug: None,
            layout_folder: None,
            mode,
            content_classification: candidate.content_classification.clone(),
            original_metadata: candidate.original_metadata.clone(),
            status: OrganisationStatus::Unsupported,
            reason: Some(reason.to_string()),
            deferred_capture: None,
            conflict: None,
        }
    };

    if request.content_policy == ContentSelectionPolicy::GamesOnly {
        let classification = candidate
            .content_classification
            .as_ref()
            .cloned()
            .unwrap_or_else(DatContentClassification::unknown);
        match request.content_policy.eligibility(&classification) {
            ContentEligibility::Selected => {}
            ContentEligibility::ExcludedNonGame => {
                return blocked(
                    "Games only does not select content confidently classified as non-game",
                );
            }
            ContentEligibility::NeedsReview => {
                return blocked(
                    "this entry's content classification is Unknown; Games only never organises it automatically",
                );
            }
        }
    }

    // Object kind decides mode eligibility (and whether the file may move at all).
    let kind = match object_kind {
        Some(kind) => kind,
        None => return blocked("the source file does not exist"),
    };
    use crate::dat::rename_apply::model::ObjectKind;
    match mode {
        OrganisationMode::MoveRealFile => {
            if kind != ObjectKind::RegularFile {
                let reason = if kind == ObjectKind::Symlink || kind == ObjectKind::BrokenSymlink {
                    "this is a shortcut, not a real file; use 'Advanced: reorganise existing \
                     symlinks' to reorganise the shortcut without touching its target"
                } else {
                    "this mode organises regular files only"
                };
                return blocked(reason);
            }
        }
        OrganisationMode::OrganiseSymlinkOnly => {
            if kind != ObjectKind::Symlink && kind != ObjectKind::BrokenSymlink {
                return blocked(
                    "this is a real file, not a shortcut; 'Advanced: reorganise existing symlinks' \
                     only reorganises shortcuts that already exist",
                );
            }
            // Owner policy 2026-11-22: the link is named from its target
            // game file; a broken, ambiguous or escaping link is refused.
            if let Err(reason) = super::link_target::existing_link_target(
                &candidate.source_path,
                request.link_target_roots,
            ) {
                return blocked(&reason);
            }
        }
        OrganisationMode::BuildLinkedLibrary => {
            // A linked library links regular files only: the original stays
            // put and the canonical destination becomes a new link. A source
            // that is itself a symlink would chain links, and directories are
            // out of scope for this slice.
            if kind != ObjectKind::RegularFile {
                return blocked(
                    "linked libraries link regular files only; this source is a shortcut or \
                     another object kind",
                );
            }
            if !candidate.source_path.is_absolute() {
                return blocked(
                    "the source path must be absolute so the created link can record its \
                     exact target",
                );
            }
        }
        OrganisationMode::RenameInPlace => {
            // Renaming an object in place preserves it; regular files and
            // symlink objects are both fine (the target is never touched).
            if kind == ObjectKind::Other {
                return blocked("the source is not a supported file object");
            }
        }
    }

    // Platform resolution gates the rest.
    let (platform, display_name, platform_source) = match &candidate.resolution {
        PlatformIdentityResolution::Unknown { .. } => {
            return match (request.unknown_folder, mode) {
                (Some(folder), OrganisationMode::MoveRealFile) => unknown_entry(
                    request,
                    candidate,
                    folder,
                    &source_basename,
                    source_identity,
                ),
                _ => blocked(NO_PLATFORM_REASON),
            };
        }
        PlatformIdentityResolution::Conflict { .. } => {
            return blocked(
                "the platform identity is in conflict (sources disagree); resolve it before \
                 organising",
            );
        }
        PlatformIdentityResolution::Resolved {
            platform,
            display_name,
            evidence,
            ..
        } => {
            let source_label = evidence
                .iter()
                .map(|item| item.source.label())
                .max()
                .unwrap_or("Inference");
            (
                platform.clone(),
                display_name.clone(),
                source_label.to_string(),
            )
        }
    };
    let platform = match crate::platform::platform_by_id(&platform) {
        Some(registry_platform) => registry_platform.id.to_string(),
        None => return blocked("the resolved platform is not in the canonical registry"),
    };

    // Generic organisation owns its own neutral layout identity: the
    // canonical platform's registered EmuWiz folder name (see
    // `platform::canonical_layout_folder`). No RomM import, cache or mapping
    // is consulted here - RomM slugs are authority only for the explicit
    // RomM-specific frontend-layout workflows. Rename-in-place has no
    // platform folder at all.
    let layout_folder = match mode {
        OrganisationMode::RenameInPlace => None,
        _ => match layout_folder_with(request.master_root, &platform, request.preferred_folders) {
            Ok(folder) => Some(folder),
            Err(reason) => return blocked(&reason),
        },
    };

    // Canonical filename: reuse the rename planner's derivation, never a
    // second filename engine. Extension mismatches are Unsupported. An
    // existing link's own name is its target game file's name, never the
    // link's current name (checked above).
    let own_name = match mode {
        OrganisationMode::OrganiseSymlinkOnly => {
            match super::link_target::existing_link_target_name(&candidate.source_path) {
                Ok(name) => name,
                Err(reason) => return blocked(&reason),
            }
        }
        _ => source_basename.clone(),
    };
    let rom_name = candidate.canonical_name.as_deref().unwrap_or(&own_name);
    let proposed_basename = match derive_proposed_basename(rom_name, &own_name) {
        crate::dat::rename_plan::DeriveOutcome::Ok(derived) => derived.proposed_basename,
        crate::dat::rename_plan::DeriveOutcome::Blocked(reason) => return blocked(&reason),
        crate::dat::rename_plan::DeriveOutcome::Unsupported(reason) => {
            return unsupported(&reason, Some(platform), &display_name, &platform_source);
        }
    };
    if !is_safe_basename(&proposed_basename) {
        return blocked("the canonical filename is not a safe single path component");
    }
    // A 7z or RAR keeps the file name it has (owner decision 26 Nov 2026):
    // moving it between folders is fine, giving it another name is not.
    if proposed_basename != source_basename
        && !(archives_asked && crate::dat::single_archive_rename::may_ask(&candidate.source_path))
        && let Some(why) = crate::dat::rename_policy::keeps_its_name_by_name(&candidate.source_path)
    {
        return unsupported(why, Some(platform), &display_name, &platform_source);
    }

    // Destination derivation. Rename-in-place stays in the source directory;
    // the move modes place the file under the master root's platform folder.
    let destination_path = match (&mode, &layout_folder) {
        (OrganisationMode::RenameInPlace, _) => candidate
            .source_path
            .parent()
            .map(|parent| parent.join(&proposed_basename))
            .unwrap_or_else(|| candidate.source_path.clone()),
        (_, Some(folder)) => request.master_root.join(folder).join(&proposed_basename),
        (_, None) => {
            return blocked("no canonical EmuWiz folder exists for this platform");
        }
    };

    if mode == OrganisationMode::OrganiseSymlinkOnly
        && let Err(reason) =
            super::link_target::moved_link_still_resolves(&candidate.source_path, &destination_path)
    {
        return blocked(&reason);
    }

    let already_organised = if candidate.source_path == destination_path {
        true
    } else if mode != OrganisationMode::RenameInPlace
        && let Some(name) = destination_path.file_name()
        && name == source_basename.as_str()
    {
        // Same name: already organised when the source already sits in the
        // canonical platform folder.
        layout_folder.as_deref().is_some_and(|folder| {
            candidate.source_path.parent() == Some(request.master_root.join(folder).as_path())
        })
    } else {
        false
    };

    OrganisationPlanEntry {
        source_identity: source_identity.clone(),
        catalogue_binding: None,
        disc_set: None,
        source_path: candidate.source_path.clone(),
        destination_path,
        platform: Some(platform),
        platform_display_name: display_name,
        platform_source,
        slug: None,
        layout_folder,
        mode,
        content_classification: candidate.content_classification.clone(),
        original_metadata: candidate.original_metadata.clone(),
        status: if already_organised {
            OrganisationStatus::AlreadyOrganised
        } else {
            OrganisationStatus::Suggested
        },
        reason: None,
        deferred_capture: None,
        conflict: None,
    }
}

/// A checked game with no identifiable platform, placed under the approved
/// Unknown folder with its name unchanged (provenance is the journal entry).
fn unknown_entry(
    request: &OrganisationPlanRequest<'_>,
    candidate: &OrganisationCandidate,
    folder: &Path,
    source_basename: &str,
    source_identity: Option<crate::dat::rename_apply::model::ObjectIdentity>,
) -> OrganisationPlanEntry {
    let safe_folder = !folder.as_os_str().is_empty()
        && folder.is_relative()
        && folder
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
    let target_dir = request.master_root.join(folder);
    let (status, destination_path, reason) = if !safe_folder || !is_safe_basename(source_basename) {
        (
            OrganisationStatus::Blocked,
            PathBuf::new(),
            Some("the Unknown folder or the file name is not a safe path".to_string()),
        )
    } else if candidate.source_path.parent() == Some(target_dir.as_path()) {
        (
            OrganisationStatus::AlreadyOrganised,
            candidate.source_path.clone(),
            None,
        )
    } else {
        (
            OrganisationStatus::Suggested,
            target_dir.join(source_basename),
            None,
        )
    };
    OrganisationPlanEntry {
        source_identity,
        catalogue_binding: None,
        disc_set: None,
        source_path: candidate.source_path.clone(),
        destination_path,
        platform: None,
        platform_display_name: "Unknown system".to_string(),
        platform_source: "Checked: no platform evidence".to_string(),
        slug: None,
        layout_folder: Some(folder.to_string_lossy().into_owned()),
        mode: request.mode,
        content_classification: candidate.content_classification.clone(),
        original_metadata: candidate.original_metadata.clone(),
        status,
        reason,
        deferred_capture: None,
        conflict: None,
    }
}

impl OrganisationPlanEntry {
    fn status_rank(&self) -> u8 {
        match self.status {
            OrganisationStatus::Suggested => 0,
            OrganisationStatus::AlreadyOrganised => 1,
            OrganisationStatus::Conflict => 2,
            OrganisationStatus::Blocked => 3,
            OrganisationStatus::Unsupported => 4,
        }
    }
}

/// Detects collisions across the batch and against the live destination
/// directory, and marks the affected entries as Conflict. Never auto-resolves.
/// Marks destination clashes as `Conflict`: two entries with the same
/// destination, or destinations differing only by ASCII case, and live
/// destinations that exist or have a case-only sibling on disk.
///
/// Same result as comparing every pair ([`detect_collisions_pairwise`]):
/// entries can only clash when their ASCII-lowercased destinations are equal,
/// so the pair loop runs within each such group, in the original index order
/// (a marked entry keeps its first reason, as before). Each destination
/// folder is listed once per plan instead of once per entry.
pub(crate) fn detect_collisions(master_root: &Path, entries: &mut [OrganisationPlanEntry]) {
    detect_collisions_with(master_root, entries, &mut FolderNames::default());
}

/// Destination folders' names as listed during one check (lowercased name
/// -> names; `None` when the folder could not be listed). Never kept beyond
/// the call that builds it.
#[derive(Default)]
pub(crate) struct FolderNames {
    folders: std::collections::HashMap<PathBuf, super::run_cache::FolderListing>,
}

/// Plans every candidate on its own, exactly as a one-candidate
/// [`build_organisation_plan`] would (no collision checks between them), but
/// lists each destination folder once for the whole call. Used by the Apply
/// revalidation, which checks each entry independently.
pub(crate) fn plan_each_candidate_alone_with(
    request: &OrganisationPlanRequest<'_>,
    capture: SourceCapture<'_>,
) -> Vec<OrganisationPlanEntry> {
    let mut folders = FolderNames::default();
    request
        .candidates
        .iter()
        .map(|candidate| {
            let mut entry = [plan_entry_with(request, candidate, capture)];
            detect_collisions_with(request.master_root, &mut entry, &mut folders);
            let [entry] = entry;
            entry
        })
        .collect()
}

fn detect_collisions_with(
    master_root: &Path,
    entries: &mut [OrganisationPlanEntry],
    folders: &mut FolderNames,
) {
    let count = entries.len();
    let mut groups: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.destination_path.as_os_str().is_empty() {
            continue;
        }
        let key = entry
            .destination_path
            .to_string_lossy()
            .to_ascii_lowercase();
        groups.entry(key).or_default().push(index);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().filter(|g| g.len() > 1).collect();
    groups.sort();
    for group in &groups {
        for (position, &left_index) in group.iter().enumerate() {
            if !matches!(
                entries[left_index].status,
                OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
            ) {
                continue;
            }
            let left_destination = entries[left_index]
                .destination_path
                .to_string_lossy()
                .into_owned();
            for &right_index in &group[position + 1..] {
                let right = &entries[right_index];
                if !matches!(
                    right.status,
                    OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
                ) {
                    continue;
                }
                let right_destination = right.destination_path.to_string_lossy().into_owned();
                if left_destination == right_destination {
                    mark_conflict(
                        entries,
                        left_index,
                        super::model::ConflictKind::SameNameInPlan,
                        "two games would get the same name in this folder",
                    );
                    mark_conflict(
                        entries,
                        right_index,
                        super::model::ConflictKind::SameNameInPlan,
                        "two games would get the same name in this folder",
                    );
                }
                if left_destination.eq_ignore_ascii_case(&right_destination)
                    && left_destination != right_destination
                {
                    mark_conflict(
                        entries,
                        left_index,
                        super::model::ConflictKind::CaseOnlyInPlan,
                        "two games would get names that differ only in capital letters",
                    );
                    mark_conflict(
                        entries,
                        right_index,
                        super::model::ConflictKind::CaseOnlyInPlan,
                        "two games would get names that differ only in capital letters",
                    );
                }
            }
        }
    }

    // Live destination: occupied, or a case-only sibling. Read-only; each
    // destination folder's names are read once per call (see FolderNames).
    for index in 0..count {
        if entries[index].destination_path.as_os_str().is_empty() {
            continue;
        }
        // Only a row that would change a file is checked against the live
        // folder: a held-back row (needs verification, blocked, unsupported)
        // keeps its own reason, never a conflict it cannot cause.
        if entries[index].status != OrganisationStatus::Suggested {
            continue;
        }
        // Linked-library destinations are classified by their exact object
        // state rather than by bare existence: an identical link is a no-op
        // ("already present"), anything else occupying the name is a conflict.
        // Nothing is ever auto-replaced.
        if entries[index].mode == OrganisationMode::BuildLinkedLibrary {
            match std::fs::symlink_metadata(&entries[index].destination_path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target = std::fs::read_link(&entries[index].destination_path).ok();
                    if target.as_deref() == Some(entries[index].source_path.as_path()) {
                        entries[index].status = OrganisationStatus::AlreadyOrganised;
                        entries[index].reason =
                            Some("already linked to this exact file; nothing to do".to_string());
                    } else {
                        mark_conflict(
                            entries,
                            index,
                            super::model::ConflictKind::DestinationExists,
                            "a different link already occupies the destination; nothing is \
                             replaced",
                        );
                    }
                    continue;
                }
                Ok(_) => {
                    mark_conflict(
                        entries,
                        index,
                        super::model::ConflictKind::DestinationExists,
                        "the destination exists and is not a link; nothing is ever replaced",
                    );
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {}
            }
        }
        if std::fs::symlink_metadata(&entries[index].destination_path).is_ok() {
            let reason = if entries[index].mode == OrganisationMode::OrganiseSymlinkOnly {
                super::link_target::occupied_destination_reason(
                    &entries[index].source_path,
                    &entries[index].destination_path,
                )
            } else {
                DESTINATION_EXISTS
            };
            mark_conflict(
                entries,
                index,
                super::model::ConflictKind::DestinationExists,
                reason,
            );
            continue;
        }
        let Some(parent) = entries[index].destination_path.parent() else {
            continue;
        };
        let file_name = entries[index]
            .destination_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file_name.is_empty() {
            continue;
        }
        let names = folders
            .folders
            .entry(parent.to_path_buf())
            // Planning one game at a time (a preview) shares the scope's
            // listing instead of reading the folder once per game.
            .or_insert_with(|| super::run_cache::folder_names(parent));
        if let Some(names) = names {
            let own = own_name_in(&entries[index], parent);
            let existing = names
                .get(&file_name.to_ascii_lowercase())
                .and_then(|same| {
                    same.iter()
                        .find(|name| **name != file_name && Some(*name) != own.as_ref())
                })
                .filter(|_| crate::dat::rename_apply::preflight::folder_ignores_case(parent))
                .cloned();
            if let Some(existing) = existing {
                mark_conflict(
                    entries,
                    index,
                    super::model::ConflictKind::CaseOnlyExists,
                    &differs_in_capitals(file_name, existing),
                );
            }
        }
    }

    let _ = master_root;
}

/// The original all-pairs version, kept to prove [`detect_collisions`]
/// marks exactly the same entries with exactly the same reasons.
#[cfg(test)]
pub(crate) fn detect_collisions_pairwise(
    master_root: &Path,
    entries: &mut [OrganisationPlanEntry],
) {
    let count = entries.len();
    // Exact duplicates and case-only duplicates across the batch.
    for left_index in 0..count {
        if entries[left_index].destination_path.as_os_str().is_empty() {
            continue;
        }
        if !matches!(
            entries[left_index].status,
            OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
        ) {
            continue;
        }
        let left_destination = entries[left_index]
            .destination_path
            .to_string_lossy()
            .into_owned();
        for right_index in (left_index + 1)..count {
            let right = &entries[right_index];
            if right.destination_path.as_os_str().is_empty() {
                continue;
            }
            if !matches!(
                right.status,
                OrganisationStatus::Suggested | OrganisationStatus::AlreadyOrganised
            ) {
                continue;
            }
            let right_destination = right.destination_path.to_string_lossy().into_owned();
            if left_destination == right_destination {
                mark_conflict(
                    entries,
                    left_index,
                    super::model::ConflictKind::SameNameInPlan,
                    "two games would get the same name in this folder",
                );
                mark_conflict(
                    entries,
                    right_index,
                    super::model::ConflictKind::SameNameInPlan,
                    "two games would get the same name in this folder",
                );
            }
            if left_destination.eq_ignore_ascii_case(&right_destination)
                && left_destination != right_destination
            {
                mark_conflict(
                    entries,
                    left_index,
                    super::model::ConflictKind::CaseOnlyInPlan,
                    "two games would get names that differ only in capital letters",
                );
                mark_conflict(
                    entries,
                    right_index,
                    super::model::ConflictKind::CaseOnlyInPlan,
                    "two games would get names that differ only in capital letters",
                );
            }
        }
    }

    // Live destination: occupied, or a case-only sibling. Read-only.
    for index in 0..count {
        if entries[index].destination_path.as_os_str().is_empty() {
            continue;
        }
        // Only a row that would change a file is checked against the live
        // folder: a held-back row (needs verification, blocked, unsupported)
        // keeps its own reason, never a conflict it cannot cause.
        if entries[index].status != OrganisationStatus::Suggested {
            continue;
        }
        // Linked-library destinations are classified by their exact object
        // state rather than by bare existence: an identical link is a no-op
        // ("already present"), anything else occupying the name is a conflict.
        // Nothing is ever auto-replaced.
        if entries[index].mode == OrganisationMode::BuildLinkedLibrary {
            match std::fs::symlink_metadata(&entries[index].destination_path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target = std::fs::read_link(&entries[index].destination_path).ok();
                    if target.as_deref() == Some(entries[index].source_path.as_path()) {
                        entries[index].status = OrganisationStatus::AlreadyOrganised;
                        entries[index].reason =
                            Some("already linked to this exact file; nothing to do".to_string());
                    } else {
                        mark_conflict(
                            entries,
                            index,
                            super::model::ConflictKind::DestinationExists,
                            "a different link already occupies the destination; nothing is \
                             replaced",
                        );
                    }
                    continue;
                }
                Ok(_) => {
                    mark_conflict(
                        entries,
                        index,
                        super::model::ConflictKind::DestinationExists,
                        "the destination exists and is not a link; nothing is ever replaced",
                    );
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {}
            }
        }
        if std::fs::symlink_metadata(&entries[index].destination_path).is_ok() {
            let reason = if entries[index].mode == OrganisationMode::OrganiseSymlinkOnly {
                super::link_target::occupied_destination_reason(
                    &entries[index].source_path,
                    &entries[index].destination_path,
                )
            } else {
                DESTINATION_EXISTS
            };
            mark_conflict(
                entries,
                index,
                super::model::ConflictKind::DestinationExists,
                reason,
            );
            continue;
        }
        let Some(parent) = entries[index].destination_path.parent() else {
            continue;
        };
        let file_name = entries[index]
            .destination_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file_name.is_empty() {
            continue;
        }
        if crate::dat::rename_apply::preflight::folder_ignores_case(parent)
            && let Ok(dir_entries) = std::fs::read_dir(parent)
        {
            let own = own_name_in(&entries[index], parent);
            let existing = dir_entries.flatten().find_map(|dir_entry| {
                let name = dir_entry.file_name().to_string_lossy().into_owned();
                (name.eq_ignore_ascii_case(&file_name)
                    && name != file_name
                    && Some(&name) != own.as_ref())
                .then_some(name)
            });
            if let Some(existing) = existing {
                mark_conflict(
                    entries,
                    index,
                    super::model::ConflictKind::CaseOnlyExists,
                    &differs_in_capitals(file_name, existing),
                );
            }
        }
    }

    let _ = master_root;
}

/// The reason for a new name that differs from a file already there only in
/// capital letters: the same words before a rename and during one.
fn differs_in_capitals(wanted: String, existing: String) -> String {
    crate::dat::rename_apply::preflight::PreflightFailure::DestinationCaseCollision {
        wanted,
        existing,
    }
    .reason()
}

/// The source file's own name when it sits in `folder`: a case-only rename
/// (`Futago-Jima` → `Futago-jima`) must not conflict with the file itself.
/// Another file that differs only by case still does.
fn own_name_in(entry: &OrganisationPlanEntry, folder: &Path) -> Option<String> {
    (entry.source_path.parent() == Some(folder))
        .then(|| entry.source_path.file_name())
        .flatten()
        .map(|name| name.to_string_lossy().into_owned())
}

fn mark_conflict(
    entries: &mut [OrganisationPlanEntry],
    index: usize,
    kind: super::model::ConflictKind,
    reason: &str,
) {
    let entry = &mut entries[index];
    if entry.status == OrganisationStatus::Conflict {
        return;
    }
    entry.status = OrganisationStatus::Conflict;
    entry.reason = Some(reason.to_string());
    entry.conflict = Some(kind);
}

/// Whether `name` can be used unchanged as a link name: a safe single path
/// component that the name derivation keeps exactly as it is.
pub(crate) fn is_usable_link_basename(name: &str) -> bool {
    is_safe_basename(name)
        && matches!(
            derive_proposed_basename(name, name),
            crate::dat::rename_plan::DeriveOutcome::Ok(ref derived) if derived.proposed_basename == name
        )
}

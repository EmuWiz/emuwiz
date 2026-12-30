//! Building a read-only rename plan from an already-completed audit.
//!
//! [`build_rename_plan`] turns a [`DatAuditOutcome`] into a [`RenamePlan`]
//! without re-scanning the library, re-parsing DATs, or hashing anything. Its
//! only filesystem access is a `symlink_metadata` per verified source file to
//! classify the object (regular file, symlink, broken symlink) - the sibling
//! index used for collision detection is derived from the audit's own file
//! list, so there is no second scan.
//!
//! Nothing in this module writes to disk, and the plan it produces can never
//! be applied by anything in this PR.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dat::archive::{ArchiveMemberStatus, ArchivePassCompletion};
use crate::dat::audit::{AuditEntry, AuditVerdict};
use crate::dat::classification::{
    ContentEligibility, DatContentClassification, DatOriginalMetadata,
};
use crate::dat::model::DatEcosystem;
use crate::dat::rename_plan::collisions::{
    DirSiblings, detect_duplicate_sources, detect_proposal_collisions, detect_target_collision,
};
use crate::dat::rename_plan::derive::{
    DeriveOutcome, derive_outer_archive_basename, derive_proposed_basename,
};
use crate::dat::rename_plan::model::{
    ProposalState, RenamePlan, RenamePlanCounts, RenameProposal, SourceObjectKind,
};
use crate::dat::set::{SetResolution, SetState};
use crate::dat::sources::audit_run::{
    DatArchiveAudit, DatArchiveMemberAudit, DatAuditEvidenceSource, DatAuditOutcome,
    DatContentMatch, DatPolicyNote, safe_archive_member_name,
};

/// The identity a plan is built for. `generation` lets a caller reject a plan
/// built for a stale audit generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenamePlanContext {
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenamePlanError {
    Cancelled,
}

impl std::fmt::Display for RenamePlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "the rename plan build was cancelled"),
        }
    }
}

impl std::error::Error for RenamePlanError {}

/// Whether a plan belongs to `current_generation`. A caller must discard a
/// plan for which this returns `false`, so a stale plan can never replace a
/// newer one.
pub fn plan_matches_generation(plan: &RenamePlan, current_generation: u64) -> bool {
    plan.generation == current_generation
}

/// Builds a read-only rename plan from an audit outcome.
pub fn build_rename_plan(
    outcome: &DatAuditOutcome,
    context: &RenamePlanContext,
    cancel: &AtomicBool,
) -> Result<RenamePlan, RenamePlanError> {
    if cancelled(cancel) {
        return Err(RenamePlanError::Cancelled);
    }

    let notes_by_path: HashMap<&str, &DatPolicyNote> = outcome
        .policy
        .as_ref()
        .map(|policy| {
            policy
                .notes
                .iter()
                .map(|note| (note.local_path.as_str(), note))
                .collect()
        })
        .unwrap_or_default();
    let content_by_path: HashMap<&str, &DatContentMatch> = outcome
        .content
        .matches
        .iter()
        .map(|note| (note.local_path.as_str(), note))
        .collect();
    let evidence_by_path: HashMap<&str, Vec<&DatAuditEvidenceSource>> = outcome
        .evidence_sources
        .iter()
        .fold(HashMap::new(), |mut by_path, evidence| {
            by_path
                .entry(evidence.local_path.as_str())
                .or_default()
                .push(evidence);
            by_path
        });

    // The sibling index comes from the audit's own file list: every walked
    // file is in `report.entries`, so no second scan is needed to answer
    // "does this proposed name already exist here?".
    let mut siblings_by_parent: HashMap<PathBuf, DirSiblings> = HashMap::new();
    for entry in &outcome.report.entries {
        let path = Path::new(&entry.local_path);
        let Some(parent) = path.parent() else {
            continue;
        };
        let siblings = siblings_by_parent.entry(parent.to_path_buf()).or_default();
        siblings.names.insert(entry.local_filename.clone());
        siblings
            .names_lower
            .insert(entry.local_filename.to_ascii_lowercase());
    }

    let platform_display = outcome
        .platform
        .as_deref()
        .map(crate::platform::display_name_for)
        .map(str::to_string);
    let proposal_context = ProposalContext {
        content_policy: outcome.content.selection,
        platform: outcome.platform.as_deref(),
        platform_display: platform_display.as_deref(),
        source_id: &outcome.source_id,
        source_display_name: &outcome.source_display_name,
    };

    let mut proposals: Vec<RenameProposal> = Vec::new();
    let mut verified_total = 0usize;
    for entry in &outcome.report.entries {
        if cancelled(cancel) {
            return Err(RenamePlanError::Cancelled);
        }
        if !matches!(
            entry.verdict,
            AuditVerdict::Exact { .. } | AuditVerdict::ExactMultipleCandidates { .. }
        ) {
            // Weak evidence (CRC32, filename-only) is never promoted: only
            // cryptographic-hash matches produce proposals.
            continue;
        }
        verified_total += 1;
        let note = notes_by_path.get(entry.local_path.as_str()).copied();
        let content = content_by_path.get(entry.local_path.as_str()).copied();
        let source_path = Path::new(&entry.local_path);
        match classify_object(source_path) {
            Some(object_kind) => {
                let mut proposal =
                    derive_proposal(entry, note, content, &proposal_context, object_kind);
                if let Some(evidence) = evidence_by_path.get(entry.local_path.as_str()) {
                    apply_combined_provenance(&mut proposal, evidence);
                }
                // Bind the proposal to the file the audit actually hashed. The
                // fingerprint was taken around the hashing read; a proposal
                // for a file that later changes is refused at apply, not
                // re-bound to whatever is at the path then.
                proposal.audited_fingerprint = outcome
                    .known_hashes
                    .get(entry.local_path.as_str())
                    .and_then(|hashes| hashes.fingerprint.clone());
                // S03-05: say plainly when the match needed a header ignored.
                if let Some(header_match) = outcome
                    .known_hashes
                    .get(entry.local_path.as_str())
                    .and_then(|hashes| hashes.header_removal.as_ref())
                {
                    proposal.verdict_label = format!(
                        "Exact ({})",
                        crate::dat::header_match::MATCHED_AFTER_HEADER_REMOVAL.to_ascii_lowercase()
                    );
                    proposal.explanations.push(header_match.explanation());
                }
                proposals.push(proposal);
            }
            None => proposals.push(blocked_missing_source(
                entry,
                note,
                content,
                &proposal_context,
            )),
        }
    }

    // Outer .zip/.7z archive proposals, from Stage 1 set-completeness
    // evidence rather than a per-file DAT match - see
    // `derive_outer_archive_proposals`'s own doc for the eligibility rules.
    // Pushed into the same `proposals` list *before* collision detection
    // runs, so the existing collision machinery below covers archive-vs-
    // archive and archive-vs-loose-file collisions for free, exactly as it
    // already does between two loose-file proposals.
    proposals.extend(derive_outer_archive_proposals(
        &outcome.archives,
        &outcome.sets,
        &proposal_context,
    ));
    proposals.extend(derive_combined_archive_proposals(
        &outcome.archives,
        &proposal_context,
    ));

    // A MAME software list verifies a file, but its entries are short codes
    // ("barb2"), never file names: it proposes no rename. In a run of several
    // catalogues each file is judged by the catalogues that matched it: when
    // only software lists gave the proposed name, nothing is proposed; when
    // another catalogue gave it, that one names the file.
    let mut matched_by: HashMap<std::path::PathBuf, Vec<(&str, Option<DatEcosystem>)>> =
        HashMap::new();
    for evidence in &outcome.evidence_sources {
        matched_by
            .entry(std::path::PathBuf::from(&evidence.local_path))
            .or_default()
            .push((evidence.game_name.as_str(), evidence.catalogue_ecosystem));
    }
    for archive in &outcome.archives {
        if let Some(identity) = &archive.combined_identity {
            for evidence in &identity.evidence_sources {
                matched_by
                    .entry(archive.archive_path.clone())
                    .or_default()
                    .push((evidence.game_name.as_str(), evidence.catalogue_ecosystem));
            }
        }
    }
    for proposal in &mut proposals {
        if !matches!(
            proposal.state,
            ProposalState::Suggested | ProposalState::AlreadyCanonical
        ) {
            continue;
        }
        let list_only = match matched_by.get(&proposal.source_path) {
            Some(sources) if !sources.is_empty() => {
                let own: Vec<_> = sources
                    .iter()
                    .filter(|(game, _)| Some(*game) == proposal.game_name.as_deref())
                    .collect();
                let judged = if own.is_empty() {
                    sources.iter().collect()
                } else {
                    own
                };
                judged
                    .iter()
                    .all(|(_, ecosystem)| crate::database::names_games_by_short_code(*ecosystem))
            }
            _ => crate::database::names_games_by_short_code(outcome.catalogue_ecosystem),
        };
        if list_only {
            proposal.state = ProposalState::Blocked;
            proposal.proposed_basename = None;
            proposal.actionable = false;
            proposal
                .blockers
                .push(crate::database::SOFTWARE_LIST_NAMES_NO_FILE.to_string());
        }
    }

    detect_target_collisions(&mut proposals, &siblings_by_parent);
    detect_proposal_collisions(&mut proposals);
    detect_duplicate_sources(&mut proposals);

    // Deterministic ordering, independent of input order.
    proposals.sort_by(|a, b| {
        a.source_path
            .cmp(&b.source_path)
            .then_with(|| a.proposed_basename.cmp(&b.proposed_basename))
    });

    let counts = RenamePlanCounts::from_proposals(&proposals);

    Ok(RenamePlan {
        generation: context.generation,
        source_id: outcome.source_id.clone(),
        source_display_name: outcome.source_display_name.clone(),
        scan_root: outcome.scan_root.clone(),
        platform: outcome.platform.clone(),
        platform_display,
        content_policy: outcome.content.selection,
        classifier_version: crate::dat::classification::CLASSIFIER_VERSION.to_string(),
        proposals,
        counts,
        audited_total: outcome.report.summary.total,
        verified_total,
        truncated: outcome.truncated,
    })
}

/// Replaces the virtual aggregate source label with the exact agreeing source
/// labels when a plan came from a combined audit.  The transaction engine does
/// not grant authority from these display fields; they are provenance for the
/// user reviewing a proposal.
fn apply_combined_provenance(proposal: &mut RenameProposal, evidence: &[&DatAuditEvidenceSource]) {
    let mut source_ids = Vec::new();
    let mut source_labels = Vec::new();
    for item in evidence {
        if !source_ids.iter().any(|value| value == &item.source_id) {
            source_ids.push(item.source_id.clone());
        }
        if !source_labels
            .iter()
            .any(|value| value == &item.source_display_name)
        {
            source_labels.push(item.source_display_name.clone());
        }
    }
    if !source_ids.is_empty() {
        proposal.source_id = source_ids.join(" + ");
        proposal.source_display_name = source_labels.join(" + ");
    }
}

/// Classifies a source path without following any link. `None` means the path
/// can no longer be inspected (it is gone or unreadable).
fn classify_object(path: &Path) -> Option<SourceObjectKind> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        // Does the target resolve? `metadata` follows the link; a broken link
        // fails here.
        if std::fs::metadata(path).is_ok() {
            Some(SourceObjectKind::Symlink)
        } else {
            Some(SourceObjectKind::BrokenSymlink)
        }
    } else {
        Some(SourceObjectKind::RegularFile)
    }
}

struct ProposalContext<'a> {
    content_policy: crate::dat::classification::ContentSelectionPolicy,
    platform: Option<&'a str>,
    platform_display: Option<&'a str>,
    source_id: &'a str,
    source_display_name: &'a str,
}

/// Derives one proposal from a verified audit entry, its policy resolution
/// (when it has one), and the source's filesystem classification. Pure: no
/// filesystem access beyond the caller-supplied `object_kind`.
fn derive_proposal(
    entry: &AuditEntry,
    note: Option<&DatPolicyNote>,
    content_match: Option<&DatContentMatch>,
    context: &ProposalContext<'_>,
    object_kind: SourceObjectKind,
) -> RenameProposal {
    let current_basename = entry.local_filename.clone();
    let verdict_label = entry.verdict.label().to_string();
    let match_confident = entry.verdict.is_confident();

    // The verified match: a single `Exact` verdict, or the policy's winner
    // among `ExactMultipleCandidates`.
    let (game_name, rom_name, explanations, ambiguity_reason) = match &entry.verdict {
        AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        } => (
            Some(game_name.clone()),
            Some(rom_name.clone()),
            Vec::new(),
            None,
        ),
        AuditVerdict::ExactMultipleCandidates { .. } => match note {
            Some(note) if note.resolution.decided => {
                let winner = &note.resolution.entries[note.resolution.winner_index.unwrap_or(0)];
                (
                    Some(winner.candidate.game_name.clone()),
                    Some(winner.candidate.rom_name.clone()),
                    note.resolution.explanations.clone(),
                    None,
                )
            }
            Some(note) => (
                None,
                None,
                note.resolution.explanations.clone(),
                note.resolution.ambiguity_reason.clone(),
            ),
            None => (
                None,
                None,
                Vec::new(),
                Some(
                    "the audit reported several verified candidates but no policy resolution was \
                     available"
                        .to_string(),
                ),
            ),
        },
        _ => (None, None, Vec::new(), None),
    };

    let mut state = ProposalState::Suggested;
    let mut blockers: Vec<String> = Vec::new();
    let mut proposed_basename: Option<String> = None;
    let mut extension_status = None;
    let mut sanitisation_notes: Vec<String> = Vec::new();
    let content_candidate =
        game_name
            .as_deref()
            .zip(rom_name.as_deref())
            .and_then(|(game_name, rom_name)| {
                content_match.and_then(|matched| {
                    matched.candidates.iter().find(|candidate| {
                        candidate.game_name == game_name && candidate.rom_name == rom_name
                    })
                })
            });
    let content_classification = content_candidate
        .map(|candidate| candidate.classification.clone())
        .unwrap_or_else(DatContentClassification::unknown);
    let original_metadata = content_candidate
        .map(|candidate| candidate.original_metadata.clone())
        .unwrap_or_else(DatOriginalMetadata::default);

    match object_kind {
        SourceObjectKind::Symlink => {
            state = ProposalState::Unsupported;
            blockers.push(
                "the source is a symlink; renaming a link is not supported yet - a future stage \
                 would rename the link itself, never its target"
                    .to_string(),
            );
        }
        SourceObjectKind::BrokenSymlink => {
            state = ProposalState::Unsupported;
            blockers.push(
                "the source is a broken symlink; planning cannot verify what a rename would move"
                    .to_string(),
            );
        }
        SourceObjectKind::RegularFile => {}
    }

    if state == ProposalState::Suggested && ambiguity_reason.is_none() {
        match context.content_policy.eligibility(&content_classification) {
            ContentEligibility::Selected => {}
            ContentEligibility::ExcludedNonGame => {
                state = ProposalState::ExcludedByContentPolicy;
                blockers.push(
                    "Games only does not select content confidently classified as non-game"
                        .to_string(),
                );
            }
            ContentEligibility::NeedsReview => {
                state = ProposalState::UnclassifiedContent;
                blockers.push(
                    "this entry's content classification is Unknown; Games only never renames it automatically"
                        .to_string(),
                );
            }
        }
    }

    if state == ProposalState::Suggested {
        if ambiguity_reason.is_some() {
            state = ProposalState::Ambiguous;
        } else if let Some(rom) = &rom_name {
            match derive_proposed_basename(rom, &current_basename) {
                DeriveOutcome::Ok(derived) => {
                    extension_status = Some(derived.extension_status);
                    sanitisation_notes = derived.sanitisation_notes;
                    if derived.proposed_basename == current_basename {
                        state = ProposalState::AlreadyCanonical;
                    } else {
                        proposed_basename = Some(derived.proposed_basename);
                    }
                }
                DeriveOutcome::Blocked(reason) => {
                    state = ProposalState::Blocked;
                    blockers.push(reason);
                }
                DeriveOutcome::Unsupported(reason) => {
                    state = ProposalState::Unsupported;
                    blockers.push(reason);
                }
            }
        } else {
            state = ProposalState::Blocked;
            blockers.push("no matched catalogue ROM name is available".to_string());
        }
    }

    // A 7z or RAR keeps its file name (owner decision 26 Nov 2026). Only a
    // row that would really change the name is refused: one already named
    // right stays "correct".
    if proposed_basename.is_some()
        && let Some(why) = crate::dat::rename_policy::keeps_its_name_by_name_for(
            Path::new(&entry.local_path),
            context.platform,
        )
    {
        state = ProposalState::Unsupported;
        proposed_basename = None;
        blockers.push(why.to_string());
    }

    RenameProposal {
        source_path: entry.local_path.clone().into(),
        current_basename,
        proposed_basename,
        platform: context.platform.map(str::to_string),
        platform_display: context.platform_display.map(str::to_string),
        source_id: context.source_id.to_string(),
        source_display_name: context.source_display_name.to_string(),
        game_name,
        rom_name,
        verdict_label,
        match_confident,
        explanations,
        content_policy: context.content_policy,
        content_classification,
        original_metadata,
        state,
        object_kind,
        ambiguity_reason,
        collision: None,
        blockers,
        extension_status,
        sanitisation_notes,
        actionable: state == ProposalState::Suggested,
        audited_identity: None,
        audited_fingerprint: None,
        is_outer_archive: false,
    }
}

/// A proposal for a verified entry whose source file has disappeared since the
/// audit ran.
fn blocked_missing_source(
    entry: &AuditEntry,
    note: Option<&DatPolicyNote>,
    content_match: Option<&DatContentMatch>,
    context: &ProposalContext<'_>,
) -> RenameProposal {
    let mut proposal = derive_proposal(
        entry,
        note,
        content_match,
        context,
        SourceObjectKind::RegularFile,
    );
    proposal.state = ProposalState::Blocked;
    proposal.proposed_basename = None;
    proposal.actionable = false;
    proposal.blockers.push(
        "the source file is no longer present on disk; its plan cannot be verified".to_string(),
    );
    proposal
}

/// Derives proposals for renaming outer `.zip`/`.7z` archives as a whole,
/// from Stage 1 set-completeness evidence (`dat::set`) rather than a
/// per-file DAT match.
///
/// A proposal is derived for an archive only when every condition holds:
///
/// - the archive's own pass was `Complete` - re-verified here directly from
///   [`DatArchiveAudit::completion`], not merely inferred from a
///   [`SetState`] (a set can only ever *reach* `Complete` when its pass was
///   complete, per `dat::set`'s own R8, but this function does not trust
///   that transitively - a partial pass always refuses, independent of
///   whatever state happened to come out of it);
/// - `outcome.sets` contains **exactly one** [`SetResolution`] naming this
///   archive - zero means nothing was verified for it at all (R1), and more
///   than one means a mixed or multi-set archive; neither can be safely
///   named from a single set identity, so both refuse;
/// - that one resolution's `state` is [`SetState::Complete`] - `Incomplete`,
///   `BadMetadata`, and every `NeedsReview` reason (ambiguous attribution,
///   unsupported parser/model provenance, partial pass, duplicate game
///   name, duplicate archive evidence) all refuse;
/// - the archive's path extension is `.zip`, `.7z`, or `.rar`
///   (case-insensitive) - the formats [`crate::dat::archive`] produces
///   evidence for. RAR's `Complete` guarantee is at least as strong as
///   ZIP/7z's here: every member that reached `HashComplete` did so through
///   the fd-pinned provider's full success contract (relist agreement, exit
///   0, exact size, strong-hash match), and any member that could not be
///   verified that way (`NotVerified`, `Corrupt`, a refused limit, or a
///   backend/consistency failure) keeps the archive - and therefore every
///   [`SetResolution`] naming it - out of `Complete` in the first place (see
///   `dat::archive::rar`'s `verify_all`).
///
/// The canonical name is always `resolution.identity.game_name` - the DAT
/// set/game name - **never** the archive's current filename and never an
/// archive member's name; this function never reads `archive.members` for
/// naming purposes, only to have located `resolution` at all.
///
/// This renames the outer archive pathname only. Nothing here opens the
/// archive, reads its contents, or has any way to rename a member inside
/// it - the return type is the same [`RenameProposal`] a loose file gets,
/// applied by the same executor that already refuses everything but a
/// plain filesystem rename of a regular file.
fn derive_outer_archive_proposals(
    archives: &[DatArchiveAudit],
    sets: &[SetResolution],
    context: &ProposalContext<'_>,
) -> Vec<RenameProposal> {
    let mut resolutions_by_archive: HashMap<&Path, Vec<&SetResolution>> = HashMap::new();
    for resolution in sets {
        resolutions_by_archive
            .entry(resolution.archive_path.as_path())
            .or_default()
            .push(resolution);
    }

    let mut proposals = Vec::new();
    for archive in archives {
        if !matches!(archive.completion, ArchivePassCompletion::Complete) {
            // Partial archive pass: never a proposal, regardless of what any
            // individual SetResolution's state happens to say.
            continue;
        }
        let is_supported_archive_extension = archive
            .archive_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("zip")
                    || extension.eq_ignore_ascii_case("7z")
                    || extension.eq_ignore_ascii_case("rar")
            });
        if !is_supported_archive_extension {
            continue;
        }
        let Some(resolutions) = resolutions_by_archive.get(archive.archive_path.as_path()) else {
            // R1: nothing in this archive was ever verified against the DAT.
            continue;
        };
        let [resolution] = resolutions.as_slice() else {
            // Zero is unreachable here (the map entry would not exist), so
            // this is always "more than one" - a mixed or multi-set archive.
            continue;
        };
        if resolution.state != SetState::Complete {
            continue;
        }
        if resolution.identity.source_id != context.source_id {
            continue;
        }
        if !archive_exactly_matches_set(archive, resolution) {
            continue;
        }
        let Some(audited_identity) = archive.outer_identity.as_ref() else {
            continue;
        };
        let current_identity = crate::dat::rename_apply::capture_identity(&archive.archive_path);
        if !current_identity.as_ref().is_ok_and(|current| {
            crate::dat::rename_apply::identity_matches(audited_identity, current)
        }) {
            continue;
        }

        let Some(current_basename) = archive
            .archive_path
            .file_name()
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        let Some(object_kind) = classify_object(&archive.archive_path) else {
            // The archive is no longer present on disk since the audit ran.
            continue;
        };

        let mut state = ProposalState::Suggested;
        let mut blockers: Vec<String> = Vec::new();
        let mut proposed_basename: Option<String> = None;
        let mut extension_status = None;
        let mut sanitisation_notes: Vec<String> = Vec::new();

        match object_kind {
            SourceObjectKind::Symlink => {
                state = ProposalState::Unsupported;
                blockers.push(
                    "the source is a symlink; renaming a link is not supported yet - a future \
                     stage would rename the link itself, never its target"
                        .to_string(),
                );
            }
            SourceObjectKind::BrokenSymlink => {
                state = ProposalState::Unsupported;
                blockers.push(
                    "the source is a broken symlink; planning cannot verify what a rename would \
                     move"
                        .to_string(),
                );
            }
            SourceObjectKind::RegularFile => {}
        }

        if state == ProposalState::Suggested {
            match derive_outer_archive_basename(&resolution.identity.game_name, current_basename) {
                DeriveOutcome::Ok(derived) => {
                    extension_status = Some(derived.extension_status);
                    sanitisation_notes = derived.sanitisation_notes;
                    if derived.proposed_basename == current_basename {
                        state = ProposalState::AlreadyCanonical;
                    } else {
                        proposed_basename = Some(derived.proposed_basename);
                    }
                }
                DeriveOutcome::Blocked(reason) => {
                    state = ProposalState::Blocked;
                    blockers.push(reason);
                }
                DeriveOutcome::Unsupported(reason) => {
                    state = ProposalState::Unsupported;
                    blockers.push(reason);
                }
            }
        }

        // A 7z or RAR keeps its file name (owner decision 26 Nov 2026); the row
        // stays visible and counted. One already named right stays "correct".
        if proposed_basename.is_some()
            && let Some(why) = crate::dat::rename_policy::keeps_its_name_by_name_for(
                &archive.archive_path,
                context.platform,
            )
        {
            state = ProposalState::Unsupported;
            proposed_basename = None;
            blockers.push(why.to_string());
        }

        proposals.push(RenameProposal {
            source_path: archive.archive_path.clone(),
            current_basename: current_basename.to_string(),
            proposed_basename,
            platform: context.platform.map(str::to_string),
            platform_display: context.platform_display.map(str::to_string),
            source_id: context.source_id.to_string(),
            source_display_name: context.source_display_name.to_string(),
            game_name: Some(resolution.identity.game_name.clone()),
            // A set, not one rom - there is no single matched rom name to
            // report, and reporting one would misrepresent an outer-archive
            // proposal as an ordinary loose-file one.
            rom_name: None,
            verdict_label: "Set complete".to_string(),
            match_confident: true,
            explanations: Vec::new(),
            content_policy: context.content_policy,
            // Per-ROM content classification does not apply to a whole-set
            // resolution; Games-only filtering is not applied to outer
            // archive proposals for the same reason.
            content_classification: DatContentClassification::unknown(),
            original_metadata: DatOriginalMetadata::default(),
            state,
            object_kind,
            ambiguity_reason: None,
            collision: None,
            blockers,
            extension_status,
            sanitisation_notes,
            actionable: state == ProposalState::Suggested,
            audited_identity: Some(audited_identity.clone()),
            audited_fingerprint: None,
            is_outer_archive: true,
        });
    }
    proposals
}

/// Derives outer-archive proposals from the strict one-member combined-audit
/// identity. Unlike [`derive_outer_archive_proposals`], this has no
/// single-catalogue `SetResolution`: agreement across enabled catalogues is
/// already recorded on the archive itself. Its eligibility is intentionally
/// narrower—one hash-complete member, complete pass, stable outer file—so it
/// never claims a multi-member package is complete.
fn derive_combined_archive_proposals(
    archives: &[DatArchiveAudit],
    context: &ProposalContext<'_>,
) -> Vec<RenameProposal> {
    let mut proposals = Vec::new();
    for archive in archives {
        let Some(identity) = archive.combined_identity.as_ref() else {
            // A verified member (hash-complete, exact) whose archive was
            // nonetheless refused a combined identity must still land in a
            // visible, non-actionable bucket - never disappear from every
            // count. This never changes what is refused (that decision is
            // `combined_archive_identity`'s alone, untouched here); it only
            // reports the refusal that already happened.
            if let Some(proposal) = unresolved_verified_archive_proposal(archive, context) {
                proposals.push(proposal);
            }
            continue;
        };
        if !matches!(archive.completion, ArchivePassCompletion::Complete) {
            continue;
        }
        let Some(audited_identity) = archive.outer_identity.as_ref() else {
            continue;
        };
        if !crate::dat::rename_apply::capture_identity(&archive.archive_path)
            .as_ref()
            .is_ok_and(|current| {
                crate::dat::rename_apply::identity_matches(audited_identity, current)
            })
        {
            continue;
        }
        let Some(current_basename) = archive
            .archive_path
            .file_name()
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        let Some(object_kind) = classify_object(&archive.archive_path) else {
            continue;
        };

        let mut state = ProposalState::Suggested;
        let mut blockers = Vec::new();
        let mut proposed_basename = None;
        let mut extension_status = None;
        let mut sanitisation_notes = Vec::new();
        match object_kind {
            SourceObjectKind::RegularFile => {}
            SourceObjectKind::Symlink => {
                state = ProposalState::Unsupported;
                blockers.push("the source archive is a symlink".to_string());
            }
            SourceObjectKind::BrokenSymlink => {
                state = ProposalState::Unsupported;
                blockers.push("the source archive is a broken symlink".to_string());
            }
        }
        if state == ProposalState::Suggested {
            match derive_outer_archive_basename(&identity.game_name, current_basename) {
                DeriveOutcome::Ok(derived) => {
                    extension_status = Some(derived.extension_status);
                    sanitisation_notes = derived.sanitisation_notes;
                    if derived.proposed_basename == current_basename {
                        state = ProposalState::AlreadyCanonical;
                    } else {
                        proposed_basename = Some(derived.proposed_basename);
                    }
                }
                DeriveOutcome::Blocked(reason) => {
                    state = ProposalState::Blocked;
                    blockers.push(reason);
                }
                DeriveOutcome::Unsupported(reason) => {
                    state = ProposalState::Unsupported;
                    blockers.push(reason);
                }
            }
        }

        let mut source_ids = identity
            .evidence_sources
            .iter()
            .map(|source| source.source_id.clone())
            .collect::<Vec<_>>();
        source_ids.sort();
        source_ids.dedup();
        let mut source_labels = identity
            .evidence_sources
            .iter()
            .map(|source| source.source_display_name.clone())
            .collect::<Vec<_>>();
        source_labels.sort();
        source_labels.dedup();
        // A 7z or RAR keeps its file name (owner decision 26 Nov 2026); the row
        // stays visible and counted. One already named right stays "correct".
        if proposed_basename.is_some()
            && let Some(why) = crate::dat::rename_policy::keeps_its_name_by_name_for(
                &archive.archive_path,
                context.platform,
            )
        {
            state = ProposalState::Unsupported;
            proposed_basename = None;
            blockers.push(why.to_string());
        }

        proposals.push(RenameProposal {
            source_path: archive.archive_path.clone(),
            current_basename: current_basename.to_string(),
            proposed_basename,
            platform: context.platform.map(str::to_string),
            platform_display: context.platform_display.map(str::to_string),
            source_id: source_ids.join(" + "),
            source_display_name: source_labels.join(" + "),
            game_name: Some(identity.game_name.clone()),
            rom_name: Some(identity.rom_name.clone()),
            verdict_label: "Archive member exact".to_string(),
            match_confident: true,
            explanations: vec![format!(
                "{} decoded member '{}' exactly matched enabled catalogue evidence",
                archive.format, identity.member_name
            )],
            content_policy: context.content_policy,
            content_classification: DatContentClassification::unknown(),
            original_metadata: DatOriginalMetadata::default(),
            state,
            object_kind,
            ambiguity_reason: None,
            collision: None,
            blockers,
            extension_status,
            sanitisation_notes,
            actionable: state == ProposalState::Suggested,
            audited_identity: Some(audited_identity.clone()),
            audited_fingerprint: None,
            is_outer_archive: true,
        });
    }
    proposals
}

/// The one member, if any, that would have made `archive` eligible for a
/// *combined*-audit identity: fully hashed, resolved to a single exact DAT
/// match, and - the discriminator that matters here - carrying non-empty
/// `evidence_sources`. Per [`DatArchiveMemberAudit::evidence_sources`]'s own
/// contract, "normal one-catalogue archive audits leave this empty"; only a
/// combined audit ever populates it. This is what lets this function tell
/// "verified by a combined audit, then refused a combined identity" (worth
/// reporting here) apart from "an ordinary single-catalogue audit, where
/// `combined_identity` is always `None` and outer-rename identity is
/// [`derive_outer_archive_proposals`]'s job entirely" (must stay silent
/// here, or every one of that path's own proposals/refusals would be
/// duplicated).
fn verified_combined_member(archive: &DatArchiveAudit) -> Option<&DatArchiveMemberAudit> {
    archive.members.iter().find(|member| {
        matches!(member.evidence.status, ArchiveMemberStatus::HashComplete)
            && matches!(member.verdict.as_ref(), Some(AuditVerdict::Exact { .. }))
            && !member.evidence_sources.is_empty()
    })
}

/// The visible, non-actionable proposal for an archive that has a genuinely
/// combined-audit-verified member (see [`verified_combined_member`]) but
/// which `combined_archive_identity` safely refused to promote to an
/// outer-rename identity. `None` when there is no such member (nothing to
/// report here - either the archive was never verified at all, which
/// belongs in "not in catalogue", or it was verified by a single-catalogue
/// audit, which is `derive_outer_archive_proposals`'s job) or the archive is
/// no longer on disk.
///
/// This function makes no eligibility decision of its own: it exists only so
/// a refusal that already happened is *shown* somewhere instead of the
/// archive silently vanishing from every rename-plan bucket. The reason text
/// mirrors `combined_archive_identity`'s own gate exactly (same predicates,
/// same order) so it never claims a cause that was not the real one.
fn unresolved_verified_archive_proposal(
    archive: &DatArchiveAudit,
    context: &ProposalContext<'_>,
) -> Option<RenameProposal> {
    let member = verified_combined_member(archive)?;
    let current_basename = archive.archive_path.file_name()?.to_str()?.to_string();
    let object_kind = classify_object(&archive.archive_path)?;
    let reason = combined_identity_refusal_reason(archive);
    let (game_name, rom_name) = match member.verdict.as_ref() {
        Some(AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        }) => (Some(game_name.clone()), Some(rom_name.clone())),
        _ => (None, None),
    };

    Some(RenameProposal {
        source_path: archive.archive_path.clone(),
        current_basename,
        proposed_basename: None,
        platform: context.platform.map(str::to_string),
        platform_display: context.platform_display.map(str::to_string),
        source_id: context.source_id.to_string(),
        source_display_name: context.source_display_name.to_string(),
        game_name,
        rom_name,
        verdict_label: "Archive member exact".to_string(),
        match_confident: true,
        explanations: Vec::new(),
        content_policy: context.content_policy,
        content_classification: DatContentClassification::unknown(),
        original_metadata: DatOriginalMetadata::default(),
        state: ProposalState::Unsupported,
        object_kind,
        ambiguity_reason: None,
        collision: None,
        blockers: vec![reason],
        extension_status: None,
        sanitisation_notes: Vec::new(),
        actionable: false,
        audited_identity: archive.outer_identity.clone(),
        audited_fingerprint: None,
        is_outer_archive: true,
    })
}

/// Explains why `combined_archive_identity` returned `None` for an archive
/// that has a genuinely verified member. Duplicates only the *predicates*
/// of that function's gate for messaging purposes - it decides nothing and
/// changes nothing about which archives are excluded.
fn combined_identity_refusal_reason(archive: &DatArchiveAudit) -> String {
    if !matches!(archive.completion, ArchivePassCompletion::Complete) {
        return "the archive was only partially read, so its member evidence is incomplete"
            .to_string();
    }
    if archive.outer_identity.is_none() {
        return "the archive's own filesystem identity could not be captured".to_string();
    }
    if let Some(member) = archive
        .members
        .iter()
        .find(|member| member.evidence.is_nested_archive)
    {
        return format!(
            "member '{}' is itself an archive; a nested archive is never promoted to outer-rename identity",
            member.evidence.member_name_display
        );
    }
    if let Some(member) = archive
        .members
        .iter()
        .find(|member| !safe_archive_member_name(&member.evidence.member_name_display))
    {
        return format!(
            "member name '{}' contains a path separator or backslash and cannot be trusted as identity evidence",
            member.evidence.member_name_display
        );
    }
    let complete_members: Vec<_> = archive
        .members
        .iter()
        .filter(|member| matches!(member.evidence.status, ArchiveMemberStatus::HashComplete))
        .collect();
    if complete_members.len() > 1 {
        return format!(
            "{} members were fully hashed; an outer-archive rename requires exactly one",
            complete_members.len()
        );
    }
    if let Some(member) = complete_members.first() {
        if !matches!(member.verdict.as_ref(), Some(AuditVerdict::Exact { .. })) {
            return "the one fully hashed member did not resolve to a single exact match"
                .to_string();
        }
        if member.evidence_sources.is_empty() {
            return "the matched member carries no recorded evidence source".to_string();
        }
        if archive.format != "lha" {
            return "the file matches exactly, but no catalogue confirms that it is the whole game"
                .to_string();
        }
    }
    "this archive's evidence could not be resolved to a single outer-rename identity".to_string()
}

/// Outer-rename eligibility is stricter than Stage 1 `SetState::Complete`:
/// every physical member must be uniquely and exactly attributed to one
/// required ROM of this set, with no extras or duplicate copies.
fn archive_exactly_matches_set(archive: &DatArchiveAudit, resolution: &SetResolution) -> bool {
    if archive.members.len() != archive.total_members
        || archive.members.len() != resolution.members_required.len()
        || resolution.members_verified.len() != resolution.members_required.len()
    {
        return false;
    }

    let mut required: HashMap<&str, usize> = resolution
        .members_required
        .iter()
        .map(|name| (name.as_str(), 0))
        .collect();
    if required.len() != resolution.members_required.len() {
        return false;
    }

    let mut seen_indices = std::collections::HashSet::with_capacity(archive.members.len());
    for member in &archive.members {
        if !seen_indices.insert(member.evidence.index) {
            return false;
        }
        let Some(AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        }) = member.verdict.as_ref()
        else {
            return false;
        };
        if game_name != &resolution.identity.game_name {
            return false;
        }
        let Some(count) = required.get_mut(rom_name.as_str()) else {
            return false;
        };
        *count += 1;
        if *count > 1 {
            return false;
        }
    }

    required.values().all(|count| *count == 1)
}

/// Applies existing-target and case-only sibling collisions to suggested
/// proposals, upgrading them to `Conflict`.
fn detect_target_collisions(
    proposals: &mut [RenameProposal],
    siblings_by_parent: &HashMap<PathBuf, DirSiblings>,
) {
    for proposal in proposals.iter_mut() {
        if proposal.state != ProposalState::Suggested {
            continue;
        }
        let Some(proposed) = &proposal.proposed_basename else {
            continue;
        };
        let Some(parent) = proposal.source_path.parent() else {
            continue;
        };
        let Some(siblings) = siblings_by_parent.get(parent) else {
            continue;
        };
        if let Some(collision) =
            detect_target_collision(&proposal.current_basename, proposed, siblings)
        {
            proposal.collision = Some(collision);
            proposal.state = ProposalState::Conflict;
            proposal.actionable = false;
        }
    }
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::audit::{AuditEntry, AuditReport, AuditSummary, AuditVerdict};
    use crate::dat::classification::{
        CLASSIFIER_VERSION, ClassifierConfidence, ContentSelectionPolicy, DatContentClass,
    };
    use crate::dat::policy::candidate::DatCandidate;
    use crate::dat::policy::config::DatPolicyConfig;
    use crate::dat::policy::evaluate::{CandidateResolution, RankedCandidate};
    use crate::dat::policy::evaluate::{ParticipatingSource, resolve};
    use crate::dat::policy::model::{
        ClonePolicy, LanguageId, LanguagePreference, RegionId, RevisionPolicy,
    };
    use crate::dat::rename_plan::model::{CollisionKind, ExtensionStatus, ProposalState};
    use crate::dat::sources::audit_run::{
        DatAuditContentOutcome, DatAuditPolicyOutcome, DatContentCandidate, DatContentMatch,
        DatPolicyNote,
    };
    use std::path::Path;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().expect("a temporary directory")
    }

    fn write(dir: &Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, b"fixture").unwrap();
        path
    }

    fn exact(rom_name: &str) -> AuditVerdict {
        AuditVerdict::Exact {
            game_name: "Game".to_string(),
            rom_name: rom_name.to_string(),
            algorithm: "SHA-1",
        }
    }

    fn candidate(rom_name: &str, game_name: &str) -> DatCandidate {
        DatCandidate {
            source_id: "src".to_string(),
            source_priority: 20,
            game_name: game_name.to_string(),
            rom_name: rom_name.to_string(),
            regions: Vec::new(),
            languages: Vec::new(),
            revision: 0,
            has_revision_marker: false,
            parent_name: None,
        }
    }

    fn resolution(winner: DatCandidate, explanations: Vec<String>) -> CandidateResolution {
        CandidateResolution {
            entries: vec![RankedCandidate {
                candidate: winner,
                position: 1,
            }],
            excluded: Vec::new(),
            decided: true,
            winner_index: Some(0),
            ambiguous: false,
            ambiguity_reason: None,
            explanations,
            summary: "policy prefers 'Game'".to_string(),
        }
    }

    fn ambiguous_resolution(explanations: Vec<String>) -> CandidateResolution {
        CandidateResolution {
            entries: vec![
                RankedCandidate {
                    candidate: candidate("Game (USA).bin", "Game (USA)"),
                    position: 1,
                },
                RankedCandidate {
                    candidate: candidate("Game (Europe).bin", "Game (Europe)"),
                    position: 2,
                },
            ],
            excluded: Vec::new(),
            decided: false,
            winner_index: None,
            ambiguous: true,
            ambiguity_reason: Some(
                "2 candidates are tied and the policy cannot decide between them".to_string(),
            ),
            explanations,
            summary: "ambiguity remains".to_string(),
        }
    }

    fn outcome(
        scan_root: &Path,
        entries: Vec<AuditEntry>,
        notes: Vec<DatPolicyNote>,
        platform: Option<String>,
        truncated: bool,
    ) -> DatAuditOutcome {
        DatAuditOutcome {
            population: Default::default(),
            source_id: "src".to_string(),
            source_display_name: "Source".to_string(),
            dat_path: "/tmp/x.dat".to_string(),
            scan_root: scan_root.to_string_lossy().into_owned(),
            catalogue_names: vec!["Catalogue".to_string()],
            catalogue_entries: 2,
            catalogue_roms: 2,
            catalogue_version: None,
            catalogue_sha256: None,
            catalogue_inventory: None,
            catalogue_author: None,
            catalogue_homepage: None,
            catalogue_ecosystem: None,
            downloaded_disks: None,
            catalogue_variant: None,
            unreadable_catalogues: Vec::new(),
            report: AuditReport {
                entries,
                summary: AuditSummary::default(),
            },
            evidence_sources: Vec::new(),
            archives: Vec::new(),
            sets: Vec::new(),
            unhashed: Vec::new(),
            files_scanned: 0,
            bytes_hashed: 0,
            archive_bytes_hashed: 0,
            truncated,
            policy: Some(DatAuditPolicyOutcome {
                source_ordering: vec!["Source".to_string()],
                notes,
            }),
            content: Default::default(),
            platform,
            cache: Default::default(),
            known_hashes: Default::default(),
            loose_discs: Default::default(),
        }
    }

    fn entry_for(path: &Path, filename: &str, verdict: AuditVerdict) -> AuditEntry {
        AuditEntry {
            local_path: path.to_string_lossy().into_owned(),
            local_filename: filename.to_string(),
            verdict,
        }
    }

    fn note(path: &Path, resolution: CandidateResolution) -> DatPolicyNote {
        DatPolicyNote {
            local_path: path.to_string_lossy().into_owned(),
            verdict_label: "Exact (multiple)".to_string(),
            resolution,
        }
    }

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn set_content(
        outcome: &mut DatAuditOutcome,
        path: &Path,
        rom_name: &str,
        class: DatContentClass,
        confidence: ClassifierConfidence,
    ) {
        let classification = DatContentClassification {
            class,
            confidence,
            evidence: Vec::new(),
            classifier_version: CLASSIFIER_VERSION.to_string(),
        };
        outcome.content = DatAuditContentOutcome {
            selection: ContentSelectionPolicy::GamesOnly,
            catalogue: Default::default(),
            matches: vec![DatContentMatch {
                local_path: path.to_string_lossy().into_owned(),
                candidates: vec![DatContentCandidate {
                    game_name: "Game".to_string(),
                    rom_name: rom_name.to_string(),
                    eligibility: ContentSelectionPolicy::GamesOnly.eligibility(&classification),
                    classification,
                    original_metadata: Default::default(),
                }],
            }],
        };
    }

    /// A recursive `(relative path, inode, size, mtime, contents)` snapshot
    /// proving nothing changed on disk during planning. `mtime` is a system
    /// time expressed as seconds since the epoch; a planning pass that only
    /// reads leaves it untouched.
    fn snapshot(root: &Path) -> Vec<(std::path::PathBuf, u64, u64, u64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut queue = vec![root.to_path_buf()];
        while let Some(dir) = queue.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_dir() {
                    queue.push(path);
                } else {
                    let relative = path.strip_prefix(root).unwrap().to_path_buf();
                    let content = std::fs::read(&path).unwrap_or_default();
                    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|elapsed| elapsed.as_secs())
                        .unwrap_or(0);
                    out.push((relative, inode, meta.len(), modified, content));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn an_exact_verified_match_produces_a_suggested_proposal() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let entries = vec![entry_for(
            &file,
            "goldenaxe.hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.total, 1);
        assert_eq!(plan.counts.suggested, 1);
        let p = &plan.proposals[0];
        assert_eq!(p.state, ProposalState::Suggested);
        assert_eq!(
            p.proposed_basename.as_deref(),
            Some("Golden Axe (Europe).hdf")
        );
        assert_eq!(p.extension_status, Some(ExtensionStatus::Preserved));
        assert!(p.actionable);
        assert!(p.match_confident);
    }

    /// Identity Lock: a loose-file proposal carries the fingerprint the audit
    /// recorded while hashing, so apply can refuse a file that changed since.
    #[test]
    fn loose_proposals_carry_the_audit_fingerprint() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let fingerprint = crate::identity_source::hashing::FileFingerprint::observe(&file).unwrap();
        let entries = vec![entry_for(
            &file,
            "goldenaxe.hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let mut audited = outcome(dir.path(), entries, Vec::new(), None, false);
        audited.known_hashes.insert(
            file.to_string_lossy().into_owned(),
            crate::dat::sources::audit_run::AuditedFileHashes {
                fingerprint: Some(fingerprint.clone()),
                ..Default::default()
            },
        );
        let plan = build_rename_plan(&audited, &RenamePlanContext { generation: 1 }, &no_cancel())
            .unwrap();
        assert_eq!(
            plan.proposals[0].audited_fingerprint.as_ref(),
            Some(&fingerprint)
        );

        // Without hash evidence for the path nothing is invented.
        let unbound = build_rename_plan(
            &outcome(
                dir.path(),
                vec![entry_for(
                    &file,
                    "goldenaxe.hdf",
                    exact("Golden Axe (Europe).hdf"),
                )],
                Vec::new(),
                None,
                false,
            ),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert!(unbound.proposals[0].audited_fingerprint.is_none());
    }

    #[test]
    fn a_current_name_already_canonical_is_not_suggested() {
        let dir = temp();
        let file = write(dir.path(), "Golden Axe (Europe).hdf");
        let entries = vec![entry_for(
            &file,
            "Golden Axe (Europe).hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.already_canonical, 1);
        assert_eq!(plan.counts.suggested, 0);
        assert_eq!(plan.proposals[0].state, ProposalState::AlreadyCanonical);
        assert!(!plan.proposals[0].actionable);
    }

    /// A MAME software list verifies the file but proposes no name: not
    /// ticked, not counted as ready. An arcade catalogue still proposes.
    #[test]
    fn a_mame_software_list_proposes_no_file_name_and_an_arcade_one_does() {
        use crate::dat::model::DatEcosystem;
        for (ecosystem, suggested) in [
            (DatEcosystem::MAMESoftwareList, 0),
            (DatEcosystem::MAMEArcade, 1),
        ] {
            let dir = temp();
            let file = write(dir.path(), "Barbarian II (1990)(Ocean).bin");
            let entries = vec![entry_for(
                &file,
                "Barbarian II (1990)(Ocean).bin",
                exact("barb2.bin"),
            )];
            let mut verified = outcome(dir.path(), entries, Vec::new(), None, false);
            verified.catalogue_ecosystem = Some(ecosystem);
            let plan = build_rename_plan(
                &verified,
                &RenamePlanContext { generation: 1 },
                &no_cancel(),
            )
            .unwrap();
            assert_eq!(plan.counts.suggested, suggested, "{ecosystem:?}");
            if suggested == 0 {
                assert_eq!(plan.proposals[0].proposed_basename, None);
                assert!(!plan.proposals[0].actionable);
            }
        }
    }

    /// A check with all catalogues (no single catalogue kind on the outcome):
    /// each file is judged by the catalogues that matched it. Software lists
    /// alone name nothing; another catalogue that matched it names it.
    #[test]
    fn in_a_combined_run_only_software_lists_never_name_a_file() {
        let evidence = |path: &Path, game: &str, ecosystem| DatAuditEvidenceSource {
            local_path: path.to_string_lossy().into_owned(),
            game_name: game.to_string(),
            catalogue_ecosystem: Some(ecosystem),
            ..combined_evidence_source()
        };
        for (other_catalogue, suggested) in [(false, 0), (true, 1)] {
            let dir = temp();
            let file = write(dir.path(), "Barbarian II (1990)(Ocean).bin");
            let entries = vec![entry_for(
                &file,
                "Barbarian II (1990)(Ocean).bin",
                AuditVerdict::Exact {
                    game_name: if other_catalogue {
                        "Barbarian II"
                    } else {
                        "barb2"
                    }
                    .to_string(),
                    rom_name: "Barbarian II.bin".to_string(),
                    algorithm: "SHA-1",
                },
            )];
            let mut combined = outcome(dir.path(), entries, Vec::new(), None, false);
            combined.evidence_sources =
                vec![evidence(&file, "barb2", DatEcosystem::MAMESoftwareList)];
            if other_catalogue {
                combined.evidence_sources.push(evidence(
                    &file,
                    "Barbarian II",
                    DatEcosystem::Tosec,
                ));
            }
            let plan = build_rename_plan(
                &combined,
                &RenamePlanContext { generation: 1 },
                &no_cancel(),
            )
            .unwrap();
            assert_eq!(plan.counts.suggested, suggested, "other={other_catalogue}");
        }
    }

    #[test]
    fn policy_ambiguity_produces_an_ambiguous_proposal() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        let entries = vec![entry_for(
            &file,
            "game.bin",
            AuditVerdict::ExactMultipleCandidates {
                algorithm: "SHA-1",
                count: 2,
                game_names: vec!["Game (USA)".into(), "Game (Europe)".into()],
            },
        )];
        let notes = vec![note(&file, ambiguous_resolution(Vec::new()))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, notes, None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.ambiguous, 1);
        assert_eq!(plan.proposals[0].state, ProposalState::Ambiguous);
        assert_eq!(plan.proposals[0].proposed_basename, None);
        assert!(plan.proposals[0].ambiguity_reason.is_some());
        assert!(!plan.proposals[0].actionable);
    }

    #[test]
    fn two_proposals_targeting_one_destination_stay_conflicted() {
        let dir = temp();
        let a = write(dir.path(), "a.bin");
        let b = write(dir.path(), "b.bin");
        let entries = vec![
            entry_for(&a, "a.bin", exact("Game.bin")),
            entry_for(&b, "b.bin", exact("Game.bin")),
        ];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(
            plan.counts.conflicts, 2,
            "both proposals report the conflict; nothing is resolved"
        );
        assert!(
            plan.proposals
                .iter()
                .all(|p| p.state == ProposalState::Conflict)
        );
        assert!(
            plan.proposals
                .iter()
                .all(|p| p.collision.as_ref().map(|c| c.kind)
                    == Some(CollisionKind::TwoProposalsSameTarget))
        );
    }

    #[test]
    fn an_existing_target_file_is_a_conflict() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        // The proposed name already exists as a sibling.
        let existing = write(dir.path(), "Game (Europe).bin");
        let entries = vec![
            entry_for(&file, "game.bin", exact("Game (Europe).bin")),
            entry_for(&existing, "Game (Europe).bin", AuditVerdict::NotInDat),
        ];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.conflicts, 1);
        let p = &plan.proposals[0];
        assert_eq!(p.state, ProposalState::Conflict);
        assert_eq!(
            p.collision.as_ref().map(|c| c.kind),
            Some(CollisionKind::ExistingTarget)
        );
    }

    #[test]
    fn case_only_collision_is_detected() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        let existing = write(dir.path(), "game (europe).bin");
        let entries = vec![
            entry_for(&file, "game.bin", exact("Game (Europe).BIN")),
            entry_for(&existing, "game (europe).bin", AuditVerdict::NotInDat),
        ];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.conflicts, 1);
        assert_eq!(
            plan.proposals[0].collision.as_ref().map(|c| c.kind),
            Some(CollisionKind::CaseCollision)
        );
    }

    #[test]
    fn weak_evidence_is_never_promoted() {
        let dir = temp();
        let weak = write(dir.path(), "crc.bin");
        let strong = write(dir.path(), "exact.bin");
        let entries = vec![
            entry_for(
                &weak,
                "crc.bin",
                AuditVerdict::Probable {
                    game_name: "Game".into(),
                    rom_name: "Game.bin".into(),
                },
            ),
            entry_for(&strong, "exact.bin", exact("Game (Europe).bin")),
        ];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(
            plan.proposals.len(),
            1,
            "only the cryptographic match gets a proposal"
        );
        assert_eq!(plan.proposals[0].source_path, strong);
        assert_eq!(plan.verified_total, 1);
    }

    #[test]
    fn a_container_extension_mismatch_is_unsupported_not_suggested() {
        let dir = temp();
        let file = write(dir.path(), "game.zip");
        let entries = vec![entry_for(&file, "game.zip", exact("Game (Europe).iso"))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.unsupported, 1);
        let p = &plan.proposals[0];
        assert_eq!(p.state, ProposalState::Unsupported);
        assert_eq!(p.proposed_basename, None);
        assert!(p.blockers.iter().any(|b| b.contains("different file kind")));
    }

    #[test]
    fn a_path_traversal_name_is_blocked() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        let entries = vec![entry_for(&file, "game.bin", exact("../escape.bin"))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.blocked, 1);
        let p = &plan.proposals[0];
        assert_eq!(p.state, ProposalState::Blocked);
        assert_eq!(p.proposed_basename, None);
        assert!(p.blockers.iter().any(|b| b.contains("path separator")));
    }

    // --- Regression fixtures from the 2026-10-09 OpenROM feature-delta audit --
    //
    // Unsafe behaviour prevented: joining a DAT entry's ROM name straight onto
    // the library folder and renaming to it. A DAT is third-party input; a
    // name such as `../x.bin` or `/abs/x.bin` would then move a verified file
    // out of the library, or over a file elsewhere.

    /// Plans one verified file against one hostile DAT name, inside a library
    /// folder that has a sentinel beside it (outside the scan root).
    fn plan_for_dat_name(rom_name: &str) -> (RenamePlan, std::path::PathBuf) {
        let dir = temp();
        let library = dir.path().join("library");
        let file = write(&library, "game.bin");
        let sentinel = write(dir.path(), "escape.bin");
        let before = snapshot(dir.path());
        let entries = vec![entry_for(&file, "game.bin", exact(rom_name))];
        let plan = build_rename_plan(
            &outcome(&library, entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(
            snapshot(dir.path()),
            before,
            "{rom_name:?}: planning changed the filesystem"
        );
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"fixture");
        (plan, library)
    }

    #[test]
    fn regression_hostile_dat_names_never_produce_a_rename_target() {
        for rom_name in [
            "../escape.bin",
            "../../escape.bin",
            " ../escape.bin ",
            "/escape.bin",
            "/etc/escape.bin",
            "//escape.bin",
            "sub/escape.bin",
            "sub/../../escape.bin",
            "./escape.bin",
            "escape.bin/..",
            "escape.bin/",
            "..\\escape.bin",
            "sub\\escape.bin",
            "C:\\Windows\\escape.bin",
            "C:/Windows/escape.bin",
            "\\\\server\\share\\escape.bin",
            "\\\\?\\C:\\escape.bin",
            "esc\0ape.bin",
            "..",
            ".",
            "",
            "   ",
        ] {
            let (plan, _library) = plan_for_dat_name(rom_name);
            assert_eq!(plan.proposals.len(), 1, "{rom_name:?}");
            let proposal = &plan.proposals[0];
            assert_eq!(proposal.state, ProposalState::Blocked, "{rom_name:?}");
            assert!(!proposal.state.is_actionable(), "{rom_name:?}");
            assert_eq!(
                proposal.proposed_basename, None,
                "{rom_name:?}: refused, never sanitised into a usable name"
            );
            assert!(!proposal.blockers.is_empty(), "{rom_name:?}");
            assert_eq!(plan.counts.suggested, 0, "{rom_name:?}");
            assert_eq!(plan.counts.blocked, 1, "{rom_name:?}");
        }
    }

    /// Names that look suspicious but hold no separator are single filename
    /// components. Whatever is proposed for them must stay a single component
    /// of the source's own directory.
    #[test]
    fn regression_suspicious_single_component_names_stay_inside_the_source_folder() {
        for rom_name in [
            "..escape.bin",
            "...bin",
            "~escape.bin",
            "-rf.bin",
            "C:escape.bin",
            "CON.bin",
            "escape.bin ",
            "es\u{202e}cape.bin",
            "es\ncape.bin",
        ] {
            let (plan, library) = plan_for_dat_name(rom_name);
            let proposal = &plan.proposals[0];
            let Some(basename) = proposal.proposed_basename.as_deref() else {
                assert!(!proposal.state.is_actionable(), "{rom_name:?}");
                continue;
            };
            let components: Vec<_> = Path::new(basename).components().collect();
            assert!(
                matches!(components.as_slice(), [std::path::Component::Normal(_)]),
                "{rom_name:?} -> {basename:?} is not one plain component"
            );
            assert!(
                !basename.contains(['/', '\\', '\0']) && !basename.chars().any(char::is_control),
                "{rom_name:?} -> {basename:?}"
            );
            let target = library.join(basename);
            assert_eq!(target.parent(), Some(library.as_path()), "{rom_name:?}");
            assert_eq!(
                proposal.source_path.parent(),
                Some(library.as_path()),
                "{rom_name:?}"
            );
        }
    }

    #[test]
    fn an_empty_canonical_name_is_blocked() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        let entries = vec![entry_for(&file, "game.bin", exact("  "))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.blocked, 1);
    }

    #[test]
    fn a_symlink_source_is_unsupported_and_never_dereferenced() {
        let dir = temp();
        let target = write(dir.path(), "real.bin");
        let link = dir.path().join("link.bin");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let entries = vec![entry_for(&link, "link.bin", exact("Game.bin"))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.unsupported, 1);
        let p = &plan.proposals[0];
        assert_eq!(p.object_kind, SourceObjectKind::Symlink);
        assert_eq!(p.state, ProposalState::Unsupported);
        assert!(p.blockers.iter().any(|b| b.contains("symlink")));
        // The target was not modified and the link still points at it.
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "fixture");
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
    }

    #[test]
    fn a_broken_symlink_is_handled_safely() {
        let dir = temp();
        let link = dir.path().join("broken.bin");
        std::os::unix::fs::symlink(dir.path().join("nowhere.bin"), &link).unwrap();
        let entries = vec![entry_for(&link, "broken.bin", exact("Game.bin"))];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.unsupported, 1);
        assert_eq!(
            plan.proposals[0].object_kind,
            SourceObjectKind::BrokenSymlink
        );
    }

    #[test]
    fn planning_makes_no_filesystem_mutation() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let other = write(dir.path(), "other.bin");
        let entries = vec![
            entry_for(&file, "goldenaxe.hdf", exact("Golden Axe (Europe).hdf")),
            entry_for(&other, "other.bin", AuditVerdict::NotInDat),
        ];
        let before = snapshot(dir.path());
        build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), Some("NES".into()), false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        let after = snapshot(dir.path());
        assert_eq!(
            before, after,
            "planning must leave every path, inode identity, size, mtime and content unchanged"
        );
    }

    #[test]
    fn games_only_never_renames_unknown_and_excludes_non_game_distinctly() {
        for (class, confidence, expected) in [
            (
                DatContentClass::Unknown,
                ClassifierConfidence::None,
                ProposalState::UnclassifiedContent,
            ),
            (
                DatContentClass::NonGame,
                ClassifierConfidence::High,
                ProposalState::ExcludedByContentPolicy,
            ),
        ] {
            let dir = temp();
            let file = write(dir.path(), "old.bin");
            let entries = vec![entry_for(&file, "old.bin", exact("Game.bin"))];
            let mut audited = outcome(dir.path(), entries, Vec::new(), None, false);
            set_content(&mut audited, &file, "Game.bin", class, confidence);
            let plan =
                build_rename_plan(&audited, &RenamePlanContext { generation: 1 }, &no_cancel())
                    .unwrap();
            assert_eq!(plan.proposals[0].state, expected);
            assert!(!plan.proposals[0].actionable);
        }
    }

    #[test]
    fn games_only_retains_compilations_and_required_multidisc_parts() {
        for class in [
            DatContentClass::GameCompilation,
            DatContentClass::RequiredMultidiscPart,
        ] {
            let dir = temp();
            let file = write(dir.path(), "old.bin");
            let entries = vec![entry_for(&file, "old.bin", exact("Game.bin"))];
            let mut audited = outcome(dir.path(), entries, Vec::new(), None, false);
            set_content(
                &mut audited,
                &file,
                "Game.bin",
                class,
                ClassifierConfidence::High,
            );
            let plan =
                build_rename_plan(&audited, &RenamePlanContext { generation: 1 }, &no_cancel())
                    .unwrap();
            assert_eq!(plan.proposals[0].state, ProposalState::Suggested);
            assert!(plan.proposals[0].actionable);
        }
    }

    #[test]
    fn a_stale_generation_is_rejected() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let entries = vec![entry_for(
            &file,
            "goldenaxe.hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 7 },
            &no_cancel(),
        )
        .unwrap();
        assert!(plan_matches_generation(&plan, 7));
        assert!(
            !plan_matches_generation(&plan, 8),
            "a newer generation invalidates the plan"
        );
        assert!(
            !plan_matches_generation(&plan, 6),
            "a stale generation is never accepted"
        );
    }

    #[test]
    fn a_cancelled_build_is_rejected() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let entries = vec![entry_for(
            &file,
            "goldenaxe.hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let cancel = AtomicBool::new(true);
        let error = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &cancel,
        )
        .expect_err("cancelled");
        assert_eq!(error, RenamePlanError::Cancelled);
    }

    #[test]
    fn planning_order_is_deterministic() {
        let dir = temp();
        let files = ["b.bin", "a.bin", "c.bin"];
        let mut entries = Vec::new();
        for name in files {
            let path = write(dir.path(), name);
            entries.push(entry_for(&path, name, exact("Game.bin")));
        }
        let mut reversed = entries.clone();
        reversed.reverse();
        let forward = build_rename_plan(
            &outcome(dir.path(), entries, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        let backward = build_rename_plan(
            &outcome(dir.path(), reversed, Vec::new(), None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(forward, backward, "input order must not change the plan");
        let names: Vec<String> = forward
            .proposals
            .iter()
            .map(|p| p.current_basename.clone())
            .collect();
        assert_eq!(
            names,
            vec![
                "a.bin".to_string(),
                "b.bin".to_string(),
                "c.bin".to_string()
            ]
        );
    }

    #[test]
    fn policy_explanations_are_preserved() {
        let dir = temp();
        let file = write(dir.path(), "game.bin");
        let entries = vec![entry_for(
            &file,
            "game.bin",
            AuditVerdict::ExactMultipleCandidates {
                algorithm: "SHA-1",
                count: 2,
                game_names: vec![],
            },
        )];
        let winner = DatCandidate {
            source_id: "src".to_string(),
            source_priority: 20,
            game_name: "Game (Europe)".to_string(),
            rom_name: "Game (Europe) (Rev 2).bin".to_string(),
            regions: vec![RegionId::Europe],
            languages: vec![LanguageId::En],
            revision: 2,
            has_revision_marker: true,
            parent_name: None,
        };
        let notes = vec![note(
            &file,
            resolution(
                winner,
                vec![
                    "preferred region matched (Europe)".to_string(),
                    "newer verified revision preferred (Rev 2)".to_string(),
                    "source priority 20 outranked source priority 100".to_string(),
                    "parent preferred".to_string(),
                ],
            ),
        )];
        let plan = build_rename_plan(
            &outcome(dir.path(), entries, notes, None, false),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.counts.suggested, 1);
        let p = &plan.proposals[0];
        assert_eq!(
            p.proposed_basename.as_deref(),
            Some("Game (Europe) (Rev 2).bin")
        );
        assert!(
            p.explanations
                .iter()
                .any(|e| e.contains("preferred region matched"))
        );
        assert!(
            p.explanations
                .iter()
                .any(|e| e.contains("newer verified revision"))
        );
        assert!(
            p.explanations
                .iter()
                .any(|e| e.contains("source priority 20"))
        );
        assert!(
            p.explanations
                .iter()
                .any(|e| e.contains("parent preferred"))
        );
        assert_eq!(p.rom_name.as_deref(), Some("Game (Europe) (Rev 2).bin"));
    }

    #[test]
    fn platform_is_carried_into_the_proposal() {
        let dir = temp();
        let file = write(dir.path(), "goldenaxe.hdf");
        let entries = vec![entry_for(
            &file,
            "goldenaxe.hdf",
            exact("Golden Axe (Europe).hdf"),
        )];
        let plan = build_rename_plan(
            &outcome(
                dir.path(),
                entries,
                Vec::new(),
                Some("Sega Mega Drive".into()),
                false,
            ),
            &RenamePlanContext { generation: 1 },
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(plan.platform.as_deref(), Some("Sega Mega Drive"));
        assert_eq!(
            plan.proposals[0].platform.as_deref(),
            Some("Sega Mega Drive")
        );
        assert!(plan.proposals[0].platform_display.is_some());
    }

    #[test]
    fn effective_policy_resolution_is_used_for_the_plan() {
        // Sanity: the plan module composes with the PR #13 resolver types.
        let config = DatPolicyConfig {
            region_preferences: Some(vec!["europe".to_string()]),
            ..Default::default()
        };
        let effective = resolve(
            &config,
            None,
            vec![ParticipatingSource {
                id: "src".to_string(),
                display_name: "Source".to_string(),
                priority: 100,
            }],
        );
        assert_eq!(effective.revision_policy, RevisionPolicy::default());
        assert_eq!(effective.clone_policy, ClonePolicy::default());
        assert_eq!(effective.region_preferences, vec![RegionId::Europe]);
        assert_eq!(
            effective.language_preferences,
            Vec::<LanguagePreference>::new()
        );
    }

    // -- Outer archive rename ------------------------------------------------

    use crate::dat::archive::{
        ArchiveMemberEvidence, ArchiveMemberHashes, ArchiveMemberStatus, ArchivePassStopReason,
    };
    use crate::dat::index::{DatMemberKey, DatRomRef, MemberLocation};
    use crate::dat::set::{BadMetadataReason, NeedsReviewReason, SetIdentity};
    use crate::dat::sources::audit_run::DatArchiveMemberAudit;

    fn archive_audit(
        path: &Path,
        completion: ArchivePassCompletion,
        game_name: &str,
        total_members: usize,
    ) -> DatArchiveAudit {
        let format = if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("7z"))
        {
            "7z"
        } else {
            "zip"
        };
        DatArchiveAudit {
            archive_path: path.to_path_buf(),
            outer_identity: crate::dat::rename_apply::capture_identity(path).ok(),
            format: format.to_string(),
            total_members,
            completion,
            members: (0..total_members)
                .map(|index| {
                    let rom_name = format!("rom-{index}.bin");
                    DatArchiveMemberAudit {
                        evidence: ArchiveMemberEvidence {
                            archive_path: path.to_path_buf(),
                            member_name_raw: rom_name.as_bytes().to_vec(),
                            member_name_display: rom_name.clone(),
                            index,
                            logical_size: 7,
                            is_nested_archive: false,
                            status: ArchiveMemberStatus::HashComplete,
                            hashes: Some(ArchiveMemberHashes {
                                crc32: "00000000".to_string(),
                                md5: "00".to_string(),
                                sha1: "00".to_string(),
                                sha256: "00".to_string(),
                            }),
                        },
                        verdict: Some(AuditVerdict::Exact {
                            game_name: game_name.to_string(),
                            rom_name,
                            algorithm: "SHA-1",
                        }),
                        matched_refs: Vec::new(),
                        evidence_sources: Vec::new(),
                    }
                })
                .collect(),
            combined_identity: None,
        }
    }

    fn complete_pass() -> ArchivePassCompletion {
        ArchivePassCompletion::Complete
    }

    fn set_resolution(
        archive_path: &Path,
        game_name: &str,
        state: SetState,
        total_members: usize,
    ) -> SetResolution {
        let members: Vec<String> = (0..total_members)
            .map(|index| format!("rom-{index}.bin"))
            .collect();
        SetResolution {
            identity: SetIdentity {
                source_id: "src".to_string(),
                game_name: game_name.to_string(),
            },
            archive_path: archive_path.to_path_buf(),
            state,
            members_required: members.clone(),
            members_verified: members,
            members_bad: Vec::new(),
            members_optional: Vec::new(),
            members_borrowed: Vec::new(),
            disks_required: Vec::new(),
            disks_identity_matched: Vec::new(),
            disks_parent_required: Vec::new(),
            dependencies: crate::dat::dependency::SetDependencyReport::not_evaluated(),
        }
    }

    #[test]
    fn a_complete_one_set_zip_produces_a_correct_outer_rename_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "bad_old_name.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(
            &archive,
            complete_pass(),
            "Sonic the Hedgehog (USA, Europe)",
            2,
        )];
        out.sets = vec![set_resolution(
            &archive,
            "Sonic the Hedgehog (USA, Europe)",
            SetState::Complete,
            2,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(plan.proposals.len(), 1);
        let proposal = &plan.proposals[0];
        assert!(proposal.is_outer_archive);
        assert_eq!(proposal.state, ProposalState::Suggested);
        assert!(proposal.actionable);
        assert_eq!(
            proposal.proposed_basename.as_deref(),
            Some("Sonic the Hedgehog (USA, Europe).zip")
        );
        assert_eq!(proposal.source_path, archive);
        assert_eq!(
            proposal.game_name.as_deref(),
            Some("Sonic the Hedgehog (USA, Europe)")
        );
        assert_eq!(proposal.rom_name, None);
        assert!(proposal.audited_identity.is_some());
    }

    #[test]
    fn nested_dat_ref_never_becomes_a_member_level_rename_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "software.zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Software", 1);
        audit.members[0].matched_refs = vec![DatRomRef {
            game_index: 0,
            game_name: "Software".to_string(),
            rom_index: 0,
            member_key: DatMemberKey {
                game_index: 0,
                location: MemberLocation::DataArea {
                    part_index: 0,
                    data_area_index: 0,
                    member_index: 0,
                },
            },
            rom_name: "nested/member.bin".to_string(),
            size_bytes: Some(7),
            checksums: Vec::new(),
            status: None,
            merge: None,
            content_classification: Default::default(),
            original_metadata: Default::default(),
            clone_of: None,
        }];
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![set_resolution(&archive, "Software", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(plan.proposals.len(), 1);
        assert!(plan.proposals[0].is_outer_archive);
        assert!(plan.proposals[0].rom_name.is_none());
        assert_eq!(plan.proposals[0].source_path, archive);
    }

    fn combined_evidence_source() -> DatAuditEvidenceSource {
        DatAuditEvidenceSource {
            local_path: String::new(),
            source_id: "acorn-bbc-games-ssd".to_string(),
            source_display_name: "Acorn BBC - Games - [SSD]".to_string(),
            platform: None,
            catalogue_ecosystem: None,
            catalogue_variant: None,
            catalogue_revision: None,
            catalogue_names: Vec::new(),
            dat_path: String::new(),
            game_name: "Game".to_string(),
            rom_name: "rom-0.ssd".to_string(),
            algorithm: "SHA-1".to_string(),
        }
    }

    /// The exact regression this guards: a combined audit (`evidence_sources`
    /// non-empty, per that field's own "normal one-catalogue audits leave
    /// this empty" contract) verifies a member exactly, but the member's own
    /// name is unsafe (contains a backslash) - `combined_archive_identity`
    /// correctly refuses it, and before this fix the archive then vanished
    /// from every rename-plan bucket instead of appearing anywhere. The
    /// real-world case this reproduces: a TOSEC BBC Micro ZIP whose single
    /// `.ssd` member name is `Brian Jack\'s Superstar Challenge (Europe).ssd`
    /// - the DAT's escaped apostrophe surfaces as a literal backslash.
    #[test]
    fn a_combined_audit_member_with_an_unsafe_name_is_reported_unsupported_not_dropped() {
        let dir = temp();
        let archive = write(dir.path(), "Brian Jack's Superstar Challenge (Europe).zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Game", 1);
        audit.members[0].evidence.member_name_display =
            "Brian Jack\\'s Superstar Challenge (Europe).ssd".to_string();
        audit.members[0].evidence_sources = vec![combined_evidence_source()];
        // No `SetResolution` at all: this is the combined-audit path, which
        // never uses `outcome.sets`.
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(
            plan.proposals.len(),
            1,
            "the verified archive must appear exactly once, not vanish"
        );
        let proposal = &plan.proposals[0];
        assert_eq!(proposal.state, ProposalState::Unsupported);
        assert!(!proposal.actionable);
        assert_eq!(proposal.proposed_basename, None);
        assert!(proposal.is_outer_archive);
        assert_eq!(plan.counts.unsupported, 1);
        assert_eq!(plan.counts.suggested, 0);
        assert!(
            proposal
                .blockers
                .iter()
                .any(|blocker| blocker.contains("backslash")),
            "the reason must name the actual cause, got {:?}",
            proposal.blockers
        );
    }

    /// A single-catalogue audit's outer-archive path
    /// (`derive_outer_archive_proposals`) must not gain a duplicate,
    /// unwanted "Unsupported" placeholder from the combined-audit reporting
    /// added by this fix - `evidence_sources` is the discriminator, and an
    /// ordinary single-catalogue member always leaves it empty.
    #[test]
    fn single_catalogue_verified_members_never_gain_a_combined_unsupported_duplicate() {
        let dir = temp();
        let archive = write(dir.path(), "ordinary.zip");
        // No `SetResolution` either, so `derive_outer_archive_proposals`
        // also produces nothing here - isolating exactly the code path this
        // fix touches.
        let audit = archive_audit(&archive, complete_pass(), "Game", 1);
        assert!(audit.members[0].evidence_sources.is_empty());
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn complete_set_with_an_unrelated_exact_member_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "mixed.zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Game A", 1);
        let mut extra = audit.members[0].clone();
        extra.evidence.index = 1;
        extra.verdict = Some(AuditVerdict::Exact {
            game_name: "Game B".to_string(),
            rom_name: "other.bin".to_string(),
            algorithm: "SHA-1",
        });
        audit.members.push(extra);
        audit.total_members = 2;
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![set_resolution(&archive, "Game A", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn complete_set_with_a_not_in_dat_member_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "extra.zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Game", 1);
        let mut extra = audit.members[0].clone();
        extra.evidence.index = 1;
        extra.verdict = Some(AuditVerdict::NotInDat);
        audit.members.push(extra);
        audit.total_members = 2;
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![set_resolution(&archive, "Game", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn duplicate_copy_of_a_required_member_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "duplicate.zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Game", 1);
        let mut duplicate = audit.members[0].clone();
        duplicate.evidence.index = 1;
        audit.members.push(duplicate);
        audit.total_members = 2;
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![set_resolution(&archive, "Game", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn duplicate_physical_member_index_with_different_exact_verdicts_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "duplicate-index.zip");
        let mut audit = archive_audit(&archive, complete_pass(), "Game", 2);
        audit.members[1].evidence.index = audit.members[0].evidence.index;
        let resolution = set_resolution(&archive, "Game", SetState::Complete, 2);

        assert!(
            !archive_exactly_matches_set(&audit, &resolution),
            "two evidence rows for one physical member index must not satisfy two required ROMs"
        );

        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![resolution];
        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn weak_ambiguous_or_missing_member_verdict_produces_no_proposal() {
        for verdict in [
            Some(AuditVerdict::Probable {
                game_name: "Game".to_string(),
                rom_name: "rom-0.bin".to_string(),
            }),
            Some(AuditVerdict::Ambiguous {
                detail: "conflicting evidence".to_string(),
            }),
            None,
        ] {
            let dir = temp();
            let archive = write(dir.path(), "weak.zip");
            let mut audit = archive_audit(&archive, complete_pass(), "Game", 1);
            audit.members[0].verdict = verdict;
            let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
            out.archives = vec![audit];
            out.sets = vec![set_resolution(&archive, "Game", SetState::Complete, 1)];
            let plan = build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel())
                .unwrap();
            assert!(plan.proposals.is_empty());
        }
    }

    #[test]
    fn replacing_the_outer_object_after_audit_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "changed.zip");
        let audit = archive_audit(&archive, complete_pass(), "Game", 1);
        std::fs::remove_file(&archive).unwrap();
        std::fs::write(&archive, b"replacement").unwrap();
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![audit];
        out.sets = vec![set_resolution(&archive, "Game", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn a_mismatched_dat_source_id_produces_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "source.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game", 1)];
        let mut resolution = set_resolution(&archive, "Game", SetState::Complete, 1);
        resolution.identity.source_id = "different-source".to_string();
        out.sets = vec![resolution];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn archive_suffixed_canonical_set_names_are_refused() {
        for game_name in ["Game.zip", "Game.ZIP", "Game.7z", "Game.7Z"] {
            let dir = temp();
            let archive = write(dir.path(), "old.zip");
            let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
            out.archives = vec![archive_audit(&archive, complete_pass(), game_name, 1)];
            out.sets = vec![set_resolution(&archive, game_name, SetState::Complete, 1)];
            let plan = build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel())
                .unwrap();
            assert_eq!(plan.proposals.len(), 1);
            assert_eq!(plan.proposals[0].state, ProposalState::Blocked);
            assert!(!plan.proposals[0].actionable);
        }
    }

    #[test]
    fn loose_and_outer_proposals_for_one_source_are_both_conflicts() {
        let dir = temp();
        let archive = write(dir.path(), "same.zip");
        let mut out = outcome(
            dir.path(),
            vec![entry_for(&archive, "same.zip", exact("Loose.zip"))],
            Vec::new(),
            None,
            false,
        );
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game", 1)];
        out.sets = vec![set_resolution(&archive, "Game", SetState::Complete, 1)];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert_eq!(plan.proposals.len(), 2);
        assert!(plan.proposals.iter().all(|proposal| {
            proposal.state == ProposalState::Conflict
                && !proposal.actionable
                && proposal
                    .collision
                    .as_ref()
                    .is_some_and(|collision| collision.kind == CollisionKind::DuplicateSource)
        }));
    }

    #[test]
    fn a_complete_one_set_7z_is_shown_but_never_renamed() {
        let dir = temp();
        let archive = write(dir.path(), "old.7z");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(
            &archive,
            complete_pass(),
            "Golden Axe (Europe)",
            3,
        )];
        out.sets = vec![set_resolution(
            &archive,
            "Golden Axe (Europe)",
            SetState::Complete,
            3,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(plan.proposals.len(), 1);
        let proposal = &plan.proposals[0];
        assert!(proposal.is_outer_archive);
        // Owner decision (26 Nov 2026): a 7z keeps its file name.
        assert_eq!(proposal.state, ProposalState::Unsupported);
        assert!(!proposal.actionable);
        assert_eq!(proposal.proposed_basename, None);
        assert!(
            proposal
                .blockers
                .iter()
                .any(|b| b.contains(crate::dat::rename_policy::KEEPS_ITS_NAME_WHY))
        );
    }

    #[test]
    fn a_verified_arcade_machine_game_gets_a_plan_with_no_file_move() {
        // Every arcade-machine system, at every place a plan names a file: a
        // complete set zip (outer archive) and a loose file. Only the
        // library title may change, so no proposal carries a new file name.
        for system in ["Arcade", "NeoGeo", "NeoGeo64", "Daphne"] {
            let dir = temp();
            let archive = write(dir.path(), "cliffhgr.zip");
            let loose = write(dir.path(), "laser.hdf");
            let mut out = outcome(
                dir.path(),
                vec![entry_for(&loose, "laser.hdf", exact("Friendly Title.hdf"))],
                Vec::new(),
                Some(system.into()),
                false,
            );
            out.archives = vec![archive_audit(
                &archive,
                complete_pass(),
                "Friendly Title",
                3,
            )];
            out.sets = vec![set_resolution(
                &archive,
                "Friendly Title",
                SetState::Complete,
                3,
            )];
            let plan = build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel())
                .unwrap();
            assert!(!plan.proposals.is_empty(), "{system}");
            for proposal in &plan.proposals {
                assert_eq!(proposal.proposed_basename, None, "{system}: {proposal:?}");
                assert!(!proposal.actionable, "{system}");
                assert_eq!(proposal.state, ProposalState::Unsupported, "{system}");
            }
        }
    }

    #[test]
    fn neo_geo_cd_still_gets_a_rename_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "old.zip");
        let mut out = outcome(
            dir.path(),
            Vec::new(),
            Vec::new(),
            Some("Neo Geo CD".into()),
            false,
        );
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 1)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Complete,
            1,
        )];
        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
        assert_eq!(plan.proposals.len(), 1);
        assert!(plan.proposals[0].proposed_basename.is_some());
    }

    #[test]
    fn the_zip_extension_is_preserved_in_the_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "x.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 1)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Complete,
            1,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals[0]
                .proposed_basename
                .as_deref()
                .unwrap()
                .ends_with(".zip")
        );
    }

    #[test]
    fn incomplete_set_state_produces_no_outer_archive_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "game.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 2)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Incomplete,
            2,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals.is_empty(),
            "Incomplete must never produce a proposal"
        );
    }

    #[test]
    fn needs_review_state_produces_no_outer_archive_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "game.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 2)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::NeedsReview(NeedsReviewReason::UnsupportedSetStructure),
            2,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals.is_empty(),
            "NeedsReview must never produce a proposal"
        );
    }

    #[test]
    fn bad_metadata_state_produces_no_outer_archive_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "game.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 2)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::BadMetadata(BadMetadataReason::NoDump),
            2,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals.is_empty(),
            "BadMetadata must never produce a proposal"
        );
    }

    // Regression: a disk-only set (a game declaring `<disk>`s and no `<rom>`s)
    // is classified from whole-run CHD evidence, not a per-archive ROM pass,
    // so it carries an empty `archive_path`. `derive_outer_archive_proposals`
    // keys resolutions by that path and only ever emits a proposal for a real
    // `.zip`/`.7z`/`.rar` archive whose own path is the lookup key, so a
    // disk-only resolution must never manufacture an outer-archive rename -
    // even when an unrelated archive on disk happens to share the set name.
    #[test]
    fn disk_only_set_with_empty_archive_path_produces_no_outer_archive_proposal() {
        let dir = temp();
        // A real, fully-audited archive that deliberately shares the disk-only
        // set's game name: a name-based (rather than path-based) grouping bug
        // would rename this to "Disk Only Game.zip".
        let archive = write(dir.path(), "unrelated.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(
            &archive,
            complete_pass(),
            "Disk Only Game",
            1,
        )];
        out.sets = vec![set_resolution(
            Path::new(""),
            "Disk Only Game",
            SetState::Complete,
            0,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            !plan
                .proposals
                .iter()
                .any(|proposal| proposal.is_outer_archive),
            "a disk-only set must never produce an outer-archive rename proposal"
        );
    }

    #[test]
    fn multiple_sets_in_one_archive_produce_no_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "mixed.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game A", 4)];
        out.sets = vec![
            set_resolution(&archive, "Game A", SetState::Complete, 4),
            set_resolution(&archive, "Game B", SetState::Complete, 4),
        ];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals.is_empty(),
            "a mixed/multi-set archive must never produce a proposal from either set"
        );
    }

    #[test]
    fn partial_archive_pass_produces_no_proposal_even_if_a_set_reports_complete() {
        let dir = temp();
        let archive = write(dir.path(), "game.zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(
            &archive,
            ArchivePassCompletion::Incomplete {
                reason: ArchivePassStopReason::RunLogicalBudget,
            },
            "Game (World)",
            2,
        )];
        // Even a (hypothetically inconsistent) Complete SetState must not
        // override a partial archive pass - this function re-verifies the
        // pass itself rather than trusting the state transitively.
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Complete,
            2,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(
            plan.proposals.is_empty(),
            "a partial archive pass must never produce a proposal"
        );
    }

    #[test]
    fn an_existing_destination_collision_refuses_the_outer_archive_proposal() {
        let dir = temp();
        let archive = write(dir.path(), "old.zip");
        // The proposed canonical name already exists as a sibling file.
        write(dir.path(), "Game (World).zip");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 1)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Complete,
            1,
        )];
        // The sibling index is built from `report.entries`, exactly as the
        // real audit populates it (every scanned file, archive included).
        out.report.entries.push(entry_for(
            &dir.path().join("Game (World).zip"),
            "Game (World).zip",
            AuditVerdict::NotInDat,
        ));

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(plan.proposals[0].state, ProposalState::Conflict);
        assert!(!plan.proposals[0].actionable);
    }

    #[test]
    fn a_non_zip_7z_rar_archive_path_is_never_proposed() {
        // `.rar` is deliberately excluded from this example now that RAR
        // outer-archive renaming is supported (`is_supported_archive_extension`
        // above); `.tar` stands in as a format `dat::archive` never produces
        // evidence for at all.
        let dir = temp();
        let archive = write(dir.path(), "game.tar");
        let mut out = outcome(dir.path(), Vec::new(), Vec::new(), None, false);
        out.archives = vec![archive_audit(&archive, complete_pass(), "Game (World)", 1)];
        out.sets = vec![set_resolution(
            &archive,
            "Game (World)",
            SetState::Complete,
            1,
        )];

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn ordinary_loose_file_proposals_are_unaffected_by_outer_archive_logic() {
        // Positive control: a completely ordinary loose-file proposal, with
        // no archive evidence anywhere in the outcome, behaves exactly as
        // before - `is_outer_archive` is false and nothing about the new
        // code path touches it.
        let dir = temp();
        let path = write(dir.path(), "goldenaxe.bin");
        let out = outcome(
            dir.path(),
            vec![entry_for(
                &path,
                "goldenaxe.bin",
                exact("Golden Axe (Europe).bin"),
            )],
            Vec::new(),
            None,
            false,
        );

        let plan =
            build_rename_plan(&out, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();

        assert_eq!(plan.proposals.len(), 1);
        assert!(!plan.proposals[0].is_outer_archive);
        assert_eq!(plan.proposals[0].state, ProposalState::Suggested);
        assert_eq!(
            plan.proposals[0].proposed_basename.as_deref(),
            Some("Golden Axe (Europe).bin")
        );
    }
}

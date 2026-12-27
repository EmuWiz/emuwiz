//! Turns one completed, single-source DAT audit outcome into the exact
//! records [`crate::database::Database::persist_library_dat_identity`] can
//! safely write - a pure projection of an audit the user already ran, never
//! a new scan, hash, or match.
//!
//! # Why this refuses a combined audit outright
//!
//! [`DatAuditOutcome::source_id`] is a real, durable DAT source identity
//! only for a single-source audit (`run_dat_audit`). A combined audit
//! (`run_combined_dat_audit`)'s flat `report.entries` verdict is merged
//! across every enabled source
//! (`merge_combined_evidence`/`combined_summary`) and the outcome's
//! `source_id` is the synthetic [`COMBINED_AUDIT_SOURCE_ID`] - per-entry
//! attribution to one real source does not exist in `report.entries` for
//! that shape (only `evidence_sources`, a list of *agreeing* observations,
//! carries it, and is a materially different shape from a
//! `library_dat_identities` row). Persisting from a combined outcome would
//! mean either attributing every match to a fake source or guessing which
//! of several real sources actually produced it - both refused here rather
//! than invented. `Database::persist_dat_audit_results` (the sibling
//! Arcade-set writer) already makes the identical choice: a combined audit
//! is never persisted by either, and `dat_sources_page.rs`'s combined-audit
//! completion handler never calls it.
//!
//! # Archive members: projected to the parent only when unambiguous
//!
//! `report.entries` is the per-physical-file comparison, so an archive row is
//! normally judged by its *outer* hash and lands as `NotInDat` even when its
//! one ROM member matches exactly. `project_archive_members_onto_parents`
//! therefore lifts a member result onto the outer archive's row, failing
//! closed: the pass must be complete and stable, every member must be exact
//! for one and the same DAT game, empty, or a known-ancillary file, and no
//! partial catalogue set may be involved. Collections, weak/ambiguous
//! members, unknown extra ROMs, nested archives and unreadable archives stay
//! unverified. The row's `audited_hashes` are the outer archive's (so the
//! usual freshness check invalidates it if the container changes) and
//! [`PersistedLibraryDatIdentity::archive_member`] records the member.
//! Arcade/MAME set verdicts remain `dat_set_audit_results`' job.
//!
//! # Completeness and negative verdicts
//!
//! Every verdict present in `report.entries` was decided against whatever
//! catalogue substrate the run actually parsed - a DAT file either parses
//! or lands in [`DatAuditOutcome::unreadable_catalogues`], never partially.
//! So a *positive* (identity-carrying) verdict remains fully trustworthy
//! regardless of walk truncation or a sibling unreadable DAT file: the file
//! it names really did match something in the catalogue that did load. A
//! *negative* verdict (`NotInDat` / `NoUsableEvidence`) is different: if
//! any DAT file in this source failed to parse, the loaded index is
//! provably incomplete, and "not in DAT" could be a false negative caused
//! only by the unread portion. This module therefore withholds negative
//! verdicts - never emits a record for them at all, rather than emitting
//! and relying on the database's own partial-run guard - whenever the run
//! is not proven complete (`outcome.truncated` or a non-empty
//! `unreadable_catalogues`), while every positive verdict from the same run
//! is still projected normally. A cancelled run never reaches this module:
//! `run_dat_audit`/`run_combined_dat_audit` return `Err(Cancelled)` before
//! producing any `DatAuditOutcome` at all, so there is nothing to project.

use super::archive::{ArchiveMemberStatus, ArchivePassCompletion};
use super::audit::AuditVerdict;
use super::index::DatRomRef;
use super::library_identity_summary::{
    ArchiveMemberProvenance, DatAuditCompleteness, DatVerificationState, LibraryDatIdentityQuery,
    LibraryItemHashes, PersistedLibraryDatIdentity, summarize_library_dat_identity,
};
use super::set::SetState;
use super::sources::audit_run::{
    COMBINED_AUDIT_SOURCE_ID, DatArchiveAudit, DatArchiveMemberAudit, DatAuditOutcome,
    safe_archive_member_name, unexamined_archive_paths,
};

/// One audited file's persistence-ready DAT identity, still keyed by the
/// audit's own path string. Archive-id association (which needs the
/// database) happens after this, never inside this pure projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedLibraryDatIdentity {
    pub local_path: String,
    pub identity: PersistedLibraryDatIdentity,
}

/// Why one audit entry was not projected. Every skip is accounted for, per
/// the existing bounded-diagnostics convention
/// (`unreadable_catalogues`/`unhashed`/...) - nothing is silently dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryDatIdentitySkipReason {
    /// The run's completeness makes a negative ("not in DAT") conclusion
    /// unsafe to persist for this entry - see this module's doc comment.
    /// A positive match from the same run is still persisted.
    NegativeConclusionUnsafe,
}

/// Everything one single-source audit is safe to persist, and everything it
/// explicitly is not, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryDatIdentityProjection {
    pub items: Vec<ProjectedLibraryDatIdentity>,
    pub skipped: Vec<(String, LibraryDatIdentitySkipReason)>,
    /// Whether this run's completeness allowed persisting negative
    /// verdicts. `Exhaustive` when the whole source parsed and the walk did
    /// not hit its ceiling; `Partial` otherwise (see this module's doc
    /// comment). Individual unexamined archives additionally mark their
    /// non-identity records `Partial` to preserve prior saved identities;
    /// successfully examined sibling files retain this run's completeness.
    pub completeness: DatAuditCompleteness,
}

/// Refuses to project a shape this module cannot safely attribute to one
/// real DAT source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryDatIdentityProjectionRefusal {
    /// `outcome.source_id` is the synthetic combined-audit id - see this
    /// module's doc comment.
    CombinedAudit,
}

impl std::fmt::Display for LibraryDatIdentityProjectionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CombinedAudit => f.write_str(
                "a combined multi-catalogue audit cannot be saved as one catalogue's identity",
            ),
        }
    }
}

impl std::error::Error for LibraryDatIdentityProjectionRefusal {}

/// Projects one completed, single-source [`DatAuditOutcome`] into the exact
/// records a caller can hand to
/// [`crate::database::Database::persist_library_dat_identity`] for each
/// safely-identified library item.
///
/// Pure: no I/O, no database access, no hashing, no DAT re-matching -
/// everything read here is already-computed data on `outcome`.
/// `audited_at` is caller-supplied (rather than read from the clock here)
/// so this stays a pure function; production callers pass the real current
/// timestamp, tests pass a fixed one.
pub fn project_dat_audit_for_library_identity(
    outcome: &DatAuditOutcome,
    audited_at: &str,
) -> Result<LibraryDatIdentityProjection, LibraryDatIdentityProjectionRefusal> {
    if outcome.source_id == COMBINED_AUDIT_SOURCE_ID {
        return Err(LibraryDatIdentityProjectionRefusal::CombinedAudit);
    }

    let completeness = if outcome.truncated || !outcome.unreadable_catalogues.is_empty() {
        DatAuditCompleteness::Partial
    } else {
        DatAuditCompleteness::Exhaustive
    };

    let mut items = Vec::with_capacity(outcome.report.entries.len());
    let mut skipped = Vec::new();
    let empty_hashes = LibraryItemHashes::default();
    let no_matched_refs: &[DatRomRef] = &[];
    let unexamined = unexamined_archive_paths(&outcome.archives);
    for entry in &outcome.report.entries {
        let content_incomplete = unexamined.contains(std::path::Path::new(&entry.local_path));
        // Defend persistence of previously constructed outcomes too, rather
        // than relying only on the audit runner's report normalization.
        let verdict = if content_incomplete && matches!(entry.verdict, AuditVerdict::NotInDat) {
            &AuditVerdict::NoUsableEvidence
        } else {
            &entry.verdict
        };
        // A loose CUE sheet stands for a whole disc. Its own match counts only
        // when the disc (sheet plus every referenced file) was verified for
        // that same entry; otherwise a positive verdict is withdrawn.
        let disc = outcome
            .loose_discs
            .iter()
            .find(|disc| disc.cue_path == entry.local_path);
        let withdrawn;
        let mut disc_members = Vec::new();
        let verdict = match (is_cue_path(&entry.local_path), disc, verdict) {
            (false, _, verdict) => verdict,
            (true, Some(disc), AuditVerdict::Exact { game_name, .. })
                if disc.verified_game.as_deref() == Some(game_name.as_str()) =>
            {
                disc_members = disc.members.clone();
                verdict
            }
            (true, _, verdict) if !is_positive(verdict) => verdict,
            (true, disc, _) => {
                withdrawn = AuditVerdict::Ambiguous {
                    detail: format!(
                        "the disc sheet alone is not the disc: {}",
                        disc.and_then(|disc| disc.detail.as_deref())
                            .unwrap_or("the disc's files were not judged together")
                    ),
                };
                &withdrawn
            }
        };
        let audited_hashes = outcome
            .known_hashes
            .get(&entry.local_path)
            .map(to_library_item_hashes)
            .unwrap_or_else(|| empty_hashes.clone());

        let query = LibraryDatIdentityQuery {
            outcome,
            verdict,
            matched_refs: no_matched_refs,
            audited_hashes: &audited_hashes,
            // Freshness at persist time is irrelevant to what is stored -
            // only `PersistedLibraryDatIdentity::audited_hashes` (below,
            // from the query above) is kept; `current_hashes` only affects
            // the throwaway `LibraryDatIdentitySummary.provenance_freshness`
            // this function never reads.
            current_hashes: None,
        };
        let summary = summarize_library_dat_identity(&query);

        if completeness == DatAuditCompleteness::Partial && summary.is_no_match() {
            skipped.push((
                entry.local_path.clone(),
                LibraryDatIdentitySkipReason::NegativeConclusionUnsafe,
            ));
            continue;
        }

        // Reuse the database's partial-result guard to preserve any prior
        // identity for this source. Valid sibling negatives stay exhaustive.
        let item_completeness = if content_incomplete && summary.is_no_match() {
            DatAuditCompleteness::Partial
        } else {
            completeness
        };
        let mut persisted = PersistedLibraryDatIdentity::from_summary(
            &summary,
            no_matched_refs,
            &audited_hashes,
            audited_at.to_string(),
            item_completeness,
        );
        // Content hashes for every file of the disc, so remote storage can
        // recheck the whole disc later. All or nothing: a partial list would
        // let one unrechecked track pass.
        let member_hashes: Vec<LibraryItemHashes> = disc_members
            .iter()
            .filter_map(|member| {
                outcome
                    .known_hashes
                    .get(member.path.to_string_lossy().as_ref())
                    .map(to_library_item_hashes)
            })
            .collect();
        persisted.disc_member_hashes = if member_hashes.len() == disc_members.len() {
            member_hashes
        } else {
            Vec::new()
        };
        persisted.disc_members = disc_members;
        persisted.raw_disks_as_dim = super::dim_contents::is_x68000(outcome.platform.as_deref());
        persisted.audit_file = outcome
            .known_hashes
            .get(&entry.local_path)
            .and_then(|hashes| hashes.fingerprint.clone());
        items.push(ProjectedLibraryDatIdentity {
            local_path: entry.local_path.clone(),
            identity: persisted,
        });
    }

    project_archive_members_onto_parents(
        outcome,
        audited_at,
        completeness,
        &mut items,
        &mut skipped,
    );

    Ok(LibraryDatIdentityProjection {
        items,
        skipped,
        completeness,
    })
}

fn is_cue_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
        })
}

fn is_positive(verdict: &AuditVerdict) -> bool {
    matches!(
        verdict,
        AuditVerdict::Exact { .. }
            | AuditVerdict::ExactMultipleCandidates { .. }
            | AuditVerdict::Probable { .. }
            | AuditVerdict::ProbableMultipleCandidates { .. }
    )
}

/// Member extensions that may sit next to a ROM without being a second game.
/// Deliberately tiny: an unknown member that is merely "not in the DAT" could
/// be another ROM, so anything outside this list blocks parent projection.
const ANCILLARY_EXTENSIONS: &[&str] = &[
    "txt", "nfo", "diz", "md", "url", "jpg", "jpeg", "png", "gif", "pdf", "xml", "htm", "html",
];

pub(super) fn is_ancillary_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ANCILLARY_EXTENSIONS
            .iter()
            .any(|a| ext.eq_ignore_ascii_case(a))
    })
}

/// Whether every member of a completely read archive that counts as part of a
/// game is an exact match, of whatever entry, and there is at least one.
pub(super) fn only_exact_members(archive: &DatArchiveAudit) -> bool {
    let exact =
        |member: &DatArchiveMemberAudit| matches!(member.verdict, Some(AuditVerdict::Exact { .. }));
    matches!(archive.completion, ArchivePassCompletion::Complete)
        && archive.members.iter().any(exact)
        && archive.members.iter().all(|member| {
            !member.evidence.is_nested_archive
                && (exact(member)
                    || matches!(member.evidence.status, ArchiveMemberStatus::EmptyFile)
                    || is_ancillary_name(&member.evidence.member_name_display))
        })
}

/// The one member whose exact identity may stand for the whole ZIP/7z, or
/// `None` (fail closed) unless *every* member is accounted for: a complete,
/// stable pass; no nested archive or unsafe name; each member either exact
/// for one and the same DAT game, empty, or a known-ancillary file the DAT
/// does not claim. Anything weak, ambiguous, unreadable or unknown blocks it.
fn parent_representative_member<'a>(
    outcome: &DatAuditOutcome,
    archive: &'a DatArchiveAudit,
) -> Option<&'a DatArchiveMemberAudit> {
    if !matches!(archive.completion, ArchivePassCompletion::Complete)
        || archive.outer_identity.is_none()
        || !matches!(archive.format.as_str(), "zip" | "7z" | "rar")
    {
        return None;
    }
    // An arcade-machine archive whose set has every ROM: a file the set does
    // not list (a laserdisc game's added data) is an extra, not a second game.
    let extras_are_fine = outcome
        .sets
        .iter()
        .any(|set| set.archive_path == archive.archive_path && arcade_roms_complete(outcome, set));
    // The one machine whose ROMs the archive holds in full: a ROM of another
    // game that is also in the file is an extra, not a second game.
    let whole_game: Option<&str> = {
        let mut whole = outcome.sets.iter().filter(|set| {
            set.archive_path == archive.archive_path && arcade_roms_complete(outcome, set)
        });
        match (whole.next(), whole.next()) {
            (Some(only), None) => Some(only.identity.game_name.as_str()),
            _ => None,
        }
    };
    let mut representative: Option<(&DatArchiveMemberAudit, &str)> = None;
    for member in &archive.members {
        let name = &member.evidence.member_name_display;
        if member.evidence.is_nested_archive || !safe_archive_member_name(name) {
            return None;
        }
        match (&member.evidence.status, &member.verdict) {
            (ArchiveMemberStatus::EmptyFile, _) => {}
            (ArchiveMemberStatus::HashComplete, Some(AuditVerdict::Exact { game_name, .. }))
                if whole_game.is_some_and(|whole| whole != game_name) => {}
            (ArchiveMemberStatus::HashComplete, Some(AuditVerdict::Exact { game_name, .. })) => {
                match representative {
                    Some((_, known)) if known != game_name => return None,
                    Some(_) => {}
                    None => representative = Some((member, game_name)),
                }
            }
            (
                ArchiveMemberStatus::HashComplete,
                Some(AuditVerdict::NotInDat | AuditVerdict::NoUsableEvidence),
            ) if is_ancillary_name(name) || extras_are_fine => {}
            _ => return None,
        }
    }
    let (member, game) = representative?;
    // A game this archive only partly holds is not a verified game.
    let partial_set = outcome.sets.iter().any(|set| {
        set.archive_path == archive.archive_path
            && set.identity.game_name == game
            && set.state != SetState::Complete
            && !arcade_roms_complete(outcome, set)
    });
    (!partial_set).then_some(member)
}

/// A disc archive whose every track is exactly a track of ONE catalogue game
/// and whose only difference from that game is the cue sheet (text written by
/// whatever tool made the copy). Fails closed: every other member must be
/// exact for that same game (one candidate only), empty, or ancillary; the
/// game must have no track unmatched except cue sheets; no bad or borrowed
/// member; the archive holds no other data file. Returns the first exact track.
fn cue_sheet_only_difference<'a>(
    outcome: &DatAuditOutcome,
    archive: &'a DatArchiveAudit,
) -> Option<&'a DatArchiveMemberAudit> {
    if !matches!(archive.completion, ArchivePassCompletion::Complete)
        || archive.outer_identity.is_none()
        || !matches!(archive.format.as_str(), "zip" | "7z" | "rar")
    {
        return None;
    }
    let mut representative: Option<(&DatArchiveMemberAudit, &str)> = None;
    let (mut tracks, mut cues) = (0_usize, 0_usize);
    for member in &archive.members {
        let name = &member.evidence.member_name_display;
        if member.evidence.is_nested_archive || !safe_archive_member_name(name) {
            return None;
        }
        match (&member.evidence.status, &member.verdict) {
            (ArchiveMemberStatus::EmptyFile, _) => {}
            (ArchiveMemberStatus::HashComplete, Some(AuditVerdict::Exact { game_name, .. })) => {
                match representative {
                    Some((_, known)) if known != game_name => return None,
                    Some(_) => {}
                    None => representative = Some((member, game_name)),
                }
                tracks += 1;
            }
            (
                ArchiveMemberStatus::HashComplete,
                Some(AuditVerdict::NotInDat | AuditVerdict::NoUsableEvidence),
            ) if is_cue_path(name) => cues += 1,
            (
                ArchiveMemberStatus::HashComplete,
                Some(AuditVerdict::NotInDat | AuditVerdict::NoUsableEvidence),
            ) if is_ancillary_name(name) => {}
            _ => return None,
        }
    }
    let (member, game) = representative?;
    if cues == 0 {
        return None;
    }
    let set = outcome
        .sets
        .iter()
        .find(|set| set.archive_path == archive.archive_path && set.identity.game_name == game)?;
    let missing: Vec<&String> = set
        .members_required
        .iter()
        .filter(|name| !set.members_verified.contains(name))
        .collect();
    let only_cue_sheets_missing =
        !missing.is_empty() && missing.iter().all(|name| is_cue_path(name));
    // Every track of the archive is one distinct verified entry of the game.
    let all_tracks_distinct = set.members_verified.len() == tracks;
    (set.state == SetState::Incomplete
        && only_cue_sheets_missing
        && all_tracks_distinct
        && set.members_bad.is_empty()
        && set.members_borrowed.is_empty()
        && set.disks_required.is_empty())
    .then_some(member)
}

/// Projects a safe exact member result onto the outer archive's own row.
/// `audited_hashes` is the *outer* archive's, so the existing freshness
/// comparison (archive hash vs library hash) invalidates it if the container
/// changes; the member's own hash lives in `hash_evidence`.
fn project_archive_members_onto_parents(
    outcome: &DatAuditOutcome,
    audited_at: &str,
    completeness: DatAuditCompleteness,
    items: &mut Vec<ProjectedLibraryDatIdentity>,
    skipped: &mut Vec<(String, LibraryDatIdentitySkipReason)>,
) {
    for archive in &outcome.archives {
        // An arcade set whose shared chips match several machines is judged
        // as the machine its archive is named for, but only once that
        // machine's whole manifest was verified (a Complete set).
        let narrowed = narrow_named_arcade_archive(outcome, archive);
        let archive = narrowed.as_ref().unwrap_or(archive);
        // TOSEC lists every disk of an X68000 game as an entry of its own;
        // the whole archive is judged, also when it is only partly there.
        let judged = match super::dim_contents::judge_archive(outcome, archive) {
            Some((_, None)) => continue,
            Some((member, Some(verdict))) => Some((member, verdict)),
            None => None,
        };
        let mut cue_sheet_differs = false;
        let Some(member) = judged
            .as_ref()
            .map(|(member, _)| *member)
            .or_else(|| parent_representative_member(outcome, archive))
            .or_else(|| {
                let member = cue_sheet_only_difference(outcome, archive)?;
                cue_sheet_differs = true;
                Some(member)
            })
        else {
            continue;
        };
        let verdict = judged.as_ref().map(|(_, verdict)| verdict);
        let (Some(verdict), Some(hashes)) =
            (verdict.or(member.verdict.as_ref()), &member.evidence.hashes)
        else {
            continue;
        };
        let matched_refs = match verdict {
            AuditVerdict::Exact { .. } => member.matched_refs.as_slice(),
            _ => &[],
        };
        let local_path = archive.archive_path.to_string_lossy().into_owned();
        let Some(outer) = outcome
            .known_hashes
            .get(&local_path)
            .map(to_library_item_hashes)
        else {
            continue;
        };
        if outer.sha256.is_none()
            && outer.sha1.is_none()
            && outer.md5.is_none()
            && outer.crc32.is_none()
        {
            continue; // no baseline to ever prove freshness against
        }
        // A positive whole-file verdict for the outer archive already stands.
        let existing = items.iter().position(|item| item.local_path == local_path);
        if existing.is_some_and(|at| items[at].identity.carries_identity()) {
            continue;
        }
        let member_hashes = LibraryItemHashes {
            size_bytes: Some(member.evidence.logical_size),
            crc32: Some(hashes.crc32.clone()),
            md5: Some(hashes.md5.clone()),
            sha1: Some(hashes.sha1.clone()),
            sha256: Some(hashes.sha256.clone()),
        };
        let summary = summarize_library_dat_identity(&LibraryDatIdentityQuery {
            outcome,
            verdict,
            matched_refs,
            audited_hashes: &member_hashes,
            current_hashes: None,
        });
        let algorithm = match &summary.verification_state {
            DatVerificationState::VerifiedSingleMatch { algorithm } => Some(algorithm.clone()),
            _ if judged.is_some() => None,
            _ => continue,
        };
        let mut identity = PersistedLibraryDatIdentity::from_summary(
            &summary,
            matched_refs,
            &member_hashes,
            audited_at.to_string(),
            completeness,
        );
        identity.archive_member = algorithm.map(|algorithm| ArchiveMemberProvenance {
            member_name: member.evidence.member_name_display.clone(),
            member_index: member.evidence.index,
            archive_format: archive.format.clone(),
            algorithm,
            cue_sheet_differs,
        });
        identity.audited_hashes = outer;
        identity.raw_disks_as_dim = super::dim_contents::is_x68000(outcome.platform.as_deref());
        identity.audit_file = outcome
            .known_hashes
            .get(&local_path)
            .and_then(|hashes| hashes.fingerprint.clone());
        let projected = ProjectedLibraryDatIdentity {
            local_path,
            identity,
        };
        match existing {
            Some(at) => items[at] = projected,
            None => items.push(projected),
        }
        skipped.retain(|(path, _)| path != &archive.archive_path.to_string_lossy());
    }
}

/// The archive with each shared-chip member narrowed to the machine the
/// archive is named for, when that machine's set is Complete. `None` when
/// nothing is narrowed. Name never verifies: every required member of the
/// named machine has already matched by checksum for the set to be Complete.
/// An arcade-machine set whose ROMs are all present is the game the file
/// holds, whether or not its disks (laserdisc video) are in the same file.
fn arcade_roms_complete(outcome: &DatAuditOutcome, set: &super::set::SetResolution) -> bool {
    outcome
        .platform
        .as_deref()
        .is_some_and(super::library_verification::is_arcade_machine_system)
        && set.roms_complete()
}

fn narrow_named_arcade_archive(
    outcome: &DatAuditOutcome,
    archive: &DatArchiveAudit,
) -> Option<DatArchiveAudit> {
    let stem = archive.archive_path.file_stem()?.to_str()?;
    let complete: Vec<&super::set::SetResolution> = outcome
        .sets
        .iter()
        .filter(|set| {
            set.archive_path == archive.archive_path
                && (set.state == SetState::Complete || arcade_roms_complete(outcome, set))
        })
        .collect();
    // The machine the archive is named for; else, when the archive's name is
    // none of the machines, the one machine whose whole manifest the archive
    // holds (the set audit only leaves one Complete when no other does). The
    // name decides nothing in the second case.
    let (game, by_name) = match complete.iter().find(|set| set.identity.game_name == stem) {
        Some(set) => (set.identity.game_name.as_str(), true),
        None => match complete.as_slice() {
            [only] => (only.identity.game_name.as_str(), false),
            _ => return None,
        },
    };
    let mut narrowed = archive.clone();
    let mut changed = false;
    for member in &mut narrowed.members {
        let Some(AuditVerdict::ExactMultipleCandidates { algorithm, .. }) = &member.verdict else {
            continue;
        };
        let algorithm = *algorithm;
        let named = if by_name {
            super::set::named_arcade_refs(&archive.archive_path, &member.matched_refs)
        } else {
            let refs: Vec<_> = member
                .matched_refs
                .iter()
                .filter(|candidate| candidate.game_name == game)
                .cloned()
                .collect();
            (!refs.is_empty()).then_some(refs)
        };
        let Some(named) = named else {
            continue;
        };
        member.verdict = Some(AuditVerdict::Exact {
            game_name: game.to_string(),
            rom_name: named[0].rom_name.clone(),
            algorithm,
        });
        member.matched_refs = named;
        changed = true;
    }
    changed.then_some(narrowed)
}

fn to_library_item_hashes(
    hashes: &super::sources::audit_run::AuditedFileHashes,
) -> LibraryItemHashes {
    LibraryItemHashes {
        size_bytes: hashes.size_bytes,
        crc32: hashes.crc32.clone(),
        md5: hashes.md5.clone(),
        sha1: hashes.sha1.clone(),
        sha256: hashes.sha256.clone(),
    }
}

#[cfg(test)]
mod archive_parent_e2e;
#[cfg(test)]
mod tests;

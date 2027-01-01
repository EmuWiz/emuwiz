//! Exact-duplicate review: a byte-identical-only duplicate scan, evidenced
//! group report, and quarantine plan - independent of any DAT match.
//!
//! # What "exact duplicate" means here
//!
//! A group is reported only when, for every member: it is a regular,
//! readable file; its byte length is identical to every other member's;
//! and a full-physical-file **SHA-256** is identical - computed over the
//! complete physical file by [`hash_full_file_sha256`], never merely an
//! archive member's decompressed stream. SHA-256 is the sole authority
//! for whether a group forms; nothing else in this module may substitute
//! for it.
//!
//! This crate's existing full-file CRC32/MD5/SHA-1 primitive
//! ([`crate::identity_source::hashing::hash_file`]) is still used, but
//! only for **candidate narrowing**: two files that already disagree on
//! size, CRC32, MD5, or SHA-1 can never be exact duplicates either, so
//! checking those first (cheap, and already computed elsewhere in this
//! codebase) avoids paying for a full SHA-256 pass over files that were
//! never going to match. That triple is retained for this narrowing role,
//! for cache lookups, and for the pairwise live re-proof
//! ([`super::duplicate::prove_duplicate_content`]) every quarantine
//! build/apply below still goes through unchanged - **not** because three
//! weaker algorithms agreeing is described as cryptographically stronger
//! than one SHA-256 match. It is not: this module never claims that, and
//! a group is never authorized by the legacy triple alone (see
//! [`exact_bytes_match`], the one pure predicate that decides whether two
//! members belong in the same group, and which reads only `size_bytes`
//! and `sha256`).
//!
//! This is inherently, structurally unable to call the excluded cases
//! "exact": a ZIP's own bytes are never equal to one of its members' bytes;
//! a CUE/GDI launcher's own bytes are never equal to a CHD's; an N64 ROM's
//! big-endian bytes are never equal to its byte-swapped twin's; a headered
//! NES dump's bytes are never equal to its unheadered twin's; two releases
//! that merely match the same DAT game entry are grouped only when their
//! *bytes* also agree, never on catalogue identity alone. No taxonomy rule
//! is needed to carve these out - full-file byte equality alone can never
//! produce a false match for any of them, which is also exactly the
//! distinction [`crate::platform_evidence_fusion::duplicate_taxonomy`]
//! already codifies (`ExactPhysicalDuplicate` vs. `ExactNormalizedDuplicate`
//! vs. `SameDatRelease`) for its own, heavier, identity-orchestrated
//! reporting pipeline - this module is the lightweight, DAT-independent
//! path to the same `ExactPhysicalDuplicate` concept for a chaotic source
//! scan that may have no DAT match at all.
//!
//! # Revalidated before every apply
//!
//! A scan's evidence is a snapshot; the source tree is not read-locked
//! between preview and apply. [`build_exact_duplicate_group_proposals`]
//! therefore re-hashes the retained copy and every redundant copy with
//! [`hash_full_file_sha256`] immediately before building a move proposal
//! and refuses the whole group (never a partial proposal list) if either
//! side's size or SHA-256 no longer matches the scan's own recorded
//! evidence - a file changed between preview and apply fails closed
//! rather than being moved on stale authority. This is on top of, not
//! instead of, the existing pairwise [`prove_duplicate_content`] re-proof.
//!
//! # Reuse, not a second engine
//!
//! - Full-file identity: [`crate::identity_source::hashing::hash_file`]
//!   (legacy triple, narrowing only) plus this module's own
//!   [`hash_full_file_sha256`], which reuses the same safe-open primitive
//!   ([`crate::safe_read::open_bounded_read`]) and the same
//!   changed-while-reading guard
//!   ([`crate::identity_source::hashing::FileFingerprint`]) `hash_file`
//!   itself is built on - not a new, separately-reviewed file-opening path.
//! - Content proof: [`super::duplicate::{prove_duplicate_content,
//!   DuplicateHashCache}`] - unchanged, called exactly as
//!   [`super::quarantine`] already calls it.
//! - Quarantine destinations, transaction build/apply/rollback:
//!   [`super::quarantine::{quarantine_destination, build_quarantine_transaction,
//!   apply_quarantine_transaction, rollback_quarantine_transaction}`] -
//!   unchanged. This module only produces the [`RepairProposal`]s and picks
//!   the survivor path; every mutation, journal, preflight, and rollback
//!   guarantee is exactly what those functions already provide.
//! - CUE/GDI ownership: [`crate::ingestion::cue_bin::resolve_cue_all_files`]
//!   / [`crate::ingestion::gdi::resolve_gdi_all_tracks`] - the same parsers
//!   `playing_library::matching` uses, no second CUE/GDI parser.
//! - Dependencies (sheets, playlists, links): [`super::duplicate_dependencies`] -
//!   the same parser, no second M3U parser.
//!
//! What is genuinely new: grouping candidates by full-file SHA-256 without
//! requiring a prior DAT match ([`scan_exact_duplicates`]); canonical-copy
//! selection by trusted-root/elected-library evidence rather than DAT
//! canonical-name evidence ([`select_canonical_copy`] - deliberately
//! separate from [`super::quarantine::select_survivor`], which answers a
//! different question for the existing DAT-scan-driven flow and is left
//! completely unchanged); the multi-file (CUE/GDI/M3U) release protection
//! pass (the private `multi_file_protection_for`, applied inside
//! [`scan_exact_duplicates`]); and the pre-apply SHA-256 revalidation
//! described above.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sha2::{Digest, Sha256};

use crate::identity_source::hashing::{
    Crc32, FileFingerprint, MAX_AUTOMATIC_HASH_BYTES, hash_file,
};
use crate::ingestion::cue_bin::resolve_cue_all_files;
use crate::ingestion::gdi::resolve_gdi_all_tracks;
use crate::safe_read::TrustedRoots;
use crate::safe_read::open_bounded_read;

use super::duplicate::{DuplicateHashCache, DuplicatePairClassification, prove_duplicate_content};
use super::duplicate_dependencies::{Dependencies, Ownership, is_descriptor};
use super::duplicate_storage::{
    FileStorage, StorageClass, StorageMap, StorageRefusal, check_keeper_before_move,
    physically_recoverable,
};
use super::proposal::{RepairAction, RepairProposal, RepairProposalId, SafetyState};
use super::quarantine::quarantine_destination;

/// Full-physical-file identity: size plus SHA-256, both covering the
/// complete outer file - never an archive member's decompressed stream.
/// This is the only evidence [`exact_bytes_match`] is allowed to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullFileIdentity {
    pub size_bytes: u64,
    pub sha256: String,
}

/// The one predicate that decides whether two members belong in the same
/// exact-duplicate group. Pure and total: it reads only `size_bytes` and
/// `sha256`, never the legacy CRC32/MD5/SHA-1 triple, so a caller cannot
/// accidentally authorize a group on legacy-hash agreement alone even if a
/// future change starts passing more evidence around.
pub fn exact_bytes_match(a: &FullFileIdentity, b: &FullFileIdentity) -> bool {
    a.size_bytes == b.size_bytes && a.sha256 == b.sha256
}

/// Why a full-file SHA-256 could not be computed or trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullHashRefusal {
    NotReadable(String),
    TooLarge {
        bytes: u64,
        maximum: u64,
    },
    Cancelled,
    ReadFailed(String),
    /// The file's size or content changed between the size observed before
    /// reading and the size observed after - the digest describes neither
    /// version, so nothing is trusted.
    ChangedWhileReading,
}

impl std::fmt::Display for FullHashRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReadable(detail) => write!(formatter, "not readable: {detail}"),
            Self::TooLarge { bytes, maximum } => {
                write!(formatter, "{bytes} bytes exceeds the {maximum}-byte bound")
            }
            Self::Cancelled => formatter.write_str("cancelled"),
            Self::ReadFailed(detail) => write!(formatter, "read failed: {detail}"),
            Self::ChangedWhileReading => {
                formatter.write_str("the file changed while it was being hashed")
            }
        }
    }
}

/// Computes a full-physical-file SHA-256 (and the exact size it covered),
/// streamed in bounded chunks through the same safe-open primitive
/// ([`open_bounded_read`]) and the same before/after
/// [`FileFingerprint`] changed-while-reading guard
/// [`crate::identity_source::hashing::hash_file`] itself uses - this is
/// not a second, separately-reviewed file-opening path. Reads only the
/// physical file named by `path`; never opens, lists, or hashes anything
/// inside it as an archive.
pub fn hash_full_file_sha256(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<FullFileIdentity, FullHashRefusal> {
    hash_full_file_sha256_inner(
        path,
        trusted,
        cancel,
        None,
        FileFingerprint::observe,
        || {},
        || {},
    )
}

/// Hash only the object observed by `expected`. Used when a caller has already
/// bound a user action to one file identity before starting the read.
pub fn hash_full_file_sha256_bound(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    expected: &FileFingerprint,
) -> Result<FullFileIdentity, FullHashRefusal> {
    hash_full_file_sha256_inner(
        path,
        trusted,
        cancel,
        Some(expected),
        FileFingerprint::observe,
        || {},
        || {},
    )
}

fn hash_full_file_sha256_inner(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    expected: Option<&FileFingerprint>,
    observe: impl Fn(&Path) -> Option<FileFingerprint>,
    before_open: impl FnOnce(),
    after_open: impl FnOnce(),
) -> Result<FullFileIdentity, FullHashRefusal> {
    let before = observe(path).ok_or_else(|| {
        FullHashRefusal::NotReadable(format!("{} is not a readable regular file", path.display()))
    })?;
    if expected.is_some_and(|expected| expected != &before) {
        return Err(FullHashRefusal::ChangedWhileReading);
    }
    #[cfg(not(unix))]
    if expected.is_some() {
        return Err(FullHashRefusal::ChangedWhileReading);
    }
    if before.size_bytes > MAX_AUTOMATIC_HASH_BYTES {
        return Err(FullHashRefusal::TooLarge {
            bytes: before.size_bytes,
            maximum: MAX_AUTOMATIC_HASH_BYTES,
        });
    }
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err(FullHashRefusal::Cancelled);
    }

    before_open();
    let file = open_bounded_read(path, trusted)
        .map_err(|refusal| FullHashRefusal::NotReadable(refusal.detail()))?;
    let mut reader = file.into_file();
    after_open();

    // The path can be replaced and restored before the final observation.
    // Bind the bytes to the object observed before opening, not just to the
    // path that happens to exist after hashing.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = reader
            .metadata()
            .map_err(|_| FullHashRefusal::ChangedWhileReading)?;
        if !before
            .object
            .is_some_and(|stamp| stamp.device == opened.dev() && stamp.inode == opened.ino())
        {
            return Err(FullHashRefusal::ChangedWhileReading);
        }
    }

    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    let mut total: u64 = 0;
    loop {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(FullHashRefusal::Cancelled);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| FullHashRefusal::ReadFailed(error.kind().to_string()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total = total.saturating_add(read as u64);
    }

    let after = observe(path).ok_or(FullHashRefusal::ChangedWhileReading)?;
    if after != before || after.size_bytes != total {
        return Err(FullHashRefusal::ChangedWhileReading);
    }

    Ok(FullFileIdentity {
        size_bytes: total,
        sha256: hex(&hasher.finalize()),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One candidate file excluded from consideration, and why - never
/// silently dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludedCandidate {
    pub path: PathBuf,
    pub reason: String,
}

/// One member of an exact-duplicate group, with the evidence
/// [`select_canonical_copy`] used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactDuplicateMember {
    pub path: PathBuf,
    pub in_trusted_root: bool,
    pub elected_in_library: bool,
    /// Where the file lives, as observed when it was compared.
    pub storage: FileStorage,
    /// A disc-set descriptor (CUE, GDI, M3U, CCD, MDS), or a file one refers
    /// to: it is not an independent file.
    pub part_of_set: bool,
    /// A scanned library link that points at this file.
    pub linked_from: Option<PathBuf>,
    /// Saves and save states of the player's that only this copy finds, by
    /// its name or place ([`super::duplicate_saves`]). The caller fills it in.
    pub own_saves: usize,
    /// Why a front end's list needs exactly this file
    /// ([`super::front_end_lists`]). The caller fills it in.
    pub listed_in: Option<super::front_end_lists::NeededByList>,
    /// Every list that names this file. The caller fills it in.
    pub named_in: Vec<PathBuf>,
    /// The copies have different names, and these emulators are set up here
    /// whose saves EmuWiz cannot look through. The caller fills it in.
    pub saves_unchecked: Option<String>,
}

impl ExactDuplicateMember {
    /// Why this copy cannot be the one that is moved, when something in the
    /// library depends on it being exactly here.
    pub fn needed_here(&self) -> Option<&'static str> {
        if self.part_of_set {
            Some("it belongs to a multi-file disc set")
        } else if self.elected_in_library {
            Some("a published playing library uses it")
        } else if self.linked_from.is_some() {
            Some("a link in the library points at it")
        } else if self.own_saves > 0 {
            Some("your saves are found by its name and place")
        } else if let Some(listed) = &self.listed_in {
            Some(if listed.own_data {
                "a game list holds something of yours for it (a favourite, play count, \
                 collection or playlist entry)"
            } else {
                "a game list names it and not the other copy"
            })
        } else {
            None
        }
    }
}

/// How (or whether) a canonical copy to retain was determined - always
/// derived from actual evidence, never invented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalRecommendation {
    /// Exactly one member sits inside a user-designated trusted root.
    TrustedRoot(PathBuf),
    /// Exactly one member is already used by a published/elected library
    /// (a caller-supplied set of paths, e.g. from a `PlayingLibraryPlan`'s
    /// own operations - this module never reads or depends on that type).
    ElectedLibrary(PathBuf),
    /// Neither trusted-root nor elected-library evidence distinguishes a
    /// unique member. Never resolved by path order, mtime, or any other
    /// invented tie-break - the user must choose.
    RequiresUserChoice,
    /// A person explicitly chose this copy, via [`apply_user_choice`],
    /// because no automatic evidence distinguished one. Never produced by
    /// [`select_canonical_copy`] itself - this is the one honest way a
    /// `RequiresUserChoice` group becomes quarantine-ready, and it is
    /// always labelled as a person's own decision, never presented as
    /// trusted-root or elected-library evidence it does not have.
    UserChosen(PathBuf),
    /// Evidence recorded by the library agrees on one copy, via
    /// [`recommend_keeper`]. Only ever a suggestion the user may override.
    Evidence { path: PathBuf, reason: String },
}

impl CanonicalRecommendation {
    pub fn retained_path(&self) -> Option<&Path> {
        match self {
            Self::TrustedRoot(path) | Self::ElectedLibrary(path) | Self::UserChosen(path) => {
                Some(path)
            }
            Self::Evidence { path, .. } => Some(path),
            Self::RequiresUserChoice => None,
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::TrustedRoot(path) => format!(
                "'{}' is the only copy inside a user-designated trusted root",
                path.display()
            ),
            Self::ElectedLibrary(path) => format!(
                "'{}' is the only copy already used by a published/elected library",
                path.display()
            ),
            Self::RequiresUserChoice => {
                "no trusted-root or elected-library evidence distinguishes a unique copy; \
                 the user must choose which copy to keep"
                    .to_string()
            }
            Self::UserChosen(path) => {
                format!("'{}' was chosen to keep by the user", path.display())
            }
            Self::Evidence { path, reason } => format!("'{}': {reason}", path.display()),
        }
    }
}

/// Re-derives an [`ExactDuplicateGroup`] after a person has chosen which
/// member to keep, for a group [`select_canonical_copy`] itself left as
/// [`CanonicalRecommendation::RequiresUserChoice`]. `chosen` must be one of
/// `group.members` - never a path the scan never actually saw. Recomputes
/// `redundant_paths`, `reclaimable_bytes`, and `readiness` from the same
/// rules [`scan_exact_duplicates`] itself applies (a blocked multi-file
/// relationship still blocks the group; nothing about a manual choice
/// overrides that safety check).
pub fn apply_user_choice(
    group: &ExactDuplicateGroup,
    chosen: &Path,
) -> Result<ExactDuplicateGroup, String> {
    if !group.members.iter().any(|member| member.path == chosen) {
        return Err(format!(
            "'{}' is not a member of this exact-duplicate group",
            chosen.display()
        ));
    }
    if group.recommendation.retained_path() == Some(chosen) {
        // The same copy the scan itself settled on: its own whole-release
        // analysis still holds.
        let mut same = group.clone();
        same.recommendation = CanonicalRecommendation::UserChosen(chosen.to_path_buf());
        return Ok(same);
    }
    Ok(resolve_group(
        group,
        CanonicalRecommendation::UserChosen(chosen.to_path_buf()),
    ))
}

/// What a group means once `recommendation` names the copy to keep. Fails
/// closed: a copy something else depends on is never the one moved, and a
/// copy on weaker storage is never kept in place of a local one.
fn resolve_group(
    group: &ExactDuplicateGroup,
    recommendation: CanonicalRecommendation,
) -> ExactDuplicateGroup {
    let mut resolved = group.clone();
    let kept = recommendation
        .retained_path()
        .and_then(|path| group.members.iter().find(|member| member.path == path));
    let Some(kept) = kept else {
        return resolved;
    };
    let redundant: Vec<&ExactDuplicateMember> = group
        .members
        .iter()
        .filter(|member| member.storage.object() != kept.storage.object())
        .collect();
    resolved.redundant_paths = redundant.iter().map(|member| member.path.clone()).collect();
    resolved.reclaimable_bytes = group.size_bytes * redundant.len() as u64;
    resolved.recoverable_bytes =
        physically_recoverable(redundant.iter().map(|member| &member.storage));
    resolved.readiness = if let MultiFileProtection::Blocked(reason) = &group.multi_file {
        GroupQuarantineReadiness::Blocked(reason.clone())
    } else if let Some((member, why)) = redundant
        .iter()
        .find_map(|member| member.needed_here().map(|why| (member, why)))
    {
        GroupQuarantineReadiness::Blocked(format!(
            "'{}' cannot be moved because {why}",
            member.path.display()
        ))
    } else if let Some(stronger) = redundant
        .iter()
        .find(|member| member.storage.class < kept.storage.class)
    {
        GroupQuarantineReadiness::Blocked(format!(
            "'{}' is {}, but the chosen copy is {}; the more dependable copy is never given up",
            stronger.path.display(),
            stronger.storage.class.label(),
            kept.storage.class.label()
        ))
    } else {
        // No copy that would move is part of a set, so only the kept one can be.
        resolved.multi_file = MultiFileProtection::NotMultiFile;
        GroupQuarantineReadiness::Safe
    };
    resolved.recommendation = recommendation;
    resolved
}

/// Marks a whole group as never to be changed, for a reason the caller knows
/// and the bytes cannot show (for example an arcade set, whose file name is
/// part of its identity). Survives any later keeper choice.
pub fn protect_group(group: &mut ExactDuplicateGroup, reason: &str) {
    group.multi_file = MultiFileProtection::Blocked(reason.to_string());
    group.readiness = GroupQuarantineReadiness::Blocked(reason.to_string());
    group.recommendation = CanonicalRecommendation::RequiresUserChoice;
    group.redundant_paths.clear();
    group.reclaimable_bytes = 0;
    group.recoverable_bytes = 0;
}

/// The name without a file manager's copy marker: `Game (copy 2)`, `Game (copy)`,
/// `Game - Copy`, `Game - Copy (2)` or `Game (1)` all yield `Game`. Region,
/// revision, disc and translation tags are never markers.
fn without_copy_marker(stem: &str) -> Option<&str> {
    let numbered = |text: &str, open: &str| -> Option<usize> {
        let inner = text.strip_suffix(')')?;
        let at = inner.rfind(open)?;
        let digits = &inner[at + open.len()..];
        ((1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
            .then_some(at)
    };
    let lower = stem.to_ascii_lowercase();
    let cut = lower
        .strip_suffix(" (copy)")
        .map(str::len)
        .or_else(|| numbered(&lower, " (copy "))
        .or_else(|| lower.strip_suffix(" - copy").map(str::len))
        .or_else(|| numbered(&lower, " - copy ("))
        .or_else(|| numbered(&lower, " ("))
        .or_else(|| numbered(&lower, "("))?;
    let base = stem[..cut].trim_end();
    (!base.is_empty()).then_some(base)
}

/// Whether the members are named as the same release, apart from a file
/// manager's copy marker. Different names may be different regions, revisions
/// or translations that happen to share bytes: the person decides those.
pub fn members_share_one_name(group: &ExactDuplicateGroup) -> bool {
    let mut names = group.members.iter().map(|member| {
        let stem = member
            .path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        without_copy_marker(&stem).unwrap_or(&stem).to_lowercase()
    });
    let first = names.next();
    names.all(|name| Some(name) == first)
}

/// Suggests which copy to keep from evidence that agrees, and otherwise leaves
/// the choice to the person. `verified` names the members the library holds
/// current catalogue proof for; `same_system` is false when the members are
/// listed under different systems.
///
/// Evidence, each counting only when it singles out exactly one copy: something
/// in the library depends on that copy being where it is; it is the only copy
/// on local storage; it is the only catalogue-verified copy; it is the only
/// copy without a "(copy N)" style name. Disagreeing evidence, different names
/// and different systems all mean no suggestion.
pub fn recommend_keeper(
    group: &ExactDuplicateGroup,
    verified: &BTreeSet<PathBuf>,
    same_system: bool,
) -> ExactDuplicateGroup {
    recommend_named_keeper(group, verified, &BTreeSet::new(), same_system)
}

/// [`recommend_keeper`] where `named` holds the members that have the name the
/// catalogue gives these contents. When that is one copy, the names of the
/// others may differ: they are the same game under other names.
pub fn recommend_named_keeper(
    group: &ExactDuplicateGroup,
    verified: &BTreeSet<PathBuf>,
    named: &BTreeSet<PathBuf>,
    same_system: bool,
) -> ExactDuplicateGroup {
    if group.recommendation.retained_path().is_some()
        || matches!(group.readiness, GroupQuarantineReadiness::Blocked(_))
    {
        return group.clone();
    }
    let sole = |test: &dyn Fn(&ExactDuplicateMember) -> bool| {
        let mut hits = group.members.iter().filter(|member| test(member));
        match (hits.next(), hits.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    };
    let needed: Vec<_> = group
        .members
        .iter()
        .filter(|member| member.needed_here().is_some())
        .collect();
    // Counts names, not files on disk: two hard-linked names of one file that
    // are both needed block the whole group. Over-protective on purpose.
    if needed.len() > 1 {
        let mut blocked = group.clone();
        let reason = "more than one of these copies is needed where it is: each belongs to a disc \
                      set, a published library, a library link, one of your game lists or your saves"
            .to_string();
        blocked.readiness = GroupQuarantineReadiness::Blocked(reason.clone());
        blocked.multi_file = MultiFileProtection::Blocked(reason);
        return blocked;
    }
    let right_name = sole(&|member| named.contains(&member.path));
    if !same_system || (right_name.is_none() && !members_share_one_name(group)) {
        return group.clone();
    }
    let unmarked = |member: &ExactDuplicateMember| {
        let stem = member
            .path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        without_copy_marker(&stem).is_none()
    };
    let mut votes: Vec<(&ExactDuplicateMember, String)> = Vec::new();
    if let [only] = needed.as_slice() {
        votes.push((only, only.needed_here().unwrap_or_default().to_string()));
    }
    if let Some(only) = right_name {
        votes.push((only, "it has the name its catalogue gives it".into()));
    }
    if let Some(only) = sole(&|member| member.storage.class == StorageClass::Local) {
        votes.push((only, "it is the only copy on this computer".into()));
    }
    if let Some(only) = sole(&|member| verified.contains(&member.path)) {
        votes.push((only, "it is the copy verified against a catalogue".into()));
    }
    if let Some(only) = sole(&unmarked) {
        votes.push((only, "the others are named as copies of it".into()));
    }
    // The copy a list needs is the only one that can stay, whatever the
    // others are called: moving it is refused.
    if let [only] = needed.as_slice()
        && only.listed_in.is_some()
    {
        let all = votes.len();
        votes.retain(|(member, _)| member.path == only.path);
        if votes.len() < all {
            votes.push((
                only,
                "another copy has the better name, but the list does not know it".into(),
            ));
        }
    }
    let Some((first, _)) = votes.first() else {
        return group.clone();
    };
    if votes.iter().any(|(member, _)| member.path != first.path) {
        return group.clone();
    }
    let path = first.path.clone();
    let reason = votes
        .iter()
        .map(|(_, why)| why.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    resolve_group(group, CanonicalRecommendation::Evidence { path, reason })
}

/// Deterministically recommends which member of an already-proven
/// exact-duplicate group to retain.
///
/// Every member here has already passed the "healthy, readable, byte-for-
/// byte identical" bar simply by being in the group at all - a file that
/// could not be read or hashed never became a candidate in the first
/// place (see [`scan_exact_duplicates`]), so there is no further "healthy
/// copy" axis to rank members by. The remaining, genuinely discriminating
/// evidence is checked in strict order: a unique trusted-root member wins
/// first; failing that, a unique elected-library member wins; failing
/// that, the group requires an explicit user choice. Never alphabetical,
/// never "first found", never mtime.
pub fn select_canonical_copy(members: &[ExactDuplicateMember]) -> CanonicalRecommendation {
    let trusted: Vec<&ExactDuplicateMember> = members
        .iter()
        .filter(|member| member.in_trusted_root)
        .collect();
    if let [only] = trusted.as_slice() {
        return CanonicalRecommendation::TrustedRoot(only.path.clone());
    }
    // Narrow to the trusted-root subset when more than one qualifies, so a
    // library-elected member outside every trusted root never overrides a
    // trusted-root member that is merely tied with another trusted-root
    // member - the tie stays inside the stronger tier's own membership.
    let elected_pool: &[&ExactDuplicateMember] = if trusted.len() > 1 {
        &trusted
    } else {
        // trusted.is_empty(): fall through to the whole membership.
        return match members
            .iter()
            .filter(|member| member.elected_in_library)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [only] => CanonicalRecommendation::ElectedLibrary(only.path.clone()),
            _ => CanonicalRecommendation::RequiresUserChoice,
        };
    };
    let elected: Vec<&&ExactDuplicateMember> = elected_pool
        .iter()
        .filter(|member| member.elected_in_library)
        .collect();
    match elected.as_slice() {
        [only] => CanonicalRecommendation::ElectedLibrary(only.path.clone()),
        _ => CanonicalRecommendation::RequiresUserChoice,
    }
}

/// Whether (and why not) an exact-duplicate group's redundant copies
/// require special multi-file (CUE/GDI/M3U) handling before they can be
/// quarantined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiFileProtection {
    /// No member of this group is a CUE/GDI/M3U launcher or a structural
    /// companion of one among the scanned candidates.
    NotMultiFile,
    /// Every member's own complete release (launcher plus every
    /// structural companion) is included and consistently accounted for
    /// in this scan - the whole release may be quarantined as one unit.
    WholeReleaseDuplicate,
    /// A structural companion or launcher relationship makes independent
    /// quarantine of a redundant member unsafe - named explicitly, never
    /// silently downgraded to an ordinary single-file move.
    Blocked(String),
}

/// Whether a group's redundant copies may actually be moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupQuarantineReadiness {
    Safe,
    Blocked(String),
    NeedsReview(String),
}

/// One reported exact-duplicate group - see the module doc comment for the
/// exact-duplicate definition every member here has already satisfied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactDuplicateGroup {
    pub size_bytes: u64,
    /// The full-physical-file SHA-256 every member shares - the sole
    /// authority for this group's existence (see [`exact_bytes_match`]).
    pub sha256: String,
    /// The legacy full-file CRC32/MD5/SHA-1 every member also shares,
    /// retained for compatibility, cache lookup, and display - never
    /// itself sufficient to have formed this group.
    pub legacy_crc32: String,
    pub legacy_md5: String,
    pub legacy_sha1: String,
    pub members: Vec<ExactDuplicateMember>,
    pub recommendation: CanonicalRecommendation,
    /// Every member's path except the recommended retained copy, when one
    /// was determined.
    pub redundant_paths: Vec<PathBuf>,
    /// `size_bytes * redundant_paths.len()` - each redundant path counted
    /// exactly once, since group membership is a strict partition (every
    /// candidate hashes into exactly one group).
    pub reclaimable_bytes: u64,
    /// Disk space those copies occupy that would be free if they were gone:
    /// allocated blocks, each disk object once, outside hard links excluded.
    pub recoverable_bytes: u64,
    pub multi_file: MultiFileProtection,
    pub readiness: GroupQuarantineReadiness,
}

impl ExactDuplicateGroup {
    /// Listed from saved checksums ([`list_saved_duplicates`]): `sha256` names
    /// the group and is no SHA-256 of it.
    pub fn known_by_saved_checksum(&self) -> bool {
        self.sha256.starts_with(SAVED_KEY)
    }

    /// Bytes stored more than once, whichever copy is kept. Hard links are one
    /// copy.
    pub fn redundant_bytes(&self) -> u64 {
        let objects: BTreeSet<_> = self
            .members
            .iter()
            .map(|member| member.storage.object())
            .collect();
        self.size_bytes * (objects.len() as u64).saturating_sub(1)
    }
}

/// What one scan looked at, by storage. Only comparable files are ever read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanStorageSummary {
    /// Regular files on comparable storage.
    pub comparable_files: usize,
    pub comparable_bytes: u64,
    /// Files with another file of the same size: the only ones read.
    pub same_size_files: usize,
    /// Files read completely.
    pub hashed_files: usize,
    pub hashed_bytes: u64,
    /// On a virtual mount or unidentified storage: never read or offered.
    pub skipped_remote: usize,
    pub symlinks: usize,
    /// Extra names of a file already counted.
    pub hard_links: usize,
}

/// The complete result of one exact-duplicate scan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExactDuplicateScanReport {
    pub groups: Vec<ExactDuplicateGroup>,
    pub excluded: Vec<ExcludedCandidate>,
    /// Regular files on comparable storage whose size was compared.
    pub files_examined: usize,
    pub storage: ScanStorageSummary,
    /// Every path whose surroundings the scan read for dependencies, hard links
    /// and paths that ended in no group included.
    pub matched: Vec<PathBuf>,
}

impl ExactDuplicateScanReport {
    /// Total reclaimable bytes across every `Safe` group - never
    /// double-counted, since groups already partition the candidates.
    pub fn total_reclaimable_bytes(&self) -> u64 {
        self.groups
            .iter()
            .filter(|group| group.readiness == GroupQuarantineReadiness::Safe)
            .map(|group| group.reclaimable_bytes)
            .sum()
    }
}

/// Structural companion files a CUE/GDI launcher requires, via the
/// existing parsers - `None` for anything that is not a CUE/GDI launcher
/// this crate can parse (never a guess from extension alone beyond
/// dispatch, and a CUE/GDI this crate cannot parse is simply not treated
/// as a launcher here rather than blocking unrelated groups).
fn launcher_companions(path: &Path) -> Option<Vec<PathBuf>> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "cue" => resolve_cue_all_files(path).ok(),
        "gdi" => resolve_gdi_all_tracks(path).ok(),
        _ => None,
    }
}

/// Files this size or smaller are simply read completely.
const SAMPLE_THRESHOLD: u64 = 256 * 1024;
const SAMPLE_BYTES: usize = 16 * 1024;

/// One small read from the middle of a large file. Different samples prove two
/// files differ; equal samples prove nothing and only earn a complete read.
/// `None`: not sampled, read it completely.
fn middle_sample(path: &Path, size: u64, trusted: &TrustedRoots) -> Option<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let mut file = open_bounded_read(path, trusted).ok()?.into_file();
    file.seek(SeekFrom::Start(size / 2)).ok()?;
    let mut sample = vec![0_u8; SAMPLE_BYTES];
    file.read_exact(&mut sample).ok()?;
    Some(Sha256::digest(&sample).to_vec())
}

/// Determines [`MultiFileProtection`] for one group, given the full
/// candidate ownership map and the set of paths every other group in this
/// same scan has already decided are redundant (about to be moved).
///
/// Fails closed: any launcher/companion relationship this pass cannot
/// prove safe blocks the group rather than silently falling back to an
/// ordinary single-file move.
fn multi_file_protection_for(
    group_members: &[PathBuf],
    redundant_in_group: &[PathBuf],
    ownership: &Ownership,
    globally_redundant: &BTreeSet<PathBuf>,
) -> MultiFileProtection {
    let mut touches_multi_file = false;

    for member in group_members {
        if redundant_in_group.contains(member)
            && is_descriptor(member)
            && launcher_companions(member).is_none()
        {
            return MultiFileProtection::Blocked(format!(
                "which files '{}' needs could not be established; a copy that would move belongs \
                 to a multi-file disc set",
                member.display()
            ));
        }
        // Is this member itself a launcher with companions?
        if let Some(companions) = launcher_companions(member) {
            touches_multi_file = true;
            if redundant_in_group.contains(member) {
                // Only safe to move this launcher if every one of its own
                // companions is also being moved somewhere in this same
                // scan (i.e. that companion's own group also marked it
                // redundant) - otherwise moving the launcher alone would
                // orphan a companion that is staying put.
                for companion in &companions {
                    if !globally_redundant.contains(companion) {
                        return MultiFileProtection::Blocked(format!(
                            "'{}' is a launcher for '{}', which is not itself being quarantined; \
                             quarantining the launcher alone would break that release",
                            member.display(),
                            companion.display()
                        ));
                    }
                }
            }
        }

        // Is this member a structural companion of something?
        let owners = ownership.of(member);
        if !owners.is_empty() {
            touches_multi_file = true;
            if redundant_in_group.contains(member) {
                if owners.len() > 1 {
                    return MultiFileProtection::Blocked(format!(
                        "'{}' is a shared companion of {} different launchers; ownership is \
                         ambiguous, so automatic quarantine is refused",
                        member.display(),
                        owners.len()
                    ));
                }
                for owner in &owners {
                    if !globally_redundant.contains(owner) {
                        return MultiFileProtection::Blocked(format!(
                            "'{}' is a required companion of '{}', which is being retained; \
                             quarantining the companion alone would break that release",
                            member.display(),
                            owner.display()
                        ));
                    }
                }
            }
        }
    }

    if touches_multi_file {
        MultiFileProtection::WholeReleaseDuplicate
    } else {
        MultiFileProtection::NotMultiFile
    }
}

/// Scans `candidates` for exact (byte-identical) duplicate groups.
///
/// Passes, in order:
///
/// 0. **Size** - every candidate is stat'd. Only files on comparable storage
///    (see [`super::duplicate_storage`]) that share their exact size with
///    another are read at all; large ones first have one small middle sample
///    compared, which can only rule a match out. Remote and virtual files are
///    refused by name, without touching them.
/// 1. **Narrowing** - every remaining candidate is hashed at most once through the existing [`hash_file`] primitive (full-file
///    CRC32/MD5/SHA-1), bucketed by `(size, crc32, md5, sha1)`. A bucket of
///    fewer than two files can never be an exact-duplicate group and costs
///    nothing further.
/// 2. **Authorization** - every candidate in a narrowed bucket of two or
///    more is hashed again with [`hash_full_file_sha256`], and only
///    members whose `(size_bytes, sha256)` genuinely agree
///    ([`exact_bytes_match`]) form a reported group. The legacy triple
///    from step 1 narrows the search; it never itself authorizes a group.
///
/// A candidate that is not a regular file, cannot be read, or is refused
/// by `trusted` at either step is recorded in
/// [`ExactDuplicateScanReport::excluded`], never silently skipped and
/// never included in any group.
///
/// `trusted_roots` names the user-designated trusted root(s) a canonical
/// copy is preferred from; `elected_paths` names paths already used by a
/// published/elected library (for example a `PlayingLibraryPlan`'s own
/// operation destinations/sources, supplied by the caller - this module
/// never depends on that type directly). Both are pure evidence inputs,
/// never inferred from anything else.
pub fn scan_exact_duplicates(
    candidates: &[PathBuf],
    trusted: &TrustedRoots,
    trusted_roots: &[PathBuf],
    elected_paths: &BTreeSet<PathBuf>,
    cancel: Option<&AtomicBool>,
) -> ExactDuplicateScanReport {
    let mut ignore = |_: crate::job_progress::JobProgress| {};
    let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
    scan_exact_duplicates_reporting(
        candidates,
        trusted,
        trusted_roots,
        elected_paths,
        cancel,
        &mut reporter,
    )
    .unwrap_or_default()
}

/// The scan was stopped by its cancel flag. Nothing had been changed: the scan
/// only reads, so stopping it at any checkpoint is always safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanCancelled;

/// [`scan_exact_duplicates`] with real phase checkpoints and cooperative
/// cancellation between files.
pub fn scan_exact_duplicates_reporting(
    candidates: &[PathBuf],
    trusted: &TrustedRoots,
    trusted_roots: &[PathBuf],
    elected_paths: &BTreeSet<PathBuf>,
    cancel: Option<&AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Result<ExactDuplicateScanReport, ScanCancelled> {
    scan_on(
        &StorageMap::load(),
        candidates,
        candidates,
        trusted,
        trusted_roots,
        elected_paths,
        cancel,
        progress,
    )
}

/// [`scan_exact_duplicates_reporting`] of `candidates` only, which are files of
/// `library`: what the rest of the library links to or lists still counts.
pub fn scan_exact_duplicates_among(
    candidates: &[PathBuf],
    library: &[PathBuf],
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Result<ExactDuplicateScanReport, ScanCancelled> {
    scan_on(
        &StorageMap::load(),
        candidates,
        library,
        trusted,
        &[],
        &BTreeSet::new(),
        cancel,
        progress,
    )
}

/// Files an earlier check saved one checksum of the whole file for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCopies {
    pub checksum: String,
    pub paths: Vec<PathBuf>,
}

const SAVED_KEY: &str = "saved:";

/// The groups an earlier check's saved checksums name, without reading a file:
/// only where each copy is stored is looked at. Such a group can be reviewed
/// and a copy chosen, and never moved: that needs
/// [`scan_exact_duplicates_among`] of its files first.
pub fn list_saved_duplicates(
    saved: &[SavedCopies],
    library: &[PathBuf],
    cancel: Option<&AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Result<ExactDuplicateScanReport, ScanCancelled> {
    let map = StorageMap::load();
    let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    let total: usize = saved.iter().map(|one| one.paths.len()).sum();
    progress.phase("Looking at the known copies", "files", Some(total as u64));
    let mut seen = Seen::default();
    let mut buckets: BTreeMap<(u64, String), Sha256Bucket> = BTreeMap::new();
    let mut looked = 0;
    for one in saved {
        for path in &one.paths {
            if stop() {
                return Err(ScanCancelled);
            }
            progress.tick(looked);
            looked += 1;
            let Some(size) = seen.look(&map, path) else {
                continue;
            };
            if size == 0 {
                continue;
            }
            // A file of another size was changed since the check.
            let key = format!("{SAVED_KEY}{}", one.checksum);
            buckets
                .entry((size, key.clone()))
                .or_insert_with(|| Sha256Bucket {
                    size_bytes: size,
                    sha256: key,
                    ..Sha256Bucket::default()
                })
                .paths
                .push(path.clone());
        }
    }
    progress.tick(looked);
    progress.phase("Building results", "groups", None);
    build_groups(&map, buckets, seen, library, &[], &BTreeSet::new(), &stop)
}

/// Where each candidate is stored, as far as it may be compared at all.
#[derive(Default)]
struct Seen {
    excluded: Vec<ExcludedCandidate>,
    summary: ScanStorageSummary,
    observed: BTreeMap<PathBuf, FileStorage>,
    objects: BTreeSet<(u64, u64)>,
}

impl Seen {
    /// The size of a file that may be compared.
    fn look(&mut self, map: &StorageMap, candidate: &Path) -> Option<u64> {
        let summary = &mut self.summary;
        match map.observe(candidate) {
            Ok(storage) => {
                if !self.objects.insert(storage.object()) {
                    summary.hard_links += 1;
                }
                summary.comparable_files += 1;
                summary.comparable_bytes += storage.size_bytes;
                let size = storage.size_bytes;
                self.observed.insert(candidate.to_path_buf(), storage);
                Some(size)
            }
            Err(refusal) => {
                match refusal {
                    StorageRefusal::Virtual | StorageRefusal::Unknown => {
                        summary.skipped_remote += 1
                    }
                    StorageRefusal::Symlink => {
                        summary.symlinks += 1;
                    }
                    StorageRefusal::NotRegular | StorageRefusal::Unreadable(_) => {}
                }
                self.excluded.push(ExcludedCandidate {
                    path: candidate.to_path_buf(),
                    reason: refusal.to_string(),
                });
                None
            }
        }
    }
}

/// Files with the same size and SHA-256. The legacy checksums are display only.
#[derive(Default)]
struct Sha256Bucket {
    size_bytes: u64,
    sha256: String,
    legacy_crc32: String,
    legacy_md5: String,
    legacy_sha1: String,
    paths: Vec<PathBuf>,
}

#[allow(clippy::too_many_arguments)]
fn scan_on(
    map: &StorageMap,
    candidates: &[PathBuf],
    library: &[PathBuf],
    trusted: &TrustedRoots,
    trusted_roots: &[PathBuf],
    elected_paths: &BTreeSet<PathBuf>,
    cancel: Option<&AtomicBool>,
    progress: &mut crate::job_progress::ProgressReporter<'_>,
) -> Result<ExactDuplicateScanReport, ScanCancelled> {
    let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    if stop() {
        return Err(ScanCancelled);
    }
    progress.phase(
        "Comparing file sizes",
        "files",
        Some(candidates.len() as u64),
    );
    let mut seen = Seen::default();
    let mut by_size: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for (position, candidate) in candidates.iter().enumerate() {
        if stop() {
            return Err(ScanCancelled);
        }
        progress.tick(position as u64);
        if let Some(size) = seen.look(map, candidate) {
            by_size.entry(size).or_default().push(candidate.clone());
        }
    }
    progress.tick(candidates.len() as u64);
    let Seen {
        excluded, summary, ..
    } = &mut seen;

    // An empty file holds nothing to compare and frees nothing.
    by_size.retain(|size, paths| *size > 0 && paths.len() > 1);
    summary.same_size_files = by_size.values().map(Vec::len).sum();
    let large: u64 = by_size
        .iter()
        .filter(|(size, _)| **size > SAMPLE_THRESHOLD)
        .map(|(_, paths)| paths.len() as u64)
        .sum();
    let mut to_hash: Vec<PathBuf> = Vec::new();
    if large > 0 {
        progress.phase("Sampling files of the same size", "files", Some(large));
    }
    let mut sampled = 0_u64;
    for (size, paths) in by_size {
        if size <= SAMPLE_THRESHOLD {
            to_hash.extend(paths);
            continue;
        }
        let mut samples: BTreeMap<Vec<u8>, Vec<PathBuf>> = BTreeMap::new();
        let mut unsampled = Vec::new();
        for path in paths {
            if stop() {
                return Err(ScanCancelled);
            }
            progress.tick(sampled);
            sampled += 1;
            match middle_sample(&path, size, trusted) {
                Some(sample) => samples.entry(sample).or_default().push(path),
                None => unsampled.push(path),
            }
        }
        for alike in samples.into_values() {
            if alike.len() > 1 || !unsampled.is_empty() {
                to_hash.extend(alike);
            }
        }
        to_hash.extend(unsampled);
    }
    if large > 0 {
        progress.tick(large);
    }

    progress.phase(
        "Hashing candidate files",
        "files",
        Some(to_hash.len() as u64),
    );
    // Step 1 narrowing key: (size, crc32, md5, sha1). Never itself the
    // authority for a group - see the function doc comment.
    let mut narrow_buckets: BTreeMap<(u64, String, String, String), Vec<PathBuf>> = BTreeMap::new();
    for (position, candidate) in to_hash.iter().enumerate() {
        if stop() {
            return Err(ScanCancelled);
        }
        progress.tick(position as u64);
        match hash_file(candidate, trusted, cancel) {
            Ok(hashes) => {
                summary.hashed_files += 1;
                summary.hashed_bytes += hashes.fingerprint.size_bytes;
                narrow_buckets
                    .entry((
                        hashes.fingerprint.size_bytes,
                        hashes.crc32.clone(),
                        hashes.md5.clone(),
                        hashes.sha1.clone(),
                    ))
                    .or_default()
                    .push(candidate.clone());
            }
            Err(refusal) => excluded.push(ExcludedCandidate {
                path: candidate.clone(),
                reason: format!("{refusal:?}"),
            }),
        }
    }

    if stop() {
        return Err(ScanCancelled);
    }
    progress.tick(to_hash.len() as u64);

    // Step 2 authorization key: (size_bytes, sha256) - the only key that
    // may ever form a group. Populated only from members of a step-1
    // bucket that already held two or more candidates.
    let mut sha256_buckets: BTreeMap<(u64, String), Sha256Bucket> = BTreeMap::new();
    let to_confirm: u64 = narrow_buckets
        .values()
        .filter(|paths| paths.len() >= 2)
        .map(|paths| paths.len() as u64)
        .sum();
    progress.phase("Comparing matching files", "files", Some(to_confirm));
    let mut confirmed = 0u64;
    for ((_narrowed_size, crc32, md5, sha1), paths) in narrow_buckets {
        if paths.len() < 2 {
            continue;
        }
        for path in paths {
            if stop() {
                return Err(ScanCancelled);
            }
            progress.tick(confirmed);
            confirmed += 1;
            match hash_full_file_sha256(&path, trusted, cancel) {
                Ok(identity) => {
                    let bucket = sha256_buckets
                        .entry((identity.size_bytes, identity.sha256.clone()))
                        .or_insert_with(|| Sha256Bucket {
                            size_bytes: identity.size_bytes,
                            sha256: identity.sha256.clone(),
                            legacy_crc32: crc32.clone(),
                            legacy_md5: md5.clone(),
                            legacy_sha1: sha1.clone(),
                            paths: Vec::new(),
                        });
                    bucket.paths.push(path);
                }
                Err(refusal) => excluded.push(ExcludedCandidate {
                    path,
                    reason: format!("SHA-256 revalidation failed: {refusal}"),
                }),
            }
        }
    }

    if stop() {
        return Err(ScanCancelled);
    }
    progress.tick(to_confirm);
    progress.phase("Building results", "groups", None);
    build_groups(
        map,
        sha256_buckets,
        seen,
        library,
        trusted_roots,
        elected_paths,
        &stop,
    )
}

/// The groups of files that are the same, with what depends on each copy.
fn build_groups(
    map: &StorageMap,
    sha256_buckets: BTreeMap<(u64, String), Sha256Bucket>,
    seen: Seen,
    library: &[PathBuf],
    trusted_roots: &[PathBuf],
    elected_paths: &BTreeSet<PathBuf>,
    stop: &dyn Fn() -> bool,
) -> Result<ExactDuplicateScanReport, ScanCancelled> {
    let Seen {
        excluded,
        summary,
        observed,
        ..
    } = seen;
    let files_examined = summary.comparable_files;
    // Descriptors and links near a match count even when they are not
    // candidates.
    let matched: Vec<PathBuf> = sha256_buckets
        .values()
        .filter(|bucket| bucket.paths.len() > 1)
        .flat_map(|bucket| bucket.paths.iter().cloned())
        .collect();
    let subjects = matched.iter().map(PathBuf::as_path);
    let Some(dependencies) = Dependencies::read(subjects, library, map, stop) else {
        return Err(ScanCancelled);
    };
    let ownership = &dependencies.ownership;

    // First pass: every group's members, size/hash, and canonical
    // recommendation - independent of any other group.
    struct Draft {
        size_bytes: u64,
        sha256: String,
        legacy_crc32: String,
        legacy_md5: String,
        legacy_sha1: String,
        members: Vec<ExactDuplicateMember>,
        recommendation: CanonicalRecommendation,
        redundant_paths: Vec<PathBuf>,
        reclaimable_bytes: u64,
        recoverable_bytes: u64,
    }
    let mut drafts = Vec::new();
    for (_, bucket) in sha256_buckets {
        let mut paths = bucket.paths;
        if paths.len() < 2 {
            continue;
        }
        paths.sort();
        let members: Vec<ExactDuplicateMember> = paths
            .iter()
            .filter_map(|path| {
                Some(ExactDuplicateMember {
                    path: path.clone(),
                    in_trusted_root: trusted_roots.iter().any(|root| path.starts_with(root)),
                    elected_in_library: elected_paths.contains(path),
                    storage: observed.get(path)?.clone(),
                    part_of_set: ownership.covers(path),
                    linked_from: dependencies.linked_from(path).cloned(),
                    own_saves: 0,
                    listed_in: None,
                    named_in: Vec::new(),
                    saves_unchecked: None,
                })
            })
            .collect();
        let distinct: BTreeSet<_> = members.iter().map(|m| m.storage.object()).collect();
        if distinct.len() < 2 {
            // Names of one file on disk: nothing is stored twice.
            continue;
        }
        let recommendation = select_canonical_copy(&members);
        let redundant_paths: Vec<PathBuf> = match recommendation.retained_path() {
            Some(retained) => {
                let kept = observed.get(retained).map(FileStorage::object);
                members
                    .iter()
                    .filter(|member| Some(member.storage.object()) != kept)
                    .map(|member| member.path.clone())
                    .collect()
            }
            None => Vec::new(),
        };
        let recoverable_bytes =
            physically_recoverable(redundant_paths.iter().filter_map(|path| observed.get(path)));
        let reclaimable_bytes = bucket.size_bytes * redundant_paths.len() as u64;
        drafts.push(Draft {
            size_bytes: bucket.size_bytes,
            sha256: bucket.sha256,
            legacy_crc32: bucket.legacy_crc32,
            legacy_md5: bucket.legacy_md5,
            legacy_sha1: bucket.legacy_sha1,
            members,
            recommendation,
            redundant_paths,
            reclaimable_bytes,
            recoverable_bytes,
        });
    }

    // Global view of every path any group currently proposes as redundant
    // - needed by the multi-file protection pass below, since whether a
    // companion/launcher relationship is safe depends on *other* groups'
    // decisions too.
    let globally_redundant: BTreeSet<PathBuf> = drafts
        .iter()
        .flat_map(|draft| draft.redundant_paths.iter().cloned())
        .collect();

    let mut groups = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let group_members: Vec<PathBuf> = draft
            .members
            .iter()
            .map(|member| member.path.clone())
            .collect();
        let multi_file = multi_file_protection_for(
            &group_members,
            &draft.redundant_paths,
            ownership,
            &globally_redundant,
        );
        let multi_file = match multi_file {
            // An M3U, or a descriptor that could not be parsed: which files it
            // needs is not known, so it is not an independent duplicate.
            MultiFileProtection::NotMultiFile
                if draft.members.iter().any(|member| {
                    member.part_of_set && draft.redundant_paths.contains(&member.path)
                }) =>
            {
                MultiFileProtection::Blocked(
                    "a copy that would move belongs to a multi-file disc set".to_string(),
                )
            }
            other => other,
        };
        let readiness = match (&draft.recommendation, &multi_file) {
            (_, MultiFileProtection::Blocked(reason)) => {
                GroupQuarantineReadiness::Blocked(reason.clone())
            }
            (recommendation, _) if recommendation.retained_path().is_some() => {
                // Everything a person's choice may not move, a scan may not
                // either; only a whole release moves with its set.
                let whole = multi_file == MultiFileProtection::WholeReleaseDuplicate;
                let kept = draft
                    .members
                    .iter()
                    .find(|member| Some(member.path.as_path()) == recommendation.retained_path());
                let refused = draft
                    .members
                    .iter()
                    .filter(|member| draft.redundant_paths.contains(&member.path))
                    .find_map(|member| {
                        if member.elected_in_library {
                            Some((member, "a published playing library uses it"))
                        } else if member.linked_from.is_some() {
                            Some((member, "a link in the library points at it"))
                        } else if member.part_of_set && !whole {
                            Some((member, "it belongs to a multi-file disc set"))
                        } else if kept.is_none_or(|kept| member.storage.class < kept.storage.class)
                        {
                            Some((
                                member,
                                "it is on more dependable storage than the kept copy",
                            ))
                        } else {
                            None
                        }
                    });
                match refused {
                    Some((member, why)) => GroupQuarantineReadiness::Blocked(format!(
                        "'{}' cannot be moved because {why}",
                        member.path.display()
                    )),
                    None => GroupQuarantineReadiness::Safe,
                }
            }
            (_, _) => GroupQuarantineReadiness::NeedsReview(
                "no unique canonical copy was determined; user choice required".to_string(),
            ),
        };
        groups.push(ExactDuplicateGroup {
            size_bytes: draft.size_bytes,
            sha256: draft.sha256,
            legacy_crc32: draft.legacy_crc32,
            legacy_md5: draft.legacy_md5,
            legacy_sha1: draft.legacy_sha1,
            members: draft.members,
            recommendation: draft.recommendation,
            redundant_paths: draft.redundant_paths,
            reclaimable_bytes: draft.reclaimable_bytes,
            recoverable_bytes: draft.recoverable_bytes,
            multi_file,
            readiness,
        });
    }
    groups.sort_by(|a, b| a.sha256.cmp(&b.sha256));

    Ok(ExactDuplicateScanReport {
        groups,
        excluded,
        files_examined,
        storage: summary,
        matched,
    })
}

/// Re-hashes `path` and fails closed unless it still matches `approved`
/// (the scan's own recorded size/SHA-256 evidence) exactly. The one gate
/// that turns "files changed between preview and apply" into a refusal
/// rather than a move on stale authority.
fn revalidate_against_approved_evidence(
    path: &Path,
    approved: &FullFileIdentity,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let current = hash_full_file_sha256(path, trusted, cancel).map_err(|refusal| {
        format!(
            "'{}' could not be revalidated against the approved evidence: {refusal}",
            path.display()
        )
    })?;
    if !exact_bytes_match(&current, approved) {
        return Err(format!(
            "'{}' no longer matches the SHA-256/size evidence approved during preview \
             (it changed between preview and apply); the whole group is refused",
            path.display()
        ));
    }
    Ok(())
}

/// Builds one `Safe` [`RepairProposal`] per redundant member of a `Safe`
/// exact-duplicate group, using the exact same destination scheme and
/// proposal shape [`super::quarantine::plan_duplicate_quarantine`] already
/// produces for the DAT-scan-driven flow (`quarantine_destination`,
/// `RepairAction::MovePath`, `SafetyState::Safe`, `survivor_path`).
///
/// A scan's evidence is a snapshot, and nothing read-locks the source tree
/// between preview and apply, so every source file is revalidated here
/// against the *scan's own recorded* SHA-256/size evidence before anything
/// is proposed - never trusted as mutation authority on its own:
///
/// 1. The retained copy is re-hashed with [`hash_full_file_sha256`] once
///    and checked against `group.sha256`/`group.size_bytes` - if the
///    "keeper" itself changed since the scan, the whole group is refused.
/// 2. Each redundant copy is re-hashed the same way and checked against
///    the same recorded evidence.
/// 3. The existing pairwise [`prove_duplicate_content`] re-proof still
///    runs on top, unchanged, exactly as every other quarantine caller
///    already uses it (hardlink/same-object detection, its own evidence
///    record, etc.).
///
/// Any of these disagreeing - a file changed between preview and
/// apply - fails the *entire* group closed (never a partial proposal
/// list) rather than moving what is still provable and skipping the rest.
pub fn build_exact_duplicate_group_proposals(
    group: &ExactDuplicateGroup,
    trusted_root: &Path,
    cache: &mut DuplicateHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<RepairProposal>, String> {
    build_exact_duplicate_group_proposals_in(group, trusted_root, &[], &[], cache, trusted, cancel)
}

/// [`build_exact_duplicate_group_proposals`] that also reads what the rest of
/// the `library` depends on now: its descriptors and links, wherever they are.
/// The folders around every file in `nearby` are listed as well, so passing the
/// files the scan matched reads every folder the scan read.
pub fn build_exact_duplicate_group_proposals_in(
    group: &ExactDuplicateGroup,
    trusted_root: &Path,
    library: &[PathBuf],
    nearby: &[PathBuf],
    cache: &mut DuplicateHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<RepairProposal>, String> {
    proposals_on(
        &StorageMap::load(),
        group,
        trusted_root,
        (library, nearby),
        cache,
        trusted,
        cancel,
    )
}

/// What the files of a library depend on, read once for many groups: its disc
/// sheets, playlists and links, and those in the folders around the files the
/// scan matched. Reading it looks at every file of the library, so a run of a
/// thousand groups shares one and reads it again as it ages.
pub struct Surroundings {
    map: StorageMap,
    now: Dependencies,
}

impl Surroundings {
    /// `nearby` names the files whose folders are listed: those the scan
    /// matched and every copy of the groups to be moved. `None` when stopped.
    pub fn read(
        library: &[PathBuf],
        nearby: &[PathBuf],
        cancel: Option<&AtomicBool>,
    ) -> Option<Self> {
        let map = StorageMap::load();
        let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        let now = Dependencies::read(nearby.iter().map(PathBuf::as_path), library, &map, &stop)?;
        Some(Self { map, now })
    }
}

/// [`build_exact_duplicate_group_proposals_in`] with the surroundings already
/// read. The copies themselves are read in full now, as always.
pub fn build_exact_duplicate_group_proposals_among(
    group: &ExactDuplicateGroup,
    trusted_root: &Path,
    surroundings: &Surroundings,
    cache: &mut DuplicateHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<RepairProposal>, String> {
    let proposals = proven_proposals(
        &surroundings.map,
        group,
        trusted_root,
        cache,
        trusted,
        cancel,
    )?;
    needed_where_it_is(&surroundings.now, group)?;
    Ok(proposals)
}

fn refuse_if_needed_where_it_is(
    map: &StorageMap,
    group: &ExactDuplicateGroup,
    (library, nearby): (&[PathBuf], &[PathBuf]),
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let stop = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    let now = Dependencies::read(
        group
            .members
            .iter()
            .map(|member| member.path.as_path())
            .chain(nearby.iter().map(PathBuf::as_path)),
        library,
        map,
        &stop,
    )
    .ok_or_else(|| "stopped before anything was moved".to_string())?;
    needed_where_it_is(&now, group)
}

fn needed_where_it_is(now: &Dependencies, group: &ExactDuplicateGroup) -> Result<(), String> {
    // Only a whole-release decision made by the scan itself may move part of a
    // set; a person's or an evidence choice never does.
    let whole_release = group.multi_file == MultiFileProtection::WholeReleaseDuplicate
        && matches!(
            group.recommendation,
            CanonicalRecommendation::TrustedRoot(_) | CanonicalRecommendation::ElectedLibrary(_)
        );
    for redundant in &group.redundant_paths {
        if let Some(link) = now.linked_from(redundant) {
            return Err(format!(
                "'{}' is now the target of the link '{}', so it is not moved",
                redundant.display(),
                link.display()
            ));
        }
        if !whole_release && now.ownership.covers(redundant) {
            let owners = now.ownership.of(redundant);
            let by = owners.first().map_or(redundant.as_path(), PathBuf::as_path);
            return Err(format!(
                "'{}' now belongs, or may belong, to a multi-file disc set ('{}'), so it is not \
                 moved",
                redundant.display(),
                by.display()
            ));
        }
    }
    Ok(())
}

fn proposals_on(
    map: &StorageMap,
    group: &ExactDuplicateGroup,
    trusted_root: &Path,
    surroundings: (&[PathBuf], &[PathBuf]),
    cache: &mut DuplicateHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<RepairProposal>, String> {
    let proposals = proven_proposals(map, group, trusted_root, cache, trusted, cancel)?;
    // Last, so nothing that appeared while the files were read is missed.
    refuse_if_needed_where_it_is(map, group, surroundings, cancel)?;
    Ok(proposals)
}

/// Every copy of the group read in full now, and the move of each redundant one.
fn proven_proposals(
    map: &StorageMap,
    group: &ExactDuplicateGroup,
    trusted_root: &Path,
    cache: &mut DuplicateHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<RepairProposal>, String> {
    if group.readiness != GroupQuarantineReadiness::Safe {
        return Err("this group is not Safe to quarantine".to_string());
    }
    if group.known_by_saved_checksum() {
        return Err("these files have not been compared again yet".to_string());
    }
    let Some(retained) = group.recommendation.retained_path() else {
        return Err("this group has no recommended retained copy".to_string());
    };
    let approved = FullFileIdentity {
        size_bytes: group.size_bytes,
        sha256: group.sha256.clone(),
    };
    // Read nothing before the kept copy is known to be a real, present file.
    for redundant in &group.redundant_paths {
        check_keeper_before_move(map, retained, redundant)?;
    }
    revalidate_against_approved_evidence(retained, &approved, trusted, cancel)?;
    let mut proposals = Vec::with_capacity(group.redundant_paths.len());
    for redundant in &group.redundant_paths {
        revalidate_against_approved_evidence(redundant, &approved, trusted, cancel)?;
        let proof = prove_duplicate_content(redundant, retained, cache, trusted, cancel).map_err(
            |refusal| {
                format!(
                    "'{}' could not be re-proven a duplicate of '{}': {refusal}",
                    redundant.display(),
                    retained.display()
                )
            },
        )?;
        if proof.classification != DuplicatePairClassification::DistinctObjects {
            return Err(format!(
                "'{}' is the same filesystem object as the retained copy",
                redundant.display()
            ));
        }
        let destination = quarantine_destination(trusted_root, &proof, redundant)?;
        let id = RepairProposalId::new(format!(
            "exact-duplicate-{}-{}",
            &group.sha256[..group.sha256.len().min(16)],
            Crc32::of(redundant.to_string_lossy().as_bytes())
        ))
        .ok_or_else(|| "could not build a safe proposal id".to_string())?;
        proposals.push(RepairProposal {
            id,
            action: RepairAction::MovePath { destination },
            source_path: redundant.clone(),
            reason: format!(
                "'{}' is a redundant byte-identical copy of the retained file '{}'; moved to \
                 quarantine rather than deleted",
                redundant.display(),
                retained.display()
            ),
            evidence: vec![proof.evidence()],
            expected_source_identity: Some(proof.identity_a),
            originating_audit: None,
            safety: SafetyState::Safe,
            blockers: Vec::new(),
            warnings: Vec::new(),
            dat_source_id: None,
            dat_source_display: None,
            game_name: None,
            rom_name: None,
            verdict_label: None,
            match_confident: false,
            is_outer_archive: false,
            is_outer_archive_verified: false,
            survivor_path: Some(retained.to_path_buf()),
        });
    }
    Ok(proposals)
}

/// A stable, human-readable label for this pass, matching the existing
/// convention ([`CLASSIFIER_VERSION`]-style constants) so a persisted
/// report can note which logic produced it. Not itself parsed by anything
/// here.
pub const EXACT_DUPLICATE_SCAN_VERSION: &str = "exact-duplicate-scan-v1";

#[cfg(test)]
mod tests;

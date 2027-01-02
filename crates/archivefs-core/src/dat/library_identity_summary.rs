//! One typed, GUI-ready summary of what a DAT catalogue says about a single
//! selected library item.
//!
//! This is a pure projection over models EmuWiz already produces - it runs
//! no matching of its own, opens no file, and reads no database. The GUI
//! passes the [`DatAuditOutcome`] it already holds for a completed audit
//! plus the verdict recorded for the selected item, and gets back one
//! [`LibraryDatIdentitySummary`] with every field a "DAT identity" panel
//! needs, so no raw SQL and no re-run of DAT matching is required from UI
//! code.
//!
//! # Deliberately not persisted (yet)
//!
//! There is currently no table that stores a per-item DAT identity or an
//! Arcade [`SetResolution`], so this module derives everything from the
//! transient audit outcome it is given. When such persistence lands (see
//! [`crate::dat::set::SetIdentity`]'s own note), a thin `Database` query can
//! populate the same [`LibraryDatIdentitySummary`] shape without changing
//! this model. Until then [`DatSetDependencySummary::Pending`] reports that
//! state honestly rather than inventing one.
//!
//! # Never filename-derived verification
//!
//! A filename-only match maps to
//! [`DatVerificationState::FilenameOnlyNotVerified`] and
//! [`LibraryDatIdentitySummary::is_verified`] stays `false`. Only a
//! single cryptographic-hash match is `is_verified`.

use serde::{Deserialize, Serialize};

use crate::dat::audit::AuditVerdict;
use crate::dat::dependency::DependencyState;
use crate::dat::index::DatRomRef;
use crate::dat::model::DatEcosystem;
use crate::dat::set::{SetResolution, SetState};
use crate::dat::sources::audit_run::DatAuditOutcome;
use crate::identity_source::no_intro::NoIntroVariant;

/// The item hashes EmuWiz already holds for a library item. Mirrors the hash
/// fields of [`crate::dat::audit::KnownFileEvidence`]; nothing here hashes a
/// file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryItemHashes {
    pub size_bytes: Option<u64>,
    pub crc32: Option<String>,
    pub md5: Option<String>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
}

impl LibraryItemHashes {
    /// Whether both carry the same kind of checksum and it differs: not the
    /// same content.
    pub(crate) fn contradict(&self, other: &Self) -> bool {
        [
            (&self.sha256, &other.sha256),
            (&self.sha1, &other.sha1),
            (&self.md5, &other.md5),
            (&self.crc32, &other.crc32),
        ]
        .into_iter()
        .any(|pair| matches!(pair, (Some(one), Some(two)) if !one.eq_ignore_ascii_case(two)))
    }

    /// The names of every algorithm this snapshot actually carries, strongest
    /// first.
    fn available_algorithms(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.sha256.is_some() {
            names.push("SHA-256");
        }
        if self.sha1.is_some() {
            names.push("SHA-1");
        }
        if self.md5.is_some() {
            names.push("MD5");
        }
        if self.crc32.is_some() {
            names.push("CRC32");
        }
        names
    }

    fn value_for(&self, algorithm: &str) -> Option<String> {
        let raw = match algorithm {
            "SHA-256" => self.sha256.as_deref(),
            "SHA-1" => self.sha1.as_deref(),
            "MD5" => self.md5.as_deref(),
            "CRC32" | "CRC32+size" => self.crc32.as_deref(),
            _ => None,
        }?;
        Some(raw.trim().to_ascii_lowercase())
    }
}

/// The inputs for [`summarize_library_dat_identity`]. Every field is a fact
/// EmuWiz already produced elsewhere.
#[derive(Debug, Clone, Copy)]
pub struct LibraryDatIdentityQuery<'a> {
    /// The provenance-carrying audit outcome the selected item was matched
    /// in.
    pub outcome: &'a DatAuditOutcome,
    /// The verdict the audit recorded for this item - from
    /// `outcome.report.entries[i].verdict`, or from an archive member's
    /// `verdict`.
    pub verdict: &'a AuditVerdict,
    /// The matched DAT ROM references the audit retained, when it did.
    /// Archive-member audits carry these; flat physical-file audits leave
    /// this empty and the summary falls back to the verdict's own names.
    pub matched_refs: &'a [DatRomRef],
    /// The item hashes the audit actually compared.
    pub audited_hashes: &'a LibraryItemHashes,
    /// The item's hashes as the library currently knows them (latest scan).
    /// `None` makes [`DatProvenanceFreshness`] `Unknown`.
    pub current_hashes: Option<&'a LibraryItemHashes>,
}

/// Where a library item stands against the DAT it was audited with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DatVerificationState {
    /// Exactly one DAT entry matched on a cryptographic hash.
    VerifiedSingleMatch { algorithm: String },
    /// CRC32 (with size where known) matched exactly one entry - probable,
    /// never proven.
    Probable,
    /// A hash matched more than one DAT entry; identity cannot be settled.
    AmbiguousMultipleCandidates {
        algorithm: String,
        candidate_count: usize,
    },
    /// Candidates existed but the available evidence conflicts.
    Conflicting { detail: String },
    /// Every comparable hash found no DAT entry.
    NoMatch,
    /// Only the filename matched - explicitly not verification.
    FilenameOnlyNotVerified,
    /// No reliable content evidence was available (e.g. an unreadable archive).
    NoUsableEvidence,
}

impl DatVerificationState {
    /// One entry, matched by SHA-1 or SHA-256: the file is that exact dump.
    pub fn exact_match(&self) -> bool {
        matches!(self, Self::VerifiedSingleMatch { algorithm }
            if ["SHA-1", "SHA-256"].contains(&algorithm.as_str()))
    }
}

impl DatVerificationState {
    fn from_verdict(verdict: &AuditVerdict) -> Self {
        match verdict {
            AuditVerdict::Exact { algorithm, .. } => Self::VerifiedSingleMatch {
                algorithm: (*algorithm).to_string(),
            },
            AuditVerdict::ExactMultipleCandidates {
                algorithm, count, ..
            } => Self::AmbiguousMultipleCandidates {
                algorithm: (*algorithm).to_string(),
                candidate_count: *count,
            },
            AuditVerdict::Probable { .. } => Self::Probable,
            AuditVerdict::ProbableMultipleCandidates {
                algorithm, count, ..
            } => Self::AmbiguousMultipleCandidates {
                algorithm: (*algorithm).to_string(),
                candidate_count: *count,
            },
            AuditVerdict::FilenameOnly { .. } => Self::FilenameOnlyNotVerified,
            AuditVerdict::Ambiguous { detail } => Self::Conflicting {
                detail: detail.clone(),
            },
            AuditVerdict::NotInDat => Self::NoMatch,
            AuditVerdict::NoUsableEvidence => Self::NoUsableEvidence,
        }
    }
}

/// The DAT source and catalogue snapshot this summary came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatSourceProvenance {
    /// The configured source's stable id.
    pub source_id: String,
    /// The configured source's display name.
    pub source_name: String,
    /// The DAT publisher family, already classified at parse time. `None`
    /// for a combined multi-source audit.
    pub ecosystem: Option<DatEcosystem>,
    /// The exact No-Intro representation recorded by the catalogue header.
    /// `None` means this source is not a No-Intro catalogue; `Unknown` is a
    /// real inspected No-Intro value and is never promoted to a guess.
    #[serde(default)]
    pub variant: Option<NoIntroVariant>,
    /// The catalogue `<version>` header - the closest thing most publishers
    /// carry to a source revision. `None` when the DAT had none or for a
    /// combined audit.
    pub source_revision: Option<String>,
    /// Exact catalogue bytes confirmed by a bounded native verification run.
    /// Absent on historical evidence and older audit entrypoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_sha256: Option<String>,
    /// The `<author>` header, when present.
    pub author: Option<String>,
    /// The system the catalogue was assigned when it was configured (by the
    /// person, or from its recognised header), as the audit carried it.
    /// Absent on older evidence; never guessed from the game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_platform: Option<String>,
    /// Every catalogue `<name>` header this audit actually read.
    pub catalogue_names: Vec<String>,
    /// The catalogue path the audit read from - provenance only.
    pub dat_path: String,
}

impl DatSourceProvenance {
    fn from_outcome(outcome: &DatAuditOutcome) -> Self {
        Self {
            source_id: outcome.source_id.clone(),
            source_name: outcome.source_display_name.clone(),
            ecosystem: outcome.catalogue_ecosystem,
            variant: outcome.catalogue_variant,
            source_revision: outcome.catalogue_version.clone(),
            catalogue_sha256: outcome.catalogue_sha256.clone(),
            author: outcome.catalogue_author.clone(),
            configured_platform: outcome.platform.clone(),
            catalogue_names: outcome.catalogue_names.clone(),
            dat_path: outcome.dat_path.clone(),
        }
    }
}

/// Provenance for one candidate in an ambiguous aggregate DAT result.
/// Candidate names remain separate from confidence: this only answers which
/// local catalogue supplied the already-existing candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatCandidateProvenance {
    pub game_name: String,
    pub rom_name: Option<String>,
    pub source: DatSourceProvenance,
}

impl DatSourceProvenance {
    fn from_evidence(evidence: &crate::dat::sources::audit_run::DatAuditEvidenceSource) -> Self {
        Self {
            source_id: evidence.source_id.clone(),
            source_name: evidence.source_display_name.clone(),
            ecosystem: evidence.catalogue_ecosystem,
            variant: evidence.catalogue_variant,
            source_revision: evidence.catalogue_revision.clone(),
            catalogue_sha256: None,
            author: None,
            configured_platform: None,
            catalogue_names: evidence.catalogue_names.clone(),
            dat_path: evidence.dat_path.clone(),
        }
    }
}

/// The canonical identity the DAT entry declares for a matched item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatCanonicalIdentity {
    /// The DAT `<game>` / `<machine>` name. `None` when nothing matched or
    /// the match was ambiguous between several names.
    pub canonical_dat_name: Option<String>,
    /// The DAT `<rom>` name for the matched member.
    pub canonical_rom_name: Option<String>,
    /// Region, when the DAT entry itself declares one (a `region=` attribute)
    /// or an unambiguous parenthesised region token is present in the entry
    /// name. `None` otherwise - never inferred from the file on disk.
    pub region: Option<String>,
    /// Revision, when the entry name carries an explicit `(Rev ...)` /
    /// `(v1.1)` token. `None` otherwise.
    pub revision: Option<String>,
}

/// Which hash confirmed the match, and its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatHashEvidenceSummary {
    /// e.g. `"SHA-1"`, `"MD5"`, `"CRC32"`, `"CRC32+size"`. `None` for a
    /// filename-only match, a no-match, or no usable evidence.
    pub matched_algorithm: Option<String>,
    /// The item's own hash value for [`Self::matched_algorithm`], lower-case
    /// hex. `None` when that value is not among the item's known hashes.
    pub matched_value: Option<String>,
    /// Every hash algorithm EmuWiz already holds for this item.
    pub available_algorithms: Vec<String>,
}

/// Whether the audit this summary rests on still describes the item as the
/// library currently knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DatProvenanceFreshness {
    /// The strongest hash the audit compared equals the item's current one.
    Current,
    /// The item's current hashes differ from those the audit compared - this
    /// summary describes a previous state of the file.
    Stale,
    /// Not enough overlapping hash evidence to tell current from stale.
    Unknown,
}

fn freshness(
    audited: &LibraryItemHashes,
    current: Option<&LibraryItemHashes>,
) -> DatProvenanceFreshness {
    let Some(current) = current else {
        return DatProvenanceFreshness::Unknown;
    };
    let compare = |a: &Option<String>, c: &Option<String>| match (a, c) {
        (Some(a), Some(c)) => Some(a.trim().eq_ignore_ascii_case(c.trim())),
        _ => None,
    };
    if let Some(verdict) = [
        compare(&audited.sha256, &current.sha256),
        compare(&audited.sha1, &current.sha1),
        compare(&audited.md5, &current.md5),
        compare(&audited.crc32, &current.crc32),
    ]
    .into_iter()
    .flatten()
    .next()
    {
        return if verdict {
            DatProvenanceFreshness::Current
        } else {
            DatProvenanceFreshness::Stale
        };
    }
    match (audited.size_bytes, current.size_bytes) {
        (Some(a), Some(c)) if a != c => DatProvenanceFreshness::Stale,
        _ => DatProvenanceFreshness::Unknown,
    }
}

/// A compact rollup of Arcade set / dependency completeness for the matched
/// entry, when the audit produced one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DatSetDependencySummary {
    /// No set resolution is available for this item. `reason` says why.
    Pending { reason: String },
    /// A single set resolution was found for the matched entry.
    Resolved {
        set_name: String,
        source_id: String,
        state: SetState,
        members_required: usize,
        members_verified: usize,
        members_missing: usize,
        members_bad: usize,
        members_borrowed: usize,
        disks_required: usize,
        /// Header-stated identities only; not verified CHD content.
        disks_identity_matched: usize,
        dependency_state: DependencyState,
        dependency_requirements: usize,
    },
}

fn set_dependency_summary(
    outcome: &DatAuditOutcome,
    canonical_name: Option<&str>,
) -> DatSetDependencySummary {
    if outcome.sets.is_empty() {
        return DatSetDependencySummary::Pending {
            reason: "this audit computed no catalogue set resolutions (DAT set data is not \
                     persisted on this build)"
                .to_string(),
        };
    }
    let Some(name) = canonical_name else {
        return DatSetDependencySummary::Pending {
            reason: "no single canonical DAT entry to attribute a set resolution to".to_string(),
        };
    };
    let matches: Vec<&SetResolution> = outcome
        .sets
        .iter()
        .filter(|resolution| resolution.identity.game_name == name)
        .collect();
    match matches.as_slice() {
        [] => DatSetDependencySummary::Pending {
            reason: "the matched entry is not part of a multi-member catalogue set in this DAT"
                .to_string(),
        },
        [resolution] => DatSetDependencySummary::Resolved {
            set_name: resolution.identity.game_name.clone(),
            source_id: resolution.identity.source_id.clone(),
            state: resolution.state.clone(),
            members_required: resolution.members_required.len(),
            members_verified: resolution.members_verified.len(),
            members_missing: resolution
                .members_required
                .len()
                .saturating_sub(resolution.members_verified.len()),
            members_bad: resolution.members_bad.len(),
            members_borrowed: resolution.members_borrowed.len(),
            disks_required: resolution.disks_required.len(),
            disks_identity_matched: resolution.disks_identity_matched.len(),
            dependency_state: resolution.dependencies.state,
            dependency_requirements: resolution.dependencies.requirements.len(),
        },
        _ => DatSetDependencySummary::Pending {
            reason: format!(
                "the DAT declares {} sets named {name:?}; identity cannot be attributed to one",
                matches.len()
            ),
        },
    }
}

/// One typed, GUI-ready DAT identity summary for a selected library item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryDatIdentitySummary {
    pub verification_state: DatVerificationState,
    pub source: DatSourceProvenance,
    pub canonical: DatCanonicalIdentity,
    pub hash_evidence: DatHashEvidenceSummary,
    pub provenance_freshness: DatProvenanceFreshness,
    /// The competing DAT entry names for an ambiguous / conflicting match,
    /// so a person can see what the audit could not decide between. Empty
    /// for every other state.
    pub ambiguous_candidates: Vec<String>,
    /// Per-candidate source provenance for an aggregate or ambiguous result.
    /// Empty only when the audit itself retained no candidate attribution.
    pub candidate_provenance: Vec<DatCandidateProvenance>,
    pub set_dependency: DatSetDependencySummary,
    /// The title a person chose among entries that fit the same bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_choice: Option<crate::dat::title_choice::PersonTitleChoice>,
    /// Every track matched exactly; only the cue sheet is not the catalogue's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cue_sheet_differs: bool,
}

impl LibraryDatIdentitySummary {
    /// The catalogue's game name as a TITLE for the game: `None` when the
    /// catalogue is a MAME software list, whose entry is a short code
    /// ("panzakb"), not a title. Use [`Self::short_code`] to show that code,
    /// labelled as such, on the verification page.
    #[must_use]
    pub fn title_name(&self) -> Option<&str> {
        if crate::database::names_games_by_short_code(self.source.ecosystem) {
            return None;
        }
        self.canonical.canonical_dat_name.as_deref()
    }

    /// The MAME short name when the catalogue is a software list.
    #[must_use]
    pub fn short_code(&self) -> Option<&str> {
        if crate::database::names_games_by_short_code(self.source.ecosystem) {
            return self.canonical.canonical_dat_name.as_deref();
        }
        None
    }

    /// `true` only for a single cryptographic-hash match. A CRC32 probable
    /// match, a filename-only match, and every ambiguous / conflicting /
    /// no-match state are all `false`.
    pub fn is_verified(&self) -> bool {
        matches!(
            self.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        )
    }

    /// `true` when the match resolved to more than one candidate or the
    /// evidence conflicts.
    pub fn is_ambiguous(&self) -> bool {
        matches!(
            self.verification_state,
            DatVerificationState::AmbiguousMultipleCandidates { .. }
                | DatVerificationState::Conflicting { .. }
        )
    }

    /// `true` when nothing in the DAT matched this item.
    pub fn is_no_match(&self) -> bool {
        matches!(
            self.verification_state,
            DatVerificationState::NoMatch | DatVerificationState::NoUsableEvidence
        )
    }
}

/// Names carried by a verdict: `(game_name, rom_name)` when it identifies one
/// entry, or the competing game names when it does not.
fn verdict_names(verdict: &AuditVerdict) -> (Option<String>, Option<String>, Vec<String>) {
    match verdict {
        AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        }
        | AuditVerdict::Probable {
            game_name,
            rom_name,
        }
        | AuditVerdict::FilenameOnly {
            game_name,
            rom_name,
        } => (Some(game_name.clone()), Some(rom_name.clone()), Vec::new()),
        AuditVerdict::ExactMultipleCandidates { game_names, .. }
        | AuditVerdict::ProbableMultipleCandidates { game_names, .. } => {
            (None, None, game_names.clone())
        }
        AuditVerdict::Ambiguous { .. }
        | AuditVerdict::NotInDat
        | AuditVerdict::NoUsableEvidence => (None, None, Vec::new()),
    }
}

/// Conservative, post-hash-match only region/revision extraction from a DAT
/// entry name. Reads only the entry the DAT already identified; never a
/// filename on disk. `None` whenever a token is not unambiguous.
pub(crate) fn region_revision_from_name(name: &str) -> (Option<String>, Option<String>) {
    const REGIONS: &[&str] = &[
        "usa",
        "europe",
        "japan",
        "world",
        "asia",
        "australia",
        "brazil",
        "canada",
        "china",
        "france",
        "germany",
        "italy",
        "korea",
        "netherlands",
        "spain",
        "sweden",
        "taiwan",
        "uk",
        "russia",
        "hong kong",
        "scandinavia",
        "latin america",
    ];
    let mut region = None;
    let mut revision = None;
    for token in name
        .split('(')
        .skip(1)
        .filter_map(|part| part.split_once(')').map(|(inner, _)| inner.trim()))
    {
        let lower = token.to_ascii_lowercase();
        if region.is_none() {
            let parts: Vec<&str> = token.split(',').map(str::trim).collect();
            if !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| REGIONS.contains(&part.to_ascii_lowercase().as_str()))
            {
                region = Some(parts.join(", "));
                continue;
            }
        }
        if revision.is_none()
            && (lower.starts_with("rev ")
                || lower.starts_with("rev.")
                || lower == "rev"
                || lower.starts_with("revision")
                || (lower.starts_with('v') && lower[1..].starts_with(|c: char| c.is_ascii_digit())))
        {
            revision = Some(token.to_string());
        }
    }
    (region, revision)
}

/// Builds the [`LibraryDatIdentitySummary`] for one selected library item
/// from an audit outcome and the verdict recorded for that item.
///
/// Pure: no I/O, no matching, no database access. `query.matched_refs` is
/// used for richer region evidence when present; otherwise the verdict's own
/// entry name is the only source and region/revision come from a
/// conservative name scan.
pub fn summarize_library_dat_identity(
    query: &LibraryDatIdentityQuery<'_>,
) -> LibraryDatIdentitySummary {
    let verification_state = DatVerificationState::from_verdict(query.verdict);
    let (game_name, rom_name, ambiguous_candidates) = verdict_names(query.verdict);

    // Region from the DAT ROM ref's own `region=` metadata, if the audit
    // retained one for this exact entry; otherwise a conservative name scan.
    let dat_region = query.matched_refs.iter().find_map(|reference| {
        reference
            .original_metadata
            .fields
            .get("region")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    });
    let (name_region, name_revision) = game_name
        .as_deref()
        .map(region_revision_from_name)
        .unwrap_or((None, None));

    let canonical = DatCanonicalIdentity {
        canonical_dat_name: game_name.clone(),
        canonical_rom_name: rom_name.clone(),
        region: dat_region.or(name_region),
        revision: name_revision,
    };

    let matched_algorithm = match query.verdict {
        AuditVerdict::Exact { algorithm, .. }
        | AuditVerdict::ExactMultipleCandidates { algorithm, .. }
        | AuditVerdict::ProbableMultipleCandidates { algorithm, .. } => {
            Some((*algorithm).to_string())
        }
        AuditVerdict::Probable { .. } => Some(
            if query.audited_hashes.crc32.is_some() && query.audited_hashes.size_bytes.is_some() {
                "CRC32+size".to_string()
            } else {
                "CRC32".to_string()
            },
        ),
        AuditVerdict::FilenameOnly { .. }
        | AuditVerdict::Ambiguous { .. }
        | AuditVerdict::NotInDat
        | AuditVerdict::NoUsableEvidence => None,
    };
    let matched_value = matched_algorithm
        .as_deref()
        .and_then(|algorithm| query.audited_hashes.value_for(algorithm));

    let hash_evidence = DatHashEvidenceSummary {
        matched_algorithm,
        matched_value,
        available_algorithms: query
            .audited_hashes
            .available_algorithms()
            .into_iter()
            .map(str::to_string)
            .collect(),
    };

    let source = query
        .outcome
        .evidence_sources
        .iter()
        .find(|evidence| {
            game_name.as_deref() == Some(evidence.game_name.as_str())
                && rom_name.as_deref() == Some(evidence.rom_name.as_str())
        })
        .map(DatSourceProvenance::from_evidence)
        .unwrap_or_else(|| DatSourceProvenance::from_outcome(query.outcome));
    let candidate_provenance = candidate_provenance(query.outcome, &ambiguous_candidates);

    LibraryDatIdentitySummary {
        cue_sheet_differs: false,
        person_choice: None,
        verification_state,
        source,
        canonical,
        hash_evidence,
        provenance_freshness: freshness(query.audited_hashes, query.current_hashes),
        ambiguous_candidates,
        candidate_provenance,
        set_dependency: set_dependency_summary(query.outcome, game_name.as_deref()),
    }
}

fn candidate_provenance(
    outcome: &DatAuditOutcome,
    candidates: &[String],
) -> Vec<DatCandidateProvenance> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut provenance: Vec<_> = outcome
        .evidence_sources
        .iter()
        .filter(|evidence| {
            candidates
                .iter()
                .any(|candidate| candidate == &evidence.game_name)
        })
        .map(|evidence| DatCandidateProvenance {
            game_name: evidence.game_name.clone(),
            rom_name: Some(evidence.rom_name.clone()),
            source: DatSourceProvenance::from_evidence(evidence),
        })
        .collect();
    if provenance.is_empty()
        && outcome.source_id != crate::dat::sources::audit_run::COMBINED_AUDIT_SOURCE_ID
    {
        let source = DatSourceProvenance::from_outcome(outcome);
        provenance = candidates
            .iter()
            .map(|game_name| DatCandidateProvenance {
                game_name: game_name.clone(),
                rom_name: None,
                source: source.clone(),
            })
            .collect();
    }
    provenance.sort_by(|a, b| {
        (&a.game_name, &a.source.source_id, &a.rom_name).cmp(&(
            &b.game_name,
            &b.source.source_id,
            &b.rom_name,
        ))
    });
    provenance.dedup_by(|a, b| {
        a.game_name == b.game_name
            && a.rom_name == b.rom_name
            && a.source.source_id == b.source.source_id
    });
    provenance
}

// ---------------------------------------------------------------------------
// Durable persistence bridge
// ---------------------------------------------------------------------------

/// Whether a DAT audit run examined everything it was asked to. Only an
/// [`DatAuditCompleteness::Exhaustive`] run may overwrite a prior stored
/// result with a *negative* verdict; a [`DatAuditCompleteness::Partial`]
/// run (cancelled, truncated, or otherwise incomplete) may only add or
/// improve, never destroy a prior name-bearing result with a false
/// no-match/ambiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatAuditCompleteness {
    Exhaustive,
    Partial,
}

/// The smallest set of already-produced facts needed to reconstruct a
/// [`LibraryDatIdentitySummary`] for one library item + one DAT source,
/// later, without re-running an audit, reopening a DAT file, or rehashing
/// anything.
///
/// Everything a person would see is snapshotted here (source display name,
/// catalogue names, canonical entry name, matched hash) so reconstruction
/// never depends on an external DAT file that may since have been deleted.
/// [`Self::source`]`.source_id` is still carried as the stable reference key
/// for source scoping and revision-drift detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedLibraryDatIdentity {
    pub verification_state: DatVerificationState,
    pub source: DatSourceProvenance,
    pub canonical: DatCanonicalIdentity,
    pub hash_evidence: DatHashEvidenceSummary,
    /// Competing DAT entry names for an ambiguous / conflicting match,
    /// preserved verbatim - never collapsed into one winner.
    pub ambiguous_candidates: Vec<String>,
    /// Candidate attribution captured at audit time. Older stored rows have
    /// no such detail and deserialize as an honest empty list.
    #[serde(default)]
    pub candidate_provenance: Vec<DatCandidateProvenance>,
    /// A durable, minimal reference to each matched catalogue entry: enough
    /// to name it and to preserve ambiguity, never enough (or needed) to
    /// reparse the DAT.
    pub matched_entries: Vec<DurableDatEntryRef>,
    /// The item hashes the audit actually compared - the baseline every
    /// later freshness check is made against.
    pub audited_hashes: LibraryItemHashes,
    /// When the audit that produced this ran (`now_utc_string()`-style).
    pub audited_at: String,
    /// Whether the audit that produced this examined everything.
    pub completeness: DatAuditCompleteness,
    /// Set only when this identity belongs to the outer archive row because
    /// one safe member of it matched exactly. `audited_hashes` is then the
    /// *outer* archive's (the freshness baseline); the member's own matched
    /// hash is `hash_evidence.matched_value`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_member: Option<ArchiveMemberProvenance>,
    /// For a loose CUE sheet verified as a whole disc: the fingerprint of the
    /// sheet and every referenced file, taken while each was hashed. Any
    /// later difference - a changed, replaced, missing or relinked file -
    /// makes this identity stale until the disc is audited again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disc_members: Vec<crate::identity_source::hashing::FileFingerprint>,
    /// The content hashes the audit found for each of `disc_members`, in the
    /// same order, so a later recheck can read every track again and compare
    /// content (not just the sheet's). Empty on rows saved before this
    /// existed; such a disc cannot be rechecked on storage that cannot prove
    /// its files unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disc_member_hashes: Vec<LibraryItemHashes>,
    /// Native hash-bound outer-file proof. Absent on historical snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_file: Option<crate::identity_source::hashing::FileFingerprint>,
    /// Raw X68000 disks were compared with the catalogue's DIM images too
    /// (see [`crate::dat::dim_contents`]). Absent on rows saved before that:
    /// a "not in this catalogue" among those is read once more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub raw_disks_as_dim: bool,
    /// When this result was saved from a checksum EmuWiz read earlier, the
    /// file unread at the save (see [`crate::dat::saved_checksum`]).
    /// [`Self::audited_at`] is then still the time of that read: the result
    /// identifies the game, and says nothing about the file's bytes since.
    /// Absent on a result saved from a read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_without_read_at: Option<String>,
    /// Set when a person chose the title of a file whose exact bytes match
    /// several entries (see [`crate::dat::title_choice`]). The contents are
    /// verified by the hash; only the title is the person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_choice: Option<crate::dat::title_choice::PersonTitleChoice>,
    /// What the other catalogues that matched the very same contents by
    /// SHA-1 or SHA-256 call it, word for word: release numbers and markers
    /// of another convention (`0123 - Game`, `Game (1988)(Acme)[0123]`) are
    /// kept here, whichever name is shown. Evidence to read, never a verdict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_listed_as: Vec<CatalogueListing>,
}

/// One catalogue's own name for some contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueListing {
    pub catalogue: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<super::model::DatEcosystem>,
    pub name: String,
    /// The listed file, which says more than the game's name for one disk or
    /// side of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// How one disc file recorded at audit time compares with the file now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscFileState {
    /// The very object that was hashed.
    Unchanged,
    /// Same path, size and modification time, but another device or inode -
    /// what a remounted network or FUSE drive reports - or any agreement at
    /// all on storage where that proves nothing
    /// ([`crate::identity_source::hashing::storage_is_weak`]). Not proof of a
    /// change, but the content is no longer known: it must be re-checked.
    IdentityUncertain(std::path::PathBuf),
    /// Size, modification or change time differ: the file was rewritten or
    /// replaced.
    Changed(std::path::PathBuf),
    /// Gone, or not a readable regular file.
    Missing(std::path::PathBuf),
    /// A sheet matched before whole-disc verification existed: its files
    /// were never recorded.
    NotRecorded,
}

impl DiscFileState {
    /// Compares one recorded fingerprint with the file now. Metadata only.
    pub fn of(recorded: &crate::identity_source::hashing::FileFingerprint) -> Self {
        let Some(now) = crate::identity_source::hashing::FileFingerprint::observe(&recorded.path)
        else {
            return Self::Missing(recorded.path.clone());
        };
        if &now == recorded {
            return if crate::identity_source::hashing::storage_is_weak(&recorded.path) {
                Self::IdentityUncertain(recorded.path.clone())
            } else {
                Self::Unchanged
            };
        }
        let same_content_stamp = now.size_bytes == recorded.size_bytes
            && now.modified_unix_seconds == recorded.modified_unix_seconds
            && now.object.map(|o| o.modified_nanoseconds)
                == recorded.object.map(|o| o.modified_nanoseconds);
        let other_object = match (now.object, recorded.object) {
            (Some(now), Some(then)) => now.device != then.device || now.inode != then.inode,
            _ => false,
        };
        if same_content_stamp && other_object {
            Self::IdentityUncertain(recorded.path.clone())
        } else {
            Self::Changed(recorded.path.clone())
        }
    }

    /// Why a verification resting on this file is not current, for people.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Unchanged => None,
            Self::IdentityUncertain(path) => Some(format!(
                "{} looks unchanged, but its storage cannot confirm that (was the drive remounted, or is it a network or archive mount?); re-check it to confirm its content",
                path.display()
            )),
            Self::Changed(path) => Some(format!(
                "{} changed since the disc was verified; audit it again",
                path.display()
            )),
            Self::Missing(path) => Some(format!(
                "{} is missing or unreadable; the disc cannot be verified",
                path.display()
            )),
            Self::NotRecorded => {
                Some("this disc was matched before whole-disc verification; audit it again".into())
            }
        }
    }
}

impl PersistedLibraryDatIdentity {
    /// Metadata-only proof tied to this exact library row path. Stored hashes
    /// may be reused only while the object(s) observed by the audit are unchanged.
    pub fn file_state_for_path(&self, path: &std::path::Path) -> DiscFileState {
        if let Some(sheet) = self.disc_members.first() {
            if sheet.path != path {
                return DiscFileState::NotRecorded;
            }
            return self.disc_files_state();
        }
        if self.disc_files_state() == DiscFileState::NotRecorded {
            return DiscFileState::NotRecorded;
        }
        match &self.audit_file {
            Some(proof) if proof.path == path => DiscFileState::of(proof),
            _ => DiscFileState::NotRecorded,
        }
    }

    /// The first recorded disc file that is missing or changed, otherwise the
    /// first whose content is uncertain, if any. A match on
    /// a catalogue `.cue` that recorded no disc files is `NotRecorded`: the
    /// sheet alone is not the disc.
    pub fn disc_files_state(&self) -> DiscFileState {
        let sheet_match = self
            .canonical
            .canonical_rom_name
            .as_deref()
            .is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name.ends_with(".cue") || name.ends_with(".gdi")
            });
        // Only a loose sheet stands for a disc on its own; an archive whose
        // representative member happens to be a `.cue` keeps its own
        // (archive-level) freshness rules.
        if sheet_match && self.archive_member.is_none() && self.disc_members.is_empty() {
            return DiscFileState::NotRecorded;
        }
        // A file that is gone or changed decides over one that is only
        // uncertain (every file is, on storage that cannot show a change).
        let mut uncertain = None;
        for state in self.disc_members.iter().map(DiscFileState::of) {
            match state {
                DiscFileState::Unchanged => {}
                DiscFileState::IdentityUncertain(_) => {
                    uncertain.get_or_insert(state);
                }
                worse => return worse,
            }
        }
        uncertain.unwrap_or(DiscFileState::Unchanged)
    }

    /// Whether every recorded disc file is still the object that was hashed.
    pub fn disc_members_unchanged(&self) -> bool {
        self.disc_files_state() == DiscFileState::Unchanged
    }
}

/// Which member of the outer archive produced a parent identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveMemberProvenance {
    /// Safe display name of the member inside the archive.
    pub member_name: String,
    /// Position in the archive's deterministic member enumeration.
    pub member_index: usize,
    /// Archive container format, e.g. `zip` / `7z`.
    pub archive_format: String,
    /// Algorithm the member's exact match was made on, e.g. `SHA-1`.
    pub algorithm: String,
    /// Every track of the disc matched the catalogue exactly; only the cue
    /// sheet (text written by whatever tool made the copy) is not the
    /// catalogue's. Older rows say nothing and read as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cue_sheet_differs: bool,
}

/// The words for a disc whose tracks match exactly and whose cue sheet differs.
pub const CUE_SHEET_DIFFERS_WORDS: &str =
    "Disc content matches the catalogue exactly; only the cue sheet differs";

/// A durable pointer to one catalogue entry a library item matched. Carries
/// only what identifies the entry to a person; the original DAT is never
/// needed to use it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableDatEntryRef {
    /// The stable DAT source id the entry belongs to.
    pub source_id: String,
    /// The `<game>` / `<machine>` name.
    pub game_name: String,
    /// The `<rom>` name for the matched member, when known.
    pub rom_name: Option<String>,
    /// The DAT's own checksums for the matched member, when the audit
    /// retained a [`DatRomRef`] (archive-member audits do). Lower-case hex,
    /// exactly as the parser normalised them.
    pub checksums: Vec<(String, String)>,
}

impl PersistedLibraryDatIdentity {
    /// Builds the durable snapshot from a freshly computed summary plus the
    /// hashes the audit compared and the completeness of that run.
    ///
    /// `matched_refs` is the transient [`DatRomRef`] slice from the audit
    /// (empty for a flat physical-file audit); only its durable parts are
    /// kept.
    pub fn from_summary(
        summary: &LibraryDatIdentitySummary,
        matched_refs: &[DatRomRef],
        audited_hashes: &LibraryItemHashes,
        audited_at: impl Into<String>,
        completeness: DatAuditCompleteness,
    ) -> Self {
        let source_id = summary.source.source_id.clone();
        let mut matched_entries: Vec<DurableDatEntryRef> = matched_refs
            .iter()
            .map(|reference| DurableDatEntryRef {
                source_id: source_id.clone(),
                game_name: reference.game_name.clone(),
                rom_name: Some(reference.rom_name.clone()),
                checksums: reference
                    .checksums
                    .iter()
                    .map(|checksum| {
                        (
                            checksum.algorithm.label().to_string(),
                            checksum.value.clone(),
                        )
                    })
                    .collect(),
            })
            .collect();
        if matched_entries.is_empty() {
            // Flat physical-file audit: fall back to the names the summary
            // itself carries (single match) or the competing candidate list
            // (ambiguous) - never invent a winner.
            if let Some(game_name) = &summary.canonical.canonical_dat_name {
                matched_entries.push(DurableDatEntryRef {
                    source_id: source_id.clone(),
                    game_name: game_name.clone(),
                    rom_name: summary.canonical.canonical_rom_name.clone(),
                    checksums: Vec::new(),
                });
            } else {
                matched_entries.extend(summary.ambiguous_candidates.iter().map(|game_name| {
                    DurableDatEntryRef {
                        source_id: source_id.clone(),
                        game_name: game_name.clone(),
                        rom_name: None,
                        checksums: Vec::new(),
                    }
                }));
            }
        }
        Self {
            verification_state: summary.verification_state.clone(),
            source: summary.source.clone(),
            canonical: summary.canonical.clone(),
            hash_evidence: summary.hash_evidence.clone(),
            ambiguous_candidates: summary.ambiguous_candidates.clone(),
            candidate_provenance: summary.candidate_provenance.clone(),
            matched_entries,
            audited_hashes: audited_hashes.clone(),
            audited_at: audited_at.into(),
            completeness,
            archive_member: None,
            disc_members: Vec::new(),
            disc_member_hashes: Vec::new(),
            audit_file: None,
            raw_disks_as_dim: false,
            saved_without_read_at: None,
            also_listed_as: Vec::new(),
            person_choice: None,
        }
    }

    /// Whether this stored verdict carries a positive, name- or
    /// candidate-bearing identity that a partial run must never clobber.
    pub fn carries_identity(&self) -> bool {
        !matches!(
            self.verification_state,
            DatVerificationState::NoMatch | DatVerificationState::NoUsableEvidence
        )
    }
}

/// What the caller knows about the DAT source *now*, used to derive
/// revision-drift and source-unavailable staleness at read time.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceFreshnessContext<'a> {
    /// The source's currently-configured catalogue `<version>`, when known.
    pub current_source_revision: Option<&'a str>,
    /// `false` when the DAT source is no longer configured / its file is
    /// gone - the stored identity stays visible, just `Unknown` freshness.
    pub source_available: bool,
    /// A bulk "this source's DAT was updated" flag persisted alongside the
    /// row (see
    /// `crate::database::Database::mark_library_dat_identity_stale_for_source_revision`).
    pub revision_marked_stale: bool,
}

impl PersistedLibraryDatIdentity {
    /// Rebuilds a [`LibraryDatIdentitySummary`] from this durable snapshot
    /// plus whatever is known about the item and source right now.
    ///
    /// Freshness is derived, never trusted from storage:
    /// - source not available now -> `Unknown`;
    /// - the source's current revision differs from the audited one, or a
    ///   bulk stale-mark is set -> `Stale`;
    /// - otherwise the current item hashes are compared to the audited
    ///   snapshot exactly as [`summarize_library_dat_identity`] does
    ///   (`Current` / `Stale` / `Unknown`).
    ///
    /// `set_dependency` is always [`DatSetDependencySummary::Pending`]: this
    /// is the seam where a persisted Arcade set/dependency verdict is meant
    /// to attach once that table exists.
    pub fn reconstruct_summary(
        &self,
        current_hashes: Option<&LibraryItemHashes>,
        context: SourceFreshnessContext<'_>,
    ) -> LibraryDatIdentitySummary {
        let provenance_freshness = if !context.source_available {
            DatProvenanceFreshness::Unknown
        } else if context.revision_marked_stale
            || revision_drifted(
                self.source.source_revision.as_deref(),
                context.current_source_revision,
            )
        {
            DatProvenanceFreshness::Stale
        } else {
            freshness(&self.audited_hashes, current_hashes)
        };

        LibraryDatIdentitySummary {
            cue_sheet_differs: self
                .archive_member
                .as_ref()
                .is_some_and(|member| member.cue_sheet_differs),
            person_choice: None,
            verification_state: self.verification_state.clone(),
            source: self.source.clone(),
            canonical: self.canonical.clone(),
            hash_evidence: self.hash_evidence.clone(),
            provenance_freshness,
            ambiguous_candidates: self.ambiguous_candidates.clone(),
            candidate_provenance: self.candidate_provenance.clone(),
            set_dependency: DatSetDependencySummary::Pending {
                reason: "a persisted Arcade set / dependency verdict is not yet linked into \
                         per-item identity persistence"
                    .to_string(),
            },
        }
    }
}

/// `true` only when both revision strings are known and differ - a
/// confirmed source-revision change. An unknown current revision is not a
/// change, so it never on its own makes a stored identity `Stale` (that
/// path falls through to the hash comparison instead).
fn revision_drifted(audited: Option<&str>, current: Option<&str>) -> bool {
    matches!((audited, current), (Some(a), Some(c)) if a.trim() != c.trim())
}

#[cfg(test)]
mod tests;

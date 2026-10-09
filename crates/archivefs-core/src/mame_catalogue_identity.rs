//! Read-only guard: may two pieces of MAME evidence be combined?
//!
//! EmuWiz holds MAME evidence from independent routes. The scan-time join is
//! bound to one hash-pinned catalogue (`mame-arcade:<version>:<sha256>`); a
//! Verify Games audit can use any arcade DAT or an installed build's listxml
//! and persists only a registry source id and the DAT's header version. Rows
//! from both live in `dat_set_audit_results`, where the same `dat_revision`
//! column holds a SHA-256 for join rows and a version string for audit rows.
//! Evidence about one catalogue says nothing reliable about another, so
//! nothing may be merged until every contributor names the same catalogue by
//! **version and hash**.
//!
//! This module only answers that identity question. It performs no I/O and no
//! scan, and it is not storage completeness, preservation verification,
//! compatibility or launch readiness: a `Trusted` verdict means "these facts
//! describe the same catalogue", nothing more. Whether that catalogue is the
//! installed MAME's is a separate, explicit question
//! ([`relate_to_installed_mame`]); MAME 0.174 is a legitimate historical
//! catalogue here, not the authority for every installation.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::dat::mame_arcade_join::VerifiedMameDat;
use crate::dat::model::DatEcosystem;
use crate::database::PersistedSetAuditResult;
use crate::identity_source::providers::mame::normalize_mame_version;

/// Prefix of the source id the hash-pinned scan-time join persists.
const JOIN_SOURCE_PREFIX: &str = "mame-arcade";

/// A catalogue named by both its MAME build and the SHA-256 of its bytes.
/// The version is normalised (`0.174`); the hash is lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct MameCatalogueIdentity {
    pub version: String,
    pub sha256: String,
}

/// Where a claim came from. Kept for the report; never used as identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogueEvidenceOrigin {
    /// A persisted scan-time join row (hash-pinned loader).
    ScanTimeJoin,
    /// A persisted Verify Games set-audit row.
    SetAudit,
    /// A catalogue loaded and hash-checked in this process.
    VerifiedCatalogue,
    /// Supplied by a caller from somewhere else.
    Other,
}

/// What one piece of evidence says about its catalogue. Every field is what
/// the evidence actually carries; nothing is inferred from a filename.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CatalogueClaim {
    pub origin: CatalogueEvidenceOrigin,
    /// The persisted source id, for the report only.
    pub source_id: String,
    pub ecosystem: Option<DatEcosystem>,
    /// Normalised MAME build, when the evidence states a readable one.
    pub version: Option<String>,
    /// Lowercase SHA-256 of the catalogue bytes, when the evidence carries one.
    pub sha256: Option<String>,
}

/// Why a claim cannot establish a catalogue identity on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceGap {
    /// The evidence is not marked as a MAME arcade catalogue.
    UnknownSource,
    MissingVersion,
    MissingHash,
}

/// A claim that lacks provenance, with exactly what is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InsufficientClaim {
    pub claim: CatalogueClaim,
    pub gaps: Vec<ProvenanceGap>,
}

/// The guard's answer. Only [`Self::Trusted`] permits combining evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CatalogueIdentityVerdict {
    /// Every claim names this one catalogue by version and hash.
    Trusted { identity: MameCatalogueIdentity },
    /// At least two claims name different catalogues (a different version, or
    /// the same version with a different hash). Never resolved by preference.
    Mismatched { claims: Vec<CatalogueClaim> },
    /// No contradiction was found, but at least one claim cannot name its
    /// catalogue by version and hash. Unknown, not a match.
    InsufficientProvenance {
        insufficient: Vec<InsufficientClaim>,
    },
    /// There is no evidence to judge.
    MissingEvidence,
}

impl CatalogueIdentityVerdict {
    /// The single catalogue all evidence describes, if that was established.
    pub fn trusted(&self) -> Option<&MameCatalogueIdentity> {
        match self {
            Self::Trusted { identity } => Some(identity),
            _ => None,
        }
    }

    /// Whether the judged evidence may be combined. False for every outcome
    /// except [`Self::Trusted`].
    pub fn allows_combining(&self) -> bool {
        self.trusted().is_some()
    }
}

fn valid_sha256(value: &str) -> Option<String> {
    let value = value.trim();
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

impl CatalogueClaim {
    /// A claim from explicit facts. Unreadable versions and malformed hashes
    /// become `None` rather than a value that could accidentally compare equal.
    pub fn new(
        origin: CatalogueEvidenceOrigin,
        source_id: impl Into<String>,
        ecosystem: Option<DatEcosystem>,
        version: Option<&str>,
        sha256: Option<&str>,
    ) -> Self {
        Self {
            origin,
            source_id: source_id.into(),
            ecosystem,
            version: version.and_then(normalize_mame_version),
            sha256: sha256.and_then(valid_sha256),
        }
    }

    /// The claim made by a catalogue that was loaded and hash-checked here.
    pub fn from_verified_catalogue(catalogue: &VerifiedMameDat) -> Self {
        Self::new(
            CatalogueEvidenceOrigin::VerifiedCatalogue,
            format!(
                "{JOIN_SOURCE_PREFIX}:{}:{}",
                catalogue.version, catalogue.sha256
            ),
            Some(DatEcosystem::MAMEArcade),
            Some(&catalogue.version),
            Some(&catalogue.sha256),
        )
    }

    /// The claim a persisted `dat_set_audit_results` row makes.
    ///
    /// A scan-time join row is recognised by its exact source id shape
    /// `mame-arcade:<version>:<sha256>`, and its `dat_revision` (which holds
    /// the same hash) must agree; a disagreement leaves the hash unknown
    /// rather than choosing one. Any other row is a set-audit row: its
    /// `dat_revision` is the DAT's header version and no hash was persisted,
    /// so it can state at most a version. The source id is never parsed for
    /// identity beyond that exact join shape.
    pub fn from_persisted(row: &PersistedSetAuditResult) -> Self {
        let mut parts = row.source_id.splitn(3, ':');
        if let (Some(JOIN_SOURCE_PREFIX), Some(version), Some(hash)) =
            (parts.next(), parts.next(), parts.next())
            && let Some(hash) = valid_sha256(hash)
        {
            let revision_agrees = row
                .dat_revision
                .as_deref()
                .and_then(valid_sha256)
                .is_some_and(|revision| revision == hash);
            return Self {
                origin: CatalogueEvidenceOrigin::ScanTimeJoin,
                source_id: row.source_id.clone(),
                ecosystem: row.ecosystem,
                version: normalize_mame_version(version),
                sha256: revision_agrees.then_some(hash),
            };
        }
        Self {
            origin: CatalogueEvidenceOrigin::SetAudit,
            source_id: row.source_id.clone(),
            ecosystem: row.ecosystem,
            version: row.dat_revision.as_deref().and_then(normalize_mame_version),
            sha256: None,
        }
    }

    fn gaps(&self) -> Vec<ProvenanceGap> {
        let mut gaps = Vec::new();
        if self.ecosystem != Some(DatEcosystem::MAMEArcade) {
            gaps.push(ProvenanceGap::UnknownSource);
        }
        if self.version.is_none() {
            gaps.push(ProvenanceGap::MissingVersion);
        }
        if self.sha256.is_none() {
            gaps.push(ProvenanceGap::MissingHash);
        }
        gaps
    }
}

/// The distinct claims made by persisted rows. Stale rows are skipped: they
/// describe a catalogue state that has since been superseded and must not be
/// combined with current evidence.
pub fn claims_from_persisted(rows: &[PersistedSetAuditResult]) -> Vec<CatalogueClaim> {
    rows.iter()
        .filter(|row| !row.stale)
        .map(CatalogueClaim::from_persisted)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Judges whether `claims` all describe one catalogue. Pure and fail-closed:
/// a contradiction is reported before a gap, and a gap is never read as
/// agreement.
pub fn judge_catalogue_identity(claims: &[CatalogueClaim]) -> CatalogueIdentityVerdict {
    if claims.is_empty() {
        return CatalogueIdentityVerdict::MissingEvidence;
    }
    // Any two stated versions, or any two stated hashes, that differ are a
    // contradiction even when a claim is otherwise incomplete.
    let versions: BTreeSet<&str> = claims
        .iter()
        .filter_map(|claim| claim.version.as_deref())
        .collect();
    let hashes: BTreeSet<&str> = claims
        .iter()
        .filter_map(|claim| claim.sha256.as_deref())
        .collect();
    if versions.len() > 1 || hashes.len() > 1 {
        let distinct: Vec<CatalogueClaim> = claims
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        return CatalogueIdentityVerdict::Mismatched { claims: distinct };
    }
    let insufficient: Vec<InsufficientClaim> = claims
        .iter()
        .filter_map(|claim| {
            let gaps = claim.gaps();
            (!gaps.is_empty()).then(|| InsufficientClaim {
                claim: claim.clone(),
                gaps,
            })
        })
        .collect();
    if !insufficient.is_empty() {
        return CatalogueIdentityVerdict::InsufficientProvenance { insufficient };
    }
    match (versions.into_iter().next(), hashes.into_iter().next()) {
        (Some(version), Some(sha256)) => CatalogueIdentityVerdict::Trusted {
            identity: MameCatalogueIdentity {
                version: version.to_string(),
                sha256: sha256.to_string(),
            },
        },
        // Unreachable: no gaps means every claim stated both. Fail closed anyway.
        _ => CatalogueIdentityVerdict::MissingEvidence,
    }
}

/// How a trusted catalogue relates to the installed MAME build. This is a
/// version comparison only; it is not a compatibility or readiness claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstalledMameRelation {
    /// The catalogue's build number equals the installed build's.
    SameBuild { version: String },
    /// The catalogue describes a different build (for example a historical
    /// 0.174 catalogue with a newer MAME installed).
    DifferentBuild {
        catalogue: String,
        installed: String,
    },
    /// The installed build is not known or not readable. Unknown.
    InstalledVersionUnavailable,
    /// The catalogue identity itself was not established. Unknown.
    CatalogueNotTrusted,
}

impl InstalledMameRelation {
    /// Whether the evidence establishes that the catalogue is the installed
    /// build's. Only then may anything be worded as about "current MAME".
    pub fn describes_installed_mame(&self) -> bool {
        matches!(self, Self::SameBuild { .. })
    }
}

/// Relates `verdict` to the installed MAME's reported version, when known.
pub fn relate_to_installed_mame(
    verdict: &CatalogueIdentityVerdict,
    installed_version: Option<&str>,
) -> InstalledMameRelation {
    let Some(identity) = verdict.trusted() else {
        return InstalledMameRelation::CatalogueNotTrusted;
    };
    let Some(installed) = installed_version.and_then(normalize_mame_version) else {
        return InstalledMameRelation::InstalledVersionUnavailable;
    };
    if installed == identity.version {
        InstalledMameRelation::SameBuild { version: installed }
    } else {
        InstalledMameRelation::DifferentBuild {
            catalogue: identity.version.clone(),
            installed,
        }
    }
}

#[cfg(test)]
mod tests;

//! One read-only view of what is already known about a game's identity.
//!
//! EmuWiz keeps identity facts in existing stores: the live
//! [`GameIdentityReport`] of the last scan, the cached
//! [`crate::verified_identity_cache`] rows (`verified_identity_facts`), and the
//! saved DAT matches ([`LibraryDatIdentitySummary`], `library_dat_identities`).
//! Saves, cheats, naming, grouping and RomM each used to pick their own slice.
//! This module joins them under one freshness rule so every consumer reads the
//! same answer. It adds no store, writes nothing and inspects no file.
//!
//! # Never an authorization
//!
//! Like the cache it reads, the view is for display, matching and grouping
//! only. Launch, cheat Apply and every write keep re-inspecting the content
//! fresh; nothing here may be passed to them as proof.
//!
//! # Freshness rule
//!
//! * A live report from a scan that finished is current evidence and wins
//!   over the cache for every kind it reached a verdict on - a rejected value
//!   (Missing, Invalid, Ambiguous, Candidate) suppresses the cached fact just
//!   as a verified one replaces it. "Not checked" statuses (Deferred,
//!   Unsupported, ResourceLimitReached) leave the cache alone. A report an
//!   unfinished scan left behind is history and is ignored.
//! * A cached fact counts only when its file snapshot is
//!   [`IdentityFactFreshness::Current`]. `Stale` facts are dropped; `Unknown`
//!   ones are kept as [`ViewFreshness::NotRechecked`] and never returned as
//!   verified.
//! * A DAT match counts only when it is a single cryptographic match whose
//!   [`DatProvenanceFreshness`] is `Current` (which already folds in the
//!   source's `revision_marked_stale` mark).
//! * Two different verified values for one kind are a conflict: neither is
//!   returned as verified, and both are listed in [`GameIdentityView::conflicts`].
//!   Candidate, filename-only and other unverified evidence is never included.

use crate::dat::library_identity_summary::{
    DatProvenanceFreshness, LibraryDatIdentitySummary, PersistedLibraryDatIdentity,
};
use crate::game_identity::{GameIdentityReport, IdentityConfidence, IdentityKind, IdentityStatus};
use crate::verified_identity_cache::{IdentityFactFreshness, PersistedIdentityFact};

/// Kinds that name one release (a disc or package serial, product code or
/// game id), read from the content itself. Shared so every consumer that
/// asks "which release is this" means the same thing.
pub const RELEASE_SERIAL_KINDS: &[IdentityKind] = &[
    IdentityKind::Ps1Serial,
    IdentityKind::Ps2Serial,
    IdentityKind::PspDiscId,
    IdentityKind::Ps3TitleId,
    IdentityKind::Ps4TitleId,
    IdentityKind::SaturnProductNumber,
    IdentityKind::DreamcastProductCode,
    IdentityKind::SegaCdProductCode,
    IdentityKind::DolphinGameId,
];

/// Kinds that tell revisions, discs or regions of one release apart, read
/// from the content itself. A serial alone is shared by every revision.
pub const RELEASE_QUALIFIER_KINDS: &[IdentityKind] = &[
    IdentityKind::DolphinRevision,
    IdentityKind::DolphinDiscNumber,
    IdentityKind::DolphinRegion,
    IdentityKind::Pcsx2ExecutableCrc,
];

/// Whether a fact in the view can be relied on now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewFreshness {
    /// From a finished scan, or a cached fact whose file has not changed.
    Current,
    /// Cached, but the file could not be compared with its snapshot.
    NotRechecked,
}

/// Where a fact came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewSource {
    LiveReport,
    Cached,
}

/// One verified identity fact (serial, product code, game id, content hash...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewFact {
    pub kind: IdentityKind,
    pub value: String,
    pub freshness: ViewFreshness,
    pub source: ViewSource,
}

/// One saved DAT match that still describes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewDatMatch {
    pub source_id: String,
    pub canonical_name: Option<String>,
    pub rom_name: Option<String>,
    pub region: Option<String>,
    pub revision: Option<String>,
    /// The `(algorithm, value)` this match was made on, as the audit recorded
    /// it. Lookup input only.
    pub matched_hash: Option<(String, String)>,
    /// The names of the lists that gave this match.
    pub lists: Vec<String>,
}

/// What a set of lookup hashes describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupScope {
    /// The whole file.
    WholeFile,
    /// One member inside an archive (the archive's own hashes differ).
    ArchiveMember { member_name: String },
    /// The stored file exactly as it is on disk, e.g. a compressed `.chd`
    /// disc image whose Redump identity was verified track by track. These
    /// are the file's own hashes, never a catalogue's: they find only a
    /// copy of the same file (RomM hashes the files it stores) and are never
    /// shown or used as the game's catalogue hashes.
    ContainerFile,
}

/// Hashes to look a game up by in another catalogue. Lookup input only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupHashes {
    /// `(algorithm, lower-case hex)` pairs, e.g. `("SHA-1", "...")`.
    pub checksums: Vec<(String, String)>,
    /// The size these checksums describe: the whole file's audited size.
    /// `None` for an archive member (the saved entry records no member size,
    /// and the archive's own size is never offered).
    pub size_bytes: Option<u64>,
    pub scope: LookupScope,
}

impl LookupHashes {
    /// The value for one algorithm (`"CRC32"`, `"MD5"`, `"SHA-1"`,
    /// `"SHA-256"`), compared without case.
    pub fn value(&self, algorithm: &str) -> Option<&str> {
        self.checksums
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(algorithm))
            .map(|(_, value)| value.as_str())
    }
}

/// Two verified values that disagree for one kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewConflict {
    pub kind: IdentityKind,
    pub values: Vec<String>,
}

/// Everything already known about one game's identity, under one rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameIdentityView {
    pub facts: Vec<ViewFact>,
    pub dat_matches: Vec<ViewDatMatch>,
    pub conflicts: Vec<ViewConflict>,
    /// Hashes recorded by a current, verified DAT match, for lookups in other
    /// catalogues (for example RomM by hash). See [`Self::lookup_hashes`].
    lookup: Option<LookupHashes>,
}

impl GameIdentityView {
    /// Builds the view from facts the caller already has. Pure.
    ///
    /// `live_current` is `false` when the scan that produced `live` did not
    /// finish; its report is then ignored.
    pub fn build(
        live: Option<&GameIdentityReport>,
        live_current: bool,
        cached: &[(PersistedIdentityFact, IdentityFactFreshness)],
        dat: &[LibraryDatIdentitySummary],
    ) -> Self {
        let mut facts: Vec<ViewFact> = Vec::new();
        // Kinds the finished scan looked at and reached a verdict on, whether
        // it confirmed a value or rejected one. The cache never outranks them.
        let mut superseded: Vec<IdentityKind> = Vec::new();
        if let Some(report) = live.filter(|_| live_current) {
            for evidence in &report.evidence {
                if supersedes_cache(evidence.status) && !superseded.contains(&evidence.kind) {
                    superseded.push(evidence.kind);
                }
                if evidence.status != IdentityStatus::Verified
                    || evidence.confidence == IdentityConfidence::FilenameOnly
                {
                    continue;
                }
                let Some(value) = evidence.value.as_deref() else {
                    continue;
                };
                push_unique(
                    &mut facts,
                    ViewFact {
                        kind: evidence.kind,
                        value: value.to_owned(),
                        freshness: ViewFreshness::Current,
                        source: ViewSource::LiveReport,
                    },
                );
            }
        }
        for (fact, freshness) in cached {
            // A finished scan is newer evidence for every kind it reached a
            // verdict on, including a rejected value (Missing, Invalid,
            // Ambiguous, Candidate): the old cached value must not survive it.
            if superseded.contains(&fact.kind) {
                continue;
            }
            if fact.confidence == IdentityConfidence::FilenameOnly {
                continue;
            }
            let freshness = match freshness {
                IdentityFactFreshness::Current => ViewFreshness::Current,
                IdentityFactFreshness::Unknown => ViewFreshness::NotRechecked,
                IdentityFactFreshness::Stale => continue,
            };
            push_unique(
                &mut facts,
                ViewFact {
                    kind: fact.kind,
                    value: fact.value.clone(),
                    freshness,
                    source: ViewSource::Cached,
                },
            );
        }

        let mut conflicts: Vec<ViewConflict> = Vec::new();
        for fact in &facts {
            if conflicts.iter().any(|c| c.kind == fact.kind) {
                continue;
            }
            let mut values: Vec<String> = facts
                .iter()
                .filter(|f| f.kind == fact.kind)
                .map(|f| f.value.clone())
                .collect();
            values.sort();
            values.dedup();
            if values.len() > 1 {
                conflicts.push(ViewConflict {
                    kind: fact.kind,
                    values,
                });
            }
        }

        let dat_matches = dat
            .iter()
            .filter(|summary| {
                summary.is_verified()
                    && summary.provenance_freshness == DatProvenanceFreshness::Current
            })
            .map(|summary| ViewDatMatch {
                source_id: summary.source.source_id.clone(),
                canonical_name: summary.title_name().map(str::to_string),
                rom_name: summary.canonical.canonical_rom_name.clone(),
                region: summary.canonical.region.clone(),
                revision: summary.canonical.revision.clone(),
                matched_hash: summary
                    .hash_evidence
                    .matched_algorithm
                    .clone()
                    .zip(summary.hash_evidence.matched_value.clone()),
                lists: summary.source.catalogue_names.clone(),
            })
            .collect();

        Self {
            facts,
            dat_matches,
            conflicts,
            lookup: None,
        }
    }

    /// The current verified values of these kinds, without conflicting ones,
    /// in a stable order. `NotRechecked` facts are never returned.
    pub fn verified_values(&self, kinds: &[IdentityKind]) -> Vec<String> {
        let mut out: Vec<String> = self
            .facts
            .iter()
            .filter(|f| kinds.contains(&f.kind))
            .filter(|f| f.freshness == ViewFreshness::Current)
            .filter(|f| !self.conflicts.iter().any(|c| c.kind == f.kind))
            .map(|f| f.value.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The current, non-conflicting revision/disc/region qualifiers of this
    /// release, as stable `Kind=value` strings in a fixed order. Two files
    /// with the same serial are the same release only when these are equal.
    pub fn release_qualifiers(&self) -> Vec<String> {
        RELEASE_QUALIFIER_KINDS
            .iter()
            .flat_map(|kind| {
                self.verified_values(std::slice::from_ref(kind))
                    .into_iter()
                    .map(move |value| format!("{kind:?}={value}"))
            })
            .collect()
    }

    /// Attaches lookup hashes from the first saved DAT row whose summary is
    /// a current, verified single match. Each pair is that row's summary and
    /// the persisted row itself.
    ///
    /// The matched DAT entry's own checksums are used (they describe the
    /// game, also when it sits inside an archive). The audited hashes are
    /// used only for a whole file with no entry checksums: for an archive
    /// member they are the archive's, not the game's, and are never offered.
    /// A stale, unknown, probable or ambiguous match attaches nothing.
    pub fn with_lookup_hashes(
        mut self,
        saved: &[(LibraryDatIdentitySummary, PersistedLibraryDatIdentity)],
    ) -> Self {
        self.lookup = saved.iter().find_map(|(summary, row)| {
            if !summary.is_verified()
                || summary.provenance_freshness != DatProvenanceFreshness::Current
            {
                return None;
            }
            // A CHD matched track by track: the catalogue entry's checksums
            // describe its first track, not the `.chd` file, and are never
            // offered. The file's own audited hashes are, marked as such, for
            // finding the same stored file (RomM indexes whole files).
            if summary.hash_evidence.matched_algorithm.as_deref()
                == Some(crate::dat::chd_track_audit::TRACK_SHA1)
            {
                if row.archive_member.is_some() {
                    return None;
                }
                let audited = &row.audited_hashes;
                let checksums: Vec<(String, String)> = [
                    ("CRC32", &audited.crc32),
                    ("MD5", &audited.md5),
                    ("SHA-1", &audited.sha1),
                    ("SHA-256", &audited.sha256),
                ]
                .into_iter()
                .filter_map(|(name, value)| {
                    value
                        .as_deref()
                        .map(|value| (name.to_string(), value.to_ascii_lowercase()))
                })
                .collect();
                return (!checksums.is_empty()).then_some(LookupHashes {
                    checksums,
                    size_bytes: audited.size_bytes,
                    scope: LookupScope::ContainerFile,
                });
            }
            let scope = match &row.archive_member {
                Some(member) => LookupScope::ArchiveMember {
                    member_name: member.member_name.clone(),
                },
                None => LookupScope::WholeFile,
            };
            let entry = match row.matched_entries.as_slice() {
                [entry] if !entry.checksums.is_empty() => Some(entry.checksums.clone()),
                _ => None,
            };
            let checksums = match (entry, &scope) {
                (Some(checksums), _) => checksums,
                (None, LookupScope::WholeFile) => {
                    let audited = &row.audited_hashes;
                    [
                        ("CRC32", &audited.crc32),
                        ("MD5", &audited.md5),
                        ("SHA-1", &audited.sha1),
                        ("SHA-256", &audited.sha256),
                    ]
                    .into_iter()
                    .filter_map(|(name, value)| {
                        value
                            .as_deref()
                            .map(|value| (name.to_string(), value.to_ascii_lowercase()))
                    })
                    .collect()
                }
                (None, _) => return None,
            };
            let size_bytes = match scope {
                LookupScope::WholeFile => row.audited_hashes.size_bytes,
                _ => None,
            };
            (!checksums.is_empty()).then_some(LookupHashes {
                checksums,
                size_bytes,
                scope,
            })
        });
        self
    }

    /// Hashes to look this game up by in another catalogue (RomM by hash),
    /// with what they describe.
    ///
    /// **Lookup input only.** They come from a current, verified DAT match;
    /// they are never proof of identity, never an authorization, and nothing
    /// may be written or launched because a lookup by them found something.
    pub fn lookup_hashes(&self) -> Option<&LookupHashes> {
        self.lookup.as_ref()
    }

    /// The whole view for one catalogued archive, as Blue sees it, for
    /// readers outside the GUI (CLI, background reports): the saved report
    /// (ignored after an unfinished scan), cached facts judged against the
    /// file now, and saved DAT matches judged by
    /// [`crate::dat::current_dat_identity::current_dat_identities`] (the one
    /// shared freshness rule), with lookup hashes attached.
    pub fn load_with_lookup(
        database: &crate::database::Database,
        archive: &crate::database::PersistedArchive,
        configured_sources: &std::collections::HashMap<
            String,
            crate::dat::configured_catalogues::ConfiguredCatalogue,
        >,
    ) -> crate::Result<Self> {
        let live_current =
            !crate::launch::evidence_freshness::EvidenceFreshness::from_stored_health(
                &archive.last_known_health,
            )
            .is_incomplete();
        let current_file = std::fs::metadata(&archive.absolute_path)
            .ok()
            .map(|metadata| crate::launch::process_spawn::CapturedFileIdentity::capture(&metadata));
        let saved: Vec<(LibraryDatIdentitySummary, PersistedLibraryDatIdentity)> =
            crate::dat::current_dat_identity::current_dat_identities(
                database,
                archive.id,
                &archive.absolute_path,
                configured_sources,
            )?
            .into_iter()
            .filter_map(|current| current.summary.map(|summary| (summary, current.persisted)))
            .collect();
        let summaries: Vec<LibraryDatIdentitySummary> =
            saved.iter().map(|(summary, _)| summary.clone()).collect();
        Ok(Self::load(
            database,
            archive.id,
            archive.identity_report.as_ref(),
            live_current,
            current_file.as_ref(),
            &summaries,
        )?
        .with_lookup_hashes(&saved))
    }

    /// Reads the cached verified facts for one archive and builds the view.
    ///
    /// `current_file` is the file's identity now, used only to decide cached
    /// freshness (`None` keeps those facts `NotRechecked`). `dat` is the
    /// caller's saved DAT summaries: only the caller knows which sources are
    /// configured, their current revisions and the item's current hashes,
    /// which [`crate::database::Database::library_dat_identity_summary_for_item`]
    /// needs to judge DAT freshness honestly.
    pub fn load(
        database: &crate::database::Database,
        archive_id: i64,
        live: Option<&GameIdentityReport>,
        live_current: bool,
        current_file: Option<&crate::launch::process_spawn::CapturedFileIdentity>,
        dat: &[LibraryDatIdentitySummary],
    ) -> crate::Result<Self> {
        let cached = database
            .verified_identity_facts_for_archive_with_freshness(archive_id, current_file)?;
        Ok(Self::build(live, live_current, &cached, dat))
    }
}

/// Whether a finished scan's evidence of this status replaces the cache for
/// its kind. Statuses that mean "not checked" (Deferred, Unsupported,
/// ResourceLimitReached) leave the cached fact in place under its own
/// freshness rule.
fn supersedes_cache(status: IdentityStatus) -> bool {
    match status {
        IdentityStatus::Verified
        | IdentityStatus::Candidate
        | IdentityStatus::Missing
        | IdentityStatus::Invalid
        | IdentityStatus::Ambiguous => true,
        IdentityStatus::Deferred
        | IdentityStatus::Unsupported
        | IdentityStatus::ResourceLimitReached => false,
    }
}

fn push_unique(facts: &mut Vec<ViewFact>, fact: ViewFact) {
    if !facts
        .iter()
        .any(|f| f.kind == fact.kind && f.value == fact.value)
    {
        facts.push(fact);
    }
}

#[cfg(test)]
#[path = "game_identity_view_tests.rs"]
mod tests;

//! One typed, read-only abstraction for an *installed* DAT catalogue.
//!
//! Before this module, "installed catalogue" was four different things
//! (see `docs/INSTALLED_DAT_CATALOGUE_PICKER_AUDIT.md`): a local registry
//! entry in `dat_sources.toml`, a No-Intro pack snapshot projected locally,
//! a selected TOSEC release-pack member projected locally, and a typed
//! managed MAME / Redump snapshot in `managed_dat_sources.toml` +
//! `managed-dats`. The three user journeys (Build Playing Library / 1G1R,
//! Verify Games, Repair) each selected a catalogue differently, and 1G1R
//! selected by *raw filesystem path*.
//!
//! This module adds:
//!
//! * [`CatalogueRef`] - a stable, explicit logical identity for a chosen
//!   catalogue. **Never a `PathBuf`.** A path is an implementation detail
//!   surfaced only as technical metadata.
//! * [`InstalledCatalogueSummary`] - a shared projection suitable for a
//!   future beginner-facing picker. Every derived field carries an
//!   [`EvidenceValue`] so "not inspected" and "inspected, still unknown"
//!   are distinguishable.
//! * [`list_installed_catalogues`] - deterministic, de-duplicated,
//!   per-row-fault-tolerant enumeration across the supported stores.
//! * [`resolve_catalogue`] - binds a [`CatalogueRef`] to real bytes,
//!   **fails closed**, and for content-addressed managed snapshots
//!   **re-hashes the backing file** and proves it still matches the
//!   selected snapshot (the gap the audit identified).
//! * thin adapters into the existing [`DatAuditRequest`],
//!   [`CombinedDatAuditSource`] and [`LibraryScanRequest`] so Verify and
//!   Repair can consume the same reference without a second parser or a
//!   second chooser, plus [`ResolvedCatalogue::parsed`] which is exactly
//!   what `build_playing_library_plan` already needs.
//!
//! No election / 1G1R semantics, DAT parsing limit, managed-trust
//! contract, repair re-proof rule, or combined-audit disagreement rule
//! changes here. This module only unifies *selection*.
//!
//! ## Not yet in v1
//!
//! * A multi-DAT **folder** local source is represented honestly as an
//!   [`CatalogueAvailability::AggregateFolder`] and is **not** eligible for
//!   single-catalogue 1G1R / Repair. Stable per-member references are a
//!   later step.
//! * No-Intro pack members are enriched only where their local projection
//!   is already registered; the pack store is not enumerated separately, so
//!   there is nothing to de-duplicate there yet.
//! * A persisted per-workflow "active catalogue" choice is deliberately
//!   deferred - see the audit's step 8.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::dat::identity::identify_dat_source;
use crate::dat::limits::DatLimits;
use crate::dat::managed_sources::ManagedDatSources;
use crate::dat::model::{DatEcosystem, ParsedDat};
use crate::dat::parsers::parse_dat_file;
use crate::dat::sources::audit_run::{CombinedDatAuditSource, DatAuditRequest};
use crate::dat::sources::{
    DatHealthState, DatSourceEntry, DatSourceKind, DatSourceOwnership, DatSourceRegistry,
};
use crate::dat::updates::{
    ManagedDatProvider, ManagedDatSourceDescriptor, ManagedDatSourceId, ManagedDatState,
    load_managed_dat_state, resolve_current_managed_dat_source,
};
pub mod setup_status;
#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Reference
// ---------------------------------------------------------------------------

/// The stable, explicit logical identity of a chosen installed catalogue.
///
/// This is what a picker keys its selection by - **never** a displayed
/// path, a list index, or a filename. A path can move, a folder can hold
/// many catalogues, and a managed snapshot can be replaced by an update;
/// none of those may silently change what an already-open choice meant.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CatalogueRef {
    /// A catalogue registered in the local `dat_sources.toml` registry,
    /// named by its stable registration source ID. This covers manually
    /// added local files, and the local projections of accepted No-Intro
    /// pack members and applied TOSEC release-pack members (all of which
    /// already own a local source ID).
    ///
    /// `member` is reserved for a future per-file reference inside a
    /// folder source; until stable member identity exists a folder source
    /// is an aggregate and cannot be a single-catalogue choice.
    Local {
        source_id: String,
        member: Option<LocalCatalogueMemberRef>,
    },
    /// The *current* validated snapshot of a typed EmuWiz-managed source,
    /// bound to the exact snapshot SHA-256 so a later update cannot
    /// silently redefine the selection. The provider is carried inside
    /// `source_id`.
    ManagedCurrent {
        source_id: ManagedDatSourceId,
        snapshot_sha256: String,
    },
}

impl CatalogueRef {
    /// A local file/registry source by ID (no folder member).
    pub fn local(source_id: impl Into<String>) -> Self {
        Self::Local {
            source_id: source_id.into(),
            member: None,
        }
    }

    /// The current managed snapshot of a typed source.
    pub fn managed_current(
        source_id: ManagedDatSourceId,
        snapshot_sha256: impl Into<String>,
    ) -> Self {
        Self::ManagedCurrent {
            source_id,
            snapshot_sha256: snapshot_sha256.into(),
        }
    }

    /// A stable, human-inspectable token. Used only for deterministic
    /// ordering and diagnostics - it is **not** parsed back into a
    /// reference.
    pub fn token(&self) -> String {
        match self {
            Self::Local { source_id, member } => match member {
                Some(member) => format!("local:{source_id}#{}", member.relative_path.display()),
                None => format!("local:{source_id}"),
            },
            Self::ManagedCurrent {
                source_id,
                snapshot_sha256,
            } => format!(
                "managed:{}:{}@{}",
                managed_provider_token(source_id.provider),
                source_id.source_key,
                &snapshot_sha256[..snapshot_sha256.len().min(12)]
            ),
        }
    }
}

/// A future per-file reference inside a folder source. Source-scoped, never
/// a raw absolute child path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalCatalogueMemberRef {
    /// The member's path relative to the folder source root.
    pub relative_path: PathBuf,
}

fn managed_provider_token(provider: ManagedDatProvider) -> &'static str {
    match provider {
        ManagedDatProvider::MameSoftwareList => "mame",
        ManagedDatProvider::RedumpBios => "redump-bios",
        ManagedDatProvider::RedumpGames => "redump-games",
        ManagedDatProvider::Fbneo => "fbneo",
    }
}

/// The exact `dat_source_id` string a managed catalogue's audit results are
/// persisted under (`library_dat_identities`/`dat_set_audit_results`), for
/// callers that need to key off it without re-resolving the whole catalogue
/// For example, this is used to mark a source's rows stale right after a successful managed
/// update. This is the single source of truth for that format: it is what
/// [`resolve_catalogue`]'s own [`CatalogueRef::ManagedCurrent`] arm builds
/// (`format!("{provider_token}:{source_key}")`) - deliberately **not**
/// [`ManagedDatSourceId`]'s own [`std::fmt::Display`] impl, which uses a
/// different token/separator (`"{storage_component}/{source_key}"`) meant
/// for `managed_dat_sources.toml` provenance, not for
/// `library_dat_identities.dat_source_id`. Using the two interchangeably
/// would silently key stale-marking off a string no persisted row ever
/// carries.
pub fn managed_dat_audit_source_id(source_id: &ManagedDatSourceId) -> String {
    format!(
        "{}:{}",
        managed_provider_token(source_id.provider),
        source_id.source_key
    )
}

// ---------------------------------------------------------------------------
// Evidence-carrying values
// ---------------------------------------------------------------------------

/// A derived value plus how confident we are in it.
///
/// A plain `Option<T>` cannot tell "we never looked" from "we looked and it
/// is genuinely unknown", and cannot represent honest ambiguity. Every
/// derived catalogue field uses this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceValue<T> {
    /// The user explicitly set this (e.g. a manual platform assignment).
    Assigned(T),
    /// Derived from strong typed / parsed evidence (e.g. a managed
    /// descriptor, or a resolved DAT platform identity).
    Confirmed(T),
    /// The evidence points at more than one equally valid answer. Never
    /// collapsed to the first.
    Ambiguous(Vec<T>),
    /// Inspected, and still not determinable.
    Unknown,
    /// Could not be inspected at all (missing / corrupt backing artifact).
    Unavailable,
}

impl<T> EvidenceValue<T> {
    pub fn confirmed(&self) -> Option<&T> {
        match self {
            Self::Confirmed(value) | Self::Assigned(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_ambiguous(&self) -> bool {
        matches!(self, Self::Ambiguous(_))
    }
}

/// A conservatively detected catalogue variant. Matches the set the
/// No-Intro pack importer already derives; no general cross-provider
/// variant field is invented, and `Unknown` is common and is never a
/// silent stand-in for either headered or headerless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogueVariant {
    Headered,
    Headerless,
    Aftermarket,
    Bios,
    Unknown,
}

impl CatalogueVariant {
    pub fn label(self) -> &'static str {
        match self {
            Self::Headered => "Headered",
            Self::Headerless => "Headerless",
            Self::Aftermarket => "Aftermarket",
            Self::Bios => "BIOS",
            Self::Unknown => "Unknown",
        }
    }
}

/// Where a catalogue's bytes came from, as trust evidence (not free text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueProvenance {
    /// A path the user registered themselves. Registered is not "trusted"
    /// or "current".
    UserRegistered,
    /// A local projection of an accepted browser-assisted No-Intro pack
    /// member.
    NoIntroPackProjection,
    /// A local projection of an applied TOSEC release-pack member.
    TosecReleasePackProjection { pack_id: String },
    /// A typed EmuWiz-managed snapshot.
    EmuWizManaged { provider: ManagedDatProvider },
}

/// Availability is separate from `enabled` / selected. An enabled local
/// entry can be missing; a configured managed source can be uninstalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueAvailability {
    /// Backing artifact present and shaped correctly; the summary was
    /// built without a parse error. (A parse is still done at resolve
    /// time.)
    Ready,
    /// The registered file/folder is not present.
    Missing { reason: String },
    /// Present but its persisted health is stale or never established;
    /// revalidate before use.
    NeedsValidation { reason: String },
    /// Present but unreadable / not a DAT / parser refused it.
    Corrupt { reason: String },
    /// A managed source whose typed state is inconsistent or whose current
    /// snapshot object is not resolvable.
    StaleManagedState { reason: String },
    /// A local *folder* source: potentially many catalogues. Not a
    /// single-catalogue choice in v1.
    AggregateFolder { note: String },
    /// The reference names a source this build cannot resolve.
    Unregistered { reason: String },
}

impl CatalogueAvailability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    /// A short, plain-English reason, or `""` for `Ready`.
    pub fn reason(&self) -> &str {
        match self {
            Self::Ready => "",
            Self::Missing { reason }
            | Self::NeedsValidation { reason }
            | Self::Corrupt { reason }
            | Self::StaleManagedState { reason }
            | Self::Unregistered { reason } => reason,
            Self::AggregateFolder { note } => note,
        }
    }
}

/// Which workflows a summary may legitimately feed. BIOS / non-game
/// catalogues are never silently offered as game catalogues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogueCapabilities {
    /// Explicit one-catalogue Verify audit.
    pub verify: bool,
    /// Participation in the existing combined multi-evidence audit / rename.
    pub combined_evidence: bool,
    /// Single-catalogue Repair Review scan.
    pub repair: bool,
    /// Single-catalogue Build Playing Library (1G1R).
    pub single_catalogue_1g1r: bool,
}

impl CatalogueCapabilities {
    const NONE: Self = Self {
        verify: false,
        combined_evidence: false,
        repair: false,
        single_catalogue_1g1r: false,
    };

    /// A ready, non-BIOS single catalogue can feed every game flow.
    const GAME_SINGLE: Self = Self {
        verify: true,
        combined_evidence: true,
        repair: true,
        single_catalogue_1g1r: true,
    };
}

/// The store a summary was enumerated from - the primary ordering key
/// after platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CatalogueStore {
    LocalRegistry,
    ManagedMameSoftwareList,
    ManagedRedumpGames,
    ManagedRedumpBios,
    ManagedFbneo,
}

impl CatalogueStore {
    fn order_key(self) -> u8 {
        match self {
            Self::LocalRegistry => 0,
            Self::ManagedMameSoftwareList => 1,
            Self::ManagedRedumpGames => 2,
            Self::ManagedRedumpBios => 3,
            Self::ManagedFbneo => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LocalRegistry => "Local registry",
            Self::ManagedMameSoftwareList => "Managed · MAME software list",
            Self::ManagedRedumpGames => "Managed · Redump games",
            Self::ManagedRedumpBios => "Managed · Redump BIOS",
            Self::ManagedFbneo => "Managed · FBNeo",
        }
    }
}

// ---------------------------------------------------------------------------
// Summary
// ---------------------------------------------------------------------------

/// A shared, read-only projection of one installed catalogue for a picker.
///
/// Only claims supported by this row's evidence are represented; unknowns
/// are honest. Technical `technical_path` / `content_sha256` / IDs are
/// retained but are not the primary label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledCatalogueSummary {
    pub reference: CatalogueRef,
    pub store: CatalogueStore,
    pub display_name: String,
    /// Canonical-platform display where derivable, plus how it was
    /// derived. `Assigned` = set in the local settings (who set it is
    /// `platform_origin`, never implied); `Confirmed` = strong typed/parsed
    /// identity.
    pub platform: EvidenceValue<String>,
    /// Who set a locally assigned platform: the person, "Apply all safe
    /// matches", or unrecorded. `NotSet` for rows without one.
    pub platform_origin: crate::dat::sources::PlatformProvenance,
    pub ecosystem: EvidenceValue<DatEcosystem>,
    pub variant: EvidenceValue<CatalogueVariant>,
    /// Header/upstream revision string where known.
    pub revision: Option<String>,
    /// Local `added_unix_seconds` for a local row (projection time only for
    /// a No-Intro projection), or a managed source's retrieval time.
    pub imported_or_retrieved_at: Option<u64>,
    /// A content SHA-256 where one is persisted (managed snapshots; some
    /// TOSEC members). Generic local files have none until re-hashed.
    pub content_sha256: Option<String>,
    pub provenance: CatalogueProvenance,
    pub availability: CatalogueAvailability,
    /// Local enabled flag / managed "current snapshot exists". Distinct
    /// from availability.
    pub enabled: bool,
    pub capabilities: CatalogueCapabilities,
    /// The backing file/folder path - technical metadata only.
    pub technical_path: Option<PathBuf>,
}

impl InstalledCatalogueSummary {
    /// The tuple used for deterministic, stable ordering. Never uses raw
    /// path or list index.
    fn order_tuple(&self) -> (String, u8, String, String, String, String) {
        let platform = match &self.platform {
            EvidenceValue::Assigned(p) | EvidenceValue::Confirmed(p) => p.clone(),
            EvidenceValue::Ambiguous(_) => "\u{fffe}ambiguous".to_string(),
            EvidenceValue::Unknown | EvidenceValue::Unavailable => "\u{ffff}unknown".to_string(),
        };
        let ecosystem = self
            .ecosystem
            .confirmed()
            .map(|e| e.label().to_string())
            .unwrap_or_else(|| "\u{ffff}".to_string());
        let variant = self
            .variant
            .confirmed()
            .map(|v| v.label().to_string())
            .unwrap_or_else(|| "\u{ffff}".to_string());
        (
            platform,
            self.store.order_key(),
            ecosystem,
            variant,
            self.display_name.clone(),
            self.reference.token(),
        )
    }
}

// ---------------------------------------------------------------------------
// Inventory inputs (injected for tests)
// ---------------------------------------------------------------------------

/// Everything [`list_installed_catalogues`] / [`resolve_catalogue`] read.
/// All roots are injected so a test never touches the real app data dir.
#[derive(Debug, Clone, Copy)]
pub struct CatalogueInventoryInputs<'a> {
    pub local_registry: &'a DatSourceRegistry,
    pub managed_sources: &'a ManagedDatSources,
    pub managed_root: &'a Path,
    /// DAT parser limits used by [`resolve_catalogue`]. Enumeration itself
    /// does not parse; this is carried so a single inputs value drives both.
    pub limits: DatLimits,
}

// ---------------------------------------------------------------------------
// Enumeration
// ---------------------------------------------------------------------------

/// Enumerate every installed catalogue across the supported stores.
///
/// * deterministic order: `(platform, store, ecosystem, variant,
///   display_name, typed reference)`;
/// * de-duplicated by [`CatalogueRef`];
/// * per-row fault tolerant - a broken managed state or missing local file
///   produces an *unavailable* row, it does not drop unrelated rows;
/// * distinct ecosystems and distinct variants for one platform stay
///   distinct;
/// * **no row is selected.**
pub fn list_installed_catalogues(
    inputs: CatalogueInventoryInputs<'_>,
) -> Vec<InstalledCatalogueSummary> {
    let mut rows: Vec<InstalledCatalogueSummary> = Vec::new();

    for entry in inputs.local_registry.sorted_all() {
        rows.push(summarise_local(entry));
    }

    // Managed MAME software lists + Redump games are game catalogues.
    // Redump BIOS is enumerated but never game-capable. Each configured
    // entry is resolved on its own so a single stale state cannot drop the
    // rest of its store.
    for (store, provider, is_game) in [
        (
            CatalogueStore::ManagedMameSoftwareList,
            ManagedDatProvider::MameSoftwareList,
            true,
        ),
        (
            CatalogueStore::ManagedRedumpGames,
            ManagedDatProvider::RedumpGames,
            true,
        ),
        (
            CatalogueStore::ManagedRedumpBios,
            ManagedDatProvider::RedumpBios,
            false,
        ),
        (
            CatalogueStore::ManagedFbneo,
            ManagedDatProvider::Fbneo,
            true,
        ),
    ] {
        for descriptor in managed_descriptors(inputs.managed_sources, provider) {
            let descriptor = match descriptor {
                Ok(descriptor) => descriptor,
                Err(_) => continue,
            };
            let mut summary = summarise_managed(
                store,
                descriptor.source_id().clone(),
                load_managed_row(inputs.managed_root, &descriptor),
                is_game,
            );
            // Keep disabled registrations visible without offering them as
            // verification data or contradicting current identity loading.
            if descriptor.update_policy() == crate::dat::updates::ManagedDatUpdatePolicy::Disabled {
                summary.enabled = false;
                summary.capabilities = CatalogueCapabilities::NONE;
            }
            rows.push(summary);
        }
    }

    // De-duplicate by reference (keep the first, which is store-ordered).
    let mut seen: HashSet<CatalogueRef> = HashSet::new();
    rows.retain(|row| seen.insert(row.reference.clone()));

    rows.sort_by_key(|row| row.order_tuple());
    tell_same_names_apart(&mut rows);
    rows
}

/// The lists checks use for one system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListsInUse {
    /// One of them is a normal game list.
    pub normal: bool,
    /// One of them is kept up to date by EmuWiz, so it is in no list of the
    /// person's own.
    pub managed: bool,
}

/// The systems checks have a catalogue for. A list whose header does not say
/// what it is counts as a normal one: only what is known to be special does not.
pub fn systems_with_lists(inputs: CatalogueInventoryInputs<'_>) -> BTreeMap<String, ListsInUse> {
    let special: HashSet<CatalogueRef> = inputs
        .local_registry
        .entries()
        .iter()
        .filter(|entry| {
            entry.health.current_header().is_some_and(|header| {
                super::catalogue_recognition::is_special_list(
                    header.name.as_deref(),
                    header.ecosystem,
                )
            })
        })
        .map(|entry| CatalogueRef::local(&entry.id))
        .collect();
    let own: HashSet<CatalogueRef> = inputs
        .local_registry
        .entries()
        .iter()
        .map(|entry| CatalogueRef::local(&entry.id))
        .collect();
    let mut systems: BTreeMap<String, ListsInUse> = BTreeMap::new();
    for row in list_installed_catalogues(inputs) {
        if !row.capabilities.single_catalogue_1g1r {
            continue;
        }
        if let EvidenceValue::Assigned(system) | EvidenceValue::Confirmed(system) = row.platform {
            let system = match crate::canonical_platform_for_alias(&system) {
                Some(known) => known.to_string(),
                None => system,
            };
            let lists = systems.entry(system).or_default();
            lists.normal |= !special.contains(&row.reference);
            lists.managed |= !own.contains(&row.reference);
        }
    }
    systems
}

/// Which of several ready catalogues for one system to use without asking:
/// the one from the system's primary provider (No-Intro for cartridges,
/// Redump for discs, TOSEC for the older computers) that is not a special
/// variant (Flux, Bitstream, Digital and the like). Returns an index only when
/// that leaves exactly one; two equally good catalogues, or none, return
/// `None` and the person is asked.
pub fn preferred_catalogue(platform: &str, rows: &[InstalledCatalogueSummary]) -> Option<usize> {
    if rows.len() == 1 {
        return Some(0);
    }
    let tiers = catalogue_tiers(platform, rows);
    tiers
        .into_iter()
        .find(|tier| !tier.is_empty())
        .filter(|tier| tier.len() == 1)
        .map(|tier| tier[0])
}

/// Every ready catalogue for a system in the order to try them: the primary
/// provider's plain catalogues first, then its variants, then other
/// providers' plain catalogues, then their variants. Within a group the
/// order is the list's own. Used to try the next one when the first has no
/// match.
pub fn ranked_catalogues(platform: &str, rows: &[InstalledCatalogueSummary]) -> Vec<usize> {
    catalogue_tiers(platform, rows)
        .into_iter()
        .flatten()
        .collect()
}

/// Why a list stands where it does among those that fit a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ListStanding {
    /// The person set this list to the system.
    ChosenByPerson,
    /// From a source the system's games are normally listed by.
    MainSource,
    OtherSource,
}

/// One of the lists that fit a system.
#[derive(Debug, Clone)]
pub struct FittingList {
    /// With the kind of list filled in, also where the summary leaves it open.
    pub summary: InstalledCatalogueSummary,
    pub standing: ListStanding,
    /// The place of its source: those the system is normally listed by, then
    /// the others in one fixed order.
    source: usize,
    /// The numbers of its version, where known: of two lists from one source
    /// the newer goes first.
    version: Option<Vec<u64>>,
    /// A special variant (Flux, Digital and the like) comes after the plain
    /// list of the same standing.
    pub variant: bool,
}

impl FittingList {
    /// Lower goes first; equal means neither is trusted above the other.
    pub fn rank(&self) -> ListRank<'_> {
        let newest_first = std::cmp::Reverse(self.version.as_deref());
        (self.standing, self.source, self.variant, newest_first)
    }
}

/// The order of the lists of one system: see [`FittingList::rank`].
pub type ListRank<'a> = (
    ListStanding,
    usize,
    bool,
    std::cmp::Reverse<Option<&'a [u64]>>,
);

/// The numbers in a version or date, in their order: "0.174" before "0.262".
fn version_numbers(version: &str) -> Option<Vec<u64>> {
    let numbers: Vec<u64> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect();
    (!numbers.is_empty()).then_some(numbers)
}

/// EVERY usable list of a system, in the order to ask them. Several lists are
/// no contradiction: they go together, each for what the ones before it do
/// not know. Whether they contradict each other can only be said of one game,
/// by [`by_standing`].
pub fn fitting_lists(platform: &str, inputs: CatalogueInventoryInputs<'_>) -> Vec<FittingList> {
    let primary = primary_sources(platform);
    let mut lists: Vec<FittingList> = usable_lists_of(platform, inputs)
        .into_iter()
        .map(|mut summary| {
            let kind = ecosystem_of(&summary, inputs);
            if let Some(kind) = kind {
                summary.ecosystem = EvidenceValue::Confirmed(kind);
            }
            let place = primary.iter().position(|own| Some(*own) == kind);
            let chosen = crate::dat::sources::PlatformProvenance::ChosenByPerson;
            let standing = if summary.platform_origin == chosen {
                ListStanding::ChosenByPerson
            } else if place.is_some() {
                ListStanding::MainSource
            } else {
                ListStanding::OtherSource
            };
            FittingList {
                source: place.unwrap_or_else(|| {
                    primary.len() + kind.map_or(usize::MAX / 2, |kind| kind as usize)
                }),
                version: summary
                    .revision
                    .clone()
                    .or_else(|| recorded_version(&summary, inputs))
                    .and_then(|version| version_numbers(&version)),
                variant: is_variant_name(&summary.display_name),
                summary,
                standing,
            }
        })
        .collect();
    // Stable: within one rank the inventory's own order stays.
    lists.sort_by(|a, b| a.rank().cmp(&b.rank()));
    lists
}

/// Lists the person added for a system and has in use, that cannot be used
/// now: their file is gone, damaged, or changed since it was checked. Each
/// with the kind of list it was when last read.
pub(crate) fn lists_out_of_reach(
    platform: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Vec<(String, Option<DatEcosystem>)> {
    list_installed_catalogues(inputs)
        .into_iter()
        .filter(|row| {
            matches!(
                row.availability,
                CatalogueAvailability::Missing { .. }
                    | CatalogueAvailability::Corrupt { .. }
                    | CatalogueAvailability::NeedsValidation { .. }
            )
        })
        .filter(|row| is_for(row, platform))
        .filter_map(|row| {
            let entry = local_entry(&row, inputs)?;
            let kind = entry.health.header.as_ref().and_then(|h| h.ecosystem);
            (entry.enabled && entry.kind == DatSourceKind::File).then_some((row.display_name, kind))
        })
        .collect()
}

fn is_for(row: &InstalledCatalogueSummary, platform: &str) -> bool {
    matches!(
        &row.platform,
        EvidenceValue::Assigned(own) | EvidenceValue::Confirmed(own)
            if platform_matches(own, platform)
    )
}

/// The entry of a list the person added.
fn local_entry<'a>(
    list: &InstalledCatalogueSummary,
    inputs: CatalogueInventoryInputs<'a>,
) -> Option<&'a DatSourceEntry> {
    let CatalogueRef::Local { source_id, .. } = &list.reference else {
        return None;
    };
    let entries = inputs.local_registry.entries();
    entries.iter().find(|entry| entry.id == *source_id)
}

/// The version its last check read from an arcade list the person added.
fn recorded_version(
    list: &InstalledCatalogueSummary,
    inputs: CatalogueInventoryInputs<'_>,
) -> Option<String> {
    match local_entry(list, inputs)?
        .health
        .arcade_catalogue_revisions
        .as_slice()
    {
        [one] => one.version.clone(),
        _ => None,
    }
}

/// Whose list this is. A list the person added does not say so in its
/// summary: its checked header does, or the list itself.
fn ecosystem_of(
    list: &InstalledCatalogueSummary,
    inputs: CatalogueInventoryInputs<'_>,
) -> Option<DatEcosystem> {
    let header = || {
        local_entry(list, inputs)?
            .health
            .current_header()?
            .ecosystem
    };
    list.ecosystem
        .confirmed()
        .copied()
        .or_else(header)
        .or_else(|| Some(resolve_catalogue(&list.reference, inputs).ok()?.ecosystem))
}

/// What the lists that know a game say of it together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TogetherSaid<T> {
    Nothing,
    /// The answer of the first list that knows it.
    One(T),
    /// Lists trusted alike say different things: only a person can tell.
    /// The first of the answers.
    Contradict(T),
}

/// Puts the answers of several lists together, each with its list's rank. A
/// list only contradicts one of its own rank; one of a lower rank is passed
/// over.
pub fn by_standing<R: Ord, T>(
    answers: impl IntoIterator<Item = (R, T)>,
    same: impl Fn(&T, &T) -> bool,
) -> TogetherSaid<T> {
    let mut best: Option<(R, T, bool)> = None;
    for (rank, answer) in answers {
        best = Some(match best {
            None => (rank, answer, false),
            Some((held, first, differ)) => match rank.cmp(&held) {
                std::cmp::Ordering::Less => (rank, answer, false),
                std::cmp::Ordering::Greater => (held, first, differ),
                std::cmp::Ordering::Equal => {
                    let differ = differ || !same(&first, &answer);
                    (held, first, differ)
                }
            },
        });
    }
    match best {
        None => TogetherSaid::Nothing,
        Some((_, answer, false)) => TogetherSaid::One(answer),
        Some((_, answer, true)) => TogetherSaid::Contradict(answer),
    }
}

/// The sources a system's games are normally listed by, best first.
fn primary_sources(platform: &str) -> Vec<DatEcosystem> {
    use crate::dat::coverage_expectations::{
        CoverageSourceRole, ExpectedAuthoritativeSource, PlatformCoverageExpectation,
        expected_authoritative_coverage,
    };
    let sources = match expected_authoritative_coverage(Some(platform)) {
        PlatformCoverageExpectation::ExpectedAuthoritativeSource { source, .. } => {
            vec![source.source]
        }
        PlatformCoverageExpectation::MultipleCandidateSources { sources, .. } => sources
            .into_iter()
            .filter(|s| s.role == CoverageSourceRole::Primary)
            .map(|s| s.source)
            .collect(),
        _ => Vec::new(),
    };
    sources
        .into_iter()
        .filter_map(|source| match source {
            ExpectedAuthoritativeSource::Dat(ecosystem) => Some(ecosystem),
            _ => None,
        })
        .collect()
}

fn catalogue_tiers(platform: &str, rows: &[InstalledCatalogueSummary]) -> [Vec<usize>; 4] {
    let primary = primary_sources(platform);
    let mut tiers: [Vec<usize>; 4] = Default::default();
    for (index, row) in rows.iter().enumerate() {
        let is_primary = row
            .ecosystem
            .confirmed()
            .is_some_and(|e| primary.contains(e));
        let variant = is_variant_name(&row.display_name);
        tiers[usize::from(!is_primary) * 2 + usize::from(variant)].push(index);
    }
    // No primary catalogue at all: the first two groups are empty and the
    // rest are used as they are.
    tiers
}

/// Whether a catalogue's title carries a variant in brackets, ignoring a
/// trailing version or file note added to tell same-named catalogues apart.
fn is_variant_name(name: &str) -> bool {
    let base = match name.rfind(" (") {
        Some(at) if name[at..].contains("file ") || name[at..].contains("version ") => &name[..at],
        _ => name,
    };
    base.contains('(')
}

/// Catalogues that share a display name (a pack can hold several DATs with
/// the same title) get the facts that differ added in brackets: version,
/// kind, import date, and the file they came from. A catalogue whose name is
/// unique is untouched, so nothing else about a row changes.
pub(crate) fn tell_same_names_apart(rows: &mut [InstalledCatalogueSummary]) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        groups
            .entry(row.display_name.to_lowercase())
            .or_default()
            .push(index);
    }
    for indexes in groups.into_values().filter(|group| group.len() > 1) {
        let parts = |row: &InstalledCatalogueSummary| -> [Option<String>; 4] {
            [
                row.revision.as_ref().map(|r| format!("version {r}")),
                row.variant.confirmed().map(|v| v.label().to_owned()),
                row.imported_or_retrieved_at.map(|t| {
                    format!(
                        "added {}",
                        crate::format_unix_timestamp_utc(t as i64)
                            .get(..10)
                            .unwrap_or("")
                    )
                }),
                row.technical_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| format!("file {}", n.to_string_lossy())),
            ]
        };
        let all: Vec<[Option<String>; 4]> = indexes.iter().map(|&i| parts(&rows[i])).collect();
        // A kind of fact is shown only where it tells the rows apart.
        let differs: [bool; 4] =
            std::array::from_fn(|kind| all.iter().any(|row| row[kind] != all[0][kind]));
        for (&index, facts) in indexes.iter().zip(&all) {
            let mut shown: Vec<&str> = (0..4)
                .filter(|&kind| differs[kind])
                .filter_map(|kind| facts[kind].as_deref())
                .collect();
            if shown.is_empty() {
                // Nothing differs but the identity: show the file at least.
                shown.extend(facts.iter().flatten().map(String::as_str).next_back());
            }
            if !shown.is_empty() {
                rows[index].display_name =
                    format!("{} ({})", rows[index].display_name, shown.join(", "));
            }
        }
    }
}

/// The system an enabled catalogue with no system set is a list of extras for,
/// when its checked header names exactly that one system (Educational,
/// Multimedia, Homebrew... lists of TOSEC). It gives a positive match for that
/// system's games, with the list named in the result; it is never used alone
/// and never to call a game absent. A catalogue whose system a person undid
/// or cleared is left alone.
fn header_extras_platform(entry: &DatSourceEntry) -> Option<String> {
    use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
    if !entry.enabled
        || entry.automatic_system_declined
        || entry.kind != DatSourceKind::File
        || !matches!(
            entry.health.state(),
            DatHealthState::Valid | DatHealthState::ValidWithWarnings
        )
    {
        return None;
    }
    let header = entry.health.current_header()?;
    match recognise_catalogue(header.name.as_deref(), header.ecosystem) {
        CatalogueRecognition::Extras { platform, .. } => {
            Some(crate::platform::display_name_for(platform).to_string())
        }
        _ => None,
    }
}

fn summarise_local(entry: &DatSourceEntry) -> InstalledCatalogueSummary {
    let path = entry.path.clone();
    let present = path.exists();

    let (availability, capabilities) = if !present {
        (
            CatalogueAvailability::Missing {
                reason: format!("{} is not present", path.display()),
            },
            CatalogueCapabilities::NONE,
        )
    } else if entry.kind == DatSourceKind::Folder {
        (
            CatalogueAvailability::AggregateFolder {
                note: "This registered folder can contain several catalogues. \
                       Pick an individual catalogue for a single-catalogue action."
                    .to_string(),
            },
            // A folder may still take part in the existing combined /
            // Verify per-source flows, which already accept folder input.
            CatalogueCapabilities {
                verify: entry.enabled,
                combined_evidence: entry.enabled,
                repair: false,
                single_catalogue_1g1r: false,
            },
        )
    } else if matches!(
        entry.health.state(),
        DatHealthState::Invalid | DatHealthState::Unreadable
    ) {
        (
            CatalogueAvailability::Corrupt {
                reason: entry.health.detail.clone().unwrap_or_else(|| {
                    "The last validation could not parse this catalogue.".to_string()
                }),
            },
            CatalogueCapabilities::NONE,
        )
    } else if matches!(entry.health.state(), DatHealthState::NotChecked)
        || entry.health.is_stale_for(&path, entry.kind)
    {
        (
            CatalogueAvailability::NeedsValidation {
                reason: "Not validated yet, or the file changed since it was last checked."
                    .to_string(),
            },
            CatalogueCapabilities {
                // Present but unproven: allow combined evidence (which
                // re-parses), block single-catalogue actions until
                // validated.
                verify: entry.enabled,
                combined_evidence: entry.enabled,
                repair: false,
                single_catalogue_1g1r: false,
            },
        )
    } else {
        (
            CatalogueAvailability::Ready,
            if entry.enabled {
                CatalogueCapabilities::GAME_SINGLE
            } else {
                // Disabled: visible for management, not for automatic /
                // combined participation until enabled.
                CatalogueCapabilities::NONE
            },
        )
    };

    let provenance = match entry.ownership() {
        DatSourceOwnership::UserLocal => match entry.origin.as_deref() {
            Some(origin) if origin.contains("No-Intro pack import") => {
                CatalogueProvenance::NoIntroPackProjection
            }
            _ => CatalogueProvenance::UserRegistered,
        },
        DatSourceOwnership::EmuWizManaged => {
            // A projected managed row is not expected in the local
            // registry today, but represent it honestly if present.
            CatalogueProvenance::UserRegistered
        }
        DatSourceOwnership::ImportedTosecReleasePack { pack_id, .. } => {
            CatalogueProvenance::TosecReleasePackProjection {
                pack_id: pack_id.clone(),
            }
        }
    };

    let platform = match entry.platform.as_deref() {
        Some(assigned) => EvidenceValue::Assigned(
            entry
                .platform_display()
                .unwrap_or_else(|| assigned.to_string()),
        ),
        None => {
            header_extras_platform(entry).map_or(EvidenceValue::Unknown, EvidenceValue::Confirmed)
        }
    };

    InstalledCatalogueSummary {
        reference: CatalogueRef::local(entry.id.clone()),
        store: CatalogueStore::LocalRegistry,
        display_name: entry.display_name.clone(),
        platform,
        platform_origin: entry.platform_provenance(),
        // Generic local rows have no persisted parsed ecosystem/variant.
        ecosystem: EvidenceValue::Unknown,
        variant: EvidenceValue::Unknown,
        revision: None,
        imported_or_retrieved_at: entry.added_unix_seconds,
        content_sha256: None,
        provenance,
        availability,
        enabled: entry.enabled,
        capabilities,
        technical_path: Some(path),
    }
}

/// The per-entry outcome of loading one typed managed source's local
/// state. Kept distinct from a bare `Option` so "never installed" and
/// "installed but its saved state is stale" are not conflated.
pub(crate) enum ManagedRowState {
    /// Configured, but this build has no local state for it yet.
    NotInstalled,
    /// A `state.json` exists but does not load / does not validate, or its
    /// current snapshot object cannot be resolved to a regular file.
    Stale { reason: String },
    /// Loaded and validated, with the current snapshot's resolved path.
    Installed {
        state: Box<ManagedDatState>,
        current_path: PathBuf,
    },
}

pub(crate) fn managed_descriptors(
    managed_sources: &ManagedDatSources,
    provider: ManagedDatProvider,
) -> Vec<Result<ManagedDatSourceDescriptor, CatalogueResolveError>> {
    let map = |result: crate::Result<ManagedDatSourceDescriptor>| result.map_err(stale_managed);
    match provider {
        ManagedDatProvider::MameSoftwareList => managed_sources
            .entries()
            .iter()
            .map(|c| map(c.descriptor()))
            .collect(),
        ManagedDatProvider::RedumpGames => managed_sources
            .redump_games_entries()
            .iter()
            .map(|c| map(c.descriptor()))
            .collect(),
        ManagedDatProvider::RedumpBios => managed_sources
            .redump_bios_entries()
            .iter()
            .map(|c| map(c.descriptor()))
            .collect(),
        ManagedDatProvider::Fbneo => managed_sources
            .fbneo_entry()
            .into_iter()
            .map(|c| map(c.descriptor()))
            .collect(),
    }
}

pub(crate) fn load_managed_row(
    managed_root: &Path,
    descriptor: &ManagedDatSourceDescriptor,
) -> ManagedRowState {
    let state = match load_managed_dat_state(managed_root, descriptor) {
        Ok(state) => state,
        Err(crate::ArchiveFsError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return ManagedRowState::NotInstalled;
        }
        Err(error) => {
            return ManagedRowState::Stale {
                reason: error.to_string(),
            };
        }
    };
    match resolve_current_managed_dat_source(managed_root, &state) {
        Ok(current) => ManagedRowState::Installed {
            current_path: current.path().to_path_buf(),
            state: Box::new(state),
        },
        Err(error) => ManagedRowState::Stale {
            reason: error.to_string(),
        },
    }
}

fn summarise_managed(
    store: CatalogueStore,
    source_id: ManagedDatSourceId,
    row: ManagedRowState,
    is_game_catalogue: bool,
) -> InstalledCatalogueSummary {
    let provider = source_id.provider;
    let state = match &row {
        ManagedRowState::Installed { state, .. } => Some(state.as_ref()),
        _ => None,
    };

    let display_name = state
        .map(|s| s.authoritative_name.clone())
        .unwrap_or_else(|| source_id.source_key.clone());

    let (availability, enabled) = match &row {
        ManagedRowState::Installed { .. } => (CatalogueAvailability::Ready, true),
        ManagedRowState::Stale { reason } => (
            CatalogueAvailability::StaleManagedState {
                reason: reason.clone(),
            },
            false,
        ),
        ManagedRowState::NotInstalled => (
            CatalogueAvailability::Missing {
                reason: "This managed source is configured but has never been installed."
                    .to_string(),
            },
            false,
        ),
    };

    let capabilities = if is_game_catalogue && availability.is_ready() {
        CatalogueCapabilities::GAME_SINGLE
    } else {
        // A BIOS catalogue, or an unavailable game catalogue: no workflow.
        CatalogueCapabilities::NONE
    };

    let ecosystem = state
        .map(|s| EvidenceValue::Confirmed(s.parsed_ecosystem))
        .unwrap_or(EvidenceValue::Unavailable);

    let platform = state
        .map(|s| {
            let named = (provider == ManagedDatProvider::MameSoftwareList)
                .then(|| super::managed_sources::mame_list_system(&s.authoritative_name))
                .flatten()
                .and_then(crate::platform::platform_by_id)
                .map(|platform| platform.display_name.to_string());
            EvidenceValue::Confirmed(named.unwrap_or_else(|| s.authoritative_name.clone()))
        })
        .unwrap_or(EvidenceValue::Unavailable);

    let variant = if is_game_catalogue {
        EvidenceValue::Unknown
    } else {
        EvidenceValue::Confirmed(CatalogueVariant::Bios)
    };

    InstalledCatalogueSummary {
        reference: CatalogueRef::ManagedCurrent {
            source_id,
            snapshot_sha256: state.map(|s| s.sha256.clone()).unwrap_or_default(),
        },
        store,
        display_name,
        platform_origin: crate::dat::sources::PlatformProvenance::NotSet,
        platform,
        ecosystem,
        variant,
        revision: state.and_then(|s| s.upstream_revision.clone()),
        imported_or_retrieved_at: state.and_then(|s| s.retrieved_at_unix_seconds),
        content_sha256: state.map(|s| s.sha256.clone()),
        provenance: CatalogueProvenance::EmuWizManaged { provider },
        availability,
        enabled,
        capabilities,
        technical_path: match &row {
            ManagedRowState::Installed { current_path, .. } => Some(current_path.clone()),
            _ => None,
        },
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// A [`CatalogueRef`] bound to real, revalidated bytes.
///
/// `parsed` is exactly what `build_playing_library_plan` and the audit
/// engines need. `backing_path` / `kind` are the legacy data the existing
/// request types still carry.
#[derive(Debug, Clone)]
pub struct ResolvedCatalogue {
    pub reference: CatalogueRef,
    pub source_id: String,
    pub display_name: String,
    pub backing_path: PathBuf,
    pub kind: DatSourceKind,
    pub parsed: ParsedDat,
    pub ecosystem: DatEcosystem,
    pub provenance: CatalogueProvenance,
    /// The canonical platform the caller assigned, if any (never inferred
    /// here from the DAT header alone). A DAT-derived platform identity is
    /// available via [`ResolvedCatalogue::dat_platform_identity`].
    pub assigned_platform: Option<String>,
    /// Who set `assigned_platform`. Only the person's own choice vouches
    /// for extras or for one system of several the header names; a system
    /// applied from recognition, or one with no record of who set it, never
    /// does.
    pub platform_origin: crate::dat::sources::PlatformProvenance,
    /// The digest EmuWiz recorded when it downloaded this very list from
    /// libretro's TOSEC folder; `None` for every other list, whatever it
    /// calls itself.
    pub tosec_download: Option<String>,
}

impl ResolvedCatalogue {
    /// The platform the person chose themselves, if any. A platform applied
    /// from a recognised header, or saved with no record of who set it, is
    /// not a choice.
    pub fn chosen_platform(&self) -> Option<&str> {
        match self.platform_origin {
            crate::dat::sources::PlatformProvenance::ChosenByPerson => {
                self.assigned_platform.as_deref()
            }
            _ => None,
        }
    }

    /// The DAT-derived platform identity (`Resolved` / `Ambiguous` /
    /// `Unknown`) - fail-closed, never guessed.
    pub fn dat_platform_identity(&self) -> crate::dat::identity::DatPlatformIdentity {
        identify_dat_source(&self.parsed)
    }

    /// Borrow the parsed catalogue as the Build Playing Library planner
    /// input. The planner already works purely on `&ParsedDat`, so this is
    /// the whole 1G1R seam: a resolved [`CatalogueRef`] in, the exact same
    /// `PlayingLibraryRequest` the path-based caller built out. No election,
    /// region-preference, or explanation behaviour changes.
    pub fn playing_library_request<'a>(
        &'a self,
        matches: Vec<crate::playing_library::DatArchiveMatch>,
        destination_root: PathBuf,
        policy: crate::playing_library::PlayingLibraryPolicy,
    ) -> crate::playing_library::PlayingLibraryRequest<'a> {
        crate::playing_library::PlayingLibraryRequest {
            dat: &self.parsed,
            matches,
            destination_root,
            policy,
        }
    }

    /// Adapt into the existing single-source Verify audit request. Verdict /
    /// disagreement / policy semantics are unchanged; only selection is
    /// unified.
    pub fn to_dat_audit_request(
        &self,
        scan_root: PathBuf,
        limits: DatLimits,
        policy: Option<crate::dat::policy::EffectiveDatPolicy>,
    ) -> DatAuditRequest {
        DatAuditRequest {
            source_id: self.source_id.clone(),
            source_display_name: self.display_name.clone(),
            dat_path: self.backing_path.clone(),
            dat_kind: self.kind,
            scan_root,
            limits,
            policy,
            platform: self.assigned_platform.clone(),
        }
    }

    /// Adapt into one participant of the existing combined multi-evidence
    /// audit. Its agreement / disagreement semantics are unchanged.
    pub fn to_combined_dat_audit_source(&self) -> CombinedDatAuditSource {
        CombinedDatAuditSource {
            source_id: self.source_id.clone(),
            source_display_name: self.display_name.clone(),
            dat_path: self.backing_path.clone(),
            dat_kind: self.kind,
            platform: self.assigned_platform.clone(),
        }
    }

    /// Adapt into the existing Repair whole-library scan request. The
    /// repair engine, rename plan, plan provenance, and apply re-proof are
    /// all unchanged; this only replaces how the catalogue was chosen.
    pub fn to_library_scan_request(
        &self,
        scan_root: PathBuf,
        limits: DatLimits,
        profile: crate::repair::library::RepairProfile,
        audit_cache: crate::dat::sources::audit_cache::AuditCacheConfig,
    ) -> crate::repair::library::LibraryScanRequest {
        crate::repair::library::LibraryScanRequest {
            source_id: self.source_id.clone(),
            source_display_name: self.display_name.clone(),
            dat_path: self.backing_path.clone(),
            dat_kind: self.kind,
            scan_root,
            limits,
            profile,
            audit_cache,
        }
    }
}

/// Why a catalogue reference could not be bound to usable bytes.
/// **Every arm fails closed** - the resolver never falls back to
/// "whatever file is at this path" or to a retained previous snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueResolveError {
    /// The reference names a local source ID or managed source this build
    /// does not have configured.
    UnknownReference { detail: String },
    /// The backing file is not present.
    MissingBackingFile { path: PathBuf },
    /// A content-addressed managed snapshot's backing bytes no longer hash
    /// to the selected snapshot digest.
    SnapshotHashMismatch {
        reference: CatalogueRef,
        expected: String,
        actual: String,
    },
    /// The catalogue could not be parsed within limits.
    CorruptCatalogue { detail: String },
    /// A managed source whose typed state does not resolve (missing object,
    /// inconsistent descriptor, symlinked path, ...).
    StaleManagedState { detail: String },
    /// The chosen variant is unusable for the requested action (e.g. a
    /// BIOS catalogue for a game flow, or a headered/headerless mismatch).
    /// `Unknown` variant is never treated as either.
    UnsupportedVariant { detail: String },
    /// A local *folder* source cannot be a single catalogue in v1.
    AggregateFolderNotSingleCatalogue { source_id: String },
    /// The source exists but is disabled; enable it first.
    Disabled { source_id: String },
    /// The DAT parsed, but its platform identity is ambiguous and this
    /// flow is platform-scoped.
    PlatformAmbiguity { candidates: Vec<String> },
    /// A `for_platform` request found several equally valid installed
    /// catalogues and requires an explicit choice.
    MultipleCandidates {
        platform: String,
        candidates: Vec<InstalledCatalogueSummary>,
    },
    /// A `for_platform` request found no usable installed catalogue for the
    /// platform.
    NoCatalogueForPlatform { platform: String },
}

impl std::fmt::Display for CatalogueResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownReference { detail } => write!(f, "unknown catalogue reference: {detail}"),
            Self::MissingBackingFile { path } => {
                write!(f, "the catalogue's file is not present: {}", path.display())
            }
            Self::SnapshotHashMismatch {
                expected, actual, ..
            } => write!(
                f,
                "the managed snapshot's bytes changed (expected {expected}, found {actual})"
            ),
            Self::CorruptCatalogue { detail } => {
                write!(f, "the catalogue could not be read: {detail}")
            }
            Self::StaleManagedState { detail } => {
                write!(f, "the managed catalogue's saved state is stale: {detail}")
            }
            Self::UnsupportedVariant { detail } => {
                write!(f, "unsupported catalogue variant: {detail}")
            }
            Self::AggregateFolderNotSingleCatalogue { source_id } => write!(
                f,
                "'{source_id}' is a folder of catalogues; choose one catalogue inside it"
            ),
            Self::Disabled { source_id } => write!(f, "'{source_id}' is disabled; enable it first"),
            Self::PlatformAmbiguity { candidates } => write!(
                f,
                "the catalogue's platform is ambiguous ({} candidates)",
                candidates.len()
            ),
            Self::MultipleCandidates {
                platform,
                candidates,
            } => write!(
                f,
                "{} installed catalogues describe {platform}; choose one",
                candidates.len()
            ),
            Self::NoCatalogueForPlatform { platform } => {
                write!(f, "no installed catalogue describes {platform}")
            }
        }
    }
}

impl std::error::Error for CatalogueResolveError {}

/// The largest DAT file this resolver will hash / read, taken from the
/// caller's parser limits so hashing and parsing share one ceiling.
pub(crate) fn bounded_sha256(path: &Path, max_bytes: u64) -> Result<String, CatalogueResolveError> {
    let file = crate::dat::parsers::open_regular_dat_file(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CatalogueResolveError::MissingBackingFile {
                path: path.to_path_buf(),
            }
        } else {
            CatalogueResolveError::CorruptCatalogue {
                detail: format!("{}: {error}", path.display()),
            }
        }
    })?;
    // The same file, unchanged since it was last hashed, has the same digest:
    // every check of every game used to read every installed catalogue again
    // (about 11 s on a full set). The key is the identity and change times of
    // the file just opened, so a replaced or edited file is always read again.
    let key = file.metadata().ok().map(|m| {
        use std::os::unix::fs::MetadataExt;
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
            max_bytes,
        )
    });
    if let Some(key) = key {
        let cache = HASH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(path) {
            Some((cached, digest)) if *cached == key => return Ok(digest.clone()),
            other => note_list_read(path, key, other.map(|(cached, _)| *cached)),
        }
    }
    #[cfg(test)]
    READS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(path.to_path_buf())
        .and_modify(|n| *n += 1)
        .or_insert(1);
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let read =
            reader
                .read(&mut buffer)
                .map_err(|error| CatalogueResolveError::CorruptCatalogue {
                    detail: format!("{}: {error}", path.display()),
                })?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > max_bytes {
            return Err(CatalogueResolveError::CorruptCatalogue {
                detail: format!(
                    "{} exceeds the {max_bytes}-byte catalogue limit",
                    path.display()
                ),
            });
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    if let Some(key) = key {
        let mut cache = HASH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= HASHES_KEPT {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (key, hex.clone()));
        DIGESTS_UNSAVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(hex)
}

type HashKey = (u64, u64, u64, i64, i64, i64, i64, u64);

/// Lists that had to be read to be hashed since the last [`take_list_reads`]:
/// how many, how many bytes, why, and the first few file names. A list is only
/// read when its saved digest is missing or no longer fits the file, and the
/// log says which, so a slow start can be told from a slow disk.
#[derive(Default)]
pub(crate) struct ListReads {
    pub count: u64,
    pub bytes: u64,
    /// Counts by reason: not saved, device, inode, size, modified, changed, limit.
    pub why: [u64; 7],
    pub first: Vec<String>,
}

static LIST_READS: std::sync::LazyLock<std::sync::Mutex<ListReads>> =
    std::sync::LazyLock::new(Default::default);

/// Why a list had to be read: an index into [`ListReads::why`].
fn why_read(now: HashKey, saved: Option<HashKey>) -> usize {
    match saved {
        None => 0,
        Some(then) if then.0 != now.0 => 1,
        Some(then) if then.1 != now.1 => 2,
        Some(then) if then.2 != now.2 => 3,
        Some(then) if (then.3, then.4) != (now.3, now.4) => 4,
        Some(then) if (then.5, then.6) != (now.5, now.6) => 5,
        Some(_) => 6,
    }
}

fn note_list_read(path: &Path, now: HashKey, saved: Option<HashKey>) {
    let why = why_read(now, saved);
    let mut reads = LIST_READS.lock().unwrap_or_else(|e| e.into_inner());
    reads.count += 1;
    reads.bytes += now.2;
    reads.why[why] += 1;
    if reads.first.len() < 3 {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        reads.first.push(name.unwrap_or_default());
    }
}

/// What was read to be hashed since the last call, as one plain log line;
/// `None` when every list's digest was already known.
pub(crate) fn take_list_reads() -> Option<String> {
    let reads = std::mem::take(&mut *LIST_READS.lock().unwrap_or_else(|e| e.into_inner()));
    (reads.count > 0).then(|| {
        let [unsaved, device, inode, size, modified, changed, limit] = reads.why;
        format!(
            "{} lists read to be hashed ({} MB): not saved {unsaved}, other device {device}, \
             other inode {inode}, other size {size}, other modified time {modified}, other \
             change time {changed}, other size limit {limit}; first: {}",
            reads.count,
            reads.bytes >> 20,
            reads.first.join(", ")
        )
    })
}

/// Far more than any installed set (one published pack alone holds over 3,000):
/// a set that did not fit would be hashed again for every list of it. A few
/// hundred bytes each.
const HASHES_KEPT: usize = 65_536;

/// Digests of catalogue files already hashed, by path; see [`bounded_sha256`].
/// Digests saved by an earlier run are the starting point, so a restart does
/// not read every installed list again: a list whose identity, size or change
/// times differ from what was saved is read and hashed again on its own.
static HASH_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, (HashKey, String)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(saved_digests()));

/// How many times each list was actually read to be hashed (tests only).
#[cfg(test)]
static READS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>> =
    std::sync::LazyLock::new(Default::default);

/// Digests added since the last save.
static DIGESTS_UNSAVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedDigest {
    path: String,
    key: HashKey,
    sha256: String,
}

/// Where the digests are kept between runs (none in unit tests, which must
/// never touch a real profile).
fn digest_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::app_dirs::data_path("catalogue-digests.json").ok()
}

fn saved_digests() -> std::collections::HashMap<PathBuf, (HashKey, String)> {
    digest_file()
        .map(|file| load_digests_from(&file))
        .unwrap_or_default()
}

/// The digests in `file`; a missing, unreadable or older-format file gives
/// none (every list is then read and hashed, as without the file).
fn load_digests_from(file: &Path) -> std::collections::HashMap<PathBuf, (HashKey, String)> {
    let Ok(text) = std::fs::read(file) else {
        return Default::default();
    };
    let Ok(saved) = serde_json::from_slice::<Vec<SavedDigest>>(&text) else {
        return Default::default();
    };
    saved
        .into_iter()
        .filter(|entry| {
            entry.sha256.len() == 64 && entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map(|entry| (PathBuf::from(entry.path), (entry.key, entry.sha256)))
        .take(HASHES_KEPT)
        .collect()
}

/// Saves the digests worked out since the last save, for the next run. A save
/// that cannot be made loses nothing but that speed-up.
pub(crate) fn save_digests() {
    use std::sync::atomic::Ordering;
    let Some(file) = digest_file() else {
        return;
    };
    if DIGESTS_UNSAVED.swap(0, Ordering::Relaxed) == 0 {
        return;
    }
    save_digests_to(&file);
}

fn save_digests_to(file: &Path) {
    let saved: Vec<SavedDigest> = HASH_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|(path, (key, sha256))| {
            Some(SavedDigest {
                path: path.to_str()?.to_string(),
                key: *key,
                sha256: sha256.clone(),
            })
        })
        .collect();
    let Ok(bytes) = serde_json::to_vec(&saved) else {
        return;
    };
    let temporary = file.with_extension("json.tmp");
    let written = {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut out| out.write_all(&bytes))
    };
    if written.is_ok() {
        let _ = std::fs::rename(&temporary, file);
    } else {
        let _ = std::fs::remove_file(&temporary);
    }
}

/// Resolve one explicit [`CatalogueRef`] to revalidated, parsed bytes.
///
/// Fail-closed on: missing backing file, changed managed-snapshot bytes,
/// hash mismatch, corrupt catalogue, unknown/unregistered reference, stale
/// managed state, an aggregate folder, or a disabled source. No silent
/// fallback of any kind.
pub fn resolve_catalogue(
    reference: &CatalogueRef,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<ResolvedCatalogue, CatalogueResolveError> {
    match reference {
        CatalogueRef::Local { source_id, member } => {
            if member.is_some() {
                return Err(CatalogueResolveError::AggregateFolderNotSingleCatalogue {
                    source_id: source_id.clone(),
                });
            }
            let entry = inputs
                .local_registry
                .entries()
                .iter()
                .find(|entry| &entry.id == source_id)
                .ok_or_else(|| CatalogueResolveError::UnknownReference {
                    detail: format!("no local DAT source with ID '{source_id}'"),
                })?;
            if !entry.enabled {
                return Err(CatalogueResolveError::Disabled {
                    source_id: source_id.clone(),
                });
            }
            if entry.kind == DatSourceKind::Folder {
                return Err(CatalogueResolveError::AggregateFolderNotSingleCatalogue {
                    source_id: source_id.clone(),
                });
            }
            if !entry.path.exists() {
                return Err(CatalogueResolveError::MissingBackingFile {
                    path: entry.path.clone(),
                });
            }
            let outcome = parse_dat_file(&entry.path, inputs.limits).map_err(|error| {
                CatalogueResolveError::CorruptCatalogue {
                    detail: error.to_string(),
                }
            })?;
            Ok(ResolvedCatalogue {
                reference: reference.clone(),
                source_id: entry.id.clone(),
                display_name: entry.display_name.clone(),
                backing_path: entry.path.clone(),
                kind: DatSourceKind::File,
                ecosystem: outcome.dat.source.ecosystem,
                parsed: outcome.dat,
                provenance: local_provenance(entry),
                assigned_platform: entry.platform.clone(),
                platform_origin: entry.platform_provenance(),
                tosec_download: crate::dat::libretro_source::tosec_download(
                    &entry.path,
                    &inputs.managed_root.join("custom"),
                ),
            })
        }
        CatalogueRef::ManagedCurrent {
            source_id,
            snapshot_sha256,
        } => {
            let (state, resolved_path, display_name) =
                load_managed_current(source_id, inputs.managed_sources, inputs.managed_root)?;

            // The audit's identified gap: bind the choice to the exact
            // snapshot bytes, not just the state's shape.
            if state.sha256 != *snapshot_sha256 {
                return Err(CatalogueResolveError::SnapshotHashMismatch {
                    reference: reference.clone(),
                    expected: snapshot_sha256.clone(),
                    actual: state.sha256.clone(),
                });
            }
            let actual = bounded_sha256(&resolved_path, inputs.limits.max_file_size)?;
            if actual != *snapshot_sha256 {
                return Err(CatalogueResolveError::SnapshotHashMismatch {
                    reference: reference.clone(),
                    expected: snapshot_sha256.clone(),
                    actual,
                });
            }

            if source_id.provider == ManagedDatProvider::RedumpBios {
                return Err(CatalogueResolveError::UnsupportedVariant {
                    detail: "a Redump BIOS catalogue is not a game catalogue".to_string(),
                });
            }

            let outcome = parse_dat_file(&resolved_path, inputs.limits).map_err(|error| {
                CatalogueResolveError::CorruptCatalogue {
                    detail: error.to_string(),
                }
            })?;
            Ok(ResolvedCatalogue {
                reference: reference.clone(),
                source_id: managed_dat_audit_source_id(source_id),
                display_name,
                backing_path: resolved_path,
                kind: DatSourceKind::File,
                ecosystem: outcome.dat.source.ecosystem,
                parsed: outcome.dat,
                provenance: CatalogueProvenance::EmuWizManaged {
                    provider: source_id.provider,
                },
                assigned_platform: None,
                platform_origin: crate::dat::sources::PlatformProvenance::NotSet,
                tosec_download: None,
            })
        }
    }
}

fn local_provenance(entry: &DatSourceEntry) -> CatalogueProvenance {
    match entry.ownership() {
        DatSourceOwnership::ImportedTosecReleasePack { pack_id, .. } => {
            CatalogueProvenance::TosecReleasePackProjection {
                pack_id: pack_id.clone(),
            }
        }
        DatSourceOwnership::UserLocal => match entry.origin.as_deref() {
            Some(origin) if origin.contains("No-Intro pack import") => {
                CatalogueProvenance::NoIntroPackProjection
            }
            _ => CatalogueProvenance::UserRegistered,
        },
        DatSourceOwnership::EmuWizManaged => CatalogueProvenance::UserRegistered,
    }
}

/// Loads a typed managed source's *current* snapshot and its resolved
/// regular-file path. Errors with [`CatalogueResolveError`] rather than the
/// crate's generic error so the resolver stays fail-closed and typed.
fn load_managed_current(
    source_id: &ManagedDatSourceId,
    managed_sources: &ManagedDatSources,
    managed_root: &Path,
) -> Result<(ManagedDatState, PathBuf, String), CatalogueResolveError> {
    let descriptor = managed_descriptors(managed_sources, source_id.provider)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|descriptor| descriptor.source_id() == source_id)
        .ok_or_else(|| CatalogueResolveError::UnknownReference {
            detail: format!(
                "no configured managed source '{}:{}'",
                managed_provider_token(source_id.provider),
                source_id.source_key
            ),
        })?;

    // Recheck policy at resolution too: an already-open selection must not
    // bypass a source disabled since its inventory was displayed.
    if descriptor.update_policy() == crate::dat::updates::ManagedDatUpdatePolicy::Disabled {
        return Err(CatalogueResolveError::Disabled {
            source_id: managed_dat_audit_source_id(source_id),
        });
    }

    match load_managed_row(managed_root, &descriptor) {
        ManagedRowState::Installed {
            state,
            current_path,
        } => {
            let display_name = state.authoritative_name.clone();
            Ok((*state, current_path, display_name))
        }
        ManagedRowState::NotInstalled => Err(CatalogueResolveError::StaleManagedState {
            detail: "this managed source is configured but has never been installed".to_string(),
        }),
        ManagedRowState::Stale { reason } => {
            Err(CatalogueResolveError::StaleManagedState { detail: reason })
        }
    }
}

fn stale_managed(error: crate::ArchiveFsError) -> CatalogueResolveError {
    CatalogueResolveError::StaleManagedState {
        detail: error.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Platform-scoped resolution with explicit-choice-required ambiguity
// ---------------------------------------------------------------------------

/// Resolve *the* installed game catalogue for one canonical platform, or
/// return a typed ambiguous result. **Never** ranks candidates by local
/// priority, filename, newest-looking version, or provider name.
///
/// * 0 usable catalogues -> [`CatalogueResolveError::NoCatalogueForPlatform`];
/// * exactly 1 -> resolved deterministically;
/// * more than 1 -> [`CatalogueResolveError::MultipleCandidates`] carrying
///   every candidate summary for the caller to choose from.
pub fn resolve_catalogue_for_platform(
    platform_display: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<ResolvedCatalogue, CatalogueResolveError> {
    let candidates = usable_lists_of(platform_display, inputs);

    match candidates.as_slice() {
        [] => Err(CatalogueResolveError::NoCatalogueForPlatform {
            platform: platform_display.to_string(),
        }),
        [only] => {
            let resolved = resolve_catalogue(&only.reference, inputs)?;
            // The single row named this platform, but the DAT's own strong
            // evidence must not itself be internally ambiguous for a
            // platform-scoped flow.
            if let crate::dat::identity::DatPlatformIdentity::Ambiguous { candidates } =
                resolved.dat_platform_identity()
            {
                return Err(CatalogueResolveError::PlatformAmbiguity {
                    candidates: candidates
                        .into_iter()
                        .map(|evidence| evidence.platform)
                        .collect(),
                });
            }
            Ok(resolved)
        }
        many => Err(CatalogueResolveError::MultipleCandidates {
            platform: platform_display.to_string(),
            candidates: many.to_vec(),
        }),
    }
}

/// The single lists in use that are for this system.
fn usable_lists_of(
    platform_display: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Vec<InstalledCatalogueSummary> {
    list_installed_catalogues(inputs)
        .into_iter()
        .filter(|row| row.capabilities.single_catalogue_1g1r)
        .filter(|row| is_for(row, platform_display))
        .collect()
}

/// Enabled catalogues set to a system that no platform-scoped check uses
/// yet because they were never validated, or changed since they were
/// (`NeedsValidation`): `(system, catalogue name)`, sorted. A check that
/// finds other usable catalogues for the system runs without these, so the
/// caller must tell the person they exist instead of leaving them out
/// silently. Reads configuration and catalogue metadata only.
pub fn catalogues_needing_validation(
    inputs: CatalogueInventoryInputs<'_>,
) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = list_installed_catalogues(inputs)
        .into_iter()
        .filter(|row| row.enabled)
        .filter(|row| {
            matches!(
                row.availability,
                CatalogueAvailability::NeedsValidation { .. }
            )
        })
        .filter_map(|row| match row.platform {
            EvidenceValue::Assigned(p) | EvidenceValue::Confirmed(p) => {
                let system = crate::canonical_platform_for_alias(&p)
                    .map(str::to_string)
                    .unwrap_or(p);
                Some((system, row.display_name))
            }
            _ => None,
        })
        .collect();
    rows.sort();
    rows
}

/// Whether two platform names mean one system. A name may be a canonical id,
/// an alias or a registry display name: a summary carries the display name,
/// which is not always an alias (`PC Engine / TurboGrafx-16`). Equivalent ids
/// agree, by the same rule the verification itself uses.
pub(crate) fn platform_matches(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (canonical_platform_id(a), canonical_platform_id(b)) {
        (Some(ca), Some(cb)) => super::catalogue_recognition::same_platform(ca, cb),
        _ => false,
    }
}

pub(super) fn canonical_platform_id(name: &str) -> Option<&'static str> {
    crate::canonical_platform_for_alias(name).or_else(|| {
        crate::platform::PLATFORMS
            .iter()
            .find(|platform| platform.display_name.eq_ignore_ascii_case(name))
            .map(|platform| platform.id)
    })
}

#[cfg(test)]
mod hash_cache_tests {
    use super::*;

    #[test]
    fn a_catalogue_is_hashed_again_when_it_changes_even_by_one_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.dat");
        std::fs::write(&path, b"<datafile>one</datafile>").unwrap();
        let first = bounded_sha256(&path, 1 << 20).unwrap();
        assert_eq!(first, bounded_sha256(&path, 1 << 20).unwrap());
        // Same length, different content.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, b"<datafile>two</datafile>").unwrap();
        let second = bounded_sha256(&path, 1 << 20).unwrap();
        assert_ne!(first, second);
        // The limit is part of the question.
        assert!(bounded_sha256(&path, 4).is_err());
    }

    fn reads(path: &Path) -> usize {
        READS.lock().unwrap().get(path).copied().unwrap_or_default()
    }

    /// A run that starts from the digests an earlier run saved does not read
    /// an unchanged list again; a list changed in content with the same size
    /// is read again, on its own.
    #[test]
    fn saved_digests_spare_unchanged_lists_after_a_restart_and_only_those() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, changed) = (dir.path().join("kept.dat"), dir.path().join("changed.dat"));
        std::fs::write(&kept, b"<datafile>one</datafile>").unwrap();
        std::fs::write(&changed, b"<datafile>two</datafile>").unwrap();
        let first_kept = bounded_sha256(&kept, 1 << 20).unwrap();
        let first_changed = bounded_sha256(&changed, 1 << 20).unwrap();
        assert_eq!((reads(&kept), reads(&changed)), (1, 1));

        // Saved, then the process "restarts": nothing in memory but the file.
        let file = dir.path().join("digests.json");
        save_digests_to(&file);
        {
            let mut cache = HASH_CACHE.lock().unwrap();
            cache.remove(&kept);
            cache.remove(&changed);
            cache.extend(
                load_digests_from(&file)
                    .into_iter()
                    .filter(|(path, _)| path == &kept || path == &changed),
            );
        }
        assert_eq!(bounded_sha256(&kept, 1 << 20).unwrap(), first_kept);
        assert_eq!(bounded_sha256(&changed, 1 << 20).unwrap(), first_changed);
        assert_eq!(
            (reads(&kept), reads(&changed)),
            (1, 1),
            "an unchanged list was read again after the restart"
        );

        // One list changes in content, not in size: only it is read again.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&changed, b"<datafile>six</datafile>").unwrap();
        assert_ne!(bounded_sha256(&changed, 1 << 20).unwrap(), first_changed);
        assert_eq!(bounded_sha256(&kept, 1 << 20).unwrap(), first_kept);
        assert_eq!((reads(&kept), reads(&changed)), (1, 2));
    }

    #[test]
    fn a_missing_or_corrupt_digest_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_digests_from(&dir.path().join("none.json")).is_empty());
        for bytes in [&b"not json"[..], b"[{\"path\": 1}]", b"", b"{}"] {
            let file = dir.path().join("bad.json");
            std::fs::write(&file, bytes).unwrap();
            assert!(load_digests_from(&file).is_empty());
        }
        // An entry whose digest is not a digest is dropped.
        let file = dir.path().join("odd.json");
        std::fs::write(
            &file,
            br#"[{"path":"/a.dat","key":[1,2,3,4,5,6,7,8],"sha256":"zz"}]"#,
        )
        .unwrap();
        assert!(load_digests_from(&file).is_empty());
    }
}

#[cfg(test)]
mod why_a_list_was_read_tests {
    use super::*;

    #[test]
    fn the_reason_is_the_first_part_of_the_key_that_differs() {
        let key: HashKey = (1, 2, 3, 4, 5, 6, 7, 8);
        assert_eq!(why_read(key, None), 0);
        assert_eq!(why_read(key, Some((9, 2, 3, 4, 5, 6, 7, 8))), 1);
        assert_eq!(why_read(key, Some((1, 9, 3, 4, 5, 6, 7, 8))), 2);
        assert_eq!(why_read(key, Some((1, 2, 9, 4, 5, 6, 7, 8))), 3);
        assert_eq!(why_read(key, Some((1, 2, 3, 9, 5, 6, 7, 8))), 4);
        assert_eq!(why_read(key, Some((1, 2, 3, 4, 5, 9, 7, 8))), 5);
        assert_eq!(why_read(key, Some((1, 2, 3, 4, 5, 6, 7, 9))), 6);
    }
}

//! The RomM game for a library file whose path RomM does not know, found by
//! the content EmuWiz has verified.
//!
//! Path linkage is tried first by every caller. This is the fallback for a
//! game RomM stores somewhere else (another folder, another name, another
//! machine): the game's current verified DAT match supplies the hashes of the
//! ROM itself ([`crate::game_identity_view::GameIdentityView::lookup_hashes`]),
//! and [`super::hash_match`] finds the RomM records holding that content.
//!
//! Only a game with a verified DAT match is looked up. When several RomM
//! games hold the same content, one is used only if they agree on the game
//! and are filed under the game's own platform
//! ([`RommHashMatch::preferred`]); otherwise none is. A record filed under
//! another platform is never used. A match is
//! display enrichment only: it never verifies a game, never changes a
//! platform and is never passed to a write as proof.
//!
//! Read-only throughout: the library database is opened read-only, nothing
//! is written to RomM or EmuWiz, and nothing here contacts RomM.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::dat::catalogue_selection::CatalogueRef;
use crate::dat::configured_catalogues::{
    ConfiguredCatalogue, configured_catalogue_inputs_among, load_configured_catalogues_among,
};
use crate::dat::library_identity_summary::DatVerificationState;
use crate::dat::managed_sources::default_managed_dat_sources_config_path;
use crate::dat::updates::{managed_dat_root, managed_dat_state_path};
use crate::database::{ArchivePathLookup, Database};
use crate::game_identity_view::GameIdentityView;
use crate::identity_source::model::ExternalIdentityRecord;

use super::hash_match::{
    RommHashKeys, RommHashMatch, RommLookupHashes, RommPreferredRecord, RommShownRecord,
};

/// What the fallback found for one library file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RommContentLookup<'a> {
    /// The library database has no game at this path.
    NotInLibrary,
    /// The game has no current verified DAT match to look up by.
    NotVerified,
    /// The game was looked up by its verified content.
    Searched {
        found: RommHashMatch<'a>,
        /// The game's verified DAT names, for
        /// [`RommHashMatch::preferred`].
        verified_titles: Vec<String>,
    },
}

impl<'a> RommContentLookup<'a> {
    /// What a display may use, duplicates taken into account
    /// ([`RommHashMatch::preferred`]).
    pub fn preferred(&self) -> RommPreferredRecord<'a> {
        match self {
            Self::Searched {
                found,
                verified_titles,
            } => found.preferred(verified_titles),
            Self::NotInLibrary | Self::NotVerified => RommPreferredRecord::None,
        }
    }

    /// The record to show, with how it was chosen.
    pub fn record_to_show(&self) -> Option<RommShownRecord<'a>> {
        match self.preferred() {
            RommPreferredRecord::Use(shown) => Some(shown),
            _ => None,
        }
    }
}

/// Finds RomM records by verified content for library files, holding what it
/// needs between lookups: the records, their hash keys, the read-only
/// library database and the DAT catalogues loaded so far.
pub struct RommVerifiedContent {
    records: Vec<ExternalIdentityRecord>,
    keys: RommHashKeys,
    database: Database,
    paths: ArchivePathLookup,
    dat_sources_config: Option<PathBuf>,
    catalogues: HashMap<String, ConfiguredCatalogue>,
    catalogues_read: HashSet<String>,
    /// Files of wanted sources that did not load (missing or unreadable),
    /// watched so a restored source is read again.
    unloaded_inputs: Vec<PathBuf>,
    /// The database's `data_version` when `paths` and the catalogues were
    /// read.
    data_version: i64,
    /// The DAT sources configuration and every catalogue file read so far,
    /// as they were when read. Catalogues live outside the database, so a
    /// catalogue disabled, replaced or added changes this, not
    /// `data_version`.
    catalogue_stamp: Vec<FileStamp>,
    /// Where EmuWiz-managed catalogues are configured and kept, read with
    /// the local configuration; `None` without a local configuration (the
    /// catalogues are then supplied by the caller).
    managed: Option<ManagedCatalogueInputs>,
    /// Counts the times the library changed under this matcher.
    revision: u64,
}

impl RommVerifiedContent {
    /// Opens the library database read-only and indexes `records` by hash.
    /// Records without any hash can never match and are not kept.
    pub fn open(
        database_path: &Path,
        dat_sources_config: Option<PathBuf>,
        records: impl IntoIterator<Item = ExternalIdentityRecord>,
    ) -> crate::Result<Self> {
        let database = Database::open_read_only(database_path)?;
        Self::with_database(database, dat_sources_config, records)
    }

    /// As [`Self::open`], for a database the caller already opened.
    pub fn with_database(
        database: Database,
        dat_sources_config: Option<PathBuf>,
        records: impl IntoIterator<Item = ExternalIdentityRecord>,
    ) -> crate::Result<Self> {
        let records: Vec<ExternalIdentityRecord> = records
            .into_iter()
            .filter(|record| !record.hashes.is_empty())
            .collect();
        let keys = RommHashKeys::of(&records);
        let paths = database.archive_path_lookup()?;
        let data_version = database.data_version()?;
        Ok(Self {
            records,
            keys,
            database,
            paths,
            dat_sources_config,
            catalogues: HashMap::new(),
            catalogues_read: HashSet::new(),
            unloaded_inputs: Vec::new(),
            data_version,
            catalogue_stamp: Vec::new(),
            managed: None,
            revision: 0,
        })
        .map(|mut content| {
            if content.dat_sources_config.is_some() {
                content.managed = ManagedCatalogueInputs::default_locations();
            }
            content.catalogue_stamp = content.catalogue_stamp_now();
            content
        })
    }

    /// Notices a library or catalogue change since the last call (a game
    /// verified, rescanned, added or removed; a catalogue enabled, disabled
    /// or replaced) and rereads what was read from it. The number returned
    /// changes exactly when that happened, so a holder of earlier answers
    /// knows to forget them.
    pub fn revision(&mut self) -> crate::Result<u64> {
        let now = self.database.data_version()?;
        let catalogue_stamp = self.catalogue_stamp_now();
        if now != self.data_version || catalogue_stamp != self.catalogue_stamp {
            self.paths = self.database.archive_path_lookup()?;
            self.catalogues.clear();
            self.catalogues_read.clear();
            self.unloaded_inputs.clear();
            self.data_version = now;
            self.catalogue_stamp = self.catalogue_stamp_now();
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(self.revision)
    }

    /// Every file the catalogues were read from, as it is now: the local
    /// and managed configurations, each catalogue file, and each managed
    /// catalogue's state (which names its current snapshot, so an update
    /// changes it even while the old snapshot file stays).
    fn catalogue_stamp_now(&self) -> Vec<FileStamp> {
        let mut paths: Vec<PathBuf> = self.dat_sources_config.iter().cloned().collect();
        if let Some(managed) = &self.managed {
            paths.push(managed.config.clone());
        }
        paths.extend(self.unloaded_inputs.iter().cloned());
        for catalogue in self.catalogues.values() {
            paths.push(catalogue.path.clone());
            if let (Some(managed), CatalogueRef::ManagedCurrent { source_id, .. }) =
                (&self.managed, &catalogue.reference)
                && let Ok(state) = managed_dat_state_path(&managed.root, source_id)
            {
                paths.push(state);
            }
        }
        paths.sort_unstable();
        paths.dedup();
        paths.iter().map(|path| FileStamp::of(path)).collect()
    }

    /// Looks one library file up by its verified content.
    ///
    /// Reads the file's metadata (the shared freshness rule), never its
    /// contents, and only for a game with a verified DAT match.
    pub fn find(&mut self, local_path: &Path) -> crate::Result<RommContentLookup<'_>> {
        self.revision()?;
        let Some(archive_id) = self.paths.find(local_path)? else {
            return Ok(RommContentLookup::NotInLibrary);
        };
        let Some(archive) = self.database.load_archive(archive_id)? else {
            return Ok(RommContentLookup::NotInLibrary);
        };
        let verified: Vec<_> = self
            .database
            .library_dat_identities_for_item(archive.id)?
            .into_iter()
            .filter(|row| {
                matches!(
                    row.verification_state,
                    DatVerificationState::VerifiedSingleMatch { .. }
                )
            })
            .collect();
        if verified.is_empty() {
            return Ok(RommContentLookup::NotVerified);
        }
        let verified_sources: HashSet<String> = verified
            .iter()
            .map(|row| row.source.source_id.clone())
            .collect();
        self.read_catalogues(&verified_sources);

        let view = GameIdentityView::load_with_lookup(&self.database, &archive, &self.catalogues)?;
        let Some(lookup) = view.lookup_hashes() else {
            return Ok(RommContentLookup::NotVerified);
        };
        let verified_titles: Vec<String> = verified
            .into_iter()
            // The short codes of a MAME software list are no titles.
            .filter(|row| !crate::database::names_games_by_short_code(row.source.ecosystem))
            .filter_map(|row| row.canonical.canonical_dat_name)
            .collect();
        Ok(RommContentLookup::Searched {
            found: self.keys.find(
                &self.records,
                &RommLookupHashes::from_lookup(lookup),
                archive.platform.as_deref(),
            ),
            verified_titles,
        })
    }

    /// Reads the catalogues not read before, once each. A catalogue that is
    /// missing or disabled is simply absent, as everywhere else, so a game
    /// verified only against it has no current match.
    fn read_catalogues(&mut self, wanted: &HashSet<String>) {
        let unread: HashSet<String> = wanted.difference(&self.catalogues_read).cloned().collect();
        if unread.is_empty() {
            return;
        }
        if let Some(config) = &self.dat_sources_config {
            let loaded = load_configured_catalogues_among(config, Some(&unread));
            let failed: HashSet<String> = unread
                .iter()
                .filter(|source| !loaded.contains_key(*source))
                .cloned()
                .collect();
            if !failed.is_empty() {
                // A source that is missing or unreadable now is watched by
                // the files it would be read from, so restoring it changes
                // the revision and it is read again.
                self.unloaded_inputs
                    .extend(configured_catalogue_inputs_among(config, &failed));
            }
            self.catalogues.extend(loaded);
        }
        self.catalogues_read.extend(unread);
        self.catalogue_stamp = self.catalogue_stamp_now();
    }
}

/// The managed catalogue configuration and the folder managed catalogues
/// are kept in.
#[derive(Debug, Clone)]
struct ManagedCatalogueInputs {
    config: PathBuf,
    root: PathBuf,
}

impl ManagedCatalogueInputs {
    fn default_locations() -> Option<Self> {
        Some(Self {
            config: default_managed_dat_sources_config_path().ok()?,
            root: managed_dat_root().ok()?,
        })
    }
}

/// A file as it stands: its path, and its identity, size and modification
/// time when it exists. Any replacement or rewrite changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    seen: Option<crate::identity_source::hashing::FileFingerprint>,
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            seen: crate::identity_source::hashing::FileFingerprint::observe(path),
        }
    }
}

#[cfg(test)]
#[path = "verified_content_tests.rs"]
mod tests;

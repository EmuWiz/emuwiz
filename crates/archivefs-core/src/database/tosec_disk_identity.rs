//! Reads the saved, current DAT evidence that can make one loose Atari ST or
//! Amstrad CPC disk/tape image a launch identity. See
//! `crate::dat::tosec_disk_identity` for the rules. Reads only the catalogue
//! database and file metadata; never opens, hashes or changes the image.
use super::*;
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::expected_inventory::ExpectedDatEntryMetadata;
use crate::dat::library_identity_summary::{
    DatProvenanceFreshness, DatVerificationState, DiscFileState, LibraryItemHashes,
};
use crate::dat::tosec_disk_identity::{
    TosecDiskIdentityRefusal as Refusal, TosecDiskLaunchIdentity, TosecDiskPlatform,
    catalogue_system_matches, prove_single_medium, tosec_disk_game_key,
    tosec_single_medium_convention,
};
use crate::media_set::dat_disc_order::content_evidence;

const STRONG_HASHES: [&str; 3] = ["SHA-256", "SHA-1", "MD5"];

/// The image's verified identity, or the first reason it has none.
pub type TosecDiskIdentityDecision = std::result::Result<TosecDiskLaunchIdentity, Refusal>;

impl Database {
    /// Launch identity for the loose `platform` disk or tape image at `path`.
    ///
    /// Only an exact SHA-256/SHA-1/MD5 match from a catalogue that is still
    /// configured with the same file bytes counts; the item must be unchanged
    /// since it was scanned and audited; all current content evidence must
    /// name the same entry and come only from TOSEC catalogues of exactly this
    /// platform's system (a RECORDED match in any other system's catalogue
    /// refuses; known limit, as for Amiga ADF: a file assigned to this
    /// platform is not audited against other systems' catalogues, so a
    /// dual-format disk listed elsewhere is not detected);
    /// and that entry must be in the catalogue revision's saved list and prove
    /// a single-medium release. A library platform naming another system
    /// refuses; an unassigned one is settled by the match itself.
    pub fn tosec_disk_launch_identity(
        &self,
        path: &Path,
        platform: TosecDiskPlatform,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<TosecDiskIdentityDecision> {
        if !platform.accepts_path(path) {
            return Ok(Err(Refusal::UnsupportedFormat));
        }
        let Some(archive_id) = self.find_archive_id_by_absolute_path(path)? else {
            return Ok(Err(Refusal::NotInLibrary));
        };
        if let Some(assigned) = self.current_platform_for_archive(archive_id)? {
            let canonical = crate::canonical_platform_for_alias(&assigned);
            if canonical != Some(platform.canonical_platform_id()) {
                return Ok(Err(Refusal::OtherPlatform(assigned)));
            }
        }
        let (size, modified, missing): (Option<i64>, Option<i64>, Option<String>) = self
            .connection
            .query_row(
                "SELECT size_bytes, modified_time_unix_seconds, last_verified_missing_at \
                 FROM archives WHERE id = ?1",
                [archive_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|error| db_error("failed to read disk image catalogue row", error))?;
        let size = size.and_then(|value| u64::try_from(value).ok());
        if missing.is_some() || !unchanged(path, size, modified) {
            return Ok(Err(Refusal::FileChanged));
        }

        let current = LibraryItemHashes {
            size_bytes: size,
            ..Default::default()
        };
        let mut named = BTreeSet::new();
        let mut ambiguous = false;
        let mut stale = false;
        let mut file_changed = false;
        let mut weak = false;
        let mut foreign: Option<String> = None;
        let mut claims = Vec::new();
        for persisted in self.library_dat_identities_for_item(archive_id)? {
            let source_id = persisted.source.source_id.clone();
            let Some(catalogue) = catalogues.get(&source_id) else {
                stale |= persisted.carries_identity();
                continue;
            };
            let Some(mut summary) = self.library_dat_identity_summary_for_item(
                archive_id,
                &source_id,
                Some(&current),
                catalogue.revision.as_deref(),
                true,
            )?
            else {
                weak |= persisted.carries_identity();
                continue;
            };
            catalogue.check_saved_identity(&mut summary);
            if summary.provenance_freshness != DatProvenanceFreshness::Current {
                stale |= persisted.carries_identity();
                continue;
            }
            if !content_evidence(&summary.verification_state) {
                weak |= persisted.carries_identity();
                continue;
            }
            weak = true;
            // Content evidence from a catalogue of another (or an
            // unclassifiable) system makes the shared container ambiguous.
            // KNOWN LIMIT (as the Amiga ADF identity): only RECORDED evidence
            // is consulted. The audit does not check a file the library
            // assigns to this platform against other systems' catalogues, so
            // a dual-format disk listed for another system can still verify.
            // A cross-catalogue hash lookup is a backlog follow-up.
            if let Err(name) = catalogue_system_matches(platform, &summary.source.catalogue_names) {
                foreign.get_or_insert(name);
                continue;
            }
            ambiguous |= summary.is_ambiguous();
            named.extend(summary.canonical.canonical_dat_name.clone());
            let strong = matches!(&summary.verification_state,
                DatVerificationState::VerifiedSingleMatch { algorithm }
                    if STRONG_HASHES.contains(&algorithm.as_str()));
            // A title a person chose among entries for the same bytes is theirs,
            // not the catalogue's: it is never launch identity.
            if !strong || persisted.archive_member.is_some() || persisted.person_choice.is_some() {
                continue;
            }
            if persisted.file_state_for_path(path) != DiscFileState::Unchanged {
                file_changed = true;
                continue;
            }
            if let (Some(name), Some(revision), Some(digest), Some(algorithm), Some(value)) = (
                summary.canonical.canonical_dat_name.clone(),
                summary.source.source_revision.clone(),
                summary.source.catalogue_sha256.clone(),
                summary.hash_evidence.matched_algorithm.clone(),
                summary.hash_evidence.matched_value.clone(),
            ) {
                claims.push((summary, name, revision, digest, algorithm, value));
            }
        }
        if let Some(name) = foreign {
            return Ok(Err(Refusal::ForeignCatalogue(name)));
        }
        if ambiguous || named.len() > 1 {
            return Ok(Err(Refusal::Conflicting(named.into_iter().collect())));
        }
        if claims.is_empty() {
            return Ok(Err(if file_changed {
                Refusal::FileChanged
            } else if stale {
                Refusal::CatalogueStale
            } else if weak {
                Refusal::WeakEvidenceOnly
            } else {
                Refusal::NoCurrentMatch
            }));
        }
        claims.sort_by(|a, b| a.0.source.source_id.cmp(&b.0.source.source_id));
        let (summary, name, revision, digest, algorithm, value) = claims.swap_remove(0);
        let source_id = summary.source.source_id.clone();

        let Some(meta) = self.expected_dat_inventory_meta(&source_id)? else {
            return Ok(Err(Refusal::InventoryMissing));
        };
        if meta.source_revision.as_deref() != Some(revision.as_str())
            || self.expected_dat_inventory_sha256(&source_id)?.as_deref() != Some(digest.as_str())
            || meta.duplicate_names_skipped != 0
        {
            return Ok(Err(Refusal::InventoryStale));
        }
        let entries = self.expected_dat_canonical_identities(&source_id)?;
        if !entries.contains(&name) {
            return Ok(Err(Refusal::EntryNotInInventory));
        }
        let metadata: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT metadata_json FROM dat_expected_entries \
                 WHERE dat_source_id = ?1 AND canonical_identity = ?2",
                params![source_id, name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error("failed to read DAT entry metadata", error))?;
        let Some(rom_count) = metadata
            .and_then(|bytes| serde_json::from_slice::<ExpectedDatEntryMetadata>(&bytes).ok())
            .map(|metadata| metadata.rom_count)
        else {
            return Ok(Err(Refusal::EntryNotInInventory));
        };
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let convention = tosec_single_medium_convention(
            platform,
            &extension,
            [meta.ecosystem, summary.source.ecosystem],
            &summary.source.catalogue_names,
            &summary.source.dat_path,
            &revision,
        );
        let standalone = match prove_single_medium(
            platform,
            &name,
            rom_count,
            summary.canonical.canonical_rom_name.as_deref(),
            entries.iter().map(String::as_str),
            convention,
        ) {
            Ok(standalone) => standalone,
            Err(refusal) => return Ok(Err(refusal)),
        };
        Ok(Ok(TosecDiskLaunchIdentity {
            platform,
            game_key: tosec_disk_game_key(platform, &algorithm, &value),
            source_id,
            source_revision: revision,
            catalogue_sha256: digest,
            entry_name: name,
            matched_algorithm: algorithm,
            matched_value: value,
            standalone,
        }))
    }
}

fn unchanged(path: &Path, size: Option<u64>, modified: Option<i64>) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    let now = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64);
    metadata.is_file() && Some(metadata.len()) == size && now.is_some() && now == modified
}

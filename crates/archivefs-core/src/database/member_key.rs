//! One cheap archive-member identity for a library game, read only from what
//! the library already saved.
//!
//! Save matching, game identification, launching, artwork, cheats and the
//! Museum all need to say "this game is member X of archive N". This module
//! answers that from the saved catalogue check alone: no archive is opened,
//! nothing is staged, no file is stat-ed and no remote storage is read, so it
//! is safe for the whole library at once. An unavailable source never loses
//! the identity, because it was saved when the game was checked.
//!
//! The answer is honest about how it is known ([`MemberKeyEvidence`]); a
//! caller that changes a game must still confirm the hash itself (the stagers
//! do, and set `Confidence::HashVerified`).
use super::*;
use crate::archive_member::MemberKey;
use crate::dat::library_identity_summary::{DatVerificationState, PersistedLibraryDatIdentity};

/// How well a [`StoredMemberKey`] is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKeyEvidence {
    /// A saved catalogue match named this member and recorded its SHA-1.
    /// Stored at the time of that check; not re-read now.
    StoredCatalogueHash,
    /// Only the member's name is known (no hash was saved for it, or a saved
    /// match without a usable hash). Fine for lookup, not for changing a game.
    NameOnly,
}

/// Whether the key names a member inside an archive or a whole loose file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKeyScope {
    /// `member_name` is the member's name inside the archive.
    ArchiveMember,
    /// The game is a plain file; `member_name` is its file name.
    WholeFile,
}

/// A game's member identity as saved, with how it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMemberKey {
    pub key: MemberKey,
    pub evidence: MemberKeyEvidence,
    pub scope: MemberKeyScope,
}

/// The key one saved check implies for library row `archive_id`.
/// `file_name` is the row's own file name, used only for a loose file.
/// `None` when the check names no member (a non-match, or a match that
/// recorded no member and no hash).
pub fn member_key_from_saved(
    archive_id: i64,
    saved: &PersistedLibraryDatIdentity,
    file_name: &str,
) -> Option<StoredMemberKey> {
    let verified = matches!(
        saved.verification_state,
        DatVerificationState::VerifiedSingleMatch { .. }
    );
    let (member_name, scope) = match &saved.archive_member {
        Some(member) => (member.member_name.clone(), MemberKeyScope::ArchiveMember),
        None if verified && !file_name.is_empty() => {
            (file_name.to_string(), MemberKeyScope::WholeFile)
        }
        None => return None,
    };
    let sha1 = verified
        .then(|| super::dat_current::verified_content_sha1(saved))
        .flatten();
    let evidence = if sha1.is_some() {
        MemberKeyEvidence::StoredCatalogueHash
    } else {
        MemberKeyEvidence::NameOnly
    };
    Some(StoredMemberKey {
        key: MemberKey {
            archive_id: Some(archive_id),
            member_name,
            sha1,
        },
        evidence,
        scope,
    })
}

/// Ids per query; well under SQLite's bound-parameter limit.
const KEY_BATCH: usize = 500;

impl Database {
    /// [`Self::stored_member_keys_for_archives`] for one game.
    pub fn stored_member_key_for_archive(
        &self,
        archive_id: i64,
    ) -> Result<Option<StoredMemberKey>> {
        Ok(self
            .stored_member_keys_for_archives(&[archive_id])?
            .remove(&archive_id))
    }

    /// The member identity of many library games from saved evidence only:
    /// one query per 500 ids, read-only, no archive or storage access.
    /// Games with no saved identity, or whose saved checks disagree about the
    /// member or its hash (never pick one), are absent. Where a check names
    /// the member but saved no hash, the key is name-only, never a guess.
    pub fn stored_member_keys_for_archives(
        &self,
        archive_ids: &[i64],
    ) -> Result<HashMap<i64, StoredMemberKey>> {
        let mut agreed: HashMap<i64, Option<StoredMemberKey>> = HashMap::new();
        for chunk in archive_ids.chunks(KEY_BATCH) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let mut statement = self
                .connection
                .prepare(&format!(
                    "SELECT d.archive_id, d.facts_json, a.file_name_cached \
                     FROM library_dat_identities d JOIN archives a ON a.id = d.archive_id \
                     WHERE d.archive_id IN ({placeholders}) \
                     ORDER BY d.archive_id, d.dat_source_id"
                ))
                .map_err(|error| db_error("failed to prepare member key query", error))?;
            let mut rows = statement
                .query(rusqlite::params_from_iter(chunk.iter()))
                .map_err(|error| db_error("failed to query member keys", error))?;
            while let Some(row) = rows
                .next()
                .map_err(|error| db_error("failed to read member keys", error))?
            {
                let read = |error| db_error("failed to read member keys", error);
                let archive_id: i64 = row.get(0).map_err(read)?;
                let bytes: Vec<u8> = row.get(1).map_err(read)?;
                let name: rusqlite::types::Value = row.get(2).map_err(read)?;
                // Unreadable saved evidence names nothing.
                let Ok(saved) = serde_json::from_slice::<PersistedLibraryDatIdentity>(&bytes)
                else {
                    continue;
                };
                let file_name = match name {
                    rusqlite::types::Value::Text(text) => text,
                    rusqlite::types::Value::Blob(bytes) => {
                        String::from_utf8_lossy(&bytes).into_owned()
                    }
                    _ => String::new(),
                };
                let Some(found) = member_key_from_saved(archive_id, &saved, &file_name) else {
                    continue;
                };
                match agreed.entry(archive_id) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(Some(found));
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let merged = match slot.get() {
                            Some(current) if current.key == found.key => Some(found),
                            // The same member where only one check has a
                            // hash: keep the hash-bearing one.
                            Some(current)
                                if current.key.member_name == found.key.member_name
                                    && (current.key.sha1.is_none() || found.key.sha1.is_none()) =>
                            {
                                if current.key.sha1.is_some() {
                                    Some(current.clone())
                                } else {
                                    Some(found)
                                }
                            }
                            _ => None,
                        };
                        slot.insert(merged);
                    }
                }
            }
        }
        Ok(agreed
            .into_iter()
            .filter_map(|(id, key)| key.map(|key| (id, key)))
            .collect())
    }
}

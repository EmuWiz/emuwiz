//! Saved checks that move with a transformation's catalogue commit
//! (`transform`), between drives as well as on one.
//!
//! A check is about content. The preview bound each check that was current
//! for the file it had just hashed (`ProofCarry`, `DiscSetCarry`), so the
//! checked content is the content with that SHA-256. At the commit it is
//! re-pointed, in the same database transaction as the row, only when:
//!
//! - the file the row will name was read in full just before and holds
//!   exactly that content, and has not changed since it was read;
//! - the stored check still records the file at the path the row leaves; and
//! - when that file is still there (two drives: the original is retired only
//!   after the commit), the check is unchanged for it now, change time
//!   included; when it is not (one drive: it was renamed), the check records
//!   the very object that was renamed.
//!
//! Anything else changes nothing: the check stays where it was, stale, and
//! the game must be checked again. No check is ever made or upgraded here.
use super::*;
use crate::dat::library_identity_summary::DiscFileState;
use crate::dat::rename_apply::model::ObjectIdentity;
use crate::identity_source::hashing::FileFingerprint;

/// One moved file, read in full at the place a row is about to name.
pub(crate) struct Landed {
    /// The path the row (or disc-set member) is leaving.
    pub from: PathBuf,
    pub to: PathBuf,
    pub sha256: Option<[u8; 32]>,
    /// The object at `from`, as the plan or its journal recorded it.
    pub before: ObjectIdentity,
    /// `to`, observed around the read.
    pub observed: FileFingerprint,
}

impl Landed {
    /// Whether the check `recorded` may follow this file, given the object
    /// and content the preview proved.
    fn follows(&self, recorded: &FileFingerprint, proof: &ProofCarry) -> bool {
        let recorded_here = recorded.path == self.from && recorded.size_bytes == proof.size_bytes;
        let current = if std::fs::symlink_metadata(&self.from).is_ok() {
            DiscFileState::of(recorded) == DiscFileState::Unchanged
        } else {
            proof.describes(recorded)
        };
        recorded_here
            && current
            && self.sha256.is_some_and(|s| hex_of(&s) == proof.sha256)
            && self.observed.path == self.to
            && self.observed.size_bytes == proof.size_bytes
            && std::fs::symlink_metadata(&self.to).is_ok_and(|m| m.is_file())
            && self.observed.still_current()
    }
}

impl CatalogueMove {
    /// Re-points the bound checks and identity facts that may follow
    /// `landed`, inside this move's open database transaction. Returns how
    /// many rows changed.
    pub(crate) fn carry_relocated(
        &mut self,
        landed: &[Landed],
    ) -> std::result::Result<u64, String> {
        if self.already {
            return Ok(0);
        }
        let b = &self.binding;
        let from = if self.reverse { &b.new } else { &b.old };
        let here = |l: &&Landed| l.from.as_os_str().as_bytes() == from.absolute;
        let mut changed = 0;
        let Some(own) = landed.iter().find(here) else {
            return Ok(0);
        };
        for proof in &b.proofs {
            let Some((stored, mut facts)) = self.stored(proof.row)? else {
                continue;
            };
            let members_empty = facts
                .get("disc_members")
                .is_none_or(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty));
            let audit: Option<FileFingerprint> = facts
                .get("audit_file")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            if !members_empty || !audit.is_some_and(|a| own.follows(&a, proof)) {
                continue;
            }
            facts["audit_file"] = serde_json::to_value(&own.observed).map_err(|e| e.to_string())?;
            changed += self.restore(proof.row, &stored, &facts)?;
        }
        for set in &b.disc_sets {
            changed += self.carry_set(set, landed)?;
        }
        // Identity facts name the file only by device, inode, size and time.
        let object = own.observed.object;
        if let Some(object) = object
            && (object.device, object.inode) != (own.before.dev, own.before.ino)
        {
            changed += self
                .connection
                .execute(
                    "UPDATE verified_identity_facts SET file_device=?1,file_inode=?2 \
                     WHERE archive_id=?3 AND file_device=?4 AND file_inode=?5 \
                     AND file_size_bytes=?6 AND file_modified_unix_seconds IS ?7",
                    params![
                        object.device as i64,
                        object.inode as i64,
                        b.archive,
                        own.before.dev as i64,
                        own.before.ino as i64,
                        own.before.size_bytes as i64,
                        own.before.modified_unix
                    ],
                )
                .map_err(|e| e.to_string())? as u64;
        }
        Ok(changed)
    }

    fn carry_set(&self, set: &DiscSetCarry, landed: &[Landed]) -> std::result::Result<u64, String> {
        let Some((stored, mut facts)) = self.stored(set.row)? else {
            return Ok(0);
        };
        let Some(recorded) = disc_members_of(&facts) else {
            return Ok(0);
        };
        if recorded.len() != set.members.len() {
            return Ok(0);
        }
        let mut now = Vec::new();
        for (fingerprint, member) in recorded.iter().zip(&set.members) {
            // `member.path` is the place recorded at the preview: where this
            // move starts, or (reversing) where it returns to.
            let Some(l) = landed
                .iter()
                .find(|l| *(if self.reverse { &l.to } else { &l.from }) == member.path)
            else {
                return Ok(0);
            };
            if !l.follows(fingerprint, &member.proof) {
                return Ok(0);
            }
            now.push(l.observed.clone());
        }
        let audit: Option<FileFingerprint> = facts
            .get("audit_file")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        if audit.is_some_and(|a| a.path == recorded[0].path) {
            facts["audit_file"] = serde_json::to_value(&now[0]).map_err(|e| e.to_string())?;
        }
        facts["disc_members"] = serde_json::to_value(&now).map_err(|e| e.to_string())?;
        self.restore(set.row, &stored, &facts)
    }

    fn stored(
        &self,
        row: i64,
    ) -> std::result::Result<Option<(Vec<u8>, serde_json::Value)>, String> {
        let stored: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE id=?1 AND archive_id=?2",
                params![row, self.binding.archive],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(stored.and_then(|s| {
            let facts = serde_json::from_slice(&s).ok()?;
            Some((s, facts))
        }))
    }

    fn restore(
        &self,
        row: i64,
        stored: &[u8],
        facts: &serde_json::Value,
    ) -> std::result::Result<u64, String> {
        let updated = serde_json::to_vec(facts).map_err(|e| e.to_string())?;
        let n = self
            .connection
            .execute(
                "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2 AND facts_json=?3",
                params![updated, row, stored],
            )
            .map_err(|e| e.to_string())?;
        if n != 1 {
            return Err(crate::plain_reason::Refusal::NotSaved
                .say("catalogue check compare-and-swap failed"));
        }
        Ok(1)
    }
}

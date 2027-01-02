//! The names a game's catalogues give it when they disagree, as they are
//! saved for the pages that let the person choose (owner, 2027-01-01:
//! "Persist all relevant candidate titles, catalogue sources and matching
//! evidence so decisions survive restarts."; "Reuse saved evidence without
//! rereading unchanged files."). The types and the one rule that chooses are
//! [`super::name_preference`]; the store is
//! [`crate::database::SavedNameCandidates`].

use std::path::Path;

use super::library_identity_summary::PersistedLibraryDatIdentity;
use super::name_preference::NameCandidate;

#[cfg(test)]
thread_local! {
    /// Every path [`file_key`] looked at on this thread.
    pub(crate) static LOOKED_AT: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Which file a set of names, and a decision on them, is about: its size,
/// both times, device and inode. Metadata only; the file is not read. `None`
/// for a file that cannot be looked at.
pub fn file_key(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(test)]
    LOOKED_AT.with_borrow_mut(|looked| looked.push(path.to_path_buf()));
    let meta = std::fs::metadata(path).ok()?;
    Some(format!(
        "{}:{}.{:09}:{}.{:09}:{}:{}",
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.dev(),
        meta.ino()
    ))
}

/// The name one catalogue's check gave the file, with the checksums it read.
/// `None` when the check named no entry.
pub fn candidate_of(identity: &PersistedLibraryDatIdentity) -> Option<NameCandidate> {
    let hashes = &identity.audited_hashes;
    Some(NameCandidate {
        source_id: identity.source.source_id.clone(),
        catalogue: identity.source.source_name.clone(),
        entry_name: identity.canonical.canonical_dat_name.clone()?,
        size: hashes.size_bytes,
        sha1: hashes.sha1.clone(),
        md5: hashes.md5.clone(),
        crc: hashes.crc32.clone(),
        // For an archive the checksums above are the archive's own, so which
        // file in it was matched is what tells two names apart.
        member: identity
            .archive_member
            .as_ref()
            .map(|member| member.member_name.clone()),
    })
}

/// A name a catalogue gives on a short checksum alone: a candidate with no
/// evidence of its own, so the rule never prefers it by priority.
pub fn probable_candidate(source_id: &str, catalogue: &str, entry_name: &str) -> NameCandidate {
    NameCandidate {
        source_id: source_id.to_owned(),
        catalogue: catalogue.to_owned(),
        entry_name: entry_name.to_owned(),
        size: None,
        sha1: None,
        md5: None,
        crc: None,
        member: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checksums saved for a game in an archive are the archive's own,
    /// the same whichever file in it was matched: the file itself is noted.
    #[test]
    fn the_file_in_the_archive_a_catalogue_matched_is_noted() {
        let matched = |member: Option<&str>| -> Option<String> {
            let member = member.map_or(serde_json::Value::Null, |name| {
                serde_json::json!({
                    "member_name": name, "member_index": 0,
                    "archive_format": "zip", "algorithm": "SHA-1"
                })
            });
            let saved = serde_json::json!({
                "verification_state": {"state": "verified_single_match", "algorithm": "SHA-1"},
                "source": {
                    "source_id": "list", "source_name": "List", "ecosystem": "tosec",
                    "variant": null, "source_revision": null, "author": null,
                    "catalogue_names": [], "dat_path": "/dats/list.dat"
                },
                "canonical": {
                    "canonical_dat_name": "Made Up Game", "canonical_rom_name": null,
                    "region": null, "revision": null
                },
                "hash_evidence": {
                    "matched_algorithm": "SHA-1", "matched_value": "aa",
                    "available_algorithms": ["SHA-1"]
                },
                "ambiguous_candidates": [],
                "matched_entries": [],
                "audited_hashes": {
                    "size_bytes": 9, "crc32": null, "md5": null, "sha1": "ff", "sha256": null
                },
                "audited_at": "2027-01-01T00:00:00Z",
                "completeness": "exhaustive",
                "archive_member": member
            });
            let identity: PersistedLibraryDatIdentity = serde_json::from_value(saved).unwrap();
            candidate_of(&identity).unwrap().member
        };
        assert_eq!(matched(Some("a/game.a78")).as_deref(), Some("a/game.a78"));
        assert_eq!(matched(None), None, "a loose file");
    }
}

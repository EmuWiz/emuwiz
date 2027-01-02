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
    }
}

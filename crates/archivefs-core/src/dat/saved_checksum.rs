//! When a checksum EmuWiz saved stands in for reading a game again.
//!
//! Owner, 2027-01-01: "Reuse EmuWiz-generated full checksums with
//! trustworthy, unchanged file fingerprints." "Determine storage
//! trustworthiness by filesystem capabilities and mount behaviour, not simply
//! whether a drive is connected through USB." "Preserve the original
//! verification date and distinguish cached identification from fresh
//! integrity verification." "Explain why individual files require rereading
//! rather than repeatedly presenting them as needing verification."
//!
//! One rule for every system and every kind of check. A result may be saved
//! without reading the game when all of this holds:
//!
//! * the checksum is EmuWiz's own read of the whole file, saved with what
//!   the storage said about the file at that read (size, both times to the
//!   nanosecond, device and inode);
//! * the file says exactly the same now, and its times are not so fresh
//!   that a change could hide in them;
//! * the filesystem keeps a change time no program can set back, so a
//!   replaced or rewritten file cannot look the same ([`storage_vouches_for`]).
//!
//! Such a result keeps the date of the read and is marked
//! ([`PersistedLibraryDatIdentity::saved_without_read_at`]): it identifies
//! the game; it does not say the bytes were looked at again. Anything else
//! is read, and [`reason_to_read`] says why in plain words. Renaming,
//! moving and Undo prove the file for themselves and use none of this.

use std::path::Path;

use super::library_identity_summary::PersistedLibraryDatIdentity;

/// Whether a change to the file at `path` would have to show in what the
/// storage says about it. Decided by the filesystem the path is on and how
/// it is mounted, never by how the drive is connected: ext4 on a USB drive
/// vouches; FAT or exFAT on an internal disk does not, nor does FUSE, an
/// archive mount or network storage.
pub fn storage_vouches_for(path: &Path) -> bool {
    crate::identity_source::hashing::storage_shows_every_change(path)
}

/// What stands where a date of reading would, in a record a screen kept
/// before it saved that date (every "listed in none" record before r15).
pub const NO_READ_DATE: &str = "preview";

/// Why a game is read although a result was saved for it before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadReason {
    /// FUSE, archive mounts, network storage, FAT, exFAT and anything unknown.
    StorageCannotShowChanges,
    /// The saved result has no checksum of the whole file.
    NoFullChecksum,
    /// The game is several files; the saved checksums cover them one by one.
    SeveralFiles,
    /// The file is not as it was when its checksum was read.
    FileChanged,
    /// Saved before EmuWiz kept what the storage said about the file.
    OlderRecord,
    /// Saved without the date the file was read. No date is made up for it:
    /// the one read now saves it.
    NoReadDate,
}

impl ReadReason {
    /// For the person, as the rest of a sentence "Read again because …".
    pub fn words(self) -> &'static str {
        match self {
            Self::StorageCannotShowChanges => {
                "the drive it is on cannot show whether a file was changed"
            }
            Self::NoFullChecksum => "no checksum of the whole file was saved for it",
            Self::SeveralFiles => "it is made of several files",
            Self::FileChanged => "the file changed since it was last read",
            Self::OlderRecord => {
                "its result was saved by an older version, without what is needed to recognise the file"
            }
            Self::NoReadDate => {
                "its earlier result was saved without the date it was read; this read saves it"
            }
        }
    }
}

/// Why the game at `path` has to be read before a result for it is saved,
/// given a result saved for it before; `None` when that result's checksum
/// stands in for the read. Metadata only.
pub fn reason_to_read(path: &Path, saved: &PersistedLibraryDatIdentity) -> Option<ReadReason> {
    if !storage_vouches_for(path) {
        return Some(ReadReason::StorageCannotShowChanges);
    }
    if !saved.disc_members.is_empty() {
        return Some(ReadReason::SeveralFiles);
    }
    let hashes = &saved.audited_hashes;
    if hashes.crc32.is_none() || hashes.md5.is_none() || hashes.sha1.is_none() {
        return Some(ReadReason::NoFullChecksum);
    }
    let Some(file) = saved
        .audit_file
        .as_ref()
        .filter(|file| file.object.is_some())
    else {
        return Some(ReadReason::OlderRecord);
    };
    if file.path != path || hashes.size_bytes != Some(file.size_bytes) || !file.still_current() {
        return Some(ReadReason::FileChanged);
    }
    if crate::attention::receipt_utc_seconds(&saved.audited_at).is_none() {
        return Some(ReadReason::NoReadDate);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::hashing::{FILESYSTEM_TYPE, FileFingerprint, WITHOUT_CHANGE_TIMES};

    const EXT4: u32 = 0xef53;

    /// A result as a check of `path` saves it, from real JSON so that this
    /// test follows the saved form.
    fn saved(path: &Path) -> PersistedLibraryDatIdentity {
        let file = FileFingerprint::observe(path).unwrap();
        let size = file.size_bytes;
        let mut saved: PersistedLibraryDatIdentity = serde_json::from_value(serde_json::json!({
            "verification_state": {"state": "no_match"},
            "source": {"source_id": "s", "source_name": "S", "ecosystem": "tosec",
                       "variant": null, "source_revision": "1", "author": null,
                       "catalogue_names": [], "dat_path": "/x.dat"},
            "canonical": {"canonical_dat_name": null, "canonical_rom_name": null,
                          "region": null, "revision": null},
            "hash_evidence": {"matched_algorithm": null, "matched_value": null,
                              "available_algorithms": []},
            "ambiguous_candidates": [], "matched_entries": [],
            "audited_hashes": {"size_bytes": size, "crc32": "00000000", "md5": "00",
                               "sha1": "00", "sha256": null},
            "audited_at": "2026-12-30T10:00:00Z",
            "completeness": "exhaustive",
        }))
        .expect("the saved form");
        saved.audit_file = Some(file);
        saved
    }

    /// Owner: by filesystem, not by how the drive is connected; and every
    /// reason to read, each with its own words.
    #[test]
    fn a_saved_checksum_stands_in_only_for_the_very_same_file_on_storage_that_shows_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.nes");
        std::fs::write(&path, b"game").unwrap();
        let mut record = saved(&path);

        // ext4, wherever the drive is plugged in: the checksum stands in.
        FILESYSTEM_TYPE.set(Some(EXT4));
        assert_eq!(reason_to_read(&path, &record), None);
        // FAT, exFAT, NTFS or unknown, also on an internal disk: read.
        for (name, kind) in WITHOUT_CHANGE_TIMES {
            FILESYSTEM_TYPE.set(Some(kind));
            assert_eq!(
                reason_to_read(&path, &record),
                Some(ReadReason::StorageCannotShowChanges),
                "{name}"
            );
        }
        FILESYSTEM_TYPE.set(Some(EXT4));

        let whole = record.clone();
        record.audited_hashes.md5 = None;
        assert_eq!(
            reason_to_read(&path, &record),
            Some(ReadReason::NoFullChecksum)
        );
        record = whole.clone();
        record.audit_file.as_mut().unwrap().object = None;
        assert_eq!(
            reason_to_read(&path, &record),
            Some(ReadReason::OlderRecord)
        );
        record.audit_file = None;
        assert_eq!(
            reason_to_read(&path, &record),
            Some(ReadReason::OlderRecord)
        );
        record = whole.clone();
        record.disc_members = vec![FileFingerprint::observe(&path).unwrap()];
        assert_eq!(
            reason_to_read(&path, &record),
            Some(ReadReason::SeveralFiles)
        );

        // Rewritten with the same size and its modified time put back.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, b"GAME").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(reason_to_read(&path, &whole), Some(ReadReason::FileChanged));
        FILESYSTEM_TYPE.set(None);

        let reasons = [
            ReadReason::StorageCannotShowChanges,
            ReadReason::NoFullChecksum,
            ReadReason::SeveralFiles,
            ReadReason::FileChanged,
            ReadReason::OlderRecord,
        ];
        let words: std::collections::BTreeSet<_> = reasons.iter().map(|r| r.words()).collect();
        assert_eq!(words.len(), reasons.len(), "each reason has its own words");
    }
}

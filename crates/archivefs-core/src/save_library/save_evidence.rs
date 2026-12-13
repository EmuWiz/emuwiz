//! What a save file's own contents say about which game wrote it, using
//! only existing recognisers (the Save Editor's per-game format detection).
//!
//! The result is game-identification evidence only, and always a candidate:
//! a recognised format names a game, not which copy or release of it the
//! library holds, and some formats rest on structure and checksums rather
//! than a content marker. File integrity (the save's own checksums) is
//! reported separately and never counts as identification. A blank save
//! (one repeated byte) names no game, and its hash must never be used to
//! match it to a recorded save: every unwritten save of the same size
//! shares it.

use crate::save_editor::{MAX_SAVE_BYTES, OpenError, SaveDocument};
use std::{fs, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integrity {
    /// Every checksum the format has matches.
    ChecksumsMatch,
    /// At least one of the format's checksums does not match.
    ChecksumsDiffer,
    /// The format has no checksum to check.
    NoChecksum,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveContentEvidence {
    /// One repeated byte (or empty): no game, and never matched by hash.
    Blank,
    /// The Save Editor recognised this game's save format. A candidate.
    Recognised {
        game: &'static str,
        platform: &'static str,
        /// The save itself names the release that wrote it.
        names_release: bool,
        integrity: Integrity,
    },
    /// The structure is this game's but the save is damaged. A candidate,
    /// with its integrity known to be bad.
    Damaged { game: &'static str },
    /// More than one game's format accepts these bytes: every candidate.
    Ambiguous(Vec<&'static str>),
    /// No known format; says nothing about which game wrote it.
    Unknown,
}

/// True when the bytes carry nothing: empty, or one byte repeated.
pub fn is_blank(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| Some(b) == bytes.first())
}

/// [`content_evidence`] for a file, read without following a link and no
/// further than the Save Editor's own bound. Unreadable or larger files are
/// `Unknown`.
pub fn file_content_evidence(path: &Path) -> SaveContentEvidence {
    let mut bytes = Vec::new();
    let read = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|f| f.take(MAX_SAVE_BYTES + 1).read_to_end(&mut bytes));
    if read.is_err() || bytes.len() as u64 > MAX_SAVE_BYTES {
        return SaveContentEvidence::Unknown;
    }
    content_evidence(bytes)
}

pub fn content_evidence(bytes: Vec<u8>) -> SaveContentEvidence {
    if is_blank(&bytes) {
        return SaveContentEvidence::Blank;
    }
    match SaveDocument::open(bytes) {
        Ok(document) => {
            let info = document.info();
            let checksums = document.checksums();
            let integrity = if checksums.is_empty() {
                Integrity::NoChecksum
            } else if checksums.iter().all(|c| c.ok()) {
                Integrity::ChecksumsMatch
            } else {
                Integrity::ChecksumsDiffer
            };
            SaveContentEvidence::Recognised {
                game: info.game,
                platform: info.platform,
                names_release: document.named_by_save(),
                integrity,
            }
        }
        Err(OpenError::Blank) => SaveContentEvidence::Blank,
        Err(OpenError::Damaged { game, .. }) => SaveContentEvidence::Damaged { game },
        Err(OpenError::Ambiguous(games)) => SaveContentEvidence::Ambiguous(games),
        // Template cases belong to the user-template path, not to detection.
        Err(OpenError::Unsupported | OpenError::BuiltIn(_) | OpenError::Template(_)) => {
            SaveContentEvidence::Unknown
        }
    }
}

#[cfg(test)]
#[path = "save_evidence/tests.rs"]
mod tests;

//! Which bytes a checksum is of, so an archive's own checksum can never be
//! used where a game's is meant (owner, r11).
//!
//! A checksum saved for a library file is of the file as it is stored: for a
//! ZIP, 7z or compressed disc that is the container, not the game. Online
//! lookups ask by the game's own checksum. [`ContentSha1`] is the only thing
//! the Hasheous lookup takes, and it can only be made from a game's or disc
//! image's own bytes; a container's checksum is refused when one is offered
//! ([`ContentSha1::of_file_as_stored`]).
use std::path::Path;

/// What a checksum covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChecksumOf {
    /// An archive or compressed disc file as stored (ZIP, 7z, CHD, RVZ…).
    ArchiveFile,
    /// One game file's own bytes: a loose ROM, or the ROM inside an archive.
    GameFile,
    /// An uncompressed disc image's own bytes (ISO, BIN, IMG…).
    DiscImage,
    /// A multi-file set checked as a whole; no single checksum stands for it.
    VerifiedSet,
    /// Part of a file only (a header left out or a header alone). Not the
    /// file's identity; a deliberate header-free lookup says so itself
    /// ([`ContentSha1::header_free_payload`]).
    HeaderOnly,
}

/// Archive and compressed-disc file kinds: a checksum of one of these files
/// as stored is of the container, never the game inside.
pub const CONTAINER_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "gz", "tgz", "xz", "bz2", "zst", "lha", "lzh", "lzx", "tar", "chd", "rvz",
    "wia", "cso", "zso", "pbp", "gcz", "wbfs", "dms", "adz",
];

/// Disc image kinds whose bytes are the disc's own.
const DISC_IMAGE_EXTENSIONS: &[&str] = &["iso", "bin", "img", "gcm"];

/// What a checksum of the file at `path`, read as stored, covers.
pub fn stored_file_kind(path: &Path) -> ChecksumOf {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if CONTAINER_EXTENSIONS.contains(&extension.as_str()) {
        ChecksumOf::ArchiveFile
    } else if DISC_IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        ChecksumOf::DiscImage
    } else {
        ChecksumOf::GameFile
    }
}

/// A SHA-1 of a game's own bytes, safe to send to a lookup service as the
/// game's. It cannot be made from an archive's checksum.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContentSha1 {
    hex: String,
    of: ContentOf,
}

/// Whose bytes a [`ContentSha1`] is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentOf {
    /// A loose game file, read whole.
    GameFile,
    /// An uncompressed disc image, read whole.
    DiscImage,
    /// The one game file inside an archive, read from the archive.
    ArchiveMember,
    /// A game file without its header, asked for deliberately as such.
    HeaderFreePayload,
}

/// Why a checksum was not taken as a game's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotContent {
    /// Not a SHA-1 (40 hexadecimal digits).
    NotSha1,
    /// The checksum is of something other than the game's own bytes.
    Covers(ChecksumOf),
}

fn sha1_hex(hex: &str) -> Result<String, NotContent> {
    let hex = hex.trim();
    if hex.len() == 40 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(hex.to_ascii_lowercase())
    } else {
        Err(NotContent::NotSha1)
    }
}

impl ContentSha1 {
    /// The SHA-1 of the file at `path` read whole as stored. Refused for an
    /// archive or compressed disc: that checksum is of the container.
    pub fn of_file_as_stored(path: &Path, hex: &str) -> Result<Self, NotContent> {
        let of = match stored_file_kind(path) {
            ChecksumOf::GameFile => ContentOf::GameFile,
            ChecksumOf::DiscImage => ContentOf::DiscImage,
            other => return Err(NotContent::Covers(other)),
        };
        Ok(Self {
            hex: sha1_hex(hex)?,
            of,
        })
    }

    /// The SHA-1 of the one game file inside an archive, hashed from that
    /// member's own bytes (or recorded from them by a catalogue match).
    pub fn of_archive_member(hex: &str) -> Result<Self, NotContent> {
        Ok(Self {
            hex: sha1_hex(hex)?,
            of: ContentOf::ArchiveMember,
        })
    }

    /// The SHA-1 of a game file with its header left out, for a lookup that
    /// asks by the header-free bytes on purpose.
    pub fn header_free_payload(hex: &str) -> Result<Self, NotContent> {
        Ok(Self {
            hex: sha1_hex(hex)?,
            of: ContentOf::HeaderFreePayload,
        })
    }

    /// The lowercase hexadecimal SHA-1.
    pub fn as_str(&self) -> &str {
        &self.hex
    }

    /// Whose bytes it is of.
    pub fn of(&self) -> ContentOf {
        self.of
    }
}

impl std::fmt::Display for ContentSha1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.hex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "0123456789ABCDEF0123456789abcdef01234567";

    /// The substitution this type exists to stop: a ZIP's or compressed
    /// disc's saved checksum is never taken as the game's.
    #[test]
    fn an_archive_checksum_is_never_a_game_checksum() {
        for name in ["/g/a.zip", "/g/a.7z", "/g/a.CHD", "/g/a.rvz", "/g/a.cso"] {
            assert_eq!(
                ContentSha1::of_file_as_stored(Path::new(name), HEX),
                Err(NotContent::Covers(ChecksumOf::ArchiveFile)),
                "{name}"
            );
        }
        let rom = ContentSha1::of_file_as_stored(Path::new("/g/a.sfc"), HEX).unwrap();
        assert_eq!(rom.of(), ContentOf::GameFile);
        assert_eq!(rom.as_str(), HEX.to_ascii_lowercase());
        let disc = ContentSha1::of_file_as_stored(Path::new("/g/a.iso"), HEX).unwrap();
        assert_eq!(disc.of(), ContentOf::DiscImage);
        let member = ContentSha1::of_archive_member(HEX).unwrap();
        assert_eq!(member.of(), ContentOf::ArchiveMember);
        assert_eq!(
            ContentSha1::of_archive_member("abc123"),
            Err(NotContent::NotSha1)
        );
    }
}

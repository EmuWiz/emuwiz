//! Central archive-verification limits.
//!
//! Every numeric bound the member reader enforces lives here so limits are not
//! magic numbers scattered through the reader. Where an existing constant in
//! the codebase already expresses the same bound, it is reused rather than
//! duplicated; genuinely new limits are defined and documented here.

use crate::game_identity::MAX_ARCHIVE_MEMBERS;
use crate::identity_source::hashing::{HASH_CHUNK_BYTES, HashAllowance, MAX_AUTOMATIC_HASH_BYTES};

/// Per-member streamed hash chunk size. Reused from the loose-file hasher so
/// memory stays flat regardless of member size.
pub const ARCHIVE_HASH_CHUNK_BYTES: usize = HASH_CHUNK_BYTES;

/// Largest member (declared logical bytes) that will be hashed without being
/// asked twice. Mirrors the loose-file ceiling so an archive member costs no
/// more than a loose file would. Member sizes above this are refused before
/// any decode.
pub const MAX_MEMBER_LOGICAL_BYTES: u64 = MAX_AUTOMATIC_HASH_BYTES;

/// Largest number of members one archive may contribute. Reused from the
/// game-identity bound; the long-known disagreement with
/// `inspector::INSPECTOR_ENTRY_LIMIT` (100_000) is a deliberate reconcile
/// item for a later slice, not for this experimental scaffold.
pub const MAX_MEMBERS_PER_ARCHIVE: usize = MAX_ARCHIVE_MEMBERS;

/// The [`RefusedLimits`](super::ArchiveMemberSourceError::RefusedLimits)
/// reason every reader gives for an archive above that number.
pub const MEMBER_COUNT: &str = "member count";

/// What a person reads when a check stops at that number.
pub(crate) fn too_many_files() -> String {
    format!(
        "The archive holds more files than EmuWiz can check. The most it can check is {}.",
        with_commas(MAX_MEMBERS_PER_ARCHIVE)
    )
}

/// `4096` as `4,096`.
pub(crate) fn with_commas(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Largest total logical bytes decoded across all members of one archive.
///
/// NEW. Guards the sum of members hashed in a single archive, independent of
/// any single member's size.
pub const MAX_ARCHIVE_LOGICAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Largest total logical bytes decoded from archives during one DAT audit.
/// This is independent of each archive's own ceiling, preventing a directory
/// containing many individually acceptable archives from bypassing the bound.
pub const MAX_ARCHIVE_RUN_LOGICAL_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Largest bytes of one solid (multi-member) decode block.
///
/// NEW, and stricter than the ZIP case on purpose: in a solid 7z archive,
/// reaching member K costs decoding every member before it in the same block
/// (`sevenz-rust2` documents this — you cannot skip ahead in a solid block).
/// The cap converts an unbounded sequential decode into a named refusal at a
/// predictable bound.
pub const MAX_SOLID_DECODE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Largest 7z dictionary (LZMA/LZMA2) that will be allocated.
///
/// NEW. 7z headers can declare multi-GiB dictionaries; the crate itself only
/// rejects dictionaries above 4 GiB and otherwise allocates on demand, so the
/// bound must be ours, checked from coder properties **before** decode.
pub const MAX_7Z_DICTIONARY_BYTES: u64 = 1024 * 1024 * 1024;

/// Ceiling for decompression amplification (`unpack / pack`) per folder.
///
/// NEW. A classic archive-bomb heuristic, evaluated against declared sizes
/// before any byte is decoded. The exact value is a product decision (the
/// research flags it UNCERTAIN); this is the placeholder ceiling.
pub const MAX_ARCHIVE_COMPRESSION_RATIO: u64 = 1000;

/// Largest packed (compressed) size of a 7z "encoded header" the reader will
/// read. A real header packs to bytes-to-KiB.
pub const MAX_7Z_ENCODED_HEADER_PACKED_BYTES: usize = 4 * 1024 * 1024;

/// Largest dictionary a 7z encoded header may declare. The decoder never
/// allocates more than the header's own declared size, which is tiny; this
/// refuses a header that declares a huge dictionary at all.
pub const MAX_7Z_ENCODED_HEADER_DICTIONARY_BYTES: u64 = 64 * 1024 * 1024;

/// Longest wall-clock time spent decoding one 7z encoded header.
pub const MAX_7Z_ENCODED_HEADER_DECODE_MILLIS: u64 = 3_000;

/// Compatibility name retained for the experimental 7z reader.
pub const MAX_7Z_COMPRESSION_RATIO: u64 = MAX_ARCHIVE_COMPRESSION_RATIO;

/// Largest 7z next-header size the pre-decoder probe will read.
///
/// NEW. `ArchiveReader::new` copies `next_header_size` bytes into a buffer it
/// allocates from untrusted metadata; the probe validates this value against
/// this ceiling **before** any such allocation. Legitimate 7z headers are
/// small (bytes-to-KiB); 16 MiB is a generous safe ceiling.
pub const MAX_7Z_HEADER_BYTES: usize = 16 * 1024 * 1024;

/// Largest ZIP central directory accepted before `ZipArchive::new`.
pub const MAX_ZIP_CENTRAL_DIRECTORY_BYTES: usize = 16 * 1024 * 1024;

/// Largest outer ZIP file accepted by the targeted reconstruction reader.
pub const MAX_ZIP_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Largest UTF-8 member name accepted by targeted ZIP readers.
pub const MAX_ZIP_MEMBER_NAME_BYTES: usize = 4096;

/// Largest single coder-properties blob the pre-decoder probe will accept.
///
/// NEW. Coder properties (LZMA/LZMA2 dictionary declarations live inside
/// them) are attacker-controlled header bytes; the probe caps each blob so a
/// hostile archive cannot demand a huge parse/allocation.
pub const MAX_7Z_CODER_PROPERTIES_BYTES: usize = 1024 * 1024;

/// Largest combined decoder memory one 7z folder/coder chain may demand.
///
/// NEW. `sevenz-rust2` builds a *nested* decoder stack for a folder, so every
/// LZMA/LZMA2 dictionary in the chain is allocated simultaneously — the
/// per-coder dictionary cap alone is not sufficient. The probe checked-sums
/// the dictionaries of all LZMA/LZMA2 coders in a folder and refuses folders
/// whose aggregate exceeds this budget. 2 GiB allows the realistic worst case
/// (a single 1 GiB dictionary, per the per-coder cap, plus headroom for a
/// filter chain) while rejecting multi-GiB chains.
pub const MAX_7Z_AGGREGATE_DECODER_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Largest number of coders allowed in one 7z folder (coder-chain ceiling).
///
/// NEW, and deliberately far below the generic `max_members` structural
/// ceiling: `sevenz-rust2` constructs a nested decoder per coder, so an absurd
/// chain length is itself a resource attack. Real 7z folders use a handful of
/// coders (a compression method plus optional filters).
pub const MAX_7Z_CODERS_PER_FOLDER: usize = 16;

/// The tunable set an archive reader enforces. Defaults are the shared
/// constants above; tests shrink individual fields to force refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_members: usize,
    pub max_member_logical_bytes: u64,
    pub max_archive_logical_bytes: u64,
    pub max_solid_decode_bytes: u64,
    pub max_dictionary_bytes: u64,
    pub max_compression_ratio: u64,
    /// Ceiling on the 7z next-header size the pre-decoder probe will read and
    /// parse before `sevenz-rust2` is ever constructed.
    pub max_header_bytes: usize,
    /// Ceiling on ZIP central-directory metadata parsed before the upstream
    /// ZIP parser is constructed.
    pub max_zip_central_directory_bytes: usize,
    /// Ceiling on the combined decoder memory of one folder's coder chain.
    pub max_aggregate_decoder_memory_bytes: u64,
    /// Ceiling on the number of coders in one folder.
    pub max_coders_per_folder: usize,
    /// Ceiling on the packed size of a 7z encoded header. Its unpacked size
    /// is bounded by `max_header_bytes`.
    pub max_encoded_header_packed_bytes: usize,
    /// Ceiling on the dictionary an encoded header may declare.
    pub max_encoded_header_dictionary_bytes: u64,
    /// Ceiling on the time spent decoding an encoded header.
    pub max_encoded_header_decode_millis: u64,
}

impl ArchiveLimits {
    /// The default limits with the size of what is read set by `allowance`.
    /// Only sizes change: the compression ratio, the number of members, the
    /// headers and the memory a decoder may use protect the computer from a
    /// hostile archive, whoever asked for the check.
    pub fn allowing(allowance: HashAllowance) -> Self {
        let defaults = Self::default();
        if allowance == HashAllowance::automatic() {
            return defaults;
        }
        let maximum = allowance.maximum().unwrap_or(u64::MAX);
        Self {
            max_member_logical_bytes: maximum,
            max_archive_logical_bytes: maximum.max(defaults.max_archive_logical_bytes),
            max_solid_decode_bytes: maximum.max(defaults.max_solid_decode_bytes),
            ..defaults
        }
    }
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_members: MAX_MEMBERS_PER_ARCHIVE,
            max_member_logical_bytes: MAX_MEMBER_LOGICAL_BYTES,
            max_archive_logical_bytes: MAX_ARCHIVE_LOGICAL_BYTES,
            max_solid_decode_bytes: MAX_SOLID_DECODE_BYTES,
            max_dictionary_bytes: MAX_7Z_DICTIONARY_BYTES,
            max_compression_ratio: MAX_ARCHIVE_COMPRESSION_RATIO,
            max_header_bytes: MAX_7Z_HEADER_BYTES,
            max_zip_central_directory_bytes: MAX_ZIP_CENTRAL_DIRECTORY_BYTES,
            max_aggregate_decoder_memory_bytes: MAX_7Z_AGGREGATE_DECODER_MEMORY_BYTES,
            max_coders_per_folder: MAX_7Z_CODERS_PER_FOLDER,
            max_encoded_header_packed_bytes: MAX_7Z_ENCODED_HEADER_PACKED_BYTES,
            max_encoded_header_dictionary_bytes: MAX_7Z_ENCODED_HEADER_DICTIONARY_BYTES,
            max_encoded_header_decode_millis: MAX_7Z_ENCODED_HEADER_DECODE_MILLIS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_written_the_way_a_person_writes_it() {
        for (number, text) in [
            (7, "7"),
            (512, "512"),
            (4_096, "4,096"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(with_commas(number), text);
        }
        assert!(too_many_files().contains("4,096"));
    }

    #[test]
    fn a_check_somebody_asked_for_lifts_sizes_and_no_other_protection() {
        let (plain, asked) = (
            ArchiveLimits::default(),
            ArchiveLimits::allowing(HashAllowance::asked()),
        );
        assert_eq!(asked.max_member_logical_bytes, u64::MAX);
        assert_eq!(
            ArchiveLimits {
                max_member_logical_bytes: plain.max_member_logical_bytes,
                max_archive_logical_bytes: plain.max_archive_logical_bytes,
                max_solid_decode_bytes: plain.max_solid_decode_bytes,
                ..asked
            },
            plain
        );
        assert_eq!(ArchiveLimits::allowing(HashAllowance::automatic()), plain);
    }

    #[test]
    fn defaults_reuse_the_documented_constants() {
        let limits = ArchiveLimits::default();
        assert_eq!(limits.max_members, MAX_MEMBERS_PER_ARCHIVE);
        assert_eq!(limits.max_member_logical_bytes, MAX_MEMBER_LOGICAL_BYTES);
        assert_eq!(limits.max_archive_logical_bytes, MAX_ARCHIVE_LOGICAL_BYTES);
        assert_eq!(limits.max_solid_decode_bytes, MAX_SOLID_DECODE_BYTES);
        assert_eq!(limits.max_dictionary_bytes, MAX_7Z_DICTIONARY_BYTES);
        assert_eq!(limits.max_compression_ratio, MAX_ARCHIVE_COMPRESSION_RATIO);
        assert_eq!(limits.max_header_bytes, MAX_7Z_HEADER_BYTES);
        assert_eq!(
            limits.max_zip_central_directory_bytes,
            MAX_ZIP_CENTRAL_DIRECTORY_BYTES
        );
        assert_eq!(
            limits.max_aggregate_decoder_memory_bytes,
            MAX_7Z_AGGREGATE_DECODER_MEMORY_BYTES
        );
        assert_eq!(limits.max_coders_per_folder, MAX_7Z_CODERS_PER_FOLDER);
        assert_eq!(
            limits.max_encoded_header_packed_bytes,
            MAX_7Z_ENCODED_HEADER_PACKED_BYTES
        );
        assert_eq!(
            limits.max_encoded_header_dictionary_bytes,
            MAX_7Z_ENCODED_HEADER_DICTIONARY_BYTES
        );
        assert_eq!(
            limits.max_encoded_header_decode_millis,
            MAX_7Z_ENCODED_HEADER_DECODE_MILLIS
        );
    }
}

//! Track-by-track evidence for discs with more than one track, audio tracks
//! or raw (2352-byte) data tracks: CDTV, PC Engine CD, Saturn, PlayStation
//! and Dreamcast discs among them.
//!
//! [`crate::optical_fingerprint`] compares one cooked data track. Here every
//! track of the disc is hashed as the raw sectors a per-track `.bin` holds
//! (its stored pregap included, audio in `.bin` byte order), the same bytes
//! [`crate::chd_redump`] hashes to verify a CHD against a catalogue. Two
//! representations are the same disc only when they have the same number of
//! tracks and every track agrees in kind, length, where its pregap ends,
//! CRC-32, MD5 and SHA-1. Anything that cannot be compared that way on
//! either side (a gap the image does not store, index marks after
//! `INDEX 01`, stored subchannel data, a cooked track beside others, a WAVE
//! file) is refused: no equivalence is declared on part of a disc.
//!
//! What a sheet says in words and a CHD has no place for (`CATALOG`, `ISRC`,
//! `FLAGS`, CD-Text) is not compared.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

use crate::chd_redump::{ChdRedumpError, SubchannelState, verify_open_chd_with};
use crate::identity_source::hashing::Crc32;
use crate::ingestion::cue_bin::{CueDataTrackMode, CueError, CueTrackMode, resolve_cue_layout};
use crate::optical_fingerprint::{
    CanonicalOpticalFingerprint, OpticalDiscStructure, OpticalFingerprintError,
    OpticalRepresentation, OpticalTrackMode,
};

pub const OPTICAL_TRACK_FINGERPRINT_SCHEMA: &str = "emuwiz.optical-track-fingerprint.v2";
const RAW_SECTOR: u64 = 2352;
const HASH_CHUNK_BYTES: usize = 128 * 1024;

/// What one track of a disc holds.
struct TrackEvidence {
    number: u32,
    /// `MODE1/2352`, `MODE2/2352` or `AUDIO`.
    form: &'static str,
    frames: u64,
    /// How many of those frames are the pregap (`INDEX 00` to `INDEX 01`).
    pregap: u64,
    crc32: String,
    md5: String,
    sha1: String,
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stopped() -> OpticalFingerprintError {
    OpticalFingerprintError::Io("the check was stopped".into())
}

fn fingerprint_from(
    tracks: &[TrackEvidence],
    representation: OpticalRepresentation,
    source: &Path,
) -> CanonicalOpticalFingerprint {
    // One digest over every track's facts, so the existing comparison
    // (structure and digest both equal) covers the whole disc.
    let mut digest = Sha256::new();
    digest.update(OPTICAL_TRACK_FINGERPRINT_SCHEMA.as_bytes());
    for track in tracks {
        digest.update(
            format!(
                "\n{}|{}|{}|{}|{}|{}|{}",
                track.number,
                track.form,
                track.frames,
                track.pregap,
                track.crc32,
                track.md5,
                track.sha1
            )
            .as_bytes(),
        );
    }
    CanonicalOpticalFingerprint {
        schema: OPTICAL_TRACK_FINGERPRINT_SCHEMA,
        structure: OpticalDiscStructure {
            track_count: tracks.len() as u32,
            logical_sector_size: RAW_SECTOR as u32,
            logical_sector_count: tracks.iter().map(|track| track.frames).sum(),
            track_mode: OpticalTrackMode::RawTracks,
        },
        canonical_sha256: hex(digest.finalize()),
        representation,
        source: source.to_path_buf(),
    }
}

fn unsupported_cue(reason: String) -> OpticalFingerprintError {
    OpticalFingerprintError::UnsupportedCueLayout(reason)
}

/// Every track of a CUE sheet whose files are raw `BINARY` images.
///
/// A track runs from its `INDEX 00` when it has one (the pregap the image
/// stores belongs to the track that follows it, as chdman and the Redump
/// per-track files have it), else from its `INDEX 01`, to the next track in
/// the same file or the end of the file.
pub fn fingerprint_cue_bin_tracks(
    path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<CanonicalOpticalFingerprint, OpticalFingerprintError> {
    let layout = resolve_cue_layout(path).map_err(OpticalFingerprintError::Cue)?;
    if layout.tracks.is_empty() {
        return Err(OpticalFingerprintError::Cue(CueError::NoFileReferences));
    }
    let mut evidence = Vec::with_capacity(layout.tracks.len());
    for (position, track) in layout.tracks.iter().enumerate() {
        let number = track.number;
        if number as usize != position + 1 {
            return Err(unsupported_cue(format!(
                "the tracks are not numbered 1, 2, 3... in order (track {number} is in place {})",
                position + 1
            )));
        }
        if track.file_type != "BINARY" {
            return Err(unsupported_cue(format!(
                "track {number} is in a {} file; only BINARY files can be compared",
                track.file_type
            )));
        }
        let form = match track.mode {
            CueTrackMode::Audio => "AUDIO",
            CueTrackMode::Data(CueDataTrackMode::Mode1_2352) => "MODE1/2352",
            CueTrackMode::Data(CueDataTrackMode::Mode2_2352) => "MODE2/2352",
            CueTrackMode::Data(CueDataTrackMode::Mode1_2048) => {
                return Err(unsupported_cue(format!(
                    "track {number} is MODE1/2048 on a disc with other tracks or gaps"
                )));
            }
        };
        if track.pregap.is_some() {
            return Err(unsupported_cue(format!(
                "track {number} declares a PREGAP that the image does not store"
            )));
        }
        if track.postgap.is_some() {
            return Err(unsupported_cue(format!(
                "track {number} declares a POSTGAP"
            )));
        }
        if !track.extra_indexes.is_empty() {
            return Err(unsupported_cue(format!(
                "track {number} has index marks after INDEX 01, which a CHD does not keep"
            )));
        }
        let Some(index_01) = track.index_01 else {
            return Err(OpticalFingerprintError::Cue(CueError::Malformed(format!(
                "track {number} has no INDEX 01"
            ))));
        };
        let start = track.index_00.unwrap_or(index_01).frames;
        let first_in_file =
            position == 0 || layout.tracks[position - 1].file_ordinal != track.file_ordinal;
        if first_in_file && start != 0 {
            return Err(unsupported_cue(format!(
                "track {number} does not begin at the start of its file"
            )));
        }
        let mut file = File::open(&track.path)
            .map_err(|error| OpticalFingerprintError::Io(error.to_string()))?;
        let length = file
            .metadata()
            .map_err(|error| OpticalFingerprintError::Io(error.to_string()))?
            .len();
        if length == 0 || !length.is_multiple_of(RAW_SECTOR) {
            return Err(OpticalFingerprintError::InvalidLogicalSize);
        }
        let end = match layout.tracks.get(position + 1) {
            Some(next) if next.file_ordinal == track.file_ordinal => {
                let Some(next_01) = next.index_01 else {
                    return Err(OpticalFingerprintError::Cue(CueError::Malformed(format!(
                        "track {} has no INDEX 01",
                        next.number
                    ))));
                };
                next.index_00.unwrap_or(next_01).frames
            }
            _ => length / RAW_SECTOR,
        };
        if end <= start || index_01.frames < start || index_01.frames >= end {
            return Err(OpticalFingerprintError::Cue(CueError::Malformed(format!(
                "track {number}'s indexes are not in order"
            ))));
        }
        if end > length / RAW_SECTOR {
            return Err(OpticalFingerprintError::Cue(CueError::Malformed(format!(
                "track {number} runs past the end of its file"
            ))));
        }
        file.seek(SeekFrom::Start(start * RAW_SECTOR))
            .map_err(|error| OpticalFingerprintError::Io(error.to_string()))?;
        let (mut crc, mut md5, mut sha1) = (Crc32::new(), Md5::new(), Sha1::new());
        let mut left = (end - start) * RAW_SECTOR;
        let mut buffer = vec![0_u8; HASH_CHUNK_BYTES];
        while left > 0 {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(stopped());
            }
            let count = left.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])
                .map_err(|error| OpticalFingerprintError::Io(error.to_string()))?;
            crc.update(&buffer[..count]);
            md5.update(&buffer[..count]);
            sha1.update(&buffer[..count]);
            left -= count as u64;
        }
        evidence.push(TrackEvidence {
            number,
            form,
            frames: end - start,
            pregap: index_01.frames - start,
            crc32: crc.finish_hex(),
            md5: hex(md5.finalize()),
            sha1: hex(sha1.finalize()),
        });
    }
    Ok(fingerprint_from(
        &evidence,
        OpticalRepresentation::CueBin,
        &layout.cue_path,
    ))
}

/// Every track of a CD or GD-ROM CHD, read through the reader that verifies
/// CHDs against catalogues ([`verify_open_chd_with`]).
pub fn fingerprint_chd_tracks(
    path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<CanonicalOpticalFingerprint, OpticalFingerprintError> {
    let file = File::open(path).map_err(|error| OpticalFingerprintError::Io(error.to_string()))?;
    let never = AtomicBool::new(false);
    let report = verify_open_chd_with(file, &[], cancel.unwrap_or(&never), &mut |_| {}).map_err(
        |error| match error {
            ChdRedumpError::Header(detail) => OpticalFingerprintError::Chd(detail),
            ChdRedumpError::MetadataUnavailable => OpticalFingerprintError::UnsupportedChdLayout(
                "it has no CD or GD-ROM track list (a DVD or hard disk image, for example)".into(),
            ),
            ChdRedumpError::SpecialistBackendRequired => {
                OpticalFingerprintError::UnsupportedChdLayout(
                    "its layout needs a specialist disc reader".into(),
                )
            }
            ChdRedumpError::LogicalReader(detail) => chd_reader_refusal(detail),
            ChdRedumpError::Block(detail) => OpticalFingerprintError::LogicalRead(detail),
            ChdRedumpError::Io(detail) => OpticalFingerprintError::Io(detail),
            ChdRedumpError::Cancelled => stopped(),
        },
    )?;
    let mut evidence = Vec::with_capacity(report.tracks.len());
    for verification in &report.tracks {
        let Some(track) = &verification.observed else {
            return Err(OpticalFingerprintError::MalformedChdMetadata);
        };
        if let Some(reason) = &track.unsupported_reason {
            return Err(OpticalFingerprintError::UnsupportedChdLayout(
                reason.clone(),
            ));
        }
        if matches!(
            track.subchannel,
            SubchannelState::Present | SubchannelState::Unknown
        ) {
            return Err(OpticalFingerprintError::UnsupportedChdLayout(format!(
                "track {} is stored with subchannel data, which is not compared",
                track.number
            )));
        }
        let form = match track.track_type.as_str() {
            "AUDIO" => "AUDIO",
            "MODE1_RAW" => "MODE1/2352",
            "MODE2_RAW" => "MODE2/2352",
            other => {
                return Err(OpticalFingerprintError::UnsupportedChdLayout(format!(
                    "track {} is kept as {other}, without its raw sectors",
                    track.number
                )));
            }
        };
        let hashes = track.hashes.as_ref().and_then(|hashes| {
            Some((
                hashes.crc32.clone()?,
                hashes.md5.clone()?,
                hashes.sha1.clone()?,
            ))
        });
        let Some((crc32, md5, sha1)) = hashes else {
            return Err(OpticalFingerprintError::UnsupportedChdLayout(format!(
                "track {} could not be read as raw sectors",
                track.number
            )));
        };
        evidence.push(TrackEvidence {
            number: track.number,
            form,
            frames: u64::from(track.frames),
            // A pregap the CHD does not store was refused above.
            pregap: u64::from(track.pregap.unwrap_or(0)),
            crc32,
            md5,
            sha1,
        });
    }
    if evidence.is_empty() {
        return Err(OpticalFingerprintError::MalformedChdMetadata);
    }
    Ok(fingerprint_from(
        &evidence,
        OpticalRepresentation::Chd,
        path,
    ))
}

/// The CHD reader's refusals that describe a disc form (readable, but not
/// one this comparison covers) apart from those that mean the file's
/// contents could not be read.
fn chd_reader_refusal(detail: String) -> OpticalFingerprintError {
    const FORMS: [&str; 6] = [
        "needs its parent",
        "mixes CD and GD-ROM",
        "expected a CHD v5 header",
        "does not hold CD frames",
        "track numbers are not 1, 2, 3",
        "a track entry in the CHD could not be read",
    ];
    if FORMS.iter().any(|form| detail.contains(form)) {
        OpticalFingerprintError::UnsupportedChdLayout(detail)
    } else {
        OpticalFingerprintError::LogicalRead(detail)
    }
}

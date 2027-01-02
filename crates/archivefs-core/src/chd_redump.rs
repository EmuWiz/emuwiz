//! Bounded, read-only verification of CHD CD and Dreamcast GD-ROM images
//! against Redump.
//!
//! A GD-ROM CHD (`CHGD` track entries) is read the same way as a CD: its
//! tracks are hashed from the CHD's frames, minus the zero pad chdman adds
//! after the low-density tracks. No specialist backend is needed to hash
//! bytes; that is only for reading a filesystem inside the disc.
//!
//! This is deliberately a verification layer, not a CHD writer or a second
//! optical decoder. CHD metadata supplies the ordered track description; each
//! track whose raw sectors the CHD holds is hashed as Redump hashes its `.bin`
//! (2352-byte sectors, stored pregap included, audio in `.bin` byte order).
//! Other layouts are reported as specialist/unsupported instead of guessed.
//! Memory stays bounded by one decoded hunk.
//!
//! A MAME/CHD `<disk sha1>` remains the CHD combined identity, not a per-track
//! Redump hash. Callers must provide per-track expectations explicitly; this
//! module never repurposes a container hash as a track hash.

use std::fmt;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use chd::Chd;
use chd::header::Header;

use md5::Md5;
use sha1::Sha1;
use sha1::digest::Digest;

use crate::chd_identity::{
    CdromTrackFact, ChdMetadataFact, ChdMetadataOutcome, ChdMetadataTagKind,
    observe_chd_identity_open,
};
use crate::dat::model::DatChecksum;
use crate::identity_source::hashing::Crc32;
use crate::optical_fingerprint::{
    OpticalFingerprintComparison, compare_optical_fingerprints, fingerprint_chd,
    fingerprint_cue_bin_exact,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackVerificationStatus {
    Match,
    Mismatch,
    Unverified,
    Unsupported,
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SubchannelState {
    Present,
    Absent,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TrackHashes {
    pub crc32: Option<String>,
    pub md5: Option<String>,
    pub sha1: Option<String>,
}

impl TrackHashes {
    pub fn from_dat_checksums(checksums: &[DatChecksum]) -> Self {
        let mut result = Self::default();
        for checksum in checksums {
            match checksum.algorithm {
                crate::dat::model::ChecksumAlgorithm::Crc32 => {
                    result.crc32 = Some(checksum.value.to_ascii_lowercase())
                }
                crate::dat::model::ChecksumAlgorithm::Md5 => {
                    result.md5 = Some(checksum.value.to_ascii_lowercase())
                }
                crate::dat::model::ChecksumAlgorithm::Sha1 => {
                    result.sha1 = Some(checksum.value.to_ascii_lowercase())
                }
                crate::dat::model::ChecksumAlgorithm::Sha256 => {}
            }
        }
        result
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedTrack {
    pub number: u32,
    pub track_type: Option<String>,
    pub mode: Option<String>,
    pub form: Option<String>,
    pub frames: Option<u32>,
    pub pregap: Option<u32>,
    pub subchannel: SubchannelState,
    pub hashes: TrackHashes,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObservedTrack {
    pub number: u32,
    pub track_type: String,
    pub mode: String,
    pub form: Option<String>,
    pub frames: u32,
    pub pregap: Option<u32>,
    pub subchannel: SubchannelState,
    pub hashes: Option<TrackHashes>,
    /// SHA-1 of this track as a catalogue that lists whole files may list it:
    /// a data track's user bytes (the `.iso`), an audio track as a `.wav`.
    /// Empty when the CHD does not keep the track in a form that can be
    /// turned into one without guessing.
    pub file_sha1s: Vec<String>,
    pub unsupported_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackVerification {
    pub number: u32,
    pub status: TrackVerificationStatus,
    pub expected: Option<ExpectedTrack>,
    pub observed: Option<ObservedTrack>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChdRedumpReport {
    pub tracks: Vec<TrackVerification>,
    pub specialist_required: bool,
    /// SHA-1 of the whole disc as one image file (`.img`, `.bin` or `.iso`):
    /// every track's file form, in order. [None] when any track could not be
    /// turned into its file form.
    pub whole_disc_sha1: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChdRedumpError {
    Header(String),
    MetadataUnavailable,
    SpecialistBackendRequired,
    LogicalReader(String),
    /// A block could not be decoded, or is not what its own checksum says.
    Block(String),
    Io(String),
    Cancelled,
}

impl fmt::Display for ChdRedumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header(error) => write!(f, "CHD header error: {error}"),
            Self::MetadataUnavailable => f.write_str("CHD has no complete track metadata"),
            Self::SpecialistBackendRequired => {
                f.write_str("CHD layout requires the specialist optical backend")
            }
            Self::Block(error) => write!(f, "a CHD block could not be read: {error}"),
            Self::LogicalReader(error) => write!(f, "logical CHD reader unavailable: {error}"),
            Self::Io(error) => write!(f, "CHD verification I/O error: {error}"),
            Self::Cancelled => f.write_str("CHD verification was stopped"),
        }
    }
}

impl std::error::Error for ChdRedumpError {}

/// Compare ordered track declarations without selecting a winner when DAT
/// metadata disagrees. Missing and extra tracks are explicit `Incomplete`.
pub fn compare_track_sets(
    expected: &[ExpectedTrack],
    observed: &[ObservedTrack],
) -> Vec<TrackVerification> {
    let mut numbers: Vec<u32> = expected
        .iter()
        .map(|track| track.number)
        .chain(observed.iter().map(|track| track.number))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();

    numbers
        .into_iter()
        .map(|number| {
            let expected_track = expected
                .iter()
                .find(|track| track.number == number)
                .cloned();
            let observed_track = observed
                .iter()
                .find(|track| track.number == number)
                .cloned();
            match (expected_track, observed_track) {
                (None, Some(observed)) => TrackVerification {
                    number,
                    status: TrackVerificationStatus::Incomplete,
                    expected: None,
                    observed: Some(observed),
                    reasons: vec!["observed track is not present in the expectation".into()],
                },
                (Some(expected), None) => TrackVerification {
                    number,
                    status: TrackVerificationStatus::Incomplete,
                    expected: Some(expected),
                    observed: None,
                    reasons: vec!["expected track is missing from the CHD".into()],
                },
                (Some(expected), Some(observed)) => compare_track(number, expected, observed),
                (None, None) => unreachable!(),
            }
        })
        .collect()
}

fn compare_track(
    number: u32,
    expected: ExpectedTrack,
    observed: ObservedTrack,
) -> TrackVerification {
    let mut reasons = Vec::new();
    if expected
        .track_type
        .as_deref()
        .is_some_and(|value| !value.eq_ignore_ascii_case(&observed.track_type))
    {
        reasons.push("track type differs".into());
    }
    if expected
        .mode
        .as_deref()
        .is_some_and(|value| !value.eq_ignore_ascii_case(&observed.mode))
    {
        reasons.push("track mode differs".into());
    }
    if expected.form.as_deref() != observed.form.as_deref() && expected.form.is_some() {
        reasons.push("track form differs".into());
    }
    if expected
        .frames
        .is_some_and(|value| value != observed.frames)
    {
        reasons.push("frame count differs".into());
    }
    if expected
        .pregap
        .is_some_and(|value| Some(value) != observed.pregap)
    {
        reasons.push("pregap differs".into());
    }
    if expected.subchannel != SubchannelState::Unknown
        && expected.subchannel != SubchannelState::Unavailable
        && expected.subchannel != observed.subchannel
    {
        reasons.push("subchannel state differs".into());
    }

    // Copy the small hash bundle out before moving `observed` into the
    // result.  Keeping a borrow of a field here would prevent that move.
    let Some(actual_hashes) = observed.hashes.clone() else {
        let unsupported_reason = observed.unsupported_reason.clone();
        let unsupported = unsupported_reason.is_some();
        return TrackVerification {
            number,
            status: if unsupported {
                TrackVerificationStatus::Unsupported
            } else if reasons.is_empty() {
                TrackVerificationStatus::Unverified
            } else {
                TrackVerificationStatus::Mismatch
            },
            expected: Some(expected),
            observed: Some(observed),
            reasons: unsupported_reason.into_iter().chain(reasons).collect(),
        };
    };
    for (label, wanted, actual) in [
        ("CRC32", &expected.hashes.crc32, &actual_hashes.crc32),
        ("MD5", &expected.hashes.md5, &actual_hashes.md5),
        ("SHA-1", &expected.hashes.sha1, &actual_hashes.sha1),
    ] {
        if let Some(wanted) = wanted
            && actual.as_deref() != Some(wanted.as_str())
        {
            reasons.push(format!("{label} differs"));
        }
    }
    let status = if !reasons.is_empty() {
        TrackVerificationStatus::Mismatch
    } else if expected.hashes.crc32.is_none()
        && expected.hashes.md5.is_none()
        && expected.hashes.sha1.is_none()
    {
        TrackVerificationStatus::Unverified
    } else {
        TrackVerificationStatus::Match
    };
    TrackVerification {
        number,
        status,
        expected: Some(expected),
        observed: Some(observed),
        reasons,
    }
}

/// How far a CHD verification has read: CD frames hashed, of all the
/// frames of the tracks that are hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChdVerifyProgress {
    pub frames_done: u64,
    pub frames_total: u64,
}

/// A CD frame as chdman stores it: 2352 sector bytes, then 96 subcode bytes.
const CD_FRAME_BYTES: u64 = 2448;
const CD_SECTOR_BYTES: usize = 2352;
/// chdman pads every track to a multiple of this many frames.
const CD_TRACK_PADDING_FRAMES: u64 = 4;

/// Verify a CHD against Redump's per-track hashes.
///
/// Redump hashes each track's `.bin`: its raw 2352-byte sectors, the pregap
/// included when the disc image holds it. Every track the CHD stores that way
/// (MODE1_RAW, MODE2_RAW and AUDIO, with any pregap kept as data) is hashed
/// from the CHD's frames; audio, which a CHD keeps byte-swapped, is put back
/// in `.bin` order first. A track whose raw bytes the CHD does not hold (a
/// cooked MODE1/MODE2 track, a pregap that was not stored) is `Unsupported`,
/// never guessed.
pub fn verify_chd_file(
    path: &Path,
    expected: &[ExpectedTrack],
) -> Result<ChdRedumpReport, ChdRedumpError> {
    verify_chd_file_with(path, expected, &AtomicBool::new(false), &mut |_| {})
}

/// [`verify_chd_file`] for background work: `cancel` stops it between hunks,
/// and `progress` hears how far it has read.
pub fn verify_chd_file_with(
    path: &Path,
    expected: &[ExpectedTrack],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ChdVerifyProgress),
) -> Result<ChdRedumpReport, ChdRedumpError> {
    let file = File::open(path).map_err(|error| ChdRedumpError::Io(error.to_string()))?;
    verify_open_chd_with(file, expected, cancel, progress)
}

/// [`verify_chd_file_with`] reading everything (track list and sectors) from
/// `file`, already open: a caller that has checked the handle is the object
/// it fingerprinted gets that object's tracks.
pub fn verify_open_chd_with(
    file: File,
    expected: &[ExpectedTrack],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ChdVerifyProgress),
) -> Result<ChdRedumpReport, ChdRedumpError> {
    let mut file = file;
    let identity = observe_chd_identity_open(&mut file)
        .map_err(|error| ChdRedumpError::Header(error.to_string()))?;
    let ChdMetadataOutcome::Observed(metadata) = identity.metadata else {
        return Err(ChdRedumpError::MetadataUnavailable);
    };
    if identity.parent_required {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD needs its parent CHD".into(),
        ));
    }
    // No track may drop out of the list unseen: every entry that declares a
    // disc track must be a CD track read in full. (A frame count check below
    // backs this up: every frame in the CHD must belong to a listed track.)
    // A GD-ROM's tracks (`CHGD`) state their frames *including* a trailing
    // pad that chdman adds to bring the low-density area up to its fixed
    // size; the pad is zeros, not part of the track's file, so it is skipped
    // when hashing (the track's extent in the CHD still includes it).
    let mut facts: Vec<(CdromTrackFact, u32)> = Vec::new();
    let mut gd_rom = false;
    let mut cd_rom = false;
    for entry in &metadata.entries {
        match (&entry.kind, &entry.fact) {
            (
                ChdMetadataTagKind::CdromTrack | ChdMetadataTagKind::CdromTrack2,
                ChdMetadataFact::CdromTrack(track),
            ) => {
                cd_rom = true;
                facts.push((track.clone(), 0));
            }
            (ChdMetadataTagKind::GdromTrack, ChdMetadataFact::GdromTrack(track)) => {
                gd_rom = true;
                facts.push((
                    CdromTrackFact {
                        track: track.track,
                        track_type: track.track_type.clone(),
                        subtype: track.subtype.clone(),
                        frames: track.frames,
                        pregap: track.pregap,
                        pregap_type: track.pregap_type.clone(),
                        pregap_subtype: track.pregap_subtype.clone(),
                        postgap: track.postgap,
                    },
                    track.pad.unwrap_or(0),
                ));
            }
            (
                ChdMetadataTagKind::CdromOld
                | ChdMetadataTagKind::CdromTrack
                | ChdMetadataTagKind::CdromTrack2
                | ChdMetadataTagKind::GdromOld
                | ChdMetadataTagKind::GdromTrack
                | ChdMetadataTagKind::Dvd,
                _,
            ) => {
                return Err(ChdRedumpError::LogicalReader(
                    "a track entry in the CHD could not be read".into(),
                ));
            }
            _ => {}
        }
    }
    if facts.is_empty() {
        return Err(ChdRedumpError::MetadataUnavailable);
    }
    if gd_rom && cd_rom {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD mixes CD and GD-ROM track entries".into(),
        ));
    }
    if facts.iter().any(|(fact, _)| fact.frames == 0) {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD lists a track with no frames".into(),
        ));
    }
    if facts.iter().any(|(fact, pad)| *pad >= fact.frames) {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD lists a track that is all padding".into(),
        ));
    }
    // A CD's tracks are numbered 1, 2, 3... in order. Anything else (a
    // repeated number above all) would let a later track hide behind an
    // earlier one when tracks are matched by number.
    if facts
        .iter()
        .zip(1_u32..)
        .any(|((fact, _), number)| fact.track != number)
    {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD's track numbers are not 1, 2, 3... in order".into(),
        ));
    }

    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))
        .map_err(|error| ChdRedumpError::Io(error.to_string()))?;
    let mut chd = Chd::open(file, None)
        .map_err(|error| ChdRedumpError::LogicalReader(format!("{error:?}")))?;
    let Header::V5Header(header) = chd.header() else {
        return Err(ChdRedumpError::LogicalReader(
            "expected a CHD v5 header".into(),
        ));
    };
    let hunk_bytes = u64::from(header.hunk_bytes);
    let unit_bytes = u64::from(header.unit_bytes);
    let total_units = header.logical_bytes / unit_bytes.max(1);
    if unit_bytes != CD_FRAME_BYTES || hunk_bytes == 0 || !hunk_bytes.is_multiple_of(unit_bytes) {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD does not hold CD frames".into(),
        ));
    }

    // Where each track starts, and whether its raw bytes are in the CHD.
    let mut plan = Vec::new();
    let mut start = 0_u64;
    for (fact, pad) in &facts {
        let mut track = observed_from_cdrom(fact);
        // The extent holds the pad (zeros chdman adds after a GD-ROM's
        // low-density tracks); the track's own sectors are the rest.
        let extent = u64::from(fact.frames);
        let frames = extent - u64::from(*pad);
        track.frames = frames as u32;
        let stored_pregap = fact
            .pregap_type
            .as_deref()
            .is_some_and(|kind| kind.starts_with('V'));
        if !matches!(
            fact.track_type.as_str(),
            "MODE1_RAW" | "MODE2_RAW" | "AUDIO"
        ) {
            track.unsupported_reason = Some(format!(
                "the CHD keeps track {} as {}, without the raw sectors Redump hashes",
                fact.track, fact.track_type
            ));
        } else if fact.postgap.unwrap_or(0) > 0 {
            // Where chdman keeps a postgap is not proven by a fixture here.
            track.unsupported_reason = Some(format!(
                "the CHD records a postgap after track {}",
                fact.track
            ));
        } else if fact.pregap.unwrap_or(0) > 0 && !stored_pregap {
            track.unsupported_reason = Some(format!(
                "the CHD does not hold track {}'s pregap",
                fact.track
            ));
        } else if start + extent > total_units {
            return Err(ChdRedumpError::LogicalReader(
                "the track list runs past the end of the CHD".into(),
            ));
        }
        let hashed = track.unsupported_reason.is_none();
        // A track kept cooked (2048 bytes a sector) has no raw sectors to
        // hash, but is exactly the `.iso` a catalogue of files lists.
        let cooked_only = fact.track_type == "MODE1"
            && fact.postgap.unwrap_or(0) == 0
            && !(fact.pregap.unwrap_or(0) > 0 && !stored_pregap)
            && start + extent <= total_units;
        // An audio track whose pregap the CHD does not store: Redump's raw
        // bytes cannot be rebuilt (so no raw hash, above), but the file a
        // catalogue of files lists (TOSEC's `.wav`) is the track without its
        // pregap, which is exactly the frames stored: proven on a real disc
        // (a track 2 of a Neo Geo CD whose `.wav` hash equals its stored frames
        // behind a WAV header). Only the file form is taken; the whole-disc
        // hash is left out, as a single image would include that pregap.
        let unstored_pregap_audio = fact.track_type == "AUDIO"
            && fact.postgap.unwrap_or(0) == 0
            && fact.pregap.unwrap_or(0) > 0
            && !stored_pregap
            && start + extent <= total_units;
        plan.push((
            track,
            start,
            frames,
            hashed,
            cooked_only || unstored_pregap_audio,
            unstored_pregap_audio,
        ));
        start += extent.next_multiple_of(CD_TRACK_PADDING_FRAMES);
    }
    if start != total_units {
        return Err(ChdRedumpError::LogicalReader(
            "the CHD holds frames that belong to no listed track".into(),
        ));
    }
    let frames_total: u64 = plan
        .iter()
        .filter(|(_, _, _, hashed, cooked_only, _)| *hashed || *cooked_only)
        .map(|(_, _, frames, _, _, _)| frames)
        .sum();

    let frames_per_hunk = hunk_bytes / unit_bytes;
    let mut hunk: Option<(u64, Vec<u8>)> = None;
    let mut compressed = Vec::new();
    let mut frames_done = 0_u64;
    let mut observed = Vec::new();
    // The whole disc as one file: every track in its file form, in order.
    let mut whole = Some(Sha1::new());
    for (mut track, start, frames, hashed, cooked_only, unstored_pregap_audio) in plan {
        if (!hashed && !cooked_only) || unstored_pregap_audio {
            whole = None;
        }
        if hashed || cooked_only {
            let audio = track.track_type == "AUDIO";
            let (mut crc, mut md5, mut sha1) = (Crc32::new(), Md5::new(), Sha1::new());
            // The same sectors as the file a catalogue of files lists.
            let mut file = Sha1::new();
            let mut file_ok = true;
            if audio {
                file.update(wav_header(frames * CD_SECTOR_BYTES as u64));
            }
            let mut sector = [0_u8; CD_SECTOR_BYTES];
            for frame in start..start + frames {
                let index = frame / frames_per_hunk;
                if hunk.as_ref().is_none_or(|(at, _)| *at != index) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ChdRedumpError::Cancelled);
                    }
                    let mut output = chd.get_hunksized_buffer();
                    let decoded = chd
                        .hunk(index as u32)
                        .and_then(|mut it| it.read_hunk_in(&mut compressed, &mut output))
                        .map_err(|error| ChdRedumpError::Block(format!("{error:?}")))?;
                    if decoded != output.len() {
                        return Err(ChdRedumpError::LogicalReader(
                            "a CHD hunk decoded short".into(),
                        ));
                    }
                    hunk = Some((index, output));
                    progress(ChdVerifyProgress {
                        frames_done,
                        frames_total,
                    });
                }
                let bytes = &hunk.as_ref().expect("decoded above").1;
                let at = ((frame % frames_per_hunk) * unit_bytes) as usize;
                sector.copy_from_slice(&bytes[at..at + CD_SECTOR_BYTES]);
                if audio {
                    sector.chunks_exact_mut(2).for_each(<[u8]>::reverse);
                }
                if hashed {
                    crc.update(&sector);
                    md5.update(sector);
                    sha1.update(sector);
                }
                match track.track_type.as_str() {
                    "AUDIO" => {
                        file.update(sector);
                        if let Some(whole) = whole.as_mut() {
                            whole.update(sector);
                        }
                    }
                    // A mode 1 sector: sync, header (mode byte 1), 2048 bytes.
                    "MODE1_RAW" if sector[15] == 1 => {
                        file.update(&sector[16..16 + 2048]);
                        if let Some(whole) = whole.as_mut() {
                            whole.update(sector);
                        }
                    }
                    // A raw sector whose header does not say mode 1 (a
                    // hand-made or damaged image, or mode 2): its cooked form
                    // is not known, but a catalogue of whole raw `.bin` files
                    // lists exactly these 2352 bytes.
                    "MODE1_RAW" | "MODE2_RAW" => {
                        file_ok = false;
                        if let Some(whole) = whole.as_mut() {
                            whole.update(sector);
                        }
                    }
                    "MODE1" => {
                        file.update(&sector[..2048]);
                        if let Some(whole) = whole.as_mut() {
                            whole.update(&sector[..2048]);
                        }
                    }
                    _ => {
                        file_ok = false;
                        whole = None;
                    }
                }
                frames_done += 1;
            }
            if hashed {
                track.hashes = Some(TrackHashes {
                    crc32: Some(crc.finish_hex()),
                    md5: Some(hex(md5.finalize())),
                    sha1: Some(hex(sha1.finalize())),
                });
            }
            if file_ok {
                track.file_sha1s.push(hex(file.finalize()));
            }
        }
        observed.push(track);
    }
    progress(ChdVerifyProgress {
        frames_done,
        frames_total,
    });
    Ok(ChdRedumpReport {
        tracks: compare_track_sets(expected, &observed),
        specialist_required: false,
        whole_disc_sha1: whole.map(|whole| hex(whole.finalize())),
    })
}

/// The 44-byte header of a PCM WAV file holding `data_bytes` of CD audio
/// (stereo, 44.1 kHz, 16 bit, little endian), as the catalogues' `.wav` files
/// begin.
fn wav_header(data_bytes: u64) -> [u8; 44] {
    let data = data_bytes as u32;
    let mut header = [0_u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(data + 36).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16_u32.to_le_bytes());
    header[20..22].copy_from_slice(&1_u16.to_le_bytes());
    header[22..24].copy_from_slice(&2_u16.to_le_bytes());
    header[24..28].copy_from_slice(&44_100_u32.to_le_bytes());
    header[28..32].copy_from_slice(&176_400_u32.to_le_bytes());
    header[32..34].copy_from_slice(&4_u16.to_le_bytes());
    header[34..36].copy_from_slice(&16_u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data.to_le_bytes());
    header
}

fn observed_from_cdrom(track: &CdromTrackFact) -> ObservedTrack {
    observed_track(
        track.track,
        &track.track_type,
        &track.subtype,
        track.frames,
        track.pregap,
        track.pregap_subtype.as_deref(),
    )
}

fn observed_track(
    number: u32,
    track_type: &str,
    subtype: &str,
    frames: u32,
    pregap: Option<u32>,
    pregap_subtype: Option<&str>,
) -> ObservedTrack {
    let mode = if track_type == "AUDIO" {
        "AUDIO"
    } else {
        track_type
    };
    let form = if track_type.starts_with("MODE2") {
        [subtype, pregap_subtype.unwrap_or("")]
            .into_iter()
            .find(|value| value.to_ascii_uppercase().contains("FORM"))
            .map(str::to_string)
    } else {
        None
    };
    let subchannel = match pregap_subtype.map(str::to_ascii_uppercase).as_deref() {
        // The track's own subchannel data, whatever its pregap has.
        _ if subtype.to_ascii_uppercase().contains("RW") => SubchannelState::Present,
        Some("NONE") => SubchannelState::Absent,
        Some(value) if value.contains("RW") => SubchannelState::Present,
        Some(_) => SubchannelState::Unknown,
        None => SubchannelState::Unavailable,
    };
    ObservedTrack {
        number,
        track_type: track_type.to_string(),
        mode: mode.to_string(),
        form,
        frames,
        pregap,
        subchannel,
        hashes: None,
        file_sha1s: Vec::new(),
        unsupported_reason: None,
    }
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Compare the existing strong single-track CUE/BIN and CHD logical views.
/// Unsupported multi-track, pregap, audio and specialist layouts are refused
/// by the exact fingerprint adapter rather than declared equivalent.
pub fn compare_cue_bin_chd_logical(
    cue: &Path,
    chd: &Path,
) -> Result<TrackVerificationStatus, String> {
    let left = fingerprint_cue_bin_exact(cue).map_err(|error| error.to_string())?;
    let right = fingerprint_chd(chd).map_err(|error| error.to_string())?;
    Ok(
        if compare_optical_fingerprints(&left, &right) == OpticalFingerprintComparison::Equivalent {
            TrackVerificationStatus::Match
        } else {
            TrackVerificationStatus::Mismatch
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(number: u32, mode: &str) -> ExpectedTrack {
        ExpectedTrack {
            number,
            track_type: Some(mode.to_string()),
            mode: Some(mode.to_string()),
            form: None,
            frames: Some(2),
            pregap: Some(0),
            subchannel: SubchannelState::Absent,
            hashes: TrackHashes::default(),
        }
    }

    fn observed(number: u32, mode: &str) -> ObservedTrack {
        ObservedTrack {
            number,
            track_type: mode.to_string(),
            mode: mode.to_string(),
            form: None,
            frames: 2,
            pregap: Some(0),
            subchannel: SubchannelState::Absent,
            hashes: Some(TrackHashes::default()),
            file_sha1s: Vec::new(),
            unsupported_reason: None,
        }
    }

    #[test]
    fn mode1_audio_and_mode2_form1_are_compared_by_structure() {
        for (number, mode) in [(1, "MODE1_RAW"), (2, "AUDIO"), (3, "MODE2_RAW")] {
            let result = compare_track_sets(&[expected(number, mode)], &[observed(number, mode)]);
            assert_eq!(result[0].status, TrackVerificationStatus::Unverified);
        }
    }

    #[test]
    fn mode2_form2_can_be_refused_by_missing_hash_evidence() {
        let mut wanted = expected(1, "MODE2_RAW");
        wanted.form = Some("FORM2".into());
        let mut actual = observed(1, "MODE2_RAW");
        actual.form = Some("FORM2".into());
        actual.hashes = None;
        actual.unsupported_reason =
            Some("MODE2 Form 2 is not supported by the logical reader".into());
        assert_eq!(
            compare_track_sets(&[wanted], &[actual])[0].status,
            TrackVerificationStatus::Unsupported
        );
    }

    #[test]
    fn hash_mismatch_and_missing_extra_tracks_are_explicit() {
        let mut wanted = expected(1, "MODE1_RAW");
        wanted.hashes.sha1 = Some("00".repeat(20));
        let mut actual = observed(1, "MODE1_RAW");
        actual.hashes.as_mut().unwrap().sha1 = Some("11".repeat(20));
        let mut results = compare_track_sets(
            &[wanted, expected(3, "AUDIO")],
            &[actual, observed(2, "AUDIO")],
        );
        results.sort_by_key(|result| result.number);
        assert_eq!(results[0].status, TrackVerificationStatus::Mismatch);
        assert_eq!(results[1].status, TrackVerificationStatus::Incomplete);
        assert_eq!(results[2].status, TrackVerificationStatus::Incomplete);
    }

    #[test]
    fn pregap_unknown_and_subchannel_unavailable_do_not_claim_match() {
        let mut wanted = expected(1, "MODE1_RAW");
        wanted.pregap = Some(150);
        wanted.subchannel = SubchannelState::Present;
        let mut actual = observed(1, "MODE1_RAW");
        actual.pregap = None;
        actual.subchannel = SubchannelState::Unavailable;
        let result = compare_track_sets(&[wanted], &[actual]);
        assert_eq!(result[0].status, TrackVerificationStatus::Mismatch);
    }

    #[test]
    fn same_title_is_not_part_of_logical_matching() {
        let mut left = expected(1, "MODE1_RAW");
        left.hashes.sha1 = Some("00".repeat(20));
        let mut right = observed(1, "MODE1_RAW");
        right.hashes.as_mut().unwrap().sha1 = Some("11".repeat(20));
        assert_eq!(
            compare_track_sets(&[left], &[right])[0].status,
            TrackVerificationStatus::Mismatch
        );
    }

    /// A Redump-style two-track disc (17-frame MODE1/2352 data track, then a
    /// 20-frame audio track whose 10-frame pregap is in its `.bin`), made with
    /// `chdman createcd`; see tests/fixtures/chd_cdrom/README.md.
    fn two_track() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/chd_cdrom/redump-two-track.chd")
    }

    fn redump(number: u32, crc32: &str, md5: &str, sha1: &str) -> ExpectedTrack {
        ExpectedTrack {
            number,
            track_type: None,
            mode: None,
            form: None,
            frames: None,
            pregap: None,
            subchannel: SubchannelState::Unknown,
            hashes: TrackHashes {
                crc32: Some(crc32.into()),
                md5: Some(md5.into()),
                sha1: Some(sha1.into()),
            },
        }
    }

    fn two_track_dat() -> Vec<ExpectedTrack> {
        vec![
            redump(
                1,
                "bf087800",
                "ff5dce1836f6e68e5d6d7e26a325313b",
                "d4328d4793fcda7bec74fc60d1673c4ff690e911",
            ),
            redump(
                2,
                "1f945bd7",
                "cee6d752385d240654bc4b43f8f4d1e5",
                "f069e31530b95e014867af48b14ad8c7f6df0c4a",
            ),
        ]
    }

    #[test]
    fn every_track_of_a_chd_matches_the_bin_redump_hashed() {
        let report = verify_chd_file(&two_track(), &two_track_dat()).unwrap();
        let statuses: Vec<_> = report.tracks.iter().map(|t| t.status).collect();
        assert_eq!(
            statuses,
            [
                TrackVerificationStatus::Match,
                TrackVerificationStatus::Match
            ],
            "{report:?}"
        );
        // The audio track's pregap is part of its frames, as in its .bin.
        assert_eq!(report.tracks[1].observed.as_ref().unwrap().frames, 20);
    }

    #[test]
    fn a_wrong_track_hash_is_a_mismatch_and_a_missing_track_incomplete() {
        let mut dat = two_track_dat();
        dat[1].hashes.sha1 = Some("00".repeat(20));
        let report = verify_chd_file(&two_track(), &dat).unwrap();
        assert_eq!(report.tracks[0].status, TrackVerificationStatus::Match);
        assert_eq!(report.tracks[1].status, TrackVerificationStatus::Mismatch);
        let report = verify_chd_file(&two_track(), &two_track_dat()[..1]).unwrap();
        assert_eq!(report.tracks[1].status, TrackVerificationStatus::Incomplete);
    }

    #[test]
    fn background_verification_reports_progress_and_stops_when_asked() {
        let mut seen = Vec::new();
        verify_chd_file_with(
            &two_track(),
            &two_track_dat(),
            &AtomicBool::new(false),
            &mut |step| seen.push(step),
        )
        .unwrap();
        let last = seen.last().unwrap();
        assert_eq!((last.frames_done, last.frames_total), (37, 37));
        let stopped = verify_chd_file_with(
            &two_track(),
            &two_track_dat(),
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert_eq!(stopped, Err(ChdRedumpError::Cancelled));
    }
    fn gd_rom() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/chd_cdrom/gdrom-synthetic.chd")
    }

    fn gd_rom_dat() -> Vec<ExpectedTrack> {
        vec![
            redump(
                1,
                "82507f3d",
                "e7d5d58042b27889a7c6cf0a34eb2840",
                "69c4aac33aadfada1608766d76df1b9d85eaffdd",
            ),
            redump(
                2,
                "214fb15c",
                "44b514289c6b04fc20c9f758f8094112",
                "3c7e340bd59574399d1c0edd67390199767a8a99",
            ),
            redump(
                3,
                "15e75a2f",
                "35c92270c05f58c378d30407a860999c",
                "8a961cfd46af6d60c6eb708f57223ccdb8100611",
            ),
            redump(
                4,
                "d38ccddf",
                "a552864f8b82f6d5ed08b7a3d525f957",
                "a37af4feba8de09b9db0d5526246ca42a9c51914",
            ),
        ]
    }

    #[test]
    fn every_track_of_a_gd_rom_chd_matches_the_files_redump_hashed() {
        let report = verify_chd_file(&gd_rom(), &gd_rom_dat()).unwrap();
        let statuses: Vec<_> = report.tracks.iter().map(|t| t.status).collect();
        assert_eq!(statuses, [TrackVerificationStatus::Match; 4], "{report:?}");
        // The low-density audio track's zero pad is not part of its file.
        let frames: Vec<_> = report
            .tracks
            .iter()
            .map(|t| t.observed.as_ref().unwrap().frames)
            .collect();
        assert_eq!(frames, [10, 8, 12, 6]);
        assert!(!report.specialist_required);
    }

    #[test]
    fn a_wrong_gd_rom_track_hash_is_a_mismatch_for_that_track_only() {
        let mut dat = gd_rom_dat();
        dat[2].hashes.sha1 = Some("00".repeat(20));
        let report = verify_chd_file(&gd_rom(), &dat).unwrap();
        let statuses: Vec<_> = report.tracks.iter().map(|t| t.status).collect();
        assert_eq!(
            statuses,
            [
                TrackVerificationStatus::Match,
                TrackVerificationStatus::Match,
                TrackVerificationStatus::Mismatch,
                TrackVerificationStatus::Match
            ]
        );
    }

    #[test]
    fn gd_rom_verification_counts_only_track_frames_in_its_progress() {
        let mut seen = Vec::new();
        verify_chd_file_with(
            &gd_rom(),
            &gd_rom_dat(),
            &AtomicBool::new(false),
            &mut |step| seen.push(step),
        )
        .unwrap();
        let last = seen.last().unwrap();
        assert_eq!((last.frames_done, last.frames_total), (36, 36));
    }

    /// A genuine Dreamcast GD-ROM CHD kept privately (not in the repository):
    /// `EMUWIZ_REAL_GDROM_CHD` names a copy of Midway's Greatest Arcade Hits
    /// Volume 2 (USA). Its Track 3 is checked against the hashes Redump's
    /// catalogue lists for it; every one of its 30 tracks must be hashed.
    #[test]
    #[ignore = "needs a genuine GD-ROM CHD copy named by EMUWIZ_REAL_GDROM_CHD"]
    fn a_genuine_gd_rom_chd_track_matches_its_redump_hashes() {
        let Some(path) = std::env::var_os("EMUWIZ_REAL_GDROM_CHD") else {
            panic!("EMUWIZ_REAL_GDROM_CHD is not set");
        };
        let expected = [ExpectedTrack {
            number: 3,
            frames: Some(336_568),
            ..redump(
                3,
                "1393fdf6",
                "19b3dc333d2a0b0c6f2f94698987b35b",
                "edf9f206cd4afd497af487e420df390575f6606e",
            )
        }];
        let report = verify_chd_file(std::path::Path::new(&path), &expected).unwrap();
        assert_eq!(report.tracks.len(), 30, "every track is listed");
        let third = &report.tracks[2];
        assert_eq!(third.status, TrackVerificationStatus::Match, "{third:?}");
        assert!(
            report
                .tracks
                .iter()
                .all(|t| t.observed.as_ref().is_some_and(|o| o.hashes.is_some())),
            "every track was hashed"
        );
    }
}

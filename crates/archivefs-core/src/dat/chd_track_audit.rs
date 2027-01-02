//! A CHD CD image judged against a Redump-style catalogue, track by track.
//!
//! Redump lists a disc as one `.bin` per track (plus a `.cue`). A CHD holds
//! the same sectors, so [`crate::chd_redump`] hashes each of its tracks as
//! Redump hashed the `.bin`. A disc is identified only when every track of
//! one catalogue entry matches and the CHD has no track that entry lacks;
//! the `.cue` itself is text a CHD does not keep, so it is not compared.
//!
//! The saved hashes are those of the `.chd` file itself, so later freshness
//! checks compare like with like; the fingerprint is taken before reading
//! and checked again afterwards, so a file that changed meanwhile is not
//! described.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use crate::chd_redump::{
    ChdRedumpError, ExpectedTrack, ObservedTrack, SubchannelState, TrackHashes,
    TrackVerificationStatus, compare_track_sets, verify_open_chd_with,
};
use crate::dat::audit::{AuditVerdict, DumpStatus};
use crate::dat::index::DatIndex;
use crate::dat::model::DatGameEntry;
use crate::dat::sources::audit_run::AuditedFileHashes;
use crate::identity_source::hashing::{FileFingerprint, HashRefusal, LocalHashes, hash_file};
use crate::safe_read::{SafeFile, TrustedRoots, open_bounded_read};

/// The saved reason when a disc matches a catalogue entry that marks a track as
/// a bad dump or not dumped. Read back by [`crate::dat::title_choice::no_choice_kind`].
pub(crate) const TRACK_BAD_DUMP: &str =
    "The disc matches a catalogue entry that marks a track as a bad dump or not dumped";
/// The saved reason when only the first track matches a catalogue disc.
pub(crate) const FIRST_TRACK_ONLY: &str =
    "The first track matches a catalogue disc, but the disc's other tracks do not";

/// What the identity says the match rests on: every track's SHA-1.
pub const TRACK_SHA1: &str = "track-sha1";

/// The judgement of one CHD, and the `.chd` file's own hashes when it was
/// read completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChdTrackAudit {
    pub verdict: AuditVerdict,
    pub hashes: Option<AuditedFileHashes>,
    /// Reading it failed in a way that can pass: nothing is known of it.
    pub not_read: bool,
}

/// The check was stopped; nothing about the file is concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

/// A CHD read completely: the `.chd` file's hashes and every track's.
type Read = (LocalHashes, Vec<ObservedTrack>, Option<String>);

/// Recent complete reads, so screening one disc against several Redump
/// catalogues in a run decodes it once. A read is reused only for the same
/// file object, size and change times; a save never reuses one.
static RECENT: Mutex<Vec<Read>> = Mutex::new(Vec::new());
/// Discs this run found no tracks to compare in, by the file as it was then.
/// A disc that cannot be decoded gives nothing to keep, so without this each
/// of a system's catalogues (28 for Dreamcast) read the whole file again to
/// find the same thing: 15 GB for one 0.8 GB disc. Only the file as it is
/// (identity, size, change times) is skipped; a changed file is read again.
static UNREADABLE: Mutex<Vec<(FileFingerprint, NoDisc)>> = Mutex::new(Vec::new());

/// Why a file gave no tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoDisc {
    /// What it holds cannot be decoded.
    Unreadable,
    /// A kind EmuWiz does not read; no fault of the file.
    NotSupported,
}

pub(crate) fn known_unreadable(path: &Path) -> Option<NoDisc> {
    let now = FileFingerprint::observe(path)?;
    let list = UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    list.iter()
        .find(|(seen, _)| *seen == now)
        .map(|(_, why)| *why)
}

fn note_unreadable(fingerprint: &FileFingerprint, why: NoDisc) {
    let mut list = UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    list.retain(|(seen, _)| seen.path != fingerprint.path);
    if list.len() == RECENT_READS {
        list.remove(0);
    }
    list.push((fingerprint.clone(), why));
}

/// A read keeps only hashes (a few hundred bytes), so the list is long enough
/// for a whole system's discs: a disc is then decoded once however many
/// catalogues screen it, not once per catalogue.
const RECENT_READS: usize = 4096;

/// What earlier runs read, kept beside the audit's other hash cache. Never
/// opened by a test build (a test must not touch the real data folder).
static KEPT: Mutex<
    Option<(
        super::chd_evidence_cache::ChdEvidenceCache,
        std::time::Instant,
    )>,
> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// A test's own store, for its own thread.
    pub(crate) static KEPT_FOR_TEST: RefCell<Option<super::chd_evidence_cache::ChdEvidenceCache>> =
        const { RefCell::new(None) };
}

/// The kept reads, opened on first use; saved afterwards when `f` says so and
/// the last save is not moments ago.
fn with_kept<T>(
    changes: bool,
    f: impl FnOnce(&mut super::chd_evidence_cache::ChdEvidenceCache) -> T,
) -> T {
    #[cfg(test)]
    if KEPT_FOR_TEST.with_borrow(Option::is_some) {
        return KEPT_FOR_TEST.with_borrow_mut(|kept| f(kept.as_mut().unwrap()));
    }
    let mut kept = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (cache, last_save) = kept.get_or_insert_with(|| {
        let cache = if cfg!(test) {
            super::chd_evidence_cache::ChdEvidenceCache::disabled()
        } else {
            crate::app_dirs::data_dir()
                .map(|root| {
                    super::chd_evidence_cache::ChdEvidenceCache::at(
                        root.join("audit-cache").join("chd-evidence.jsonl"),
                    )
                })
                .unwrap_or_default()
        };
        (cache, std::time::Instant::now())
    });
    let result = f(cache);
    if changes && last_save.elapsed() >= std::time::Duration::from_secs(2) {
        cache.save();
        *last_save = std::time::Instant::now();
    }
    result
}

fn kept_lookup(path: &Path) -> Option<Read> {
    with_kept(false, |kept| kept.lookup(path))
}

thread_local! {
    /// While a person's own read runs: the discs it has read so far.
    static AFRESH: RefCell<Option<HashSet<PathBuf>>> = const { RefCell::new(None) };
}

/// While this is alive, this thread reads every disc it audits once more, and
/// neither a read of an earlier run nor a recent one stands in for it: a
/// person asked for the file to be read. All the lists of that run then share
/// the one fresh read, which also replaces what was kept.
pub struct ReadingAfresh {
    began_here: bool,
}

impl ReadingAfresh {
    pub fn begin() -> Self {
        Self {
            began_here: AFRESH.with_borrow_mut(|read| {
                let began_here = read.is_none();
                read.get_or_insert_default();
                began_here
            }),
        }
    }
}

impl Drop for ReadingAfresh {
    fn drop(&mut self) {
        if self.began_here {
            AFRESH.with_borrow_mut(|read| *read = None);
        }
    }
}

/// How far earlier reads of a disc may be used for this audit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Earlier {
    Usual,
    /// A person asked for a read and this disc has not had it yet.
    None,
    /// It has: that read serves every further list.
    ThisRuns,
}

fn earlier_reads(path: &Path) -> Earlier {
    AFRESH.with_borrow(|read| match read {
        None => Earlier::Usual,
        Some(read) if read.contains(path) => Earlier::ThisRuns,
        Some(_) => Earlier::None,
    })
}

/// The fresh read of `path` was made: the run's further lists share it.
fn read_afresh(path: &Path) {
    AFRESH.with_borrow_mut(|read| {
        if let Some(read) = read {
            read.insert(path.to_path_buf());
        }
    });
}

fn forget_reads(path: &Path) {
    RECENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|(hashes, _, _)| hashes.fingerprint.path != path);
    with_kept(true, |kept| kept.remove(path));
}

/// Why a CHD cannot be compared with a catalogue of raw tracks, in plain
/// words, from what was read of it before. `None`: nothing was kept for the
/// file as it is now, or every track could be compared.
pub fn comparison_cause(path: &Path) -> Option<String> {
    let (_, tracks, _) = kept_lookup(path)?;
    cause_of_tracks(&tracks)
}

/// The plain cause for the first track that cannot be compared.
fn cause_of_tracks(tracks: &[ObservedTrack]) -> Option<String> {
    let raw = tracks
        .iter()
        .find_map(|track| track.unsupported_reason.as_deref())?;
    Some(if raw.contains("without the raw sectors") {
        "this CHD stores the data track without the raw sectors a Redump list hashes".to_string()
    } else if raw.contains("does not hold track") && raw.contains("pregap") {
        "this CHD does not store the pregap that a Redump list's track includes".to_string()
    } else if raw.contains("postgap") {
        "this CHD records a postgap that cannot be compared with a Redump list".to_string()
    } else {
        format!("this CHD cannot be compared with the lists installed for its system ({raw})")
    })
}

fn kept_insert(read: &Read) {
    with_kept(true, |kept| kept.insert(read));
}

/// Writes any read not yet saved. Called when a run ends.
pub fn save_kept_reads() {
    let mut kept = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((cache, _)) = kept.as_mut() {
        cache.save();
    }
}

/// Test-only record of every complete read, to prove a disc is read once.
#[cfg(test)]
pub(crate) static DECODED: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Judge `path` against one catalogue. `reuse` allows a recent complete read
/// of the same unchanged file (screening). Whatever `reuse` says, a read kept
/// by an earlier run of the very same file serves too, also for a save; only
/// while [`ReadingAfresh`] is alive is the disc read.
pub fn audit_chd_tracks(
    path: &Path,
    trusted: &TrustedRoots,
    games: &[DatGameEntry],
    index: &DatIndex,
    cancel: &AtomicBool,
    reuse: bool,
) -> Result<ChdTrackAudit, Cancelled> {
    audit_chd(path, trusted, games, index, cancel, reuse, Listing::Tracks)
}

/// Judge `path` against a catalogue that lists a disc as the files a person
/// would hold (`.iso`, `.img`, `.bin`, `.wav`), as TOSEC does. The CHD's
/// sectors are turned into those files' bytes while they are read once, and a
/// disc matches only when every file of one catalogue entry equals a track of
/// the disc (or the whole image), with nothing left over on either side.
pub fn audit_chd_files(
    path: &Path,
    trusted: &TrustedRoots,
    games: &[DatGameEntry],
    index: &DatIndex,
    cancel: &AtomicBool,
    reuse: bool,
) -> Result<ChdTrackAudit, Cancelled> {
    audit_chd(path, trusted, games, index, cancel, reuse, Listing::Files)
}

/// How a catalogue lists a disc.
#[derive(Clone, Copy)]
enum Listing {
    /// One `.bin` a track, as Redump.
    Tracks,
    /// The files a person holds, as TOSEC.
    Files,
}

/// A disc's file that calls back after every read of it.
struct Between<'a>(std::fs::File, &'a mut dyn FnMut());

impl std::io::Read for Between<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.0.read(buffer);
        (self.1)();
        read
    }
}

impl std::io::Seek for Between<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

/// Every track of the disc in `file`, and the disc as one image. An `.rvz`
/// holds a GameCube disc, which is one track and the whole disc at once.
fn disc_of(
    path: &Path,
    file: std::fs::File,
    cancel: &AtomicBool,
    between: &mut dyn FnMut(),
) -> Result<(Vec<ObservedTrack>, Option<String>), ChdRedumpError> {
    use super::rvz_disc::{RvzRefusal, is_rvz, read_gamecube_disc};
    if is_rvz(path) {
        return match read_gamecube_disc(&mut Between(file, between), cancel) {
            Ok(disc) => {
                let whole = disc.file_sha1s.first().cloned();
                Ok((vec![disc], whole))
            }
            Err(RvzRefusal::Cancelled) => Err(ChdRedumpError::Cancelled),
            Err(RvzRefusal::Storage(why)) => {
                log::info!("the storage failed while an .rvz file was read: {why}");
                Err(ChdRedumpError::Io(why))
            }
            Err(RvzRefusal::NotSupported(what)) => {
                log::info!("a kind of .rvz file EmuWiz does not read: {what}");
                Err(ChdRedumpError::SpecialistBackendRequired)
            }
            Err(RvzRefusal::NotRead(why)) => {
                log::info!("an .rvz file was not read as a GameCube disc: {why}");
                Err(ChdRedumpError::LogicalReader(why))
            }
        };
    }
    let report = verify_open_chd_with(file, &[], cancel, &mut |_| between())?;
    let tracks = report.tracks.into_iter();
    Ok((
        tracks.filter_map(|track| track.observed).collect(),
        report.whole_disc_sha1,
    ))
}

fn audit_chd(
    path: &Path,
    trusted: &TrustedRoots,
    games: &[DatGameEntry],
    index: &DatIndex,
    cancel: &AtomicBool,
    reuse: bool,
    listing: Listing,
) -> Result<ChdTrackAudit, Cancelled> {
    let unread = |verdict| {
        Ok(ChdTrackAudit {
            verdict,
            hashes: None,
            not_read: false,
        })
    };
    // Not a word about the disc: it is read again later.
    let not_read = || {
        Ok(ChdTrackAudit {
            verdict: AuditVerdict::NoUsableEvidence,
            hashes: None,
            not_read: true,
        })
    };
    // Every read, a remembered one too, goes through this run's read policy
    // (which may refuse a symlink an earlier run was allowed to follow), and
    // the handle it gives must be the object the hashes describe.
    let open_as = |fingerprint: &FileFingerprint| {
        open_bounded_read(path, trusted)
            .ok()
            .map(SafeFile::into_file)
            .filter(|file| fingerprint.describes_open(file))
    };
    let earlier = earlier_reads(path);
    let find_recent = || {
        (earlier == Earlier::ThisRuns || (reuse && earlier == Earlier::Usual))
            .then(|| FileFingerprint::observe(path))
            .flatten()
            .and_then(|now| {
                let recent = RECENT
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                recent
                    .iter()
                    .find(|(hashes, _, _)| hashes.fingerprint == now)
                    .cloned()
            })
            .filter(|(hashes, _, _)| open_as(&hashes.fingerprint).is_some())
    };
    let mut recent = find_recent();
    // An earlier run's read of the same unchanged file serves a save too: it
    // is trusted exactly as far as the fingerprint check below allows.
    if recent.is_none() && earlier != Earlier::None {
        recent = kept_lookup(path).filter(|(hashes, _, _)| open_as(&hashes.fingerprint).is_some());
    }
    if recent.is_none() && earlier != Earlier::None && known_unreadable(path).is_some() {
        return unread(AuditVerdict::NoUsableEvidence);
    }
    // Only one heavy read per drive at a time. A reader that waited re-checks
    // for a read another thread finished meanwhile, so a disc two threads
    // want is decoded once.
    let mut gate = None;
    if recent.is_none() {
        gate = Some(crate::drive_gate::acquire(path, cancel).ok_or(Cancelled)?);
        recent = find_recent();
    }
    let (container, observed, whole_disc) = match recent {
        Some(read) => read,
        None => {
            #[cfg(test)]
            DECODED
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(path.to_path_buf());
            let container = match hash_file(path, trusted, Some(cancel)) {
                Ok(hashes) => hashes,
                Err(HashRefusal::Cancelled) => return Err(Cancelled),
                Err(_) => return not_read(),
            };
            // Decode from a handle that is the very object hashed above, so a
            // path that briefly led elsewhere cannot lend another file's
            // tracks to these hashes.
            let Some(file) = open_as(&container.fingerprint) else {
                return unread(AuditVerdict::NoUsableEvidence);
            };
            let advised = file.try_clone().ok();
            // A second read: in an archive mount it can go wrong although the
            // first was right. The CHD's own checksum of each block shows it.
            let member = crate::identity_source::mounted_reads::member_at(path, Some(cancel));
            let mut turn = match &member {
                Some(member) => Some(member.wait_for_turn(Some(cancel)).ok_or(Cancelled)?),
                None => None,
            };
            let decoded = disc_of(path, file, cancel, &mut || {
                if let Some(turn) = &mut turn {
                    turn.let_a_page_read(Some(cancel));
                }
            });
            drop(turn);
            if let Some(advised) = &advised {
                crate::identity_source::hashing::drop_cached_pages(
                    advised,
                    container.fingerprint.size_bytes,
                );
            }
            let (observed, whole_disc) = match decoded {
                Ok(disc) => disc,
                Err(ChdRedumpError::Cancelled) => return Err(Cancelled),
                // Its archive gave these bytes wrongly, or may have: the
                // first read was right, so this is no word about the disc.
                Err(ChdRedumpError::Block(_) | ChdRedumpError::Io(_)) if member.is_some() => {
                    return not_read();
                }
                Err(ChdRedumpError::LogicalReader(_))
                    if member.is_some() && super::rvz_disc::is_rvz(path) =>
                {
                    return not_read();
                }
                // The storage failed: nothing is known about the disc, and
                // the next check reads it again.
                Err(ChdRedumpError::Io(_)) => return unread(AuditVerdict::NoUsableEvidence),
                Err(error) => {
                    let why = match error {
                        ChdRedumpError::SpecialistBackendRequired => NoDisc::NotSupported,
                        _ => NoDisc::Unreadable,
                    };
                    note_unreadable(&container.fingerprint, why);
                    if earlier == Earlier::None {
                        // What was kept says something this read does not bear
                        // out.
                        forget_reads(path);
                        read_afresh(path);
                    }
                    return unread(AuditVerdict::NoUsableEvidence);
                }
            };
            if FileFingerprint::observe(path).as_ref() != Some(&container.fingerprint) {
                return unread(AuditVerdict::NoUsableEvidence);
            }
            read_afresh(path);
            let mut recent = RECENT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            recent.retain(|(hashes, _, _)| hashes.fingerprint.path != container.fingerprint.path);
            if recent.len() == RECENT_READS {
                recent.remove(0);
            }
            recent.push((container.clone(), observed.clone(), whole_disc.clone()));
            drop(recent);
            kept_insert(&(container.clone(), observed.clone(), whole_disc.clone()));
            (container, observed, whole_disc)
        }
    };
    drop(gate);
    let hashes = Some(AuditedFileHashes {
        fingerprint: Some(container.fingerprint.clone()),
        size_bytes: Some(container.fingerprint.size_bytes),
        crc32: Some(container.crc32.clone()),
        md5: Some(container.md5.clone()),
        sha1: Some(container.sha1.clone()),
        ..AuditedFileHashes::default()
    });
    let verdict = match listing {
        Listing::Tracks => judge(&observed, games, index),
        Listing::Files => judge_files(&observed, whole_disc.as_deref(), games, index),
    };
    Ok(ChdTrackAudit {
        verdict,
        hashes,
        not_read: false,
    })
}

/// Whether a catalogue lists discs as the files a person holds (a `.cue`,
/// `.iso`, `.img`, `.bin` or `.wav` among its entries), so a CHD can be compared with
/// it by [`audit_chd_files`].
pub fn lists_disc_files(games: &[DatGameEntry]) -> bool {
    games.iter().any(|game| {
        game.roms.iter().any(|rom| {
            Path::new(&rom.name).extension().is_some_and(|extension| {
                ["cue", "ccd", "mds", "iso", "img", "bin", "wav"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            })
        })
    })
}

/// Text and sidecar files a catalogue of files lists beside a disc's own
/// data: not part of the sectors, so not compared (a CHD keeps no cue sheet).
const SIDECAR_EXTENSIONS: &[&str] = &[
    "cue", "ccd", "sub", "mds", "toc", "sbi", "lsd", "txt", "nfo", "xml", "jpg", "png", "pdf",
    "diz", "m3u",
];

/// The files of a catalogue entry that hold the disc's own sectors.
fn disc_files(game: &DatGameEntry) -> Vec<&crate::dat::model::DatRomEntry> {
    game.roms
        .iter()
        .filter(|rom| {
            !Path::new(&rom.name).extension().is_some_and(|extension| {
                SIDECAR_EXTENSIONS
                    .iter()
                    .any(|side| extension.eq_ignore_ascii_case(side))
            })
        })
        .collect()
}

/// Whether the entry's files and the disc's tracks pair off one to one, each
/// file's SHA-1 equal to the file form of exactly one track, none left.
fn tracks_pair_with_files(
    files: &[&crate::dat::model::DatRomEntry],
    observed: &[ObservedTrack],
) -> bool {
    if files.len() != observed.len() {
        return false;
    }
    let wanted: Vec<Option<&str>> = files.iter().map(|rom| rom.sha1.as_deref()).collect();
    if wanted.iter().any(Option::is_none) {
        return false;
    }
    // Which tracks each file could be (at most 99 of each: a plain search).
    let fits: Vec<Vec<usize>> = wanted
        .iter()
        .map(|sha1| {
            let sha1 = sha1.unwrap_or_default();
            observed
                .iter()
                .enumerate()
                .filter(|(_, track)| {
                    track
                        .file_sha1s
                        .iter()
                        .any(|own| own.eq_ignore_ascii_case(sha1))
                        || track
                            .hashes
                            .as_ref()
                            .and_then(|hashes| hashes.sha1.as_deref())
                            .is_some_and(|own| own.eq_ignore_ascii_case(sha1))
                })
                .map(|(at, _)| at)
                .collect()
        })
        .collect();
    fn assign(
        file: usize,
        fits: &[Vec<usize>],
        taken: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for &track in &fits[file] {
            if std::mem::replace(&mut seen[track], true) {
                continue;
            }
            if taken[track].is_none_or(|other| assign(other, fits, taken, seen)) {
                taken[track] = Some(file);
                return true;
            }
        }
        false
    }
    let mut taken = vec![None; observed.len()];
    (0..files.len()).all(|file| assign(file, &fits, &mut taken, &mut vec![false; observed.len()]))
}

/// A disc against a catalogue of the files a person holds. Strict: every file
/// of one entry must equal a track of this disc (or be the whole image), and
/// the disc must have no track the entry lacks. A disc that only partly
/// agrees is `Ambiguous`, never named.
fn judge_files(
    observed: &[ObservedTrack],
    whole_disc: Option<&str>,
    games: &[DatGameEntry],
    index: &DatIndex,
) -> AuditVerdict {
    let tracks_known =
        !observed.is_empty() && observed.iter().all(|track| !track.file_sha1s.is_empty());
    if !tracks_known && whole_disc.is_none() {
        return AuditVerdict::NoUsableEvidence;
    }
    let mut candidates: Vec<usize> = Vec::new();
    let mut hashes: Vec<&str> = whole_disc.into_iter().collect();
    for track in observed {
        hashes.extend(track.file_sha1s.iter().map(String::as_str));
        hashes.extend(
            track
                .hashes
                .iter()
                .filter_map(|hashes| hashes.sha1.as_deref()),
        );
    }
    for sha1 in hashes {
        candidates.extend(index.lookup_sha1(sha1).iter().map(|rom| rom.game_index));
    }
    candidates.sort_unstable();
    candidates.dedup();
    if candidates.is_empty() {
        return AuditVerdict::NotInDat;
    }
    let (verifiable, flagged): (Vec<&DatGameEntry>, Vec<&DatGameEntry>) = candidates
        .iter()
        .filter_map(|at| games.get(*at))
        .partition(|game| {
            disc_files(game)
                .iter()
                .all(|rom| DumpStatus::of(rom.status.as_deref()).is_verifiable())
        });
    let matched: Vec<&DatGameEntry> = verifiable
        .into_iter()
        .filter(|game| {
            let files = disc_files(game);
            let whole = files.len() == 1
                && whole_disc.is_some_and(|whole| {
                    files[0]
                        .sha1
                        .as_deref()
                        .is_some_and(|sha1| sha1.eq_ignore_ascii_case(whole))
                });
            !files.is_empty()
                && (whole || (tracks_known && tracks_pair_with_files(&files, observed)))
        })
        .collect();
    match matched.as_slice() {
        [] if !flagged.is_empty() => AuditVerdict::Ambiguous {
            detail: TRACK_BAD_DUMP.into(),
        },
        [] => AuditVerdict::Ambiguous {
            detail: FIRST_TRACK_ONLY.into(),
        },
        [game] => AuditVerdict::Exact {
            game_name: game.name.clone(),
            rom_name: disc_files(game)
                .first()
                .map(|rom| rom.name.clone())
                .unwrap_or_default(),
            algorithm: TRACK_SHA1,
        },
        several => AuditVerdict::ExactMultipleCandidates {
            algorithm: TRACK_SHA1,
            count: several.len(),
            game_names: several.iter().map(|game| game.name.clone()).collect(),
        },
    }
}

fn judge(observed: &[ObservedTrack], games: &[DatGameEntry], index: &DatIndex) -> AuditVerdict {
    if observed.is_empty() || observed.iter().any(|track| track.hashes.is_none()) {
        // A track the CHD does not hold raw cannot be compared; neither a
        // match nor a "not in the catalogue" is known.
        return AuditVerdict::NoUsableEvidence;
    }
    let first = observed
        .iter()
        .min_by_key(|track| track.number)
        .and_then(|track| track.hashes.as_ref())
        .and_then(|hashes| hashes.sha1.as_deref())
        .unwrap_or_default();
    let mut candidates: Vec<usize> = index
        .lookup_sha1(first)
        .iter()
        .map(|rom| rom.game_index)
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    if candidates.is_empty() {
        return AuditVerdict::NotInDat;
    }
    // A disc whose catalogue entry marks any track as a bad dump or never
    // dumped is not the game, whatever its hashes say.
    let (verifiable, flagged): (Vec<&DatGameEntry>, Vec<&DatGameEntry>) = candidates
        .iter()
        .filter_map(|at| games.get(*at))
        .partition(|game| {
            track_roms(game).all(|rom| DumpStatus::of(rom.status.as_deref()).is_verifiable())
        });
    let matched: Vec<&DatGameEntry> = verifiable
        .into_iter()
        .filter(|game| {
            let expected = expected_tracks(game);
            // Every track must be judged by SHA-1, as the identity says.
            !expected.is_empty()
                && expected.iter().all(|track| track.hashes.sha1.is_some())
                && compare_track_sets(&expected, observed)
                    .iter()
                    .all(|track| track.status == TrackVerificationStatus::Match)
        })
        .collect();
    match matched.as_slice() {
        [] if !flagged.is_empty() => AuditVerdict::Ambiguous {
            detail: TRACK_BAD_DUMP.into(),
        },
        [] => AuditVerdict::Ambiguous {
            detail: FIRST_TRACK_ONLY.into(),
        },
        [game] => AuditVerdict::Exact {
            game_name: game.name.clone(),
            rom_name: track_roms(game)
                .next()
                .map(|rom| rom.name.clone())
                .unwrap_or_default(),
            algorithm: TRACK_SHA1,
        },
        several => AuditVerdict::ExactMultipleCandidates {
            algorithm: TRACK_SHA1,
            count: several.len(),
            game_names: several.iter().map(|game| game.name.clone()).collect(),
        },
    }
}

/// A disc's track files: Redump lists a CD's tracks as `.bin` and a
/// Dreamcast GD-ROM's as `.bin` (data) and `.raw` (audio).
fn track_roms(game: &DatGameEntry) -> impl Iterator<Item = &crate::dat::model::DatRomEntry> {
    game.roms.iter().filter(|rom| {
        Path::new(&rom.name).extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bin") || extension.eq_ignore_ascii_case("raw")
        })
    })
}

/// The number in a track file's "(Track N)" name, as Redump writes it
/// ("Track 3", "Track 03").
fn track_number_in_name(name: &str) -> Option<u32> {
    let after = name.rsplit_once("Track ")?.1;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|number| *number > 0)
}

/// One expected track per `.bin`/`.raw`. A track is numbered by its file
/// name when every file names one (a GD-ROM's tracks start at 1 but a
/// catalogue may list them in any order); otherwise by the catalogue's
/// order, which is the disc's track order in Redump's catalogues.
fn expected_tracks(game: &DatGameEntry) -> Vec<ExpectedTrack> {
    let roms: Vec<_> = track_roms(game).collect();
    let named: Option<Vec<u32>> = roms
        .iter()
        .map(|rom| track_number_in_name(&rom.name))
        .collect();
    let numbers: Vec<u32> = match named {
        Some(numbers) if distinct(&numbers) => numbers,
        _ => (1..).take(roms.len()).collect(),
    };
    roms.into_iter()
        .zip(numbers)
        .map(|(rom, number)| ExpectedTrack {
            number,
            track_type: None,
            mode: None,
            form: None,
            frames: rom
                .size_bytes
                .filter(|size| size % 2352 == 0)
                .and_then(|size| u32::try_from(size / 2352).ok()),
            pregap: None,
            subchannel: SubchannelState::Unknown,
            hashes: TrackHashes {
                crc32: rom.crc32.as_deref().map(str::to_ascii_lowercase),
                md5: rom.md5.as_deref().map(str::to_ascii_lowercase),
                sha1: rom.sha1.as_deref().map(str::to_ascii_lowercase),
            },
        })
        .collect()
}

fn distinct(numbers: &[u32]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    numbers.iter().all(|number| seen.insert(*number))
}

#[cfg(test)]
mod cause_tests {
    use super::*;

    fn track(reason: Option<&str>) -> ObservedTrack {
        ObservedTrack {
            number: 1,
            track_type: "MODE1".into(),
            mode: "MODE1".into(),
            form: None,
            frames: 10,
            pregap: None,
            subchannel: SubchannelState::Absent,
            hashes: None,
            file_sha1s: Vec::new(),
            unsupported_reason: reason.map(str::to_string),
        }
    }

    /// A disc that does not decode says nothing when a mounted archive gave
    /// its bytes: it is read again later. Beside it, outside the mount, the
    /// same file is known as unreadable.
    #[test]
    fn a_mounted_rvz_that_does_not_decode_is_not_called_unreadable() {
        use crate::dat::rvz_disc::tests as made_up;
        use crate::identity_source::mounted_reads::{pretend, stored_zip};
        let dir = tempfile::tempdir().unwrap();
        let (view, zip) = (dir.path().join("view"), dir.path().join("discs.zip"));
        std::fs::create_dir(&view).unwrap();
        let whole = made_up::rvz(&made_up::disc(11), &Default::default());
        let cut = &whole[..whole.len() / 2];
        stored_zip(&zip, &[("Whole.rvz", &whole), ("Cut.rvz", cut)]);
        pretend(&view, &zip);
        let dat = dir.path().join("list.dat");
        let text = format!(
            "<datafile><header><name>Discs</name></header><game name=\"Disc\">\
             <rom name=\"Disc.iso\" size=\"1\" sha1=\"{}\"/></game></datafile>",
            "ab".repeat(20)
        );
        std::fs::write(&dat, text).unwrap();
        let limits = crate::dat::limits::DatLimits::default();
        let parsed = crate::dat::parsers::parse_dat_file(&dat, limits).unwrap();
        let index = DatIndex::build(&parsed.dat);
        let audit = |path: &Path, bytes: &[u8]| {
            std::fs::write(path, bytes).unwrap();
            let trusted = TrustedRoots::none();
            audit_chd_tracks(
                path,
                &trusted,
                &parsed.dat.games,
                &index,
                &AtomicBool::new(false),
                false,
            )
            .unwrap_or_else(|_| panic!("nobody stopped it"))
        };
        assert!(!audit(&view.join("Whole.rvz"), &whole).not_read);
        let mounted = view.join("Cut.rvz");
        assert!(audit(&mounted, cut).not_read);
        assert_eq!(known_unreadable(&mounted), None);
        let plain = dir.path().join("Cut.rvz");
        assert!(!audit(&plain, cut).not_read);
        assert!(known_unreadable(&plain).is_some());
    }

    #[test]
    fn a_chd_that_cannot_be_compared_says_why_in_plain_words() {
        assert_eq!(cause_of_tracks(&[track(None)]), None);
        let cooked = cause_of_tracks(&[track(Some(
            "the CHD keeps track 1 as MODE1, without the raw sectors Redump hashes",
        ))])
        .unwrap();
        assert!(cooked.contains("without the raw sectors"), "{cooked}");
        let pregap = cause_of_tracks(&[
            track(None),
            track(Some("the CHD does not hold track 2's pregap")),
        ])
        .unwrap();
        assert!(pregap.contains("pregap"), "{pregap}");
        let other = cause_of_tracks(&[track(Some("the CHD holds odd sectors"))]).unwrap();
        assert!(other.contains("odd sectors"), "{other}");
    }
}

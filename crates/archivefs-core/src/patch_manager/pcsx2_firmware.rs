//! Local PS2 BIOS verification against already-loaded Redump firmware
//! evidence.
//!
//! # Acquisition is not this module's problem
//!
//! Every function here accepts firmware evidence as an already-parsed
//! `&[FirmwareIdentityRecord]` slice (see
//! [`crate::dat::firmware_evidence`]). This module never knows, and never
//! asks, whether that evidence came from a user-local DAT file loaded once
//! at startup or a future managed Redump-updater cache - both would call
//! [`crate::dat::parsers::parse_dat_file`] then
//! [`crate::dat::firmware_evidence::ps2_bios_evidence_from_dat`] and hand
//! the result here. No HTTP happens anywhere in this module.
//!
//! # What makes a BIOS `Verified`
//!
//! Never a filename, a directory name, an extension, or mere readability -
//! see [`Pcsx2BiosVerificationOutcome::Verified`]'s own doc comment. Only an
//! exact match of size, CRC32, MD5, *and* SHA-1 against one authoritative
//! [`FirmwareIdentityRecord`] produces `Verified`; anything else stays
//! `Unknown`, never a fabricated confidence.
//!
//! # Selection, never a filename guess
//!
//! [`resolve_pcsx2_bios`] prefers PCSX2's own `[Filenames] BIOS = ...`
//! configuration key when the profile's already-parsed global config names
//! one (real PCSX2 Qt behavior: that exact file, in the profile's `bios`
//! directory, is what PCSX2 itself will load - never "whichever `.bin` file
//! sorts first"). Only when no such key is configured does this module fall
//! back to enumerating every `.bin` candidate itself, and even then it never
//! silently picks one: a single candidate is used, and among several it
//! only reports `Verified` when *exactly one* of them matches the supplied
//! evidence - see [`Pcsx2BiosVerificationOutcome::Ambiguous`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::dat::firmware_evidence::{
    ComputedFirmwareDigests, FirmwareIdentityRecord, hash_open_firmware_file,
    matching_firmware_records,
};

use super::pcsx2_local::{
    Pcsx2BiosVerification, Pcsx2Config, Pcsx2GameInspection, Pcsx2GameRequest, Pcsx2Profile,
    inspect_pcsx2_config, inspect_pcsx2_game, pcsx2_bios_folder, pcsx2_global_config_path,
};
use bounded::BoundedGate;

pub(crate) mod bounded;
mod flatpak_access;
pub use flatpak_access::{
    FlatpakAccess, flatpak_access_checker, flatpak_app_id_of, flatpak_existing_access,
    flatpak_own_folder,
};

const HASH_CHUNK_BYTES: usize = 256 * 1024;
/// A real PS2 BIOS dump is a few MiB; this is a generous ceiling against a
/// misconfigured `bios` directory pointed at something enormous, not a
/// precise real-world bound.
const MAX_BIOS_HASH_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BIOS_CANDIDATES: usize = 64;

/// One local BIOS file whose bytes exactly match an authoritative
/// [`FirmwareIdentityRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcsx2VerifiedBios {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
    /// The exact matched authoritative record - name, description,
    /// provider, and publishing DAT version are all provenance carried
    /// through from here.
    pub record: FirmwareIdentityRecord,
}

/// The result of verifying (or attempting to verify) one PCSX2 profile's
/// selected BIOS.
// One-shot value returned by value from a single verification call and
// immediately matched; it is never held in a collection, so the ~264-byte
// `Verified` payload is not a memory-footprint concern and boxing it would
// only add indirection to every match arm.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pcsx2BiosVerificationOutcome {
    /// The selected BIOS file exists, is a regular non-symlinked file, was
    /// safely read, and its size/CRC32/MD5/SHA-1 all exactly match one
    /// authoritative record.
    Verified(Pcsx2VerifiedBios),
    /// The selected BIOS file exists, is safely readable, and was hashed -
    /// but no supplied record matches. Never called "corrupt" or "invalid"
    /// merely for being absent from the local evidence.
    Unknown { path: PathBuf },
    /// No BIOS file is selected/present at all (no configured filename
    /// resolves to a real file, and no candidate exists in the `bios`
    /// directory).
    Missing,
    /// The selected BIOS path could not be safely read (I/O failure other
    /// than "not found").
    Unreadable { detail: String },
    /// The selected path exists but is a symlink or not a regular file -
    /// refused before any byte is ever read from it.
    Unsafe { path: PathBuf, detail: String },
    /// More than one `.bin` candidate exists, PCSX2's own configuration
    /// does not select one, and more than one candidate matched a distinct
    /// authoritative record - which one PCSX2 will actually load is not
    /// resolvable from local evidence alone, so this never silently reports
    /// either as `Verified`.
    Ambiguous { detail: String },
}

impl Pcsx2BiosVerificationOutcome {
    /// Projects onto the existing, narrower [`Pcsx2BiosVerification`]
    /// status enum every other PCSX2 readiness/inspection path already
    /// reads. `Unsafe` and `Ambiguous` both map to `Unreadable` (in the
    /// codebase's existing sense of "honest uncertainty, not a proven
    /// failure" - see `resolve_pcsx2_native_launch_binding`'s own
    /// precedent) rather than to `Missing`, since a real file genuinely
    /// exists in both cases; `Unknown` maps to `PresentUnverified` for the
    /// same reason it always has.
    pub fn as_legacy_state(&self) -> Pcsx2BiosVerification {
        match self {
            Self::Verified(_) => Pcsx2BiosVerification::Verified,
            Self::Unknown { .. } => Pcsx2BiosVerification::PresentUnverified,
            Self::Missing => Pcsx2BiosVerification::Missing,
            Self::Unreadable { .. } | Self::Unsafe { .. } | Self::Ambiguous { .. } => {
                Pcsx2BiosVerification::Unreadable
            }
        }
    }
}

/// Verifies exactly one selected local BIOS path against `evidence`.
///
/// A link is followed, because PCSX2 follows it too (a BIOS folder made of
/// links to files kept one folder up is an ordinary setup). It is opened ONCE,
/// without ever blocking (a pipe or device opens at once and is refused), the
/// kind and size are read from that open handle, and the digests are computed
/// from the same handle, so nothing swapped at the path afterwards can be
/// hashed instead. A dangling link, a link loop, a folder, a device and a pipe
/// are refused as `Unsafe`. Only an exact catalogue match is `Verified`.
fn verify_one_bios_path(
    path: &Path,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosVerificationOutcome {
    use std::os::unix::fs::OpenOptionsExt;
    let named = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Pcsx2BiosVerificationOutcome::Missing;
        }
        Err(error) => {
            return Pcsx2BiosVerificationOutcome::Unreadable {
                detail: error.to_string(),
            };
        }
    };
    let is_link = named.file_type().is_symlink();
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if is_link => {
            return Pcsx2BiosVerificationOutcome::Unsafe {
                path: path.to_path_buf(),
                detail: format!(
                    "BIOS path is a link that does not lead to a readable file ({error})"
                ),
            };
        }
        Err(error) => {
            return Pcsx2BiosVerificationOutcome::Unreadable {
                detail: error.to_string(),
            };
        }
    };
    let opened = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return Pcsx2BiosVerificationOutcome::Unreadable {
                detail: error.to_string(),
            };
        }
    };
    if !opened.is_file() {
        return Pcsx2BiosVerificationOutcome::Unsafe {
            path: path.to_path_buf(),
            detail: if is_link {
                "BIOS path is a link that does not lead to a regular file".to_string()
            } else {
                "BIOS path is not a regular file".to_string()
            },
        };
    }
    let digests: ComputedFirmwareDigests =
        match hash_open_firmware_file(file, MAX_BIOS_HASH_BYTES, HASH_CHUNK_BYTES) {
            Ok(digests) => digests,
            Err(detail) => return Pcsx2BiosVerificationOutcome::Unreadable { detail },
        };
    match matching_firmware_records(&digests, evidence).first() {
        Some(record) => Pcsx2BiosVerificationOutcome::Verified(Pcsx2VerifiedBios {
            path: path.to_path_buf(),
            size_bytes: digests.size_bytes,
            crc32: digests.crc32,
            md5: digests.md5,
            sha1: digests.sha1,
            record: (*record).clone(),
        }),
        None => Pcsx2BiosVerificationOutcome::Unknown {
            path: path.to_path_buf(),
        },
    }
}

/// Every `.bin`-named entry that is, or links to, a regular file directly inside
/// `bios_root` (bounded, sorted for determinism) - candidates only, never a
/// selection.
fn discover_bios_candidates(bios_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(bios_root) else {
        return Vec::new();
    };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
        })
        .filter(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .take(MAX_BIOS_CANDIDATES)
        .collect();
    candidates.sort();
    candidates
}

/// PCSX2's own configured BIOS filename, from an already-parsed
/// `[Filenames] BIOS = ...` key - never guessed from what happens to exist
/// on disk. `Pcsx2Config`'s existing INI parser retains every section/key
/// pair it does not have a dedicated field for as `"section/key"` inside
/// `settings.unknown`, which is where this reads from.
fn configured_bios_filename(global_config: &Pcsx2Config) -> Option<&str> {
    global_config
        .settings
        .unknown
        .get("Filenames/BIOS")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

/// A file PCSX2 itself would try when the configured BIOS is missing: PCSX2's
/// `FindBiosImage` looks at every plain file directly in the folder whose size
/// is between 4 and 8 MiB (it then parses the content, which is not repeated
/// here) and takes the FIRST in the order the folder lists them, an order
/// nothing can predict. EmuWiz therefore counts those files and only names one
/// when there is exactly one.
const PCSX2_MIN_BIOS_BYTES: u64 = 4 * 1024 * 1024;
const PCSX2_MAX_BIOS_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FALLBACK_ENTRIES: usize = 2048;
/// How many BIOS-sized files are looked at, one after the other, for the PS2
/// BIOS marker; the first one that has it is enough.
const MARKER_LOOK_LIMIT: usize = 16;
/// Whether a file's content is what PCSX2 itself reads as a PS2 BIOS: the
/// table of parts has a `RESET` entry (searched for in 16-byte entries, at most
/// 512 * 1024 of them, i.e. up to the 8 MiB BIOS limit) followed by entries up
/// to an empty one that include `ROMVER`. This follows PCSX2's own
/// `LoadBiosVersion` in `pcsx2/ps2/BiosTools.cpp` (read from its master source
/// on 2026-12-23; the installed version is not probed). On the owner's real
/// BIOS folder 77 of 79 BIOS-sized files have it within the first 32 KiB, none
/// only further in. A real BIOS is found at once; only a file that is not a BIOS
/// is read to the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BiosMarker {
    Found,
    Absent,
    /// The file could not be opened or read: nothing is known about it.
    Unreadable,
}

fn has_ps2_bios_marker(path: &Path) -> BiosMarker {
    use std::io::{BufReader, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    const RESET: &[u8; 10] = b"RESET\0\0\0\0\0";
    const ROMVER: &[u8; 10] = b"ROMVER\0\0\0\0";
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    else {
        return BiosMarker::Unreadable;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(PCSX2_MAX_BIOS_BYTES));
    let mut entry = [0u8; 16];
    // A file that ends is simply not a BIOS; any other failure is unknown.
    let mut next = |entry: &mut [u8; 16]| match reader.read_exact(entry) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Err(BiosMarker::Absent),
        Err(_) => Err(BiosMarker::Unreadable),
    };
    let mut found_reset = false;
    for _ in 0..512 * 1024 {
        if let Err(result) = next(&mut entry) {
            return result;
        }
        if &entry[..10] == RESET {
            found_reset = true;
            break;
        }
    }
    if !found_reset {
        return BiosMarker::Absent;
    }
    // The entries from RESET on, until one with an empty name.
    loop {
        if entry[0] == 0 {
            return BiosMarker::Absent;
        }
        if &entry[..10] == ROMVER {
            return BiosMarker::Found;
        }
        if let Err(result) = next(&mut entry) {
            return result;
        }
    }
}
fn fallback_choice(
    bios_root: &Path,
    evidence: &[FirmwareIdentityRecord],
) -> (Pcsx2BiosVerificationOutcome, bool) {
    // (the answer, whether the folder has too many entries to say)
    let too_many = std::cell::Cell::new(false);
    let outcome = fallback_choice_inner(bios_root, evidence, &too_many);
    (outcome, too_many.get())
}

fn fallback_choice_inner(
    bios_root: &Path,
    evidence: &[FirmwareIdentityRecord],
    too_many: &std::cell::Cell<bool>,
) -> Pcsx2BiosVerificationOutcome {
    let entries = match fs::read_dir(bios_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Pcsx2BiosVerificationOutcome::Missing;
        }
        Err(error) => {
            return Pcsx2BiosVerificationOutcome::Unreadable {
                detail: format!("the BIOS folder cannot be read: {error}"),
            };
        }
    };
    let mut candidates = Vec::new();
    let mut seen: Vec<Option<(u64, u64)>> = Vec::new();
    let mut looked = 0usize;
    for entry in entries.flatten() {
        looked += 1;
        if looked > MAX_FALLBACK_ENTRIES {
            too_many.set(true);
            return Pcsx2BiosVerificationOutcome::Ambiguous {
                detail: format!(
                    "the BIOS folder has more than {MAX_FALLBACK_ENTRIES} entries, too many to say which one PCSX2 would pick"
                ),
            };
        }
        let path = entry.path();
        let Ok(link) = fs::symlink_metadata(&path) else {
            continue;
        };
        // PCSX2 follows links when it looks at a size; EmuWiz never verifies a
        // link, but a link PCSX2 could pick still makes the answer uncertain.
        let size = if link.file_type().is_symlink() {
            match fs::metadata(&path) {
                Ok(target) if target.is_file() => target.len(),
                _ => continue,
            }
        } else if link.is_file() {
            link.len()
        } else {
            continue;
        };
        if (PCSX2_MIN_BIOS_BYTES..=PCSX2_MAX_BIOS_BYTES).contains(&size) {
            // A file and a link to it are one BIOS, not two.
            let same = fs::metadata(&path).ok().map(|m| {
                use std::os::unix::fs::MetadataExt;
                (m.dev(), m.ino())
            });
            if same.is_none() || !seen.contains(&same) {
                seen.push(same);
                candidates.push(path);
            }
        }
    }
    // Right size, but is it a BIOS? The first few are looked at; the first with
    // the PS2 BIOS marker is enough to say PCSX2 can pick one.
    let looked_at = candidates.len().min(MARKER_LOOK_LIMIT);
    // Stops at the first file that has the marker; the rest are not read.
    let mut marks = Vec::new();
    for candidate in &candidates[..looked_at] {
        let mark = has_ps2_bios_marker(candidate);
        marks.push(mark);
        if mark == BiosMarker::Found {
            break;
        }
    }
    let confirmed = marks.contains(&BiosMarker::Found);
    if !confirmed && marks.contains(&BiosMarker::Unreadable) {
        // Not "no BIOS": a file that could not be read says nothing.
        return Pcsx2BiosVerificationOutcome::Unreadable {
            detail: "a file in the BIOS folder could not be read, so EmuWiz could not check whether it is a BIOS".into(),
        };
    }
    if !confirmed && !candidates.is_empty() {
        if candidates.len() <= MARKER_LOOK_LIMIT {
            // Every one of them was looked at: none is a BIOS.
            return Pcsx2BiosVerificationOutcome::Missing;
        }
        return Pcsx2BiosVerificationOutcome::Ambiguous {
            detail: format!(
                "EmuWiz could not confirm a BIOS there (none of the first {MARKER_LOOK_LIMIT} of its {} files of BIOS size has the PS2 BIOS marker)",
                candidates.len()
            ),
        };
    }
    match candidates.as_slice() {
        [] => Pcsx2BiosVerificationOutcome::Missing,
        [only] => verify_one_bios_path(only, evidence),
        many => Pcsx2BiosVerificationOutcome::Ambiguous {
            detail: format!(
                "{} files in the BIOS folder are the size of a PS2 BIOS",
                many.len()
            ),
        },
    }
}

/// The selection itself, on the thread that may wait on the storage. Returns
/// the answer and whether PCSX2's own fallback (configured file missing) was
/// the route.
fn resolve_in_folder(
    bios_root: &Path,
    configured: Option<&str>,
    evidence: &[FirmwareIdentityRecord],
) -> Resolved {
    if let Some(name) = configured {
        let wanted = bios_root.join(name);
        return match fs::symlink_metadata(&wanted) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (outcome, too_many) = fallback_choice(bios_root, evidence);
                // The set file is absent. Several BIOS-sized files, or exactly one
                // that is not in the catalogue: PCSX2 starts with one of them
                // itself, and EmuWiz cannot call it verified. (Exactly one that
                // IS in the catalogue is the verified fallback, as before.)
                let picks_itself = match &outcome {
                    Pcsx2BiosVerificationOutcome::Ambiguous { .. } => !too_many,
                    Pcsx2BiosVerificationOutcome::Unknown { .. } => true,
                    _ => false,
                };
                Resolved {
                    outcome,
                    fallback: true,
                    picks_itself,
                }
            }
            _ => Resolved {
                outcome: verify_one_bios_path(&wanted, evidence),
                fallback: false,
                picks_itself: false,
            },
        };
    }

    let candidates = discover_bios_candidates(bios_root);
    let outcome = match candidates.as_slice() {
        [] => Pcsx2BiosVerificationOutcome::Missing,
        [only] => verify_one_bios_path(only, evidence),
        many => {
            let mut verified = Vec::new();
            for candidate in many {
                if let Pcsx2BiosVerificationOutcome::Verified(verified_bios) =
                    verify_one_bios_path(candidate, evidence)
                    // A file and a link to it are one BIOS.
                    && !verified
                        .iter()
                        .any(|seen: &Pcsx2VerifiedBios| seen.sha1 == verified_bios.sha1)
                {
                    verified.push(verified_bios);
                }
            }
            match verified.len() {
                0 => Pcsx2BiosVerificationOutcome::Unknown {
                    path: bios_root.to_path_buf(),
                },
                1 => Pcsx2BiosVerificationOutcome::Verified(
                    verified.into_iter().next().expect("length checked above"),
                ),
                count => Pcsx2BiosVerificationOutcome::Ambiguous {
                    detail: format!(
                        "{count} candidate BIOS files under {} each match a distinct \
                         authoritative record, and PCSX2's own configuration does not select \
                         one",
                        bios_root.display()
                    ),
                },
            }
        }
    };
    let picks_itself = matches!(&outcome, Pcsx2BiosVerificationOutcome::Ambiguous { .. });
    Resolved {
        outcome,
        fallback: false,
        picks_itself,
    }
}

/// What one look at the BIOS folder found.
struct Resolved {
    outcome: Pcsx2BiosVerificationOutcome,
    fallback: bool,
    picks_itself: bool,
}

/// Where the BIOS answer came from, for words the player can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcsx2BiosSelection {
    /// The folder EmuWiz looked in (`[Folders] Bios`, else `bios`).
    pub folder: PathBuf,
    /// The BIOS file name PCSX2 is set to, if any.
    pub configured_name: Option<String>,
    /// The configured file was missing and PCSX2 would choose for itself.
    pub fallback: bool,
    pub outcome: Pcsx2BiosVerificationOutcome,
    /// One line for the details: PCSX2 reads this BIOS folder but cannot write
    /// to it. Worked out where the selection is (on a worker), never while a
    /// page is drawn.
    pub read_only_note: Option<String>,
    /// PCSX2 would pick one of several BIOS files itself (the configured file
    /// is not in the folder, or none is configured). EmuWiz never calls that
    /// verified, but it is not a reason to refuse Play.
    pub picks_itself: bool,
    /// How many other folders the BIOS-sized links in the folder lead into
    /// (only worked out when PCSX2 chooses itself).
    pub link_folders: usize,
    /// How many BIOS-sized files in the folder are links to files elsewhere.
    pub link_files: usize,
    /// How many of those have a name a sandbox grant cannot carry.
    pub link_left_out: usize,
}

/// What was found where EmuWiz looked, for a screen to word its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pcsx2BiosFinding {
    /// The configured (or only) file is there and matches the catalogue.
    Verified,
    /// The configured file is missing; the only BIOS-sized file in the folder
    /// matches the catalogue and PCSX2 will use it.
    VerifiedThroughFallback,
    /// Nothing usable: the configured file, or any BIOS, is not in the folder.
    Missing,
    /// A file is there but is not in the catalogue.
    NotInCatalogue,
    /// The file is a link or not a plain file, so it is never used.
    LinkOrNotAFile,
    /// The folder or file could not be read, or the storage did not answer.
    Unreadable,
    /// The configured file is missing and PCSX2 would pick another itself; or
    /// several files could be picked. EmuWiz cannot say which.
    Pcsx2PicksAnother,
}

/// The card's one line when PCSX2 chooses a BIOS itself.
pub const PCSX2_CHOOSES_WORDS: &str = "PCSX2 will choose a BIOS itself";

/// A path as a person reads it: `a/b/../c` shown as `a/c`. Display only; the
/// real path is never rewritten, because `..` after a link means something else.
fn tidy(path: &Path) -> String {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir
                if parts.last().is_some_and(|last| last != "/" && last != "..") =>
            {
                parts.pop();
            }
            other => parts.push(other.as_os_str().to_os_string()),
        }
    }
    let mut shown = PathBuf::new();
    for part in parts {
        shown.push(part);
    }
    shown.display().to_string()
}

impl Pcsx2BiosSelection {
    /// The state the launch planner is given: PCSX2 choosing for itself is its
    /// own state (never verified, not refused); everything else as before.
    pub fn legacy_state(&self) -> Pcsx2BiosVerification {
        if self.picks_itself {
            Pcsx2BiosVerification::EmulatorChooses
        } else {
            self.outcome.as_legacy_state()
        }
    }

    pub fn finding(&self) -> Pcsx2BiosFinding {
        match &self.outcome {
            Pcsx2BiosVerificationOutcome::Verified(_) if self.fallback => {
                Pcsx2BiosFinding::VerifiedThroughFallback
            }
            Pcsx2BiosVerificationOutcome::Verified(_) => Pcsx2BiosFinding::Verified,
            Pcsx2BiosVerificationOutcome::Unknown { .. } => Pcsx2BiosFinding::NotInCatalogue,
            Pcsx2BiosVerificationOutcome::Missing => Pcsx2BiosFinding::Missing,
            Pcsx2BiosVerificationOutcome::Unreadable { .. } => Pcsx2BiosFinding::Unreadable,
            Pcsx2BiosVerificationOutcome::Unsafe { .. } => Pcsx2BiosFinding::LinkOrNotAFile,
            Pcsx2BiosVerificationOutcome::Ambiguous { .. } => Pcsx2BiosFinding::Pcsx2PicksAnother,
        }
    }

    /// For the words only (never the answer): how many BIOS files in the
    /// folder are links to files elsewhere, counted by the same look the start
    /// uses ([`resolve_link_targets`], behind the gate).
    pub fn count_links(&mut self) {
        if !self.picks_itself {
            return;
        }
        let gate = BoundedGate::new();
        let folder = self.folder.clone();
        let real = gate
            .ask(&lexical_normal(&folder), {
                let folder = folder.clone();
                move || fs::canonicalize(&folder).unwrap_or(folder)
            })
            .unwrap_or(folder);
        if let Some(links) = resolve_link_targets(&gate, &real) {
            self.link_files = links.files.len();
            self.link_left_out = links
                .files
                .iter()
                .filter(|file| !grant_text_is_plain(file))
                .count();
            self.link_folders = links.folders();
        }
    }

    /// When PCSX2 chooses a BIOS itself: the short sentences a Game Details
    /// page shows (which file is set, that PCSX2 picks another, how to choose)
    /// and, apart, the details (folder, how many files, how many are links and
    /// what is opened for them, the read-only note, what EmuWiz did not
    /// verify). Nothing is said twice.
    pub fn choice_words(&self) -> Option<(String, String)> {
        if !self.picks_itself {
            return None;
        }
        let note = match &self.configured_name {
            Some(name) => format!(
                "PCSX2 is set to use \"{name}\", but that file is not in its BIOS folder. PCSX2 will pick another one itself, so the game may run with another region's BIOS. To choose: in PCSX2, Settings > BIOS."
            ),
            None => "PCSX2 has no BIOS chosen. PCSX2 will pick one itself, so the game may run with another region's BIOS. To choose: in PCSX2, Settings > BIOS.".to_string(),
        };
        let mut details = vec![format!("PCSX2's BIOS folder is {}.", tidy(&self.folder))];
        match &self.outcome {
            Pcsx2BiosVerificationOutcome::Ambiguous { detail } => {
                details.push(format!("{}.", detail.trim_end_matches('.')));
            }
            Pcsx2BiosVerificationOutcome::Unknown { path } => details.push(format!(
                "The only BIOS-sized file there is {}, and it is not in the catalogue.",
                tidy(path)
            )),
            _ => {}
        }
        if self.link_files > 0 {
            let mut line = format!(
                "{} of the BIOS files there are links to files in {} other folder{}. Where the sandbox cannot already see them, EmuWiz opens some of those files or their folders read-only for this start.",
                self.link_files,
                self.link_folders,
                if self.link_folders == 1 { "" } else { "s" }
            );
            if self.link_left_out > 0 {
                line.push_str(&format!(
                    " {} of them {} a name a sandbox grant cannot carry, so {} not opened one by one.",
                    self.link_left_out,
                    if self.link_left_out == 1 { "has" } else { "have" },
                    if self.link_left_out == 1 { "it is" } else { "they are" }
                ));
            }
            details.push(line);
        }
        if let Some(note) = &self.read_only_note {
            details.push(note.clone());
        }
        details.push("EmuWiz has not verified which BIOS PCSX2 will use.".to_string());
        Some((note, details.join(" ")))
    }

    /// One sentence for a page: what is wrong and what to do.
    pub fn summary(&self) -> String {
        if self.picks_itself {
            return format!("{PCSX2_CHOOSES_WORDS}.");
        }
        match self.finding() {
            Pcsx2BiosFinding::Verified | Pcsx2BiosFinding::VerifiedThroughFallback => {
                "The PS2 BIOS is ready.".to_string()
            }
            Pcsx2BiosFinding::Pcsx2PicksAnother => match &self.configured_name {
                Some(name) if self.fallback && self.picks_itself => format!(
                    "PCSX2 will choose a BIOS itself: the BIOS it is set to, \"{name}\", is not in its BIOS folder."
                ),
                Some(name) if self.fallback => format!(
                    "PCSX2 is set to the BIOS \"{name}\", which is not in its BIOS folder; choose a BIOS in PCSX2's setup."
                ),
                None if self.picks_itself => {
                    "PCSX2 will choose a BIOS itself: several BIOS files are in its folder and none is chosen."
                        .to_string()
                }
                _ => "PCSX2 has several BIOS files to pick from; choose one in PCSX2's setup."
                    .to_string(),
            },
            Pcsx2BiosFinding::Missing => {
                "No PS2 BIOS was found in PCSX2's BIOS folder; choose one in PCSX2's setup."
                    .to_string()
            }
            Pcsx2BiosFinding::NotInCatalogue => {
                "The PS2 BIOS PCSX2 uses is not in the catalogue, so it is not verified."
                    .to_string()
            }
            Pcsx2BiosFinding::LinkOrNotAFile => {
                "The PS2 BIOS PCSX2 is set to is a link that does not lead to a regular file."
                    .to_string()
            }
            Pcsx2BiosFinding::Unreadable => {
                "PCSX2's BIOS folder could not be read just now.".to_string()
            }
        }
    }

    /// The details under the summary: which file PCSX2 is set to, where EmuWiz looked, what was
    /// found, and what the player can do. Never changes any setting.
    pub fn explain(&self) -> String {
        if let Some((note, details)) = self.choice_words() {
            return format!("{note} {details}");
        }
        let folder = tidy(&self.folder);
        let set_to = match &self.configured_name {
            Some(name) => {
                format!("PCSX2 is set to use the BIOS file \"{name}\" in the folder {folder}.")
            }
            None => format!("PCSX2 has no BIOS file chosen; EmuWiz looked in {folder}."),
        };
        let fix_choose =
            "In PCSX2 choose the BIOS under Settings > BIOS, or put that file in the folder.";
        let found = match &self.outcome {
            Pcsx2BiosVerificationOutcome::Verified(v) if self.fallback => format!(
                "That file is not there, so PCSX2 will use the only BIOS-sized file in the folder, {}, which matches the catalogue.",
                tidy(&v.path)
            ),
            Pcsx2BiosVerificationOutcome::Verified(v) => {
                format!("It is there and matches the catalogue ({}).", tidy(&v.path))
            }
            Pcsx2BiosVerificationOutcome::Unknown { path } if self.fallback => {
                format!(
                    "That file is not in the folder, so PCSX2 will use the only BIOS-sized file there, {}, itself. It is not in the catalogue, so it is not verified. {fix_choose}",
                    tidy(path)
                )
            }
            Pcsx2BiosVerificationOutcome::Unknown { path } => format!(
                "The file {} is there but is not in the catalogue, so it is not verified.",
                tidy(path)
            ),
            Pcsx2BiosVerificationOutcome::Missing if self.configured_name.is_some() => {
                format!(
                    "That file is not in the folder, and nothing else there looks like a BIOS. {fix_choose}"
                )
            }
            Pcsx2BiosVerificationOutcome::Missing => {
                format!("No BIOS file was found there. {fix_choose}")
            }
            Pcsx2BiosVerificationOutcome::Unreadable { detail } => {
                format!("The folder or file could not be read: {detail}.")
            }
            Pcsx2BiosVerificationOutcome::Unsafe { path, detail } => {
                format!(
                    "{} was not used: {detail}. EmuWiz needs it to lead to a regular BIOS file.",
                    tidy(path)
                )
            }
            Pcsx2BiosVerificationOutcome::Ambiguous { detail }
                if self.fallback && self.picks_itself =>
            {
                format!(
                    "That file is not in the folder, so PCSX2 will choose one itself: {detail}. EmuWiz has not verified which one, and with several regional BIOS files the game may run on another region's. {fix_choose}"
                )
            }
            Pcsx2BiosVerificationOutcome::Ambiguous { detail } if self.fallback => format!(
                "That file is not in the folder, so PCSX2 would choose one itself: {detail}. EmuWiz cannot say which, so it is not treated as ready. {fix_choose}"
            ),
            Pcsx2BiosVerificationOutcome::Ambiguous { detail } => format!("{detail}. {fix_choose}"),
        };
        // The note is about a BIOS that will be used: a verified one, or one
        // PCSX2 picks itself; not about a missing or unusable one.
        let used =
            matches!(self.outcome, Pcsx2BiosVerificationOutcome::Verified(_)) || self.picks_itself;
        match &self.read_only_note {
            Some(note) if used => format!("{set_to} {found} {note}"),
            _ => format!("{set_to} {found}"),
        }
    }
}

/// PCSX2's configured BIOS name for one game: the per-game settings layer wins
/// over the global one, as PCSX2 loads it before the BIOS.
fn effective_bios_name(global: &Pcsx2Config, per_game: Option<&Pcsx2Config>) -> Option<String> {
    per_game
        .and_then(configured_bios_filename)
        .or_else(|| configured_bios_filename(global))
        .map(str::to_string)
}

/// Resolves and verifies the BIOS PCSX2 would load from `bios_root`, waiting on
/// the storage only as long as [`BoundedGate`] allows: a BIOS folder on a share
/// that does not answer gives `Unreadable`, never a hang.
fn select_in_folder(
    bios_root: &Path,
    configured: Option<String>,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosSelection {
    select_in_folder_with(&BoundedGate::new(), bios_root, configured, evidence)
}

fn select_in_folder_with(
    gate: &BoundedGate,
    bios_root: &Path,
    configured: Option<String>,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosSelection {
    let folder = bios_root.to_path_buf();
    let (look_root, look_name, look_evidence) =
        (folder.clone(), configured.clone(), evidence.to_vec());
    let answered = gate.ask(&lexical_normal(bios_root), move || {
        resolve_in_folder(&look_root, look_name.as_deref(), &look_evidence)
    });
    let resolved = answered.unwrap_or_else(|| Resolved {
        outcome: Pcsx2BiosVerificationOutcome::Unreadable {
            detail: "a drive did not answer in time, so EmuWiz could not check the BIOS; it will look again in a moment".to_string(),
        },
        fallback: false,
        picks_itself: false,
    });
    Pcsx2BiosSelection {
        folder,
        configured_name: configured,
        fallback: resolved.fallback,
        outcome: resolved.outcome,
        read_only_note: None,
        picks_itself: resolved.picks_itself,
        link_folders: 0,
        link_files: 0,
        link_left_out: 0,
    }
}

/// Resolves and verifies the BIOS a real PCSX2 launch of `profile` would
/// actually load, against `evidence`. Pure/read-only beyond the bounded
/// BIOS-file reads it performs itself; never writes anything, never
/// touches the network.
pub fn resolve_pcsx2_bios(
    bios_root: &Path,
    global_config: &Pcsx2Config,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosVerificationOutcome {
    select_in_folder(
        bios_root,
        configured_bios_filename(global_config).map(str::to_string),
        evidence,
    )
    .outcome
}

/// The same answer with its folder and file name, for a profile and
/// (optionally) a game whose own settings may name another BIOS file.
pub fn select_pcsx2_bios(
    profile: &Pcsx2Profile,
    global_config: &Pcsx2Config,
    per_game: Option<&Pcsx2Config>,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosSelection {
    let mut selection = select_in_folder(
        &pcsx2_bios_folder(&profile.configuration_path, global_config),
        effective_bios_name(global_config, per_game),
        evidence,
    );
    selection.read_only_note = pcsx2_bios_read_only_note(profile, &selection);
    selection
}

/// [`super::pcsx2_local::inspect_pcsx2_game`], with the BIOS status
/// re-derived from real Redump evidence instead of presence-only detection.
/// The existing inspection function itself is never modified - this only
/// overwrites the two `pub` fields that report BIOS status, using facts
/// (`global_config`) that same inspection already computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcsx2GameInspectionWithFirmware {
    pub inspection: Pcsx2GameInspection,
    pub bios_verification: Pcsx2BiosVerificationOutcome,
    pub bios_selection: Pcsx2BiosSelection,
}

pub fn inspect_pcsx2_game_with_firmware_evidence(
    profile: &Pcsx2Profile,
    request: &Pcsx2GameRequest,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Pcsx2GameInspectionWithFirmware {
    let mut inspection = inspect_pcsx2_game(profile, request);
    let bios_selection = select_pcsx2_bios(
        profile,
        &inspection.global_config,
        inspection.per_game_config.as_ref(),
        firmware_evidence,
    );
    let bios_verification = bios_selection.outcome.clone();
    let legacy_state = bios_selection.legacy_state();
    inspection.bios.verification = legacy_state;
    inspection.health.bios = legacy_state;
    Pcsx2GameInspectionWithFirmware {
        inspection,
        bios_verification,
        bios_selection,
    }
}

/// Only the BIOS answer of [`inspect_pcsx2_game_with_firmware_evidence`],
/// for a profile with no particular game: the same global configuration and
/// the same [`resolve_pcsx2_bios`], without the per-game settings and the
/// cheat-file inventory the full inspection also reads. The launch planner
/// asks this on every readiness refresh, so it must stay cheap.
pub fn pcsx2_profile_bios_verification(
    profile: &Pcsx2Profile,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosVerification {
    pcsx2_profile_bios_selection(profile, firmware_evidence).legacy_state()
}

/// The facts behind [`pcsx2_profile_bios_verification`]: the file PCSX2 is set
/// to, the folder searched and what was found, for a screen to word.
pub fn pcsx2_profile_bios_selection(
    profile: &Pcsx2Profile,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosSelection {
    let global_config =
        inspect_pcsx2_config(&pcsx2_global_config_path(&profile.configuration_path));
    select_pcsx2_bios(profile, &global_config, None, firmware_evidence)
}

/// The most folders one start may open read-only for PCSX2 to find its BIOS.
const PCSX2_BIOS_FOLDER_GRANT_LIMIT: usize = 3;

/// Up to this many link targets are given to the sandbox as files; more than
/// that, as their folders.
const LINK_FILE_GRANT_LIMIT: usize = 8;

/// The most folders asked about when working out where links lead.
const LINK_TARGET_FOLDER_LIMIT: usize = 16;

/// Where the BIOS-sized links in a folder lead.
struct LinkTargets {
    /// BIOS-sized plain files in the folder itself.
    direct: usize,
    /// The real BIOS-sized files the links lead to, by real folder (most
    /// first, then by path).
    by_folder: Vec<(PathBuf, Vec<PathBuf>)>,
    files: Vec<PathBuf>,
    /// Folders whose storage did not answer, or past the folder limit.
    unreachable: usize,
}

impl LinkTargets {
    fn folders(&self) -> usize {
        self.by_folder.len() + self.unreachable
    }
}

/// Reads the folder (behind the gate, no link followed), then asks about each
/// target's own folder behind the gate too: a link to a hanging drive costs one
/// refused look, never a wait. `None` when the folder itself did not answer.
fn resolve_link_targets(gate: &BoundedGate, folder: &Path) -> Option<LinkTargets> {
    let listed = folder.to_path_buf();
    let (direct, links) = gate.ask(&lexical_normal(folder), move || {
        let mut direct = 0usize;
        let mut links: Vec<PathBuf> = Vec::new();
        let Ok(entries) = fs::read_dir(&listed) else {
            return (direct, links);
        };
        for entry in entries.flatten().take(MAX_FALLBACK_ENTRIES) {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let sized = |len: u64| (PCSX2_MIN_BIOS_BYTES..=PCSX2_MAX_BIOS_BYTES).contains(&len);
            if meta.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(&path) {
                    let target = if target.is_absolute() {
                        target
                    } else {
                        listed.join(target)
                    };
                    links.push(lexical_normal(&target));
                }
            } else if meta.is_file() && sized(meta.len()) {
                direct += 1;
            }
        }
        (direct, links)
    })?;
    let mut direct = direct;
    let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for target in links {
        let Some(parent) = target.parent().map(Path::to_path_buf) else {
            continue;
        };
        match groups.iter_mut().find(|(seen, _)| *seen == parent) {
            Some(group) => group.1.push(target),
            None => groups.push((parent, vec![target])),
        }
    }
    let mut by_folder: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    let mut unreachable = 0usize;
    for (index, (parent, targets)) in groups.into_iter().enumerate() {
        if index >= LINK_TARGET_FOLDER_LIMIT {
            unreachable += 1;
            continue;
        }
        let asked = targets;
        let answer = gate.ask(&parent, move || {
            asked
                .iter()
                .filter_map(|target| {
                    let real = fs::canonicalize(target).ok()?;
                    let meta = fs::metadata(&real).ok()?;
                    (meta.is_file()
                        && (PCSX2_MIN_BIOS_BYTES..=PCSX2_MAX_BIOS_BYTES).contains(&meta.len()))
                    .then_some(real)
                })
                .collect::<Vec<_>>()
        });
        match answer {
            None => unreachable += 1,
            Some(mut real) => {
                real.sort();
                real.dedup();
                // A link to a file in the folder itself is no other place.
                let (here, away): (Vec<_>, Vec<_>) = real
                    .into_iter()
                    .partition(|file| file.parent() == Some(folder));
                direct += here.len();
                // Each file under its OWN real folder (a link to a link may lead
                // somewhere else than the first one).
                for file in away {
                    let Some(parent) = file.parent().map(Path::to_path_buf) else {
                        continue;
                    };
                    match by_folder.iter_mut().find(|(seen, _)| *seen == parent) {
                        Some(group) => group.1.push(file),
                        None => by_folder.push((parent, vec![file])),
                    }
                }
            }
        }
    }
    by_folder.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    let files = by_folder.iter().flat_map(|(_, f)| f.clone()).collect();
    Some(LinkTargets {
        direct,
        by_folder,
        files,
        unreachable,
    })
}

/// One link target given as a single file; one whose name a grant cannot
/// carry is left out itself (named), not the whole start.
fn give_file(file: &Path, grants: &mut Vec<PathBuf>, left_out: &mut Vec<String>) -> bool {
    if grant_text_is_plain(file) {
        grants.push(file.to_path_buf());
        true
    } else {
        left_out.push(tidy(file));
        false
    }
}

/// A path a `--filesystem=` option can carry: UTF-8, no `:`, newline, NUL or
/// backslash.
fn grant_text_is_plain(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| !text.contains([':', '\0', '\n', '\\']))
}

/// Folders under the home folder that hold a person's own things: hidden ones
/// (`.config`, `.ssh`, `.local`, `.gnupg`, ...), Documents, Desktop and
/// Downloads, and the folders the person's `user-dirs.dirs` names (translated
/// ones). Compared as written and as they really are (`resolve`, which may be
/// a linked Documents). Such a folder is never opened as a whole for a BIOS.
fn home_private_folder(
    folder: &Path,
    home: &Path,
    user_dirs: &std::collections::HashMap<String, PathBuf>,
    resolve: &dyn Fn(&Path) -> Option<PathBuf>,
) -> bool {
    let both = |p: &Path| {
        let mut all = vec![p.to_path_buf()];
        if let Some(real) = resolve(p)
            && real != p
        {
            all.push(real);
        }
        all
    };
    for home in both(home) {
        if let Ok(rest) = folder.strip_prefix(&home)
            && let Some(first) = rest.components().next()
            && first.as_os_str().to_string_lossy().starts_with('.')
        {
            return true;
        }
        let named = ["Documents", "Desktop", "Downloads"]
            .iter()
            .map(|name| home.join(name))
            .chain(
                user_dirs
                    .values()
                    .filter(|dir| dir.as_path() != home.as_path())
                    .cloned(),
            );
        for private in named {
            if both(&private).iter().any(|p| folder.starts_with(p)) {
                return true;
            }
        }
    }
    false
}

/// [`home_private_folder`] for the real home and the real `user-dirs.dirs`,
/// links followed through the path gate.
fn is_home_private(gate: &BoundedGate, folder: &Path) -> bool {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return false;
    };
    let user_dirs = flatpak_access::real_user_dirs(&home);
    let resolve = |p: &Path| {
        let owned = p.to_path_buf();
        gate.ask(p, move || fs::canonicalize(owned).ok()).flatten()
    };
    home_private_folder(folder, &home, &user_dirs, &resolve)
}

/// Whether a BIOS folder may be opened read-only for the sandbox: an absolute,
/// plain path that is not a drive root (a mount point), not the home folder
/// or a folder above it, and not so shallow that it is a whole disk's top.
fn bios_folder_grant_is_safe(folder: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    if !grant_text_is_plain(folder) {
        return Err("its name has a character a sandbox grant cannot carry");
    }
    let text = folder.to_string_lossy();
    if !folder.is_absolute() || text.contains('\\') || text.chars().any(|c| c.is_control()) {
        return Err("it is not a plain absolute path");
    }
    if folder.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        return Err("it is not a plain absolute path");
    }
    if folder.components().count() < 3 {
        return Err("it is too close to the top of the disk");
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        // The home folder as written and as it really is (`/home` may be a link).
        let real_home = fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
        let real_folder = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        if [&home, &real_home]
            .iter()
            .any(|h| h.starts_with(folder) || h.starts_with(&real_folder))
        {
            return Err("it is the home folder or a folder above it");
        }
    }
    let meta = fs::metadata(folder).map_err(|_| "it cannot be looked at")?;
    if !meta.is_dir() {
        return Err("it is not a folder");
    }
    if let Some(parent) = folder.parent()
        && let Ok(up) = fs::metadata(parent)
        && up.dev() != meta.dev()
    {
        return Err("it is the top of a drive");
    }
    Ok(())
}

/// A profile's BIOS answer for the launch planner plus, when PCSX2 will choose
/// a BIOS itself, the plain words about which file is set and where to choose
/// one (`summary()` then `explain()`), so a card can show them without a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcsx2BiosAnswer {
    pub state: Pcsx2BiosVerification,
    /// (the short note for Game Details, the details) when PCSX2 chooses itself.
    pub words: Option<(String, String)>,
}

/// [`pcsx2_profile_bios_verification`] with its words. Worker threads only.
pub fn pcsx2_profile_bios_answer(
    profile: &Pcsx2Profile,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosAnswer {
    let mut selection = pcsx2_profile_bios_selection(profile, firmware_evidence);
    selection.count_links();
    Pcsx2BiosAnswer {
        state: selection.legacy_state(),
        words: selection.choice_words(),
    }
}

/// What a Flatpak PCSX2 must be given so that it can read the BIOS EmuWiz
/// called ready, and nothing more: the ONE file selected, read-only, by the
/// path PCSX2's settings name (the link, if it is one) and by the real file it
/// leads to. No folder, no other link, nothing inside the app's own folder
/// (`~/.var/app/<id>`, where PCSX2 already has full access, so that console
/// settings beside the BIOS keep being saved), and nothing the sandbox already
/// has through its manifest or the user's overrides (a grant given on the
/// command line would replace that access and could lower it).
///
/// `Err` carries the reason a launch cannot be given the selected BIOS.
pub fn pcsx2_bios_read_grants(
    profile: &Pcsx2Profile,
    selection: &Pcsx2BiosSelection,
    app_id: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    let checker = app_id.map(flatpak_access_checker);
    pcsx2_bios_read_grants_with(profile, selection, &|path| {
        checker
            .as_ref()
            .map_or(FlatpakAccess::None, |check| check(path))
    })
}

/// [`pcsx2_bios_read_grants`] with the sandbox's existing access given by
/// `access` (what Flatpak's own permission files say).
pub fn pcsx2_bios_read_grants_with(
    profile: &Pcsx2Profile,
    selection: &Pcsx2BiosSelection,
    access: &dyn Fn(&Path) -> FlatpakAccess,
) -> Result<Vec<PathBuf>, String> {
    // PCSX2's own folder, as written and as it really is (`~/.var` may be a link).
    let own_written = flatpak_own_folder(&profile.configuration_path);
    let own_real = own_written
        .as_ref()
        .map(|own| fs::canonicalize(own).unwrap_or_else(|_| own.clone()));
    let inside_own = |path: &Path| {
        own_real.as_ref().is_some_and(|own| path.starts_with(own))
            || own_written
                .as_ref()
                .is_some_and(|own| path.starts_with(own))
    };
    let gate = BoundedGate::new();
    // Places only the permission rules mention have their own time and list.
    let entries_gate = BoundedGate::for_entries();
    let did_not_answer = |what: &Path| {
        format!(
            "the BIOS {} could not be located for the sandbox (the storage did not answer or the link is broken)",
            tidy(what)
        )
    };

    // Not a BIOS EmuWiz called ready: nothing to hand over, but Play must not
    // start into a sandbox that cannot see the folder at all. Seeing it in any
    // way (the app's own folder, or read-only or read-write access it already
    // has) counts: a start that worked before is not refused.
    let Pcsx2BiosVerificationOutcome::Verified(verified) = &selection.outcome else {
        let folder = selection.folder.clone();
        let Some(real_folder) = gate.ask(&lexical_normal(&selection.folder), move || {
            fs::canonicalize(&folder).ok()
        }) else {
            return Err(did_not_answer(&selection.folder));
        };
        let real_folder = real_folder.unwrap_or_else(|| selection.folder.clone());
        let visible = inside_own(&real_folder) || access(&real_folder) != FlatpakAccess::None;
        if !selection.picks_itself {
            if visible {
                return Ok(Vec::new());
            }
            return Err(selection.summary());
        }
        // PCSX2 chooses among the files in its folder itself. Links in it
        // lead to files the sandbox cannot follow unless it sees them, so the
        // links are looked at FIRST, whether or not the folder is visible.
        let configured = lexical_normal(&selection.folder);
        let Some(links) = resolve_link_targets(&gate, &real_folder) else {
            return Err(did_not_answer(&selection.folder));
        };
        let needs = |path: &Path| !inside_own(path) && access(path) == FlatpakAccess::None;
        let mut grants: Vec<PathBuf> = Vec::new();
        let mut readable = links.direct;
        let mut left_out: Vec<String> = Vec::new();
        if !visible {
            // The folder as PCSX2's settings name it and, if a link is in its
            // path, the real one. Never a drive root, the home folder or a
            // parent of it.
            let mut folders = vec![configured.clone()];
            if real_folder != configured {
                folders.push(real_folder.clone());
            }
            for folder in &folders {
                if let Err(why) = bios_folder_grant_is_safe(folder) {
                    return Err(format!(
                        "PCSX2's BIOS folder {} cannot be opened for the sandbox: {why}",
                        tidy(folder)
                    ));
                }
            }
            grants.extend(folders);
        }
        // Link targets: the files themselves up to a small number, else their
        // folders (most links first), each folder checked behind the gate.
        let wanted: Vec<&PathBuf> = links.files.iter().filter(|file| needs(file)).collect();
        readable += links.files.len() - wanted.len();
        if wanted.len() <= LINK_FILE_GRANT_LIMIT {
            for file in wanted {
                if give_file(file, &mut grants, &mut left_out) {
                    readable += 1;
                }
            }
        } else {
            let mut opened = 0usize;
            let mut singles = 0usize;
            let mut not_as_folder: Vec<&PathBuf> = Vec::new();
            for (target, files) in &links.by_folder {
                let here: Vec<&PathBuf> = files.iter().filter(|file| needs(file)).collect();
                if here.is_empty() {
                    continue;
                }
                let checked = target.clone();
                let safe = gate
                    .ask(target, move || bios_folder_grant_is_safe(&checked))
                    .and_then(Result::ok)
                    .is_some()
                    && !is_home_private(&entries_gate, target);
                if opened < PCSX2_BIOS_FOLDER_GRANT_LIMIT && safe {
                    opened += 1;
                    if !grants.contains(target) {
                        grants.push(target.clone());
                    }
                    readable += here.len();
                } else {
                    // Not opened as a folder (unsafe, private, silent or past
                    // the limit): its files may still be given singly.
                    left_out.push(tidy(target));
                    not_as_folder.extend(here);
                }
            }
            for file in not_as_folder {
                if singles >= LINK_FILE_GRANT_LIMIT {
                    break;
                }
                if give_file(file, &mut grants, &mut left_out) {
                    singles += 1;
                    readable += 1;
                }
            }
        }
        if readable == 0 {
            let reason = if left_out.is_empty() {
                String::new()
            } else {
                format!(" (not opened: {})", left_out.join(", "))
            };
            return Err(format!(
                "none of the BIOS files in PCSX2's BIOS folder {} can be reached from the sandbox{reason}",
                tidy(&selection.folder)
            ));
        }
        // Only what the sandbox cannot already see, and never inside PCSX2's
        // own folder (a grant there could lower its access).
        return Ok(grants
            .into_iter()
            .filter(|path| !inside_own(path) && access(path) == FlatpakAccess::None)
            .collect());
    };

    // A BIOS that is ready: look at the path PCSX2 opens AND at the real file
    // it leads to, whatever folder they are in (a link in the app's own folder
    // may point to another drive).
    let named = verified.path.clone();
    let name = named.file_name().map(std::ffi::OsString::from);
    let look = named.clone();
    let found = gate.ask(&lexical_normal(&selection.folder), move || {
        let real_folder = fs::canonicalize(look.parent()?).ok()?;
        let real_file = fs::canonicalize(&look).ok()?;
        Some((real_folder, real_file))
    });
    let Some((real_folder, real_file)) = found.flatten() else {
        return Err(did_not_answer(&named));
    };
    let by_name = match name {
        Some(name) => real_folder.join(name),
        None => real_file.clone(),
    };
    let needs = |path: &Path| !inside_own(path) && access(path) == FlatpakAccess::None;
    let wanted: Vec<PathBuf> = [by_name.clone(), real_file]
        .into_iter()
        .filter(|path| needs(path))
        .fold(Vec::new(), |mut all, path| {
            if !all.contains(&path) {
                all.push(path);
            }
            all
        });
    // The folder as PCSX2's settings name it (`..` folded). When it differs from
    // the real folder (a link in its path), PCSX2 opens it by THAT name, so the
    // configured path itself must be visible in the sandbox (or be inside the
    // app's own folder); seeing only the real place is not enough.
    let configured = lexical_normal(&selection.folder);
    let through_link = configured != real_folder;
    if through_link {
        let named_here = configured.join(name_of(&named));
        let seen = inside_own(&configured)
            || access(&named_here) != FlatpakAccess::None
            || access(&configured) != FlatpakAccess::None;
        if !seen {
            return Err(format!(
                "PCSX2's BIOS folder {} is reached through a link to {}; give PCSX2 the real folder in its settings so the sandbox can open it",
                tidy(&selection.folder),
                real_folder.display()
            ));
        }
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    // Only now that a grant is needed: what a grant cannot carry.
    if wanted.iter().any(|p| p.to_string_lossy().contains('\\')) {
        return Err(format!(
            "the BIOS path {} contains a backslash, which a sandbox grant cannot carry",
            tidy(&named)
        ));
    }
    Ok(wanted)
}

/// `a/b/../c` as `a/c` without touching the disk (a link in the path is not followed).
/// The gate judges local or remote by this, so `..` cannot hide a share.
pub fn lexical_normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What the player will see when PCSX2 may not write to its BIOS folder (the
/// same words for a verified BIOS and for one PCSX2 chooses itself).
pub const PCSX2_READ_ONLY_FOLDER_WORDS: &str = "PCSX2 can read this BIOS folder but not write to it. It may show an error about a MEC or NVRAM file when it starts; the game can still start, but language and clock are not saved.";

/// One line for the details when the BIOS folder is outside PCSX2's own
/// folder and the sandbox has no write access to it: PCSX2 can read the BIOS
/// but cannot save its console settings (the `.nvm` and `.mec` files) there.
/// Reads files: call it where the selection is made (a worker), never while a
/// page is drawn.
pub fn pcsx2_bios_read_only_note(
    profile: &Pcsx2Profile,
    selection: &Pcsx2BiosSelection,
) -> Option<String> {
    let app_id = flatpak_app_id_of(&profile.configuration_path)?;
    let check = flatpak_access_checker(&app_id);
    pcsx2_bios_read_only_note_with(profile, selection, &check)
}

/// [`pcsx2_bios_read_only_note`] with the sandbox's existing access given.
pub fn pcsx2_bios_read_only_note_with(
    profile: &Pcsx2Profile,
    selection: &Pcsx2BiosSelection,
    access: &dyn Fn(&Path) -> FlatpakAccess,
) -> Option<String> {
    flatpak_app_id_of(&profile.configuration_path)?;
    let own = flatpak_own_folder(&profile.configuration_path)?;
    // The folder's real place is looked up through the gate: a share that does
    // not answer gives no note, never a wait.
    let looked = selection.folder.clone();
    let folder = BoundedGate::new().ask(&lexical_normal(&selection.folder), move || {
        fs::canonicalize(&looked).unwrap_or(looked)
    })?;
    let own = fs::canonicalize(&own).unwrap_or(own);
    if folder.starts_with(&own) || access(&folder) == FlatpakAccess::ReadWrite {
        return None;
    }
    Some(PCSX2_READ_ONLY_FOLDER_WORDS.to_string())
}

/// The files [`pcsx2_profile_bios_verification`] reads its answer from: the
/// two places the profile's global configuration can be (it may name the
/// BIOS file), and its `bios` folder, whose direct entries are the
/// candidates. A caller that keeps the answer can watch these paths, and the
/// entries directly inside the folder, to learn when it has to ask again. A
/// configured BIOS name that is not a plain file name in that folder (one
/// with a subfolder, `..` or an absolute path in it) is not covered by that.
pub fn pcsx2_profile_bios_inputs(profile: &Pcsx2Profile) -> Vec<PathBuf> {
    let global_config =
        inspect_pcsx2_config(&pcsx2_global_config_path(&profile.configuration_path));
    vec![
        profile.configuration_path.join("inis/PCSX2.ini"),
        profile.configuration_path.join("PCSX2.ini"),
        pcsx2_bios_folder(&profile.configuration_path, &global_config),
    ]
}

#[cfg(test)]
mod tests;

fn name_of(path: &Path) -> std::ffi::OsString {
    path.file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_default()
}

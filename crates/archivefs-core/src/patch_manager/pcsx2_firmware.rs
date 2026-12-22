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
use crate::bounded_paths::PathGate;

mod flatpak_access;
pub use flatpak_access::{
    FlatpakAccess, flatpak_app_id_of, flatpak_existing_access, flatpak_own_folder,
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
fn fallback_choice(
    bios_root: &Path,
    evidence: &[FirmwareIdentityRecord],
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
    match candidates.as_slice() {
        [] => Pcsx2BiosVerificationOutcome::Missing,
        [only] => verify_one_bios_path(only, evidence),
        many => Pcsx2BiosVerificationOutcome::Ambiguous {
            detail: format!(
                "{} files in the BIOS folder are the size of a PS2 BIOS, and PCSX2 picks one of them \
                 itself in an order nothing can predict",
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
                let outcome = fallback_choice(bios_root, evidence);
                // The set file is absent. Several BIOS-sized files, or exactly one
                // that is not in the catalogue: PCSX2 starts with one of them
                // itself, and EmuWiz cannot call it verified. (Exactly one that
                // IS in the catalogue is the verified fallback, as before.)
                let picks_itself = match &outcome {
                    Pcsx2BiosVerificationOutcome::Ambiguous { detail } => {
                        !detail.contains("more than")
                    }
                    Pcsx2BiosVerificationOutcome::Unknown { .. } => true,
                    _ => false,
                };
                Resolved {
                    outcome,
                    fallback: true,
                    picks_itself,
                    elsewhere: find_named_nearby(bios_root, name),
                }
            }
            _ => Resolved {
                outcome: verify_one_bios_path(&wanted, evidence),
                fallback: false,
                picks_itself: false,
                elsewhere: None,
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
        elsewhere: None,
    }
}

/// What one look at the BIOS folder found.
struct Resolved {
    outcome: Pcsx2BiosVerificationOutcome,
    fallback: bool,
    picks_itself: bool,
    elsewhere: Option<PathBuf>,
}

/// How many folders [`find_named_nearby`] opens at most.
const NEARBY_FOLDER_LIMIT: usize = 64;

/// Where a file with the name PCSX2 is set to is, when it is not in the BIOS
/// folder: looked for below the folder's parent and, if that has none, below
/// the parent of that (two levels down at most, [`NEARBY_FOLDER_LIMIT`] folders,
/// links never followed). Only the NAME is compared; the contents are not, so
/// a hit is "a file with this name", never "the same BIOS". Runs on the
/// worker, behind the same gate as the folder look.
fn find_named_nearby(bios_root: &Path, name: &str) -> Option<PathBuf> {
    // A name that is a path would leave the folders looked at.
    if name.contains('/') || name.contains('\\') || name == ".." || name == "." {
        return None;
    }
    let mut opened = 0usize;
    let mut up = bios_root.parent();
    for _ in 0..2 {
        let top = up?;
        let mut queue = vec![(top.to_path_buf(), 0u8)];
        while let Some((dir, depth)) = queue.pop() {
            opened += 1;
            if opened > NEARBY_FOLDER_LIMIT {
                return None;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten().take(512) {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_file() && entry.file_name() == name && path.parent() != Some(bios_root) {
                    return Some(path);
                }
                if meta.is_dir() && depth < 2 && path != bios_root {
                    queue.push((path, depth + 1));
                }
            }
        }
        up = top.parent();
    }
    None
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
    /// A file with the configured NAME found near the folder (contents not
    /// compared), when the configured file is not in the folder.
    pub elsewhere: Option<PathBuf>,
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

    /// One sentence for a page: what is wrong and what to do.
    pub fn summary(&self) -> String {
        if self.picks_itself
            && self.fallback
            && let Some(name) = &self.configured_name
        {
            return format!(
                "PCSX2 will choose a BIOS itself: the BIOS it is set to, \"{name}\", is not in its BIOS folder."
            );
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
                let place = match &self.elsewhere {
                    Some(path) => format!(
                        " A file with that name is in {} (only the name was compared, not the contents).",
                        tidy(path)
                    ),
                    None => String::new(),
                };
                format!(
                    "That file is not in the folder, so PCSX2 will use the only BIOS-sized file there, {}, itself. It is not in the catalogue, so it is not verified.{place} {fix_choose}",
                    tidy(path)
                )
            }
            Pcsx2BiosVerificationOutcome::Unknown { path } => format!(
                "The file {} is there but is not in the catalogue, so it is not verified.",
                tidy(path)
            ),
            Pcsx2BiosVerificationOutcome::Missing if self.configured_name.is_some() => {
                let place = match &self.elsewhere {
                    Some(path) => format!(
                        " A file with that name is in {} (only the name was compared, not the contents).",
                        tidy(path)
                    ),
                    None => String::new(),
                };
                format!(
                    "That file is not in the folder, and nothing else there looks like a BIOS.{place} {fix_choose}"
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
                let place = match &self.elsewhere {
                    Some(path) => format!(
                        " A file with that name is in {} (only the name was compared, not the contents).",
                        tidy(path)
                    ),
                    None => String::new(),
                };
                format!(
                    "That file is not in the folder, so PCSX2 will choose one itself: {detail}. EmuWiz has not verified which one, and with several regional BIOS files the game may run on another region's.{place} {fix_choose}"
                )
            }
            Pcsx2BiosVerificationOutcome::Ambiguous { detail } if self.fallback => format!(
                "That file is not in the folder, so PCSX2 would choose one itself: {detail}. EmuWiz cannot say which, so it is not treated as ready. {fix_choose}"
            ),
            Pcsx2BiosVerificationOutcome::Ambiguous { detail } => format!("{detail}. {fix_choose}"),
        };
        match &self.read_only_note {
            Some(note) => format!("{set_to} {found} {note}"),
            None => format!("{set_to} {found}"),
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
/// the storage only as long as [`PathGate`] allows: a BIOS folder on a share
/// that does not answer gives `Unreadable`, never a hang.
fn select_in_folder(
    bios_root: &Path,
    configured: Option<String>,
    evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosSelection {
    select_in_folder_with(&PathGate::new(), bios_root, configured, evidence)
}

fn select_in_folder_with(
    gate: &PathGate,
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
            detail: "the storage holding the BIOS folder did not answer in time".to_string(),
        },
        fallback: false,
        picks_itself: false,
        elsewhere: None,
    });
    Pcsx2BiosSelection {
        folder,
        configured_name: configured,
        fallback: resolved.fallback,
        outcome: resolved.outcome,
        read_only_note: None,
        picks_itself: resolved.picks_itself,
        elsewhere: resolved.elsewhere,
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

/// The real folders that the BIOS-sized links in `folder` lead to (a link to a
/// file in the same folder adds nothing). Bounded; links to anything that is
/// not a regular BIOS-sized file are ignored, as PCSX2 would ignore them.
fn bios_link_target_folders(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let Ok(entries) = fs::read_dir(folder) else {
        return found;
    };
    for entry in entries.flatten().take(MAX_FALLBACK_ENTRIES) {
        let path = entry.path();
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || !(PCSX2_MIN_BIOS_BYTES..=PCSX2_MAX_BIOS_BYTES).contains(&meta.len()) {
            continue;
        }
        if let Ok(real) = fs::canonicalize(&path)
            && let Some(parent) = real.parent()
            && parent != folder
            && !found.iter().any(|seen| seen == parent)
        {
            found.push(parent.to_path_buf());
            // More than the limit can only end in a refusal; stop looking.
            if found.len() > PCSX2_BIOS_FOLDER_GRANT_LIMIT {
                break;
            }
        }
    }
    found
}

/// Whether a BIOS folder may be opened read-only for the sandbox: an absolute,
/// plain path that is not a drive root (a mount point), not the home folder
/// or a folder above it, and not so shallow that it is a whole disk's top.
fn bios_folder_grant_is_safe(folder: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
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
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && (home.starts_with(folder))
    {
        return Err("it is the home folder or a folder above it");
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
    pub words: Option<String>,
}

/// [`pcsx2_profile_bios_verification`] with its words. Worker threads only.
pub fn pcsx2_profile_bios_answer(
    profile: &Pcsx2Profile,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Pcsx2BiosAnswer {
    let selection = pcsx2_profile_bios_selection(profile, firmware_evidence);
    Pcsx2BiosAnswer {
        state: selection.legacy_state(),
        words: selection
            .picks_itself
            .then(|| format!("{} {}", selection.summary(), selection.explain())),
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
    pcsx2_bios_read_grants_with(profile, selection, &|path| {
        app_id.map_or(FlatpakAccess::None, |id| flatpak_existing_access(id, path))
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
    let gate = PathGate::new();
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
        if inside_own(&real_folder) || access(&real_folder) != FlatpakAccess::None {
            return Ok(Vec::new());
        }
        // PCSX2 lists the folder itself to choose a BIOS, so a start that is
        // not ready by file needs the FOLDER (read-only, this start only): the
        // folder as PCSX2's settings name it and, if a link is in its path,
        // the real one. Never a drive root, the home folder or a parent of it.
        if selection.picks_itself {
            let configured = lexical_normal(&selection.folder);
            let mut folders = vec![configured.clone()];
            if real_folder != configured {
                folders.push(real_folder.clone());
            }
            // A BIOS in the folder that is a link leads to a file the sandbox
            // cannot follow unless it sees the folder the file is really in
            // (real start: the owner's `ps2` folder holds links into `bios`).
            let listed = real_folder.clone();
            let Some(targets) = gate.ask(&lexical_normal(&real_folder), move || {
                bios_link_target_folders(&listed)
            }) else {
                return Err(did_not_answer(&selection.folder));
            };
            for target in targets {
                if !folders.contains(&target) {
                    folders.push(target);
                }
            }
            if folders.len() > PCSX2_BIOS_FOLDER_GRANT_LIMIT {
                return Err(format!(
                    "PCSX2's BIOS folder {} needs more than {PCSX2_BIOS_FOLDER_GRANT_LIMIT} folders opened for the sandbox",
                    tidy(&selection.folder)
                ));
            }
            for folder in &folders {
                if let Err(why) = bios_folder_grant_is_safe(folder) {
                    return Err(format!(
                        "PCSX2's BIOS folder {} cannot be opened for the sandbox: {why}",
                        tidy(folder)
                    ));
                }
            }
            return Ok(folders
                .into_iter()
                .filter(|folder| access(folder) == FlatpakAccess::None)
                .collect());
        }
        return Err(selection.summary());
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
    let own = flatpak_own_folder(&profile.configuration_path)?;
    // The folder's real place is looked up through the gate: a share that does
    // not answer gives no note, never a wait.
    let looked = selection.folder.clone();
    let folder = PathGate::new().ask(&lexical_normal(&selection.folder), move || {
        fs::canonicalize(&looked).unwrap_or(looked)
    })?;
    let own = fs::canonicalize(&own).unwrap_or(own);
    if folder.starts_with(&own)
        || flatpak_existing_access(&app_id, &folder) == FlatpakAccess::ReadWrite
    {
        return None;
    }
    Some(
        "PCSX2 reads this BIOS folder but cannot write to it, so it cannot save console settings \
         (language, clock) there; EmuWiz never changes your BIOS folder."
            .to_string(),
    )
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

//! Inventory, human-friendly classification, selection and registration of
//! user-supplied official TOSEC release packs.
//!
//! A release pack is a directory tree the user selected locally (no network,
//! no extraction): EmuWiz inventories its DAT files read-only, projects each
//! one onto understandable System / Category / Media dimensions, lets the user
//! enable only what they want (nothing is enabled by default), persists those
//! choices across restarts, and registers enabled DATs into the existing
//! [`crate::dat::sources`] registry so they feed the ordinary DAT parser,
//! evidence and audit pipeline.
//!
//! # The raw naming is never thrown away
//!
//! Friendly categories are an *additional projection*. Every entry keeps the
//! original relative path, the original raw catalogue name, and the original
//! raw category segment(s); the advanced view is simply the raw projection.
//! A catalogue whose naming does not confidently match a known category stays
//! in "Everything Else" instead of being guessed.
//!
//! # Safety
//!
//! The pack is untrusted input: discovery is bounded in depth/file counts,
//! symbolic links are never followed (a link cannot smuggle the walk outside
//! the chosen root), only regular `.dat` files are candidates, hashing is
//! size-bounded, there is no shell, no execution, and EmuWiz never writes
//! inside the pack.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::sources::config::{DatSourceConfigEntry, DatSourcesConfig};
#[cfg(test)]
use super::sources::config::{load_dat_sources_config_from, save_dat_sources_config_to};
use super::sources::{DEFAULT_DAT_PRIORITY, DatSourceKind, DatSourceOwnership};
use crate::ArchiveFsError;
use crate::identity_source::managed_snapshot::{
    ActivationResult, ManagedSourceDescriptor, ManagedSourceKind, ManagedSourceMetadata,
    ManagedSourceReference, ManagedSourceStore, ManagedSourceTrust, ValidatedCandidate,
    VerificationFreshness,
};
use crate::identity_source::tosec::import_tosec_dat;

/// The aggregate bound for one immutable TOSEC snapshot. Individual DATs are
/// already bounded by the parser's 256 MiB limit; the smaller aggregate bound
/// prevents a selected release from becoming an accidental second full pack.
pub const MAX_TOSEC_SNAPSHOT_DAT_BYTES: u64 = 512 * 1024 * 1024;
/// Official TOSEC release index for the browser-assisted acquisition flow.
/// No request is made by the core pack/lifecycle code.
pub const TOSEC_OFFICIAL_DOWNLOADS_PAGE: &str = "https://tosecdev.org/downloads";
const MAX_TOSEC_SNAPSHOT_MEMBERS: usize = MAX_PACK_DATS;
const TOSEC_SNAPSHOT_SCHEMA_VERSION: u32 = 1;
const TOSEC_MANAGED_PROVIDER_ID: &str = "tosec-release-pack";
const TOSEC_MANAGED_MEDIA_TYPE: &str = "application/vnd.emuwiz.tosec-snapshot";
const TOSEC_MANAGED_PARSER_SCHEMA: &str = "tosec-managed-snapshot-v1";
const TOSEC_MANAGED_SOURCE_SENTINEL: &str = "/emuwiz/tosec-local-release-pack";

/// How deep below the chosen pack root discovery may descend.
const MAX_PACK_WALK_DEPTH: usize = 6;
/// Total directory entries examined before the scan declares itself partial.
const MAX_PACK_ENTRIES_EXAMINED: usize = 100_000;
/// Maximum inventoried DAT candidates; beyond this the scan is partial.
/// A complete official TOSEC release holds about 4,700 DATs (TOSEC, TOSEC-ISO
/// and TOSEC-PIX together), so the bound must sit above that or a real,
/// extracted release can never be inventoried in full.
pub const MAX_PACK_DATS: usize = 8_192;
/// Largest single DAT hashed during inventory. Keep this aligned with the
/// existing default parser ceiling: a candidate too large to parse must not be
/// hashed here and then fail later through an unbounded import hash.
const MAX_INVENTORY_HASH_BYTES: u64 = crate::dat::limits::DEFAULT_MAX_FILE_SIZE;
/// The persisted projection is a convenience view, not an unbounded input
/// channel. It is deliberately much smaller than a release pack itself.
const MAX_PACKS_CONFIG_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PERSISTED_PACKS: usize = 256;

/// A friendly top-level category. Deliberately coarse: uncertain catalogues
/// land in [`TosecFriendlyCategory::EverythingElse`] rather than being guessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TosecFriendlyCategory {
    Games,
    EducationalProductivity,
    FirmwareSystemSoftware,
    ManualsCoversPrintedMedia,
    MusicAudio,
    DemosScene,
    PreservationVerificationData,
    EverythingElse,
}

impl TosecFriendlyCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Games => "Games",
            Self::EducationalProductivity => "Educational & Productivity Software",
            Self::FirmwareSystemSoftware => "Firmware & System Software",
            Self::ManualsCoversPrintedMedia => "Manuals, Covers & Printed Media",
            Self::MusicAudio => "Music & Audio",
            Self::DemosScene => "Demos & Scene",
            Self::PreservationVerificationData => "Preservation / Verification Data",
            Self::EverythingElse => "Everything Else",
        }
    }
}

/// A media dimension recognised from TOSEC's own naming evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TosecMediaType {
    Tape,
    FloppyDisk,
    HardDisk,
    Cartridge,
    CdOpticalDisc,
    Snapshot,
    Rom,
    Firmware,
    Audio,
    PrintedMedia,
    Other,
}

impl TosecMediaType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tape => "Tape",
            Self::FloppyDisk => "Floppy / Disk",
            Self::HardDisk => "Hard Disk",
            Self::Cartridge => "Cartridge",
            Self::CdOpticalDisc => "CD / Optical Disc",
            Self::Snapshot => "Snapshot",
            Self::Rom => "ROM",
            Self::Firmware => "Firmware",
            Self::Audio => "Audio",
            Self::PrintedMedia => "Printed Media",
            Self::Other => "Other",
        }
    }
}

/// One inventoried DAT inside a release pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TosecPackDat {
    /// The DAT's path relative to the pack root. Never discarded.
    pub relative_path: PathBuf,
    /// The original raw TOSEC catalogue name (filename without extension).
    pub raw_catalogue_name: String,
    /// Raw system projection from the catalogue name's leading segment(s).
    pub system: String,
    pub category: TosecFriendlyCategory,
    pub media: TosecMediaType,
    /// The original raw category segment(s), verbatim - even when they were
    /// not recognised and the friendly category fell back to Everything Else.
    pub raw_category_label: String,
    /// Whether the friendly category came from a recognised keyword rather
    /// than the Everything Else fallback.
    pub classification_confident: bool,
    /// Exact content digest of the DAT file, when it was within the
    /// inventory hashing bound.
    pub content_sha256: Option<String>,
}

impl TosecPackDat {
    /// The catalogue's name without the release marker.
    pub fn plain_name(&self) -> String {
        strip_tosec_version_marker(&self.raw_catalogue_name)
    }

    /// The selection group this DAT belongs to.
    pub fn selection_key(&self) -> TosecSelectionKey {
        TosecSelectionKey {
            system: self.system.clone(),
            category: self.category,
            media: self.media,
        }
    }
}

/// A SYSTEM + CATEGORY + MEDIA selection group.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TosecSelectionKey {
    pub system: String,
    pub category: TosecFriendlyCategory,
    pub media: TosecMediaType,
}

impl TosecSelectionKey {
    pub fn label(&self) -> String {
        format!(
            "{} / {} / {}",
            self.system,
            self.category.label(),
            self.media.label()
        )
    }
}

/// One skipped walk entry, with the reason it was skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedPackEntry {
    pub relative_path: String,
    pub reason: String,
}

/// The result of inventorying one release pack directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TosecPackInventory {
    pub pack_root: PathBuf,
    pub pack_id: String,
    pub dats: Vec<TosecPackDat>,
    pub skipped: Vec<SkippedPackEntry>,
    /// Whether discovery reached the end of every directory. When false the
    /// inventory is partial and must be presented as such.
    pub scan_complete: bool,
    /// The first few folder entries that could not be read, when that is why.
    #[serde(default)]
    pub unreadable: Vec<String>,
    /// DAT files that are there but whose content could not be read. They are
    /// not in `dats`; one bad file never blocks the rest of the pack.
    #[serde(default)]
    pub unreadable_dats: Vec<PathBuf>,
}

// ---------------------------------------------------------------------------
// Friendly classification of raw TOSEC catalogue names
// ---------------------------------------------------------------------------

const CATEGORY_KEYWORDS: &[(&[&str], TosecFriendlyCategory)] = &[
    (&["game", "games"], TosecFriendlyCategory::Games),
    (
        &[
            "educational",
            "productivity",
            "application",
            "applications",
            "utility",
            "utilities",
        ],
        TosecFriendlyCategory::EducationalProductivity,
    ),
    (
        &["firmware", "bios", "system", "systems"],
        TosecFriendlyCategory::FirmwareSystemSoftware,
    ),
    (
        &[
            "manual",
            "manuals",
            "cover",
            "covers",
            "printed",
            "magazine",
            "magazines",
            "book",
            "books",
        ],
        TosecFriendlyCategory::ManualsCoversPrintedMedia,
    ),
    (
        &["music", "audio", "sound", "soundtrack"],
        TosecFriendlyCategory::MusicAudio,
    ),
    (
        &["demo", "demos", "scene", "demoscene", "intro", "intros"],
        TosecFriendlyCategory::DemosScene,
    ),
    (
        &["verification", "verify", "preservation"],
        TosecFriendlyCategory::PreservationVerificationData,
    ),
];

const MEDIA_KEYWORDS: &[(&[&str], TosecMediaType)] = &[
    (
        &[
            "tape",
            "tapes",
            "cassette",
            "cassettes",
            "tap",
            "tzx",
            "cas",
        ],
        TosecMediaType::Tape,
    ),
    (
        &[
            "floppy", "floppies", "disk", "disks", "adf", "d88", "imd", "msa", "stx",
        ],
        TosecMediaType::FloppyDisk,
    ),
    (
        &["hard disk", "harddisk", "hdd", "hdf"],
        TosecMediaType::HardDisk,
    ),
    (
        &["cartridge", "cartridges", "cart", "carts"],
        TosecMediaType::Cartridge,
    ),
    (
        &["cd", "cd-rom", "cdrom", "optical", "iso"],
        TosecMediaType::CdOpticalDisc,
    ),
    (
        &["snapshot", "snapshots", "savestate", "savestates"],
        TosecMediaType::Snapshot,
    ),
    (&["rom", "roms"], TosecMediaType::Rom),
    (&["firmware", "bios"], TosecMediaType::Firmware),
    (&["audio"], TosecMediaType::Audio),
    (
        &[
            "manual", "manuals", "cover", "covers", "printed", "magazine",
        ],
        TosecMediaType::PrintedMedia,
    ),
];

/// Bracket-wrapped TOSEC media tokens (`[D64]`, `[TZX]`, ...) the real pack
/// uses. Each token is a FILE FORMAT name, so only formats that unambiguously
/// denote one kind of medium are mapped. Everything else stays `Other` (see
/// [`tests::bracket_media_tokens_agree_with_the_content_registry`] and the
/// reviewed-token regression for the left-out set and why).
///
/// Deliberately NOT mapped, because the token alone does not prove the medium:
/// `IMG`/`IMAGE`/`RAW` (disk or optical), `2MG`/`PO` (floppy or hard-disk volume),
/// `CRT` (cartridge, but the content registry files it under computer disks),
/// `LNX`/`Z64`-style container or ROM names that mean different things per
/// system, `WAV`/`AIF`/`MP3` (audio of a tape or music), `BIN`/`PRG`/`P00`/`EXE`/
/// `COM` (program files), `SFX`/`ARC`/`LBR`/`SDA` (archives), `Multipart`.
const BRACKET_MEDIA_TOKENS: &[(&[&str], TosecMediaType)] = &[
    (
        &[
            "D64",
            "D71",
            "D81",
            "D40",
            "D80",
            "D13",
            "G64",
            "NIB",
            "NBZ",
            "DSK",
            "ADF",
            "ADL",
            "DSD",
            "SSD",
            "ATR",
            "ATX",
            "XFD",
            "ST",
            "STX",
            "IPF",
            "TRD",
            "SCL",
            "MGT",
            "SAD",
            "UDI",
            "JFD",
            "D88",
            "DIM",
            "IMA",
            "WOZ",
            "A2R",
            "EDD",
            "DFI",
            "SCP",
            "HFE",
            "FDI",
            "TD0",
            "FDD",
            "DC42",
            "HXCSTREAM",
        ],
        TosecMediaType::FloppyDisk,
    ),
    (
        &["TAP", "TZX", "CDT", "CAS", "CSW", "UEF", "K7", "T64"],
        TosecMediaType::Tape,
    ),
    (&["HDV"], TosecMediaType::HardDisk),
    (&["CAR", "DCK"], TosecMediaType::Cartridge),
    (&["Z80", "SNA", "SZX"], TosecMediaType::Snapshot),
    (&["ROM"], TosecMediaType::Rom),
];

/// The inside of a segment that is exactly one `[TOKEN]`; anything else
/// (missing bracket, trailing text, nested or empty brackets) is not a token.
fn bracket_token(segment: &str) -> Option<&str> {
    let inner = segment.strip_prefix('[')?.strip_suffix(']')?;
    (!inner.is_empty() && !inner.contains(['[', ']'])).then_some(inner)
}

/// Media for a reviewed bracket token. Case follows the existing keyword
/// matching (ASCII case-insensitive); there is no fuzzy matching.
fn bracket_media(segment: &str) -> Option<TosecMediaType> {
    let token = bracket_token(segment)?;
    BRACKET_MEDIA_TOKENS
        .iter()
        .find(|(tokens, _)| tokens.iter().any(|t| token.eq_ignore_ascii_case(t)))
        .map(|(_, media)| *media)
}

/// Combine every explicit media clue, keeping disagreement distinct from absence.
/// Unknown or malformed bracket tokens are not evidence for a guessed format.
#[derive(Clone, Copy)]
enum MediaEvidence {
    Absent,
    Known(TosecMediaType),
    Uncertain,
}

fn media_evidence(segments: &[&str]) -> MediaEvidence {
    let mut found = None;
    for segment in segments {
        let media = if segment.contains(['[', ']']) {
            match bracket_media(segment) {
                Some(media) => Some(media),
                None => return MediaEvidence::Uncertain,
            }
        } else {
            keyword_match(segment, MEDIA_KEYWORDS)
        };
        if let Some(media) = media {
            match found {
                Some(existing) if existing != media => return MediaEvidence::Uncertain,
                _ => found = Some(media),
            }
        }
    }
    found.map_or(MediaEvidence::Absent, MediaEvidence::Known)
}

fn classified_media(
    segments: &[&str],
    category_fallback: Option<TosecMediaType>,
) -> TosecMediaType {
    match media_evidence(segments) {
        MediaEvidence::Known(media) => media,
        MediaEvidence::Uncertain => TosecMediaType::Other,
        MediaEvidence::Absent => category_fallback.unwrap_or(TosecMediaType::Other),
    }
}

/// The one raw segment TOSEC uses as a qualifier between the system (or its
/// branch) and the category.
const COMPILATIONS_SEGMENT: &str = "Compilations";

fn keyword_match(segment: &str, table: &[(&[&str], TosecMediaType)]) -> Option<TosecMediaType> {
    let lowered = segment.to_ascii_lowercase();
    table
        .iter()
        .find(|(keywords, _)| keywords.iter().any(|keyword| lowered == *keyword))
        .map(|(_, media)| *media)
}

fn category_match(segment: &str) -> Option<TosecFriendlyCategory> {
    let lowered = segment.to_ascii_lowercase();
    CATEGORY_KEYWORDS
        .iter()
        .find(|(keywords, _)| keywords.iter().any(|keyword| lowered == *keyword))
        .map(|(_, category)| *category)
}

/// Strips a trailing `(TOSEC ...)` version parenthetical from a raw catalogue
/// name. Everything stripped is retained verbatim by the caller in
/// [`TosecPackDat::raw_catalogue_name`]; this only cleans the classification
/// input.
fn strip_tosec_version_marker(name: &str) -> String {
    // Keep leading delimiter whitespace until segment splitting: trimming it
    // here would turn a missing parent (` - Compilations - Games`) into a name.
    let trimmed = name.trim_end();
    match trimmed.rfind("(") {
        Some(open) if trimmed[open..].to_ascii_lowercase().contains("tosec") => {
            trimmed[..open].trim_end().to_string()
        }
        _ => trimmed.to_string(),
    }
}

/// Projects one raw TOSEC catalogue name onto (system, category, media).
///
/// The classic TOSEC packaging convention is `System - Category - Media`, so
/// the projection finds the last segment matching a known category keyword;
/// segments before it are the system, segments after it carry the media.
/// Anything unrecognised is classified as Everything Else with the raw text
/// preserved - never guessed.
pub fn classify_tosec_catalogue_name(raw_catalogue_name: &str) -> TosecClassification {
    let cleaned = strip_tosec_version_marker(raw_catalogue_name);
    let segments: Vec<&str> = cleaned.split(" - ").map(str::trim).collect();

    let category_index = segments
        .iter()
        .rposition(|segment| category_match(segment).is_some());

    let Some(index) = category_index else {
        // No recognised category anywhere: uncertain, keep everything raw.
        // The system is only the leading segment; a `Compilations` directly
        // after it is recorded as the qualifier, a bracket token still names
        // the medium.
        let qualifier = (segments.get(1) == Some(&COMPILATIONS_SEGMENT) && !segments[0].is_empty())
            .then(|| COMPILATIONS_SEGMENT.to_string());
        return TosecClassification {
            system: segments.first().copied().unwrap_or("").to_string(),
            category: TosecFriendlyCategory::EverythingElse,
            media: classified_media(segments.get(1..).unwrap_or(&[]), None),
            raw_category_label: segments
                .get(1..)
                .map(|rest| rest.join(" - "))
                .unwrap_or_else(|| cleaned.clone()),
            qualifier,
            confident: false,
        };
    };

    // `Compilations` is a qualifier segment that sits between the system and
    // the category ("Sinclair ZX Spectrum - Compilations - Games - [TZX]"). It is
    // split off the system ONLY when it is exactly that segment, is the last
    // segment before the category, and something remains as the system.
    // Any other placement is left untouched (never guessed), and nothing but
    // this exact segment is ever removed.
    let mut system_end = index;
    let mut qualifier = None;
    if index >= 2
        && segments[index - 1] == COMPILATIONS_SEGMENT
        && segments[..index - 1]
            .iter()
            .all(|segment| !segment.is_empty())
    {
        system_end = index - 1;
        qualifier = Some(COMPILATIONS_SEGMENT.to_string());
    }
    let system = segments[..system_end].join(" - ");
    // The raw label stays verbatim: the qualifier (if any) plus the category.
    let raw_category_label = segments[system_end..=index].join(" - ");
    let category = category_match(segments[index]).unwrap_or(TosecFriendlyCategory::EverythingElse);
    // Media normally comes from a segment after the category ("Games - Tape").
    // When there is none, a reviewed bracket token (`[D64]`) names it; failing
    // that, the category token itself may carry media meaning ("... - Firmware").
    let after_category = segments.get((index + 1)..).unwrap_or(&[]);
    let media = classified_media(
        after_category,
        keyword_match(segments[index], MEDIA_KEYWORDS),
    );
    let confident = !system.is_empty()
        && segments[..system_end]
            .iter()
            .all(|segment| !segment.is_empty());

    TosecClassification {
        system,
        category,
        media,
        raw_category_label,
        qualifier,
        confident,
    }
}

/// The friendly projection of one raw TOSEC catalogue name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecClassification {
    pub system: String,
    pub category: TosecFriendlyCategory,
    pub media: TosecMediaType,
    pub raw_category_label: String,
    /// `Some("Compilations")` when that exact qualifier segment was split off
    /// the system; the raw catalogue name and `raw_category_label` keep it
    /// verbatim. Never an authority for any game's platform.
    pub qualifier: Option<String>,
    pub confident: bool,
}

// ---------------------------------------------------------------------------
// Bounded, read-only pack discovery
// ---------------------------------------------------------------------------

/// Why a path could not be treated as a release-pack root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TosecPackError {
    NotADirectory(PathBuf),
    Unreadable(String),
    /// The pack itself cannot be imported: damaged, or no catalogue pack.
    Damaged(String),
}

impl std::fmt::Display for TosecPackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotADirectory(path) => write!(f, "{} is not a directory", path.display()),
            Self::Unreadable(detail) | Self::Damaged(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for TosecPackError {}

fn sha256_file_bounded(path: &Path) -> std::io::Result<Option<String>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_INVENTORY_HASH_BYTES {
        return Ok(None);
    }
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}

/// A deterministic local identity for one pack: its folder name plus a short
/// digest of the canonical root path. Purely a label; never authority.
fn pack_identity(canonical_root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
    let short: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let leaf = canonical_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pack".to_string());
    format!("{leaf}-{short}")
}

struct WalkState<'a> {
    progress: &'a progress::PackProgress,
    dats: Vec<TosecPackDat>,
    skipped: Vec<SkippedPackEntry>,
    examined: usize,
    complete: bool,
    /// The first few folder entries that could not be read.
    unreadable: Vec<String>,
    unreadable_dats: Vec<PathBuf>,
}

impl WalkState<'_> {
    fn push_skipped(&mut self, relative: String, reason: &str) {
        if self.skipped.len() < MAX_PACK_DATS * 4 {
            self.skipped.push(SkippedPackEntry {
                relative_path: relative,
                reason: reason.to_string(),
            });
        }
    }
}

impl WalkState<'_> {
    fn push_unreadable(&mut self, path: String, error: &std::io::Error) {
        if self.unreadable.len() < 5 {
            self.unreadable
                .push(format!("{path} could not be read ({error})"));
        }
        self.complete = false;
        self.push_skipped(path, &format!("could not be read: {error}"));
    }
}

fn walk_pack_directory(
    root: &Path,
    directory: &Path,
    depth: usize,
    state: &mut WalkState<'_>,
) -> Result<(), String> {
    if depth > MAX_PACK_WALK_DEPTH {
        state.complete = false;
        return Ok(());
    }
    let read_dir = std::fs::read_dir(directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    for entry in read_dir {
        state.examined += 1;
        if state.examined > MAX_PACK_ENTRIES_EXAMINED || state.dats.len() >= MAX_PACK_DATS {
            state.complete = false;
            return Ok(());
        }
        // What cannot be read makes the listing partial, never shorter.
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let folder = directory.to_string_lossy().into_owned();
                state.push_unreadable(folder, &error);
                continue;
            }
        };
        // DirEntry::file_type does not follow symlinks: a link is recorded and
        // never traversed, so nothing outside the chosen root can be reached.
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                state.push_unreadable(entry.path().to_string_lossy().into_owned(), &error);
                continue;
            }
        };
        let relative = entry
            .path()
            .strip_prefix(root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| entry.path());
        let relative_display = relative.to_string_lossy().into_owned();
        if file_type.is_symlink() {
            state.push_skipped(relative_display, "symbolic link; never followed");
            continue;
        }
        if file_type.is_dir() {
            walk_pack_directory(root, &entry.path(), depth + 1, state)?;
            continue;
        }
        if !file_type.is_file() {
            state.push_skipped(relative_display, "not a regular file");
            continue;
        }
        let is_dat = entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("dat"));
        if !is_dat {
            // Non-DAT junk is simply not part of the inventory; it is not an
            // error and not individually listed (a pack contains many extras).
            continue;
        }
        let raw_catalogue_name = entry
            .path()
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let classification = classify_tosec_catalogue_name(&raw_catalogue_name);
        let content_sha256 = match sha256_file_bounded(&entry.path()) {
            Ok(digest) => digest,
            Err(error) => {
                state.push_skipped(relative_display, &format!("could not be read: {error}"));
                state.unreadable_dats.push(relative);
                continue;
            }
        };
        state.dats.push(TosecPackDat {
            relative_path: relative,
            raw_catalogue_name,
            system: classification.system,
            category: classification.category,
            media: classification.media,
            raw_category_label: classification.raw_category_label,
            classification_confident: classification.confident,
            content_sha256,
        });
        if !state.progress.one_done() {
            return Err(suggest::CANCELLED.into());
        }
    }
    Ok(())
}

/// Inventories a user-selected extracted TOSEC release-pack directory.
/// Strictly read-only; the pack is never modified.
pub fn inventory_release_pack(root: &Path) -> Result<TosecPackInventory, TosecPackError> {
    inventory_with_progress(root, None, &progress::PackProgress::default())
}

/// [`inventory_release_pack`] that says how far it is and ends when it is
/// cancelled. `expected`: how many catalogues there are, when that is known.
pub fn inventory_with_progress(
    root: &Path,
    expected: Option<usize>,
    progress: &progress::PackProgress,
) -> Result<TosecPackInventory, TosecPackError> {
    progress.begin(progress::PackStep::ReadingCatalogues, expected);
    if !root.is_dir() {
        return Err(TosecPackError::NotADirectory(root.to_path_buf()));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| TosecPackError::Unreadable(format!("{}: {error}", root.display())))?;
    let mut state = WalkState {
        progress,
        dats: Vec::new(),
        skipped: Vec::new(),
        examined: 0,
        complete: true,
        unreadable: Vec::new(),
        unreadable_dats: Vec::new(),
    };
    walk_pack_directory(&canonical_root, &canonical_root, 0, &mut state)
        .map_err(TosecPackError::Unreadable)?;
    state
        .dats
        .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(TosecPackInventory {
        pack_id: pack_identity(&canonical_root),
        pack_root: canonical_root,
        dats: state.dats,
        skipped: state.skipped,
        scan_complete: state.complete,
        unreadable: state.unreadable,
        unreadable_dats: state.unreadable_dats,
    })
}

impl TosecPackInventory {
    /// Why this is not the whole pack, or `None` when it is.
    pub fn incomplete_reason(&self) -> Option<String> {
        if self.scan_complete {
            return None;
        }
        if !self.unreadable.is_empty() {
            return Some(self.unreadable.join("; "));
        }
        Some(format!(
            "EmuWiz could not list every catalogue (it stopped after {}; the limit is {MAX_PACK_DATS}, or the folder is nested too deeply)",
            self.dats.len()
        ))
    }
}

/// Re-lists a saved pack's folder and confirms the saved DAT list is the whole
/// pack. A pack saved before partial inventories were refused (or whose
/// folder has since changed) must be removed and imported again, never staged
/// from a list that may silently miss DATs.
pub fn verify_persisted_pack_is_complete(pack: &PersistedTosecPack) -> Result<(), String> {
    let fresh = inventory_release_pack(&pack.root_path).map_err(|error| error.to_string())?;
    if let Some(problem) = fresh.incomplete_reason() {
        return Err(format!(
            "Not staged: {} is not fully available: {problem}.",
            pack.root_path.display()
        ));
    }
    let saved: BTreeSet<&Path> = pack
        .dats
        .iter()
        .map(|dat| dat.relative_path.as_path())
        .collect();
    let found: BTreeSet<&Path> = fresh
        .dats
        .iter()
        .map(|dat| dat.relative_path.as_path())
        // Still there; staging leaves it out by name if it is selected.
        .chain(
            fresh
                .unreadable_dats
                .iter()
                .map(PathBuf::as_path)
                .filter(|path| saved.contains(path)),
        )
        .collect();
    if saved != found {
        return Err(format!(
            "Not staged: this pack's saved list ({} DATs) does not match its folder ({} DATs). \
             It may have been saved incompletely. Remove the pack and import it again.",
            saved.len(),
            found.len()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Persistence: imported packs, inventory projection and user selections
// ---------------------------------------------------------------------------

/// Leaf name of the TOSEC release-pack registry inside the EmuWiz config dir.
pub const TOSEC_PACKS_FILE: &str = "tosec_release_packs.json";

/// The default persistence path for imported packs and their selections.
pub fn default_tosec_packs_path() -> Result<PathBuf, ArchiveFsError> {
    Ok(crate::app_dirs::config_dir()?.join(TOSEC_PACKS_FILE))
}

/// One imported pack as persisted across restarts. Selections default to an
/// empty set: importing a pack never enables anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedTosecPack {
    pub pack_id: String,
    pub root_path: PathBuf,
    pub imported_unix_seconds: u64,
    /// The user's enabled SYSTEM+CATEGORY+MEDIA groups. Empty by default.
    pub selections: BTreeSet<TosecSelectionKey>,
    /// Single catalogues (relative paths) that are on although their group is
    /// not: ticked under an earlier grouping that has since been merged with
    /// catalogues the user left off. A version that does not know this field
    /// or the next ignores it and reads the rest of the file as before.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ticked_dats: BTreeSet<PathBuf>,
    /// Catalogues an earlier listing had and this one does not, with the
    /// user's choice for each, so that it applies again when they come back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub away_dats: Vec<AwayDat>,
    /// What the last re-read of the folder changed, in plain words, until the
    /// selected catalogues are added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub news: Vec<String>,
    /// The inventory projection needed to reopen the selection view without a
    /// rescan (raw names and relative paths are preserved verbatim).
    pub dats: Vec<TosecPackDat>,
}

/// A catalogue that is not in the pack's folder now, and whether it was on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwayDat {
    pub dat: TosecPackDat,
    pub on: bool,
}

impl AwayDat {
    /// The group it was filed under and the one it would be filed under today.
    pub fn groups(&self) -> [TosecSelectionKey; 2] {
        let now = classify_tosec_catalogue_name(&self.dat.raw_catalogue_name);
        let today = TosecSelectionKey {
            system: now.system,
            category: now.category,
            media: now.media,
        };
        [self.dat.selection_key(), today]
    }
}

/// Whether the underlying pack folder still exists. A missing pack is
/// reported honestly; the configuration is never silently deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackAvailability {
    Available,
    Missing,
}

/// A ticked catalogue whose file cannot be used as a DAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableDat {
    pub relative_path: PathBuf,
    pub reason: String,
    pub in_use: InUse,
    /// The file is fine, but EmuWiz does not recognise it as TOSEC.
    pub not_recognised: bool,
}

/// Whether EmuWiz uses an earlier version of a catalogue now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InUse {
    No,
    /// Yes, but it points at a file that cannot be used either.
    Damaged,
    /// Yes, and that version still works, so it is kept.
    Working,
}

impl UnusableDat {
    fn earlier_version(&self, entry: &DatSourceConfigEntry, pack_id: &str) -> InUse {
        let plain = |path: &Path| {
            strip_tosec_version_marker(&path.file_stem().unwrap_or_default().to_string_lossy())
        };
        match entry.ownership.imported_tosec_release_pack() {
            Some((pack, path))
                if pack == pack_id
                    && (*path == self.relative_path
                        || plain(path) == plain(&self.relative_path)) =>
            {
                match import_tosec_dat(Path::new(&entry.path)) {
                    Ok(_) => InUse::Working,
                    Err(_) => InUse::Damaged,
                }
            }
            _ => InUse::No,
        }
    }

    /// What happens to it, in plain words.
    pub fn text(&self) -> String {
        let name = self.relative_path.display();
        let reason = &self.reason;
        match self.in_use {
            InUse::No if self.not_recognised => format!(
                "{name}: left out, because EmuWiz does not recognise it as a TOSEC catalogue yet"
            ),
            InUse::No => format!("{name}: left out, because the file can't be read ({reason})"),
            InUse::Working => format!(
                "{name}: kept the previous version, because the new file can't be read ({reason})"
            ),
            InUse::Damaged => format!(
                "{name}: in use now, but its file is damaged and there is no working version to keep. It is removed when you start using this release ({reason})"
            ),
        }
    }
}

impl TosecManagedCandidate {
    /// The ticked catalogues whose files cannot be used, for the preview;
    /// empty for none. Those about to be removed come first and are all named.
    pub fn unusable_text(&self) -> String {
        if self.unusable.is_empty() {
            return String::new();
        }
        let (removed, others): (Vec<&UnusableDat>, Vec<&UnusableDat>) = self
            .unusable
            .iter()
            .partition(|dat| dat.in_use == InUse::Damaged);
        let mut lines: Vec<String> = removed.iter().map(|dat| dat.text()).collect();
        if !others.is_empty() {
            let others: Vec<String> = others.iter().map(|dat| dat.text()).collect();
            lines.push(suggest::named(&others, 10));
        }
        format!(
            "{} ticked catalogue(s) can't be used. {}.",
            self.unusable.len(),
            lines.join("; ")
        )
    }

    /// Looks up, for each catalogue left out, whether an earlier version of it
    /// is in use, so the person is told before starting to use the release.
    pub fn look_up_catalogues_in_use(
        &mut self,
        registry_path: &Path,
    ) -> Result<(), ArchiveFsError> {
        if self.unusable.is_empty() {
            return Ok(());
        }
        let (sources, _) =
            crate::dat::sources::load_dat_sources_config_with_revision(registry_path)?;
        let pack_id = &self.snapshot.pack_id;
        for dat in &mut self.unusable {
            dat.in_use = sources
                .sources
                .iter()
                .flatten()
                .map(|entry| dat.earlier_version(entry, pack_id))
                .max()
                .unwrap_or(InUse::No);
        }
        Ok(())
    }
}

impl PersistedTosecPack {
    pub fn availability(&self) -> PackAvailability {
        if self.root_path.is_dir() {
            PackAvailability::Available
        } else {
            PackAvailability::Missing
        }
    }

    /// The DATs whose selection group the user has enabled.
    pub fn selected_dats(&self) -> impl Iterator<Item = &TosecPackDat> {
        self.dats.iter().filter(|dat| self.is_ticked(dat))
    }

    /// Whether one catalogue is on, by its group or by itself.
    pub fn is_ticked(&self, dat: &TosecPackDat) -> bool {
        self.selections.contains(&dat.selection_key())
            || self.ticked_dats.contains(&dat.relative_path)
    }

    /// The names of ticked catalogues the list does not have now.
    pub fn waiting_ticks(&self) -> Vec<String> {
        self.away_dats
            .iter()
            .filter(|away| away.on)
            .map(|away| away.dat.raw_catalogue_name.clone())
            .collect()
    }

    /// Every group that is on, wholly or partly, or has a tick waiting.
    pub fn groups_with_ticks(&self) -> BTreeSet<TosecSelectionKey> {
        let away = self.away_dats.iter().filter(|away| away.on);
        self.selections
            .iter()
            .cloned()
            .chain(self.selected_dats().map(TosecPackDat::selection_key))
            .chain(away.flat_map(AwayDat::groups))
            .collect()
    }

    /// Turns one catalogue off and leaves the others of its group as they are.
    pub fn leave_out(&mut self, relative_path: &Path) {
        let Some(key) = self
            .dats
            .iter()
            .find(|dat| dat.relative_path == relative_path)
            .map(TosecPackDat::selection_key)
        else {
            return;
        };
        if self.selections.remove(&key) {
            let group = self.dats.iter().filter(|dat| dat.selection_key() == key);
            self.ticked_dats
                .extend(group.map(|dat| dat.relative_path.clone()));
        }
        self.ticked_dats.remove(relative_path);
    }

    /// Turns a whole group on or off. Off also covers its catalogues that are
    /// not there now. On covers only what is there: a catalogue that was left
    /// off and comes back later is still off.
    pub fn set_group(&mut self, key: &TosecSelectionKey, on: bool) {
        for dat in self.dats.iter().filter(|dat| dat.selection_key() == *key) {
            self.ticked_dats.remove(&dat.relative_path);
        }
        if on {
            self.selections.insert(key.clone());
        } else {
            self.selections.remove(key);
            for away in &mut self.away_dats {
                away.on &= !away.groups().contains(key);
            }
        }
    }

    fn adopt(&mut self, dats: Vec<TosecPackDat>, ticks: suggest::CarriedTicks) {
        // Added to what has not been acted on yet, never in place of it.
        for line in ticks.notes() {
            if !self.news.contains(&line) {
                self.news.push(line);
            }
        }
        self.dats = dats;
        self.selections = ticks.selections;
        self.ticked_dats = ticks.ticked_dats;
        self.away_dats = ticks.away_dats;
    }
}

fn is_normal_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn validate_persisted_pack(pack: &PersistedTosecPack) -> Result<(), ArchiveFsError> {
    if pack.pack_id.is_empty() || pack.pack_id.len() > 512 {
        return Err(ArchiveFsError::Config(
            "TOSEC release pack has an invalid pack ID".to_string(),
        ));
    }
    if !pack.root_path.is_absolute()
        || !pack
            .root_path
            .components()
            .all(|component| !matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release pack root must be a normalized absolute path: {}",
            pack.root_path.display()
        )));
    }
    if pack.dats.len() > MAX_PACK_DATS {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release pack has too many persisted DATs (limit {MAX_PACK_DATS})"
        )));
    }
    let mut relative_paths = BTreeSet::new();
    for dat in &pack.dats {
        if !is_normal_relative_path(&dat.relative_path)
            || !dat
                .relative_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dat"))
        {
            return Err(ArchiveFsError::Config(format!(
                "TOSEC release pack has an unsafe DAT path: {}",
                dat.relative_path.display()
            )));
        }
        if !relative_paths.insert(dat.relative_path.clone()) {
            return Err(ArchiveFsError::Config(format!(
                "TOSEC release pack contains the same DAT path more than once: {}",
                dat.relative_path.display()
            )));
        }
    }
    Ok(())
}

/// Loads every persisted pack. A missing file means no imported packs yet;
/// malformed or unsafe persisted state is reported rather than silently
/// discarded, because losing selections would hide a real configuration issue.
pub fn load_tosec_packs(path: &Path) -> Result<Vec<PersistedTosecPack>, ArchiveFsError> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(ArchiveFsError::io(path.to_path_buf(), error)),
    };
    if metadata.len() > MAX_PACKS_CONFIG_BYTES {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release-pack config exceeds {MAX_PACKS_CONFIG_BYTES} bytes: {}",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| ArchiveFsError::io(path.to_path_buf(), error))?;
    let packs: Vec<PersistedTosecPack> = serde_json::from_str(&text).map_err(|error| {
        ArchiveFsError::Config(format!(
            "failed to parse TOSEC release-pack config {}: {error}",
            path.display()
        ))
    })?;
    if packs.len() > MAX_PERSISTED_PACKS {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release-pack config has too many packs (limit {MAX_PERSISTED_PACKS})"
        )));
    }
    for pack in &packs {
        validate_persisted_pack(pack)?;
    }
    Ok(packs)
}

/// Durably persists the pack registry.
pub fn save_tosec_packs(path: &Path, packs: &[PersistedTosecPack]) -> Result<(), ArchiveFsError> {
    if packs.len() > MAX_PERSISTED_PACKS {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release-pack config has too many packs (limit {MAX_PERSISTED_PACKS})"
        )));
    }
    for pack in packs {
        validate_persisted_pack(pack)?;
    }
    let text = serde_json::to_string_pretty(packs).map_err(|error| {
        ArchiveFsError::Config(format!("could not serialise TOSEC packs: {error}"))
    })?;
    if text.len() as u64 > MAX_PACKS_CONFIG_BYTES {
        return Err(ArchiveFsError::Config(format!(
            "TOSEC release-pack config exceeds {MAX_PACKS_CONFIG_BYTES} bytes"
        )));
    }
    crate::atomic_write_text(path, &text)
}

// ---------------------------------------------------------------------------
// Immutable managed snapshots
// ---------------------------------------------------------------------------

/// Metadata retained for one DAT in a managed snapshot. The DAT bytes are
/// stored beside this record in the immutable object; this manifest is the
/// inspectable, self-contained catalogue projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TosecManagedDat {
    pub relative_path: PathBuf,
    pub raw_catalogue_name: String,
    pub system: String,
    pub category: TosecFriendlyCategory,
    pub media: TosecMediaType,
    pub raw_category_label: String,
    pub classification_confident: bool,
    pub content_sha256: String,
    pub tosec_header_name: String,
    pub tosec_version: Option<String>,
    pub entry_count: usize,
    pub rom_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TosecSnapshotManifest {
    schema_version: u32,
    pack_id: String,
    release_version: Option<String>,
    selected_groups: BTreeSet<TosecSelectionKey>,
    imported_unix_seconds: u64,
    source_path: PathBuf,
    dats: Vec<TosecManagedDat>,
}

/// A decoded active TOSEC snapshot. `dats` contains the actual DAT bytes, so
/// callers can continue offline after the original extracted directory is
/// removed. No executable content is represented by this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecManagedSnapshot {
    pub pack_id: String,
    pub release_version: Option<String>,
    pub selected_groups: BTreeSet<TosecSelectionKey>,
    pub imported_unix_seconds: u64,
    pub source_path: PathBuf,
    pub dats: Vec<(TosecManagedDat, Vec<u8>)>,
}

impl TosecManagedSnapshot {
    /// Whether this is the same pack holding the same catalogue files as
    /// `other`: the same pack id, and the same files by path and content.
    /// When it was prepared does not count, although it is part of what is
    /// stored and so gives every preparation a digest of its own.
    pub fn holds_the_same_as(&self, other: &Self) -> bool {
        fn files(snapshot: &TosecManagedSnapshot) -> BTreeSet<(&Path, &str)> {
            snapshot
                .dats
                .iter()
                .map(|(dat, _)| (dat.relative_path.as_path(), dat.content_sha256.as_str()))
                .collect()
        }
        self.pack_id == other.pack_id && files(self) == files(other)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecSnapshotPreview {
    pub release_identifier: String,
    pub release_version: Option<String>,
    pub dat_count: usize,
    pub selected_group_count: usize,
    pub total_snapshot_bytes: u64,
    pub categories: BTreeSet<TosecFriendlyCategory>,
    pub media: BTreeSet<TosecMediaType>,
    pub current_active_release: Option<String>,
    pub differs_from_active: bool,
    pub revision_comparison: TosecRevisionComparison,
    pub validation_warnings: Vec<String>,
}

/// Conservative comparison of a staged TOSEC release against the active
/// managed release. Unknown means the release labels are absent or not in the
/// documented date-shaped form; content hashes establish identity only, not
/// ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TosecRevisionComparison {
    NoActiveRelease,
    Newer,
    Same,
    Older,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecManagedCandidate {
    /// Selected catalogues left out because they cannot be read as a DAT.
    pub unusable: Vec<UnusableDat>,
    /// Catalogues whose own header does not name TOSEC, recognised only by the
    /// release they came with.
    pub by_release: Vec<PathBuf>,
    pub validated: ValidatedCandidate,
    pub snapshot: TosecManagedSnapshot,
}

/// Adapter over the provider-neutral managed snapshot spine. The source
/// sentinel is deliberately not the user's pack path: that path is provenance
/// in the manifest only, and activation therefore never depends on it.
#[derive(Debug, Clone)]
pub struct TosecManagedSnapshotStore {
    root: PathBuf,
    store: ManagedSourceStore,
}

impl TosecManagedSnapshotStore {
    pub fn new(root: PathBuf) -> Result<Self, ArchiveFsError> {
        let descriptor = ManagedSourceDescriptor {
            provider_id: TOSEC_MANAGED_PROVIDER_ID.to_string(),
            display_name: "TOSEC local release snapshots".to_string(),
            source_kind: ManagedSourceKind::Local,
            source: ManagedSourceReference::LocalPath(PathBuf::from(TOSEC_MANAGED_SOURCE_SENTINEL)),
            expected_media_type: TOSEC_MANAGED_MEDIA_TYPE.to_string(),
            maximum_size_bytes: MAX_TOSEC_SNAPSHOT_DAT_BYTES,
            attribution_url: None,
            parser_schema_version: TOSEC_MANAGED_PARSER_SCHEMA.to_string(),
            trust: ManagedSourceTrust::UserProvided,
        };
        Ok(Self {
            root: root.clone(),
            store: ManagedSourceStore::new(root, descriptor)?,
        })
    }

    pub fn store(&self) -> &ManagedSourceStore {
        &self.store
    }

    /// Read, validate, hash and stage selected DATs. This never activates the
    /// candidate and never writes into the source release directory.
    pub fn stage_release_pack(
        &self,
        inventory: &TosecPackInventory,
        selections: &BTreeSet<TosecSelectionKey>,
        imported_unix_seconds: u64,
    ) -> Result<TosecManagedCandidate, ArchiveFsError> {
        if !inventory.scan_complete {
            return Err(ArchiveFsError::Config(
                "cannot stage a partial TOSEC release-pack inventory".to_string(),
            ));
        }
        if selections.is_empty() {
            return Err(ArchiveFsError::Config(
                "cannot stage a TOSEC snapshot without selected groups".to_string(),
            ));
        }
        self.stage_dats(inventory, imported_unix_seconds, |dat| {
            selections.contains(&dat.selection_key())
        })
    }

    /// Stages what is ticked in a saved pack whose list the caller has just
    /// checked against its folder.
    pub fn stage_saved_pack(
        &self,
        pack: &PersistedTosecPack,
        now_unix_seconds: u64,
    ) -> Result<TosecManagedCandidate, ArchiveFsError> {
        let inventory = TosecPackInventory {
            pack_root: pack.root_path.clone(),
            pack_id: pack.pack_id.clone(),
            dats: pack.dats.clone(),
            skipped: Vec::new(),
            scan_complete: true,
            unreadable: Vec::new(),
            unreadable_dats: Vec::new(),
        };
        self.stage_dats(&inventory, now_unix_seconds, |dat| pack.is_ticked(dat))
    }

    fn stage_dats(
        &self,
        inventory: &TosecPackInventory,
        imported_unix_seconds: u64,
        is_selected: impl Fn(&TosecPackDat) -> bool,
    ) -> Result<TosecManagedCandidate, ArchiveFsError> {
        let selected: Vec<_> = inventory
            .dats
            .iter()
            .filter(|dat| is_selected(dat))
            .collect();
        let selected_groups = selected.iter().map(|dat| dat.selection_key()).collect();
        if selected.is_empty() {
            return Err(ArchiveFsError::Config(
                "TOSEC selections do not match any inventoried DAT".to_string(),
            ));
        }
        if selected.len() > MAX_TOSEC_SNAPSHOT_MEMBERS {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot contains too many selected DATs".to_string(),
            ));
        }

        let mut seen_names = BTreeMap::<String, String>::new();
        let mut total_bytes = 0_u64;
        // Catalogues that cannot be used are left out and named.
        let mut unusable = Vec::new();
        let mut by_release = Vec::new();
        let mut dats = Vec::with_capacity(selected.len());
        for dat in selected {
            let path = resolve_inventory_dat_path(&inventory.pack_root, &dat.relative_path)?;
            let imported = match import_tosec_dat(&path) {
                Ok(imported) => imported,
                Err(error) => {
                    unusable.push(UnusableDat {
                        relative_path: dat.relative_path.clone(),
                        reason: error.to_string(),
                        in_use: InUse::No,
                        not_recognised: matches!(
                            error,
                            crate::identity_source::tosec::TosecImportError::NotTosec { .. }
                        ),
                    });
                    continue;
                }
            };
            if dat.content_sha256.as_deref() != Some(imported.artifact_sha256.as_str()) {
                return Err(ArchiveFsError::Config(format!(
                    "selected TOSEC DAT {} changed since inventory; rescan before staging",
                    dat.relative_path.display()
                )));
            }
            if let Some(previous_hash) = seen_names.insert(
                dat.raw_catalogue_name.clone(),
                imported.artifact_sha256.clone(),
            ) && previous_hash != imported.artifact_sha256
            {
                return Err(ArchiveFsError::Config(format!(
                    "conflicting duplicate TOSEC catalogue name: {}",
                    dat.raw_catalogue_name
                )));
            }
            let bytes =
                std::fs::read(&path).map_err(|error| ArchiveFsError::io(path.clone(), error))?;
            total_bytes = total_bytes.checked_add(bytes.len() as u64).ok_or_else(|| {
                ArchiveFsError::Config("TOSEC snapshot size overflow".to_string())
            })?;
            if total_bytes > MAX_TOSEC_SNAPSHOT_DAT_BYTES {
                return Err(ArchiveFsError::Config(format!(
                    "TOSEC snapshot exceeds {} byte aggregate DAT limit",
                    MAX_TOSEC_SNAPSHOT_DAT_BYTES
                )));
            }
            if imported.recognised_by_release {
                by_release.push(dat.relative_path.clone());
            }
            dats.push((
                TosecManagedDat {
                    relative_path: dat.relative_path.clone(),
                    raw_catalogue_name: dat.raw_catalogue_name.clone(),
                    system: dat.system.clone(),
                    category: dat.category,
                    media: dat.media,
                    raw_category_label: dat.raw_category_label.clone(),
                    classification_confident: dat.classification_confident,
                    content_sha256: imported.artifact_sha256,
                    tosec_header_name: imported.system_name,
                    tosec_version: imported.upstream_version,
                    entry_count: imported.entry_count,
                    rom_count: imported.rom_count,
                },
                bytes,
            ));
        }
        if dats.is_empty() {
            return Err(ArchiveFsError::Config(format!(
                "none of the selected TOSEC catalogues can be used: {}",
                suggest::named(
                    &unusable.iter().map(UnusableDat::text).collect::<Vec<_>>(),
                    5
                )
            )));
        }
        dats.sort_by(|left, right| left.0.relative_path.cmp(&right.0.relative_path));
        let release_version = common_release_version(&dats);
        let manifest = TosecSnapshotManifest {
            schema_version: TOSEC_SNAPSHOT_SCHEMA_VERSION,
            pack_id: inventory.pack_id.clone(),
            release_version: release_version.clone(),
            selected_groups,
            imported_unix_seconds,
            source_path: inventory.pack_root.clone(),
            dats: dats.iter().map(|(metadata, _)| metadata.clone()).collect(),
        };
        let bytes = encode_snapshot(&manifest, &dats)?;
        let staged = self.store.stage_bytes(
            &bytes,
            ManagedSourceMetadata {
                provider_version: release_version,
                content_length: Some(bytes.len() as u64),
                ..ManagedSourceMetadata::default()
            },
        )?;
        let validated = self.store.validate_candidate(
            staged,
            crate::identity_source::managed_snapshot::ValidationReport {
                valid: true,
                summary: format!("validated {} selected TOSEC DAT files", dats.len()),
                record_count: Some(
                    dats.iter()
                        .map(|(metadata, _)| metadata.entry_count as u64)
                        .sum(),
                ),
                warnings: Vec::new(),
            },
        )?;
        Ok(TosecManagedCandidate {
            unusable,
            by_release,
            validated,
            snapshot: TosecManagedSnapshot {
                pack_id: manifest.pack_id,
                release_version: manifest.release_version,
                selected_groups: manifest.selected_groups,
                imported_unix_seconds: manifest.imported_unix_seconds,
                source_path: manifest.source_path,
                dats,
            },
        })
    }

    pub fn preview_activation(
        &self,
        candidate: &TosecManagedCandidate,
    ) -> Result<TosecSnapshotPreview, ArchiveFsError> {
        let preview = self.store.preview_activation(&candidate.validated)?;
        let categories = candidate
            .snapshot
            .dats
            .iter()
            .map(|(dat, _)| dat.category)
            .collect();
        let media = candidate
            .snapshot
            .dats
            .iter()
            .map(|(dat, _)| dat.media)
            .collect();
        let active = self.active_snapshot()?;
        let current_active_release = active
            .as_ref()
            .and_then(|snapshot| snapshot.release_version.clone());
        let revision_comparison = compare_tosec_release_versions(
            candidate.snapshot.release_version.as_deref(),
            current_active_release.as_deref(),
        );
        // Preparing the pack in use once more gives another digest, because
        // the time of preparing is stored with it. It is still the same pack
        // with the same catalogues, so it is not offered as something new to
        // use: the person has answered that question for this pack.
        let same_as_active = active
            .as_ref()
            .is_some_and(|active| candidate.snapshot.holds_the_same_as(active));
        Ok(TosecSnapshotPreview {
            release_identifier: candidate.snapshot.pack_id.clone(),
            release_version: candidate.snapshot.release_version.clone(),
            dat_count: candidate.snapshot.dats.len(),
            selected_group_count: candidate.snapshot.selected_groups.len(),
            total_snapshot_bytes: candidate.validated.snapshot.size_bytes,
            categories,
            media,
            current_active_release,
            differs_from_active: preview.changed && !same_as_active,
            revision_comparison,
            validation_warnings: preview.warnings,
        })
    }

    pub fn activate(
        &self,
        candidate: &TosecManagedCandidate,
        expected_active: Option<&str>,
    ) -> Result<ActivationResult, ArchiveFsError> {
        self.store
            .activate_snapshot(&candidate.validated, expected_active)
    }

    pub fn rollback(&self, hash: &str) -> Result<ActivationResult, ArchiveFsError> {
        self.store.rollback_snapshot(hash)
    }

    pub fn active_snapshot(&self) -> Result<Option<TosecManagedSnapshot>, ArchiveFsError> {
        let Some(bytes) = self.store.active_snapshot_bytes()? else {
            return Ok(None);
        };
        decode_snapshot(&bytes).map(Some)
    }

    pub fn active_record(
        &self,
    ) -> Result<
        Option<crate::identity_source::managed_snapshot::ManagedSourceSnapshot>,
        ArchiveFsError,
    > {
        self.store.active_snapshot()
    }

    /// Materializes the active snapshot's DAT members under the managed
    /// storage root so the ordinary read-only DAT verifier can consume them
    /// without reaching back into the user's original release directory.
    /// Existing materialized files are hash-checked and never overwritten.
    pub fn materialize_active_dat_sources(
        &self,
    ) -> Result<Vec<(TosecManagedDat, PathBuf)>, ArchiveFsError> {
        let record = self
            .store
            .active_snapshot()?
            .ok_or_else(|| ArchiveFsError::Config("no active TOSEC snapshot".to_string()))?;
        let snapshot = decode_snapshot(&self.store.snapshot_bytes(&record)?)?;
        let root = self.root.join("materialized").join(&record.sha256);
        std::fs::create_dir_all(&root).map_err(|error| ArchiveFsError::io(root.clone(), error))?;
        reject_materialized_symlinks(&root, &root)?;
        let mut paths = Vec::with_capacity(snapshot.dats.len());
        for (metadata, bytes) in snapshot.dats {
            if !is_normal_relative_path(&metadata.relative_path) {
                return Err(ArchiveFsError::Config(format!(
                    "unsafe TOSEC materialized DAT path: {}",
                    metadata.relative_path.display()
                )));
            }
            let path = root.join(&metadata.relative_path);
            let parent = path
                .parent()
                .ok_or_else(|| ArchiveFsError::Config("TOSEC DAT has no parent".to_string()))?;
            std::fs::create_dir_all(parent)
                .map_err(|error| ArchiveFsError::io(parent.to_path_buf(), error))?;
            reject_materialized_symlinks(&root, parent)?;
            if let Ok(existing) = std::fs::symlink_metadata(&path) {
                if existing.file_type().is_symlink() || !existing.is_file() {
                    return Err(ArchiveFsError::Config(format!(
                        "TOSEC materialized DAT is not a regular file: {}",
                        path.display()
                    )));
                }
                let existing_bytes = std::fs::read(&path)
                    .map_err(|error| ArchiveFsError::io(path.clone(), error))?;
                if sha256_bytes(&existing_bytes) != metadata.content_sha256 {
                    return Err(ArchiveFsError::Config(format!(
                        "TOSEC materialized DAT hash mismatch: {}",
                        path.display()
                    )));
                }
            } else {
                let temporary = tempfile::NamedTempFile::new_in(parent)
                    .map_err(|error| ArchiveFsError::io(parent.to_path_buf(), error))?;
                let temporary_path = temporary.path().to_path_buf();
                let mut file = temporary
                    .reopen()
                    .map_err(|error| ArchiveFsError::io(temporary_path.clone(), error))?;
                file.write_all(&bytes)
                    .map_err(|error| ArchiveFsError::io(temporary_path.clone(), error))?;
                file.sync_all()
                    .map_err(|error| ArchiveFsError::io(temporary_path.clone(), error))?;
                std::fs::rename(&temporary_path, &path)
                    .map_err(|error| ArchiveFsError::io(path.clone(), error))?;
            }
            paths.push((metadata, path));
        }
        Ok(paths)
    }

    /// Registers the active immutable snapshot's materialized DAT members in
    /// the ordinary local DAT registry. The original release-pack path is
    /// retained only in snapshot provenance and is never registered here.
    pub fn register_active_snapshot_to_registry(
        &self,
        registry_path: &Path,
        now_unix_seconds: u64,
    ) -> Result<TosecRegistrationOutcome, ArchiveFsError> {
        self.register_active_snapshot_keeping(registry_path, now_unix_seconds, &[])
    }

    /// As above, but an entry whose new file is one of `unusable` is kept while
    /// the version it points at still works.
    pub fn register_active_snapshot_keeping(
        &self,
        registry_path: &Path,
        now_unix_seconds: u64,
        unusable: &[UnusableDat],
    ) -> Result<TosecRegistrationOutcome, ArchiveFsError> {
        let active = self.active_snapshot()?.ok_or_else(|| {
            ArchiveFsError::Config("cannot register without an active TOSEC snapshot".to_string())
        })?;
        let paths = self.materialize_active_dat_sources()?;
        let root_path = self.root.join("materialized").join(
            self.store
                .active_snapshot()?
                .ok_or_else(|| {
                    ArchiveFsError::Config("active TOSEC snapshot disappeared".to_string())
                })?
                .sha256,
        );
        let pack = PersistedTosecPack {
            pack_id: active.pack_id,
            root_path,
            imported_unix_seconds: active.imported_unix_seconds,
            selections: active.selected_groups,
            ticked_dats: Default::default(),
            away_dats: Default::default(),
            news: Vec::new(),
            dats: paths
                .into_iter()
                .map(|(dat, _)| TosecPackDat {
                    relative_path: dat.relative_path,
                    raw_catalogue_name: dat.raw_catalogue_name,
                    system: dat.system,
                    category: dat.category,
                    media: dat.media,
                    raw_category_label: dat.raw_category_label,
                    classification_confident: dat.classification_confident,
                    content_sha256: Some(dat.content_sha256),
                })
                .collect(),
        };
        apply_selection_keeping(&pack, registry_path, now_unix_seconds, unusable)
    }

    /// Existing verification tied to another immutable snapshot must be
    /// rechecked after activation. Reusing the generic signal avoids making
    /// "active" imply "verified" or "current".
    pub fn freshness_for(
        &self,
        recorded_snapshot_sha256: Option<&str>,
    ) -> Result<VerificationFreshness, ArchiveFsError> {
        let Some(active) = self.store.active_snapshot()? else {
            return Ok(VerificationFreshness::NeedsRecheck);
        };
        Ok(
            if recorded_snapshot_sha256 == Some(active.sha256.as_str()) {
                VerificationFreshness::Current
            } else {
                VerificationFreshness::NeedsRecheck
            },
        )
    }
}

fn common_release_version(dats: &[(TosecManagedDat, Vec<u8>)]) -> Option<String> {
    let first = dats.first()?.0.tosec_version.clone()?;
    dats.iter()
        .all(|(dat, _)| dat.tosec_version.as_deref() == Some(first.as_str()))
        .then_some(first)
}

fn compare_tosec_release_versions(
    candidate: Option<&str>,
    active: Option<&str>,
) -> TosecRevisionComparison {
    let (Some(candidate), Some(active)) = (candidate, active) else {
        return if active.is_none() {
            TosecRevisionComparison::NoActiveRelease
        } else {
            TosecRevisionComparison::Unknown
        };
    };
    if candidate == active {
        return TosecRevisionComparison::Same;
    }
    let is_date = |value: &str| {
        value.len() == 10
            && value.as_bytes()[4] == b'-'
            && value.as_bytes()[7] == b'-'
            && value
                .bytes()
                .enumerate()
                .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
    };
    if !is_date(candidate) || !is_date(active) {
        return TosecRevisionComparison::Unknown;
    }
    match candidate.cmp(active) {
        std::cmp::Ordering::Greater => TosecRevisionComparison::Newer,
        std::cmp::Ordering::Equal => TosecRevisionComparison::Same,
        std::cmp::Ordering::Less => TosecRevisionComparison::Older,
    }
}

fn reject_materialized_symlinks(root: &Path, path: &Path) -> Result<(), ArchiveFsError> {
    let relative = path.strip_prefix(root).map_err(|_| {
        ArchiveFsError::Config("TOSEC materialized path escaped its managed root".to_string())
    })?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(ArchiveFsError::Config(
                "unsafe TOSEC materialized path".to_string(),
            ));
        };
        current.push(component);
        if let Ok(metadata) = std::fs::symlink_metadata(&current)
            && metadata.file_type().is_symlink()
        {
            return Err(ArchiveFsError::Config(format!(
                "TOSEC materialized path contains a symbolic link: {}",
                current.display()
            )));
        }
    }
    Ok(())
}

fn resolve_inventory_dat_path(root: &Path, relative: &Path) -> Result<PathBuf, ArchiveFsError> {
    if !is_normal_relative_path(relative)
        || relative
            .extension()
            .and_then(|extension| extension.to_str())
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("dat"))
    {
        return Err(ArchiveFsError::Config(format!(
            "unsafe TOSEC DAT path: {}",
            relative.display()
        )));
    }
    let root_metadata = std::fs::symlink_metadata(root)
        .map_err(|error| ArchiveFsError::io(root.to_path_buf(), error))?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(ArchiveFsError::Config(
            "TOSEC release-pack root is not a real directory".to_string(),
        ));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| ArchiveFsError::io(root.to_path_buf(), error))?;
    let mut current = canonical_root.clone();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(ArchiveFsError::Config("unsafe TOSEC DAT path".to_string()));
        };
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current)
            .map_err(|error| ArchiveFsError::io(current.clone(), error))?;
        if metadata.file_type().is_symlink() {
            return Err(ArchiveFsError::Config(
                "TOSEC DAT path contains a symbolic link".to_string(),
            ));
        }
    }
    let metadata = std::fs::symlink_metadata(&current)
        .map_err(|error| ArchiveFsError::io(current.clone(), error))?;
    if !metadata.is_file() || metadata.len() > crate::dat::limits::DEFAULT_MAX_FILE_SIZE {
        return Err(ArchiveFsError::Config(
            "TOSEC DAT is missing, non-regular, or oversized".to_string(),
        ));
    }
    let canonical = std::fs::canonicalize(&current)
        .map_err(|error| ArchiveFsError::io(current.clone(), error))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(ArchiveFsError::Config(
            "TOSEC DAT escapes the release-pack root".to_string(),
        ));
    }
    Ok(canonical)
}

fn encode_snapshot(
    manifest: &TosecSnapshotManifest,
    dats: &[(TosecManagedDat, Vec<u8>)],
) -> Result<Vec<u8>, ArchiveFsError> {
    let manifest_bytes = serde_json::to_vec(manifest).map_err(|error| {
        ArchiveFsError::Config(format!("could not encode TOSEC manifest: {error}"))
    })?;
    let mut output = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut output);
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_bytes.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_cksum();
        builder
            .append_data(&mut header, "manifest.json", manifest_bytes.as_slice())
            .map_err(|error| {
                ArchiveFsError::Config(format!("could not encode TOSEC snapshot: {error}"))
            })?;
        for (metadata, bytes) in dats {
            let archive_path = PathBuf::from("dats").join(&metadata.relative_path);
            let archive_path = archive_path.to_string_lossy();
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_cksum();
            builder
                .append_data(&mut header, archive_path.as_ref(), bytes.as_slice())
                .map_err(|error| {
                    ArchiveFsError::Config(format!("could not encode TOSEC DAT: {error}"))
                })?;
        }
        builder.finish().map_err(|error| {
            ArchiveFsError::Config(format!("could not finish TOSEC snapshot: {error}"))
        })?;
    }
    Ok(output)
}

fn decode_snapshot(bytes: &[u8]) -> Result<TosecManagedSnapshot, ArchiveFsError> {
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut manifest_bytes = None;
    let mut members = BTreeMap::<PathBuf, Vec<u8>>::new();
    let mut examined = 0usize;
    for entry in archive.entries().map_err(|error| {
        ArchiveFsError::Config(format!("invalid TOSEC snapshot archive: {error}"))
    })? {
        examined += 1;
        if examined > MAX_TOSEC_SNAPSHOT_MEMBERS + 1 {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot has too many members".to_string(),
            ));
        }
        let mut entry = entry.map_err(|error| {
            ArchiveFsError::Config(format!("invalid TOSEC snapshot member: {error}"))
        })?;
        if !entry.header().entry_type().is_file() {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot contains a non-file member".to_string(),
            ));
        }
        let path = entry
            .path()
            .map_err(|error| {
                ArchiveFsError::Config(format!("invalid TOSEC snapshot path: {error}"))
            })?
            .into_owned();
        if path.is_absolute()
            || !path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot contains an unsafe path".to_string(),
            ));
        }
        let size = entry.size();
        if size > MAX_TOSEC_SNAPSHOT_DAT_BYTES {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot member is oversized".to_string(),
            ));
        }
        let mut member = Vec::with_capacity(size as usize);
        entry.read_to_end(&mut member).map_err(|error| {
            ArchiveFsError::Config(format!("could not read TOSEC snapshot member: {error}"))
        })?;
        if member.len() as u64 != size {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot member was truncated".to_string(),
            ));
        }
        if path == Path::new("manifest.json") {
            if manifest_bytes.replace(member).is_some() {
                return Err(ArchiveFsError::Config(
                    "TOSEC snapshot has duplicate manifest".to_string(),
                ));
            }
        } else if path.components().next() == Some(Component::Normal("dats".as_ref())) {
            let mut components = path.components();
            components.next();
            let dat_path: PathBuf = components.map(|component| component.as_os_str()).collect();
            if !is_normal_relative_path(&dat_path) || members.insert(dat_path, member).is_some() {
                return Err(ArchiveFsError::Config(
                    "TOSEC snapshot has duplicate or unsafe DAT member".to_string(),
                ));
            }
        } else {
            return Err(ArchiveFsError::Config(
                "TOSEC snapshot contains an unexpected member".to_string(),
            ));
        }
    }
    let manifest: TosecSnapshotManifest = serde_json::from_slice(
        &manifest_bytes
            .ok_or_else(|| ArchiveFsError::Config("TOSEC snapshot has no manifest".to_string()))?,
    )
    .map_err(|error| ArchiveFsError::Config(format!("invalid TOSEC snapshot manifest: {error}")))?;
    if manifest.schema_version != TOSEC_SNAPSHOT_SCHEMA_VERSION
        || manifest.dats.len() > MAX_TOSEC_SNAPSHOT_MEMBERS
    {
        return Err(ArchiveFsError::Config(
            "unsupported TOSEC snapshot schema or size".to_string(),
        ));
    }
    if manifest.dats.len() != members.len() {
        return Err(ArchiveFsError::Config(
            "TOSEC snapshot manifest/member mismatch".to_string(),
        ));
    }
    let mut dats = Vec::with_capacity(manifest.dats.len());
    for metadata in manifest.dats {
        let bytes = members.remove(&metadata.relative_path).ok_or_else(|| {
            ArchiveFsError::Config(format!(
                "missing TOSEC DAT member: {}",
                metadata.relative_path.display()
            ))
        })?;
        let digest = sha256_bytes(&bytes);
        if digest != metadata.content_sha256 {
            return Err(ArchiveFsError::Config(format!(
                "TOSEC DAT digest mismatch: {}",
                metadata.relative_path.display()
            )));
        }
        dats.push((metadata, bytes));
    }
    Ok(TosecManagedSnapshot {
        pack_id: manifest.pack_id,
        release_version: manifest.release_version,
        selected_groups: manifest.selected_groups,
        imported_unix_seconds: manifest.imported_unix_seconds,
        source_path: manifest.source_path,
        dats,
    })
}

fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ---------------------------------------------------------------------------
// Registration into the existing DAT source registry
// ---------------------------------------------------------------------------

/// Exact provenance retained for one registered TOSEC DAT. Answers "why does
/// this DAT apply?" without flattening TOSEC into an anonymous XML file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecDatProvenance {
    pub pack_id: String,
    pub relative_path: PathBuf,
    pub content_sha256: Option<String>,
    /// The authoritative system name parsed from the DAT header.
    pub tosec_header_name: String,
    pub tosec_version: Option<String>,
}

impl TosecDatProvenance {
    pub fn summary(&self) -> String {
        format!(
            "TOSEC release pack {} ({}); relative path {}; sha256 {}; header '{}' version {}",
            self.pack_id,
            "user-supplied local pack",
            self.relative_path.display(),
            self.content_sha256.as_deref().unwrap_or("not hashed"),
            self.tosec_header_name,
            self.tosec_version.as_deref().unwrap_or("unknown"),
        )
    }
}

/// One successfully registered selected DAT.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredTosecDat {
    pub entry: DatSourceConfigEntry,
    pub provenance: TosecDatProvenance,
}

/// The outcome of applying a pack selection to the DAT source registry.
/// Every selected DAT is reported individually; nothing is silently dropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TosecRegistrationOutcome {
    pub registered: Vec<RegisteredTosecDat>,
    /// Selected DATs whose current bytes are already represented by an
    /// existing source.  They are satisfied without replacing or duplicating
    /// the user's source.
    pub already_registered: Vec<PathBuf>,
    /// Entries this exact pack previously created but whose group is no
    /// longer selected. User-local and other-provider entries never appear
    /// here.
    pub removed: Vec<DatSourceConfigEntry>,
    /// TOSEC-ISO/PIX entries remain visible in the inventory but are outside
    /// the classic-media authority boundary of this adapter.
    pub deferred: Vec<(PathBuf, String)>,
    /// An existing source was deliberately preserved because it conflicts
    /// with the selected pack entry.
    pub conflicts: Vec<(PathBuf, String)>,
    /// Actual registration errors (bad path, parse failure, vanished file,
    /// and similar failures), distinct from intentional deferral/conflict.
    pub failed: Vec<(PathBuf, String)>,
}

fn registration_id(pack: &PersistedTosecPack, dat: &TosecPackDat) -> String {
    use sha2::{Digest, Sha256};

    // A registry identity belongs to this pack location and DAT path, rather
    // than to the inventory-time digest. The latter can legitimately change
    // before registration; using it here would retain a stale source entry
    // instead of replacing it with the freshly validated artifact.
    let mut hasher = Sha256::new();
    hasher.update(pack.pack_id.as_bytes());
    hasher.update([0]);
    hasher.update(dat.relative_path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let short: String = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("tosec-pack-{short}")
}

fn resolve_selected_dat_path(
    pack: &PersistedTosecPack,
    dat: &TosecPackDat,
) -> Result<PathBuf, String> {
    if !is_normal_relative_path(&dat.relative_path)
        || !dat
            .relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("dat"))
    {
        return Err("the persisted DAT path is not a safe relative path".to_string());
    }
    let root_metadata = std::fs::symlink_metadata(&pack.root_path)
        .map_err(|error| format!("cannot inspect release-pack root: {error}"))?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err("the release-pack root is no longer a real directory".to_string());
    }
    let canonical_root = std::fs::canonicalize(&pack.root_path)
        .map_err(|error| format!("cannot resolve release-pack root: {error}"))?;
    if canonical_root != pack.root_path {
        return Err("the release-pack root changed; rescan it before registering DATs".to_string());
    }

    let mut current = canonical_root.clone();
    for component in dat.relative_path.components() {
        let Component::Normal(component) = component else {
            return Err("the persisted DAT path is not a safe relative path".to_string());
        };
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current)
            .map_err(|error| format!("cannot inspect selected DAT path: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err("selected DAT path contains a symbolic link".to_string());
        }
    }
    let metadata = std::fs::symlink_metadata(&current)
        .map_err(|error| format!("cannot inspect selected DAT: {error}"))?;
    if !metadata.is_file() {
        return Err("selected DAT is no longer a regular file".to_string());
    }
    let parser_limit = crate::dat::limits::DatLimits::default().max_file_size;
    if metadata.len() > parser_limit {
        return Err(format!(
            "selected DAT exceeds the bounded parser/hash limit of {parser_limit} bytes"
        ));
    }
    let canonical_dat = std::fs::canonicalize(&current)
        .map_err(|error| format!("cannot resolve selected DAT: {error}"))?;
    if !canonical_dat.starts_with(&canonical_root) {
        return Err("selected DAT escapes the release-pack root".to_string());
    }
    Ok(canonical_dat)
}

/// The id of an enabled, user-local FILE source that the verifier will really
/// read and that holds exactly the bytes of `dat` (same file name, equal
/// SHA-256). Only same-named files are hashed, so the check stays bounded.
///
/// Deliberately narrow, because a false match leaves the selected DAT
/// registered nowhere:
/// - only entries the registry actually loads (valid, unique IDs) count;
/// - only file sources: a folder source is read with its own caps and order,
///   so a same-named file inside one is not proof the verifier uses it;
/// - the path must pass the verifier's own path policy (no symlink in any
///   component, a regular file);
/// - entries owned by a TOSEC release pack or any other EmuWiz workflow never
///   count: they can be removed by that workflow, and a DAT skipped here would
///   then silently lose its only registration.
fn user_file_source_with_same_bytes(sources: &DatSourcesConfig, dat: &Path) -> Option<String> {
    let name = dat.file_name()?;
    let digest = sha256_file_bounded(dat).ok().flatten()?;
    let (registry, _) = crate::dat::sources::DatSourceRegistry::from_config(sources);
    for entry in registry.sorted_all() {
        if !entry.enabled
            || entry.kind != DatSourceKind::File
            || entry.ownership != DatSourceOwnership::UserLocal
            || entry.path.file_name() != Some(name)
            || entry.path == dat
        {
            continue;
        }
        if crate::dat::sources::validation::validate_dat_path(&entry.path, DatSourceKind::File)
            .is_err()
        {
            continue;
        }
        if sha256_file_bounded(&entry.path).ok().flatten().as_deref() == Some(digest.as_str()) {
            return Some(entry.id.clone());
        }
    }
    None
}

/// Registers every selected DAT of one pack into `sources`, validating each
/// through the existing classic-TOSEC import path (bounded parser, internal
/// ecosystem gate, artifact digest, collision-preserving index). Re-registering
/// replaces this pack's earlier entry for the same DAT; entries from other
/// sources are never touched. The pack itself is only ever read.
pub fn register_selected_tosec_dats(
    pack: &PersistedTosecPack,
    sources: &mut DatSourcesConfig,
    now_unix_seconds: u64,
) -> TosecRegistrationOutcome {
    register_dats_keeping(pack, sources, now_unix_seconds, &[])
}

fn register_dats_keeping(
    pack: &PersistedTosecPack,
    sources: &mut DatSourcesConfig,
    now_unix_seconds: u64,
    unusable: &[UnusableDat],
) -> TosecRegistrationOutcome {
    let mut outcome = TosecRegistrationOutcome::default();
    if pack.availability() == PackAvailability::Missing {
        // Honest failure: the folder disappeared. Nothing is registered and
        // nothing is deleted from the configuration either.
        for dat in pack.selected_dats() {
            outcome.failed.push((
                dat.relative_path.clone(),
                "the release pack folder is no longer available".to_string(),
            ));
        }
        return outcome;
    }
    let mut first_time = BTreeSet::new();
    let selected_paths: BTreeSet<PathBuf> = pack
        .selected_dats()
        .map(|dat| dat.relative_path.clone())
        .collect();
    for dat in pack.selected_dats() {
        let absolute = match resolve_selected_dat_path(pack, dat) {
            Ok(path) => path,
            Err(error) => {
                outcome.failed.push((dat.relative_path.clone(), error));
                continue;
            }
        };
        match import_tosec_dat(&absolute) {
            Ok(imported) => {
                let provenance = TosecDatProvenance {
                    pack_id: pack.pack_id.clone(),
                    relative_path: dat.relative_path.clone(),
                    content_sha256: Some(imported.artifact_sha256.clone()),
                    tosec_header_name: imported.system_name.clone(),
                    tosec_version: imported.upstream_version.clone(),
                };
                let absolute_text = absolute.to_string_lossy().into_owned();
                let ownership = DatSourceOwnership::ImportedTosecReleasePack {
                    pack_id: pack.pack_id.clone(),
                    relative_path: dat.relative_path.clone(),
                };
                // An entry of this pack and path keeps the id it has: an
                // update may have given it the id of the catalogue it took
                // over (see supersede_pack_registrations), which saved matches
                // name.
                let id = sources
                    .sources
                    .iter()
                    .flatten()
                    .find(|existing| existing.ownership == ownership)
                    .map_or_else(
                        || registration_id(pack, dat),
                        |existing| existing.id.clone(),
                    );
                let existing = sources
                    .sources
                    .iter()
                    .flatten()
                    .find(|existing| existing.path == absolute_text || existing.id == id);
                // The user may already have registered these exact bytes as
                // their own DAT file under another path. A second registration
                // of identical content would double every match, so it is
                // satisfied, not added (see user_file_source_with_same_bytes
                // for what deliberately does not count).
                if existing.is_none()
                    && user_file_source_with_same_bytes(sources, &absolute).is_some()
                {
                    outcome.already_registered.push(dat.relative_path.clone());
                    continue;
                }
                if let Some(existing) = existing {
                    if existing.path == absolute_text {
                        if existing.ownership.is_user_local() {
                            outcome.already_registered.push(dat.relative_path.clone());
                            continue;
                        }
                        if existing.id == id
                            && existing.ownership == ownership
                            && existing
                                .origin
                                .as_deref()
                                .is_some_and(|origin| origin.contains(&imported.artifact_sha256))
                        {
                            outcome.already_registered.push(dat.relative_path.clone());
                            continue;
                        }
                        if existing.id == id && existing.ownership == ownership {
                            // This pack owns the entry and the bytes changed;
                            // replace it below so provenance follows the
                            // artifact actually parsed now.
                        } else {
                            outcome.conflicts.push((
                                dat.relative_path.clone(),
                                "the selected DAT path is already owned by another source; the existing entry was preserved".to_string(),
                            ));
                            continue;
                        }
                    } else if existing.id == id && existing.ownership == ownership {
                        // The same pack was taken into use before, so this is
                        // the same catalogue from then. Unchanged, it stays as
                        // it is and its games need no new check; otherwise the
                        // new file takes its place below.
                        if sha256_file_bounded(Path::new(&existing.path))
                            .ok()
                            .flatten()
                            .as_deref()
                            == Some(imported.artifact_sha256.as_str())
                        {
                            outcome.already_registered.push(dat.relative_path.clone());
                            continue;
                        }
                    } else {
                        outcome.conflicts.push((
                            dat.relative_path.clone(),
                            "the generated TOSEC source ID is already used by a different local DAT source; the existing entry was preserved".to_string(),
                        ));
                        continue;
                    }
                }
                let earlier = existing.cloned();
                let mut entry = DatSourceConfigEntry {
                    id: id.clone(),
                    display_name: dat.raw_catalogue_name.clone(),
                    path: absolute_text,
                    kind: DatSourceKind::File,
                    ownership,
                    enabled: Some(true),
                    priority: Some(DEFAULT_DAT_PRIORITY),
                    platform: None,
                    platform_recognised_from_header: None,
                    platform_recognised_batch: None,
                    platform_recognised_platform: None,
                    platform_set_by: None,
                    platform_set_from: None,
                    platform_automatic_declined: None,
                    origin: Some(provenance.summary()),
                    added_unix_seconds: Some(now_unix_seconds),
                    health_state: None,
                    health_last_validated_unix_seconds: None,
                    health_detail: None,
                    health_entry_count: None,
                    health_rom_count: None,
                    health_file_count: None,
                    health_formats: None,
                    health_observed_size_bytes: None,
                    health_observed_modified_unix_seconds: None,
                    health_observed_modified_subsec_nanos: None,
                    health_arcade_catalogue_revisions: None,
                    health_header_name: None,
                    health_header_ecosystem: None,
                    health_header_observed: None,
                    health_comparable_checksums: None,
                    unknown_fields: toml::Table::new(),
                };
                match &earlier {
                    Some(earlier) => carry_choices(&mut entry, earlier),
                    None => {
                        first_time.insert(id.clone());
                    }
                }
                let sources_list = sources.sources.get_or_insert_with(Vec::new);
                sources_list.retain(|existing| existing.id != id);
                sources_list.push(entry.clone());
                outcome
                    .registered
                    .push(RegisteredTosecDat { entry, provenance });
            }
            Err(error) => match error {
                crate::identity_source::tosec::TosecImportError::OutOfScope {
                    catalogue_kind,
                    ..
                } => outcome.deferred.push((
                    dat.relative_path.clone(),
                    format!("deferred TOSEC {catalogue_kind} catalogue"),
                )),
                error => outcome
                    .failed
                    .push((dat.relative_path.clone(), error.to_string())),
            },
        }
    }
    if let Some(sources_list) = sources.sources.as_mut() {
        sources_list.retain(|entry| {
            let Some((pack_id, relative_path)) = entry.ownership.imported_tosec_release_pack()
            else {
                return true;
            };
            if pack_id != pack.pack_id || selected_paths.contains(relative_path) {
                return true;
            }
            // The new file of this one is damaged: the working version stays.
            if unusable
                .iter()
                .any(|dat| dat.earlier_version(entry, &pack.pack_id) == InUse::Working)
            {
                return true;
            }
            outcome.removed.push(entry.clone());
            false
        });
        // A newer version under another file name takes over the choices, also
        // when the older file is still in the folder. The latest one counts.
        let mut earlier: Vec<DatSourceConfigEntry> = outcome.removed.clone();
        let own = |entry: &&DatSourceConfigEntry| {
            let owner = entry.ownership.imported_tosec_release_pack();
            owner.is_some_and(|(id, _)| id == pack.pack_id) && !first_time.contains(&entry.id)
        };
        earlier.extend(sources_list.iter().filter(own).cloned());
        earlier.sort_by_key(|entry| change::release_date(&entry.display_name).map(str::to_owned));
        let new: Vec<_> = outcome.registered.iter().map(|new| &new.entry).collect();
        let new = change::ByName::new(new.iter().filter_map(|entry| {
            let (_, path) = entry.ownership.imported_tosec_release_pack()?;
            let of = (entry.display_name.as_str(), path, entry.id.as_str());
            first_time.contains(&entry.id).then_some(of)
        }));
        let mut took_over: BTreeMap<String, String> = BTreeMap::new();
        for from in &earlier {
            if let Some((_, path)) = from.ownership.imported_tosec_release_pack()
                && let Some(id) = new.newer_version_of(&from.display_name, path)
                && let Some(entry) = sources_list.iter_mut().find(|entry| entry.id == id)
            {
                carry_choices(entry, from);
                // A newer version that replaced a removed one keeps its id,
                // so matches saved with the older one still name a catalogue
                // in the list (see supersede_pack_registrations).
                if outcome.removed.iter().any(|gone| gone.id == from.id) {
                    took_over.insert(id.to_string(), from.id.clone());
                }
            }
        }
        for (new_id, old_id) in &took_over {
            let taken = sources_list.iter().any(|entry| entry.id == *old_id);
            if !taken && let Some(entry) = sources_list.iter_mut().find(|entry| entry.id == *new_id)
            {
                entry.id = old_id.clone();
                for registered in &mut outcome.registered {
                    if registered.entry.id == *new_id {
                        registered.entry.id = old_id.clone();
                    }
                }
            }
        }
    }
    outcome
}

/// Convenience: loads the on-disk DAT source registry, applies one pack's
/// selection, saves it back durably, and returns the outcome.
pub fn apply_selection_to_registry(
    pack: &PersistedTosecPack,
    registry_path: &Path,
    now_unix_seconds: u64,
) -> Result<TosecRegistrationOutcome, ArchiveFsError> {
    apply_selection_keeping(pack, registry_path, now_unix_seconds, &[])
}

fn apply_selection_keeping(
    pack: &PersistedTosecPack,
    registry_path: &Path,
    now_unix_seconds: u64,
    unusable: &[UnusableDat],
) -> Result<TosecRegistrationOutcome, ArchiveFsError> {
    let (mut sources, revision) =
        crate::dat::sources::load_dat_sources_config_with_revision(registry_path)?;
    let outcome = register_dats_keeping(pack, &mut sources, now_unix_seconds, unusable);
    crate::dat::sources::save_dat_sources_config_if_unchanged(registry_path, &revision, &sources)
        .map_err(|error| match error {
        crate::dat::sources::DatSourcesSaveError::Failed(error) => error,
        other => ArchiveFsError::Config(other.to_string()),
    })?;
    Ok(outcome)
}

/// What replacing an older pack's registrations with a newer pack's did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SupersedeOutcome {
    /// Older registrations removed because the newer pack holds the same
    /// catalogue (their on/off choice, priority and platform were carried over).
    pub replaced: usize,
    /// Registrations of other packs that the new pack does not certainly hold:
    /// left exactly as they were, never dropped on a guess.
    pub kept: usize,
    /// Packs of which every registration was replaced.
    pub emptied: BTreeSet<String>,
    /// A copy of the registry as it was before the change, for Undo.
    pub backup: Option<PathBuf>,
}

/// Replaces the registrations of other packs with the matching ones owned by
/// `new_pack_id`, as `change::replaced` decides. A user-added source or one
/// owned by another workflow is never touched.
pub fn supersede_pack_registrations(
    sources: &mut DatSourcesConfig,
    new_pack_id: &str,
) -> SupersedeOutcome {
    let mut outcome = SupersedeOutcome::default();
    let Some(list) = sources.sources.as_mut() else {
        return outcome;
    };
    let replaced: BTreeMap<usize, usize> = {
        let newer = change::ByName::new(list.iter().enumerate().filter_map(|(index, entry)| {
            let (pack, path) = entry.ownership.imported_tosec_release_pack()?;
            (pack == new_pack_id).then_some((entry.display_name.as_str(), path, index))
        }));
        let listed = list.iter().map(|entry| change::Listed {
            ownership: &entry.ownership,
            name: &entry.display_name,
            origin: entry.origin.as_deref(),
        });
        let digest_of = |index: usize| change::noted_digest(list[index].origin.as_deref()?);
        change::replaced(new_pack_id, &newer, digest_of, listed)
            .into_iter()
            .map(|one| (one.at, one.by))
            .collect()
    };
    let mut kept = BTreeSet::new();
    for (index, entry) in list.iter().enumerate() {
        let Some((pack, _)) = entry.ownership.imported_tosec_release_pack() else {
            continue;
        };
        if replaced.contains_key(&index) {
            outcome.emptied.insert(pack.to_string());
        } else if pack != new_pack_id {
            outcome.kept += 1;
            kept.insert(pack.to_string());
        }
    }
    outcome.emptied.retain(|pack| !kept.contains(pack));
    outcome.replaced = replaced.len();
    for (old, new) in &replaced {
        let old = list[*old].clone();
        carry_choices(&mut list[*new], &old);
    }
    // The newer catalogue takes over the older one's id as well, so that the
    // matches saved with the older one still name a catalogue in the list:
    // they are then "catalogue changed, check again" against it instead of
    // matches whose catalogue is gone, which counted their games as having
    // no list at all. When several older ones are replaced by one newer
    // catalogue, the first keeps its id; the others go as before.
    let mut adopted = BTreeSet::new();
    for (old, new) in &replaced {
        if adopted.insert(*new) {
            list[*new].id = list[*old].id.clone();
        }
    }
    let mut place = 0..;
    list.retain(|_| {
        place
            .next()
            .is_none_or(|place| !replaced.contains_key(&place))
    });
    outcome
}

/// [`supersede_pack_registrations`] on the saved registry, with a dated copy
/// of the registry kept first so the change can be undone.
pub fn supersede_in_registry(
    registry_path: &Path,
    new_pack_id: &str,
    now_unix_seconds: u64,
) -> Result<SupersedeOutcome, ArchiveFsError> {
    let (mut sources, revision) =
        crate::dat::sources::load_dat_sources_config_with_revision(registry_path)?;
    let mut outcome = supersede_pack_registrations(&mut sources, new_pack_id);
    if outcome.replaced == 0 {
        return Ok(outcome);
    }
    let backup = PathBuf::from(format!(
        "{}.before-pack-update-{now_unix_seconds}",
        registry_path.display()
    ));
    keep_copy(registry_path, &backup)?;
    crate::dat::sources::save_dat_sources_config_if_unchanged(registry_path, &revision, &sources)
        .map_err(|error| match error {
        crate::dat::sources::DatSourcesSaveError::Failed(error) => error,
        other => ArchiveFsError::Config(other.to_string()),
    })?;
    outcome.backup = Some(backup);
    Ok(outcome)
}

/// The record of one replace-in-place pack update, kept next to the dated copy
/// of the catalogue list so the update can be undone in one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackUpdateJournal {
    pub new_pack_id: String,
    /// The older packs' saved records, as they were before the update.
    pub older_packs: Vec<PersistedTosecPack>,
    /// The catalogue list as it was before the update.
    pub registry_copy: PathBuf,
    pub created_unix_seconds: u64,
    /// The copy is from before anything was changed, so what it holds of the
    /// new pack comes back as well.
    #[serde(default)]
    pub copied_first: bool,
    /// What the update took off the list, each with the entry of the new
    /// release that took its place, if one did. `None`: written before the
    /// update ended, or by a version that did not note it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<BTreeMap<String, Option<String>>>,
}

/// A copy of the catalogue list, written as safely as the list itself.
fn keep_copy(registry_path: &Path, copy: &Path) -> Result<(), ArchiveFsError> {
    let text = if registry_path.exists() {
        std::fs::read_to_string(registry_path)
            .map_err(|error| ArchiveFsError::io(registry_path.to_path_buf(), error))?
    } else {
        String::new()
    };
    crate::atomic_write_text(copy, &text)
}

fn read_journal(path: &Path) -> Result<PackUpdateJournal, ArchiveFsError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| ArchiveFsError::io(path.to_path_buf(), error))?;
    serde_json::from_str(&text).map_err(|error| ArchiveFsError::Config(error.to_string()))
}

/// Keeps a copy of the catalogue list and the record to undo with, before a
/// pack is used. Without them nothing may be changed. When using this pack was
/// begun before and did not end, the copy from before that is the one to keep.
pub fn prepare_undo(
    registry_path: &Path,
    new_pack_id: &str,
    older_packs: Vec<PersistedTosecPack>,
    now_unix_seconds: u64,
) -> Result<PathBuf, ArchiveFsError> {
    if let Some((path, journal)) = latest_pack_update_journal(registry_path)
        && journal.new_pack_id == new_pack_id
        && journal.how_it_ended() == PackUse::Unfinished
        && journal.registry_copy.is_file()
    {
        return Ok(path);
    }
    let copy = PathBuf::from(format!(
        "{}.before-pack-update-{now_unix_seconds}-first",
        registry_path.display()
    ));
    keep_copy(registry_path, &copy)?;
    write_pack_update_journal(&PackUpdateJournal {
        new_pack_id: new_pack_id.to_string(),
        older_packs,
        registry_copy: copy,
        created_unix_seconds: now_unix_seconds,
        copied_first: true,
        taken: None,
    })
}

/// The pack is in use: notes what that took off the list, so that Undo can
/// tell it from what the person removes later.
pub fn finish_undo_record(registry_path: &Path, journal_path: &Path) -> Result<(), ArchiveFsError> {
    let mut journal = read_journal(journal_path)?;
    let load = |path: &Path| {
        crate::dat::sources::load_dat_sources_config_with_revision(path)
            .map(|(config, _)| config.sources.unwrap_or_default())
    };
    let (before, now) = (load(&journal.registry_copy)?, load(registry_path)?);
    let newer = newer_entries(&now, &journal.new_pack_id);
    let taken = before
        .iter()
        .filter(|entry| !now.iter().any(|kept| kept.id == entry.id))
        .filter_map(|entry| {
            let (_, path) = entry.ownership.imported_tosec_release_pack()?;
            let place = newer.newer_version_of(&entry.display_name, path);
            Some((entry.id.clone(), place.map(|new| new.id.clone())))
        })
        .collect();
    journal.taken = Some(taken);
    write_pack_update_journal(&journal).map(|_| ())
}

/// The pack could not be used: a record of nothing is not kept. One that was
/// begun earlier and did change the list stays.
pub fn drop_unused_undo_record(registry_path: &Path, journal_path: &Path) {
    let same = read_journal(journal_path).is_ok_and(|journal| {
        std::fs::read_to_string(&journal.registry_copy).ok()
            == Some(std::fs::read_to_string(registry_path).unwrap_or_default())
    });
    if same {
        let _ = std::fs::remove_file(journal_path);
    }
}

fn newer_entries<'a>(
    list: &'a [DatSourceConfigEntry],
    pack_id: &str,
) -> change::ByName<'a, &'a DatSourceConfigEntry> {
    change::ByName::new(list.iter().filter_map(|entry| {
        let (pack, path) = entry.ownership.imported_tosec_release_pack()?;
        (pack == pack_id).then_some((entry.display_name.as_str(), path, entry))
    }))
}

/// How taking a pack into use ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackUse {
    /// EmuWiz was closed or failed on the way.
    Unfinished,
    Finished,
    Undone,
}

impl PackUpdateJournal {
    fn how_it_ended(&self) -> PackUse {
        if self.copied_first && self.taken.is_none() {
            PackUse::Unfinished
        } else {
            PackUse::Finished
        }
    }
}

/// The pack that was taken into use last, and how that ended.
pub fn last_pack_use(registry_path: &Path) -> Option<(String, PackUse)> {
    let undone = journals(registry_path, ".journal.json.undone")
        .into_iter()
        .map(|(_, journal)| (journal, PackUse::Undone));
    let standing = journals(registry_path, ".journal.json")
        .into_iter()
        .map(|(_, journal)| {
            let ended = journal.how_it_ended();
            (journal, ended)
        });
    undone
        .chain(standing)
        .max_by_key(|(journal, _)| journal.created_unix_seconds)
        .map(|(journal, ended)| (journal.new_pack_id, ended))
}

fn journal_path_for(registry_copy: &Path) -> PathBuf {
    PathBuf::from(format!("{}.journal.json", registry_copy.display()))
}

/// Writes the journal beside the dated copy (atomically).
pub fn write_pack_update_journal(journal: &PackUpdateJournal) -> Result<PathBuf, ArchiveFsError> {
    let path = journal_path_for(&journal.registry_copy);
    let text = serde_json::to_string_pretty(journal)
        .map_err(|error| ArchiveFsError::Config(error.to_string()))?;
    crate::atomic_write_text(&path, &text)?;
    Ok(path)
}

/// The newest journal next to `registry_path` whose update has not been undone.
pub fn latest_pack_update_journal(registry_path: &Path) -> Option<(PathBuf, PackUpdateJournal)> {
    journals(registry_path, ".journal.json")
        .into_iter()
        .max_by_key(|(_, journal)| journal.created_unix_seconds)
}

fn journals(registry_path: &Path, ending: &str) -> Vec<(PathBuf, PackUpdateJournal)> {
    let (Some(dir), Some(name)) = (registry_path.parent(), registry_path.file_name()) else {
        return Vec::new();
    };
    let stem = format!("{}.before-pack-update-", name.to_string_lossy());
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&stem) && name.ends_with(ending)
        })
        .filter_map(|entry| Some((entry.path(), read_journal(&entry.path()).ok()?)))
        .collect()
}

/// What undoing a pack update did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PackUpdateUndo {
    pub restored_entries: usize,
    pub removed_entries: usize,
    pub restored_packs: Vec<PersistedTosecPack>,
}

/// Puts back the catalogue entries the update replaced and removes the entries
/// it created for the new pack. What the person chose since stays: the on/off,
/// priority and system of an entry as they are today go to the one that comes
/// back for it, and an entry removed since does not come back. Every other
/// entry is left as it is now. A copy of the list as it is before this undo is
/// kept. The journal is marked used by renaming it.
pub fn undo_pack_update(
    registry_path: &Path,
    journal_path: &Path,
    now_unix_seconds: u64,
) -> Result<PackUpdateUndo, ArchiveFsError> {
    undo_pack_update_between(registry_path, journal_path, now_unix_seconds, &mut || ())
}

/// How often Undo reads the list again when another save (the catalogue
/// check of the pack just taken into use, on its own thread) changed it
/// between Undo's read and its save. The last refusal is reported and
/// nothing is changed.
const UNDO_TRIES: u32 = 3;

/// [`undo_pack_update`]; `between` runs after each read of the list and
/// before its save, so tests can change the list there as another save would.
fn undo_pack_update_between(
    registry_path: &Path,
    journal_path: &Path,
    now_unix_seconds: u64,
    between: &mut dyn FnMut(),
) -> Result<PackUpdateUndo, ArchiveFsError> {
    let journal = read_journal(journal_path)?;
    let (before, _) =
        crate::dat::sources::load_dat_sources_config_with_revision(&journal.registry_copy)?;
    let before = before.sources.unwrap_or_default();
    let mut tries = UNDO_TRIES;
    let mut outcome = loop {
        let (mut now_config, revision) =
            crate::dat::sources::load_dat_sources_config_with_revision(registry_path)?;
        let mut outcome = PackUpdateUndo::default();
        let before_undo = PathBuf::from(format!(
            "{}.before-pack-update-undo-{now_unix_seconds}",
            registry_path.display()
        ));
        keep_copy(registry_path, &before_undo)?;
        let now = now_config.sources.take().unwrap_or_default();
        let newer = newer_entries(&now, &journal.new_pack_id);
        let mut list = Vec::with_capacity(now.len());
        for entry in &now {
            let of_new_pack = entry
                .ownership
                .imported_tosec_release_pack()
                .is_some_and(|(pack, _)| pack == journal.new_pack_id);
            if !of_new_pack {
                list.push(entry.clone());
                continue;
            }
            // The new pack had it in the list already: only its file goes back.
            match before.iter().find(|old| old.id == entry.id) {
                Some(old) if journal.copied_first => list.push(if old.path == entry.path {
                    entry.clone()
                } else {
                    with_choices_of_today(old, entry)
                }),
                _ => outcome.removed_entries += 1,
            }
        }
        for old in &before {
            let Some((pack, path)) = old.ownership.imported_tosec_release_pack() else {
                continue;
            };
            if !(journal.copied_first || pack != journal.new_pack_id)
                || list.iter().any(|existing| existing.id == old.id)
            {
                continue;
            }
            let in_its_place = match &journal.taken {
                None => newer.newer_version_of(&old.display_name, path),
                Some(taken) => match taken.get(&old.id) {
                    // The update left it: the person removed it since.
                    None => continue,
                    Some(None) => None,
                    Some(Some(new)) => match now.iter().find(|entry| entry.id == *new) {
                        None => continue,
                        found => found,
                    },
                },
            };
            list.push(match in_its_place {
                Some(today) => with_choices_of_today(old, today),
                None => old.clone(),
            });
            outcome.restored_entries += 1;
        }
        // What was there before stands where it stood; what came since, after it.
        let places: BTreeMap<&str, usize> = before
            .iter()
            .enumerate()
            .map(|(place, entry)| (entry.id.as_str(), place))
            .collect();
        list.sort_by_key(|entry| places.get(entry.id.as_str()).copied().unwrap_or(usize::MAX));
        now_config.sources = Some(list);
        between();
        match crate::dat::sources::save_dat_sources_config_if_unchanged(
            registry_path,
            &revision,
            &now_config,
        ) {
            Ok(_) => break outcome,
            // Saved meanwhile by someone else: read it again and redo the undo
            // on what is there now.
            Err(crate::dat::sources::DatSourcesSaveError::ChangedElsewhere) if tries > 1 => {
                tries -= 1;
            }
            Err(crate::dat::sources::DatSourcesSaveError::Failed(error)) => return Err(error),
            Err(other) => return Err(ArchiveFsError::Config(other.to_string())),
        }
    };
    outcome.restored_packs = journal.older_packs.clone();
    let used = PathBuf::from(format!("{}.undone", journal_path.display()));
    std::fs::rename(journal_path, used)
        .map_err(|error| ArchiveFsError::io(journal_path.to_path_buf(), error))?;
    Ok(outcome)
}

/// The on/off, priority and system of the version that `entry` replaces.
fn carry_choices(entry: &mut DatSourceConfigEntry, from: &DatSourceConfigEntry) {
    entry.enabled = from.enabled.or(entry.enabled);
    entry.priority = from.priority.or(entry.priority);
    if from.platform.is_some() || from.platform_automatic_declined == Some(true) {
        copy_system(entry, from);
    }
}

fn copy_system(entry: &mut DatSourceConfigEntry, from: &DatSourceConfigEntry) {
    entry.platform = from.platform.clone();
    entry.platform_set_by = from.platform_set_by.clone();
    entry.platform_automatic_declined = from.platform_automatic_declined;
    entry.platform_recognised_from_header = from.platform_recognised_from_header.clone();
    entry.platform_recognised_batch = from.platform_recognised_batch.clone();
    entry.platform_recognised_platform = from.platform_recognised_platform.clone();
}

/// `old` as it comes back, with what the person has chosen for `today`.
fn with_choices_of_today(
    old: &DatSourceConfigEntry,
    today: &DatSourceConfigEntry,
) -> DatSourceConfigEntry {
    let mut back = old.clone();
    back.enabled = today.enabled.or(back.enabled);
    back.priority = today.priority.or(back.priority);
    if today.platform_set_by.is_some() || today.platform_automatic_declined == Some(true) {
        copy_system(&mut back, today);
    }
    back
}

pub mod attempts;
pub mod background;
pub mod change;
pub mod progress;
pub mod suggest;
pub mod unfinished;

#[cfg(test)]
mod tests;

//! Launch-only identity for media with no header identity (ZX Spectrum tapes).
//!
//! Owner decision (2026-11-07): a recognised, structurally valid ZX `.tap` or
//! `.tzx` may launch through RetroArch with a visible "identity unverified"
//! warning, without DAT matching. The key is prefixed [`UNVERIFIED_KEY_PREFIX`]
//! so it can never be mistaken for a verified identity, is bound to the file's
//! content (SHA-256), and both readiness and the click-time preflight and spawn
//! step re-derive it from the file itself (the latter two bypass the cache).

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

use crate::launch::planning::ResolvedIdentity;

/// Marks a launch-only identity that was never verified.
pub const UNVERIFIED_KEY_PREFIX: &str = "unverified:";

/// The only platform this path accepts.
pub const ZX_PLATFORM: &str = "ZX Spectrum";

/// Tape images are small; anything larger is not inspected here.
const MAX_TAPE_BYTES: u64 = 16 * 1024 * 1024;
const CACHE_LIMIT: usize = 256;

type CacheKey = (PathBuf, u64, u128);

fn cache() -> &'static Mutex<HashMap<CacheKey, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_unverified_key(game_key: &str) -> bool {
    game_key.starts_with(UNVERIFIED_KEY_PREFIX)
}

/// The content part of an `unverified:<name>:<digest>` key: the same for
/// the same bytes whatever the file is called, so a rename or move keeps
/// anything stored by it. `None` for any other key.
pub fn unverified_content_digest(game_key: &str) -> Option<&str> {
    let rest = game_key.strip_prefix(UNVERIFIED_KEY_PREFIX)?;
    let digest = rest.rsplit(':').next()?;
    (digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digest)
}

/// Readiness-time identity, cached by (path, size, mtime) so rebuilding the
/// plan never re-reads the file. Preflight and spawn use [`zx_tape_identity_fresh`].
pub fn zx_tape_identity(path: &Path) -> Option<ResolvedIdentity> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let key = (path.to_path_buf(), metadata.len(), mtime);
    if let Ok(guard) = cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone().map(identity_for_key);
    }
    let derived = derive_key(path);
    if let Ok(mut guard) = cache().lock() {
        if guard.len() >= CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(key, derived.clone());
    }
    derived.map(identity_for_key)
}

/// Always reads and validates the file now (click-time preflight and spawn).
pub fn zx_tape_identity_fresh(path: &Path) -> Option<ResolvedIdentity> {
    derive_key(path).map(identity_for_key)
}

fn identity_for_key(game_key: String) -> ResolvedIdentity {
    ResolvedIdentity {
        platform_id: ZX_PLATFORM.to_string(),
        game_key,
    }
}

fn derive_key(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let bytes = read_tape(path, &extension).ok()?;
    let stem: String = path
        .file_stem()?
        .to_str()?
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let digest = Sha256::digest(&bytes);
    let short: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Some(format!("{UNVERIFIED_KEY_PREFIX}{stem}:{short}"))
}

/// Opens without following a final symlink (and without blocking on a FIFO),
/// checks the *opened* handle is a regular file within the size cap, reads it
/// and validates the container structure.
pub fn read_tape(path: &Path, extension: &str) -> Result<Vec<u8>, String> {
    if !matches!(extension, "tap" | "tzx") {
        return Err("not a tape image extension".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.file_type().is_file() {
        return Err("not a regular file".into());
    }
    if metadata.len() == 0 || metadata.len() > MAX_TAPE_BYTES {
        return Err("tape image size is outside the inspected range".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_TAPE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    match extension {
        "tzx" => validate_tzx(&bytes)?,
        _ => validate_tap(&bytes)?,
    }
    Ok(bytes)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes([
        *bytes.get(at)?,
        *bytes.get(at + 1)?,
    ])))
}

fn u24_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(
        usize::from(*bytes.get(at)?)
            | (usize::from(*bytes.get(at + 1)?) << 8)
            | (usize::from(*bytes.get(at + 2)?) << 16),
    )
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes([
        *bytes.get(at)?,
        *bytes.get(at + 1)?,
        *bytes.get(at + 2)?,
        *bytes.get(at + 3)?,
    ]) as usize)
}

/// Total length (id byte included) of the standard TZX block starting at
/// `at`, or `None` for an unknown id or a truncated header.
fn tzx_block_len(bytes: &[u8], at: usize) -> Option<usize> {
    let id = *bytes.get(at)?;
    let p = at + 1;
    Some(match id {
        0x10 => 5 + u16_at(bytes, p + 2)?,
        0x11 => 19 + u24_at(bytes, p + 15)?,
        0x12 => 5,
        0x13 => 2 + 2 * usize::from(*bytes.get(p)?),
        0x14 => 11 + u24_at(bytes, p + 7)?,
        0x15 => 9 + u24_at(bytes, p + 5)?,
        0x18 | 0x19 => 5 + u32_at(bytes, p)?,
        0x20 | 0x23 | 0x24 => 3,
        0x21 | 0x30 => 2 + usize::from(*bytes.get(p)?),
        0x22 | 0x25 | 0x27 => 1,
        0x26 => 3 + 2 * u16_at(bytes, p)?,
        0x28 | 0x32 => 3 + u16_at(bytes, p)?,
        0x2A => 5,
        0x2B => 6,
        0x31 => 3 + usize::from(*bytes.get(p + 1)?),
        0x33 => 2 + 3 * usize::from(*bytes.get(p)?),
        0x35 => 21 + u32_at(bytes, p + 16)?,
        0x4B => 5 + u32_at(bytes, p)?,
        0x5A => 10,
        _ => return None,
    })
}

/// `ZXTape!` + 0x1A + major 1, then a chain of standard blocks that ends
/// exactly at the end of the file.
fn validate_tzx(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 11 || &bytes[..7] != b"ZXTape!" || bytes[7] != 0x1A {
        return Err("missing TZX signature".into());
    }
    if bytes[8] != 1 {
        return Err("unsupported TZX major version".into());
    }
    let mut position = 10;
    let mut blocks = 0usize;
    while position < bytes.len() {
        let length = tzx_block_len(bytes, position).ok_or("unknown or truncated TZX block")?;
        position += length;
        if position > bytes.len() {
            return Err("TZX block runs past the end of the file".into());
        }
        blocks += 1;
    }
    if blocks == 0 {
        return Err("no TZX blocks".into());
    }
    Ok(())
}

/// A TAP is a chain of `u16 length` + data blocks that must end exactly at
/// the end of the file, each block holding at least a flag and a checksum.
fn validate_tap(bytes: &[u8]) -> Result<(), String> {
    let mut position = 0usize;
    let mut blocks = 0usize;
    while position < bytes.len() {
        let length = u16_at(bytes, position).ok_or("truncated block header")?;
        if length < 2 {
            return Err("block too short".into());
        }
        position += 2;
        if position + length > bytes.len() {
            return Err("block runs past the end of the file".into());
        }
        position += length;
        blocks += 1;
    }
    if blocks == 0 {
        return Err("no blocks".into());
    }
    Ok(())
}

/// How many bytes from each end of a large file the content binding reads.
const EDGE_BYTES: u64 = 1024 * 1024;

/// Launch-only identity for a single-file game whose system is established
/// but whose exact game is not (owner, 2026-11-09, generalising the ZX tape
/// decision: catalogue identity must not gate a safe launch). `platform_id`
/// must be the canonical platform the library and any manual choice already
/// give the file; this function never infers one. It accepts the file only
/// when it is a non-empty regular file (opened without following a final
/// symlink or blocking on a FIFO) whose extension that platform's registry
/// entry lists as one of its formats. ZX tapes keep their stricter structural
/// validation. The key is `unverified:`-prefixed and bound to the content:
/// whole-file SHA-256 up to 16 MiB, otherwise size plus the first and last
/// MiB. Never a verified identity; every candidate built from it carries the
/// visible identity-unverified warning.
pub fn platform_media_identity(path: &Path, platform_id: &str) -> Option<ResolvedIdentity> {
    if platform_id == ZX_PLATFORM
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "tap" | "tzx"))
    {
        return zx_tape_identity(path);
    }
    cached(path, platform_id)
}

/// The same answer read from the file now (click-time preflight and spawn).
pub fn platform_media_identity_fresh(path: &Path, platform_id: &str) -> Option<ResolvedIdentity> {
    if platform_id == ZX_PLATFORM
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "tap" | "tzx"))
    {
        return zx_tape_identity_fresh(path);
    }
    platform_media_key(path, platform_id).map(|game_key| ResolvedIdentity {
        platform_id: platform_id.to_string(),
        game_key,
    })
}

fn cached(path: &Path, platform_id: &str) -> Option<ResolvedIdentity> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    // The platform is part of the key: the same file under another system
    // is a different question.
    let mut keyed = path.as_os_str().to_owned();
    keyed.push("\0");
    keyed.push(platform_id);
    let key = (PathBuf::from(keyed), metadata.len(), mtime);
    if let Ok(guard) = cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone().map(|game_key| ResolvedIdentity {
            platform_id: platform_id.to_string(),
            game_key,
        });
    }
    // Read without its turn, the answer is not remembered.
    let turn = crate::identity_source::mounted_reads::turn_for_a_short_read(path);
    let derived = platform_media_key(path, platform_id);
    if turn.is_ok()
        && let Ok(mut guard) = cache().lock()
    {
        if guard.len() >= CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(key, derived.clone());
    }
    derived.map(|game_key| ResolvedIdentity {
        platform_id: platform_id.to_string(),
        game_key,
    })
}

/// What the file's own bytes and format say about the system it is filed
/// under. Folder names, catalogue hints and user choices are never consulted
/// here; this is the "media evidence" tier of the owner's 2026-11-09 policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaSystemEvidence {
    /// A decisive signature or structure names this system, or the file's
    /// format is one only this system uses.
    Agrees,
    /// Decisive evidence names a different system (and nothing names this one).
    Contradicts(&'static str),
    /// Nothing in the file settles the system either way.
    Silent,
}

/// Reads bounded signatures and structural checks (never the folder name) and
/// compares them with `platform_id`.
pub fn media_system_evidence(path: &Path, platform_id: &str) -> MediaSystemEvidence {
    use crate::platform::detect::{DetectionRequest, DetectionSource, detect_platform_report};
    let _turn = crate::identity_source::mounted_reads::turn_for_a_short_read(path);
    let same = |other: &str| {
        other == platform_id
            || crate::platform::equivalent_platform_ids(platform_id).contains(&other)
    };
    // Launch-only: a VICE cartridge image names its machine in its first 16
    // bytes. Read here rather than added to the shared platform registry so
    // library scans classify `.crt` files exactly as before.
    if let Some(machine) = vice_crt_machine(path) {
        return if same(machine) {
            MediaSystemEvidence::Agrees
        } else {
            MediaSystemEvidence::Contradicts(machine)
        };
    }
    // Launch-only: a Sega Pico cartridge shares the Mega Drive `.md` format
    // and the `SEGA` header prefix but names PICO in its header. It is no
    // other system's game (owner ruling 2026-11-10: the extension is not
    // hardware compatibility), so every other system is contradicted.
    if is_sega_pico_rom(path) {
        return if platform_id == SEGA_PICO_PLATFORM {
            MediaSystemEvidence::Agrees
        } else {
            MediaSystemEvidence::Contradicts(SEGA_PICO_PLATFORM)
        };
    }
    // Launch-only, as above: an IPF image lists the machines it is for.
    if let Ok(Some(named)) = crate::ipf_info::read_ipf_platforms(path) {
        if named.iter().flatten().any(|other| same(other)) {
            return MediaSystemEvidence::Agrees;
        }
        // A machine this build does not map might be this one.
        if let Some(other) = named
            .iter()
            .copied()
            .collect::<Option<Vec<_>>>()
            .and_then(|all| all.first().copied())
        {
            return MediaSystemEvidence::Contradicts(other);
        }
        return MediaSystemEvidence::Silent;
    }
    // The file itself is the source root, so no folder alias can be read.
    // Only signatures count below, so the folder is not listed either.
    let mut request = DetectionRequest::new(path, path);
    request.read_signatures = true;
    let report = detect_platform_report(&request);
    let content: Vec<_> = report
        .evidence
        .iter()
        .filter(|e| e.source == DetectionSource::Signature)
        .collect();
    if content.iter().any(|e| same(e.platform)) {
        if content.iter().any(|e| same(e.platform) && e.conclusive) {
            return MediaSystemEvidence::Agrees;
        }
    } else if let Some(other) = content.iter().find(|e| e.conclusive).map(|e| e.platform) {
        return MediaSystemEvidence::Contradicts(other);
    }
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|extension| format_only_this_system_uses(platform_id, extension))
    {
        return MediaSystemEvidence::Agrees;
    }
    // A zipped cartridge is judged as the same ROM would be loose: the file
    // type of the one that would be started.
    if crate::zip_cartridge_stage::is_zipped_cartridge_request(path, platform_id)
        && crate::zip_cartridge_stage::selected_member_extension(path, platform_id)
            .is_some_and(|extension| format_only_this_system_uses(platform_id, &extension))
    {
        return MediaSystemEvidence::Agrees;
    }
    MediaSystemEvidence::Silent
}

/// The Sega Pico, named here only for launch decisions. It is deliberately not
/// a platform-registry entry: adding one would reclassify library scans,
/// which is a separate, reviewed change.
pub const SEGA_PICO_PLATFORM: &str = "Sega Pico";

/// Bytes read from the start of a cartridge ROM for header checks: enough for
/// every registry signature offset, bounded so nothing large is read.
const HEADER_PROBE_BYTES: u64 = 0x10000;

/// The first [`HEADER_PROBE_BYTES`] of the cartridge ROM `path` holds for
/// `platform_id`: the file itself, or the single ROM member of a ZIP exactly
/// as zipped-cartridge staging would select it for that system (the same
/// refusals apply). Never writes anything; only that bounded prefix of the
/// member is decompressed.
fn cartridge_leading_bytes(path: &Path, platform_id: &str) -> Option<Vec<u8>> {
    use crate::game_identity::IdentityPlatform;
    use crate::zip_cartridge_select::{is_loose_cartridge_platform, select_zip_cartridge_member};
    let file = super::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut bytes = Vec::new();
    if crate::zip_cartridge_stage::is_zipped_cartridge_request(path, platform_id) {
        let platform = IdentityPlatform::from_catalogue(Some(platform_id));
        if !is_loose_cartridge_platform(platform) {
            return None;
        }
        let mut archive = crate::zip_open::open_zip(file).ok()?;
        let member = select_zip_cartridge_member(&mut archive, platform, &mut 0).ok()?;
        let entry = archive.by_index(member.index).ok()?;
        entry
            .take(HEADER_PROBE_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
    } else {
        file.take(HEADER_PROBE_BYTES).read_to_end(&mut bytes).ok()?;
    }
    Some(bytes)
}

/// Whether the Mega Drive-format ROM `path` holds (loose, or the single ROM
/// of a ZIP) names PICO in its header system field (`SEGA PICO`,
/// `SEGATOYS PICO`, `SAMSUNG PICO`, ...).
pub fn is_sega_pico_rom(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(
        extension.as_str(),
        "md" | "bin" | "gen" | "smd" | "68k" | "pco" | "zip"
    ) {
        return false;
    }
    cartridge_leading_bytes(path, "MegaDrive").is_some_and(|bytes| names_sega_pico(&bytes))
}

fn names_sega_pico(bytes: &[u8]) -> bool {
    bytes
        .get(0x100..0x110)
        .is_some_and(|field| field.windows(4).any(|w| w == b"PICO"))
}

/// The machine a VICE `.crt` cartridge image declares in its 16-byte
/// signature (VICE CRT format), or `None` for anything else.
pub(crate) fn vice_crt_machine(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("crt"))
    {
        return None;
    }
    let file = super::process_spawn::open_regular_file_nonblocking(path).ok()?;
    let mut signature = [0u8; 16];
    file.take(16).read_exact(&mut signature).ok()?;
    match &signature {
        b"C64 CARTRIDGE   " => Some("Commodore 64"),
        b"C128 CARTRIDGE  " => Some("Commodore 128"),
        b"VIC20 CARTRIDGE " => Some("VIC-20"),
        _ => None,
    }
}

/// [`media_system_evidence`] cached by (path, size, mtime, platform), for
/// readiness rebuilds. Click-time checks call the uncached form.
pub fn media_system_evidence_cached(path: &Path, platform_id: &str) -> MediaSystemEvidence {
    type Key = (PathBuf, u64, u128, String);
    static CACHE: OnceLock<Mutex<HashMap<Key, MediaSystemEvidence>>> = OnceLock::new();
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return MediaSystemEvidence::Silent;
    };
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let key = (
        path.to_path_buf(),
        metadata.len(),
        mtime,
        platform_id.to_string(),
    );
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return *hit;
    }
    // Read without its turn, the answer is not remembered.
    let turn = crate::identity_source::mounted_reads::turn_for_a_short_read(path);
    let answer = media_system_evidence(path, platform_id);
    if turn.is_ok()
        && let Ok(mut guard) = cache.lock()
    {
        if guard.len() >= CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(key, answer);
    }
    answer
}

/// What the rules for a loose Spectrum file say about the one game inside an
/// archive, read whole: a tape that passes the strict structural validator,
/// or a snapshot its parser accepts in a format only the Spectrum uses. A
/// `.tzx` is a container other systems' tapes use too; inside an archive it
/// establishes nothing.
pub(crate) fn spectrum_member_shows_system(name: &Path, bytes: &[u8]) -> bool {
    let extension = name
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "tap" => validate_tap(bytes).is_ok(),
        "z80" => {
            format_only_this_system_uses(ZX_PLATFORM, "z80")
                && crate::zx_spectrum_snapshot::parse_z80_snapshot(bytes).is_ok()
        }
        _ => false,
    }
}

/// A strong, non-shared extension listed by this system and by no other.
fn format_only_this_system_uses(platform_id: &str, extension: &str) -> bool {
    let extension = extension.to_ascii_lowercase();
    if crate::platform::is_shared_extension(&extension) {
        return false;
    }
    let Some(platform) = crate::platform::platform_by_id(platform_id) else {
        return false;
    };
    let listed = |p: &crate::platform::Platform| {
        p.strong_extensions
            .iter()
            .chain(p.weak_extensions.iter())
            .any(|listed| listed.eq_ignore_ascii_case(&extension))
    };
    platform
        .strong_extensions
        .iter()
        .any(|listed| listed.eq_ignore_ascii_case(&extension))
        && crate::platform::PLATFORMS
            .iter()
            .filter(|p| p.id != platform.id)
            .all(|p| !listed(p))
}

/// Whether `extension` is one of the formats the platform registry lists.
pub fn platform_lists_extension(platform_id: &str, extension: &str) -> bool {
    let Some(platform) = crate::platform::platform_by_id(platform_id) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    platform
        .strong_extensions
        .iter()
        .chain(platform.weak_extensions.iter())
        .any(|listed| listed.eq_ignore_ascii_case(&extension))
}

fn platform_media_key(path: &Path, platform_id: &str) -> Option<String> {
    // Without the turn it is read all the same: Play compares the answer.
    let _turn = crate::identity_source::mounted_reads::turn_for_a_short_read(path);
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    platform_media_key_of_open_file(&mut file, path, platform_id)
}

/// The same content-bound key, read through an already open handle (for
/// example the one zipped-cartridge staging then extracts from, so the
/// bytes keyed are the bytes launched). `path` supplies only the name and
/// extension. The handle is left at an unspecified position.
pub fn platform_media_key_of_open_file(
    file: &mut std::fs::File,
    path: &Path,
    platform_id: &str,
) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let extension = path.extension()?.to_str()?;
    // An archive Play mounts for this system is keyed as it is stored; the
    // game inside is held to its own key once mounted.
    if !platform_lists_extension(platform_id, extension)
        && !crate::archive_mount_stage::is_archive_mount_request(path, platform_id)
        && !crate::zip_cartridge_stage::is_computer_archive(path, platform_id)
        && !super::beebjit::is_zipped_disc(path, platform_id)
        && !super::mame_software::takes_game(file, path, platform_id)
    {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut file = file;
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || metadata.len() == 0 {
        return None;
    }
    let size = metadata.len();
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    if size <= MAX_TAPE_BYTES {
        let mut bytes = Vec::with_capacity(size as usize);
        (&mut file)
            .take(MAX_TAPE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 != size {
            return None;
        }
        hasher.update(&bytes);
    } else {
        let mut head = vec![0u8; EDGE_BYTES as usize];
        file.read_exact(&mut head).ok()?;
        hasher.update(&head);
        file.seek(SeekFrom::Start(size - EDGE_BYTES)).ok()?;
        let mut tail = vec![0u8; EDGE_BYTES as usize];
        file.read_exact(&mut tail).ok()?;
        hasher.update(&tail);
    }
    let stem: String = path
        .file_stem()?
        .to_str()?
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let digest = hasher.finalize();
    let short: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Some(format!("{UNVERIFIED_KEY_PREFIX}{stem}:{short}"))
}

#[cfg(test)]
mod platform_media_tests {
    use super::*;

    #[test]
    fn a_listed_format_resolves_an_unverified_content_bound_key_for_that_platform_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Bokosuka Wars (Japan).sfc");
        std::fs::write(&path, vec![7u8; 4096]).unwrap();
        let resolved = platform_media_identity_fresh(&path, "SNES").expect("listed format");
        assert_eq!(resolved.platform_id, "SNES");
        assert!(is_unverified_key(&resolved.game_key));
        // Not a format that platform lists.
        assert!(platform_media_identity_fresh(&path, "PS2").is_none());
        // Unknown platform id: never inferred.
        assert!(platform_media_identity_fresh(&path, "Not A System").is_none());
        // Cached and fresh answers agree.
        assert_eq!(
            platform_media_identity(&path, "SNES").unwrap().game_key,
            resolved.game_key
        );
    }

    #[test]
    fn the_key_follows_content_and_refuses_empty_files_directories_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.sfc");
        std::fs::write(&path, [1u8, 2, 3]).unwrap();
        let before = platform_media_identity_fresh(&path, "SNES")
            .unwrap()
            .game_key;
        std::fs::write(&path, [1u8, 2, 4]).unwrap();
        let after = platform_media_identity_fresh(&path, "SNES")
            .unwrap()
            .game_key;
        assert_ne!(before, after);

        let empty = dir.path().join("empty.sfc");
        std::fs::write(&empty, []).unwrap();
        assert!(platform_media_identity_fresh(&empty, "SNES").is_none());

        let folder = dir.path().join("folder.sfc");
        std::fs::create_dir(&folder).unwrap();
        assert!(platform_media_identity_fresh(&folder, "SNES").is_none());

        let link = dir.path().join("link.sfc");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(platform_media_identity_fresh(&link, "SNES").is_none());
    }

    #[test]
    fn a_large_file_is_bound_by_size_and_both_ends_without_reading_it_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disc.iso");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(40 * 1024 * 1024).unwrap();
        let resolved = platform_media_identity_fresh(&path, "PS2").expect("iso is a PS2 format");
        assert!(is_unverified_key(&resolved.game_key));
    }

    fn ines(name: &str, dir: &tempfile::TempDir) -> std::path::PathBuf {
        let path = dir.path().join(name);
        let mut bytes = b"NES\x1a".to_vec();
        bytes.resize(16 + 16 * 1024, 0);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn an_nes_header_contradicts_the_snes_folder_whatever_the_extension() {
        let dir = tempfile::tempdir().unwrap();
        // NES game renamed into the SNES collection.
        let renamed = ines("Misfiled (USA).sfc", &dir);
        assert_eq!(
            media_system_evidence(&renamed, "SNES"),
            MediaSystemEvidence::Contradicts("NES")
        );
        // The same bytes under the system they belong to agree.
        assert_eq!(
            media_system_evidence(&renamed, "NES"),
            MediaSystemEvidence::Agrees
        );
        let proper = ines("Proper (USA).nes", &dir);
        assert_eq!(
            media_system_evidence(&proper, "NES"),
            MediaSystemEvidence::Agrees
        );
    }

    /// The folder is not listed for this answer: what listing it adds was
    /// never used, whatever lies beside the game.
    #[test]
    fn listing_the_folder_never_changed_the_media_answer() {
        use crate::platform::detect::{DetectionRequest, DetectionSource, detect_platform_report};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dosbox.conf"),
            "[autoexec]\nmount c .\nc:\ngame.exe\n",
        )
        .unwrap();
        for platform in crate::platform::PLATFORMS {
            for name in platform.layout.iter().flat_map(|rule| rule.any_of_files) {
                let path = dir.path().join(name);
                if !path.exists() {
                    std::fs::write(path, "x").unwrap();
                }
            }
        }
        let mut games = vec![ines("Misfiled (USA).sfc", &dir), ines("Game.nes", &dir)];
        for (name, bytes) in [
            ("Disc.chd", vec![0u8; 4096]),
            ("Disc.iso", vec![0u8; 64 * 1024]),
            ("Rom.bin", vec![7u8; 4096]),
            ("Game.exe", b"MZ".to_vec()),
            ("Empty.md", Vec::new()),
        ] {
            games.push(dir.path().join(name));
            std::fs::write(games.last().unwrap(), bytes).unwrap();
        }
        let (mut listed_something, mut signatures) = (false, 0);
        for game in &games {
            let listed =
                detect_platform_report(&DetectionRequest::new(game, game).inspecting_content());
            let mut request = DetectionRequest::new(game, game);
            request.read_signatures = true;
            let unlisted = detect_platform_report(&request);
            let used = |report: &crate::platform::detect::PlatformDetectionReport| {
                report
                    .evidence
                    .iter()
                    .filter(|e| e.source == DetectionSource::Signature)
                    .map(|e| (e.platform, e.conclusive, e.detail.clone()))
                    .collect::<Vec<_>>()
            };
            listed_something |= listed
                .evidence
                .iter()
                .any(|e| e.source == DetectionSource::Layout);
            assert!(
                unlisted
                    .evidence
                    .iter()
                    .all(|e| e.source != DetectionSource::Layout)
            );
            signatures += used(&listed).len();
            assert_eq!(used(&listed), used(&unlisted), "{}", game.display());
        }
        assert!(listed_something && signatures > 0);
        assert_eq!(
            media_system_evidence(&games[0], "SNES"),
            MediaSystemEvidence::Contradicts("NES")
        );
    }

    #[test]
    fn an_ipf_disk_agrees_only_with_the_machines_it_names() {
        use MediaSystemEvidence::{Agrees, Contradicts, Silent};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Game (Europe).ipf");
        for (named, platform, expected) in [
            (&[1][..], "Amiga", Agrees),
            (&[1], "AtariST", Contradicts("Amiga")),
            (&[1], "ZX Spectrum", Contradicts("Amiga")),
            (&[2], "Amiga", Contradicts("AtariST")),
            (&[1, 2], "AtariST", Agrees),
            (&[1, 9], "AtariST", Silent),
            (&[9], "Amiga", Silent),
        ] {
            std::fs::write(&path, crate::ipf_info::tests::ipf_naming(named)).unwrap();
            assert_eq!(
                media_system_evidence(&path, platform),
                expected,
                "{named:?}"
            );
        }
    }

    #[test]
    fn shared_formats_are_silent_and_only_one_system_s_own_format_agrees() {
        let dir = tempfile::tempdir().unwrap();
        // A CHD names no system in its container bytes: folder alone decides.
        let chd = dir.path().join("Disc (Europe).chd");
        std::fs::write(&chd, vec![0u8; 4096]).unwrap();
        assert_eq!(
            media_system_evidence(&chd, "Dreamcast"),
            MediaSystemEvidence::Silent
        );
        assert_eq!(
            media_system_evidence(&chd, "Philips CD-i"),
            MediaSystemEvidence::Silent
        );
        // A ZIP is a shared container, never format evidence.
        let zip = dir.path().join("Game (USA).zip");
        std::fs::write(&zip, b"PK\x03\x04rest").unwrap();
        assert_eq!(
            media_system_evidence(&zip, "SNES"),
            MediaSystemEvidence::Silent
        );
        // A Dreamcast-only disc format agrees.
        let cdi = dir.path().join("Disc (Europe).cdi");
        std::fs::write(&cdi, vec![0u8; 4096]).unwrap();
        assert_eq!(
            media_system_evidence(&cdi, "Dreamcast"),
            MediaSystemEvidence::Agrees
        );
        // An extension another system also lists never agrees on its own.
        let iso = dir.path().join("Disc.iso");
        std::fs::write(&iso, vec![0u8; 4096]).unwrap();
        assert_eq!(
            media_system_evidence(&iso, "PS2"),
            MediaSystemEvidence::Silent
        );
    }

    #[test]
    fn zx_tapes_keep_their_structural_validation() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.tap");
        std::fs::write(&bad, [0u8, 0, 0]).unwrap();
        assert!(platform_media_identity_fresh(&bad, ZX_PLATFORM).is_none());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_zipped_cartridge_is_judged_by_the_file_type_of_the_rom_that_would_start() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zipped = |name: &str, members: &[&str]| {
            let path = dir.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for member in members {
                zip.start_file(*member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"rom").unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let judged = |path: &std::path::Path| super::media_system_evidence(path, "Atari7800");
        // The one ROM, and the one named like the ZIP among several.
        let one = zipped("Jet.zip", &["Jet.a78"]);
        let named = zipped("Ace.zip", &["Ace.a78", "Ace (Beta).a78"]);
        assert_eq!(judged(&one), super::MediaSystemEvidence::Agrees);
        assert_eq!(judged(&named), super::MediaSystemEvidence::Agrees);
        // A file type several systems use settles nothing.
        assert_eq!(
            judged(&zipped("Dump.zip", &["Dump.bin"])),
            super::MediaSystemEvidence::Silent
        );
    }

    use super::*;

    fn tap(blocks: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for block in blocks {
            out.extend_from_slice(&(block.len() as u16).to_le_bytes());
            out.extend_from_slice(block);
        }
        out
    }

    fn tzx(blocks: &[&[u8]]) -> Vec<u8> {
        let mut out = b"ZXTape!\x1a\x01\x14".to_vec();
        for block in blocks {
            out.extend_from_slice(block);
        }
        out
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_well_formed_tap_resolves_a_content_bound_unverified_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            "Manic Miner (1983).tap",
            &tap(&[&[0, 1, 2, 3], &[0xFF, 9, 9]]),
        );
        let resolved = zx_tape_identity_fresh(&path).expect("valid tape resolves");
        assert_eq!(resolved.platform_id, "ZX Spectrum");
        assert!(
            resolved
                .game_key
                .starts_with("unverified:manic-miner--1983-:")
        );
        assert!(is_unverified_key(&resolved.game_key));
        assert!(!is_unverified_key("manic-miner"));
    }

    #[test]
    fn the_key_changes_when_the_file_content_changes_and_stems_do_not_collide() {
        let dir = tempfile::tempdir().unwrap();
        let first = write(&dir, "a.tap", &tap(&[&[0, 1, 2, 3]]));
        let key_before = zx_tape_identity_fresh(&first).unwrap().game_key;
        std::fs::write(&first, tap(&[&[0, 1, 2, 4]])).unwrap();
        let key_after = zx_tape_identity_fresh(&first).unwrap().game_key;
        assert_ne!(key_before, key_after);
        // Non-ASCII stems sanitise identically but stay distinct by content.
        let jp1 = write(&dir, "ゲーム.tap", &tap(&[&[0, 1, 2, 3]]));
        let jp2 = write(&dir, "ありがとう.tap", &tap(&[&[0, 7, 7, 7]]));
        assert_ne!(
            zx_tape_identity_fresh(&jp1).unwrap().game_key,
            zx_tape_identity_fresh(&jp2).unwrap().game_key
        );
    }

    #[test]
    fn malformed_or_unsupported_media_stays_blocked() {
        let dir = tempfile::tempdir().unwrap();
        assert!(zx_tape_identity_fresh(&write(&dir, "a.tap", &[0x10, 0x00, 1, 2, 3])).is_none());
        assert!(zx_tape_identity_fresh(&write(&dir, "b.tap", &[2, 0, 1, 2, 7])).is_none());
        assert!(zx_tape_identity_fresh(&write(&dir, "c.tap", &[])).is_none());
        assert!(zx_tape_identity_fresh(&write(&dir, "d.tap", &tap(&[&[1]]))).is_none());
        assert!(zx_tape_identity_fresh(&write(&dir, "e.z80", &tap(&[&[0, 1]]))).is_none());
        assert!(zx_tape_identity_fresh(&write(&dir, "f.tzx", b"not a tzx file at all")).is_none());
        let mut bad_major = b"ZXTape!\x1a".to_vec();
        bad_major.extend_from_slice(&[2, 0, 0x10]);
        assert!(zx_tape_identity_fresh(&write(&dir, "g.tzx", &bad_major)).is_none());
    }

    #[test]
    fn a_tzx_is_walked_block_by_block_not_just_signature_checked() {
        let dir = tempfile::tempdir().unwrap();
        // ID 10 standard block: pause(2) length(2)=3, 3 data bytes.
        let standard: &[u8] = &[0x10, 0, 0, 3, 0, 1, 2, 3];
        let pause: &[u8] = &[0x20, 0xE8, 0x03];
        let ok = write(&dir, "ok.tzx", &tzx(&[standard, pause]));
        assert!(zx_tape_identity_fresh(&ok).is_some());
        // Signature fine, garbage body (unknown block id) is refused.
        let garbage = write(&dir, "garbage.tzx", &tzx(&[&[0xEE, 1, 2, 3]]));
        assert!(zx_tape_identity_fresh(&garbage).is_none());
        // A block that claims more data than the file holds is refused.
        let truncated = write(&dir, "trunc.tzx", &tzx(&[&[0x10, 0, 0, 200, 0, 1, 2]]));
        assert!(zx_tape_identity_fresh(&truncated).is_none());
        // Trailing bytes that are not a whole block are refused.
        let trailing = write(&dir, "trail.tzx", &tzx(&[standard, &[0x20]]));
        assert!(zx_tape_identity_fresh(&trailing).is_none());
    }

    #[test]
    fn symlinks_and_fifos_never_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Jetpac.tap", &tap(&[&[0, 1, 2]]));
        assert!(zx_tape_identity_fresh(&path).is_some());
        let link = dir.path().join("link.tap");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(zx_tape_identity_fresh(&link).is_none());
        let fifo = dir.path().join("pipe.tap");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(zx_tape_identity_fresh(&fifo).is_none());
    }

    #[test]
    fn the_cached_identity_tracks_the_file_it_was_read_from() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "c.tap", &tap(&[&[0, 1, 2]]));
        let first = zx_tape_identity(&path).unwrap().game_key;
        assert_eq!(zx_tape_identity(&path).unwrap().game_key, first);
        std::fs::write(&path, tap(&[&[0, 1, 2, 3, 4, 5]])).unwrap();
        assert_ne!(zx_tape_identity(&path).unwrap().game_key, first);
    }

    fn vice_crt(
        dir: &Path,
        folder: &str,
        name: &str,
        signature: Option<&[u8; 16]>,
    ) -> std::path::PathBuf {
        let folder = dir.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut bytes = signature.map_or_else(|| vec![0u8; 16], |s| s.to_vec());
        bytes.extend_from_slice(&[0, 0, 0, 0x40, 1, 0, 0, 0, 0, 1]);
        bytes.resize(0x40 + 0x10 + 0x2000, 0);
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Owner review gate 2026-11-10: the C64/VIC-20 cartridge launch fix
    /// reads the VICE signature for launch only. Library scan detection of
    /// `.crt` files (folder + extension evidence, no signature) must stay
    /// exactly as on main, so no future scan reassigns a cartridge.
    #[test]
    fn crt_signatures_decide_launch_evidence_without_changing_scan_detection() {
        use crate::platform::detect::{DetectionRequest, DetectionSource, detect_platform_report};
        let root = tempfile::tempdir().unwrap();
        // (folder, file, signature, recorded system, launch evidence)
        let cases = [
            (
                "c64",
                "1942.crt",
                Some(b"C64 CARTRIDGE   "),
                "Commodore 64",
                MediaSystemEvidence::Agrees,
            ),
            (
                "vic20",
                "Gorf (USA, Europe).crt",
                Some(b"C64 CARTRIDGE   "),
                "VIC-20",
                MediaSystemEvidence::Contradicts("Commodore 64"),
            ),
            (
                "vic20",
                "Omega Race.crt",
                Some(b"VIC20 CARTRIDGE "),
                "VIC-20",
                MediaSystemEvidence::Agrees,
            ),
            (
                "c64",
                "Unsigned.crt",
                None,
                "Commodore 64",
                MediaSystemEvidence::Agrees,
            ),
        ];
        for (folder, name, signature, recorded, launch) in cases {
            let path = vice_crt(root.path(), folder, name, signature);
            let scan = detect_platform_report(
                &DetectionRequest::new(&path, root.path()).inspecting_content(),
            );
            // Scan: decided by the folder alone, as on main; never by bytes.
            assert_eq!(scan.platform, Some(recorded), "{folder}/{name}");
            assert_eq!(
                scan.deciding_source,
                Some(DetectionSource::FolderAlias),
                "{folder}/{name}"
            );
            assert!(
                !scan
                    .evidence
                    .iter()
                    .any(|e| e.source == DetectionSource::Signature),
                "{folder}/{name}: scan detection must not read the CRT signature"
            );
            // Launch: the signature decides.
            assert_eq!(
                media_system_evidence(&path, recorded),
                launch,
                "{folder}/{name}"
            );
        }
    }
}

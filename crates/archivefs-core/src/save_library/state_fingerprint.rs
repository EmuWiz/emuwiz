//! What a RetroArch save state itself records about the game it was made
//! with, read only from documented header fields of the core's own state
//! format. The formats were measured on scratch-generated states (ledger
//! 2026-12-01-chronos-universal-saves/2b-review/FINDINGS-save-identity-
//! evidence-20261203.md). This never searches emulated memory for
//! serial-like strings.
//!
//! A fingerprint is identification evidence only. It says nothing about the
//! state file's integrity, or about whether the state will load in the
//! emulator the game uses now.

use std::{fs, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

/// Bytes read from the start of a state file: enough for the RZIP header and
/// its first compressed chunk, which holds the core's header fields.
const HEAD: u64 = 1 << 20;
/// Bytes of core data needed for every supported header.
const CORE_HEAD: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MgbaSystem {
    GameBoy,
    GameBoyAdvance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateFingerprint {
    /// mGBA: the CRC-32 of the whole ROM file the state was made with, and
    /// for the GBA the cartridge's game code.
    MgbaRomCrc32 {
        system: MgbaSystem,
        crc32: u32,
        game_code: Option<String>,
    },
    /// mupen64plus-next and ParaLLEl N64: the cartridge header's CRC1 and
    /// CRC2 and its four-character game code. This identifies a release; it
    /// is not a hash of the whole ROM, so translations, hacks and other
    /// revisions can share it.
    N64Cartridge {
        crc1: u32,
        crc2: u32,
        game_code: String,
    },
}

/// The fingerprint a RetroArch state file records, if its core is one whose
/// state header is known. Unknown or damaged files give `None`.
pub fn read(path: &Path) -> Option<StateFingerprint> {
    let mut head = Vec::new();
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?
        .take(HEAD)
        .read_to_end(&mut head)
        .ok()?;
    from_head(&head)
}

/// [`read`] over the first bytes of a state file (at least its RZIP header
/// and first chunk when compressed).
pub fn from_head(head: &[u8]) -> Option<StateFingerprint> {
    let raw = first_bytes(head)?;
    let core = match raw.strip_prefix(b"RASTATE\x01") {
        Some(rest) if rest.starts_with(b"MEM ") => rest.get(8..)?,
        Some(_) => return None,
        None => &raw[..],
    };
    mgba(core).or_else(|| n64(core))
}

/// The start of the uncompressed state: the bytes themselves, or the first
/// RZIP chunk (`#RZIPv\x01#`, chunk size, total size, then length-prefixed
/// zlib chunks), decompressed no further than needed.
fn first_bytes(head: &[u8]) -> Option<Vec<u8>> {
    const MAGIC: &[u8; 8] = b"#RZIPv\x01#";
    if !head.starts_with(MAGIC) {
        return Some(head.to_vec());
    }
    let n = u32::from_le_bytes(head.get(20..24)?.try_into().ok()?) as usize;
    let chunk = head.get(24..24usize.checked_add(n)?)?;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(chunk)
        .take(CORE_HEAD + 64)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// mGBA's `GBSerializedState` (version magic 0x0040_00NN, ROM CRC-32 at 4)
/// and `GBASerializedState` (0x0100_00NN, BIOS checksum at 4, ROM CRC-32
/// at 8, title at 16, game code at 28).
fn mgba(core: &[u8]) -> Option<StateFingerprint> {
    let magic = u32_le(core, 0)?;
    let (system, crc_at) = match magic & 0xFFFF_FF00 {
        0x0040_0000 => (MgbaSystem::GameBoy, 4),
        0x0100_0000 => (MgbaSystem::GameBoyAdvance, 8),
        _ => return None,
    };
    let crc32 = u32_le(core, crc_at)?;
    let game_code = (system == MgbaSystem::GameBoyAdvance)
        .then(|| core.get(28..32))
        .flatten()
        .filter(|c| c.iter().all(u8::is_ascii_alphanumeric))
        .map(|c| String::from_utf8_lossy(c).into_owned());
    Some(StateFingerprint::MgbaRomCrc32 {
        system,
        crc32,
        game_code,
    })
}

/// The Mupen64Plus state header both N64 cores write: `M64+SAVE`, a version,
/// then `M64H`, CRC1 and CRC2 as 16 hex digits, and the game code.
fn n64(core: &[u8]) -> Option<StateFingerprint> {
    if !core.starts_with(b"M64+SAVE") || core.get(12..16)? != b"M64H" {
        return None;
    }
    let hex = std::str::from_utf8(core.get(16..32)?).ok()?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let code = core.get(32..36)?;
    if !code.iter().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(StateFingerprint::N64Cartridge {
        crc1: u32::from_str_radix(&hex[..8], 16).ok()?,
        crc2: u32::from_str_radix(&hex[8..], 16).ok()?,
        game_code: String::from_utf8_lossy(code).into_owned(),
    })
}

#[cfg(test)]
#[path = "state_fingerprint/tests.rs"]
mod tests;

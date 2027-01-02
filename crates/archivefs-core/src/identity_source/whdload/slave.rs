//! Strict, bounded parser for one WHDLoad `.slave` Amiga HUNK binary.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha1::Sha1;
use sha2::{Digest, Sha256};

const HUNK_CODE: u32 = 0x0000_03e9;
const HUNK_END: u32 = 0x0000_03f2;
const HUNK_HEADER: u32 = 0x0000_03f3;
const HUNK_TYPE_MASK: u32 = 0x3fff_ffff;
const SECURITY: [u8; 4] = [0x70, 0xff, 0x4e, 0x75];
const ID: &[u8; 8] = b"WHDLOADS";
const MAX_SLAVE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STRING_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlaveError {
    Io { path: PathBuf, detail: String },
    TooLarge { bytes: u64, limit: u64 },
    Truncated,
    InvalidHunkHeader,
    MalformedHunk(&'static str),
    UnsupportedHunk(u32),
    MissingCodeHunk,
    MultipleCodeHunks,
    InvalidSecurity,
    InvalidId,
    UnsupportedVersion(u16),
    UnsupportedKickstartTable,
    UnsupportedMemoryConfigurationTable,
    InvalidPointer { field: &'static str },
    UnterminatedString { field: &'static str },
    NonAsciiString { field: &'static str },
}

impl std::fmt::Display for SlaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WHDLoad slave parse error: {self:?}")
    }
}
impl std::error::Error for SlaveError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWHDLoadSlave {
    pub runtime_version: u16,
    pub struct_size: usize,
    pub flags: u16,
    pub base_mem_size: u32,
    pub exec_install: u32,
    pub game_loader: u32,
    pub current_dir: Option<String>,
    pub dont_cache: Option<String>,
    pub key_debug: Option<u8>,
    pub key_exit: Option<u8>,
    /// Raw ULONG bits: a signed negative size means optional expansion memory.
    pub exp_mem: Option<u32>,
    pub name: Option<String>,
    pub copyright: Option<String>,
    pub info: Option<String>,
    pub kick_name: Option<String>,
    pub kick_size: Option<u32>,
    pub kick_crc: Option<u16>,
    /// Kickstarts an older slave (before version 16, whose header cannot name
    /// one) has as a file name in its code, as `kick34005.A500`. A hint only:
    /// the game may need others, and none here proves nothing.
    pub kick_hints: Vec<&'static str>,
    pub config: Option<String>,
    /// Versioned trailing fields whose semantics are not needed in this batch.
    pub extension_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlaveHashes {
    pub sha1: String,
    pub sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlaveArtifact {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub parsed: ParsedWHDLoadSlave,
    pub hashes: SlaveHashes,
}

pub fn parse_whdload_slave(bytes: &[u8]) -> Result<ParsedWHDLoadSlave, SlaveError> {
    let code = locate_code_hunk(bytes)?;
    if code.len() < 16 {
        return Err(SlaveError::Truncated);
    }
    if code[..4] != SECURITY {
        return Err(SlaveError::InvalidSecurity);
    }
    if &code[4..12] != ID {
        return Err(SlaveError::InvalidId);
    }
    let version = be16(code, 12)?;
    let size = struct_size(version).ok_or(SlaveError::UnsupportedVersion(version))?;
    if code.len() < size {
        return Err(SlaveError::Truncated);
    }
    // Published WHDLoadSlave layout: GameLoader/CurrentDir/DontCache are
    // 16-bit relative pointers; ExpMem is a 32-bit value, not adjacent bytes.
    // https://whdload.de/docs/autodoc.html#WHDLoad.Slave--Overview--
    let game_loader =
        usize::try_from(be16(code, 24)? as i16).map_err(|_| SlaveError::InvalidPointer {
            field: "ws_GameLoader",
        })?;
    if game_loader < size || game_loader >= code.len() || game_loader % 2 != 0 {
        return Err(SlaveError::InvalidPointer {
            field: "ws_GameLoader",
        });
    }
    // These fields switch from strings to tables in documented optional modes.
    // Do not misread a table as a filename or invent an emulator requirement.
    if version >= 16 && be16(code, 48)? == u16::MAX {
        return Err(SlaveError::UnsupportedKickstartTable);
    }
    if version >= 20 && be16(code, 52)? != 0 {
        return Err(SlaveError::UnsupportedMemoryConfigurationTable);
    }
    let pointer = |offset, field| rptr(code, size, offset, field);
    Ok(ParsedWHDLoadSlave {
        runtime_version: version,
        struct_size: size,
        flags: be16(code, 14)?,
        base_mem_size: be32(code, 16)?,
        exec_install: be32(code, 20)?,
        game_loader: game_loader as u32,
        current_dir: pointer(26, "ws_CurrentDir")?,
        dont_cache: pointer(28, "ws_DontCache")?,
        key_debug: (version >= 4).then(|| code[30]),
        key_exit: (version >= 4).then(|| code[31]),
        exp_mem: (version >= 8).then(|| be32(code, 32)).transpose()?,
        name: if version >= 10 {
            pointer(36, "ws_name")?
        } else {
            None
        },
        copyright: if version >= 10 {
            pointer(38, "ws_copy")?
        } else {
            None
        },
        info: if version >= 10 {
            pointer(40, "ws_info")?
        } else {
            None
        },
        kick_name: if version >= 16 {
            pointer(42, "ws_kickname")?
        } else {
            None
        },
        kick_size: (version >= 16).then(|| be32(code, 44)).transpose()?,
        kick_crc: (version >= 16).then(|| be16(code, 48)).transpose()?,
        kick_hints: if version < 16 {
            kickstart_names(code)
        } else {
            Vec::new()
        },
        config: if version >= 17 {
            pointer(50, "ws_config")?
        } else {
            None
        },
        extension_bytes: code.get(52..size).unwrap_or_default().to_vec(),
    })
}

/// What a slave says about itself in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlaveNames {
    pub name: Option<String>,
    pub copyright: Option<String>,
    /// May hold several lines, separated by `\n`.
    pub info: Option<String>,
}

/// The texts of a WHDLoad slave, for showing a title only; `None` when
/// `bytes` is no slave.
///
/// Takes more slaves than [`parse_whdload_slave`], which a start relies on:
/// letters outside ASCII are read as the Amiga writes them (ISO 8859-1), and
/// a slave that lists several Kickstart files or memory settings is read too,
/// as those lists do not touch its texts. A text that is not where it should
/// be is left out.
pub fn whdload_slave_names(bytes: &[u8]) -> Option<SlaveNames> {
    let code = locate_code_hunk(bytes).ok()?;
    if code.len() < 16 || code[..4] != SECURITY || &code[4..12] != ID {
        return None;
    }
    let version = be16(code, 12).ok()?;
    let size = struct_size(version).filter(|size| code.len() >= *size)?;
    // Before version 10 a slave has no texts.
    if version < 10 {
        return Some(SlaveNames::default());
    }
    let text = |offset: usize| {
        let at = usize::try_from(be16(code, offset).ok()? as i16).ok()?;
        if at < size {
            return None;
        }
        let rest = code.get(at..)?;
        let end = rest
            .iter()
            .take(MAX_STRING_BYTES)
            .position(|byte| *byte == 0)?;
        Some(
            rest[..end]
                .iter()
                .map(|&byte| match byte {
                    // The documented line marker of ws_info.
                    0xff => '\n',
                    other => char::from(other),
                })
                .collect::<String>(),
        )
    };
    Some(SlaveNames {
        name: text(36),
        copyright: text(38),
        info: text(40),
    })
}

/// The Kickstart files WHDLoad's documentation names. `resload_LoadKick` is
/// given the name without `kick`, in small letters.
const KICKSTART_NAMES: [&str; 8] = [
    "kick33180.A500",
    "kick33192.A500",
    "kick34005.A500",
    "kick37175.A500",
    "kick39106.A1200",
    "kick40063.A600",
    "kick40068.A1200",
    "kick40068.A4000",
];

/// The names that stand in `code` as a string of their own: ended by a zero,
/// and not the end of a longer text.
fn kickstart_names(code: &[u8]) -> Vec<&'static str> {
    // Machine code before a string can look like a letter or two.
    const TEXT: usize = 4;
    let stands_alone = |short: &[u8], at: usize| {
        let mut before = &code[..at];
        if let Some((rest, prefix)) = before.split_last_chunk::<4>()
            && prefix.eq_ignore_ascii_case(b"kick")
        {
            before = rest;
        }
        code.get(at + short.len()) == Some(&0)
            && before
                .iter()
                .rev()
                .take(TEXT)
                .take_while(|byte| matches!(byte, b' '..=b'~'))
                .count()
                < TEXT
    };
    KICKSTART_NAMES
        .into_iter()
        .filter(|name| {
            let short = &name.as_bytes()["kick".len()..];
            code.windows(short.len())
                .enumerate()
                .any(|(at, held)| held.eq_ignore_ascii_case(short) && stands_alone(short, at))
        })
        .collect()
}

pub fn inspect_whdload_slave_file(path: &Path) -> Result<SlaveArtifact, SlaveError> {
    let metadata = std::fs::metadata(path).map_err(|e| SlaveError::Io {
        path: path.into(),
        detail: e.to_string(),
    })?;
    if !metadata.is_file() {
        return Err(SlaveError::Io {
            path: path.into(),
            detail: "not a regular file".into(),
        });
    }
    if metadata.len() > MAX_SLAVE_FILE_BYTES {
        return Err(SlaveError::TooLarge {
            bytes: metadata.len(),
            limit: MAX_SLAVE_FILE_BYTES,
        });
    }
    let bytes = std::fs::read(path).map_err(|e| SlaveError::Io {
        path: path.into(),
        detail: e.to_string(),
    })?;
    let parsed = parse_whdload_slave(&bytes)?;
    let hashes = stream_hashes(path)?;
    Ok(SlaveArtifact {
        path: path.into(),
        name: path
            .file_name()
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size_bytes: metadata.len(),
        parsed,
        hashes,
    })
}

fn stream_hashes(path: &Path) -> Result<SlaveHashes, SlaveError> {
    let mut file = std::fs::File::open(path).map_err(|e| SlaveError::Io {
        path: path.into(),
        detail: e.to_string(),
    })?;
    let mut sha1 = Sha1::new();
    let mut sha256 = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| SlaveError::Io {
            path: path.into(),
            detail: e.to_string(),
        })?;
        if count == 0 {
            break;
        }
        sha1.update(&buffer[..count]);
        sha256.update(&buffer[..count]);
    }
    Ok(SlaveHashes {
        sha1: hex(sha1.finalize().as_slice()),
        sha256: hex(sha256.finalize().as_slice()),
    })
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn struct_size(v: u16) -> Option<usize> {
    match v {
        1..=3 => Some(30),
        4..=7 => Some(32),
        8..=9 => Some(36),
        10..=15 => Some(42),
        16 => Some(50),
        17..=19 => Some(52),
        20 => Some(54),
        _ => None,
    }
}
fn be16(bytes: &[u8], offset: usize) -> Result<u16, SlaveError> {
    let end = offset.checked_add(2).ok_or(SlaveError::Truncated)?;
    Ok(u16::from_be_bytes(
        bytes
            .get(offset..end)
            .ok_or(SlaveError::Truncated)?
            .try_into()
            .unwrap(),
    ))
}
fn be32(bytes: &[u8], offset: usize) -> Result<u32, SlaveError> {
    let end = offset.checked_add(4).ok_or(SlaveError::Truncated)?;
    Ok(u32::from_be_bytes(
        bytes
            .get(offset..end)
            .ok_or(SlaveError::Truncated)?
            .try_into()
            .unwrap(),
    ))
}
fn rptr(
    code: &[u8],
    struct_size: usize,
    offset: usize,
    field: &'static str,
) -> Result<Option<String>, SlaveError> {
    let raw = be16(code, offset)? as i16;
    if raw == 0 {
        return Ok(None);
    }
    let target = usize::try_from(raw).map_err(|_| SlaveError::InvalidPointer { field })?;
    if target < struct_size || target >= code.len() {
        return Err(SlaveError::InvalidPointer { field });
    }
    let end = target
        .checked_add(MAX_STRING_BYTES)
        .unwrap_or(code.len())
        .min(code.len());
    let value = &code[target..end];
    let nul = value
        .iter()
        .position(|b| *b == 0)
        .ok_or(SlaveError::UnterminatedString { field })?;
    let mut text = String::new();
    for &byte in &value[..nul] {
        match byte {
            // Info's documented linefeed/vertical-gap marker is display-only;
            // raw bytes remain represented by the artifact's content hashes.
            b'\n' | 0xff if field == "ws_info" => text.push('\n'),
            32..=255 if field == "ws_config" => text.push(char::from(byte)),
            b'\t' | 32..=126 => text.push(char::from(byte)),
            _ => return Err(SlaveError::NonAsciiString { field }),
        }
    }
    Ok(Some(text))
}
fn locate_code_hunk(bytes: &[u8]) -> Result<&[u8], SlaveError> {
    let mut at = 0;
    if be32(bytes, at)? != HUNK_HEADER {
        return Err(SlaveError::InvalidHunkHeader);
    }
    at += 4;
    loop {
        let words = be32(bytes, at)? as usize;
        at = at.checked_add(4).ok_or(SlaveError::Truncated)?;
        if words == 0 {
            break;
        }
        at = at
            .checked_add(
                words
                    .checked_mul(4)
                    .ok_or(SlaveError::MalformedHunk("header name overflow"))?,
            )
            .ok_or(SlaveError::Truncated)?;
        if at > bytes.len() {
            return Err(SlaveError::Truncated);
        }
    }
    let count = be32(bytes, at)? as usize;
    at += 4;
    let first = be32(bytes, at)? as usize;
    at += 4;
    let last = be32(bytes, at)? as usize;
    at += 4;
    if count
        != last
            .checked_sub(first)
            .and_then(|n| n.checked_add(1))
            .ok_or(SlaveError::MalformedHunk("hunk range"))?
    {
        return Err(SlaveError::MalformedHunk("hunk table"));
    }
    at = at
        .checked_add(
            count
                .checked_mul(4)
                .ok_or(SlaveError::MalformedHunk("table overflow"))?,
        )
        .ok_or(SlaveError::Truncated)?;
    if at > bytes.len() {
        return Err(SlaveError::Truncated);
    }
    let mut code = None;
    let mut ended = false;
    while at < bytes.len() {
        let kind = be32(bytes, at)? & HUNK_TYPE_MASK;
        at += 4;
        match kind {
            HUNK_CODE => {
                if code.is_some() {
                    return Err(SlaveError::MultipleCodeHunks);
                }
                let words = be32(bytes, at)? as usize;
                at += 4;
                let len = words
                    .checked_mul(4)
                    .ok_or(SlaveError::MalformedHunk("code overflow"))?;
                let end = at.checked_add(len).ok_or(SlaveError::Truncated)?;
                code = Some(bytes.get(at..end).ok_or(SlaveError::Truncated)?);
                at = end;
            }
            HUNK_END => {
                ended = true;
                break;
            }
            other => return Err(SlaveError::UnsupportedHunk(other)),
        }
    }
    if !ended {
        return Err(SlaveError::MalformedHunk("missing HUNK_END"));
    }
    code.ok_or(SlaveError::MissingCodeHunk)
}

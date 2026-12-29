//! What a PlayStation 4 package says about itself, and whether it is damaged.
//! Read-only and without any key: title, version and artwork lie unencrypted
//! before the game data, and the package stores SHA-256 checksums of its own
//! stored bytes.
//!
//! The entry table and the places of the checksums follow Orbis
//! (<https://github.com/Antti/orbis>, MIT OR Apache-2.0; see
//! `docs/THIRD_PARTY_NOTICES.md`). Matching checksums show that nothing was
//! damaged since the package was made, never who made it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::package_kind::{PackageKind, kind_in_first_block};
use crate::param_sfo::{MAX_SFO_BYTES, SfoValue, parse_param_sfo};
use crate::ps3_packages::package_read_location;
use crate::ps4_layout_evidence::{normalize_ps4_title_id, observe_ps4_directory};
use crate::safe_read::{SafeFile, TrustedRoots, open_bounded_read};

const HEADER: usize = 0x1000;
/// The header's own checksum lies at its end and covers all before it.
const HEADER_DIGEST: usize = 0xFE0;
const ENTRY: usize = 32;
/// Real packages have some dozens of entries.
const MAX_ENTRIES: usize = 4096;
const MAX_ARTWORK: usize = 8 * 1024 * 1024;
const CHUNK: usize = 4 * 1024 * 1024;

const PARAM_SFO: u32 = 0x1000;
const ICON0_PNG: u32 = 0x1200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps4PackageFacts {
    pub kind: PackageKind,
    pub content_id: Option<String>,
    pub title_id: Option<String>,
    pub title: Option<String>,
    /// `01.00`: the version of the game this package holds.
    pub version: Option<String>,
    /// `5.05`: the oldest system software that runs it.
    pub needs_system: Option<String>,
    /// The package's own picture, a PNG.
    pub artwork: Option<Vec<u8>>,
}

struct Package {
    file: SafeFile,
    header: Vec<u8>,
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(four.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let eight = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(eight.try_into().ok()?))
}

impl Package {
    fn open(row: &Path) -> Result<Self, String> {
        let real = package_read_location(row).ok_or("the linked package cannot be reached now")?;
        let mut file = open_bounded_read(&real, &TrustedRoots::from_paths(real.parent()))
            .map_err(|why| why.detail())?;
        let header = file
            .read_exact_at(0, HEADER, HEADER)
            .filter(|header| header.starts_with(b"\x7fCNT"))
            .ok_or("this is not a readable PlayStation 4 package")?;
        Ok(Self { file, header })
    }

    /// Place and size of the unencrypted entry `id`. `None` when it is not
    /// there, is encrypted, or is listed twice.
    fn entry(&self, table: &[u8], id: u32) -> Option<(u64, usize)> {
        let mut found = table
            .chunks_exact(ENTRY)
            .filter(|entry| u32_at(entry, 0) == Some(id));
        let entry = found.next()?;
        if found.next().is_some() || u32_at(entry, 8)? & 0x8000_0000 != 0 {
            return None;
        }
        Some((
            u64::from(u32_at(entry, 16)?),
            usize::try_from(u32_at(entry, 20)?).ok()?,
        ))
    }

    fn table(&mut self) -> Option<Vec<u8>> {
        let count = usize::try_from(u32_at(&self.header, 0x10)?).ok()?;
        let at = u64::from(u32_at(&self.header, 0x18)?);
        (count <= MAX_ENTRIES).then(|| {
            self.file
                .read_exact_at(at, count * ENTRY, MAX_ENTRIES * ENTRY)
        })?
    }

    fn read(&mut self, place: Option<(u64, usize)>, most: usize) -> Option<Vec<u8>> {
        let (at, size) = place?;
        self.file.read_exact_at(at, size, most)
    }
}

/// `0x05050001` → `5.05`. Zero states nothing.
fn system_version(value: i32) -> Option<String> {
    let [major, minor, ..] = value.to_be_bytes();
    (value != 0).then(|| format!("{major:x}.{minor:02x}"))
}

/// What the package at `row` states. Some small reads; reads the disk, so
/// never on the window's own thread.
pub fn read_facts(row: &Path) -> Result<Ps4PackageFacts, String> {
    let mut package = Package::open(row)?;
    let content_id = package.header[0x40..0x64]
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| char::from(*byte))
        .collect::<String>();
    let table = package.table().unwrap_or_default();
    let sfo = package.entry(&table, PARAM_SFO);
    let sfo = package
        .read(sfo, MAX_SFO_BYTES)
        .and_then(|bytes| parse_param_sfo(&bytes));
    let icon = package.entry(&table, ICON0_PNG);
    let artwork = package
        .read(icon, MAX_ARTWORK)
        .filter(|bytes| bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let text = |key: &str| {
        let value = sfo.as_ref()?.get_text(key)?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    Ok(Ps4PackageFacts {
        kind: kind_in_first_block(&package.header),
        content_id: Some(content_id)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_graphic())),
        title_id: text("TITLE_ID"),
        title: text("TITLE"),
        version: text("APP_VER"),
        needs_system: match sfo.as_ref().and_then(|sfo| sfo.get("SYSTEM_VER")) {
            Some(SfoValue::Int32(value)) => system_version(*value),
            _ => None,
        },
        artwork,
    })
}

/// What the check of one package found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageCheck {
    /// Every checksum the package states was compared and matches.
    NoDamage,
    /// What was compared matches, but the package states no checksum for
    /// these parts, so nothing is known about them.
    NotAllStated(Vec<&'static str>),
    /// This part differs from its checksum.
    Damaged(&'static str),
    /// The package says it is longer than the file.
    CutShort { stated: u64, found: u64 },
}

const HEADER_PART: &str = "the package's header";
const INFORMATION: &str = "the game's information and artwork";
const GAME_DATA: &str = "the game data";

/// Compares the package at `row` with the checksums it stores, reading it
/// once from start to end. `progress` gets the bytes read and their total.
/// `Err` when it was stopped or could not be read: then nothing was found out.
pub fn check(
    row: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PackageCheck, String> {
    let mut package = Package::open(row)?;
    let before = package.file.metadata().map_err(|e| e.to_string())?;
    let number = |at| u64_at(&package.header, at).unwrap_or(0);
    let body = (number(0x20), number(0x28));
    let image = (number(0x410), number(0x418));
    let found = package.file.len();
    let end = |(at, size): (u64, u64)| at.checked_add(size);
    let (Some(body_end), Some(image_end)) = (end(body), end(image)) else {
        return Ok(PackageCheck::Damaged(HEADER_PART));
    };
    let stated = body_end.max(image_end);
    if stated > found {
        return Ok(PackageCheck::CutShort { stated, found });
    }
    let digest = |at: usize| package.header[at..at + 32].to_vec();
    let parts = [
        (
            HEADER_PART,
            (0, HEADER_DIGEST as u64),
            digest(HEADER_DIGEST),
        ),
        (INFORMATION, body, digest(0x160)),
        (GAME_DATA, image, digest(0x440)),
    ];
    let stated_of = |digest: &[u8]| digest.iter().any(|byte| *byte != 0);
    let total = parts
        .iter()
        .filter(|(_, _, digest)| stated_of(digest))
        .map(|(_, (_, size), _)| size)
        .sum();
    let mut read = 0;
    let mut open = Vec::new();
    for (name, (at, size), digest) in &parts {
        if !stated_of(digest) {
            if *size > 0 {
                open.push(*name);
            }
            continue;
        }
        let mut hash = Sha256::new();
        let mut done = 0;
        while done < *size {
            if cancel.load(Ordering::Relaxed) {
                return Err("The check was stopped. Nothing was changed.".into());
            }
            let next = usize::try_from(size - done).unwrap_or(CHUNK).min(CHUNK);
            let bytes = package
                .file
                .read_exact_at(at + done, next, CHUNK)
                .ok_or("the package could not be read to its end")?;
            hash.update(&bytes);
            done += next as u64;
            read += next as u64;
            progress(read, total);
        }
        if hash.finalize().as_slice() != digest.as_slice() {
            // A file written to meanwhile says nothing about damage.
            unchanged(&package, &before)?;
            return Ok(PackageCheck::Damaged(name));
        }
    }
    unchanged(&package, &before)?;
    Ok(if open.is_empty() {
        PackageCheck::NoDamage
    } else {
        PackageCheck::NotAllStated(open)
    })
}

fn unchanged(package: &Package, before: &std::fs::Metadata) -> Result<(), String> {
    let now = package.file.metadata().map_err(|e| e.to_string())?;
    if now.len() == before.len() && now.modified().ok() == before.modified().ok() {
        Ok(())
    } else {
        Err("the package changed while it was read; check it again".into())
    }
}

/// What a folder with an extracted PlayStation 4 game lacks to be played, as
/// far as that shows without its package: files every game has that are
/// missing or empty. A shortened file is not found this way. `None` when the
/// folder is no such game (an update or an add-on lacks these rightly).
pub fn missing_game_files(folder: &Path) -> Option<Vec<String>> {
    let observed = observe_ps4_directory(folder);
    let known = observed.ps4_title_id();
    if known.is_some() {
        let category = observed.category().map(str::trim).unwrap_or_default();
        if !category.eq_ignore_ascii_case("gd") {
            return None;
        }
    } else {
        // Without a readable param.sfo only a folder that is named by a PS4
        // title ID and laid out as a game counts.
        let named = folder
            .file_name()?
            .to_str()
            .and_then(normalize_ps4_title_id);
        let laid_out = folder.join("sce_sys").is_dir() && observed.param_sfo.is_none();
        if named.is_none() || !laid_out {
            return None;
        }
    }
    let mut missing = Vec::new();
    let empty = |path: &Path| !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0);
    if known.is_none() {
        missing.push("sce_sys/param.sfo (the file that names the game)".to_owned());
    }
    if empty(&folder.join("eboot.bin")) {
        missing.push("eboot.bin (the program that starts the game)".to_owned());
    }
    if let Ok(files) = std::fs::read_dir(folder.join("sce_module")) {
        let count = files
            .flatten()
            .filter(|file| {
                file.metadata()
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0)
            })
            .count();
        if count > 0 {
            missing.push(format!(
                "{count} empty file{} in sce_module (parts of the game's program)",
                if count == 1 { "" } else { "s" }
            ));
        }
    }
    Some(missing)
}

#[cfg(test)]
mod tests;

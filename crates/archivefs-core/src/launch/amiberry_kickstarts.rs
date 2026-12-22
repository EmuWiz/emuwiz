//! The Kickstart files Amiberry starts WHDLoad games with.
//!
//! Amiberry takes them from its own ROM folder (`rom_path` in
//! `amiberry.conf`), looks below it too, and knows them by their CRC32
//! whatever they are called. No setting names one, so none is asked for. Its
//! WHDLoad start needs the Amiga 1200's Kickstart 3.1; a game may name one
//! more (Amiberry's own documentation, "Kickstart ROMs"). Read only.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::dat::archive::lha_header::Crc16;
use crate::identity_source::whdload::ParsedWHDLoadSlave;

const A1200_31: u32 = 0x1483_a091;
/// Kickstarts known by content that are not the A1200's: 1.2, 1.3, 2.04 and
/// 3.1 for the A600 and the A4000.
const OTHER_MACHINES: &[u32] = &[
    0xa6ce_1636,
    0xc4f0_f55f,
    0xc3bd_b240,
    0xfc24_ae0d,
    0xd6ba_e334,
];
/// The names Amiberry hands on to WHDLoad from its ROM folder.
const HANDED_ON: &[&str] = &[
    "kick33180.a500",
    "kick34005.a500",
    "kick37175.a500",
    "kick39106.a1200",
    "kick40063.a600",
    "kick40068.a1200",
    "kick40068.a4000",
];
const SIZES: [u64; 2] = [256 * 1024, 512 * 1024];
const MAX_DEPTH: usize = 6;
const MAX_ENTRIES: usize = 2048;
const MAX_ROMS: usize = 128;

pub(super) enum Kickstarts {
    There,
    /// A whole sentence.
    Missing(String),
    /// The reason, for "Not checked: ...".
    Unknown(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rom {
    size: u64,
    crc32: u32,
    crc16: u16,
    aros: bool,
}

#[derive(Default)]
struct Found {
    roms: Vec<Rom>,
    /// Why the folder could not be judged completely.
    unsure: Option<String>,
}

pub(super) fn look(roms: Option<&Path>, whdboot: &Path, slave: &ParsedWHDLoadSlave) -> Kickstarts {
    let Some(folder) = roms else {
        return Kickstarts::Unknown(
            "Amiberry's settings do not say where its Kickstart files are".into(),
        );
    };
    let mut found = Found::default();
    let mut seen = 0;
    collect(folder, 0, &mut seen, &mut found);
    let mut missing = Vec::new();
    let mut unsure = None;
    if !found.roms.iter().any(|rom| rom.crc32 == A1200_31) {
        let name = "the Kickstart 3.1 for the Amiga 1200 (kick40068.A1200)";
        let another = found
            .roms
            .iter()
            .any(|rom| !rom.aros && !OTHER_MACHINES.contains(&rom.crc32));
        if let Some(why) = &found.unsure {
            unsure = Some(format!("{name} was not found, and {why}"));
        } else if another {
            unsure = Some(format!(
                "{name} was not found, only a Kickstart EmuWiz does not know"
            ));
        } else {
            missing.push(name.to_string());
        }
    }
    if let (Some(name), Some(size), Some(crc)) = (
        slave.kick_name.as_deref().map(str::trim),
        slave.kick_size,
        slave.kick_crc,
    ) && !name.is_empty()
    {
        let right = |rom: &Rom| rom.size == u64::from(size) && rom.crc16 == crc;
        let own = (!name.contains(['/', ':', '\\']))
            .then(|| rom_facts(&whdboot.join("save-data/Kickstarts").join(name)).ok())
            .flatten()
            .flatten();
        if !own.as_ref().is_some_and(right) {
            let there = found.roms.iter().any(right);
            let handed_on = HANDED_ON.contains(&name.to_ascii_lowercase().as_str());
            if there && !handed_on {
                unsure = unsure.or(Some(format!(
                    "Amiberry may not hand {name} on to this game by itself"
                )));
            } else if !there {
                let another = found.roms.iter().any(|rom| {
                    !rom.aros
                        && rom.size == u64::from(size)
                        && rom.crc32 != A1200_31
                        && !OTHER_MACHINES.contains(&rom.crc32)
                });
                if let Some(why) = &found.unsure {
                    unsure = unsure.or(Some(format!("{name} was not found, and {why}")));
                } else if another {
                    unsure = unsure.or(Some(format!(
                        "{name} was not found, only a Kickstart EmuWiz does not know"
                    )));
                } else {
                    missing.push(format!("{name}, which this game needs"));
                }
            }
        }
    }
    if !missing.is_empty() {
        return Kickstarts::Missing(format!(
            "Amiberry's ROM folder {} does not hold {}. Put your own copy there; any file name \
             will do. Then open Paths in Amiberry and press \"Rescan ROMs\".",
            folder.display(),
            missing.join(" or ")
        ));
    }
    unsure.map_or(Kickstarts::There, Kickstarts::Unknown)
}

fn collect(folder: &Path, depth: usize, seen: &mut usize, found: &mut Found) {
    let could_not = |what: &Path, error: std::io::Error| {
        Some(format!("{} could not be read ({error})", what.display()))
    };
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if depth == 0 && error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            found.unsure = could_not(folder, error);
            return;
        }
    };
    for entry in entries {
        *seen += 1;
        if *seen > MAX_ENTRIES || found.roms.len() >= MAX_ROMS {
            found.unsure = Some(format!("{} holds too many files", folder.display()));
            return;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                found.unsure = could_not(folder, error);
                continue;
            }
        };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if depth < MAX_DEPTH {
                collect(&path, depth + 1, seen, found);
            } else {
                found.unsure = Some(format!("{} has too many folders", folder.display()));
            }
            continue;
        }
        match rom_facts(&path) {
            Ok(Some(rom)) => found.roms.push(rom),
            Ok(None) => {
                if let Some(why) = closed(&path) {
                    found.unsure = Some(why);
                }
            }
            Err(error) => found.unsure = could_not(&path, error),
        }
    }
}

/// A file that may hold a Kickstart EmuWiz cannot see into.
fn closed(path: &Path) -> Option<String> {
    let packed = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["zip", "7z", "lha", "lzx", "rar", "gz", "adz", "roz"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    if packed {
        return Some(format!("{} is packed", path.display()));
    }
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    let mut start = [0u8; 11];
    let file = std::fs::File::open(path);
    (file
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && &start == b"AMIROMTYPE1")
        .then(|| format!("{} is encrypted", path.display()))
}

type Stamp = (u64, SystemTime);

/// `None` for a file that is not the size of a Kickstart. A file is read once
/// while its size and time stay the same.
fn rom_facts(path: &Path) -> std::io::Result<Option<Rom>> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, (Stamp, Rom)>>> = Mutex::new(None);
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        // A link that leads nowhere is no Kickstart.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || !SIZES.contains(&metadata.len()) {
        return Ok(None);
    }
    let stamp = (metadata.len(), metadata.modified()?);
    if let Some((_, rom)) = KNOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(path)
        .filter(|(held, _)| *held == stamp)
    {
        return Ok(Some(*rom));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(metadata.len() + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(std::io::Error::other("it changed while it was read"));
    }
    let mut crc16 = Crc16::default();
    crc16.update(&bytes);
    let rom = Rom {
        size: metadata.len(),
        crc32: crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&bytes),
        crc16: crc16.finish(),
        aros: bytes.windows(4).any(|word| word == b"AROS"),
    };
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if known.len() >= MAX_ROMS * 4 {
        known.clear();
    }
    known.insert(path.to_path_buf(), (stamp, rom));
    Ok(Some(rom))
}

/// Made-up bytes of this size whose CRC32 is `wanted`: no real ROM in tests.
#[cfg(test)]
pub(super) fn made_up_rom(size: usize, wanted: u32) -> Vec<u8> {
    let table: Vec<u32> = (0..256u32)
        .map(|byte| {
            (0..8).fold(byte, |crc, _| {
                if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                }
            })
        })
        .collect();
    let mut bytes = vec![0x4e_u8; size - 4];
    let mut state = bytes.iter().fold(u32::MAX, |state, byte| {
        table[((state ^ u32::from(*byte)) & 0xff) as usize] ^ (state >> 8)
    });
    let mut back = !wanted;
    let mut steps = Vec::new();
    for _ in 0..4 {
        let step = table
            .iter()
            .position(|entry| entry >> 24 == back >> 24)
            .unwrap();
        steps.push(step as u32);
        back = (back ^ table[step]) << 8;
    }
    for step in steps.into_iter().rev() {
        bytes.push(((state ^ step) & 0xff) as u8);
        state = table[step as usize] ^ (state >> 8);
    }
    assert_eq!(!state, wanted);
    bytes
}

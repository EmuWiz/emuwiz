//! Zipped Amiga system ROMs (Kickstart) kept beside a game collection.
//!
//! They are firmware: never a game, and never a file "skipped as unsupported".
//! Recognised by the checksums in the ZIP's own directory alone, so a name
//! proves nothing and nothing is unpacked to look. Preservation sets keep a
//! Kickstart of the 32-bit Amigas as its two chips, which no emulator takes;
//! [`SystemRom::read_whole`] joins them, and gives a ROM only when its
//! checksum is the known one. Files are only ever read.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::archive_member::MemberInfo;

/// How a scan notes such a file (`scan_fingerprints.non_archive_kind`).
pub(crate) const SCAN_KIND: &str = "amiga_system_rom";
/// Larger than any ZIP of two 256 KB chips, so a game is never opened for this.
const MAX_ZIP_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Known {
    name: &'static str,
    /// CRC32 of each chip in the ZIP, in the order they are joined.
    chips: &'static [u32],
    /// Bytes of one chip.
    size: u64,
    /// CRC32 of the ROM an emulator takes. `None`: no emulator takes it.
    whole: Option<u32>,
}

const fn one(name: &'static str, chip: &'static [u32; 1], kib: u64) -> Known {
    Known {
        name,
        chips: chip,
        size: kib * 1024,
        whole: Some(chip[0]),
    }
}

const fn two(name: &'static str, chips: &'static [u32; 2], whole: u32) -> Known {
    Known {
        name,
        chips,
        size: 256 * 1024,
        whole: Some(whole),
    }
}

const fn start_up(name: &'static str, chips: &'static [u32; 2], kib: u64) -> Known {
    Known {
        name,
        chips,
        size: kib * 1024,
        whole: None,
    }
}

/// Every ROM and joined pair here passes the Kickstart's own checksum too.
const KNOWN: [Known; 24] = [
    start_up(
        "Amiga 1000 start-up ROM (8 KB)",
        &[0x4255_3bc4, 0x8e5b_9a37],
        4,
    ),
    start_up(
        "Amiga 1000 start-up ROM (64 KB)",
        &[0x76bd_46ec, 0xdd51_6b6d],
        32,
    ),
    one("Kickstart 1.2 (A500, A2000)", &[0xa6ce_1636], 256),
    one("Kickstart 1.3 (A500, A2000)", &[0xc4f0_f55f], 256),
    one("Kickstart 1.4 beta (A500, A2000)", &[0xa3ba_6116], 256),
    two(
        "Kickstart 1.4 (A3000)",
        &[0x5832_7536, 0xfe2f_7fb9],
        0xbc0e_c13f,
    ),
    two(
        "Kickstart 2.04 (A3000)",
        &[0xa245_dbdf, 0x7db1_332b],
        0x234a_7233,
    ),
    one("Kickstart 2.04 (A500 Plus, A2000)", &[0xc3bd_b240], 512),
    one(
        "Kickstart 2.04 prototype (A500 Plus, A2000)",
        &[0x8da9_bd72],
        512,
    ),
    one("Kickstart 2.05 prototype (A600)", &[0x4c0c_1603], 512),
    one("Kickstart 2.05 37.299 (A600)", &[0x8302_8fb5], 512),
    one("Kickstart 2.05 37.300 (A600HD)", &[0x6446_6c2a], 512),
    one("Kickstart 2.05 37.350 (A600HD)", &[0x43b0_df7b], 512),
    two(
        "Kickstart 3.0 beta (A3000)",
        &[0x1b64_ea21, 0xf274_2238],
        0xc94a_a7fd,
    ),
    two(
        "Kickstart 3.0 (A1200)",
        &[0xc742_a412, 0xd55c_6ec6],
        0x6c9b_07d2,
    ),
    two(
        "Kickstart 3.0 (A4000)",
        &[0x36f6_4dd0, 0x1726_6a55],
        0x9e6a_c152,
    ),
    two(
        "Kickstart 3.1 beta (A3000)",
        &[0x6dcb_b6da, 0xe1e0_ad9f],
        0x3add_f0d6,
    ),
    one("Kickstart 3.1 (A500, A600, A2000)", &[0xfc24_ae0d], 512),
    two(
        "Kickstart 3.1 (A1200)",
        &[0x08db_f275, 0x16c0_7bf8],
        0x1483_a091,
    ),
    two(
        "Kickstart 3.1 (A3000)",
        &[0x286b_9a0d, 0x0b8c_de6a],
        0xefb2_39cc,
    ),
    two(
        "Kickstart 3.1 (A4000)",
        &[0xb2af_34f8, 0xe656_36a3],
        0xd6ba_e334,
    ),
    one("Kickstart 3.1 prototype (A600)", &[0x8ece_d804], 512),
    two(
        "Kickstart 3.1 40.070 (A4000)",
        &[0xf9cb_ecc9, 0xf824_8355],
        0x2b45_66f1,
    ),
    two(
        "Kickstart 3.1 40.070 (A4000T)",
        &[0x0ca9_4f70, 0xdfe0_3120],
        0x7593_2c3a,
    ),
];

/// A ZIP that holds one known Amiga system ROM and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemRom {
    pub path: PathBuf,
    /// "Kickstart 3.1 (A1200)".
    pub name: &'static str,
    /// The CRC32 of the ROM as an emulator takes it. `None`: it is a system
    /// ROM, but not one an emulator can be given.
    pub crc32: Option<u32>,
    known: Known,
}

/// What `path` is, when it is a ZIP of one known Amiga system ROM.
#[must_use]
pub fn recognise(path: &Path) -> Option<SystemRom> {
    let zipped = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    if !zipped {
        return None;
    }
    let facts = std::fs::metadata(path).ok()?;
    if !facts.is_file() || facts.len() > MAX_ZIP_BYTES {
        return None;
    }
    let listing =
        crate::archive_member::list_members(path, &std::sync::atomic::AtomicBool::new(false))
            .ok()?;
    if listing.truncated {
        return None;
    }
    let known = *KNOWN.iter().find(|known| holds(known, &listing.members))?;
    Some(SystemRom {
        path: path.to_path_buf(),
        name: known.name,
        crc32: known.whole,
        known,
    })
}

fn holds(known: &Known, members: &[MemberInfo]) -> bool {
    members.len() == known.chips.len()
        && members.iter().all(|member| {
            !member.is_dir
                && !member.is_link
                && !member.encrypted
                && member.size == Some(known.size)
        })
        && known
            .chips
            .iter()
            .all(|chip| members.iter().any(|member| member.crc32 == Some(*chip)))
}

impl SystemRom {
    /// The ROM as an emulator takes it, its chips joined where it was kept as
    /// two. Reads the ZIP again and trusts only the checksum of the result.
    pub fn read_whole(&self) -> Result<Vec<u8>, String> {
        let wanted = self
            .crc32
            .ok_or_else(|| format!("no emulator can be given the {}", self.name))?;
        let failed = |error: String| format!("{} could not be read: {error}", self.path.display());
        let file = std::fs::File::open(&self.path).map_err(|error| failed(error.to_string()))?;
        let mut zip = crate::zip_open::open_zip(file).map_err(|error| failed(error.to_string()))?;
        let mut chips = Vec::new();
        for chip in self.known.chips {
            let mut found = None;
            for index in 0..zip.len().min(self.known.chips.len()) {
                let member = zip
                    .by_index(index)
                    .map_err(|error| failed(error.to_string()))?;
                if member.crc32() != *chip || member.size() != self.known.size {
                    continue;
                }
                let mut bytes = Vec::new();
                member
                    .take(self.known.size + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| failed(error.to_string()))?;
                found = Some(bytes);
                break;
            }
            let found = found.filter(|bytes| bytes.len() as u64 == self.known.size);
            chips.push(found.ok_or_else(|| failed("it has changed".into()))?);
        }
        let whole = match chips.as_slice() {
            [first, second] => join(first, second),
            _ => chips.remove(0),
        };
        if crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&whole) != wanted {
            return Err(failed("its contents are not the known ROM".into()));
        }
        Ok(whole)
    }
}

/// EmuWiz's own folder for Kickstart files made from these ZIPs. Emulator
/// setup (Amiberry's Kickstart search, `launch::amiberry_kickstarts`) looks
/// here as well as in the BIOS folder the person picked.
pub fn managed_folder() -> Option<PathBuf> {
    crate::app_dirs::data_dir()
        .ok()
        .map(|data| data.join("amiga-kickstarts"))
}

impl SystemRom {
    /// Writes the whole ROM into `folder` as `<crc32>.rom` (a name that says
    /// nothing a person must keep; emulators know a Kickstart by content)
    /// and returns the file. Only a ROM whose joined checksum is the known one
    /// is written; the file is made beside its final name and renamed, and an
    /// identical file already there is left alone. The ZIP is only read.
    pub fn write_into(&self, folder: &Path) -> Result<PathBuf, String> {
        let bytes = self.read_whole()?;
        let crc = self
            .crc32
            .ok_or_else(|| format!("no emulator can be given the {}", self.name))?;
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("{} could not be made: {error}", folder.display()))?;
        let target = folder.join(format!("{crc:08x}.rom"));
        if std::fs::read(&target).is_ok_and(|held| held == bytes) {
            return Ok(target);
        }
        let part = folder.join(format!(".{crc:08x}.rom.part"));
        std::fs::write(&part, &bytes)
            .and_then(|()| std::fs::rename(&part, &target))
            .map_err(|error| format!("{} could not be written: {error}", target.display()))?;
        Ok(target)
    }
}

/// Two 16-bit chips side by side on a 32-bit bus, each kept with its bytes
/// swapped.
fn join(first: &[u8], second: &[u8]) -> Vec<u8> {
    first
        .chunks_exact(2)
        .zip(second.chunks_exact(2))
        .flat_map(|(a, b)| [a[1], a[0], b[1], b[0]])
        .collect()
}

/// "Amiga system ROMs (Kickstart), not games: 24", when a scan found any.
pub fn scan_line(found: usize) -> Option<String> {
    (found > 0).then(|| {
        format!("Amiga system ROMs (Kickstart), not games: {found}. The Firmware page lists them.")
    })
}

impl crate::Database {
    /// The Amiga system ROMs the last scans saw in the game folders, each
    /// looked at again now. Reads files: call it on a worker.
    pub fn amiga_system_roms(&self) -> crate::Result<Vec<SystemRom>> {
        let mut found: Vec<SystemRom> = self
            .scanned_non_archives_of_kind(SCAN_KIND)?
            .iter()
            .filter_map(|path| recognise(path))
            .collect();
        found.sort_by(|a, b| a.name.cmp(b.name).then_with(|| a.path.cmp(&b.path)));
        Ok(found)
    }
}

#[cfg(test)]
mod tests;

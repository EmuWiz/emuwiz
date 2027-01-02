//! The machines an IPF floppy image says it is for.
//!
//! IPF is shared by several home computers, so neither the extension nor a
//! folder settles the system. The image does: after its 12-byte `CAPS` record
//! comes a 96-byte `INFO` record whose checksum covers it and which lists up
//! to four platforms. Only the record is read; the disk is not decoded.

/// Bytes needed from the start of the file: the `CAPS` and `INFO` records.
pub const IPF_HEADER_BYTES: usize = 12 + 96;

const INFO: usize = 12;
const PLATFORMS: usize = INFO + 12 + 12 * 4;

/// [`ipf_platforms`] of a loose `.ipf` file; `Ok(None)` for any other file.
/// Never follows a final symlink or blocks on a FIFO.
pub fn read_ipf_platforms(
    path: &std::path::Path,
) -> std::io::Result<Option<Vec<Option<&'static str>>>> {
    use std::io::Read;
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("ipf"))
    {
        return Ok(None);
    }
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(path)?;
    let mut start = Vec::with_capacity(IPF_HEADER_BYTES);
    file.take(IPF_HEADER_BYTES as u64).read_to_end(&mut start)?;
    Ok(ipf_platforms(&start))
}

/// The platforms named by a valid `INFO` record. `None` entries are platform
/// numbers this build does not map; they are never guessed. `None` overall
/// when the record is missing, damaged or names nothing.
pub fn ipf_platforms(start: &[u8]) -> Option<Vec<Option<&'static str>>> {
    let header = start.get(..IPF_HEADER_BYTES)?;
    let word = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    if &header[..4] != b"CAPS"
        || word(4) != 12
        || &header[INFO..INFO + 4] != b"INFO"
        || word(INFO + 4) != 96
    {
        return None;
    }
    // The checksum is computed with its own field as zero.
    let mut crc = flate2::Crc::new();
    crc.update(&header[INFO..INFO + 8]);
    crc.update(&[0; 4]);
    crc.update(&header[INFO + 12..]);
    if crc.sum() != word(INFO + 8) {
        return None;
    }
    let named: Vec<Option<&'static str>> = (0..4)
        .map(|index| word(PLATFORMS + index * 4))
        .filter(|id| *id != 0)
        .map(|id| match id {
            1 => Some("Amiga"),
            2 => Some("AtariST"),
            5 => Some("ZX Spectrum"),
            _ => None,
        })
        .collect();
    (!named.is_empty()).then_some(named)
}

/// What a loose IPF disk says about systems other than `platform`, the one its
/// game has. Information only: the game's system is never changed by it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherSystems {
    /// Registry ids, in the disk's order.
    pub named: Vec<&'static str>,
    /// The disk names `platform` as well.
    pub this_too: bool,
}

/// `None` when the file is no readable IPF, names no other system, or names a
/// machine this build does not map and not `platform`: that one might be it.
pub fn other_systems(path: &std::path::Path, platform: &str) -> Option<OtherSystems> {
    let all = read_ipf_platforms(path).ok()??;
    let same = |id: &str| {
        id == platform || crate::platform::equivalent_platform_ids(platform).contains(&id)
    };
    let this_too = all.iter().flatten().any(|id| same(id));
    if !this_too && all.contains(&None) {
        return None;
    }
    let mut named = Vec::new();
    for id in all.into_iter().flatten().filter(|id| !same(id)) {
        if !named.contains(&id) {
            named.push(id);
        }
    }
    (!named.is_empty()).then_some(OtherSystems { named, this_too })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A synthetic image: records only, no disk data.
    pub(crate) fn ipf_naming(platforms: &[u32]) -> Vec<u8> {
        let mut bytes = b"CAPS".to_vec();
        bytes.extend(12u32.to_be_bytes());
        bytes.extend([0; 4]);
        let mut info = b"INFO".to_vec();
        info.extend(96u32.to_be_bytes());
        info.extend([0; 4]);
        info.extend(1u32.to_be_bytes());
        info.resize(60, 0);
        for index in 0..4 {
            info.extend(platforms.get(index).copied().unwrap_or(0).to_be_bytes());
        }
        info.resize(96, 0);
        let mut crc = flate2::Crc::new();
        crc.update(&info);
        info[8..12].copy_from_slice(&crc.sum().to_be_bytes());
        bytes.extend(info);
        bytes
    }

    #[test]
    fn the_info_record_names_the_machines_and_nothing_else_does() {
        assert_eq!(ipf_platforms(&ipf_naming(&[1])), Some(vec![Some("Amiga")]));
        assert_eq!(
            ipf_platforms(&ipf_naming(&[1, 2])),
            Some(vec![Some("Amiga"), Some("AtariST")])
        );
        assert_eq!(ipf_platforms(&ipf_naming(&[9])), Some(vec![None]));
        assert_eq!(ipf_platforms(&ipf_naming(&[])), None);
        let good = ipf_naming(&[1]);
        assert_eq!(ipf_platforms(&good[..IPF_HEADER_BYTES - 1]), None);
        for at in [0, 12, 15, INFO + 9, PLATFORMS + 3, IPF_HEADER_BYTES - 1] {
            let mut damaged = good.clone();
            damaged[at] ^= 0x10;
            assert_eq!(ipf_platforms(&damaged), None, "byte {at}");
        }
    }

    #[test]
    fn a_disk_for_two_computers_names_the_other_one() {
        let dir = tempfile::tempdir().unwrap();
        let disk = |platforms: &[u32]| {
            let path = dir.path().join("disk.ipf");
            std::fs::write(&path, ipf_naming(platforms)).unwrap();
            path
        };
        let other = |platforms: &[u32], platform: &str| other_systems(&disk(platforms), platform);
        let says = |named: &[&'static str], this_too| {
            Some(OtherSystems {
                named: named.to_vec(),
                this_too,
            })
        };
        assert_eq!(other(&[1, 2], "Amiga"), says(&["AtariST"], true));
        assert_eq!(other(&[1, 2], "AtariST"), says(&["Amiga"], true));
        assert_eq!(other(&[2, 2], "Amiga"), says(&["AtariST"], false));
        assert_eq!(other(&[1], "Amiga"), None);
        // 3 is a machine this build does not map: it might be this one.
        assert_eq!(other(&[2, 3], "Amiga"), None);
        assert_eq!(other(&[1, 3], "Amiga"), None);
        let plain = dir.path().join("disk.adf");
        std::fs::write(&plain, ipf_naming(&[1, 2])).unwrap();
        assert_eq!(other_systems(&plain, "Amiga"), None);
    }
}

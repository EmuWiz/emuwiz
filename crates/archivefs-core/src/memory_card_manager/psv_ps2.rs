//! A PS2 save in the PS3 `.psv` container, read into EmuWiz's verified `.psu`
//! structure so the existing, tested import path can add it to a card.
//!
//! Layout used (published; stated by two related sources, not yet checked
//! against a real file): 0x40-byte header (magic `\0VSP`, save type at 0x3C =
//! 2), PS2 header at 0x40 with the file count at 0x64, the save folder's
//! 56-byte record at 0x68, then 60-byte file records from 0xA0, each giving
//! its size, name and the absolute offset of its bytes. The signature is not
//! checked (it needs a secret key that EmuWiz does not hold); it is read only.

use super::ps2::Psu;

const FILE_RECORD: usize = 60;
const FIRST_RECORD: usize = 0xA0;
const DIRECTORY_MODE: u16 = 0x8427;
const FILE_MODE: u16 = 0x8497;

fn le32(bytes: &[u8], at: usize) -> Option<usize> {
    let raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw) as usize)
}

fn name_of(field: &[u8]) -> Option<Vec<u8>> {
    let name: Vec<u8> = field.iter().take_while(|b| **b != 0).copied().collect();
    let plain = !name.is_empty()
        && name
            .iter()
            .all(|b| (0x20..0x7f).contains(b) && *b != b'/' && *b != b'\\');
    plain.then_some(name)
}

/// One 512-byte `.psu` record.
fn record(mode: u16, length: usize, created: &[u8], modified: &[u8], name: &[u8]) -> Vec<u8> {
    let mut entry = vec![0u8; 512];
    entry[0..2].copy_from_slice(&mode.to_le_bytes());
    entry[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    entry[8..16].copy_from_slice(created);
    entry[0x18..0x20].copy_from_slice(modified);
    entry[0x40..0x40 + name.len()].copy_from_slice(name);
    entry
}

/// `None` when this is not a PS2 `.psv` or anything in it does not add up
/// (nothing is guessed).
pub(super) fn to_psu(bytes: &[u8]) -> Option<Psu> {
    if bytes.get(..4)? != [0, b'V', b'S', b'P'] || le32(bytes, 0x3C)? != 2 {
        return None;
    }
    let files = le32(bytes, 0x64)?;
    if files == 0 || files > crate::memory_card_inventory::PS2_PSU_MAX_FILES {
        return None;
    }
    let directory = bytes.get(0x68..0xA0)?;
    let folder = name_of(&directory[0x18..0x38])?;
    let (created, modified) = (&directory[0..8], &directory[8..16]);
    let table_end = FIRST_RECORD.checked_add(FILE_RECORD.checked_mul(files)?)?;
    if table_end > bytes.len() {
        return None;
    }
    let mut psu = Psu {
        root: record(DIRECTORY_MODE, files + 2, created, modified, &folder),
        dot: record(DIRECTORY_MODE, 0, created, modified, b"."),
        dotdot: record(DIRECTORY_MODE, 0, created, modified, b".."),
        files: Vec::new(),
    };
    let mut seen: Vec<Vec<u8>> = Vec::new();
    for index in 0..files {
        let at = FIRST_RECORD + index * FILE_RECORD;
        let file = bytes.get(at..at + FILE_RECORD)?;
        let size = le32(file, 0x14)?;
        let start = le32(file, 0x38)?;
        let name = name_of(&file[0x18..0x38])?;
        if seen.contains(&name) || start < table_end {
            return None;
        }
        let data = bytes.get(start..start.checked_add(size)?)?;
        psu.files.push((
            record(FILE_MODE, size, &file[0..8], &file[8..16], &name),
            data.to_vec(),
        ));
        seen.push(name);
    }
    Some(psu)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `.psv` built from the published layout (not from a real file).
    pub(crate) fn fixture(folder: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let table_end = FIRST_RECORD + FILE_RECORD * files.len();
        let mut out = vec![0u8; table_end];
        out[1..4].copy_from_slice(b"VSP");
        out[0x38..0x3C].copy_from_slice(&0x2Cu32.to_le_bytes());
        out[0x3C..0x40].copy_from_slice(&2u32.to_le_bytes());
        out[0x64..0x68].copy_from_slice(&(files.len() as u32).to_le_bytes());
        out[0x68..0x70].copy_from_slice(&[0, 5, 4, 3, 2, 1, 0xE8, 0x07]);
        out[0x68 + 0x18..0x68 + 0x18 + folder.len()].copy_from_slice(folder.as_bytes());
        let mut data = Vec::new();
        for (index, (name, bytes)) in files.iter().enumerate() {
            let at = FIRST_RECORD + index * FILE_RECORD;
            out[at + 0x14..at + 0x18].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            out[at + 0x18..at + 0x18 + name.len()].copy_from_slice(name.as_bytes());
            let start = table_end + data.len();
            out[at + 0x38..at + 0x3C].copy_from_slice(&(start as u32).to_le_bytes());
            data.extend_from_slice(bytes);
        }
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn a_psv_reads_into_the_same_save_a_psu_holds() {
        let psv = fixture(
            "BESLES-50009GAME",
            &[("icon.sys", b"sysdata"), ("GAME.DAT", &[7u8; 3000])],
        );
        let psu = to_psu(&psv).expect("reads");
        assert_eq!(psu.files.len(), 2);
        assert_eq!(psu.files[0].1, b"sysdata");
        assert_eq!(psu.files[1].1, vec![7u8; 3000]);
        assert_eq!(&psu.root[0x40..0x50], b"BESLES-50009GAME");
        assert_eq!(u32::from_le_bytes(psu.root[4..8].try_into().unwrap()), 4);
        // It is accepted by the .psu reader after writing it as a .psu.
        let written = super::super::ps2::write_psu_standard(&psu);
        assert_eq!(super::super::ps2::parse_psu_standard(&written), Some(psu));
    }

    #[test]
    fn anything_that_does_not_add_up_is_refused_not_guessed() {
        let good = fixture("BESLES-50009GAME", &[("a.dat", b"abc")]);
        assert!(to_psu(&good).is_some());
        let mut ps1 = good.clone();
        ps1[0x3C] = 1;
        assert!(to_psu(&ps1).is_none());
        assert!(to_psu(&good[..good.len() - 1]).is_none());
        let mut pointing_into_header = good.clone();
        pointing_into_header[FIRST_RECORD + 0x38] = 0x10;
        assert!(to_psu(&pointing_into_header).is_none());
        let mut bad_name = good.clone();
        bad_name[FIRST_RECORD + 0x18] = b'/';
        assert!(to_psu(&bad_name).is_none());
        let twice = fixture("X-1", &[("a", b"1"), ("a", b"2")]);
        assert!(to_psu(&twice).is_none());
        assert!(to_psu(b"").is_none());
    }
}

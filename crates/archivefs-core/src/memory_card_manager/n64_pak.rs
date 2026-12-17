//! A read-only look at a Nintendo 64 Controller Pak image (`.mpk`, raw 32 KB
//! or a DexDrive `.n64`): which notes it holds, checked against the pak's own
//! checksums.
//!
//! Layout used (published; the two written sources it comes from probably
//! share a lineage, so it was also checked against 32 real, blank paks held in
//! emulator saves: the ID block and its two checksums, and the page-table
//! checksum, which covers bytes 0x0A onward, matched in every one; the
//! written survey gave a different range, which fits only 20 of the 32): 128 pages of 0x100 bytes; page 0 ID block, page 1 index
//! table (page 2 its backup), pages 3-4 note table (16 x 32 bytes), pages 5
//! to 127 save data. Checked only against fixtures built from that layout,
//! not yet against a real pak file. Nothing is written.

use serde::Serialize;

pub const PAK_BYTES: usize = 0x8000;
const PAGE: usize = 0x100;
const DEXDRIVE_MAGIC: &[u8] = b"123-456-STD\0";
const DEXDRIVE_HEADER: usize = 0x1040;
/// An emulator `.srm` holding EEPROM/SRAM/Flash data plus four paks.
const SRM_BYTES: usize = 0x48800;
const SRM_PAKS_AT: usize = 0x800;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    pub game_code: String,
    pub publisher: String,
    /// The note's name; characters outside the known table show as `?`.
    pub name: String,
    pub start_page: u16,
    pub pages: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pak {
    pub notes: Vec<Note>,
    pub free_pages: u16,
    /// True when the file was a DexDrive `.n64` (header skipped).
    pub dexdrive: bool,
    pub problems: Vec<String>,
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn ascii(field: &[u8]) -> String {
    field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| {
            if (0x20..0x7f).contains(b) {
                *b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// The note-name characters the survey documents: space, digits, A-Z.
fn note_name(field: &[u8]) -> String {
    const LETTERS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| match b {
            0x01 => ' ',
            0x10..=0x33 => LETTERS[usize::from(b - 0x10)] as char,
            _ => '?',
        })
        .collect()
}

fn id_block_sound(block: &[u8]) -> bool {
    let sum = block[..0x1C].chunks_exact(2).fold(0u16, |sum, w| {
        sum.wrapping_add(u16::from_be_bytes([w[0], w[1]]))
    });
    be16(block, 0x1C) == sum && be16(block, 0x1E) == 0xFFF2u16.wrapping_sub(sum)
}

/// The page table's checksum byte (byte 1) covers the entries from page 5 on
/// (bytes 0x0A..0x100).
fn index_sound(page: &[u8]) -> bool {
    page[1] == page[0x0A..].iter().fold(0u8, |sum, b| sum.wrapping_add(*b))
}

/// The notes in a pak image. `None` when this does not look like a Controller
/// Pak at all (wrong size, or no readable ID block).
pub fn read(bytes: &[u8]) -> Option<Pak> {
    read_banks(bytes).into_iter().next()
}

/// Every formatted pak in `bytes`: a plain `.mpk`, a DexDrive `.n64`, or an
/// emulator save holding four paks (Mupen64Plus-style `.srm`: 0x800 bytes of
/// other save data, then four 32 KB paks; or four paks back to back).
pub fn read_banks(bytes: &[u8]) -> Vec<Pak> {
    if bytes.len() == SRM_BYTES || bytes.len() == 4 * PAK_BYTES {
        let base = if bytes.len() == SRM_BYTES {
            SRM_PAKS_AT
        } else {
            0
        };
        return (0..4)
            .filter_map(|bank| {
                let start = base + bank * PAK_BYTES;
                read_one(&bytes[start..start + PAK_BYTES])
            })
            .collect();
    }
    read_one(bytes).into_iter().collect()
}

fn read_one(bytes: &[u8]) -> Option<Pak> {
    let dexdrive = bytes.starts_with(DEXDRIVE_MAGIC);
    let image = if dexdrive {
        bytes.get(DEXDRIVE_HEADER..DEXDRIVE_HEADER + PAK_BYTES)?
    } else if bytes.len() >= PAK_BYTES && bytes.len().is_multiple_of(PAK_BYTES) {
        // A plain .mpk; further banks (multi-bank paks) are not read.
        &bytes[..PAK_BYTES]
    } else {
        return None;
    };
    let id_blocks = [0x20usize, 0x60, 0x80, 0xC0];
    let sound_ids = id_blocks
        .iter()
        .filter(|at| id_block_sound(&image[**at..**at + 0x20]))
        .count();
    if sound_ids == 0 {
        return None;
    }
    let mut problems = Vec::new();
    if sound_ids < id_blocks.len() {
        problems.push("some copies of the pak's ID block do not match their checksums".into());
    }
    let (index, backup) = (&image[PAGE..2 * PAGE], &image[2 * PAGE..3 * PAGE]);
    // Some emulators leave a stale checksum byte in the backup copy, so the
    // copies are compared without it, and a bad checksum matters only when
    // neither copy matches.
    let entries = |page: &[u8]| -> Vec<u8> { [&page[..1], &page[2..]].concat() };
    if entries(index) != entries(backup) {
        problems.push("the pak's page table and its backup copy differ".into());
    }
    if !index_sound(index) && !index_sound(backup) {
        problems.push("the pak's page table does not match its checksum".into());
    }
    let mut notes = Vec::new();
    for slot in 0..16 {
        let at = 3 * PAGE + slot * 32;
        let entry = &image[at..at + 32];
        let start = be16(entry, 6);
        if entry[..4] == [0; 4] || entry[8] & 0x02 == 0 || start < 5 || usize::from(start) >= 128 {
            continue;
        }
        // Follow the page chain; 1 ends it, 3 is a free page.
        let (mut page, mut pages, mut ended) = (usize::from(start), 0u16, false);
        while pages < 123 {
            pages += 1;
            let next = be16(index, 2 * page);
            if next == 1 {
                ended = true;
                break;
            }
            if next < 5 || usize::from(next) >= 128 {
                break;
            }
            page = usize::from(next);
        }
        let name = note_name(&entry[0x10..0x20]);
        if !ended {
            problems.push(format!(
                "the pages of note {name} do not follow the page table"
            ));
        }
        notes.push(Note {
            game_code: ascii(&entry[..4]),
            publisher: ascii(&entry[4..6]),
            name,
            start_page: start,
            pages,
        });
    }
    let free_pages = (5..128).filter(|p| be16(index, 2 * p) == 3).count() as u16;
    Some(Pak {
        notes,
        free_pages,
        dexdrive,
        problems,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A pak built from the published layout (not from a real file):
    /// `(game code, name, start page, pages)` per note.
    pub(crate) fn fixture(notes: &[(&str, &str, u16, u16)]) -> Vec<u8> {
        let mut pak = vec![0u8; PAK_BYTES];
        for at in [0x20usize, 0x60, 0x80, 0xC0] {
            pak[at + 0x19] = 1;
            pak[at + 0x1A] = 1;
            let sum = pak[at..at + 0x1C].chunks_exact(2).fold(0u16, |s, w| {
                s.wrapping_add(u16::from_be_bytes([w[0], w[1]]))
            });
            pak[at + 0x1C..at + 0x1E].copy_from_slice(&sum.to_be_bytes());
            pak[at + 0x1E..at + 0x20].copy_from_slice(&0xFFF2u16.wrapping_sub(sum).to_be_bytes());
        }
        let mut index = vec![0u8; PAGE];
        for page in 5..128 {
            index[2 * page..2 * page + 2].copy_from_slice(&3u16.to_be_bytes());
        }
        for (slot, (code, name, start, pages)) in notes.iter().enumerate() {
            let at = 3 * PAGE + slot * 32;
            pak[at..at + 4].copy_from_slice(code.as_bytes());
            pak[at + 4..at + 6].copy_from_slice(b"01");
            pak[at + 6..at + 8].copy_from_slice(&start.to_be_bytes());
            pak[at + 8] = 0x02;
            for (i, c) in name.bytes().enumerate() {
                pak[at + 0x10 + i] = match c {
                    b' ' => 1,
                    b'0'..=b'9' => 0x10 + (c - b'0'),
                    _ => 0x1A + (c - b'A'),
                };
            }
            for i in 0..*pages {
                let page = usize::from(start + i);
                let next = if i + 1 == *pages { 1 } else { start + i + 1 };
                index[2 * page..2 * page + 2].copy_from_slice(&next.to_be_bytes());
            }
        }
        index[1] = index[0x0A..].iter().fold(0u8, |s, b| s.wrapping_add(*b));
        pak[PAGE..2 * PAGE].copy_from_slice(&index);
        pak[2 * PAGE..3 * PAGE].copy_from_slice(&index);
        pak
    }

    #[test]
    fn a_clean_pak_lists_its_notes() {
        let pak = fixture(&[("NSME", "SUPER MARIO 64", 5, 4), ("NZLE", "ZELDA", 9, 2)]);
        let report = read(&pak).expect("reads");
        assert_eq!(report.notes.len(), 2);
        assert_eq!(report.notes[0].game_code, "NSME");
        assert_eq!(report.notes[0].name, "SUPER MARIO 64");
        assert_eq!((report.notes[0].start_page, report.notes[0].pages), (5, 4));
        assert_eq!(report.notes[1].pages, 2);
        assert_eq!(report.free_pages, 123 - 6);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert!(!report.dexdrive);
    }

    #[test]
    fn a_dexdrive_file_is_read_past_its_header() {
        let mut file = DEXDRIVE_MAGIC.to_vec();
        file.resize(DEXDRIVE_HEADER, 0);
        file.extend_from_slice(&fixture(&[("NSME", "MARIO", 5, 1)]));
        let report = read(&file).expect("reads");
        assert!(report.dexdrive);
        assert_eq!(report.notes[0].name, "MARIO");
    }

    #[test]
    fn damage_is_named_and_non_paks_are_not_read() {
        let mut pak = fixture(&[("NSME", "MARIO", 5, 2)]);
        pak[2 * PAGE + 20] ^= 0x01;
        let report = read(&pak).unwrap();
        assert!(
            report.problems.iter().any(|p| p.contains("backup")),
            "{:?}",
            report.problems
        );
        let mut chain = fixture(&[("NSME", "MARIO", 5, 2)]);
        chain[PAGE + 12] = 0;
        chain[PAGE + 13] = 0;
        let report = read(&chain).unwrap();
        assert!(report.problems.iter().any(|p| p.contains("do not follow")));
        assert!(read(&[]).is_none());
        assert!(read(&vec![0u8; PAK_BYTES]).is_none());
        assert!(read(&vec![0u8; 1000]).is_none());
    }

    #[test]
    fn an_emulator_save_with_four_paks_gives_each_formatted_one() {
        let mut srm = vec![0u8; SRM_BYTES];
        srm[SRM_PAKS_AT..SRM_PAKS_AT + PAK_BYTES].copy_from_slice(&fixture(&[("NSME", "A", 5, 1)]));
        srm[SRM_PAKS_AT + 2 * PAK_BYTES..SRM_PAKS_AT + 3 * PAK_BYTES]
            .copy_from_slice(&fixture(&[]));
        let paks = read_banks(&srm);
        assert_eq!(paks.len(), 2);
        assert_eq!(paks[0].notes.len(), 1);
        assert!(paks[1].notes.is_empty());
    }

    #[test]
    fn a_stale_backup_checksum_byte_is_not_damage() {
        let mut pak = fixture(&[("NSME", "MARIO", 5, 2)]);
        pak[2 * PAGE + 1] = 0x03;
        assert!(read(&pak).unwrap().problems.is_empty());
    }
}

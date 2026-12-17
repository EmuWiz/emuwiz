//! A read-only look at a GameCube memory card image (`.raw` / `.gcp`): which
//! saves it holds, checked against the card's own checksums.
//!
//! Layout used (published; from a written survey of the Dolphin and libogc
//! sources and the YAGCD notes, with its disagreements settled in favour of
//! Dolphin): 0x2000-byte blocks; block 0 header, 1 and 2 directory copies,
//! 3 and 4 block-allocation-map copies; the copy with the higher update
//! counter is the live one. Confirmed only against fixtures built from that
//! layout, not yet against a real card file. Only the first five blocks are
//! read; nothing is written.

use serde::Serialize;

pub const BLOCK: usize = 0x2000;
/// The five filesystem blocks: all that is needed to list the saves.
pub const FILESYSTEM_BYTES: usize = 5 * BLOCK;
const ENTRY: usize = 0x40;
const ENTRIES: usize = 127;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GcSave {
    /// Four-character game code, such as `GALE`.
    pub game_code: String,
    pub maker_code: String,
    pub name: String,
    pub blocks: u16,
    pub first_block: u16,
    /// Seconds since 2000-01-01 (the card's own clock).
    pub modified_seconds: u32,
    pub no_copy: bool,
    pub no_move: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GcCard {
    /// Total blocks on the card (64 for 512 KB … 2048 for 16 MB).
    pub total_blocks: u32,
    pub shift_jis: bool,
    pub saves: Vec<GcSave>,
    pub free_blocks: u16,
    /// What does not add up, in plain words. Empty when the card is clean.
    pub problems: Vec<String>,
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// The two stored checksums of `bytes[start..end]` (additive, inverse); a
/// result of 0xFFFF is stored as 0.
fn checksums(bytes: &[u8], start: usize, end: usize) -> (u16, u16) {
    let (mut sum, mut inverse) = (0u16, 0u16);
    for word in bytes[start..end].chunks_exact(2) {
        let value = u16::from_be_bytes([word[0], word[1]]);
        sum = sum.wrapping_add(value);
        inverse = inverse.wrapping_add(value ^ 0xFFFF);
    }
    let fix = |value: u16| if value == 0xFFFF { 0 } else { value };
    (fix(sum), fix(inverse))
}

/// Whether the two stored checksums at `at` match `bytes[start..end]`.
fn sound(bytes: &[u8], start: usize, end: usize, at: usize) -> bool {
    checksums(bytes, start, end) == (be16(bytes, at), be16(bytes, at + 2))
}

fn text(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    field[..end]
        .iter()
        .map(|b| {
            if (0x20..0x7f).contains(b) {
                *b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// One `.gci` save file: its 0x40-byte directory entry followed by its
/// blocks. `None` unless the size is exactly 0x40 plus the blocks the entry
/// names. Confirmed against real Dolphin saves.
pub fn read_gci(bytes: &[u8]) -> Option<GcSave> {
    let entry = bytes.get(..ENTRY)?;
    if entry[..4] == [0xFF; 4] || entry[6] != 0xFF {
        return None;
    }
    let blocks = be16(entry, 0x38);
    if blocks == 0 || bytes.len() != ENTRY + usize::from(blocks) * BLOCK {
        return None;
    }
    Some(GcSave {
        game_code: text(&entry[..4]),
        maker_code: text(&entry[4..6]),
        name: text(&entry[8..0x28]),
        blocks,
        first_block: be16(entry, 0x36),
        modified_seconds: u32::from_be_bytes([entry[0x28], entry[0x29], entry[0x2A], entry[0x2B]]),
        no_copy: entry[0x34] & 0x08 != 0,
        no_move: entry[0x34] & 0x10 != 0,
    })
}

/// The saves on a card, from its first five blocks. `None` when this is not
/// a GameCube card image (wrong size field or unreadable header).
pub fn read(bytes: &[u8]) -> Option<GcCard> {
    if bytes.len() < FILESYSTEM_BYTES {
        return None;
    }
    let megabits = be16(bytes, 0x22);
    if !matches!(megabits, 4 | 8 | 16 | 32 | 64 | 128) {
        return None;
    }
    let total_blocks = u32::from(megabits) * 16;
    let mut problems = Vec::new();
    if !sound(bytes, 0, 0x1FC, 0x1FC) {
        problems.push("the card's header checksum does not match".to_string());
    }
    let block = |n: usize| &bytes[n * BLOCK..(n + 1) * BLOCK];
    // Live copy: higher signed update counter, a tie goes to copy A.
    let live = |a: usize, b: usize, counter_at: usize, start: usize, end: usize, sums_at: usize| {
        let (first, second) = (block(a), block(b));
        let ok = |copy: &[u8]| sound(copy, start, end, sums_at);
        let (ca, cb) = (
            be16(first, counter_at) as i16,
            be16(second, counter_at) as i16,
        );
        match (ok(first), ok(second)) {
            (true, true) => (if cb > ca { second } else { first }, false),
            (true, false) => (first, true),
            (false, true) => (second, true),
            (false, false) => (if cb > ca { second } else { first }, true),
        }
    };
    let (directory, directory_bad) = live(1, 2, 0x1FFA, 0, 0x1FFC, 0x1FFC);
    let (map, map_bad) = live(3, 4, 4, 4, BLOCK, 0);
    if directory_bad {
        problems.push("one copy of the card's directory is damaged".to_string());
    }
    if map_bad {
        problems.push("one copy of the card's block map is damaged".to_string());
    }
    let mut saves = Vec::new();
    for index in 0..ENTRIES {
        let entry = &directory[index * ENTRY..(index + 1) * ENTRY];
        if entry[..4] == [0xFF; 4] {
            continue;
        }
        let first_block = be16(entry, 0x36);
        let blocks = be16(entry, 0x38);
        let in_range = u32::from(first_block) >= 5
            && u32::from(first_block) + u32::from(blocks) <= total_blocks
            && blocks > 0;
        if !in_range {
            problems.push(format!(
                "a save's blocks ({blocks} from block {first_block}) do not fit the card"
            ));
            continue;
        }
        // The block chain must visit exactly `blocks` blocks and end.
        let (mut at, mut walked) = (first_block, 0u16);
        while walked <= blocks {
            walked += 1;
            let slot = 0x0A + (usize::from(at) - 5) * 2;
            if slot + 2 > BLOCK {
                break;
            }
            let next = be16(map, slot);
            if next == 0xFFFF {
                break;
            }
            if next < 5 || u32::from(next) >= total_blocks {
                walked = blocks + 1;
                break;
            }
            at = next;
        }
        if walked != blocks {
            problems.push(format!(
                "the blocks of save {} do not follow the card's block map",
                text(&entry[8..0x28])
            ));
        }
        saves.push(GcSave {
            game_code: text(&entry[..4]),
            maker_code: text(&entry[4..6]),
            name: text(&entry[8..0x28]),
            blocks,
            first_block,
            modified_seconds: u32::from_be_bytes([
                entry[0x28],
                entry[0x29],
                entry[0x2A],
                entry[0x2B],
            ]),
            no_copy: entry[0x34] & 0x08 != 0,
            no_move: entry[0x34] & 0x10 != 0,
        });
    }
    Some(GcCard {
        total_blocks,
        shift_jis: be16(bytes, 0x24) == 1,
        saves,
        free_blocks: be16(map, 6),
        problems,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn put_sums(block: &mut [u8], start: usize, end: usize, at: usize) {
        let (sum, inverse) = checksums(block, start, end);
        block[at..at + 2].copy_from_slice(&sum.to_be_bytes());
        block[at + 2..at + 4].copy_from_slice(&inverse.to_be_bytes());
    }

    /// A card built from the published layout (not from a real file):
    /// `(game code, name, first block, blocks)` per save.
    pub(crate) fn fixture(megabits: u16, saves: &[(&str, &str, u16, u16)]) -> Vec<u8> {
        let total = usize::from(megabits) * 16;
        let mut card = vec![0xFFu8; total * BLOCK];
        card[0x22..0x24].copy_from_slice(&megabits.to_be_bytes());
        card[0x24..0x26].copy_from_slice(&0u16.to_be_bytes());
        put_sums(&mut card[..BLOCK], 0, 0x1FC, 0x1FC);
        let mut directory = vec![0xFFu8; BLOCK];
        let mut map = vec![0u8; BLOCK];
        map[4..6].copy_from_slice(&1u16.to_be_bytes());
        let mut used = 0u16;
        for (index, (code, name, first, blocks)) in saves.iter().enumerate() {
            let entry = &mut directory[index * ENTRY..(index + 1) * ENTRY];
            entry.fill(0);
            entry[..4].copy_from_slice(code.as_bytes());
            entry[4..6].copy_from_slice(b"01");
            entry[6] = 0xFF;
            entry[8..8 + name.len()].copy_from_slice(name.as_bytes());
            entry[0x28..0x2C].copy_from_slice(&1234u32.to_be_bytes());
            entry[0x34] = 0x04;
            entry[0x36..0x38].copy_from_slice(&first.to_be_bytes());
            entry[0x38..0x3A].copy_from_slice(&blocks.to_be_bytes());
            for i in 0..*blocks {
                let slot = 0x0A + usize::from(first - 5 + i) * 2;
                let next = if i + 1 == *blocks {
                    0xFFFF
                } else {
                    first + i + 1
                };
                map[slot..slot + 2].copy_from_slice(&next.to_be_bytes());
            }
            used += blocks;
        }
        directory[0x1FFA..0x1FFC].copy_from_slice(&1i16.to_be_bytes());
        put_sums(&mut directory, 0, 0x1FFC, 0x1FFC);
        let free = (total as u16 - 5) - used;
        map[6..8].copy_from_slice(&free.to_be_bytes());
        put_sums(&mut map, 4, BLOCK, 0);
        card[BLOCK..2 * BLOCK].copy_from_slice(&directory);
        card[2 * BLOCK..3 * BLOCK].copy_from_slice(&directory);
        card[3 * BLOCK..4 * BLOCK].copy_from_slice(&map);
        card[4 * BLOCK..5 * BLOCK].copy_from_slice(&map);
        card
    }

    #[test]
    fn a_clean_card_lists_its_saves_with_no_problems() {
        let card = fixture(
            16,
            &[("GALE", "Super Smash Bros", 5, 3), ("GZLE", "Zelda", 8, 2)],
        );
        let report = read(&card[..FILESYSTEM_BYTES]).expect("reads");
        assert_eq!(report.total_blocks, 256);
        assert_eq!(report.free_blocks, 251 - 5);
        assert_eq!(report.saves.len(), 2);
        assert_eq!(report.saves[0].game_code, "GALE");
        assert_eq!(report.saves[1].name, "Zelda");
        assert_eq!(
            (report.saves[1].first_block, report.saves[1].blocks),
            (8, 2)
        );
        assert!(report.problems.is_empty(), "{:?}", report.problems);
    }

    #[test]
    fn an_empty_card_has_no_saves_and_every_card_size_reads() {
        for megabits in [4u16, 8, 16, 32, 64, 128] {
            let card = fixture(megabits, &[]);
            let report = read(&card[..FILESYSTEM_BYTES]).unwrap();
            assert_eq!(report.total_blocks, u32::from(megabits) * 16);
            assert!(report.saves.is_empty() && report.problems.is_empty());
        }
    }

    #[test]
    fn damage_is_named_not_hidden() {
        let card = fixture(16, &[("GALE", "Save", 5, 2)]);
        // One directory copy damaged: still readable from the other, and said.
        let mut one_copy = card[..FILESYSTEM_BYTES].to_vec();
        one_copy[BLOCK + 3] ^= 0x55;
        let report = read(&one_copy).unwrap();
        assert_eq!(report.saves.len(), 1);
        assert!(report.problems.iter().any(|p| p.contains("directory")));
        // A broken block chain is reported.
        let mut broken = card[..FILESYSTEM_BYTES].to_vec();
        for block in [3, 4] {
            let at = block * BLOCK + 0x0A;
            broken[at..at + 2].copy_from_slice(&0xFFFFu16.to_be_bytes());
            let (sum, inverse) = checksums(&broken[block * BLOCK..(block + 1) * BLOCK], 4, BLOCK);
            broken[block * BLOCK..block * BLOCK + 2].copy_from_slice(&sum.to_be_bytes());
            broken[block * BLOCK + 2..block * BLOCK + 4].copy_from_slice(&inverse.to_be_bytes());
        }
        let report = read(&broken).unwrap();
        assert!(
            report.problems.iter().any(|p| p.contains("block map")),
            "{:?}",
            report.problems
        );
    }

    #[test]
    fn what_is_not_a_gamecube_card_is_not_read() {
        assert!(read(&[]).is_none());
        assert!(read(&vec![0u8; FILESYSTEM_BYTES]).is_none());
        let mut odd = fixture(16, &[]);
        odd[0x22..0x24].copy_from_slice(&3u16.to_be_bytes());
        assert!(read(&odd[..FILESYSTEM_BYTES]).is_none());
    }

    #[test]
    fn a_gci_file_reads_only_when_its_size_matches_its_blocks() {
        let mut gci = vec![0u8; ENTRY + 3 * BLOCK];
        gci[..4].copy_from_slice(b"GEDE");
        gci[4..6].copy_from_slice(b"01");
        gci[6] = 0xFF;
        gci[8..24].copy_from_slice(b"Eternal Darkness");
        gci[0x38..0x3A].copy_from_slice(&3u16.to_be_bytes());
        let save = read_gci(&gci).expect("reads");
        assert_eq!((save.game_code.as_str(), save.blocks), ("GEDE", 3));
        assert_eq!(save.name, "Eternal Darkness");
        assert!(read_gci(&gci[..gci.len() - 1]).is_none());
        assert!(read_gci(&[]).is_none());
        gci[6] = 0;
        assert!(read_gci(&gci).is_none());
    }
}

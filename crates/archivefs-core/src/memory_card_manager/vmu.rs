//! Dreamcast VMU images (128 KiB): the saves on one, their icons and the
//! free space. Read-only: nothing here writes a card.
//!
//! A card is 256 blocks of 512 bytes. The last block (the root) is marked by
//! sixteen `0x55` bytes and says where the block table (FAT) and the
//! directory are. The directory is read downwards from its first block.

use super::{
    CardError, CardFormat, CardHealth, CardReport, CardSave, decode_title, read_card_bytes,
};
use std::collections::HashSet;
use std::path::Path;

/// A VMU image is exactly this long.
pub const VMU_BYTES: usize = 256 * BLOCK;
pub(super) const BLOCK: usize = 512;
/// Where the root block starts, and what it starts with.
pub const VMU_ROOT_OFFSET: usize = 255 * BLOCK;
pub const VMU_ROOT_MARK: [u8; 16] = [0x55; 16];

pub(super) const ENTRY: usize = 32;
pub(super) const ENTRIES_PER_BLOCK: usize = BLOCK / ENTRY;
pub(super) const FILE_DATA: u8 = 0x33;
pub(super) const FILE_GAME: u8 = 0xCC;
pub(super) const FAT_FREE: u16 = 0xFFFC;
pub(super) const FAT_END: u16 = 0xFFFA;
/// Icons are 32 by 32.
pub const ICON_SIDE: usize = 32;

pub(super) fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    bytes
        .get(offset..offset + 2)
        .map_or(0, |pair| u16::from_le_bytes([pair[0], pair[1]]))
}

pub(super) fn block(card: &[u8], number: usize) -> &[u8] {
    &card[number * BLOCK..(number + 1) * BLOCK]
}

/// Whether these bytes are a formatted VMU image.
pub fn detect(bytes: &[u8]) -> bool {
    bytes.len() == VMU_BYTES && bytes[VMU_ROOT_OFFSET..].starts_with(&VMU_ROOT_MARK)
}

pub(super) struct Entry {
    /// The directory record as the card holds it.
    pub(super) record: [u8; ENTRY],
    pub(super) name: String,
    pub(super) game: bool,
    pub(super) protected: bool,
    pub(super) blocks: usize,
    /// Block inside the file where the save's header is.
    pub(super) header_block: usize,
    pub(super) modified: Option<String>,
    pub(super) data: Vec<u8>,
    pub(super) chain: Vec<usize>,
    pub(super) intact: bool,
}

pub(super) struct Card {
    pub(super) entries: Vec<Entry>,
    pub(super) user_blocks: usize,
    pub(super) free_blocks: usize,
}

/// `None` when the root block describes an impossible layout.
pub(super) fn parse(card: &[u8]) -> Option<Card> {
    if !detect(card) {
        return None;
    }
    let root = block(card, 255);
    let fat_block = usize::from(u16_at(root, 0x46));
    let directory = usize::from(u16_at(root, 0x4A));
    let directory_blocks = usize::from(u16_at(root, 0x4C));
    if fat_block > 255 || directory > 255 || directory_blocks > directory + 1 {
        return None;
    }
    let user_blocks = match usize::from(u16_at(root, 0x50)) {
        count @ 1..=256 => count,
        _ => 200,
    };
    let fat = block(card, fat_block);
    let next = |number: usize| u16_at(fat, number * 2);
    let mut entries = Vec::new();
    for back in 0..directory_blocks {
        let listing = block(card, directory - back);
        for slot in 0..ENTRIES_PER_BLOCK {
            let record = &listing[slot * ENTRY..(slot + 1) * ENTRY];
            if record[0] != FILE_DATA && record[0] != FILE_GAME {
                continue;
            }
            let blocks = usize::from(u16_at(record, 0x18));
            let mut chain = Vec::new();
            let mut seen = HashSet::new();
            let mut at = u16_at(record, 2);
            while usize::from(at) < 256 && chain.len() < blocks && seen.insert(at) {
                chain.push(usize::from(at));
                at = next(usize::from(at));
            }
            let intact = blocks > 0 && chain.len() == blocks && at == FAT_END;
            entries.push(Entry {
                record: record.try_into().ok()?,
                name: file_name(&record[4..16]),
                game: record[0] == FILE_GAME,
                protected: record[1] == 0xFF,
                blocks,
                header_block: usize::from(u16_at(record, 0x1A)),
                modified: timestamp(&record[0x10..0x18]),
                data: chain
                    .iter()
                    .flat_map(|n| block(card, *n))
                    .copied()
                    .collect(),
                chain,
                intact,
            });
        }
    }
    let free_blocks = (0..user_blocks).filter(|n| next(*n) == FAT_FREE).count();
    Some(Card {
        entries,
        user_blocks,
        free_blocks,
    })
}

pub(super) fn file_name(field: &[u8]) -> String {
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(field);
    text.trim_end_matches(['\0', ' '])
        .chars()
        .filter(|character| !character.is_control())
        .collect()
}

/// Eight binary-coded-decimal bytes: century, year, month, day, hour,
/// minute, second, weekday.
fn timestamp(field: &[u8]) -> Option<String> {
    let mut parts = [0u32; 7];
    for (part, byte) in parts.iter_mut().zip(field) {
        let (high, low) = (byte >> 4, byte & 0x0F);
        if high > 9 || low > 9 {
            return None;
        }
        *part = u32::from(high * 10 + low);
    }
    let [century, year, month, day, hour, minute, _] = parts;
    ((1..=12).contains(&month) && (1..=31).contains(&day) && hour < 24 && minute < 60)
        .then(|| format!("{century:02}{year:02}-{month:02}-{day:02} {hour:02}:{minute:02}"))
}

/// The save header: it starts `header_block` blocks into the file.
fn header(entry: &Entry) -> Option<&[u8]> {
    let header = entry.data.get(entry.header_block * BLOCK..)?;
    (header.len() >= 0x80).then_some(header)
}

/// The long description a save shows in the console's file screen, or the
/// short one when the long one is empty.
fn description(entry: &Entry) -> Option<String> {
    let header = header(entry)?;
    // The card's own icon file has only the short text.
    let long = (entry.name != ICON_FILE)
        .then(|| decode_title(&header[16..48]))
        .flatten();
    long.or_else(|| decode_title(&header[..16]))
}

/// The file that carries the card's own menu icon.
const ICON_FILE: &str = "ICONDATA_VMS";

/// A save's picture: one to three frames of 32x32 RGBA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmuIcon {
    pub save_name: String,
    pub frames: Vec<Vec<u8>>,
    /// The header's animation speed (time per frame, in thirtieths of a
    /// second); 0 for a still picture.
    pub speed: u16,
}

fn colour_icon(header: &[u8]) -> Option<(Vec<Vec<u8>>, u16)> {
    let count = usize::from(u16_at(header, 0x40));
    if !(1..=3).contains(&count) || header.len() < 0x80 + BLOCK * count {
        return None;
    }
    // Sixteen ARGB4444 colours.
    let palette: Vec<[u8; 4]> = (0..16)
        .map(|index| {
            let colour = u16_at(header, 0x60 + index * 2);
            let channel = |shift: u16| ((colour >> shift) & 15) as u8 * 17;
            [channel(8), channel(4), channel(0), channel(12)]
        })
        .collect();
    let frames = header[0x80..0x80 + BLOCK * count]
        .chunks_exact(BLOCK)
        .map(|frame| {
            frame
                .iter()
                .flat_map(|byte| [byte >> 4, byte & 15])
                .flat_map(|index| palette[usize::from(index)])
                .collect()
        })
        .collect();
    Some((frames, u16_at(header, 0x42)))
}

/// The card's own icon: 32x32, one bit per dot, set bits dark.
fn card_icon(header: &[u8]) -> Option<(Vec<Vec<u8>>, u16)> {
    let offset = usize::try_from(u32::from_le_bytes(header.get(0x10..0x14)?.try_into().ok()?))
        .ok()
        .filter(|offset| *offset > 0)?;
    let dots = header.get(offset..offset.checked_add(ICON_SIDE * ICON_SIDE / 8)?)?;
    let frame = dots
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| (byte >> (7 - bit)) & 1 == 1))
        .flat_map(|dark| {
            if dark {
                [24, 36, 60, 255]
            } else {
                [168, 190, 168, 255]
            }
        })
        .collect();
    Some((vec![frame], 0))
}

/// The pictures of the saves on a card. A save without a readable picture is
/// simply absent.
pub fn icons(card: &[u8]) -> Vec<VmuIcon> {
    let Some(card) = parse(card) else {
        return Vec::new();
    };
    card.entries
        .iter()
        .filter(|entry| entry.intact)
        .filter_map(|entry| {
            let header = header(entry)?;
            let (frames, speed) = if entry.name == ICON_FILE {
                card_icon(header)?
            } else {
                colour_icon(header)?
            };
            Some(VmuIcon {
                save_name: entry.name.clone(),
                frames,
                speed,
            })
        })
        .collect()
}

/// The pictures on the card file at `path`. Read-only; links are refused.
pub fn read_icons(path: &Path) -> Result<Vec<VmuIcon>, CardError> {
    Ok(icons(&read_card_bytes(path)?))
}

/// The bytes of one save's blocks, in order; `None` for a save whose block
/// chain is damaged.
pub(super) fn save_contents(card: &[u8]) -> Vec<(String, Vec<u8>)> {
    parse(card)
        .into_iter()
        .flat_map(|card| card.entries)
        .filter(|entry| entry.intact)
        .map(|entry| (entry.name, entry.data))
        .collect()
}

pub(super) fn report(path: &Path, bytes: &[u8], sha256: String) -> CardReport {
    let mut notes = Vec::new();
    let mut health = CardHealth::Healthy;
    let mut saves = Vec::new();
    let mut free_space = None;
    match parse(bytes) {
        None => {
            health = CardHealth::Unreadable;
            notes.push("The card's own table of contents is damaged.".to_string());
        }
        Some(card) => {
            let mut used = HashSet::new();
            let mut names = HashSet::new();
            for entry in &card.entries {
                let mut save_notes = Vec::new();
                let shared = !entry.chain.iter().all(|n| used.insert(*n));
                if !entry.intact || shared {
                    health = CardHealth::Warnings;
                    save_notes.push("This save is damaged: its blocks do not add up.".to_string());
                }
                if !names.insert(entry.name.clone()) {
                    health = CardHealth::Warnings;
                    save_notes.push("Two saves on this card have this name.".to_string());
                }
                if entry.game {
                    save_notes.push("A VMU mini-game.".to_string());
                }
                if entry.protected {
                    save_notes.push("The game marked it as not to be copied.".to_string());
                }
                saves.push(CardSave {
                    name: entry.name.clone(),
                    product_code: None,
                    region: None,
                    title: description(entry),
                    size_bytes: (entry.blocks * BLOCK) as u64,
                    blocks: u32::try_from(entry.blocks).ok(),
                    file_count: None,
                    modified: entry.modified.clone(),
                    notes: save_notes,
                    repairable: false,
                });
            }
            free_space = Some(format!(
                "{} of {} blocks free",
                card.free_blocks, card.user_blocks
            ));
        }
    }
    CardReport {
        path: path.to_path_buf(),
        format: CardFormat::DreamcastVmu,
        size_bytes: bytes.len() as u64,
        sha256: Some(sha256),
        health,
        saves,
        free_space,
        readers_agree: None,
        export_format: (health == CardHealth::Healthy).then_some("vms"),
        import_formats: if health == CardHealth::Healthy {
            vec!["vms"]
        } else {
            Vec::new()
        },
        notes,
        unsupported: vec![
            "Mini-games are not imported; a save is exported as .vms with a .vmi beside it."
                .to_string(),
        ],
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A card with one three-frame save of two blocks, built here so no
    /// game data is shipped.
    pub(crate) fn test_card() -> Vec<u8> {
        let mut card = vec![0u8; VMU_BYTES];
        let put = |card: &mut Vec<u8>, at: usize, value: u16| {
            card[at..at + 2].copy_from_slice(&value.to_le_bytes());
        };
        card[VMU_ROOT_OFFSET..VMU_ROOT_OFFSET + 16].copy_from_slice(&VMU_ROOT_MARK);
        for (offset, value) in [(0x46, 254), (0x48, 1), (0x4A, 253), (0x4C, 13), (0x50, 200)] {
            put(&mut card, VMU_ROOT_OFFSET + offset, value);
        }
        let fat = 254 * BLOCK;
        for number in 0..256 {
            put(&mut card, fat + number * 2, FAT_FREE);
        }
        // Four blocks: header and three frames. 199 -> 198 -> 197 -> 196.
        for (number, next) in [(199, 198), (198, 197), (197, 196), (196, FAT_END)] {
            put(&mut card, fat + number * 2, next);
        }
        let entry = 253 * BLOCK;
        card[entry] = FILE_DATA;
        put(&mut card, entry + 2, 199);
        card[entry + 4..entry + 16].copy_from_slice(b"EMUWIZ__DEMO");
        card[entry + 0x10..entry + 0x17]
            .copy_from_slice(&[0x20, 0x26, 0x12, 0x13, 0x09, 0x30, 0x00]);
        put(&mut card, entry + 0x18, 4);
        let mut file = vec![0u8; 4 * BLOCK];
        file[..11].copy_from_slice(b"EMUWIZ DEMO");
        file[16..32].copy_from_slice(b"Animated test sv");
        file[0x40] = 3;
        file[0x42] = 8;
        // Colour 1 is opaque red.
        file[0x62..0x64].copy_from_slice(&0xFF00u16.to_le_bytes());
        file[0x80] = 0x10;
        for (index, number) in [199, 198, 197, 196].into_iter().enumerate() {
            card[number * BLOCK..(number + 1) * BLOCK]
                .copy_from_slice(&file[index * BLOCK..(index + 1) * BLOCK]);
        }
        card
    }

    #[test]
    fn lists_saves_free_space_and_icons() {
        let card = test_card();
        let report = report(Path::new("vmu_save_A1.bin"), &card, String::new());
        assert_eq!(report.health, CardHealth::Healthy);
        assert_eq!(report.free_space.as_deref(), Some("196 of 200 blocks free"));
        let save = &report.saves[0];
        assert_eq!(save.name, "EMUWIZ__DEMO");
        assert_eq!(save.title.as_deref(), Some("Animated test sv"));
        assert_eq!(save.blocks, Some(4));
        assert_eq!(save.modified.as_deref(), Some("2026-12-13 09:30"));
        let icons = icons(&card);
        assert_eq!(icons[0].frames.len(), 3);
        assert_eq!(icons[0].speed, 8);
        assert_eq!(&icons[0].frames[0][..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn a_broken_chain_is_a_warning_and_has_no_icon() {
        let mut card = test_card();
        card[254 * BLOCK + 198 * 2..254 * BLOCK + 198 * 2 + 2]
            .copy_from_slice(&199u16.to_le_bytes());
        let report = report(Path::new("card.bin"), &card, String::new());
        assert_eq!(report.health, CardHealth::Warnings);
        assert!(icons(&card).is_empty());
    }

    #[test]
    fn an_impossible_layout_is_unreadable_not_a_panic() {
        let mut card = test_card();
        card[VMU_ROOT_OFFSET + 0x4A] = 2;
        let report = report(Path::new("card.bin"), &card, String::new());
        assert_eq!(report.health, CardHealth::Unreadable);
    }
}

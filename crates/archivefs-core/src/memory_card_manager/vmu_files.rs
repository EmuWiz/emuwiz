//! One Dreamcast save as a file of its own: `.vms` (the save's blocks) with a
//! `.vmi` beside it (name, date, size, kind), and the way back into a COPY of
//! a card. A card is never written in place: the import builds a new image,
//! checks it, and only the caller writes it as a new file.

use super::vmu::{
    BLOCK, ENTRIES_PER_BLOCK, ENTRY, FAT_END, FAT_FREE, FILE_DATA, VMU_BYTES, block, detect, parse,
    u16_at,
};
use super::{CardError, ImportOutcome};

/// A `.vmi` is exactly this long.
pub const VMI_BYTES: usize = 108;
/// Most blocks a save can have on a card with 200 user blocks.
const MOST_BLOCKS: usize = 200;

/// The `.vms` and `.vmi` bytes of one save.
pub struct VmuSaveFiles {
    pub vms: Vec<u8>,
    pub vmi: Vec<u8>,
}

fn bcd(byte: u8) -> Option<u8> {
    let (high, low) = (byte >> 4, byte & 15);
    (high < 10 && low < 10).then_some(high * 10 + low)
}

fn to_bcd(value: u16) -> u8 {
    (((value / 10) % 10) << 4) as u8 | (value % 10) as u8
}

/// The directory name as the card stores it, for the `.vmi`'s 12-byte field.
fn name_field(record: &[u8; ENTRY]) -> [u8; 12] {
    record[4..16].try_into().expect("twelve bytes")
}

/// Exports the save called `name`. `None` when the card holds no such intact save.
pub fn export(card: &[u8], name: &str) -> Option<VmuSaveFiles> {
    let parsed = parse(card)?;
    let entry = parsed
        .entries
        .iter()
        .find(|entry| entry.name == name && entry.intact)?;
    let mut vmi = vec![0u8; VMI_BYTES];
    let field = name_field(&entry.record);
    // The resource name is the save's own name, eight characters.
    let resource: Vec<u8> = field.iter().copied().filter(|b| *b != 0).take(8).collect();
    let mut padded = [0u8; 8];
    padded[..resource.len()].copy_from_slice(&resource);
    for (n, mark) in b"SEGA".iter().enumerate() {
        vmi[n] = padded[n] & mark;
    }
    vmi[0x50..0x58].copy_from_slice(&padded);
    vmi[0x58..0x64].copy_from_slice(&field);
    // Creation time: year u16, month, day, hour, minute, second, weekday.
    let stamp = &entry.record[0x10..0x18];
    if let (Some(century), Some(year)) = (bcd(stamp[0]), bcd(stamp[1])) {
        let year = u16::from(century) * 100 + u16::from(year);
        vmi[0x44..0x46].copy_from_slice(&year.to_le_bytes());
        for n in 0..5 {
            vmi[0x46 + n] = bcd(stamp[2 + n]).unwrap_or(0);
        }
        // The file counts the week from Sunday, the directory from Monday.
        vmi[0x4B] = (bcd(stamp[7]).unwrap_or(0) + 1) % 7;
    }
    // Version 0, file number 1.
    vmi[0x4E..0x50].copy_from_slice(&1u16.to_le_bytes());
    // Bit 0 copy-protected, bit 1 game file.
    let mode = u16::from(entry.protected) | (u16::from(entry.game) << 1);
    vmi[0x64..0x66].copy_from_slice(&mode.to_le_bytes());
    vmi[0x68..0x6C].copy_from_slice(&(entry.data.len() as u32).to_le_bytes());
    Some(VmuSaveFiles {
        vms: entry.data.clone(),
        vmi,
    })
}

/// What a `.vmi` says about the save, when there is one.
struct Info {
    name: [u8; 12],
    stamp: [u8; 8],
    protected: bool,
}

fn read_vmi(vmi: &[u8], vms_len: usize) -> Result<Info, CardError> {
    if vmi.len() != VMI_BYTES {
        return Err(CardError::Refused(format!(
            "the .vmi file is {} bytes; it should be {VMI_BYTES}",
            vmi.len()
        )));
    }
    let size = u32::from_le_bytes(vmi[0x68..0x6C].try_into().expect("four bytes")) as usize;
    if size != vms_len {
        return Err(CardError::Refused(
            "the .vmi file does not describe this .vms file (different size)".into(),
        ));
    }
    let mode = u16_at(vmi, 0x64);
    if mode & 2 != 0 {
        return Err(CardError::Unsupported(
            "mini-game files are not imported; only saves".into(),
        ));
    }
    let mut stamp = [0u8; 8];
    let year = u16_at(vmi, 0x44);
    stamp[0] = to_bcd(year / 100);
    stamp[1] = to_bcd(year % 100);
    for n in 0..5 {
        stamp[2 + n] = to_bcd(u16::from(vmi[0x46 + n]));
    }
    stamp[7] = to_bcd((u16::from(vmi[0x4B]) + 6) % 7);
    Ok(Info {
        name: vmi[0x58..0x64].try_into().expect("twelve bytes"),
        stamp,
        protected: mode & 1 != 0,
    })
}

/// The 12-byte name for a save without a `.vmi`: the file's own name.
fn name_from(stem: &str) -> Result<[u8; 12], CardError> {
    if stem.is_empty() || stem.len() > 12 || !stem.is_ascii() {
        return Err(CardError::Refused(
            "a save without a .vmi file needs a name of at most 12 plain characters; \
             give the .vms file such a name, or add its .vmi"
                .into(),
        ));
    }
    let mut field = [0u8; 12];
    field[..stem.len()].copy_from_slice(stem.as_bytes());
    Ok(field)
}

/// A copy of `card` with the save added. `file_stem` is the `.vms` file's name
/// without its extension, used only when no `.vmi` is given.
pub(super) fn import_into_copy(
    card: &[u8],
    vms: &[u8],
    vmi: Option<&[u8]>,
    file_stem: &str,
) -> Result<ImportOutcome, CardError> {
    if !detect(card) || card.len() != VMU_BYTES {
        return Err(CardError::NotACard("not a VMU image".into()));
    }
    if vms.is_empty() || !vms.len().is_multiple_of(BLOCK) || vms.len() / BLOCK > MOST_BLOCKS {
        return Err(CardError::Refused(format!(
            "a .vms save is a whole number of 512-byte blocks (up to {MOST_BLOCKS}); this file is {} bytes",
            vms.len()
        )));
    }
    let blocks = vms.len() / BLOCK;
    let (field, stamp, protected) = match vmi {
        Some(vmi) => {
            let info = read_vmi(vmi, vms.len())?;
            (info.name, info.stamp, info.protected)
        }
        None => (name_from(file_stem)?, [0u8; 8], false),
    };
    let name = super::vmu::file_name(&field);
    if name.is_empty() {
        return Err(CardError::Refused("the save has no name".into()));
    }
    let before = parse(card)
        .ok_or_else(|| CardError::Refused("the card's table of contents is damaged".into()))?;
    if before.entries.iter().any(|entry| entry.name == name) {
        return Err(CardError::Refused(format!(
            "the card already has a save called {name}; nothing is replaced"
        )));
    }
    let root = block(card, 255);
    let fat_block = usize::from(u16_at(root, 0x46));
    let directory = usize::from(u16_at(root, 0x4A));
    let directory_blocks = usize::from(u16_at(root, 0x4C));
    // Free blocks, highest first, as the console takes them.
    let free: Vec<usize> = (0..before.user_blocks)
        .rev()
        .filter(|n| u16_at(block(card, fat_block), n * 2) == FAT_FREE)
        .take(blocks)
        .collect();
    if free.len() < blocks {
        return Err(CardError::Refused(format!(
            "the card has {} free blocks and the save needs {blocks}",
            before.free_blocks
        )));
    }
    let slot = (0..directory_blocks)
        .flat_map(|back| (0..ENTRIES_PER_BLOCK).map(move |slot| (directory - back, slot)))
        .find(|(listing, slot)| {
            let record = &block(card, *listing)[slot * ENTRY..(slot + 1) * ENTRY];
            record[0] == 0
        })
        .ok_or_else(|| CardError::Refused("the card's directory is full".into()))?;

    let mut image = card.to_vec();
    for (index, number) in free.iter().enumerate() {
        image[number * BLOCK..(number + 1) * BLOCK]
            .copy_from_slice(&vms[index * BLOCK..(index + 1) * BLOCK]);
        let next = free.get(index + 1).map_or(FAT_END, |next| *next as u16);
        let at = fat_block * BLOCK + number * 2;
        image[at..at + 2].copy_from_slice(&next.to_le_bytes());
    }
    let at = slot.0 * BLOCK + slot.1 * ENTRY;
    let mut record = [0u8; ENTRY];
    record[0] = FILE_DATA;
    record[1] = if protected { 0xFF } else { 0 };
    record[2..4].copy_from_slice(&(free[0] as u16).to_le_bytes());
    record[4..16].copy_from_slice(&field);
    record[0x10..0x18].copy_from_slice(&stamp);
    record[0x18..0x1A].copy_from_slice(&(blocks as u16).to_le_bytes());
    image[at..at + ENTRY].copy_from_slice(&record);

    // Everything that was there is still there, byte for byte, and the new
    // save reads back as the file it came from.
    let after = parse(&image)
        .ok_or_else(|| CardError::VerificationFailed("the new card does not read".into()))?;
    for old in &before.entries {
        let same = after
            .entries
            .iter()
            .find(|new| new.name == old.name)
            .is_some_and(|new| new.data == old.data && new.record == old.record && new.intact);
        if !same {
            return Err(CardError::VerificationFailed(format!(
                "{} did not come through unchanged",
                old.name
            )));
        }
    }
    let added = after
        .entries
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| CardError::VerificationFailed("the new save is not on the card".into()))?;
    if !added.intact || added.data != vms || after.free_blocks + blocks != before.free_blocks {
        return Err(CardError::VerificationFailed(
            "the new save does not read back as the file it came from".into(),
        ));
    }
    if after.entries.len() != before.entries.len() + 1 {
        return Err(CardError::VerificationFailed(
            "the number of saves on the new card is wrong".into(),
        ));
    }
    Ok(ImportOutcome {
        image,
        format: super::CardFormat::DreamcastVmu,
        save_name: name,
        checks: vec![
            "every save that was on the card is still there byte for byte".into(),
            "the imported save reads back identical to the file it came from".into(),
            format!("{blocks} free blocks were used and nothing else on the card changed"),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_card_manager::vmu::tests::test_card;

    /// The .vmi laid out by hand from Marcus Comstedt's description of the
    /// format (mc.pp.se/dc/vms/vmi.html), not from this module's own code.
    #[test]
    fn the_vmi_matches_the_published_layout_field_by_field() {
        let files = export(&test_card(), "EMUWIZ__DEMO").unwrap();
        let vmi = &files.vmi;
        // Checksum: the first four bytes of the resource name AND "SEGA".
        assert_eq!(
            &vmi[0..4],
            &[b'E' & b'S', b'M' & b'E', b'U' & b'G', b'W' & b'A']
        );
        assert_eq!(&vmi[0x50..0x58], b"EMUWIZ__");
        assert_eq!(&vmi[0x58..0x64], b"EMUWIZ__DEMO");
        // 2026-12-13 09:30:00; the card says Monday (0), the file counts from Sunday (1).
        assert_eq!(u16::from_le_bytes([vmi[0x44], vmi[0x45]]), 2026);
        assert_eq!(&vmi[0x46..0x4C], &[12, 13, 9, 30, 0, 1]);
        // Version 0, file number 1.
        assert_eq!(&vmi[0x4C..0x50], &[0, 0, 1, 0]);
        // Data, copy ok.
        assert_eq!(&vmi[0x64..0x68], &[0, 0, 0, 0]);
        assert_eq!(
            u32::from_le_bytes(vmi[0x68..0x6C].try_into().unwrap()),
            2048
        );
        assert_eq!(vmi.len(), 108);
    }

    #[test]
    fn a_save_leaves_one_card_as_vms_and_vmi_and_joins_another() {
        let card = test_card();
        let files = export(&card, "EMUWIZ__DEMO").unwrap();
        assert_eq!(files.vms.len(), 4 * BLOCK);
        assert_eq!(files.vmi.len(), VMI_BYTES);
        assert_eq!(&files.vmi[0x58..0x64], b"EMUWIZ__DEMO");
        assert_eq!(u16_at(&files.vmi, 0x44), 2026);
        // An empty formatted card.
        let mut empty = card.clone();
        let entry = 253 * BLOCK;
        empty[entry..entry + ENTRY].fill(0);
        for n in [199usize, 198, 197, 196] {
            let at = 254 * BLOCK + n * 2;
            empty[at..at + 2].copy_from_slice(&FAT_FREE.to_le_bytes());
        }
        let done = import_into_copy(&empty, &files.vms, Some(&files.vmi), "x").unwrap();
        assert_eq!(done.save_name, "EMUWIZ__DEMO");
        let again = export(&done.image, "EMUWIZ__DEMO").unwrap();
        assert_eq!(again.vms, files.vms);
        assert_eq!(again.vmi, files.vmi);
        // The card it was copied from is untouched by design: only a new image is returned.
        assert_ne!(done.image, empty);
    }

    #[test]
    fn a_save_already_on_the_card_or_too_big_for_it_is_refused() {
        let card = test_card();
        let files = export(&card, "EMUWIZ__DEMO").unwrap();
        let twice = import_into_copy(&card, &files.vms, Some(&files.vmi), "x");
        assert!(twice.unwrap_err().to_string().contains("already has"));
        let big = vec![0u8; 201 * BLOCK];
        assert!(import_into_copy(&card, &big, None, "BIG").is_err());
        let ragged = vec![0u8; BLOCK + 3];
        assert!(import_into_copy(&card, &ragged, None, "RAG").is_err());
    }

    #[test]
    fn a_vmi_that_does_not_belong_to_the_vms_is_refused() {
        let card = test_card();
        let files = export(&card, "EMUWIZ__DEMO").unwrap();
        let short = &files.vms[..BLOCK];
        let result = import_into_copy(&card, short, Some(&files.vmi), "x");
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("does not describe")
        );
    }

    #[test]
    fn exporting_and_importing_through_files_writes_only_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("vmu_save_A1.bin");
        std::fs::write(&card, test_card()).unwrap();
        let before = std::fs::read(&card).unwrap();
        let out = dir.path().join("demo.vms");
        let done = crate::memory_card_manager::export_save(&card, "EMUWIZ__DEMO", &out).unwrap();
        assert_eq!(done.format, "vms");
        assert!(dir.path().join("demo.vmi").exists());
        // Into a copy of an empty card.
        let mut empty = test_card();
        empty[253 * BLOCK..253 * BLOCK + ENTRY].fill(0);
        for n in [199usize, 198, 197, 196] {
            let at = 254 * BLOCK + n * 2;
            empty[at..at + 2].copy_from_slice(&FAT_FREE.to_le_bytes());
        }
        let target = dir.path().join("empty.bin");
        std::fs::write(&target, &empty).unwrap();
        let copy = dir.path().join("with-demo.bin");
        let imported =
            crate::memory_card_manager::import_save_into_copy(&target, &out, &copy).unwrap();
        assert_eq!(imported.save_name, "EMUWIZ__DEMO");
        assert_eq!(std::fs::read(&target).unwrap(), empty);
        assert_eq!(std::fs::read(&card).unwrap(), before);
        let report = crate::memory_card_manager::read_card(&copy).unwrap();
        assert_eq!(report.saves.len(), 1);
        // Exporting again over the same names is refused, nothing overwritten.
        assert!(crate::memory_card_manager::export_save(&card, "EMUWIZ__DEMO", &out).is_err());
    }
}

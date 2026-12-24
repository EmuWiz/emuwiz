//! Every fixture is built here from the documented layout; no game data.

use super::*;
use crate::save_continuity::discover::DiscoveryRoots;
use crate::save_snapshots::SaveRestoreRefusal;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::fs;
use std::path::PathBuf;

fn number(value: u64) -> Value {
    Value::Number(value)
}

pub(super) fn red() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0x2598, &[0x80, 0x92, 0x87, 0x50]);
    put(&mut save, 0x25F6, &[0x81, 0x50]);
    save[0x25CA] = 0xFF; // empty bag
    put(&mut save, 0x25F3, &[0x00, 0x30, 0x00]);
    put(&mut save, 0x2F2C, &[1, 0x99, 0xFF]);
    let mon = 0x2F34;
    save[mon] = 0x99;
    put(&mut save, mon + 1, &[0, 15]);
    save[mon + 0x21] = 5;
    put(&mut save, mon + 0x22, &[0, 20]);
    put(&mut save, 0x307E, &[0x82, 0x50]);
    save[0x30C1] = 0xFF; // empty box
    pokemon_gen1::Gen1.repair(&[], &mut save);
    save
}

fn gen3(key_at: Option<usize>, key: u32, money_at: usize, sizes: (usize, usize)) -> Vec<u8> {
    let mut save = vec![0u8; 0x2_0000];
    for slot in 0..2usize {
        for index in 0..14usize {
            let at = (slot * 14 + index) * 0x1000;
            let id = (index + slot) % 14;
            put(&mut save, at + 0xFF4, &(id as u16).to_le_bytes());
            put(&mut save, at + 0xFF8, &0x0801_2025u32.to_le_bytes());
            put(&mut save, at + 0xFFC, &(slot as u32 + 4).to_le_bytes());
            if id == 0 {
                put(&mut save, at, &[0xBB, 0xBC, 0xFF]);
                if let Some(key_at) = key_at {
                    put(&mut save, at + key_at, &key.to_le_bytes());
                    save[at + 0xA00] = 1;
                }
                if key_at == Some(0xF20) {
                    put(&mut save, at + 0xAC, &1u32.to_le_bytes());
                }
            }
            if id == 1 {
                put(&mut save, at + money_at, &(3000 ^ key).to_le_bytes());
                put(
                    &mut save,
                    at + money_at + 4,
                    &(50 ^ key as u16).to_le_bytes(),
                );
            }
            let used = match id {
                0 => sizes.0,
                4 => sizes.1,
                13 => 0x7D0,
                _ => 0xF80,
            };
            let sum = save[at..at + used]
                .chunks_exact(4)
                .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
            let sum = (sum >> 16).wrapping_add(sum) as u16;
            put(&mut save, at + 0xFF6, &sum.to_le_bytes());
        }
    }
    save
}

fn emerald() -> Vec<u8> {
    gen3(Some(0xAC), 0xDEAD_BEEF, 0x490, (0xF2C, 0xF08))
}

fn ruby() -> Vec<u8> {
    gen3(None, 0, 0x490, (0x890, 0xC40))
}

fn firered() -> Vec<u8> {
    gen3(Some(0xF20), 0x1234_5678, 0x290, (0xF24, 0xEE8))
}

fn zelda(mirrored: bool) -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    put(&mut save, 0x3E5, &[0xAA, 0x55]);
    save[0x36C] = 0x18;
    save[0x36D] = 0x18;
    let original = save.clone();
    zelda_lttp::Lttp.repair(&original, &mut save);
    if mirrored {
        save.copy_within(0..0x500, 0xF00);
    }
    save
}

fn sonic() -> Vec<u8> {
    let mut save = vec![0xFF; 980];
    for start in [0x140usize, 0x196] {
        for at in start..start + 0x54 {
            save[at * 2 + 1] = 0;
        }
        for slot in 1..8 {
            save[(start + slot * 10) * 2 + 1] = 0x80;
        }
        save[(start + 8) * 2 + 1] = 3;
        save[(start + 0x50) * 2 + 1] = 0x42;
        save[(start + 0x51) * 2 + 1] = 0x44;
    }
    sonic3k::Sonic3K.repair(&[], &mut save);
    save
}

fn ff7() -> Vec<u8> {
    let mut card = vec![0u8; 0x2_0000];
    put(&mut card, 0, b"MC");
    for block in 1..16usize {
        card[block * 0x80] = 0xA0;
        put(&mut card, block * 0x80 + 8, &[0xFF, 0xFF]);
    }
    for (block, name) in [
        (1usize, &b"BASCUS-94163FF7-S01"[..]),
        (2, b"BASLUS-00067DRAX00"),
    ] {
        card[block * 0x80] = 0x51;
        put(&mut card, block * 0x80 + 4, &0x2000u32.to_le_bytes());
        put(&mut card, block * 0x80 + 0x0A, name);
        put(&mut card, block * 0x2000, b"SC");
        card[block * 0x2000 + 0x1FFF] = 0x5A;
    }
    for frame in 0..16 {
        let at = frame * 0x80;
        card[at + 0x7F] = card[at..at + 0x7F].iter().fold(0, |x, b| x ^ b);
    }
    let save = 0x2000;
    card[save + 0x204] = 7;
    put(&mut card, save + 0x220, &500u32.to_le_bytes());
    put(&mut card, save + 0xD7C, &500u32.to_le_bytes());
    put(&mut card, save + 0x255, &[8, 20, 18, 19, 17, 6, 14]);
    put(&mut card, save + 0x6FC, &[0xFF; 640]);
    put(&mut card, save + 0x6FC, &((5u16 << 9) | 3).to_le_bytes());
    // The Vincent record holding Sephiroth.
    let guest = save + 0x254 + 7 * 0x84;
    put(&mut card, guest, &[10, 50, 85, 72, 68, 70, 65, 46]);
    put(&mut card, guest + 0x38, &100u16.to_le_bytes());
    put(&mut card, save + 0x254 + 0x2C, &100u16.to_le_bytes());
    put(&mut card, save + 0x254 + 0x38, &200u16.to_le_bytes());
    let original = card.clone();
    ff7_card::Ff7Card.repair(&original, &mut card);
    card
}

/// A definition's checksums put right and its second copies made.
fn settle(def: &definition::Definition, mut save: Vec<u8>) -> Vec<u8> {
    let original = save.clone();
    def.repair(&original, &mut save);
    save
}

fn n64(start: usize, game: &[u8], swapped: bool) -> Vec<u8> {
    let mut save = vec![0xFF; 0x4_8800];
    let mut game = game.to_vec();
    if swapped {
        game.chunks_exact_mut(4).for_each(<[u8]>::reverse);
    }
    put(&mut save, start, &game);
    save
}

fn mario64() -> Vec<u8> {
    let mut eeprom = vec![0u8; 0x200];
    for file in 0..8 {
        put(&mut eeprom, file * 0x38 + 0x34, &[0x44, 0x41, 0x00, 0x85]);
    }
    for copy in 0..2 {
        put(&mut eeprom, copy * 0x38 + 8, &[0, 0, 0, 1, 2]);
    }
    put(&mut eeprom, 0x1DC, b"HI");
    settle(&games_n64::SUPER_MARIO_64, n64(0, &eeprom, false))
}

fn kart64() -> Vec<u8> {
    let mut eeprom = vec![0u8; 0x200];
    for record in 0..16 {
        let at = record * 0x18;
        for index in 0..0x12 {
            eeprom[at + index] = [0xC0, 0x27, 0x09][index % 3];
        }
        eeprom[at + 0x13..at + 0x17].fill(0xFF);
        eeprom[at + 0x17] = 0x30;
    }
    put(&mut eeprom, 0x180, &[0, 0, 0, 0, 0, 0xFF, 0x19, 0x73]);
    put(&mut eeprom, 0x1F8, &[0, 0, 0, 0, 0, 0xFF, 0x19, 0x73]);
    n64(0, &eeprom, false)
}

/// The bytes a new game starts with, and the checksum the game wrote for it.
fn banjo() -> Vec<u8> {
    let mut eeprom = vec![0u8; 0x200];
    put(&mut eeprom, 1, &[2]);
    put(&mut eeprom, 0x74, &[0x34, 0x46, 0x03, 0xD2]);
    put(&mut eeprom, 0x168, &[0x11, 1, 1]);
    let save = n64(0, &eeprom, false);
    settle(&games_n64::BANJO_KAZOOIE, save)
}

fn ocarina(swapped: bool) -> Vec<u8> {
    let mut sram = vec![0u8; 0x8000];
    put(&mut sram, 3, b"\x98\x09\x10\x21ZELDA");
    for base in [0usize, 0x3CF0] {
        put(&mut sram, base + 0x3C, b"ZELDAZ");
        put(&mut sram, base + 0x44, b"\xAB\xAB\xDF\xDF\xDF\xDF\xDF\xDF");
        put(&mut sram, base + 0x4E, &[0, 0x30, 0, 0x30]);
        put(&mut sram, base + 0x94, &[0xFF; 24]);
    }
    settle(&games_n64::OCARINA_OF_TIME, n64(0x2_0800, &sram, swapped))
}

fn majora() -> Vec<u8> {
    let mut flash = vec![0u8; 0x2_0000];
    for base in [0usize, 0x2000] {
        put(&mut flash, base + 0x24, b"ZELDA3");
        put(&mut flash, base + 0x34, &[0, 0x30, 0, 0x30]);
        put(&mut flash, base + 0x70, &[0xFF; 48]);
    }
    settle(&games_n64::MAJORAS_MASK, n64(0x2_8800, &flash, true))
}

fn metroid() -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    put(&mut save, 0x1FE0, b"madadameyohn");
    put(&mut save, 0x30, &[99, 0, 99, 0]);
    settle(&games_snes::SUPER_METROID, save)
}

fn chrono() -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    put(&mut save, 0x1FF8, &[0x1B, 0xE4]);
    for who in 0..7usize {
        let at = 0x200 + who * 0x50;
        save[at] = who as u8;
        put(&mut save, at + 3, &[70, 0, 70, 0, 8, 0, 8, 0]);
        save[at + 0x12] = 1;
        save[at + 0x3F] = 70;
    }
    settle(&games_snes::CHRONO_TRIGGER, save)
}

fn minish() -> Vec<u8> {
    let mut view = vec![0u8; 0x2000];
    put(&mut view, 0, b"AGBZELDA:THE MINISH CAP:ZELDA 5");
    for base in [0usize, 0x1000] {
        put(&mut view, base + 0x34, b"3ZCM");
        put(&mut view, base + 0x12A, &[24, 24]);
    }
    view.chunks_exact_mut(8).for_each(<[u8]>::reverse);
    settle(&games_gba::MINISH_CAP, view)
}

fn advance_wars() -> Vec<u8> {
    let mut save = vec![0xFF; 0x1_0000];
    for (at, number) in [(0xE000usize, 4u8), (0xF000, 5)] {
        save[at..at + 0x1000].fill(0);
        put(&mut save, at, b"wars");
        save[at + 8] = number;
        put(&mut save, at + 0x50, &[0x18, 0x05]);
    }
    settle(&games_gba::ADVANCE_WARS, save)
}

fn golden_sun(at: usize, sectors: usize) -> Vec<u8> {
    let mut save = vec![0xFF; 0x1_0000];
    let len = sectors * 0x1000;
    save[at..at + len].fill(0);
    put(&mut save, at, b"CAMELOT");
    save[at + 0x50] = 1;
    let who = at + if sectors == 1 { 0x510 } else { 0x530 };
    save[who + 0xF] = 1;
    put(&mut save, who + 0x34, &[30, 0, 13, 0, 30, 0, 13, 0]);
    // The Lost Age fills all its sectors, so its first one alone sums differently.
    if sectors > 1 {
        save[at + 0x1800] = 7;
    }
    let sum = save[at + 0x10..at + len]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add((*byte).into()));
    put(&mut save, at + 8, &sum.to_le_bytes());
    save
}

/// Opens a save as the first release that lets it be edited, if it has to be
/// chosen.
fn open(bytes: Vec<u8>) -> Result<SaveDocument, OpenError> {
    let mut document = SaveDocument::open(bytes)?;
    if document.named_by_save() {
        return Ok(document);
    }
    for release in document.releases() {
        document
            .identify(release::chosen(&document, release.id))
            .unwrap();
        if document.standing().can_edit {
            break;
        }
    }
    Ok(document)
}

fn all() -> Vec<(&'static str, Vec<u8>, &'static str, u64)> {
    vec![
        ("pokemon-red-blue", red(), "money", 999_999),
        ("pokemon-ruby-sapphire", ruby(), "money", 999_999),
        ("pokemon-emerald", emerald(), "money", 123_456),
        ("pokemon-firered-leafgreen", firered(), "money", 123_456),
        ("zelda-lttp", zelda(true), "file.0.rupees", 777),
        ("sonic-3-knuckles", sonic(), "slot.0.lives", 42),
        ("ff7-ps1-card", ff7(), "block.1.gil", 1_000_000),
        ("n64-super-mario-64", mario64(), "file1.0.coins", 123),
        ("n64-banjo-kazooie", banjo(), "game1.tokens", 99),
        ("n64-ocarina-of-time", ocarina(true), "file1.rupees", 99),
        ("n64-ocarina-of-time", ocarina(false), "file1.hearts", 20),
        ("n64-majoras-mask", majora(), "file1.bank", 5000),
        ("snes-super-metroid", metroid(), "samus1.max-missiles", 230),
        ("snes-chrono-trigger", chrono(), "file1.gold", 9_999_999),
        ("gba-minish-cap", minish(), "file1.shells", 999),
        (
            "gba-golden-sun",
            golden_sun(0xD000, 1),
            "file1.gold",
            999_999,
        ),
        (
            "gba-golden-sun-lost-age",
            golden_sun(0xC000, 3),
            "file1.gold",
            999_999,
        ),
    ]
}

#[test]
fn each_format_is_recognised_edited_and_checksummed() {
    for (id, bytes, field, value) in all() {
        let mut document = open(bytes.clone()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(document.info().id, id);
        assert!(document.checksums().iter().all(Checksum::ok), "{id}");
        // Recomputing untouched checksums changes nothing.
        document.repair_checksums().unwrap();
        assert_eq!(document.working(), bytes, "{id}");
        document.set(field, &number(value)).unwrap();
        let edited = document.finished().unwrap().to_vec();
        let again = open(edited).unwrap();
        assert_eq!(again.info().id, id);
        let stored = again.fields().into_iter().find(|f| f.id == field).unwrap();
        assert_eq!(stored.value, number(value), "{id}");
        assert_eq!(document.original(), bytes);
        assert!(
            document
                .changes()
                .iter()
                .any(|c| c.after == value.to_string())
        );
        document.discard_changes();
        assert!(!document.is_changed() && document.changes().is_empty());
    }
}

#[test]
fn every_editable_field_round_trips_at_its_limits() {
    for (id, bytes, ..) in all() {
        let fields = open(bytes.clone()).unwrap().fields();
        assert!(!fields.is_empty());
        for field in fields {
            let values = match &field.kind {
                FieldKind::Number { min, max } => vec![number(*min), number(*max)],
                FieldKind::Choice(options) => options.iter().map(|o| number(o.0)).collect(),
                FieldKind::Toggle => vec![Value::Toggle(true), Value::Toggle(false)],
                FieldKind::Text { max_chars } => vec![Value::Text("Z".repeat(*max_chars))],
                FieldKind::ReadOnly => continue,
            };
            for value in values {
                let mut document = open(bytes.clone()).unwrap();
                document
                    .set(&field.id, &value)
                    .unwrap_or_else(|e| panic!("{id} {} {value}: {e}", field.id));
                if document.is_changed() {
                    document.finished().unwrap();
                }
            }
            if let FieldKind::Number { max, .. } = field.kind {
                let mut document = open(bytes.clone()).unwrap();
                assert!(document.set(&field.id, &number(max + 1)).is_err());
                assert!(!document.is_changed());
            }
        }
    }
}

#[test]
fn unknown_blank_truncated_and_corrupt_files_are_refused() {
    assert_eq!(open(vec![0xFF; 0x2000]).unwrap_err(), OpenError::Blank);
    assert_eq!(open(Vec::new()).unwrap_err(), OpenError::Blank);
    let noise: Vec<u8> = (0..0x8000u32).map(|i| ((i * 31) >> 3) as u8).collect();
    assert_eq!(open(noise).unwrap_err(), OpenError::Unsupported);
    for (id, bytes, ..) in all() {
        let mut short = bytes.clone();
        short.truncate(bytes.len() / 2);
        assert!(open(short).is_err(), "{id}");
    }
    // One wrong byte under a checksum.
    for (bytes, at) in [
        (red(), 0x2600),
        (emerald(), 14 * 0x1000 + 0x200),
        (firered(), 0x200),
    ] {
        let mut bad = bytes;
        bad[at] ^= 1;
        // Generation 3 falls back to the other slot, as the game does; with
        // both slots damaged it is refused.
        if bad.len() == 0x2_0000 {
            for sector in 0..28 {
                bad[sector * 0x1000 + 4] ^= 1;
            }
        }
        assert!(open(bad).is_err());
    }
}

#[test]
fn yellow_is_named_and_refused() {
    let mut save = red();
    save[0x271C] = 90;
    pokemon_gen1::Gen1.repair(&[], &mut save);
    let error = open(save).unwrap_err().to_string();
    assert!(error.contains("Yellow"), "{error}");
}

#[test]
fn gen3_edits_only_the_newest_slot() {
    let bytes = emerald();
    let mut document = open(bytes.clone()).unwrap();
    document.set("money", &number(7)).unwrap();
    // Counter 5 (the second slot) is the newer one.
    assert_eq!(document.working()[..14 * 0x1000], bytes[..14 * 0x1000]);
    assert_ne!(document.working()[14 * 0x1000..], bytes[14 * 0x1000..]);
    assert_eq!(
        document.set_byte(0x10, 1).unwrap_err(),
        EditError::OutsideEditableArea
    );
    // A damaged newer slot is not made valid: the older one is used.
    let mut damaged = bytes;
    damaged[20 * 0x1000] ^= 1;
    let mut document = open(damaged.clone()).unwrap();
    document.set("money", &number(7)).unwrap();
    assert_eq!(document.working()[14 * 0x1000..], damaged[14 * 0x1000..]);
}

#[test]
fn zelda_mirror_follows_only_when_it_matched() {
    let mut document = open(zelda(true)).unwrap();
    document.set("file.0.rupees", &number(5)).unwrap();
    let save = document.working();
    assert_eq!(save[..0x500], save[0xF00..0x1400]);
    let mut document = open(zelda(false)).unwrap();
    document.set("file.0.rupees", &number(5)).unwrap();
    assert!(document.working()[0xF00..0x1400].iter().all(|b| *b == 0));
}

#[test]
fn only_documented_checksums_are_repaired_and_only_on_request() {
    for (mut bytes, at) in [(zelda(false), 0x360usize), (ff7(), 0x2000 + 0x300)] {
        bytes[at] ^= 1;
        let mut document = open(bytes).unwrap();
        assert!(document.needs_repair().is_some() && document.fields().is_empty());
        assert!(document.set_byte(at, 0).is_err());
        document.repair_checksums().unwrap();
        assert!(document.needs_repair().is_none() && !document.fields().is_empty());
        document.finished().unwrap();
        document.discard_changes();
        assert!(document.needs_repair().is_some());
    }
    // A good mirror is the game's own repair: not offered.
    let mut bytes = zelda(true);
    bytes[0x360] ^= 1;
    assert!(matches!(open(bytes), Err(OpenError::Damaged { .. })));
    // One damaged Sonic copy: the game restores it, EmuWiz does not choose.
    let mut bytes = sonic();
    bytes[(0x140 + 8) * 2 + 1] = 9;
    assert!(matches!(open(bytes), Err(OpenError::Damaged { .. })));
}

#[test]
fn card_edits_never_touch_another_games_block_or_the_directory() {
    let bytes = ff7();
    let mut document = open(bytes.clone()).unwrap();
    assert!(document.export_only());
    for offset in [0x81, 0x4000, 0x5FFF] {
        assert_eq!(
            document.set_byte(offset, 0xEE).unwrap_err(),
            EditError::OutsideEditableArea
        );
    }
    document.set("block.1.gil", &number(9)).unwrap();
    let changed = diff::ranges(&bytes, document.working());
    assert!(changed.iter().all(|r| r.start >= 0x2000 && r.end <= 0x4000));
    // Both copies of the gil were written.
    assert_eq!(u32le(document.working(), 0x2220), 9);
}

#[test]
fn hex_edits_are_checked_like_any_other() {
    let mut document = open(sonic()).unwrap();
    // Only one of the two copies: refused, since the game needs both alike.
    assert!(document.set_byte((0x140 + 8) * 2 + 1, 9).is_err());
    // The unused even bytes must stay unused.
    assert!(document.set_byte((0x140 + 8) * 2, 9).is_err());
    assert!(!document.is_changed());
    let mut document = open(zelda(false)).unwrap();
    document.set_byte(0x360, 50).unwrap();
    assert!(document.checksums().iter().all(Checksum::ok));
    assert!(
        document
            .changes()
            .iter()
            .any(|c| c.label == "Rupees" && c.after == "50")
    );
    assert!(document.set_byte(0x1FFF, 1).is_err());
}

#[test]
fn comparing_two_saves_names_what_differs() {
    let left = open(red()).unwrap();
    let mut right = left.clone();
    right.set("money", &number(42)).unwrap();
    let changes = compare_fields(&left, &right).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].before.as_str(), changes[0].after.as_str()),
        ("3000", "42")
    );
    assert!(compare_fields(&left, &open(sonic()).unwrap()).is_none());
    assert_eq!(diff::ranges(b"abc", b"aXcd"), vec![1..2, 3..4]);
    assert_eq!(diff::rows(&[1..2, 3..4, 40..41]), vec![0, 2]);
    assert!(diff::hex_row(b"AB", 0).contains("41 42"));
    assert_eq!(diff::parse_hex("0x1F"), Some(31));
}

#[test]
fn a_hex_edit_may_not_change_which_slot_or_file_the_game_loads() {
    for at in [0xFF4usize, 0xFF8, 0xFFC] {
        let mut document = open(emerald()).unwrap();
        assert!(document.set_byte(14 * 0x1000 + at, 0x77).is_err(), "{at:X}");
        assert!(!document.is_changed());
    }
    // Two Zelda files; removing the first one's marker would lose it.
    let mut save = zelda(false);
    save.copy_within(0..0x500, 0x500);
    let mut document = open(save).unwrap();
    assert!(document.set_byte(0x3E5, 0).is_err());
    assert!(!document.is_changed());
}

#[test]
fn a_value_that_disappears_or_changes_meaning_is_listed() {
    let mut save = emerald();
    let bag = 14 * 0x1000; // section 1 is the first sector of the newer slot
    let key = 0xDEAD_BEEFu32 as u16;
    put(&mut save, bag + 0x560, &68u16.to_le_bytes());
    put(&mut save, bag + 0x562, &(5 ^ key).to_le_bytes());
    gen3_fix(&mut save);
    let open = || open(save.clone()).unwrap();
    let mut document = open();
    document.set_byte(bag + 0x560, 0).unwrap();
    let changes = document.changes();
    assert!(
        changes
            .iter()
            .any(|c| c.before == "5" && c.after == "not present")
    );
    let mut document = open();
    document.set_byte(bag + 0x560, 69).unwrap();
    let changes = document.changes();
    assert!(
        changes
            .iter()
            .any(|c| c.before.contains("item 68") && c.after.contains("item 69"))
    );
}

#[test]
fn a_repair_never_covers_a_zelda_file_with_an_intact_mirror() {
    let mut save = zelda(false);
    save.copy_within(0..0x500, 0x500);
    save.copy_within(0x500..0xA00, 0x1400);
    save[0x360] ^= 1; // file 1: no mirror, repairable alone
    save[0x860] ^= 1; // file 2: intact mirror
    assert!(matches!(open(save), Err(OpenError::Damaged { .. })));
}

/// Recomputes both slots' section 1 checksums of a fixture.
fn gen3_fix(save: &mut [u8]) {
    for sector in 0..28 {
        let at = sector * 0x1000;
        if u16le(save, at + 0xFF4) == 1 {
            let sum = save[at..at + 0xF80]
                .chunks_exact(4)
                .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
            let sum = (sum >> 16).wrapping_add(sum) as u16;
            put(save, at + 0xFF6, &sum.to_le_bytes());
        }
    }
}

struct Says(EmulatorQuiescence);

impl QuiescenceProvider for Says {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

struct Scene {
    _home: tempfile::TempDir,
    roots: DiscoveryRoots,
    save: PathBuf,
    dirs: commit::Dirs,
}

/// A home with one RetroArch holding one Zelda save.
fn scene() -> Scene {
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let save = saves.join("Some Game.srm");
    fs::write(&save, zelda(true)).unwrap();
    fs::write(saves.join("Other.srm"), b"not a save this editor knows").unwrap();
    let data = home.path().join("emuwiz");
    Scene {
        roots: DiscoveryRoots::under_home(home.path()),
        save,
        dirs: commit::Dirs {
            staging: data.join("staging"),
            backups: data.join("backups"),
            receipts: data.join("receipts"),
        },
        _home: home,
    }
}

#[test]
fn replace_backs_up_journals_and_undo_restores_the_exact_bytes() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    assert_eq!(found.saves.len(), 1);
    assert_eq!(found.saves[0].path, scene.save);
    let original = fs::read(&scene.save).unwrap();
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document = open(opened.document.original().to_vec()).unwrap();
    opened.document.set("file.0.rupees", &number(321)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.refusals().is_empty());
    assert_eq!(
        fs::read(&scene.save).unwrap(),
        original,
        "a preview writes nothing"
    );
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    drop(prepared);
    assert_eq!(fs::read(&scene.save).unwrap(), opened.document.working());
    assert_eq!(fs::read_dir(&scene.dirs.staging).unwrap().count(), 0);
    // Undo is found from the journal alone.
    let receipt = commit::undoable(&scene.save, &scene.dirs).unwrap();
    assert_eq!(receipt.transaction_id, applied.receipt.transaction_id);
    commit::undo(&receipt, &closed).unwrap();
    assert_eq!(fs::read(&scene.save).unwrap(), original);
    assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
}

/// Review B1 (2026-12-24): rupees 100, 200, 100 in turn, then three Undos
/// reach the player's own save, never swapping 100 and 200 for ever.
#[test]
fn three_undos_after_editing_to_a_b_a_reach_the_original_save() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let original = fs::read(&scene.save).unwrap();
    let mut written = Vec::new();
    for (n, rupees) in [100, 200, 100].into_iter().enumerate() {
        let mut opened = commit::read(&scene.save).unwrap();
        // As the existing editor tests do: opened with its release known.
        opened.document = open(opened.document.original().to_vec()).unwrap();
        opened
            .document
            .set("file.0.rupees", &number(rupees))
            .unwrap();
        let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
        commit::apply(&prepared, &scene.dirs, 1000 + n as u64, &closed).unwrap();
        written.push(fs::read(&scene.save).unwrap());
    }
    assert_eq!(written[0], written[2]);
    for expected in [&written[1], &written[0], &original] {
        let receipt = commit::undoable(&scene.save, &scene.dirs).expect("an Undo is offered");
        commit::undo(&receipt, &closed).unwrap();
        assert_eq!(&fs::read(&scene.save).unwrap(), expected);
    }
}

#[test]
fn an_untried_release_is_replaced_only_once_accepted() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    fs::write(&scene.save, red()).unwrap();
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    for (release, untried) in [("germany", false), ("loaded", true), ("other", true)] {
        let chosen = release::chosen(&opened.document, release);
        opened.document.identify(chosen).unwrap();
        assert_eq!(opened.document.untried(), untried);
    }
    opened.document.set("money", &number(321)).unwrap();
    // A copy needs nothing more.
    let copy = scene.save.with_file_name("copy.srm");
    commit::export(&opened, &copy).unwrap();
    let mut prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.needs_acceptance() && prepared.refusals().is_empty());
    assert!(matches!(
        commit::apply(&prepared, &scene.dirs, 1000, &closed),
        Err(commit::CommitError::NotAccepted)
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), red());
    prepared.accept();
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    assert_eq!(fs::read(&scene.save).unwrap(), opened.document.working());
    commit::undo(&applied.receipt, &closed).unwrap();
    assert_eq!(fs::read(&scene.save).unwrap(), red());
}

#[test]
fn replace_is_refused_when_unsafe_and_nothing_changes() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document = open(opened.document.original().to_vec()).unwrap();
    assert!(
        commit::prepare(&opened, &found, &scene.dirs, &closed).is_err(),
        "no changes yet"
    );
    opened.document.set("file.0.rupees", &number(321)).unwrap();
    let original = fs::read(&scene.save).unwrap();
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        let says = Says(state);
        let prepared = commit::prepare(&opened, &found, &scene.dirs, &says).unwrap();
        assert!(!prepared.refusals().is_empty());
        assert!(matches!(
            commit::apply(&prepared, &scene.dirs, 1, &says),
            Err(commit::CommitError::Refused(_))
        ));
    }
    // A file discovery did not list as RetroArch's.
    assert!(matches!(
        commit::prepare(&opened, &commit::Found::default(), &scene.dirs, &closed),
        Err(commit::CommitError::NotARetroArchSave)
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), original);
    // Played since it was opened.
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    let mut newer = original;
    newer[0x1FF0] ^= 1;
    fs::write(&scene.save, &newer).unwrap();
    assert!(matches!(
        commit::prepare(&opened, &found, &scene.dirs, &closed),
        Err(commit::CommitError::ChangedOnDisk)
    ));
    assert!(matches!(
        commit::apply(&prepared, &scene.dirs, 2, &closed),
        Err(commit::CommitError::Refused(
            crate::save_snapshots::SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged
            )
        ))
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), newer);
}

#[test]
fn undo_takes_only_the_editors_own_receipts() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document = open(opened.document.original().to_vec()).unwrap();
    opened.document.set("file.0.rupees", &number(9)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.matches(&opened));
    let receipt = commit::apply(&prepared, &scene.dirs, 1000, &closed)
        .unwrap()
        .receipt;
    opened.document.set("file.0.rupees", &number(8)).unwrap();
    assert!(
        !prepared.matches(&opened),
        "a preview never covers a later edit"
    );
    let written = fs::read(&scene.save).unwrap();
    // The same journal entry as Saves & States would leave: another snapshot
    // id, and the kind whose undo deletes the save.
    for foreign in [
        {
            let mut r = receipt.clone();
            r.snapshot_id = "1795995176-snapshot".into();
            r
        },
        {
            let mut r = receipt.clone();
            r.target_was_missing = true;
            r.pre_restore_target_sha256 = None;
            r
        },
        {
            let mut r = receipt.clone();
            r.target_binding.game_identity = Some("game".into());
            r
        },
    ] {
        fs::write(&receipt.receipt_path, serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
        let error = commit::undo(&foreign, &closed).unwrap_err();
        assert!(matches!(error, commit::CommitError::NotAnEditorReceipt));
        assert!(!error.may_have_changed_the_save());
        assert_eq!(fs::read(&scene.save).unwrap(), written);
    }
    // The editor's own one is offered again, and refused while it is running.
    fs::write(&receipt.receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let own = commit::undoable(&scene.save, &scene.dirs).unwrap();
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        assert!(commit::undo(&own, &Says(state)).is_err());
        assert_eq!(fs::read(&scene.save).unwrap(), written);
    }
    commit::undo(&own, &closed).unwrap();
}

#[test]
fn errors_after_publication_are_never_called_unchanged() {
    use crate::save_snapshots::SaveRestoreError as E;
    let late = |e| commit::CommitError::Refused(e).may_have_changed_the_save();
    assert!(late(E::Io {
        path: PathBuf::new(),
        detail: String::new()
    }));
    assert!(late(E::Refused(SaveRestoreRefusal::RollbackFailed)));
    assert!(late(E::Refused(
        SaveRestoreRefusal::PostWriteVerificationFailed
    )));
    assert!(!late(E::Refused(SaveRestoreRefusal::DestinationChanged)));
}

#[test]
fn undo_refuses_once_the_game_has_saved_again() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document = open(opened.document.original().to_vec()).unwrap();
    opened.document.set("file.0.rupees", &number(9)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    let mut played = fs::read(&scene.save).unwrap();
    played[0x1FF0] ^= 1;
    fs::write(&scene.save, &played).unwrap();
    assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
    assert!(commit::undo(&applied.receipt, &closed).is_err());
    assert_eq!(fs::read(&scene.save).unwrap(), played);
}

#[test]
fn cards_are_exported_to_a_new_file_and_never_replaced() {
    let scene = scene();
    let card = scene.save.with_file_name("card.srm");
    fs::write(&card, ff7()).unwrap();
    let mut opened = commit::read(&card).unwrap();
    opened.document.set("block.1.gil", &number(9)).unwrap();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    assert!(matches!(
        commit::prepare(&opened, &found, &scene.dirs, &closed),
        Err(commit::CommitError::ExportOnly)
    ));
    let copy = scene.save.with_file_name("copy.mcr");
    commit::export(&opened, &copy).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), opened.document.working());
    assert_eq!(fs::read(&card).unwrap(), ff7());
    assert!(
        commit::export(&opened, &copy).is_err(),
        "an existing file is kept"
    );
    let link = scene.save.with_file_name("link.srm");
    std::os::unix::fs::symlink(&card, &link).unwrap();
    assert!(commit::read(&link).is_err(), "links are not followed");
}

/// Real scratch saves (never production): set `EMUWIZ_SAVE_EDITOR_SCRATCH` to
/// a folder of `<name>.srm` files and `EMUWIZ_SAVE_EDITOR_EDITS` to
/// `name:field=value,...`. Edited copies go to `<name>.edited.srm`.
#[test]
#[ignore = "needs scratch saves made by an emulator"]
fn edit_scratch_saves() {
    let folder = PathBuf::from(std::env::var_os("EMUWIZ_SAVE_EDITOR_SCRATCH").unwrap());
    if std::env::var_os("EMUWIZ_SAVE_EDITOR_EDITS").is_none() {
        let mut files: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        for path in files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            match commit::read(&path) {
                Ok(opened) => {
                    println!("OK      {name}: {}", opened.document.info().game);
                    for f in opened.document.fields() {
                        println!(
                            "          {} [{}] {} = {}",
                            f.id,
                            f.group,
                            f.label,
                            f.display()
                        );
                    }
                }
                Err(error) => println!("REFUSED {name}: {error}"),
            }
        }
        return;
    }
    for job in std::env::var("EMUWIZ_SAVE_EDITOR_EDITS")
        .unwrap()
        .split(';')
    {
        let (name, edits) = job.split_once(':').unwrap();
        let mut opened = commit::read(&folder.join(format!("{name}.srm"))).unwrap();
        opened.document = open(opened.document.original().to_vec()).unwrap();
        for edit in edits.split(',') {
            let (field, value) = edit.split_once('=').unwrap();
            let kind = opened.document.fields().into_iter().find(|f| f.id == field);
            let value = match kind.unwrap_or_else(|| panic!("no {field}")).kind {
                FieldKind::Toggle => Value::Toggle(value == "1"),
                FieldKind::Text { .. } => Value::Text(value.into()),
                _ => number(value.parse().unwrap()),
            };
            opened.document.set(field, &value).unwrap();
        }
        println!("{name}: {}", opened.document.info().game);
        for change in opened.document.changes() {
            println!(
                "  {} / {}: {} -> {}",
                change.group, change.label, change.before, change.after
            );
        }
        commit::export(&opened, &folder.join(format!("{name}.edited.srm"))).unwrap();
        // The same edit, as a replacement with its backup and Undo, on a copy.
        let closed = Says(EmulatorQuiescence::Closed);
        let scene = scene();
        fs::write(&scene.save, opened.document.original()).unwrap();
        opened.path = scene.save.clone();
        if opened.document.export_only() {
            continue;
        }
        let found = commit::find(&scene.roots);
        let mut prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
        prepared.accept();
        let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
        assert!(fs::read(&scene.save).unwrap() == opened.document.working());
        commit::undo(&applied.receipt, &closed).unwrap();
        assert!(fs::read(&scene.save).unwrap() == opened.document.original());
        println!("{name}: replaced, undone, original bytes back");
    }
}

#[test]
fn ff7_names_a_shared_record_by_the_character_stored_in_it() {
    let fields = open(ff7()).unwrap().fields();
    assert!(fields.iter().any(|f| f.group == "Block 1: Sephiroth"));
    assert!(!fields.iter().any(|f| f.group.contains("Vincent")));
    let item = fields.iter().find(|f| f.id == "block.1.it0").unwrap();
    assert_eq!(item.value, number(5));
}

#[test]
fn mario_kart_cups_are_edited_and_mirrored() {
    let mut document = open(kart64()).unwrap();
    assert_eq!(document.info().id, "n64-mario-kart-64");
    document.set("gp.2.star", &number(3)).unwrap();
    let saved = document.finished().unwrap();
    assert_eq!(saved[0x182], 3 << 4);
    assert_eq!(saved[0x180..0x188], saved[0x1F8..0x200]);
    assert_eq!(saved[0x187], saved[0x186].wrapping_add(0x5A));
    assert_eq!(document.changes()[0].after, "Gold");
    // A wrong checksum is not this game's save at all.
    let mut broken = kart64();
    broken[0x186] ^= 1;
    assert_eq!(open(broken).unwrap_err(), OpenError::Unsupported);
}

/// Sums the games themselves wrote into their first saves.
#[test]
fn checksums_match_what_the_games_wrote() {
    let sums = |bytes: Vec<u8>| open(bytes).unwrap().checksums();
    assert_eq!(sums(kart64())[0].stored, 0x1973);
    let mut unused = vec![0u8; 0x78];
    unused[1] = 2;
    let mut record = unused.clone();
    record[0] = 0x11;
    let slot = definition::Slot {
        key: "game3".into(),
        name: "Game 3".into(),
        base: 0,
        range: 0..0x78,
    };
    let sum = |save: &[u8]| {
        games_n64::BANJO_KAZOOIE.sums.of(save, &slot)[0]
            .expected
            .clone()
    };
    assert_eq!(sum(&unused), [0x34, 0x46, 0x03, 0xD2]);
    assert_ne!(sum(&record), sum(&unused));
}

#[test]
fn n64_edits_stay_in_the_games_own_part_of_the_combined_save() {
    for (bytes, field, start, end) in [
        (mario64(), "file1.0.star1", 0, 0x38 * 2),
        (
            ocarina(true),
            "file1.rupees",
            0x2_0820,
            0x2_0820 + 0x3CF0 + 0x1450,
        ),
        (majora(), "file1.bank", 0x2_8800, 0x2_8800 + 0x4000),
    ] {
        let mut document = open(bytes.clone()).unwrap();
        let value = match document
            .fields()
            .into_iter()
            .find(|f| f.id == field)
            .unwrap()
            .kind
        {
            FieldKind::Toggle => Value::Toggle(true),
            _ => number(42),
        };
        document.set(field, &value).unwrap();
        let ranges = diff::ranges(&bytes, document.working());
        assert!(!ranges.is_empty(), "{field}");
        assert!(
            ranges.iter().all(|r| start <= r.start && r.end <= end),
            "{field} {ranges:?}"
        );
        assert_eq!(
            document.set_byte(0x1_0000, 1).unwrap_err(),
            EditError::OutsideEditableArea
        );
    }
}

#[test]
fn a_second_copy_follows_only_when_it_matched() {
    // File 1's copy differs: it is left exactly as it is.
    let mut save = ocarina(true);
    let copy = 0x2_0800 + 0x20 + 0x3CF0;
    save[copy + 0x100] ^= 1;
    let mut document = open(save.clone()).unwrap();
    document.set("file1.rupees", &number(5)).unwrap();
    assert_eq!(
        document.working()[copy..copy + 0x1450],
        save[copy..copy + 0x1450]
    );
    // The main copy is wrong but the second is intact: the game's own job.
    let mut save = ocarina(true);
    save[0x2_0800 + 0x60] ^= 1;
    let error = open(save).unwrap_err().to_string();
    assert!(error.contains("second copy is intact"), "{error}");
}

#[test]
fn zelda_rules_hold_between_values() {
    let mut document = open(ocarina(true)).unwrap();
    let get = |document: &SaveDocument, id: &str| {
        let fields = document.fields();
        fields.into_iter().find(|f| f.id == id).unwrap()
    };
    // No quiver: nothing to fill.
    assert_eq!(get(&document, "file1.arrows").kind, FieldKind::ReadOnly);
    document.set("file1.quiver", &number(3)).unwrap();
    document.set("file1.arrows", &number(50)).unwrap();
    document.set("file1.quiver", &number(1)).unwrap();
    assert_eq!(get(&document, "file1.arrows").value, number(30));
    document.set("file1.hearts", &number(20)).unwrap();
    document.set("file1.defence", &Value::Toggle(true)).unwrap();
    document.set("file1.health", &number(320)).unwrap();
    document.set("file1.hearts", &number(5)).unwrap();
    assert_eq!(get(&document, "file1.health").value, number(80));
    document.set("file1.magic-level", &number(2)).unwrap();
    document.set("file1.magic", &number(96)).unwrap();
    document.set("file1.magic-level", &number(1)).unwrap();
    assert_eq!(get(&document, "file1.magic").value, number(48));
    assert!(document.set("file1.rupees", &number(100)).is_err());
    document.finished().unwrap();
}

#[test]
fn majora_owl_and_japanese_saves_are_named_and_refused() {
    let mut owl = majora();
    // Word-swapped, as RetroArch writes it.
    for (index, byte) in b"ZELDA3".iter().enumerate() {
        owl[0x2_8800 + ((0x8024 + index) ^ 3)] = *byte;
    }
    let error = open(owl).unwrap_err().to_string();
    assert!(error.contains("owl statue"), "{error}");
    let mut japanese = majora();
    let view = |at: usize| 0x2_8800 + (at ^ 3);
    let sum = (0..0x138E)
        .map(|at| u32::from(japanese[view(at)]))
        .sum::<u32>() as u16;
    japanese[view(0x138E)] = (sum >> 8) as u8;
    japanese[view(0x138F)] = sum as u8;
    let error = open(japanese).unwrap_err().to_string();
    assert!(error.contains("Japanese"), "{error}");
}

#[test]
fn advance_wars_edits_only_the_newest_save() {
    let save = advance_wars();
    // No edited value was seen in the game yet, so it is only shown.
    for release in SaveDocument::open(save.clone()).unwrap().releases() {
        let standing = opened_as(save.clone(), release.id);
        assert!(!standing.can_edit && standing.values_known);
    }
    let mut edited = save.clone();
    let game = &games_gba::ADVANCE_WARS;
    game.write(&mut edited, "profile.coins", &number(321))
        .unwrap();
    game.repair(&save, &mut edited);
    let ranges = diff::ranges(&save, &edited);
    assert!(!ranges.is_empty() && ranges.iter().all(|r| r.start >= 0xF000));
    let mut twice = save;
    twice[0xE008] = 5;
    let error = open(twice).unwrap_err().to_string();
    assert!(error.contains("same number"), "{error}");
}

#[test]
fn a_file_stored_twice_is_refused() {
    let mut save = golden_sun(0xD000, 1);
    save.copy_within(0xD000..0xE000, 0x3000);
    let error = open(save).unwrap_err().to_string();
    assert!(error.contains("stored twice"), "{error}");
}

#[test]
fn metroid_equipment_taken_away_is_switched_off() {
    let mut save = metroid();
    save[0x12] = 4; // morphing ball owned
    save[0x10] = 4; // and on
    let save = settle(&games_snes::SUPER_METROID, save);
    let mut document = open(save).unwrap();
    document.set("samus1.morph", &Value::Toggle(false)).unwrap();
    assert_eq!(document.working()[0x10], 0);
    assert_eq!(
        document.working()[0x00..2],
        document.working()[0x1FF0..0x1FF2]
    );
}

#[test]
fn metroid_tools_without_a_menu_switch_are_switched_on() {
    let mut document = open(metroid()).unwrap();
    for (id, bit) in [("samus1.grapple", 0x40), ("samus1.xray", 0x80)] {
        document.set(id, &Value::Toggle(true)).unwrap();
        assert_eq!(document.working()[0x11], bit);
        assert_eq!(document.working()[0x13], bit);
        document.set(id, &Value::Toggle(false)).unwrap();
        assert_eq!(document.working()[0x11..0x14], [0, 0, 0]);
    }
}

#[test]
fn every_definition_id_is_unique_within_its_save() {
    for (id, bytes, ..) in all() {
        let fields = open(bytes).unwrap().fields();
        let unique: BTreeSet<_> = fields.iter().map(|f| &f.id).collect();
        assert_eq!(unique.len(), fields.len(), "{id}");
    }
}

// --- which release wrote a save --------------------------------------------

fn header(kind: &str, code: &str, revision: u8) -> Vec<u8> {
    let mut rom = vec![0u8; 0x1000];
    if kind == "gba" {
        put(&mut rom, 0xAC, code.as_bytes());
        rom[0xB2] = 0x96;
        rom[0xBC] = revision;
        rom[0xBD] = crate::gba_header_evidence::compute_complement_check(&rom).unwrap();
    } else {
        put(&mut rom, 0, &[0x80, 0x37, 0x12, 0x40]);
        put(&mut rom, 0x3B, code.as_bytes());
        rom[0x3F] = revision;
        if kind == "v64" {
            rom.chunks_exact_mut(2).for_each(|pair| pair.swap(0, 1));
        }
    }
    rom
}

fn snes_header(sum: u16) -> Vec<u8> {
    let mut rom = vec![0u8; 0x1_0000];
    put(&mut rom, 0xFFDC, &(!sum).to_le_bytes());
    put(&mut rom, 0xFFDE, &sum.to_le_bytes());
    rom
}

fn opened_as(bytes: Vec<u8>, release: &str) -> release::Standing {
    let mut document = SaveDocument::open(bytes).unwrap();
    let chosen = release::chosen(&document, release);
    assert!(chosen.is_some(), "{release}");
    document.identify(chosen).unwrap();
    document.standing()
}

#[test]
fn a_good_checksum_alone_never_makes_a_save_editable() {
    for (id, bytes, field, value) in all() {
        let mut document = SaveDocument::open(bytes).unwrap();
        // A memory card names its games itself.
        assert_eq!(document.named_by_save(), id == "ff7-ps1-card");
        if document.named_by_save() {
            continue;
        }
        let standing = document.standing();
        assert!(!standing.can_edit && standing.values_known, "{id}");
        assert!(standing.text.contains("does not know which release"));
        let fields = document.fields();
        let kind = &fields.iter().find(|f| f.id == field).unwrap().kind;
        assert_ne!(*kind, FieldKind::ReadOnly);
        for refused in [
            document.set(field, &number(value)),
            document.set_byte(0x40, 1),
            document.repair_checksums(),
        ] {
            assert!(matches!(refused, Err(EditError::NotEditable(_))), "{id}");
        }
        assert!(!document.is_changed());
        assert!(document.finished().is_err());
    }
}

#[test]
fn a_renamed_save_is_edited_by_choosing_or_by_picking_the_rom() {
    let folder = tempfile::tempdir().unwrap();
    let save = folder.path().join("my old holiday save.bin");
    std::fs::write(&save, mario64()).unwrap();
    let (opened, note) = commit::read_and_identify(&save, &commit::Found::default(), None).unwrap();
    assert!(opened.document.identified().is_none() && note.is_none());
    // Outside the library, another name, byte-swapped: the header is enough.
    let rom = folder.path().join("anything.v64");
    std::fs::write(&rom, header("v64", "NSMP", 0)).unwrap();
    let by_rom = release::from_rom(&opened.document, &rom).unwrap();
    assert_eq!(by_rom.release.id, "europe");
    for identified in [by_rom, release::chosen(&opened.document, "europe").unwrap()] {
        let mut document = opened.document.clone();
        document.identify(Some(identified)).unwrap();
        document.set("file1.0.coins", &number(99)).unwrap();
        document.finished().unwrap();
    }
}

#[test]
fn a_pipe_or_a_zip_of_several_roms_names_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let pipe = folder.path().join("pipe.z64");
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(
        release::read_rom(&pipe, true)
            .unwrap_err()
            .contains("not a file")
    );
    let path = folder.path().join("two.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for name in ["a.gba", "b.gba"] {
        zip.start_file(name, options).unwrap();
        std::io::Write::write_all(&mut zip, &header("gba", "BZME", 0)).unwrap();
    }
    zip.finish().unwrap();
    assert!(
        release::read_rom(&path, true)
            .unwrap_err()
            .contains("exactly one")
    );
}

#[test]
fn every_kind_of_rom_names_its_release() {
    let folder = tempfile::tempdir().unwrap();
    let check = |name: &str, rom: &[u8], save: Vec<u8>, expected: Result<&str, &str>| {
        let path = folder.path().join(name);
        if name.ends_with(".zip") {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("readme.txt", options).unwrap();
            zip.start_file("game.gba", options).unwrap();
            std::io::Write::write_all(&mut zip, rom).unwrap();
            zip.finish().unwrap();
        } else {
            std::fs::write(&path, rom).unwrap();
        }
        let document = SaveDocument::open(save).unwrap();
        match (release::from_rom(&document, &path), expected) {
            (Ok(found), Ok(id)) => assert_eq!(found.release.id, id),
            (Err(why), Err(text)) => assert!(why.contains(text), "{why}"),
            (got, _) => panic!("{name}: {got:?}"),
        }
    };
    check(
        "a.z64",
        &header("z64", "NZLP", 1),
        ocarina(true),
        Ok("europe-1"),
    );
    check("b.gba", &header("gba", "BZME", 0), minish(), Ok("usa"));
    check(
        "c.zip",
        &header("gba", "AWRE", 1),
        advance_wars(),
        Ok("usa-1"),
    );
    check("d.sfc", &snes_header(0xB3BC), chrono(), Ok("japan"));
    let mut copier = vec![0; 0x200];
    copier.extend(snes_header(0x788C));
    check("e.smc", &copier, chrono(), Ok("usa"));
    check(
        "f.gba",
        &header("gba", "BZME", 0),
        advance_wars(),
        Err("another game"),
    );
    check(
        "g.gba",
        &header("gba", "AWRE", 9),
        advance_wars(),
        Err("no release"),
    );
    check(
        "h.gba",
        &[0; 0x1000],
        advance_wars(),
        Err("header could not be read"),
    );
    check(
        "i.zip",
        &[0; 4],
        advance_wars(),
        Err("header could not be read"),
    );
    check("j.txt", b"hello", advance_wars(), Err("pick a ZIP"));
}

#[test]
fn a_wrong_choice_cannot_overrule_the_save() {
    // The US game pads names with 0xDF, the European one with 0x3E.
    let usa = opened_as(ocarina(true), "usa-2");
    assert!(usa.can_edit, "{}", usa.text);
    let wrong = opened_as(ocarina(true), "europe");
    assert!(!wrong.can_edit && !wrong.values_known);
    assert!(wrong.text.contains("not what the Europe release writes"));
    assert!(opened_as(minish(), "usa").can_edit);
    assert!(!opened_as(minish(), "japan").can_edit);
    // A release of another game is not accepted at all.
    let mut document = SaveDocument::open(minish()).unwrap();
    let other = SaveDocument::open(mario64()).unwrap();
    let foreign = release::chosen(&other, "shindou");
    assert!(document.identify(foreign).is_err());
    assert!(release::chosen(&document, "shindou").is_none());
    // Not even when it goes by the same name.
    assert!(document.identify(release::chosen(&other, "usa")).is_err());
}

#[test]
fn untested_and_unsupported_releases_are_read_only() {
    let untested = opened_as(chrono(), "japan-trial");
    assert!(!untested.can_edit && untested.values_known);
    assert!(untested.text.contains("not been tested"));
    let unsupported = opened_as(majora(), "japan");
    assert!(!unsupported.can_edit && !unsupported.values_known);
}

#[test]
fn bytes_that_two_layouts_allow_are_ambiguous() {
    static RELEASES: [release::Release; 2] = [
        release::tested("usa", "USA", release::Code::Cart("AAAE", 0), "Game (USA)"),
        release::unsupported(
            "japan",
            "Japan",
            release::Code::Cart("AAAJ", 0),
            "Game (Japan)",
        ),
    ];
    let chosen = release::Identified {
        release: &RELEASES[0],
        route: release::Route::Manual,
    };
    let both = release::standing(&RELEASES, Some(&chosen), |_| true);
    assert!(!both.can_edit && !both.values_known);
    assert!(both.text.contains("nothing in the save tells them apart"));
    let one = release::standing(&RELEASES, Some(&chosen), |r| r.id == "usa");
    assert!(one.can_edit);
}

#[test]
fn a_release_is_not_changed_while_there_are_changes() {
    let mut document = open(minish()).unwrap();
    document.set("file1.shells", &number(5)).unwrap();
    let usa = release::chosen(&document, "usa");
    assert!(document.identify(usa).is_err());
    document.discard_changes();
    document.identify(None).unwrap();
    assert!(!document.standing().can_edit);
}

#[test]
fn the_game_retroarch_ran_is_used_before_names() {
    let folder = tempfile::tempdir().unwrap();
    let save = folder.path().join("Game.srm");
    std::fs::write(&save, mario64()).unwrap();
    let rom = folder.path().join("Other.z64");
    std::fs::write(&rom, header("z64", "NSMJ", 3)).unwrap();
    let document = SaveDocument::open(mario64()).unwrap();
    let found = release::automatic(&document, &save, Some(&rom), None).identified;
    let found = found.unwrap();
    assert_eq!(found.release.id, "shindou");
    let file = rom.clone();
    let verified = false;
    assert_eq!(found.route, release::Route::Automatic { file, verified });
    // A played game that does not fit leaves the choice to the person.
    std::fs::write(&rom, header("z64", "NZLP", 0)).unwrap();
    let none = release::automatic(&document, &save, Some(&rom), None);
    assert!(none.identified.is_none());
    assert!(none.note.unwrap().contains("another game"));
    // Nothing known at all is not an error.
    let none = release::automatic(&document, &save, None, None);
    assert!(none.identified.is_none() && none.note.is_none());
}

fn add_file(library: &rusqlite::Connection, file: &std::path::Path) -> i64 {
    use std::os::unix::ffi::OsStrExt;
    let name = file.file_name().unwrap();
    library
        .execute(
            "INSERT OR IGNORE INTO source_folders \
             (id, path, first_seen_at, last_seen_in_config_at) VALUES (1, X'2F', 'now', 'now')",
            [],
        )
        .unwrap();
    library
        .execute(
            "INSERT INTO archives \
             (source_folder_id, relative_path, absolute_path_cached, file_name_cached, \
              archive_kind, display_name, normalized_name, last_known_health, \
              first_seen_at, last_seen_at, created_at, updated_at) \
             VALUES (1, ?1, ?2, ?1, 'DirectGameImage', 'x', 'x', 'Present', \
                     'now', 'now', 'now', 'now')",
            rusqlite::params![name.as_bytes(), file.as_os_str().as_bytes()],
        )
        .unwrap();
    library.last_insert_rowid()
}

/// What Check Games records for a file that matched one catalogue entry.
fn verify(library: &rusqlite::Connection, archive: i64, name: &str) {
    verify_by(library, archive, name, "no_intro");
}

fn verify_by(library: &rusqlite::Connection, archive: i64, name: &str, ecosystem: &str) {
    let facts = serde_json::json!({
        "verification_state": {"state": "verified_single_match", "algorithm": "SHA-1"},
        "source": {
            "source_id": "185", "source_name": "No-Intro: Nintendo - Nintendo 64",
            "ecosystem": ecosystem, "variant": "unknown", "source_revision": "1",
            "catalogue_sha256": "00", "author": null,
            "catalogue_names": ["Nintendo - Nintendo 64 (BigEndian)"], "dat_path": "/x.dat"
        },
        "canonical": {
            "canonical_dat_name": name, "canonical_rom_name": name,
            "region": null, "revision": null
        },
        "hash_evidence": {
            "matched_algorithm": "SHA-1", "matched_value": "00",
            "available_algorithms": ["SHA-1"]
        },
        "ambiguous_candidates": [], "candidate_provenance": [], "matched_entries": [],
        "audited_hashes": {
            "size_bytes": 1, "crc32": null, "md5": null, "sha1": "00", "sha256": null
        },
        "audited_at": "2026-11-14T05:40:17Z", "completeness": "exhaustive",
        "audit_file": null
    });
    library
        .execute("DELETE FROM library_dat_identities", [])
        .unwrap();
    library
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, '185', 'verified_single_match', 'exhaustive', 'now', ?2, 'now', 'now')",
            rusqlite::params![archive, facts.to_string().into_bytes()],
        )
        .unwrap();
}

#[test]
fn a_library_file_is_used_verified_or_not_and_doubt_is_left_to_the_person() {
    let folder = tempfile::tempdir().unwrap();
    let database = folder.path().join("library.sqlite3");
    let roms = folder.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let rom = roms.join("Mario.z64");
    std::fs::write(&rom, header("z64", "NSME", 0)).unwrap();
    let library = crate::database::Database::open_or_create(&database).unwrap();
    library.close().unwrap();
    let library = rusqlite::Connection::open(&database).unwrap();
    let id = add_file(&library, &rom);
    let document = SaveDocument::open(mario64()).unwrap();
    let save = folder.path().join("Mario.srm");
    let find = || release::automatic(&document, &save, None, Some(&database));
    let found = find().identified.unwrap();
    assert_eq!(found.release.id, "usa");
    assert!(matches!(
        found.route,
        release::Route::Automatic {
            verified: false,
            ..
        }
    ));
    // Verified against a catalogue, and the header agrees.
    verify(&library, id, "Super Mario 64 (USA)");
    let found = find().identified.unwrap();
    assert!(found.how().contains("verified in your library"));
    // Verified as something else than its header says: not used.
    verify(&library, id, "Super Mario 64 (Europe) (En,Fr,De)");
    let doubt = find();
    assert!(doubt.identified.is_none());
    assert!(doubt.note.unwrap().contains("does not match its header"));
    // The short code of a MAME software list says nothing about the release.
    verify_by(&library, id, "smario64", "m_a_m_e_software_list");
    let found = find().identified.unwrap();
    assert_eq!(found.release.id, "usa");
    assert!(!found.how().contains("verified in your library"));
    verify(&library, id, "Super Mario 64 (USA)");
    // A revision EmuWiz does not know, under the same name: in doubt.
    let unknown = roms.join("Mario.n64");
    std::fs::write(&unknown, header("z64", "NSME", 9)).unwrap();
    add_file(&library, &unknown);
    let doubt = find();
    assert!(doubt.identified.is_none());
    assert!(doubt.note.unwrap().contains("no release of this game"));
    std::fs::write(&unknown, header("z64", "CZLE", 0)).unwrap();
    assert!(find().identified.is_some(), "another game settles nothing");
    // Two releases of one name: the person decides.
    let second = roms.join("Mario.v64");
    std::fs::write(&second, header("v64", "NSMP", 0)).unwrap();
    add_file(&library, &second);
    let both = find();
    assert!(both.identified.is_none());
    assert!(both.note.unwrap().contains("more than one release"));
    // A renamed save has no library file of its name.
    let renamed = folder.path().join("Renamed.srm");
    let none = release::automatic(&document, &renamed, None, Some(&database));
    assert!(none.identified.is_none());
}

#[test]
fn any_save_can_be_copied_unchanged() {
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("not-a-save", b"hello".to_vec()),
        ("blank", vec![0; 0x2000]),
        ("unidentified", minish()),
        ("large", vec![7; MAX_SAVE_BYTES as usize + 1]),
    ] {
        let save = folder.path().join(name);
        std::fs::write(&save, &bytes).unwrap();
        let copy = folder.path().join(format!("{name}.copy"));
        commit::export_unchanged(&save, &copy).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), bytes);
        assert_eq!(std::fs::read(&save).unwrap(), bytes);
        assert!(commit::export_unchanged(&save, &copy).is_err());
    }
}

fn card(product: &[u8; 12]) -> Vec<u8> {
    let mut card = ff7();
    put(&mut card, 0x80 + 0x0A, product);
    card[0xFF] = card[0x80..0xFF].iter().fold(0, |x, b| x ^ b);
    card
}

#[test]
fn a_memory_card_names_its_own_release() {
    for (product, id, support) in [
        (b"BASCUS-94163", "usa", release::Support::Verified),
        (b"BESCES-00867", "europe", release::Support::SameLayout),
        (b"BESCES-00900", "spain", release::Support::SameLayout),
    ] {
        let mut document = SaveDocument::open(card(product)).unwrap();
        let known = document.identified().unwrap();
        assert_eq!((known.release.id, known.release.support), (id, support));
        assert!(document.standing().can_edit);
        document.set("block.1.gil", &number(7)).unwrap();
        // Nobody can call it another one.
        let mut document = SaveDocument::open(card(product)).unwrap();
        let other = release::chosen(&document, "france");
        assert!(document.identify(other).is_err());
    }
    // Reading one from a file keeps what it says.
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("card.mcd");
    fs::write(&path, card(b"BASCUS-94163")).unwrap();
    let (opened, note) = commit::read_and_identify(&path, &commit::Found::default(), None).unwrap();
    assert!(opened.document.named_by_save() && note.is_none());
    assert!(opened.document.standing().can_edit);
    // The Japanese game is not taken for one of these.
    assert_eq!(
        SaveDocument::open(card(b"BISLPS-00700")).unwrap_err(),
        OpenError::Unsupported
    );
}

#[test]
fn the_older_formats_share_their_layout_between_releases_and_refuse_others() {
    let shared: [(Vec<u8>, &[&str], &[&str]); 6] = [
        (
            red(),
            &["usa", "germany", "france", "loaded", "other"],
            &["japan", "yellow"],
        ),
        (
            ruby(),
            &["usa", "germany", "loaded", "usa-rev2", "other"],
            &["japan"],
        ),
        (emerald(), &["usa", "france", "loaded"], &["japan"]),
        (
            firered(),
            &["usa", "france", "loaded", "usa-rev1", "other"],
            &["japan"],
        ),
        (
            zelda(true),
            &["usa", "europe", "germany", "france", "canada"],
            &["japan"],
        ),
        (sonic(), &["all"], &[]),
    ];
    for (save, yes, no) in shared {
        for release in yes {
            let standing = opened_as(save.clone(), release);
            assert!(standing.can_edit, "{release}: {}", standing.text);
        }
        for release in no {
            let standing = opened_as(save.clone(), release);
            assert!(!standing.can_edit, "{release}: {}", standing.text);
        }
    }
    // A choice does not let a save through that its own checks refuse.
    let mut yellow = red();
    yellow[0x271C] = 1;
    pokemon_gen1::Gen1.repair(&[], &mut yellow);
    assert!(SaveDocument::open(yellow).is_err());
}

#[test]
fn the_older_formats_take_their_release_from_any_rom() {
    let folder = tempfile::tempdir().unwrap();
    let named = |save: Vec<u8>, name: &str, rom: &[u8]| {
        let path = folder.path().join(name);
        fs::write(&path, rom).unwrap();
        let document = SaveDocument::open(save).unwrap();
        release::from_rom(&document, &path).map(|found| found.release.id)
    };
    let gb = |sum: u16| {
        let mut rom = vec![0u8; 0x8000];
        put(&mut rom, 0x104, &crate::gb_header_evidence::NINTENDO_LOGO);
        put(&mut rom, 0x134, b"POKEMON RED");
        rom[0x14D] = crate::gb_header_evidence::compute_header_checksum(&rom).unwrap();
        put(&mut rom, 0x14E, &sum.to_be_bytes());
        rom
    };
    assert_eq!(named(red(), "a.gb", &gb(0x9D0A)), Ok("loaded"));
    assert_eq!(named(red(), "b.gb", &gb(0x2EBC)), Ok("other"));
    assert_eq!(named(red(), "c.gb", &gb(0xB866)), Ok("japan"));
    assert!(named(red(), "d.gb", &gb(0x1234)).is_err());
    let sapphire = header("gba", "AXPI", 1);
    assert_eq!(named(ruby(), "e.gba", &sapphire), Ok("other"));
    assert!(named(emerald(), "f.gba", &sapphire).is_err());
    assert_eq!(
        named(zelda(true), "g.sfc", &snes_header(0x50B6)),
        Ok("germany")
    );
    let mega_drive = |locked_on: Option<&[u8]>| {
        let mut rom = vec![0u8; 0x40_0000];
        for (at, serial) in [(0, Some(&b"GM MK-1563 -00"[..])), (0x20_0000, locked_on)] {
            if let Some(serial) = serial {
                put(&mut rom, at + 0x100, b"SEGA GENESIS    ");
                put(&mut rom, at + 0x180, serial);
            }
        }
        rom
    };
    let sonic3 = mega_drive(Some(b"GM MK-1079 -00"));
    assert_eq!(named(sonic(), "h.md", &sonic3), Ok("all"));
    // Sonic & Knuckles alone, or with another game, keeps no such save.
    assert!(named(sonic(), "i.md", &mega_drive(None)).is_err());
    let sonic2 = mega_drive(Some(b"GM 00001051-01"));
    assert!(named(sonic(), "j.md", &sonic2).is_err());
}

/// The names the German and French games were made to save, as they wrote them.
#[test]
fn names_typed_in_european_games_are_read_and_kept() {
    let gen3_named = |mut save: Vec<u8>, name: &[u8], used: usize| {
        for at in (0..28).map(|sector| sector * 0x1000) {
            if u16le(&save, at + 0xFF4) == 0 {
                save[at..at + 8].fill(0xFF);
                put(&mut save, at, name);
                let sum = save[at..at + used]
                    .chunks_exact(4)
                    .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
                let sum = (sum >> 16).wrapping_add(sum) as u16;
                put(&mut save, at + 0xFF6, &sum.to_le_bytes());
            }
        }
        save
    };
    let gen1_named = |name: &[u8]| {
        let mut save = red();
        put(&mut save, 0x2598, name);
        pokemon_gen1::Gen1.repair(&[], &mut save);
        save
    };
    let german = [0xF4, 0xF5, 0xF6, 0xF3];
    let french = [0xAB, 0xB5, 0xB2, 0xB4, 0xAE];
    for (save, release, name) in [
        (gen3_named(ruby(), &german, 0x890), "germany", "äöüÜ"),
        (gen3_named(emerald(), &french, 0xF2C), "france", "!♂”’-"),
        (gen3_named(firered(), &french, 0xF24), "france", "!♂”’-"),
        (
            gen1_named(&[0x80, 0xC3, 0xC4, 0xC5, 0x50]),
            "germany",
            "Aäöü",
        ),
        (
            gen1_named(&[0xA0, 0xF1, 0x9E, 0xE1, 0x50]),
            "france",
            "a×[ᴾ",
        ),
    ] {
        // German letters in the oldest games are kept as they are.
        let editable = name != "Aäöü";
        let mut document = SaveDocument::open(save.clone()).unwrap();
        let chosen = release::chosen(&document, release);
        document.identify(chosen).unwrap();
        let shown = |document: &SaveDocument| {
            let fields = document.fields();
            let field = fields.into_iter().find(|field| field.id == "name").unwrap();
            assert_eq!(matches!(field.kind, FieldKind::Text { .. }), editable);
            field.value
        };
        assert_eq!(shown(&document), Value::Text(name.into()));
        document.set("money", &number(4321)).unwrap();
        assert_eq!(shown(&document), Value::Text(name.into()));
        let changes = document.changes();
        let values = changes
            .iter()
            .filter(|change| !["Checksums", "File"].contains(&change.group.as_str()));
        assert_eq!(values.count(), 1);
        // The same name typed again gives the same bytes.
        if editable {
            document.discard_changes();
            document.set("name", &Value::Text("AB".into())).unwrap();
            document.set("name", &Value::Text(name.into())).unwrap();
            assert_eq!(shown(&document), Value::Text(name.into()));
        }
    }
    // Kana alone is not a western name, and the checksum is still checked.
    for (name, fine) in [(&[0x01, 0x02][..], false), (&[0xBB, 0x1B], true)] {
        let save = gen3_named(emerald(), name, 0xF2C);
        assert_eq!(SaveDocument::open(save).is_ok(), fine);
    }
    let mut broken = gen1_named(&[0x80, 0xC3, 0x50]);
    broken[0x2599] = 0xC4;
    assert!(SaveDocument::open(broken).is_err());
    // A letter that differs between languages is kept and not typed over.
    let document = SaveDocument::open(gen1_named(&[0x80, 0xC8, 0x50])).unwrap();
    let name = &document.fields()[0];
    assert_eq!(
        (name.id.as_str(), &name.kind),
        ("name", &FieldKind::ReadOnly)
    );
}

/// The values no game showed after an edit are marked, and replacing a save
/// with one of them changed takes the extra acceptance.
#[test]
fn values_not_seen_in_a_game_are_marked_and_need_acceptance() {
    // Every marked id exists (bags and parties are empty in these saves).
    for (id, bytes, ..) in all() {
        let document = open(bytes).unwrap();
        let fields = document.fields();
        for pattern in
            (document.format.get().unseen().iter()).chain(document.format.get().partly().0)
        {
            let one = |id: &str| !seen_in(&[*pattern], id);
            assert!(
                pattern.starts_with("bag.")
                    || pattern.starts_with("party.")
                    || pattern.starts_with("block.")
                    || fields.iter().any(|field| one(&field.id)),
                "{id}: {pattern}"
            );
        }
    }
    for (id, bytes, ..) in all() {
        let document = open(bytes).unwrap();
        let seen = |f: &&Field| document.gap(&f.id).is_none() && f.kind != FieldKind::ReadOnly;
        assert!(document.fields().iter().any(|f| seen(&f)), "{id}");
    }
    let sun = open(golden_sun(0xD000, 1)).unwrap();
    for (id, label) in [
        ("file1.0.attack", Some("edit partly tested")),
        ("file1.0.luck", Some("edit partly tested")),
        ("file1.gold", None),
    ] {
        assert_eq!(sun.gap(id).map(|gap| gap.label), label);
    }
    let (party, ball) = ("party.0.hp", "bag.1.0");
    let seen = |save: Vec<u8>, id: &str| SaveDocument::open(save).unwrap().gap(id).is_none();
    assert!(seen(firered(), "money") && seen(firered(), "bag.0.3"));
    assert!(!seen(firered(), ball) && !seen(firered(), party));
    assert!(seen(emerald(), ball) && seen(emerald(), party));
    let mut document = SaveDocument::open(red()).unwrap();
    let chosen = release::chosen(&document, "germany");
    document.identify(chosen).unwrap();
    document.set("money", &number(5)).unwrap();
    assert!(!document.untried());
    document.set("coins", &number(5)).unwrap();
    assert!(document.untried() && !document.release_untried());
}

/// A repair first, or bytes typed in directly, do not hide an untested edit.
#[test]
fn untested_edits_are_never_hidden() {
    let (_, bytes, ..) = all()
        .into_iter()
        .find(|(id, ..)| *id == "n64-majoras-mask")
        .unwrap();
    for damage in [false, true] {
        let scene = scene();
        let mut save = bytes.clone();
        if damage {
            // One wrong checksum in both copies (this file swaps bytes).
            let good = open(bytes.clone()).unwrap().checksums()[0].stored;
            let words = (good as u16).to_le_bytes();
            let at: Vec<_> = (0..save.len() - 1)
                .filter(|at| save[*at..at + 2] == words)
                .collect();
            assert!(!at.is_empty());
            for at in at {
                save[at] ^= 0x40;
            }
        }
        fs::write(&scene.save, &save).unwrap();
        let mut opened = commit::read(&scene.save).unwrap();
        let usa = release::chosen(&opened.document, "usa");
        opened.document.identify(usa).unwrap();
        if damage {
            assert!(opened.document.needs_repair().is_some());
            opened.document.repair_checksums().unwrap();
        }
        assert!(!opened.document.untried());
        opened.document.set("file1.bank", &number(7)).unwrap();
        let closed = Says(EmulatorQuiescence::Closed);
        let found = commit::find(&scene.roots);
        let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
        assert!(prepared.needs_acceptance());
    }
    let mut document = SaveDocument::open(red()).unwrap();
    let usa = release::chosen(&document, "usa");
    document.identify(usa).unwrap();
    document.set_byte(0x2600, 1).unwrap();
    assert!(document.untried() && !document.release_untried());
    document.discard_changes();
    assert!(!document.untried());
}

/// Eggs and Pokémon from Japan do not make a western save Japanese; they only
/// stop settling a name that could be kana.
#[test]
fn the_first_pokemon_settles_only_an_unclear_name() {
    let with = |name: &[u8], language: u8, flags: u8| {
        let mut save = emerald();
        for at in (0..28).map(|sector| sector * 0x1000) {
            let used = match u16le(&save, at + 0xFF4) {
                0 => {
                    put(&mut save, at, name);
                    0xF2C
                }
                1 => {
                    save[at + 0x234] = 1;
                    let mon = at + 0x238;
                    save[mon + 0x12] = language;
                    save[mon + 0x13] = flags;
                    save[mon + 0x54] = 5;
                    put(&mut save, mon + 0x56, &[9, 0, 9, 0]);
                    0xF80
                }
                _ => continue,
            };
            let sum = save[at..at + used]
                .chunks_exact(4)
                .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
            let sum = (sum >> 16).wrapping_add(sum) as u16;
            put(&mut save, at + 0xFF6, &sum.to_le_bytes());
        }
        SaveDocument::open(save).is_ok()
    };
    let (plain, unclear) = ([0xBB, 0xBC, 0xFF], [0x1B, 0x16, 0xFF]);
    for (language, flags, settles) in [(2, 2, true), (5, 2, true), (1, 2, false), (1, 6, false)] {
        assert!(with(&plain, language, flags), "{language} {flags}");
        assert_eq!(
            with(&unclear, language, flags),
            settles,
            "{language} {flags}"
        );
    }
}

/// The Minish Cap keeps a second copy of each file as a header (with the
/// checksum) and its data. Both halves follow an edit, or neither does.
#[test]
fn a_second_copy_is_updated_whole_or_not_at_all() {
    // Bytes are stored reversed in groups of eight.
    let place = |at: usize| at ^ 7;
    let backup = |save: &[u8]| -> Vec<u8> {
        (0x1030..0x1040)
            .chain(0x1080..0x1580)
            .map(|at| save[place(at)])
            .collect()
    };
    let edited = |damage: Option<usize>| {
        let mut save = minish();
        if let Some(at) = damage {
            save[place(at)] ^= 0x40;
        }
        let mut document = open(save.clone()).unwrap();
        document.set("file1.rupees", &number(55)).unwrap();
        (backup(&save), backup(document.working()), document)
    };
    // Both halves matched: the second copy follows and stays valid.
    let (before, after, document) = edited(None);
    assert_ne!(before, after);
    let primary: Vec<u8> = (0x30..0x40)
        .chain(0x80..0x580)
        .map(|at| document.working()[place(at)])
        .collect();
    assert_eq!(after, primary);
    // A header byte outside the checksum, or a data byte, differed: the second
    // copy keeps every byte, so a valid one stays valid.
    for at in [0x1038, 0x1500] {
        let (before, after, _) = edited(Some(at));
        assert_eq!(before, after, "{at:#x}");
    }
    // Repairing follows the same rule.
    for at in [0x1038, 0x1500] {
        let mut save = minish();
        save[place(at)] ^= 0x40;
        let mut fixed = save.clone();
        fixed[place(0x140)] ^= 1;
        games_gba::MINISH_CAP.repair(&save, &mut fixed);
        assert_eq!(backup(&save), backup(&fixed), "{at:#x}");
    }
}

/// A byte typed into the second copy is not corrected there, so everything
/// else has to hold: the main slot, the acceptance, the backup and Undo.
#[test]
fn a_byte_typed_into_a_second_copy_keeps_every_safeguard() {
    let place = |at: usize| at ^ 7;
    // Where the copy follows the main slot, the byte typed there has no effect.
    let mut document = open(minish()).unwrap();
    document.set_byte(place(0x1500), 0x55).unwrap();
    assert!(!document.is_changed() && document.finished().is_err());

    let mut save = minish();
    save[place(0x1038)] ^= 0x40;
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    fs::write(&scene.save, &save).unwrap();
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    let usa = release::chosen(&opened.document, "usa");
    opened.document.identify(usa).unwrap();
    opened.document = open(save.clone()).unwrap();
    opened.document.set_byte(place(0x1500), 0x55).unwrap();
    // Only that byte differs, and the main slot is still valid.
    let working = opened.document.working().to_vec();
    let differs = (0..save.len()).filter(|at| save[*at] != working[*at]);
    assert_eq!(differs.collect::<Vec<_>>(), [place(0x1500)]);
    assert!(
        opened
            .document
            .checksums()
            .iter()
            .all(|sum| sum.stored == sum.expected)
    );
    assert!(opened.document.untried());
    // A byte outside the slots and their copies is still refused.
    assert_eq!(
        opened.document.set_byte(place(0x1800), 1).unwrap_err(),
        EditError::OutsideEditableArea
    );
    let mut prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.refusals().is_empty() && prepared.needs_acceptance());
    assert!(matches!(
        commit::apply(&prepared, &scene.dirs, 1000, &closed),
        Err(commit::CommitError::NotAccepted)
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), save);
    prepared.accept();
    let running = Says(EmulatorQuiescence::Running);
    assert!(commit::apply(&prepared, &scene.dirs, 1000, &running).is_err());
    assert_eq!(fs::read(&scene.save).unwrap(), save);
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    let receipt = &applied.receipt;
    assert_eq!(fs::read(&scene.save).unwrap(), working);
    assert_eq!(
        receipt.post_restore_actual_sha256,
        receipt.post_restore_expected_sha256
    );
    assert!(receipt.backup_snapshot_path.is_some());
    commit::undo(receipt, &closed).unwrap();
    assert_eq!(fs::read(&scene.save).unwrap(), save);
}

// --- Oracle of Ages and Oracle of Seasons -----------------------------------

fn oracle(
    game: &'static definition::Definition,
    marker: &[u8; 8],
    at: usize,
    values: &[(usize, &[u8])],
) -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    put(&mut save, at + 0x12, marker);
    for (offset, bytes) in values {
        put(&mut save, at + offset, bytes);
    }
    let mut save = settle(game, save);
    // The game writes the same file a second time.
    save.copy_within(at + 0x10..at + 0x560, at + 0x1000);
    save
}

fn ages() -> Vec<u8> {
    let values: [(usize, &[u8]); 4] = [
        (0x10A, &[12, 20]),
        (0x110, &[0x05, 0x10]),
        (0x114, &[1]),
        (0xFE, &[1]), // Ember Seeds found
    ];
    oracle(&games_gb::ORACLE_OF_AGES, b"Z21216-0", 0x550, &values)
}

fn seasons() -> Vec<u8> {
    let values: [(usize, &[u8]); 4] = [
        (0x102, &[12, 20]),
        (0x10A, &[0x05, 0x10]),
        (0x10E, &[1]),
        (0xF6, &[1]),
    ];
    oracle(&games_gb::ORACLE_OF_SEASONS, b"Z11216-0", 0, &values)
}

#[test]
fn the_oracle_games_are_told_apart_by_their_markers() {
    for (save, id) in [
        (ages(), "gbc-oracle-of-ages"),
        (seasons(), "gbc-oracle-of-seasons"),
    ] {
        assert_eq!(SaveDocument::open(save).unwrap().info().id, id);
    }
    let mut none = ages();
    none[0x550 + 0x12] = b'X';
    assert!(SaveDocument::open(none).is_err());
}

#[test]
fn an_oracle_edit_is_decimal_summed_and_copied() {
    for (game, save, at, rupees) in [
        (
            &games_gb::ORACLE_OF_AGES,
            ages(),
            0x550usize,
            0x550usize + 0x10D,
        ),
        (&games_gb::ORACLE_OF_SEASONS, seasons(), 0, 0x105),
    ] {
        let id = if at == 0 { "file1" } else { "file2" };
        let mut edited = save.clone();
        game.write(&mut edited, &format!("{id}.rupees"), &number(345))
            .unwrap();
        game.repair(&save, &mut edited);
        assert_eq!(edited[rupees..rupees + 2], [0x45, 0x03]);
        assert_eq!(
            edited[at + 0x10..at + 0x560],
            edited[at + 0x1000..at + 0x1550]
        );
        assert_eq!(game.probe(&edited), Probe::Valid);
        // A second copy that was not the same before is left as it was.
        let mut broken = save.clone();
        broken[at + 0x1300] ^= 1;
        let mut after = broken.clone();
        game.write(&mut after, &format!("{id}.rupees"), &number(345))
            .unwrap();
        game.repair(&broken, &mut after);
        assert_eq!(
            after[at + 0x1000..at + 0x1550],
            broken[at + 0x1000..at + 0x1550]
        );
    }
}

#[test]
fn an_oracle_save_refuses_what_the_game_could_not_have_written() {
    let (game, save) = (&games_gb::ORACLE_OF_AGES, ages());
    let damaged = |at: usize, value: u8| {
        let mut save = save.clone();
        save[0x550 + at] = value;
        let save = settle(game, save);
        matches!(game.probe(&save), Probe::Damaged { .. })
    };
    assert!(damaged(0x10D, 0x0A)); // not a decimal digit
    assert!(damaged(0x10A, 60)); // more energy than hearts
    assert!(damaged(0x110, 0x11)); // more bombs than the bag holds
    assert!(damaged(0x119, 0x21)); // more seeds than the satchel holds
    let fields = game.fields(&save);
    let field = |id: &str| {
        fields
            .iter()
            .find(|f| f.id == format!("file2.{id}"))
            .unwrap()
    };
    assert_eq!(field("ember").kind, FieldKind::Number { min: 0, max: 20 });
    assert_eq!(field("scent").kind, FieldKind::ReadOnly);
    assert_eq!(field("bombs").kind, FieldKind::Number { min: 0, max: 10 });
    // Fewer hearts: the energy follows.
    let mut lower = save.clone();
    lower[0x550 + 0x10A] = 20;
    let lower = settle(game, lower);
    let mut edited = lower.clone();
    game.write(&mut edited, "file2.max-health", &number(12))
        .unwrap();
    assert_eq!(edited[0x550 + 0x10A], 12);
}

#[test]
fn decimal_numbers_keep_their_digits() {
    let mut bytes = [0u8; 4];
    definition::bcd(2).set(&mut bytes, 1, 987);
    assert_eq!(bytes, [0, 0x87, 0x09, 0]);
    assert_eq!(definition::bcd(2).get(&bytes, 1), 987);
    bytes[1] = 0xA0;
    assert!(!definition::bcd(2).digits(&bytes, 1));
}

// --- Donkey Kong Country, Final Fantasy VI, Aria of Sorrow, Link's Awakening -

fn kong() -> Vec<u8> {
    let mut save = vec![0u8; 0x800];
    put(&mut save, 0x2A8 + 0xC, b"ARER");
    save[0x2A8 + 0x2E] = 0x03; // cleared, one bonus room
    save[0x2A8 + 0x16] = 2;
    settle(&games_snes::DONKEY_KONG_COUNTRY, save)
}

fn fantasy() -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    for who in 0..16usize {
        save[0xA00 + who * 0x25] = 0xFF;
    }
    save[0xA00] = 0;
    save[0xA00 + 8] = 4;
    // 77 of capacity, with an equipment bonus in the top bits.
    put(&mut save, 0xA00 + 9, &[40, 0, 77, 0x40, 10, 0, 29, 0]);
    put(&mut save, 0xA00 + 0x260, &[0x88, 0x0E, 0]);
    // The game finds a file by its checksum, so it is written here.
    let sum = save[0xA00..0xA00 + 0x9FE]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    put(&mut save, 0xA00 + 0x9FE, &sum.to_le_bytes());
    save
}

fn aria() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0, b"CASTLEVANIA2-010");
    let at = 0x8F8;
    save[at + 0x2D] = 1;
    save[at + 0x1AC] = 1;
    put(&mut save, at + 0x2E, &[0x40, 1, 80, 0, 0x40, 1, 80, 0]);
    save
}

fn awakening(size: usize, stride: usize) -> Vec<u8> {
    let mut save = vec![0u8; size];
    for file in 0..3 {
        put(&mut save, file * stride + 0x100, &[1, 3, 5, 7, 9]);
    }
    put(&mut save, stride + 0x45F, &[24, 3]);
    save
}

fn sml3() -> Vec<u8> {
    let mut save = vec![0xFF; 0x2000];
    for slot in 0..3 {
        save[slot * 0x40..slot * 0x40 + 0x20].fill(0);
        put(&mut save, slot * 0x40, &[0x19, 0x64, 0x39, 0x57]);
    }
    // File 3: course 7, 20 coins, 38 hearts, 5 lives, Bull Wario, one
    // course cleared.
    put(&mut save, 0x84, &[7, 0, 0, 0x20, 0x38, 0x05, 2, 1, 0, 1]);
    let mut save = settle(&games_gb::SUPER_MARIO_LAND_3, save);
    // The game writes the slot a second time.
    save.copy_within(0x80..0xA0, 0xA0);
    save
}

/// Wario Land II's checksum of `section`, as the game keeps it.
fn wl2_settle(save: &mut [u8]) {
    for section in 0..6 {
        let start = 0x404 + section * 0x200;
        let end = start + if section % 3 == 0 { 0x33 } else { 0x33 + 0x126 };
        let sum = save[start..end]
            .iter()
            .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
        let place = [0, 2, 4, 1, 3, 5][section];
        put(save, 1 + place * 2, &sum.to_be_bytes());
    }
}

/// Sections 1 and 2 hold the newer (count 2, 45 coins in the stage) and the
/// older save (count 1, 12 coins); 4 and 5 are their mirrors.
fn wl2() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    for section in 0..6 {
        put(
            &mut save,
            0x400 + section * 0x200,
            &[0x19, 0x64, 0x05, 0x07],
        );
    }
    for (section, count, coins) in [(1, 2, 0x45), (2, 1, 0x12)] {
        let at = 0x400 + section * 0x200;
        save[at + 7] = count;
        save[at + 0x13] = coins;
    }
    save.copy_within(0x600..0x800, 0xC00);
    save.copy_within(0x800..0xA00, 0xE00);
    wl2_settle(&mut save);
    save
}

fn wl3() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0x380, b"war3");
    put(&mut save, 0x384, &[0, 0, 0, 4, 0x00, 0x02]);
    save.copy_within(0x380..0x3F0, 0xB80);
    let sum = save[0x384..0x3F0]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    put(&mut save, 0x791, &sum.to_be_bytes());
    put(&mut save, 0x793, &sum.to_be_bytes());
    save
}

fn wl4() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0x100, b"AutoSAVE");
    put(&mut save, 0x120, &566u32.to_le_bytes());
    let mut save = settle(&games_gba::WARIO_LAND_4, save);
    save.copy_within(0x100..0x2E0, 0x300);
    save
}

fn johto(game: &'static definition::Definition, money: usize) -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    // "PASS", ended and padded as the game does.
    put(
        &mut save,
        0x200B,
        &[0x8F, 0x80, 0x92, 0x92, 0x50, 0x50, 0x50, 0x50],
    );
    put(&mut save, money, &[0x00, 0x0B, 0xB8]);
    settle(game, save)
}

fn gold() -> Vec<u8> {
    johto(&games_gb::POKEMON_GOLD_SILVER, 0x23DB)
}

fn crystal() -> Vec<u8> {
    johto(&games_gb::POKEMON_CRYSTAL, 0x23DC)
}

/// The SNES game's slots at the start of the Game Boy Advance save.
fn fantasy_advance() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0, &fantasy());
    put(&mut save, 0x1F00, b"FINAL FANTASY VI     ADVANCE    ");
    save
}

/// The definitions added in stage 2, with a save each.
fn stage2() -> Vec<(&'static definition::Definition, Vec<u8>)> {
    vec![
        (&games_gb::ORACLE_OF_AGES, ages()),
        (&games_gb::ORACLE_OF_SEASONS, seasons()),
        (&games_snes::DONKEY_KONG_COUNTRY, kong()),
        (&games_snes::FINAL_FANTASY_VI, fantasy()),
        (&games_gba::ARIA_OF_SORROW, aria()),
        (&games_gb::LINKS_AWAKENING, awakening(0x2000, 0x385)),
        (&games_gb::LINKS_AWAKENING_DX, awakening(0x8000, 0x3AD)),
        (&games_gb::SUPER_MARIO_LAND_3, sml3()),
        (&games_gb::WARIO_LAND_II, wl2()),
        (&games_gb::WARIO_LAND_3, wl3()),
        (&games_gba::WARIO_LAND_4, wl4()),
        (&games_gb::POKEMON_GOLD_SILVER, gold()),
        (&games_gb::POKEMON_CRYSTAL, crystal()),
        (&games_snes::FINAL_FANTASY_VI_ADVANCE, fantasy_advance()),
    ]
}

/// A release may be edited once a save of it was tried in the game; the
/// values no game showed after an edit stay marked.
#[test]
fn stage_2_saves_are_recognised_and_edited_only_where_tried() {
    for (game, save) in stage2() {
        let id = game.info().id;
        let document = SaveDocument::open(save.clone()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(document.info().id, id);
        assert!(!document.fields().is_empty(), "{id}");
        let mut tried = 0;
        for release in document.releases() {
            let standing = opened_as(save.clone(), release.id);
            let editable = release.support != release::Support::Untested;
            assert_eq!(standing.can_edit, editable, "{id}: {}", release.id);
            assert!(standing.values_known, "{id}");
            tried += usize::from(release.support == release::Support::Verified);
        }
        assert!(tried > 0, "{id}");
    }
    let gap = |save: Vec<u8>, field: &str| SaveDocument::open(save).unwrap().gap(field).is_some();
    for (save, seen, unseen) in [
        (ages(), "file2.rupees", "file2.ember"),
        (seasons(), "file1.max-health", "file1.ore"),
        (kong(), "file2p1.ropey-rampage-1", "file2p1.ropey-rampage"),
        (fantasy(), "file2.gil", "file2.0.mp"),
        (aria(), "file2.gold", "file2.mp"),
        (awakening(0x2000, 0x385), "file2.rupees", "file2.pieces"),
        (sml3(), "file3.lives", "file3.coins"),
        (wl3(), "file1.coins", "file1.power"),
        (wl4(), "file1.money", "file1.medals"),
        (gold(), "file1.money", "file1.zephyr"),
        (crystal(), "file1.money", "file1.coins"),
        (fantasy_advance(), "file2.gil", "file2.0.mp"),
    ] {
        assert!(!gap(save.clone(), seen), "{seen}");
        assert!(gap(save, unseen), "{unseen}");
    }
}

#[test]
fn stage_2_fields_round_trip_at_their_limits_and_leave_a_valid_save() {
    for (game, save) in stage2() {
        for field in game.fields(&save) {
            let values: Vec<Value> = match &field.kind {
                FieldKind::Number { min, max } => vec![number(*min), number(*max)],
                FieldKind::Choice(options) => options.iter().map(|o| number(o.0)).collect(),
                FieldKind::Toggle => vec![Value::Toggle(true), Value::Toggle(false)],
                _ => continue,
            };
            for value in values {
                let mut edited = save.clone();
                game.write(&mut edited, &field.id, &value).unwrap();
                game.repair(&save, &mut edited);
                let at = format!("{} {} {value:?}", game.info().id, field.id);
                assert_eq!(game.probe(&edited), Probe::Valid, "{at}");
                let fields = game.fields(&edited);
                let again = fields.iter().find(|f| f.id == field.id).unwrap();
                assert_eq!(again.value, value, "{at}");
                let allowed = game.editable(&save);
                for range in diff::ranges(&save, &edited) {
                    assert!(
                        allowed
                            .iter()
                            .any(|a| a.start <= range.start && range.end <= a.end),
                        "{at}: {range:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn donkey_kong_keeps_the_completion_count_and_the_map_in_step() {
    let game = &games_snes::DONKEY_KONG_COUNTRY;
    let (save, at) = (kong(), 0x2A8usize);
    let set = |id: &str, on: bool| {
        let mut edited = save.clone();
        game.write(&mut edited, &format!("file2p1.{id}"), &Value::Toggle(on))
            .unwrap();
        game.repair(&save, &mut edited);
        assert_eq!(game.probe(&edited), Probe::Valid, "{id}");
        edited
    };
    assert_eq!(set("ropey-rampage-1", true)[at + 0x16], 3);
    // The boss's place on the map follows.
    let boss = set("very-gnawtys-lair", true);
    assert_eq!((boss[at + 0xF8], boss[at + 0x104]), (1, 1));
    // A level taken back does not keep who cleared it.
    let mut diddy = save.clone();
    diddy[at + 0x2E] |= 0x80;
    let diddy = settle(game, diddy);
    let mut undone = diddy.clone();
    game.write(&mut undone, "file2p1.jungle-hijinxs", &Value::Toggle(false))
        .unwrap();
    assert_eq!((undone[at + 0x2E], undone[at + 0x16]), (2, 1));
    // A count the levels do not add up to is not a save the game wrote.
    let mut wrong = save.clone();
    wrong[at + 0x16] = 9;
    assert!(matches!(
        game.probe(&settle(game, wrong)),
        Probe::Damaged { .. }
    ));
}

#[test]
fn final_fantasy_keeps_the_equipment_bonus_and_never_guesses_by_checksum() {
    let game = &games_snes::FINAL_FANTASY_VI;
    let save = fantasy();
    let mut edited = save.clone();
    game.write(&mut edited, "file2.0.max-hp", &number(30))
        .unwrap();
    // Capacity 30 with its bonus bits kept; HP now cannot stay above it.
    assert_eq!(edited[0xA00 + 9..0xA00 + 13], [30, 0, 30, 0x40]);
    // One member only: the empty records and the guests are not offered.
    assert!(game.fields(&save).iter().all(|f| !f.id.contains(".1.")));
    // A wounded member's HP is not given back by editing (the game showed
    // HP 99 beside "Wounded" when it was).
    let mut wounded = save.clone();
    put(&mut wounded, 0xA00 + 9, &[0, 0]);
    wounded[0xA00 + 0x14] = 0x80;
    let fields = game.fields(&wounded);
    let hp = fields.iter().find(|f| f.id == "file2.0.hp").unwrap();
    assert_eq!(hp.kind, FieldKind::ReadOnly);
    // Wounded with HP left is not something the game writes.
    let mut both = save.clone();
    both[0xA00 + 0x14] = 0x80;
    let sum = both[0xA00..0xA00 + 0x9FE]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    put(&mut both, 0xA00 + 0x9FE, &sum.to_le_bytes());
    assert!(matches!(game.probe(&both), Probe::Damaged { .. }));
    // A wrong checksum is not this game's, because nothing else names it.
    let mut broken = save.clone();
    broken[0xA00 + 0x300] = 1;
    assert_eq!(game.probe(&broken), Probe::No);
}

#[test]
fn saves_without_a_checksum_must_agree_with_themselves() {
    let damaged = |game: &definition::Definition, mut save: Vec<u8>, at: usize, value: u8| {
        save[at] = value;
        matches!(game.probe(&save), Probe::Damaged { .. })
    };
    let game = &games_gba::ARIA_OF_SORROW;
    assert!(damaged(game, aria(), 0x8F8 + 0x44, 5)); // gold, not its preview
    assert!(damaged(game, aria(), 0x8F8 + 0x1AC, 2)); // level, not its preview
    assert!(damaged(game, aria(), 0x8F8 + 0x2F, 9)); // more HP than capacity
    let mut edited = aria();
    game.write(&mut edited, "file2.gold", &number(777)).unwrap();
    assert_eq!(edited[0x8F8 + 0x44..0x8F8 + 0x46], [9, 3]);
    assert_eq!(edited[0x8F8 + 0x1B4..0x8F8 + 0x1B6], [9, 3]);
    assert!(SaveDocument::open(vec![0u8; 0x8000]).is_err());

    let (game, save) = (&games_gb::LINKS_AWAKENING, awakening(0x2000, 0x385));
    assert!(damaged(game, save.clone(), 0x385 + 0x463, 0x0A)); // not a digit
    assert!(damaged(game, save.clone(), 0x385 + 0x45F, 25)); // above the hearts
    let mut edited = save.clone();
    game.write(&mut edited, "file2.rupees", &number(345))
        .unwrap();
    assert_eq!(edited[0x385 + 0x462..0x385 + 0x464], [3, 0x45]);
    game.write(&mut edited, "file2.hearts", &number(14))
        .unwrap();
    game.write(&mut edited, "file2.health", &number(112))
        .unwrap();
    game.write(&mut edited, "file2.hearts", &number(3)).unwrap();
    assert_eq!(edited[0x385 + 0x45F], 24);
    // One marker is missing: not this game.
    let mut other = save;
    other[0x100] = 9;
    assert_eq!(game.probe(&other), Probe::No);
}

// --- The shared rules of the definition engine -------------------------------

#[test]
fn the_shared_checksum_algorithms_give_known_values() {
    use definition::Algorithm;
    let bytes = [0x01, 0x02, 0xFF, 0xFF];
    assert_eq!(Algorithm::Bytes16 { start: 0 }.of(&bytes), [0x01, 0x02]);
    assert_eq!(Algorithm::Bytes16 { start: 1 }.of(&bytes), [0x02, 0x02]);
    // 0x0201 + 0xFFFF wraps to 0x0200.
    assert_eq!(Algorithm::Words16.of(&bytes), [0x00, 0x02]);
    // Sum 0x0200 above, 0x0201 ^ 0xFFFF = 0xFDFE below.
    assert_eq!(Algorithm::AddXor32.of(&bytes), [0xFE, 0xFD, 0x00, 0x02]);
}

#[test]
fn a_slot_rule_finds_used_slots_only_where_every_marker_is() {
    use definition::{SlotRule, U8};
    let rule = SlotRule::files(3, 0x10, (0, 0x10))
        .file_marker(0x30, b"OK")
        .every(0, b"M")
        .used(1, U8);
    let mut view = vec![0u8; 0x40];
    for base in [0, 0x10, 0x20] {
        view[base] = b'M';
    }
    view[0x11] = 1;
    put(&mut view, 0x30, b"OK");
    let found = definition::Slots::Rule(rule).find(&view);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].key.as_str(), found[0].range.clone()),
        ("file2", 0x10..0x20)
    );
    // One place without the marker: not this game at all.
    view[0x20] = 0;
    let rule = SlotRule::files(3, 0x10, (0, 0x10)).every(0, b"M");
    assert!(definition::Slots::Rule(rule).find(&view).is_empty());
}

#[test]
fn a_release_names_its_regions_by_its_catalogue_name() {
    use release::{Region::*, regions_of};
    assert_eq!(
        regions_of("Donkey Kong Country (USA, Europe) (Rev 2)"),
        [Usa, Europe]
    );
    assert_eq!(
        regions_of("Legend of Zelda, The - Link's Awakening DX (Germany) (SGB Enhanced)"),
        [Europe]
    );
    assert_eq!(
        regions_of("Legend of Zelda, The - Oracle of Ages (USA, Australia)"),
        [Usa]
    );
    assert_eq!(
        regions_of("Wario Land 3 (World) (En,Ja)"),
        [Usa, Europe, Japan]
    );
    // A language list is not a region.
    assert_eq!(
        regions_of("Castlevania - Aria of Sorrow (Europe) (En,Fr,De)"),
        [Europe]
    );
    assert!(regions_of("Final Fantasy III (Beta)").is_empty());
}

/// Every Stage 2 game is edited from USA and European saves alike, or says
/// it never came out in that region.
#[test]
fn stage_2_games_cover_usa_and_europe() {
    use release::{Coverage, Region};
    let coverage = release::coverage();
    for (game, _) in stage2() {
        let id = game.info().id;
        let (_, regions) = coverage.iter().find(|(info, _)| info.id == id).unwrap();
        for (region, standing) in regions {
            let world = matches!(id, "gb-wario-land-super-mario-land-3" | "gbc-wario-land-3");
            match (id, region) {
                ("snes-final-fantasy-vi", Region::Europe) => {
                    assert_eq!(*standing, Coverage::NotReleased)
                }
                ("gba-final-fantasy-vi-advance", Region::Usa) => {
                    assert_eq!(*standing, Coverage::Listed(release::Support::SameLayout))
                }
                (_, Region::Japan) if world => assert_eq!(
                    *standing,
                    Coverage::Listed(release::Support::Verified),
                    "{id}: one World release"
                ),
                (_, Region::Usa | Region::Europe) => assert_eq!(
                    *standing,
                    Coverage::Listed(release::Support::Verified),
                    "{id} {region:?}"
                ),
                (_, Region::Japan) => assert!(
                    !matches!(standing, Coverage::Listed(release::Support::Verified)),
                    "{id}: Japan was not tried in the game"
                ),
            }
        }
    }
}

#[test]
fn wario_land_ii_edits_the_newest_save_and_only_the_copies_alike_with_it() {
    let game = &games_gb::WARIO_LAND_II;
    let save = wl2();
    let fields = game.fields(&save);
    let coins = fields.iter().find(|f| f.id == "save.stage-coins").unwrap();
    assert_eq!(coins.value, number(45));
    let mut edited = save.clone();
    game.write(&mut edited, "save.stage-coins", &number(999))
        .unwrap();
    game.repair(&save, &mut edited);
    assert_eq!(game.probe(&edited), Probe::Valid);
    // The newest save and its mirror changed; the older save and its mirror
    // did not.
    assert_eq!(edited[0x600..0x800], edited[0xC00..0xE00]);
    assert_eq!(edited[0x612..0x614], [0x09, 0x99]);
    assert_eq!(edited[0x800..0xA00], save[0x800..0xA00]);
    assert_eq!(edited[0xE00..0x1000], save[0xE00..0x1000]);
    let mut settled = edited.clone();
    wl2_settle(&mut settled);
    assert_eq!(settled, edited, "every checksum the game reads is right");
    // A twin the game left alike follows too.
    let mut tie = save.clone();
    tie.copy_within(0x600..0x800, 0x800);
    tie.copy_within(0x600..0x800, 0xE00);
    wl2_settle(&mut tie);
    let mut edited = tie.clone();
    game.write(&mut edited, "save.stage-coins", &number(7))
        .unwrap();
    game.repair(&tie, &mut edited);
    for at in [0x800, 0xC00, 0xE00] {
        assert_eq!(edited[at..at + 0x200], edited[0x600..0x800], "{at:#x}");
    }
    // A file never saved to (count 0) is not a save.
    let mut blank = save.clone();
    for section in 0..6 {
        blank[0x404 + section * 0x200..0x408 + section * 0x200].fill(0);
    }
    wl2_settle(&mut blank);
    assert_eq!(game.probe(&blank), Probe::No);
}

#[test]
fn shared_checksum_rules_cover_tables_gaps_and_inverted_sums() {
    use definition::Algorithm::*;
    assert_eq!(Bytes8.of(&[0xF0, 0x20]), [0x10]);
    assert_eq!(
        Words32 {
            start: u32::MAX,
            invert: false
        }
        .of(&[2, 0, 0, 0]),
        1u32.to_le_bytes()
    );
    assert_eq!(
        Words32 {
            start: u32::MAX,
            invert: true
        }
        .of(&[2, 0, 0, 0]),
        (!1u32).to_le_bytes()
    );
    // Super Mario Land 3 keeps each slot's checksum in a table at 0xC0.
    let save = sml3();
    let sum = save[0x80..0xA0]
        .iter()
        .fold(0u8, |sum, b| sum.wrapping_add(*b));
    assert_eq!(save[0xC2], sum);
    // Wario Land 4 leaves both of its checksums out of what they cover.
    let save = wl4();
    let mut words = save[0x100..0x2E0].to_vec();
    words[0x10..0x18].fill(0);
    let sum = words
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .fold(u32::MAX, u32::wrapping_add);
    assert_eq!(save[0x110..0x114], sum.to_le_bytes());
    assert_eq!(save[0x114..0x118], (!sum).to_le_bytes());
}

#[test]
fn a_japanese_pokemon_save_is_not_read_as_crystal() {
    // Japanese Gold keeps a shorter name and another after it, where the
    // other releases pad the name.
    let mut save = crystal();
    put(
        &mut save,
        0x200B,
        &[0x2A, 0xB3, 0xB6, 0xB8, 0x50, 0x50, 0xB5, 0xB6, 0xB1],
    );
    let sum = save[0x2009..0x2B83]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    put(&mut save, 0x2D0D, &sum.to_le_bytes());
    assert!(!matches!(
        games_gb::POKEMON_CRYSTAL.probe(&save),
        Probe::Valid
    ));
    // Gold and Crystal are told apart by where their checksums are.
    assert_eq!(
        SaveDocument::open(gold()).unwrap().info().id,
        "gbc-pokemon-gold-silver"
    );
    assert_eq!(
        SaveDocument::open(crystal()).unwrap().info().id,
        "gbc-pokemon-crystal"
    );
    // The SNES Final Fantasy VI never takes a Game Boy Advance save.
    assert_eq!(
        SaveDocument::open(fantasy_advance()).unwrap().info().id,
        "gba-final-fantasy-vi-advance"
    );
}

/// A save whose second copy is older than the main save: an edit leaves the
/// copy alone, keeps both checksums right, and is not refused even when it
/// makes the two alike again.
#[test]
fn wario_land_3_and_4_leave_an_older_copy_alone() {
    let mut save = wl3();
    put(&mut save, 0xB88, &[0x00, 0x05]);
    let sum = save[0xB84..0xBF0]
        .iter()
        .fold(0u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
    put(&mut save, 0x793, &sum.to_be_bytes());
    let game = &games_gb::WARIO_LAND_3;
    assert_eq!(game.probe(&save), Probe::Valid);
    let mut edited = save.clone();
    game.write(&mut edited, "file1.coins", &number(7)).unwrap();
    game.repair(&save, &mut edited);
    assert_eq!(game.probe(&edited), Probe::Valid);
    assert_eq!(edited[0x800..0x1000], save[0x800..0x1000]);
    // The edit that makes the main save the copy's twin is still allowed.
    let mut document = open(save.clone()).unwrap();
    document.set("file1.coins", &number(5)).unwrap();

    let mut save = wl4();
    put(&mut save, 0x320, &100u32.to_le_bytes());
    let save = settle(&games_gba::WARIO_LAND_4, save);
    let copy = save[0x300..0x4E0].to_vec();
    let game = &games_gba::WARIO_LAND_4;
    let mut edited = save.clone();
    game.write(&mut edited, "file1.money", &number(4321))
        .unwrap();
    game.repair(&save, &mut edited);
    assert_eq!(game.probe(&edited), Probe::Valid);
    assert_eq!(edited[0x300..0x4E0], copy[..]);
}

#[test]
fn wario_land_ii_picks_the_newest_section_that_the_game_would_load() {
    let game = &games_gb::WARIO_LAND_II;
    let coins = |save: &[u8]| {
        let fields = game.fields(save);
        fields
            .iter()
            .find(|f| f.id == "save.stage-coins")
            .unwrap()
            .value
            .clone()
    };
    let edit = |save: &[u8], value: u64| {
        let mut edited = save.to_vec();
        game.write(&mut edited, "save.stage-coins", &number(value))
            .unwrap();
        game.repair(save, &mut edited);
        assert_eq!(game.probe(&edited), Probe::Valid);
        let mut settled = edited.clone();
        wl2_settle(&mut settled);
        assert_eq!(settled, edited, "every checksum the game reads is right");
        edited
    };
    // A mirror that is newer than its kin is the save, and only it changes.
    let mut save = wl2();
    save[0xE00 + 7] = 9;
    wl2_settle(&mut save);
    assert_eq!(coins(&save), number(12));
    let edited = edit(&save, 77);
    assert_eq!(edited[0x400..0xE00], save[0x400..0xE00]);
    // A count of FFFFFFFF is not a save: its mirror is read, and the section
    // itself, no longer alike, is left alone.
    let mut save = wl2();
    save[0x604..0x608].fill(0xFF);
    wl2_settle(&mut save);
    assert_eq!(coins(&save), number(45));
    let edited = edit(&save, 77);
    assert_eq!(edited[0x600..0x800], save[0x600..0x800]);
    assert_eq!(edited[0xC13], 0x77);
    // Mirrors never written stay so.
    let mut save = wl2();
    save[0xC00..0x1000].fill(0);
    wl2_settle(&mut save);
    let edited = edit(&save, 77);
    assert_eq!(edited[0xC00..0x1000], save[0xC00..0x1000]);
    // A second edit in a row behaves as the first.
    let once = edit(&wl2(), 300);
    let twice = edit(&once, 301);
    assert_eq!(twice[0x600..0x800], twice[0xC00..0xE00]);
    assert_eq!(coins(&twice), number(301));
}

/// Emulators that keep the cartridge clock after the save (VBA, mGBA and
/// others): the game's bytes are edited and the clock is kept byte for byte.
#[test]
fn a_pokemon_save_with_the_clock_after_it_keeps_the_clock() {
    for (save, id) in [
        (gold(), "gbc-pokemon-gold-silver"),
        (crystal(), "gbc-pokemon-crystal"),
    ] {
        for extra in [0x2C, 0x30] {
            let clock: Vec<u8> = (0..extra).map(|n| (n * 7 + 3) as u8).collect();
            let mut file = save.clone();
            file.extend_from_slice(&clock);
            let mut document = open(file.clone()).unwrap();
            assert_eq!(document.info().id, id);
            document.set("file1.money", &number(123_456)).unwrap();
            let edited = document.finished().unwrap().to_vec();
            assert_eq!(edited.len(), file.len(), "{id} {extra:#x}");
            assert_eq!(edited[0x8000..], clock[..], "{id} {extra:#x}");
            assert_eq!(
                edited[..0x8000],
                {
                    let mut plain = open(save.clone()).unwrap();
                    plain.set("file1.money", &number(123_456)).unwrap();
                    plain.finished().unwrap().to_vec()
                }[..]
            );
            // The clock is not the editor's to change.
            let mut document = open(file).unwrap();
            assert!(
                document.set_byte(0x8000 + 4, 0xAB).is_err(),
                "{id} {extra:#x}"
            );
        }
        // Data of a length no emulator is known to write is not guessed at.
        let mut file = save.clone();
        file.extend_from_slice(&[0; 0x10]);
        assert!(SaveDocument::open(file).is_err(), "{id}");
    }
}

#[test]
fn a_working_copy_is_replaced_and_undone_and_the_original_is_never_touched() {
    // Owner 2026-12-22: a save on a drive EmuWiz cannot watch is copied to
    // this computer; the Save Editor then works on the copy under the normal
    // rules, and the save the game uses stays exactly as it was.
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let original_bytes = fs::read(&scene.save).unwrap();
    let local = tempfile::tempdir().unwrap();
    let copy_path = local.path().join("Some Game.srm");
    fs::write(&copy_path, &original_bytes).unwrap();
    let copy = crate::save_storage_guard::WorkingCopy {
        original: scene.save.clone(),
        copy: copy_path.clone(),
        sha256: String::new(),
        bytes: original_bytes.len() as u64,
        made_unix_seconds: 1,
    };
    let mut opened = commit::read(&copy_path).unwrap();
    opened.document = open(opened.document.original().to_vec()).unwrap();
    opened.document.set("file.0.rupees", &number(321)).unwrap();
    // Without the record the copy is not a save EmuWiz can replace.
    assert!(matches!(
        commit::prepare(&opened, &found, &scene.dirs, &closed),
        Err(commit::CommitError::NotARetroArchSave)
    ));
    // A record for another file is never used for this one.
    let elsewhere = crate::save_storage_guard::WorkingCopy {
        copy: local.path().join("other.srm"),
        ..copy.clone()
    };
    assert!(matches!(
        commit::prepare_for(&opened, &found, Some(&elsewhere), &scene.dirs, &closed),
        Err(commit::CommitError::NotARetroArchSave)
    ));
    let prepared = commit::prepare_for(&opened, &found, Some(&copy), &scene.dirs, &closed).unwrap();
    assert!(prepared.refusals().is_empty());
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    drop(prepared);
    assert_eq!(fs::read(&copy_path).unwrap(), opened.document.working());
    assert_eq!(
        fs::read(&scene.save).unwrap(),
        original_bytes,
        "original untouched"
    );
    let receipt = commit::undoable(&copy_path, &scene.dirs).unwrap();
    assert_eq!(receipt.transaction_id, applied.receipt.transaction_id);
    assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
    commit::undo(&receipt, &closed).unwrap();
    assert_eq!(fs::read(&copy_path).unwrap(), original_bytes);
    assert_eq!(
        fs::read(&scene.save).unwrap(),
        original_bytes,
        "original untouched"
    );
}

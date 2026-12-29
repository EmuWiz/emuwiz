use super::*;
use std::io::Write;

const CRC: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);

/// Synthetic bytes of this size and CRC32; no real ROM is in these tests.
fn with_crc(size: u64, wanted: u32, seed: u8) -> Vec<u8> {
    let table: Vec<u32> = (0..256u32)
        .map(|n| (0..8).fold(n, |c, _| (c >> 1) ^ (0xedb8_8320 * (c & 1))))
        .collect();
    let mut bytes = vec![seed; size as usize - 4];
    let mut state = CRC.checksum(&bytes) ^ u32::MAX;
    let mut want = wanted ^ u32::MAX;
    let mut steps = [0usize; 4];
    for step in steps.iter_mut().rev() {
        *step = table.iter().position(|t| t >> 24 == want >> 24).unwrap();
        want = (want ^ table[*step]) << 8;
    }
    for step in steps {
        bytes.push((state as u8) ^ step as u8);
        state = table[step] ^ (state >> 8);
    }
    assert_eq!(CRC.checksum(&bytes), wanted);
    bytes
}

fn zip(path: &Path, members: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, bytes) in members {
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file(*name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn a_kickstart_is_known_by_its_checksum_and_never_by_its_name() {
    let temp = tempfile::tempdir().unwrap();
    let at = |name: &str| temp.path().join(name);
    let rom = with_crc(256 * 1024, 0xc4f0_f55f, 0);
    zip(&at("anything.ZIP"), &[("a.bin", &rom)]);
    let found = recognise(&at("anything.ZIP")).unwrap();
    assert_eq!(found.name, "Kickstart 1.3 (A500, A2000)");
    assert_eq!(found.read_whole().unwrap(), rom);
    // The name alone, another file beside it, or a loose file: not one.
    zip(&at("Kickstart 1.3.zip"), &[("kick13.rom", b"not it")]);
    assert_eq!(recognise(&at("Kickstart 1.3.zip")), None);
    zip(&at("with.zip"), &[("a.rom", &rom), ("game.adf", b"game")]);
    assert_eq!(recognise(&at("with.zip")), None);
    std::fs::write(at("kick13.rom"), &rom).unwrap();
    assert_eq!(recognise(&at("kick13.rom")), None);
    // Changed since it was recognised: no bytes are handed out.
    zip(&at("anything.ZIP"), &[("a.bin", b"changed")]);
    assert!(found.read_whole().unwrap_err().contains("it has changed"));
}

#[test]
fn a_kickstart_kept_as_two_chips_is_joined_and_checked() {
    assert_eq!(join(&[1, 2, 3, 4], &[5, 6, 7, 8]), [2, 1, 6, 5, 4, 3, 8, 7]);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("a1200.zip");
    let first = with_crc(256 * 1024, 0x08db_f275, 1);
    let second = with_crc(256 * 1024, 0x16c0_7bf8, 2);
    // Whatever order the ZIP has them in.
    zip(&path, &[("b.rom", &second), ("a.rom", &first)]);
    let mut found = recognise(&path).unwrap();
    assert_eq!(found.name, "Kickstart 3.1 (A1200)");
    assert_eq!(found.crc32, Some(0x1483_a091));
    // Right chips by CRC, but together not the real ROM: refused.
    let error = found.read_whole().unwrap_err();
    assert!(error.contains("not the known ROM"), "{error}");
    let whole = join(&first, &second);
    found.crc32 = Some(CRC.checksum(&whole));
    assert_eq!(found.read_whole().unwrap(), whole);
    // Half of it is not a system ROM.
    zip(&path, &[("a.rom", &first)]);
    assert_eq!(recognise(&path), None);
}

#[test]
fn every_known_rom_is_listed_once_and_has_its_chips() {
    let mut chips: Vec<u32> = KNOWN
        .iter()
        .flat_map(|known| known.chips)
        .copied()
        .collect();
    assert_eq!(chips.len(), 37);
    chips.sort_unstable();
    chips.dedup();
    assert_eq!(chips.len(), 37, "no chip belongs to two of them");
    for known in KNOWN {
        assert!(matches!(known.chips.len(), 1 | 2), "{}", known.name);
        assert!(known.size * known.chips.len() as u64 <= MAX_ZIP_BYTES / 2);
    }
}

#[test]
fn a_scan_counts_a_kickstart_neither_as_a_game_nor_as_skipped() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("Amiga");
    std::fs::create_dir_all(&source).unwrap();
    let rom = with_crc(256 * 1024, 0xa6ce_1636, 3);
    zip(&source.join("kick.zip"), &[("kick.rom", &rom)]);
    std::fs::write(source.join("other.xyz"), b"nothing").unwrap();
    // Named for a Kickstart, but a game: the contents decide.
    zip(&source.join("Kick Off.zip"), &[("kick.adf", b"a game")]);
    let config = crate::Config {
        configured_source_roots: Some(vec![source.clone()]),
        source_folders: vec![source.clone()],
        mount_root: temp.path().join("mount"),
        ratarmount_bin: String::new(),
        master_rom_root: None,
    };
    let mut database = crate::Database::open_or_create(temp.path().join("db.sqlite3")).unwrap();
    // The second scan has the first one's notes to go by.
    for _ in 0..2 {
        let summary = crate::scan_and_persist(&mut database, &config, "test").unwrap();
        assert_eq!(summary.amiga_system_roms, 1);
        assert_eq!(summary.counts.archives_seen, 1);
        assert_eq!(summary.counts.skipped_unsupported_extension, 1);
        let skipped: Vec<_> = summary.skipped_files.iter().map(|one| &one.path).collect();
        assert_eq!(skipped, [&source.join("other.xyz")]);
        let attention = summary.ingestion_skipped.iter();
        assert!(
            attention
                .clone()
                .all(|item| !item.path.ends_with("kick.zip"))
        );
        let roms = database.amiga_system_roms().unwrap();
        let roms: Vec<_> = roms.iter().map(|rom| (rom.name, &rom.path)).collect();
        let kick = source.join("kick.zip");
        assert_eq!(roms, [("Kickstart 1.2 (A500, A2000)", &kick)]);
    }
    // Gone since the scan: not offered.
    std::fs::remove_file(source.join("kick.zip")).unwrap();
    assert!(database.amiga_system_roms().unwrap().is_empty());
}

#[test]
fn a_rom_is_written_whole_into_the_given_folder_and_the_zip_is_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let rom = with_crc(256 * 1024, 0xa6ce_1636, 3);
    let path = temp.path().join("kick.zip");
    zip(&path, &[("kick.rom", &rom)]);
    let before = std::fs::read(&path).unwrap();
    let found = recognise(&path).unwrap();
    let folder = temp.path().join("out");
    let written = found.write_into(&folder).unwrap();
    assert_eq!(written, folder.join("a6ce1636.rom"));
    assert_eq!(std::fs::read(&written).unwrap(), rom);
    // Again: the same file, nothing else left behind.
    assert_eq!(found.write_into(&folder).unwrap(), written);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

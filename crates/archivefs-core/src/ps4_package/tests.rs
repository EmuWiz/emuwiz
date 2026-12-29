use super::*;
use std::path::PathBuf;

/// A made-up `param.sfo`: texts, and one number.
fn sfo(texts: &[(&str, &str)], system: u32) -> Vec<u8> {
    let mut keys = Vec::new();
    let mut data = Vec::new();
    let mut index = Vec::new();
    let mut add = |key: &str, format: u16, value: &[u8]| {
        index.extend_from_slice(&(keys.len() as u16).to_le_bytes());
        index.extend_from_slice(&format.to_le_bytes());
        for number in [value.len(), value.len(), data.len()] {
            index.extend_from_slice(&(number as u32).to_le_bytes());
        }
        keys.extend_from_slice(key.as_bytes());
        keys.push(0);
        data.extend_from_slice(value);
    };
    for (key, value) in texts {
        add(key, 0x0204, format!("{value}\0").as_bytes());
    }
    add("SYSTEM_VER", 0x0404, &system.to_le_bytes());
    let count = texts.len() + 1;
    let key_start = 20 + 16 * count;
    let mut out = b"\0PSF\x01\x01\0\0".to_vec();
    for number in [key_start, key_start + keys.len(), count] {
        out.extend_from_slice(&(number as u32).to_le_bytes());
    }
    out.extend(index);
    out.extend(keys);
    out.extend(data);
    out
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nmade up";
const IMAGE_AT: usize = 0x4000;

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// A made-up package: header, entry table, `param.sfo`, picture, game data.
fn package() -> Vec<u8> {
    let sfo = sfo(
        &[
            ("TITLE_ID", "CUSA00001"),
            ("TITLE", "Star Miner"),
            ("APP_VER", "01.02"),
        ],
        0x0505_0001,
    );
    let mut bytes = vec![0_u8; 0x4800];
    put(&mut bytes, 0, b"\x7fCNT");
    put(&mut bytes, 0x10, &2_u32.to_be_bytes());
    put(&mut bytes, 0x18, &0x2000_u32.to_be_bytes());
    put(&mut bytes, 0x20, &0x2000_u64.to_be_bytes());
    put(&mut bytes, 0x28, &0x1000_u64.to_be_bytes());
    put(&mut bytes, 0x40, b"UP0001-CUSA00001_00-STARMINER0000001");
    put(&mut bytes, 0x74, &0x1A_u32.to_be_bytes());
    put(&mut bytes, 0x410, &(IMAGE_AT as u64).to_be_bytes());
    put(&mut bytes, 0x418, &0x800_u64.to_be_bytes());
    for (row, (id, at, data)) in [(PARAM_SFO, 0x2100_u32, &sfo[..]), (ICON0_PNG, 0x2800, PNG)]
        .into_iter()
        .enumerate()
    {
        let entry = 0x2000 + row * ENTRY;
        put(&mut bytes, entry, &id.to_be_bytes());
        put(&mut bytes, entry + 16, &at.to_be_bytes());
        put(&mut bytes, entry + 20, &(data.len() as u32).to_be_bytes());
        put(&mut bytes, at as usize, data);
    }
    bytes[IMAGE_AT..].fill(0x5A);
    let body = Sha256::digest(&bytes[0x2000..0x3000]);
    put(&mut bytes, 0x160, &body);
    let image = Sha256::digest(&bytes[IMAGE_AT..]);
    put(&mut bytes, 0x440, &image);
    seal(&mut bytes);
    bytes
}

fn seal(bytes: &mut [u8]) {
    let header = Sha256::digest(&bytes[..HEADER_DIGEST]);
    put(bytes, HEADER_DIGEST, &header);
}

struct Bench(tempfile::TempDir);

impl Bench {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn write(&self, bytes: &[u8]) -> PathBuf {
        let path = self.0.path().canonicalize().unwrap().join("Star Miner.pkg");
        std::fs::write(&path, bytes).unwrap();
        path
    }
    fn check(&self, bytes: &[u8]) -> Result<PackageCheck, String> {
        check(&self.write(bytes), &AtomicBool::new(false), &mut |_, _| {})
    }
}

#[test]
fn a_package_names_its_game_version_and_picture() {
    let bench = Bench::new();
    let facts = read_facts(&bench.write(&package())).unwrap();
    assert_eq!(facts.kind, PackageKind::Game);
    assert_eq!(facts.title.as_deref(), Some("Star Miner"));
    assert_eq!(facts.title_id.as_deref(), Some("CUSA00001"));
    assert_eq!(facts.version.as_deref(), Some("01.02"));
    assert_eq!(facts.needs_system.as_deref(), Some("5.05"));
    assert_eq!(facts.artwork.as_deref(), Some(PNG));
    assert_eq!(
        facts.content_id.as_deref(),
        Some("UP0001-CUSA00001_00-STARMINER0000001")
    );
    assert_eq!(system_version(0x1150_0001).as_deref(), Some("11.50"));
}

#[test]
fn an_entry_that_is_encrypted_or_outside_the_file_is_left_out() {
    let bench = Bench::new();
    let mut hidden = package();
    put(&mut hidden, 0x2000 + 8, &0x8000_0000_u32.to_be_bytes());
    put(
        &mut hidden,
        0x2000 + ENTRY + 16,
        &0x00FF_FFFF_u32.to_be_bytes(),
    );
    let facts = read_facts(&bench.write(&hidden)).unwrap();
    assert_eq!((facts.title, facts.artwork), (None, None));
    assert!(facts.content_id.is_some());
    // A count that cannot be: nothing is read for it.
    let mut many = package();
    put(&mut many, 0x10, &u32::MAX.to_be_bytes());
    assert_eq!(read_facts(&bench.write(&many)).unwrap().title, None);
    assert!(read_facts(&bench.write(b"\x7fCNT")).is_err());
    assert!(read_facts(&bench.write(&[0; 0x2000])).is_err());
}

#[test]
fn damage_is_found_in_every_part_and_nothing_is_said_without_a_checksum() {
    let bench = Bench::new();
    let good = package();
    assert_eq!(bench.check(&good), Ok(PackageCheck::NoDamage));
    for (at, part) in [
        (0x70, HEADER_PART),
        (0x2801, INFORMATION),
        (IMAGE_AT + 0x7FF, GAME_DATA),
    ] {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        assert_eq!(bench.check(&bytes), Ok(PackageCheck::Damaged(part)));
    }
    let cut = bench.check(&good[..0x4400]);
    let expected = PackageCheck::CutShort {
        stated: 0x4800,
        found: 0x4400,
    };
    assert_eq!(cut, Ok(expected));
    let mut silent = good.clone();
    silent[0x440..0x460].fill(0);
    seal(&mut silent);
    assert_eq!(
        bench.check(&silent),
        Ok(PackageCheck::NotAllStated(vec![GAME_DATA]))
    );
}

#[test]
fn the_check_counts_what_it_reads_changes_nothing_and_can_be_stopped() {
    let bench = Bench::new();
    let path = bench.write(&package());
    let mut last = (0, 0);
    check(&path, &AtomicBool::new(false), &mut |done, total| {
        last = (done, total)
    })
    .unwrap();
    assert_eq!(last, (0xFE0 + 0x1000 + 0x800, 0xFE0 + 0x1000 + 0x800));
    assert_eq!(std::fs::read(&path).unwrap(), package());
    let stopped = check(&path, &AtomicBool::new(true), &mut |_, _| {});
    assert!(stopped.unwrap_err().contains("stopped"));
}

#[test]
fn an_extracted_game_with_empty_program_files_is_incomplete() {
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("CUSA00001");
    std::fs::create_dir_all(game.join("sce_sys")).unwrap();
    std::fs::create_dir(game.join("sce_module")).unwrap();
    let named = |category: &str| {
        let bytes = sfo(&[("TITLE_ID", "CUSA00001"), ("CATEGORY", category)], 0);
        std::fs::write(game.join("sce_sys/param.sfo"), bytes).unwrap();
    };
    named("gd");
    std::fs::write(game.join("eboot.bin"), b"x").unwrap();
    std::fs::write(game.join("sce_module/libc.prx"), b"x").unwrap();
    assert_eq!(missing_game_files(&game), Some(Vec::new()));
    std::fs::write(game.join("sce_module/libc.prx"), b"").unwrap();
    std::fs::remove_file(game.join("eboot.bin")).unwrap();
    let missing = missing_game_files(&game).unwrap();
    assert!(missing[0].starts_with("eboot.bin"), "{missing:?}");
    assert!(missing[1].starts_with("1 empty file in"), "{missing:?}");
    // An update rightly lacks them.
    named("gp");
    assert_eq!(missing_game_files(&game), None);
    // An empty param.sfo in a folder named as a PS4 game.
    std::fs::write(game.join("sce_sys/param.sfo"), b"").unwrap();
    assert!(missing_game_files(&game).unwrap()[0].starts_with("sce_sys/param.sfo"));
    let other = temp.path().join("PCSE00001");
    std::fs::rename(&game, &other).unwrap();
    assert_eq!(missing_game_files(&other), None);
}

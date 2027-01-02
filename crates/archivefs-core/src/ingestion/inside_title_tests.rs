//! What one Amiga hard-disk image says about itself. Made-up images only.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::*;
use crate::ingestion::whdload_hdf_fixture::{flat_whdload_hdf, named_whdload_slave};

/// Where a made-up image keeps its slave's bytes, its slave's file header and
/// its top folder (see `flat_whdload_hdf`).
const SLAVE_BLOCK: usize = 11 * 512;
const SLAVE: usize = SLAVE_BLOCK + 24;
const SLAVE_HEADER: usize = 10 * 512;
/// A slave's code begins after the 32 bytes of its hunk header.
const CODE: usize = 32;

fn read(path: &Path) -> InsideRead {
    read_inside_title(path, &AtomicBool::new(false))
}

fn image(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn title(read: InsideRead) -> InsideTitle {
    match read {
        InsideRead::Title(title) => *title,
        other => panic!("no title: {other:?}"),
    }
}

/// Puts the checksum of one block right after a change to it.
fn seal(image: &mut [u8], block: usize) {
    let block = &mut image[block..block + 512];
    block[20..24].fill(0);
    let sum = block.chunks_exact(4).fold(0_u32, |sum, long| {
        sum.wrapping_add(u32::from_be_bytes(long.try_into().unwrap()))
    });
    block[20..24].copy_from_slice(&sum.wrapping_neg().to_be_bytes());
}

/// The owner's case: the install names its game, publisher and version. The
/// image itself is left byte for byte as it was.
#[test]
fn a_whdload_image_gives_its_title_publisher_and_install_version() {
    let bytes = flat_whdload_hdf(&named_whdload_slave(
        "Nineteen Forty Three",
        "1987 Somebody",
        "Install done by Nobody\nVersion 1.2 (20.08.2006)",
    ));
    let (_dir, path) = image("NineteenFortyThree_v1.2.hdf", &bytes);
    let before = std::fs::metadata(&path).unwrap();
    let inside = title(read(&path));
    assert_eq!(inside.title, "Nineteen Forty Three");
    assert_eq!(inside.publisher.as_deref(), Some("1987 Somebody"));
    assert_eq!(
        inside.install_version.as_deref(),
        Some("Version 1.2 (20.08.2006)")
    );
    assert_eq!(inside.source, InsideTitleSource::WhdloadSlave);
    assert!(!inside.cd32);
    assert_eq!(inside.slave_sha1.as_ref().map(String::len), Some(40));
    assert_eq!(inside.file_key, inside_title_file_key(&before));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before.modified().unwrap()
    );
}

/// Real slaves write names as the Amiga does ("Kéops", a © sign).
#[test]
fn letters_outside_ascii_are_read_as_the_amiga_writes_them() {
    let mut bytes = flat_whdload_hdf(&named_whdload_slave(
        "K#ops",
        "# 1991 Somebody",
        "Version 1.0#Done by Nobody",
    ));
    let mut with = [0xe9_u8, 0xa9, 0xff].into_iter();
    for byte in &mut bytes[SLAVE..SLAVE_BLOCK + 512] {
        if *byte == b'#' {
            *byte = with.next().unwrap();
        }
    }
    assert_eq!(with.next(), None);
    seal(&mut bytes, SLAVE_BLOCK);
    let (_dir, path) = image("Keops.hdf", &bytes);
    let inside = title(read(&path));
    assert_eq!(inside.title, "K\u{e9}ops");
    assert_eq!(inside.publisher.as_deref(), Some("1991 Somebody"));
    assert_eq!(inside.install_version.as_deref(), Some("Version 1.0"));
}

/// A slave that lists several Kickstart files: a start still refuses it, its
/// texts are read.
#[test]
fn a_slave_with_a_kickstart_table_gives_its_title_and_still_does_not_start() {
    let mut slave = named_whdload_slave("A Long Enough Game Title", "1992 Somebody", "Version 2.0");
    slave[CODE + 12..CODE + 14].copy_from_slice(&16_u16.to_be_bytes());
    // Version 16 is four bytes longer than this slave's fixed part, so its
    // texts move: names at 50 and after.
    let texts = b"Moved Title\0 1992 Somebody\0Version 2.0\0";
    let at = CODE + 50;
    slave[at..at + texts.len()].copy_from_slice(texts);
    for (field, to) in [(36, 50_u16), (38, 62), (40, 77), (42, 0)] {
        slave[CODE + field..CODE + field + 2].copy_from_slice(&to.to_be_bytes());
    }
    slave[CODE + 24..CODE + 26].copy_from_slice(&50_u16.to_be_bytes());
    slave[CODE + 48..CODE + 50].copy_from_slice(&[0xff, 0xff]);
    assert_eq!(
        crate::identity_source::whdload::parse_whdload_slave(&slave),
        Err(crate::identity_source::whdload::SlaveError::UnsupportedKickstartTable)
    );
    let (_dir, path) = image("Table.hdf", &flat_whdload_hdf(&slave));
    let inside = title(read(&path));
    assert_eq!(inside.title, "Moved Title");
    assert_eq!(inside.publisher.as_deref(), Some("1992 Somebody"));
}

/// The CD32 edition says so in its file name.
#[test]
fn the_cd32_edition_is_told_from_its_name() {
    let bytes = flat_whdload_hdf(&named_whdload_slave("Game", "1993 Somebody", "V1.1 (1994)"));
    let (_dir, path) = image("Game_v1.1_CD32.hdf", &bytes);
    let inside = title(read(&path));
    assert!(inside.cd32);
    assert_eq!(inside.install_version.as_deref(), Some("V1.1 (1994)"));
}

/// An install that names nothing: the disk's own name, said as such.
#[test]
fn an_install_without_a_name_gives_the_disk_s_own_name() {
    let (_dir, path) = image(
        "Nameless.hdf",
        &flat_whdload_hdf(&named_whdload_slave("", "", "")),
    );
    let inside = title(read(&path));
    assert_eq!(inside.title, "Game");
    assert_eq!(inside.source, InsideTitleSource::VolumeName);
}

/// Looked through and no game named is an answer; a read that failed is none.
#[test]
fn a_failed_read_is_never_the_answer_no_title() {
    let good = flat_whdload_hdf(&named_whdload_slave("Game", "1993 Somebody", "V1.1"));
    // No .slave file inside.
    let mut none = good.clone();
    none[SLAVE_HEADER + 0x1B1..SLAVE_HEADER + 0x1BB].copy_from_slice(b"game.other");
    seal(&mut none, SLAVE_HEADER);
    // A file called .slave that is no WHDLoad slave.
    let mut other = good.clone();
    other[SLAVE + CODE + 4] = b'X';
    seal(&mut other, SLAVE_BLOCK);
    for (name, bytes) in [
        ("none.hdf", none),
        ("other.hdf", other),
        ("other-computer.hdf", vec![7; 4096]),
    ] {
        let (_dir, path) = image(name, &bytes);
        let read = read(&path);
        assert!(matches!(read, InsideRead::NoTitle(_)), "{name}: {read:?}");
    }

    // The slave's own header is damaged, and the image ends too early.
    let mut damaged = good.clone();
    damaged[SLAVE_HEADER + 100] ^= 0xff;
    let short = good[..40 * 512].to_vec();
    for (name, bytes) in [("damaged.hdf", damaged), ("short.hdf", short)] {
        let (_dir, path) = image(name, &bytes);
        let read = read(&path);
        assert!(
            matches!(read, InsideRead::Unreadable(_)),
            "{name}: {read:?}"
        );
    }
    let (_dir, path) = image("good.hdf", &good);
    assert!(matches!(
        read_inside_title(&path, &AtomicBool::new(true)),
        InsideRead::Unreadable(_)
    ));
    assert!(matches!(
        read(&path.with_file_name("gone.hdf")),
        InsideRead::Unreadable(_)
    ));
}

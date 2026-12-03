use super::*;
use std::io::Write;

/// A RetroArch state: the `RASTATE` container around `core`.
fn rastate(core: &[u8]) -> Vec<u8> {
    let mut v = b"RASTATE\x01MEM ".to_vec();
    v.extend((core.len() as u32).to_le_bytes());
    v.extend(core);
    v.resize(v.len().next_multiple_of(8), 0);
    v.extend(b"END \0\0\0\0");
    v
}

/// The same, RZIP-compressed as RetroArch writes it.
fn rzip(raw: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(raw).unwrap();
    let chunk = z.finish().unwrap();
    let mut v = b"#RZIPv\x01#".to_vec();
    v.extend((128u32 << 10).to_le_bytes());
    v.extend((raw.len() as u64).to_le_bytes());
    v.extend((chunk.len() as u32).to_le_bytes());
    v.extend(chunk);
    v
}

/// Headers as measured on scratch-generated states (2026-12-03).
fn mgba_gb() -> Vec<u8> {
    let mut c = vec![0u8; 256];
    c[..4].copy_from_slice(&0x0040_0003u32.to_le_bytes());
    c[4..8].copy_from_slice(&0x34d0_8e7bu32.to_le_bytes());
    c
}
fn mgba_gba() -> Vec<u8> {
    let mut c = vec![0u8; 256];
    c[..4].copy_from_slice(&0x0100_0007u32.to_le_bytes());
    c[4..8].copy_from_slice(&0x5a26_2303u32.to_le_bytes());
    c[8..12].copy_from_slice(&0xdb84_8d48u32.to_le_bytes());
    c[16..28].copy_from_slice(b"CHRONOSTEST\0");
    c[28..32].copy_from_slice(b"CHRN");
    c
}
fn n64() -> Vec<u8> {
    let mut c = b"M64+SAVE\x00\x01\x00\x01M64H2337D8E86B8E7CECNYSE".to_vec();
    c.resize(256, 0);
    c
}

#[test]
fn measured_headers_give_their_fingerprints_plain_and_compressed() {
    let gb = StateFingerprint::MgbaRomCrc32 {
        system: MgbaSystem::GameBoy,
        crc32: 0x34d0_8e7b,
        game_code: None,
    };
    let gba = StateFingerprint::MgbaRomCrc32 {
        system: MgbaSystem::GameBoyAdvance,
        crc32: 0xdb84_8d48,
        game_code: Some("CHRN".into()),
    };
    let cart = StateFingerprint::N64Cartridge {
        crc1: 0x2337_d8e8,
        crc2: 0x6b8e_7cec,
        game_code: "NYSE".into(),
    };
    for (core, want) in [(mgba_gb(), gb), (mgba_gba(), gba), (n64(), cart)] {
        assert_eq!(from_head(&rastate(&core)), Some(want.clone()));
        assert_eq!(from_head(&rzip(&rastate(&core))), Some(want.clone()));
        // An older RetroArch writes the core's data without the container.
        assert_eq!(from_head(&core), Some(want.clone()));
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("game.state1");
        fs::write(&p, rzip(&rastate(&core))).unwrap();
        assert_eq!(read(&p), Some(want));
    }
}

#[test]
fn unknown_damaged_or_linked_states_give_no_fingerprint() {
    // Gambatte and other cores' states, or anything else.
    assert_eq!(from_head(&rastate(&[0u8; 256])), None);
    assert_eq!(from_head(b""), None);
    // A container whose first block is not the core's.
    let mut odd = rastate(&n64());
    odd[8..12].copy_from_slice(b"ACHV");
    assert_eq!(from_head(&odd), None);
    // N64 header with damaged hex or game code.
    let mut bad = n64();
    bad[20] = b'Z';
    assert_eq!(from_head(&rastate(&bad)), None);
    let mut bad = n64();
    bad[33] = 0;
    assert_eq!(from_head(&rastate(&bad)), None);
    // Cut-short or damaged RZIP.
    let z = rzip(&rastate(&n64()));
    assert_eq!(from_head(&z[..30]), None);
    let mut z2 = z.clone();
    z2[26] ^= 0xff;
    assert_eq!(from_head(&z2), None);
    // A symlink is not followed.
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real.state");
    fs::write(&real, rastate(&n64())).unwrap();
    let link = t.path().join("link.state");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(read(&link), None);
}

//! Synthetic Fuse 128K states (RASTATE + SZX), built here byte by byte in
//! the layout measured from real ones. No game memory is stored.

use std::io::Write as _;
use std::path::Path;

use super::*;

fn bank(i: u8) -> Vec<u8> {
    (0..BANK_LEN)
        .map(|o| (o as u8).wrapping_mul(7) ^ (i * 31))
        .collect()
}

fn chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut c = tag.to_vec();
    c.extend((body.len() as u32).to_le_bytes());
    c.extend(body);
    c
}

/// A state as Fuse writes it: ZXST header, CRTR, SPCR, eight plain RAMP.
pub(crate) fn state_with(machine: u8, paging: u8, banks: &[Vec<u8>], extra: &[Vec<u8>]) -> Vec<u8> {
    let mut szx = b"ZXST\x01\x05".to_vec();
    szx.extend([machine, 0]);
    szx.extend(chunk(b"CRTR", &[0; 36]));
    szx.extend(chunk(b"SPCR", &[0, paging, 0, 0, 0, 0, 0, 0]));
    for (i, b) in banks.iter().enumerate() {
        let mut body = vec![0, 0, i as u8];
        body.extend(b);
        szx.extend(chunk(b"RAMP", &body));
    }
    for e in extra {
        szx.extend(e);
    }
    let mut raw = b"RASTATE\x01".to_vec();
    raw.extend(chunk(b"MEM ", &szx));
    raw.resize(raw.len().next_multiple_of(8), 0);
    raw.extend(chunk(b"END ", &[]));
    raw
}

fn state(paging: u8) -> Vec<u8> {
    let banks: Vec<_> = (0..8).map(bank).collect();
    state_with(SZX_128K, paging, &banks, &[])
}

fn rzip(raw: &[u8]) -> Vec<u8> {
    let mut f = b"#RZIPv\x01#".to_vec();
    f.extend(0x2_0000u32.to_le_bytes());
    f.extend((raw.len() as u64).to_le_bytes());
    for part in raw.chunks(0x2_0000) {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(part).unwrap();
        let z = z.finish().unwrap();
        f.extend((z.len() as u32).to_le_bytes());
        f.extend(z);
    }
    f
}

#[test]
fn a_state_gives_every_bank_and_the_paging_compressed_or_not() {
    for file in [state(0x16), rzip(&state(0x16))] {
        let s = parse(&file).unwrap();
        assert_eq!((s.machine, s.paging, s.cpu_bank()), (SZX_128K, 0x16, 6));
        for i in 0..8u8 {
            assert_eq!(s.banks[usize::from(i)], bank(i));
        }
    }
}

#[test]
fn anything_but_a_whole_128k_state_is_refused() {
    let banks: Vec<_> = (0..8).map(bank).collect();
    let refused = |f: &[u8]| parse(f).is_err();
    assert!(refused(&state_with(1, 0, &banks, &[])), "48K machine");
    assert!(
        refused(&state_with(SZX_128K, 0, &banks[..7], &[])),
        "a bank missing"
    );
    let mut dup = banks.clone();
    dup.push(bank(3));
    assert!(
        refused(&state_with(SZX_128K, 0, &dup, &[])),
        "a bank twice (index 8)"
    );
    let mut short = banks.clone();
    short[2].pop();
    assert!(
        refused(&state_with(SZX_128K, 0, &short, &[])),
        "a short bank"
    );
    let spcr = chunk(b"SPCR", &[0, 1, 0, 0, 0, 0, 0, 0]);
    assert!(
        refused(&state_with(SZX_128K, 0, &banks, &[spcr])),
        "paging twice"
    );
    let s = state(0);
    assert!(refused(&s[..s.len() - 9]), "no end block");
    assert!(refused(&s[..s.len() / 2]), "cut in half");
    assert!(refused(b"RASTATE\x01"));
    assert!(refused(b"not a state"));
    let z = rzip(&s);
    assert!(refused(&z[..z.len() - 10]), "cut compressed");
    let mut lying = z.clone();
    lying[12..20].copy_from_slice(&(s.len() as u64 - 1).to_le_bytes());
    assert!(refused(&lying), "compressed size lies");
    let mut huge = z;
    huge[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(refused(&huge), "absurd size");
}

#[test]
fn windows_are_identified_exactly_or_refused() {
    let s = parse(&state(0x10)).unwrap();
    let (b5, b2, b6) = (bank(5), bank(2), bank(6));
    // Dizzy 2: the CPU has bank 0 paged, the 0xC000 window shows bank 6.
    let map = WindowMap::identify(&s, [&b5, &b2, &b6]).unwrap();
    assert_eq!(map.high, 6);
    assert_ne!(s.cpu_bank(), map.high, "the window is not the CPU's bank");
    // Wrong fixed windows, an unknown high window.
    assert!(WindowMap::identify(&s, [&b2, &b5, &b6]).is_err());
    let mut changed = b6.clone();
    changed[100] ^= 1;
    assert!(WindowMap::identify(&s, [&b5, &b2, &changed]).is_err());
    // Two identical banks: the window's bank is not known.
    let mut banks: Vec<_> = (0..8).map(bank).collect();
    banks[1] = vec![0; BANK_LEN];
    banks[3] = vec![0; BANK_LEN];
    let twins = parse(&state_with(SZX_128K, 0, &banks, &[])).unwrap();
    let zero = vec![0; BANK_LEN];
    assert!(WindowMap::identify(&twins, [&b5, &b2, &zero]).is_err());
}

#[test]
fn only_banks_with_a_window_have_a_live_address() {
    let map = WindowMap { high: 6 };
    let at = |b, o| BankAddress::new(b, o).unwrap();
    assert_eq!(map.window_address(at(5, 0)), Some(0x4000));
    assert_eq!(map.window_address(at(2, 0x3FFF)), Some(0xBFFF));
    assert_eq!(map.window_address(at(6, 0x1234)), Some(0xD234));
    for b in [0, 1, 3, 4, 7] {
        assert_eq!(map.window_address(at(b, 0)), None, "bank {b}");
    }
    assert_eq!(map.bank_of(0x5B5C), Some(at(5, 0x1B5C)));
    assert_eq!(map.bank_of(0xFFFF), Some(at(6, 0x3FFF)));
    assert_eq!(map.bank_of(0x3FFF), None, "ROM");
    assert!(BankAddress::new(8, 0).is_err());
    assert!(BankAddress::new(0, 0x4000).is_err());
    // Bank 5 or 2 paged high as well: still its fixed window first.
    let low = WindowMap { high: 5 };
    assert_eq!(low.window_address(at(5, 1)), Some(0x4001));
}

#[test]
fn a_patch_changes_one_byte_of_one_bank_and_is_confirmed() {
    for file in [state(0), rzip(&state(0))] {
        let before = parse(&file).unwrap();
        let at = BankAddress::new(3, 0x1234).unwrap();
        let old = before.banks[3][0x1234];
        let new = old ^ 0xA5;
        let patched = patch(&file, at, new).unwrap();
        assert!(patched.starts_with(b"RASTATE"), "written back uncompressed");
        let after = parse(&patched).unwrap();
        confirm_patch(&before, &after, at, new).unwrap();
        // The same byte elsewhere, the wrong value, or paging: not confirmed.
        assert!(confirm_patch(&before, &after, BankAddress::new(4, 0x1234).unwrap(), new).is_err());
        assert!(confirm_patch(&before, &after, at, old).is_err());
        let mut moved = after.clone();
        moved.paging ^= 1;
        assert!(confirm_patch(&before, &moved, at, new).is_err());
        let mut extra = after.clone();
        extra.banks[7][0] ^= 1;
        assert!(confirm_patch(&before, &extra, at, new).is_err());
    }
}

#[test]
fn a_compressed_bank_is_not_patched() {
    let banks: Vec<_> = (0..8).map(bank).collect();
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&banks[3]).unwrap();
    let mut body = vec![1, 0, 3];
    body.extend(z.finish().unwrap());
    let mut others: Vec<_> = banks.clone();
    others.remove(3);
    // Banks 0-2, 4-7 plain (renumbered by position, so build by hand).
    let mut szx = b"ZXST\x01\x05".to_vec();
    szx.extend([SZX_128K, 0]);
    szx.extend(chunk(b"SPCR", &[0, 0, 0, 0, 0, 0, 0, 0]));
    for i in [0u8, 1, 2, 4, 5, 6, 7] {
        let mut b = vec![0, 0, i];
        b.extend(bank(i));
        szx.extend(chunk(b"RAMP", &b));
    }
    szx.extend(chunk(b"RAMP", &body));
    let mut raw = b"RASTATE\x01".to_vec();
    raw.extend(chunk(b"MEM ", &szx));
    raw.resize(raw.len().next_multiple_of(8), 0);
    raw.extend(chunk(b"END ", &[]));
    let s = parse(&raw).unwrap();
    assert_eq!(s.banks[3], banks[3], "read either way");
    assert!(patch(&raw, BankAddress::new(3, 0).unwrap(), 1).is_err());
    assert!(patch(&raw, BankAddress::new(4, 0).unwrap(), 1).is_ok());
}

#[test]
fn the_128k_roms_and_content_rules() {
    assert!(!is_128k_rom(&[0; BANK_LEN]));
    assert!(!is_128k_rom(&[]));
    let z80 = |hl: u16, mode: u8| {
        let mut b = vec![0u8; 100];
        b[30..32].copy_from_slice(&hl.to_le_bytes());
        b[34] = mode;
        b
    };
    let p = Path::new("game.z80");
    assert!(content_fixes_128k(p, &z80(23, 3)));
    assert!(content_fixes_128k(p, &z80(23, 4)));
    assert!(!content_fixes_128k(p, &z80(23, 0)), "v2 48K");
    assert!(content_fixes_128k(p, &z80(54, 4)));
    assert!(content_fixes_128k(Path::new("G.Z80"), &z80(55, 5)));
    assert!(
        !content_fixes_128k(p, &z80(54, 3)),
        "v3 mode 3 is 48K + M.G.T."
    );
    assert!(!content_fixes_128k(p, &z80(54, 12)), "+2");
    let mut v1 = z80(23, 3);
    v1[6] = 1;
    assert!(!content_fixes_128k(p, &v1), "v1 is always 48K");
    assert!(content_fixes_128k(Path::new("g.sna"), &vec![0; 131_103]));
    assert!(!content_fixes_128k(Path::new("g.sna"), &vec![0; 49_179]));
    assert!(!content_fixes_128k(Path::new("g.tap"), &z80(23, 3)));
}

#[test]
fn the_game_file_says_which_bank_it_starts_with() {
    use std::path::Path;
    let mut sna = vec![0u8; 131_103];
    sna[49_181] = 0x16; // ROM 1, bank 6
    assert_eq!(loaded_bank(Path::new("g.SNA"), &sna), Some(6));
    let mut z80 = vec![0u8; 200];
    z80[30] = 54;
    z80[34] = 4;
    z80[35] = 0x13;
    assert_eq!(loaded_bank(Path::new("g.z80"), &z80), Some(3));
    z80[34] = 0; // a 48K snapshot has no paging
    assert_eq!(loaded_bank(Path::new("g.z80"), &z80), None);
    assert_eq!(loaded_bank(Path::new("g.tap"), &[]), Some(0));
    assert_eq!(loaded_bank(Path::new("g.trd"), &sna), None);
}

#[test]
fn hidden_banks_have_their_own_addresses_outside_every_writable_place() {
    for bank in 0..BANKS as u8 {
        let at = hidden_address(bank, 0x3FFF);
        assert_eq!(hidden_bank(at), Some(bank));
        assert_eq!(hidden_name(at), Some(format!("RAM bank {bank}").as_str()));
        assert!(
            super::super::write::write_allowlist("spectrum-128k-fuse")
                .iter()
                .all(|s| at >= s.end)
        );
    }
    assert_eq!(hidden_bank(0xFFFF), None);
    assert_eq!(hidden_bank(hidden_address(7, 0x3FFF) + 1), None);
}

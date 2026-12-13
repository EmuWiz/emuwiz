//! The strict builder, the registration rule and the content list (N1, N6).
//! Nothing here starts anything.

use std::path::Path;

use super::*;

fn sys(len: u32, start: u32) -> Row {
    Row {
        len,
        kind: RegionKind::SystemRam,
        start,
    }
}

fn map(profile: &str) -> RamMap {
    let b = binding(profile).unwrap();
    RamMap::verify(b, b.rows, b.rows.len() as u64).unwrap()
}

#[test]
fn every_binding_is_inside_the_limits_and_its_own_rows_verify_exactly() {
    for b in BINDINGS {
        let m = map(b.profile_id);
        assert!(m.exact(), "{}", b.profile_id);
        assert_eq!(m.lines(), b.rows.len() as u64);
        assert!(b.proved_len <= b.system_len && b.system_len <= MAX_SYSTEM_RAM);
        assert!(b.exe_sha256.len() == 64 && b.core_sha256.len() == 64);
        assert!(b.base.checked_add(b.system_len).is_some());
    }
    let mut ids: Vec<_> = BINDINGS.iter().map(|b| b.profile_id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), BINDINGS.len());
}

#[test]
fn a_write_is_one_byte_inside_the_proved_span() {
    for b in BINDINGS {
        let m = map(b.profile_id);
        let last = b.base + b.proved_len - 1;
        assert!(m.write(b.base, 0).is_ok());
        assert!(m.write(last, 0xff).is_ok());
        let below = b.base.checked_sub(1);
        for bad in [
            below,
            Some(last + 1),
            Some(u32::MAX),
            Some(b.base ^ 0x8000_0000),
        ]
        .into_iter()
        .flatten()
        {
            assert!(m.write(bad, 1).is_err(), "{} {bad:#x}", b.profile_id);
        }
        if b.base > 0 {
            assert!(m.write(0, 1).is_err(), "{}", b.profile_id);
        }
        // Save RAM is never in the span: not even its first byte.
        assert!(m.write(b.base + b.system_len, 1).is_err());
    }
    // PC Engine: proved 8 KiB of a larger region.
    let pce = map("pc-engine-mednafen-pce");
    assert!(pce.write(0x1F_1FFF, 1).is_ok());
    assert!(pce.write(0x1F_2000, 1).is_err());
    assert!(pce.read_at(0x1F_2000).is_ok(), "reading may go further");
}

#[test]
fn the_command_text_is_exact() {
    let md = map("mega-drive-genesis-plus-gx");
    assert_eq!(
        md.write(0xFF_0000, 5).unwrap().line(),
        "WRITE_CORE_RAM 1 05\n"
    );
    assert_eq!(
        md.write(0xFF_FFFF, 0xAB).unwrap().line(),
        "WRITE_CORE_RAM fffe ab\n"
    );
    let snes = map("snes-snes9x");
    assert_eq!(
        snes.write(0x7E_0000, 0).unwrap().line(),
        "WRITE_CORE_RAM 0 00\n"
    );
    assert_eq!(
        snes.read(0x1_FFFF, 1).unwrap().line(),
        "READ_CORE_RAM 1ffff 1\n"
    );
    assert_eq!(RamRead::probe(0).unwrap().line(), "READ_CORE_RAM 0 1\n");
}

#[test]
fn a_read_never_leaves_system_ram_or_wraps() {
    for b in BINDINGS {
        let m = map(b.profile_id);
        let n = b.system_len;
        assert!(m.read(0, 1).is_ok());
        assert!(m.read(n - 1, 1).is_ok());
        for (offset, len) in [
            (0, 0),
            (n, 1),
            (n - 1, 2),
            (0, n + 1),
            (0, MAX_READ + 1),
            (u32::MAX, 1),
            (u32::MAX, u32::MAX),
            (1, u32::MAX),
        ] {
            assert!(
                m.read(offset, len).is_err(),
                "{} {offset:#x} {len}",
                b.profile_id
            );
        }
    }
    assert!(RamRead::probe(MAX_TOTAL).is_ok());
    assert!(RamRead::probe(MAX_TOTAL + 1).is_err());
    assert!(RamRead::probe(u32::MAX).is_err());
}

#[test]
fn addresses_map_one_to_one_and_the_mega_drive_swaps_bytes_in_words() {
    for b in BINDINGS {
        let mut seen = vec![false; b.system_len as usize];
        for i in 0..b.system_len {
            let w = b.wire(u64::from(b.base + i)).unwrap() as usize;
            assert!(!std::mem::replace(&mut seen[w], true));
        }
        if let Some(below) = u64::from(b.base).checked_sub(1) {
            assert_eq!(b.wire(below), None);
        }
        assert_eq!(b.wire(u64::from(b.base + b.system_len)), None);
        // Beyond 32 bits never wraps into memory.
        assert_eq!(b.wire((1 << 32) + u64::from(b.base)), None);
        assert_eq!(b.wire(u64::MAX), None);
    }
    let md = binding("mega-drive-picodrive").unwrap();
    assert_eq!((md.wire(0xFF_0000), md.wire(0xFF_0001)), (Some(1), Some(0)));
    // Nintendo 64: each 32-bit word reversed (measured on Super Mario 64).
    let n64 = binding("nintendo-64-parallel-n64").unwrap();
    let w: Vec<_> = (0x33_B21C..0x33_B220)
        .map(|a| n64.wire(a).unwrap())
        .collect();
    assert_eq!(w, [0x33_B21F, 0x33_B21E, 0x33_B21D, 0x33_B21C]);
    assert_eq!(n64.wire(0x80_0000), None, "save RAM is not work RAM");
    let nds = binding("nintendo-ds-melonds").unwrap();
    assert_eq!(
        (nds.wire(0), nds.wire(0x3F_FFFF)),
        (Some(0), Some(0x3F_FFFF))
    );
    assert_eq!(nds.wire(0x40_0000), None);
}

#[test]
fn caliburn_rows_need_exactly_the_measured_registrations() {
    let n64 = binding("nintendo-64-parallel-n64").unwrap();
    // The real registration set (Super Mario 64, RetroArch 1.21.0).
    let real = [
        sys(0x80_0000, 0),
        Row {
            len: 0x4_8800,
            kind: RegionKind::SaveRam,
            start: 0x80_0000,
        },
    ];
    assert!(RamMap::verify(n64, &real, 2).unwrap().exact());
    // Without the save row (a game with no save, or another save size):
    // not the measured set, but the work memory is, so it may be written.
    let m = RamMap::verify(n64, &real[..1], 1).unwrap();
    assert!(!m.exact() && m.write(0x100, 1).is_ok());
    // A 4 MiB N64 (no Expansion Pak) is not the measured machine.
    assert!(RamMap::verify(n64, &[sys(0x40_0000, 0)], 1).is_err());
    for id in [
        "nintendo-ds-melonds",
        "nintendo-ds-noods",
        "nintendo-ds-desmume2015",
    ] {
        let b = binding(id).unwrap();
        assert!(
            RamMap::verify(b, &[sys(0x40_0000, 0)], 1).unwrap().exact(),
            "{id}"
        );
        // A DSi's 16 MiB is not.
        assert!(RamMap::verify(b, &[sys(0x100_0000, 0)], 1).is_err(), "{id}");
    }
}

#[test]
fn nintendo_64_and_ds_content_rules() {
    let p = Path::new("game.bin");
    let n64 = |first: [u8; 4], len: usize| {
        let mut rom = vec![0u8; len];
        rom[..4].copy_from_slice(&first);
        ContentRule::Nintendo64.allows(p, &rom)
    };
    for first in [
        [0x80, 0x37, 0x12, 0x40],
        [0x37, 0x80, 0x40, 0x12],
        [0x40, 0x12, 0x37, 0x80],
    ] {
        assert!(n64(first, 0x80_0000));
        assert!(!n64(first, 0x80_0001), "not whole MiB");
        assert!(!n64(first, 0x8_0000), "too small");
        assert!(!n64(first, 0x800_0000), "beyond the cartridge space");
    }
    assert!(!n64([0xE8, 0x48, 0xD3, 0x16], 0x80_0000), "64DD disk");
    assert!(!ContentRule::Nintendo64.allows(p, &[0x80, 0x37]));

    let crc16 = |b: &[u8]| {
        let mut c: u16 = 0xFFFF;
        for &x in b {
            c ^= u16::from(x);
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    (c >> 1) ^ 0xA001
                } else {
                    c >> 1
                };
            }
        }
        c
    };
    let nds = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut rom = vec![0u8; 0x1000];
        rom[..12].copy_from_slice(b"NEW MARIO   ");
        rom[0x15C..0x15E].copy_from_slice(&0xCF56u16.to_le_bytes());
        let c = crc16(&rom[..0x15E]);
        rom[0x15E..0x160].copy_from_slice(&c.to_le_bytes());
        edit(&mut rom);
        ContentRule::NintendoDs.allows(p, &rom)
    };
    assert!(nds(&|_| {}));
    assert!(!nds(&|r| r[0] ^= 1), "header checksum");
    assert!(!nds(&|r| r[0x15C] ^= 1), "logo checksum");
    assert!(!nds(&|r| r.truncate(0x1FF)), "short");
    assert!(!ContentRule::NintendoDs.allows(p, &[]));
    // A DSi-only unit code is not a plain DS game, even with good checksums.
    assert!(!nds(&|r| {
        r[0x12] = 3;
        let c = crc16(&r[..0x15E]);
        r[0x15E..0x160].copy_from_slice(&c.to_le_bytes());
    }));
    // Neither rule takes the other's games.
    assert!(!ContentRule::NintendoDs.allows(p, &[0x80, 0x37, 0x12, 0x40].repeat(0x4_0000)));
}

fn batch(write: &RamWrite) -> String {
    format!(
        "GET_STATUS\nREAD_CORE_RAM 10 1\n{}READ_CORE_RAM 10 1\nGET_STATUS\n",
        write.line()
    )
}

#[test]
fn the_finished_batch_is_checked_again() {
    let m = map("snes-snes9x");
    let w = m.write(0x7E_0010, 9).unwrap();
    let good = batch(&w);
    check_batch_text(&good, &m, &w).unwrap();
    let long = format!("{}{good}", "GET_STATUS\n".repeat(400));
    for bad in [
        String::new(),
        "\n".into(),
        good.trim_end().to_string(),
        format!("{good}\n"),
        format!("\n{good}"),
        // A second write, and no write.
        good.replace("READ_CORE_RAM 10 1\nGET_STATUS\n", &w.line()),
        good.replace(&w.line(), ""),
        // The runaway and wrapping forms RetroArch would accept.
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 09 \n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 09\r\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 09 00\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 0x09\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 109\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 10 zz\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 100000010 09\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM  10 09\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "WRITE_CORE_RAM 11 09\n"),
        good.replace("WRITE_CORE_RAM 10 09\n", "write_core_ram 10 09\n"),
        // Reads that leave the memory or are not in the plain form.
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 1ffff 2\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 20000 1\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 10 0\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 10 01\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 010 1\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 10 1431655752\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM 10 -1\n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_RAM FF 1\n"),
        // Other commands.
        good.replace("GET_STATUS\n", "RESET\n"),
        good.replace("GET_STATUS\n", "GET_STATUS \n"),
        good.replace("READ_CORE_RAM 10 1\n", "READ_CORE_MEMORY 10 1\n"),
        long,
    ] {
        assert!(check_batch_text(&bad, &m, &w).is_err(), "{bad:?}");
    }
    // Another write than the one the batch was made for.
    let other = m.write(0x7E_0011, 9).unwrap();
    assert!(check_batch_text(&good, &m, &other).is_err());
}

/// Every single-byte change to a good batch is refused, unless it is still a
/// correct batch for the same write (a changed read that stays inside).
#[test]
fn no_one_byte_change_lets_another_write_through() {
    let m = map("snes-snes9x");
    let w = m.write(0x7E_0010, 9).unwrap();
    let good = batch(&w);
    for i in 0..good.len() {
        for byte in 0..=127u8 {
            let mut b = good.clone().into_bytes();
            b[i] = byte;
            let text = String::from_utf8(b).unwrap();
            if check_batch_text(&text, &m, &w).is_ok() {
                assert_eq!(text.matches("WRITE").count(), 1);
                assert!(text.contains(&format!("\n{}", w.line())), "{text:?}");
            }
        }
    }
}

#[test]
fn registered_memory_must_be_exactly_plain() {
    let b = binding("snes-snes9x").unwrap();
    let ok = |rows: &[Row]| RamMap::verify(b, rows, rows.len() as u64);
    // The measured set may be written, and so may the work memory of a game
    // with a save chip (save RAM after it, any size): the work memory is the
    // measured one and stays at offset 0.
    assert!(ok(&[sys(0x2_0000, 0)]).unwrap().exact());
    for len in [0x800, 0x2000, 0x8000, 0x2_0000] {
        let battery = ok(&[sys(0x2_0000, 0), save(len, 0x2_0000)]).unwrap();
        assert!(!battery.exact());
        assert_eq!(battery.total(), 0x2_0000 + len);
        for address in [0x7E_0000, 0x7F_FFFF] {
            let w = battery.write(address, 1).unwrap();
            assert!(w.offset < 0x2_0000, "{len:#x} {address:#x}");
        }
        // Save RAM stays out of reach: past the work memory nothing is written.
        assert!(battery.write(0x80_0000, 1).is_err());
        // A value is naturally aligned, so none can cross the end: the last
        // 4-byte value fits, the first one past it is refused by the span.
        let last = battery.write_bytes(0x7F_FFFC, &[1, 2, 3, 4]).unwrap();
        assert!(last.offset + 4 <= 0x2_0000, "{len:#x}");
        assert!(battery.write_bytes(0x80_0000, &[1, 2]).is_err());
        assert!(
            battery.write_bytes(0x7F_FFFE, &[1, 2, 3, 4]).is_err(),
            "unaligned"
        );
        assert!(battery.read(0x2_0000, 1).is_err());
    }
    for bad in [
        vec![],
        // One off, both ways, in length and place.
        vec![sys(0x1_FFFF, 0)],
        vec![sys(0x2_0001, 0)],
        vec![sys(0x2_0000, 1)],
        // Not system RAM first, two of them, a gap, an overlap, empty, huge.
        vec![save(0x2_0000, 0)],
        vec![save(0x100, 0), sys(0x2_0000, 0x100)],
        vec![sys(0x2_0000, 0), sys(0x2_0000, 0x2_0000)],
        vec![sys(0x2_0000, 0), sys(0x2_0000, 0)],
        vec![sys(0x2_0000, 0), save(0x100, 0x2_0001)],
        vec![sys(0x2_0000, 0), save(0x100, 0x1_FFFF)],
        vec![sys(0x2_0000, 0), save(0, 0x2_0000)],
        vec![sys(0x2_0000, 0), save(u32::MAX, 0x2_0000)],
        vec![sys(0x2_0000, 0), save(MAX_TOTAL, 0x2_0000)],
        vec![sys(0x2_0000, 0); MAX_ROWS + 1],
    ] {
        assert!(ok(&bad).is_err(), "{bad:?}");
    }
    // A line that was not a row (missing, repeated or unreadable) does not
    // add up.
    assert!(RamMap::verify(b, &[sys(0x2_0000, 0)], 2).is_err());
    assert!(RamMap::verify(b, &[sys(0x2_0000, 0)], 0).is_err());
}

#[test]
fn log_lines_are_read_only_in_retroarchs_form() {
    let line = |s: &str| read_log_line(s.as_bytes());
    assert_eq!(
        line(
            "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)"
        ),
        LogLine::Row(sys(0x1_0000, 0))
    );
    assert_eq!(
        line("[INFO] [RCHEEVOS]: Registered 0x0800 bytes of SRAM at $006000 (offset 0x000000)"),
        LogLine::Row(save(0x800, 0x6000))
    );
    for other in [
        "",
        "[INFO] [RCHEEVOS]: something else",
        "[INFO] Version: 1.21.0",
        "you are registered, 0x10",
    ] {
        assert_eq!(line(other), LogLine::Other, "{other}");
    }
    // RetroArch 1.22 writes no colon after the tag.
    assert_eq!(
        line(
            "[INFO] [RCHEEVOS] Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)"
        ),
        line(
            "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)"
        )
    );
    for unreadable in [
        // Split, prefixed or extended lines.
        "[RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "x[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000000) ",
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000",
        "[INFO] [RCHEEVOS]: Registered 0x10000",
        // Other regions, other data, odd numbers.
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of VIDEO RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of UNUSED at $000000 (null filler)",
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $000000 (offset 0x000100)",
        "[INFO] [RCHEEVOS]: Registered 0x1000g bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0x010000 bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0x100000000 bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0xffff bytes of SYSTEM RAM at $000000 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Registered 0x10000 bytes of SYSTEM RAM at $0 (offset 0x000000)",
        "[INFO] [RCHEEVOS]: Too many memory memory regions to register",
        "a core: REGISTERED 0x10000 bytes",
    ] {
        assert_eq!(line(unreadable), LogLine::Unreadable, "{unreadable}");
    }
    assert_eq!(
        read_log_line(b"[INFO] [RCHEEVOS]: Registered 0x10000 bytes of \xff"),
        LogLine::Unreadable
    );
}

#[test]
fn replies_are_read_only_in_retroarchs_form() {
    assert_eq!(
        parse_ram("READ_CORE_RAM 1f 00 AB"),
        Parsed::Reply(RamReply::Bytes {
            offset: 0x1f,
            bytes: vec![0, 0xAB]
        })
    );
    assert_eq!(
        parse_ram("READ_CORE_RAM 20000 -1"),
        Parsed::Reply(RamReply::Refused { offset: 0x2_0000 })
    );
    assert_eq!(parse_ram("READ_CORE_MEMORY 0 00"), Parsed::NotThisReply);
    for bad in [
        "READ_CORE_RAM ",
        "READ_CORE_RAM 1f",
        "READ_CORE_RAM 1f ",
        "READ_CORE_RAM 01f 00",
        "READ_CORE_RAM 1F 00",
        "READ_CORE_RAM 1f ab",
        "READ_CORE_RAM 1f 0",
        "READ_CORE_RAM 1f 000",
        "READ_CORE_RAM 1f +1",
        "READ_CORE_RAM 1f 00  01",
        "READ_CORE_RAM 1f 00 ",
        "READ_CORE_RAM 1f -1 x",
        "READ_CORE_RAM 1f 00 -1",
        "READ_CORE_RAM 100000000 00",
    ] {
        assert!(matches!(parse_ram(bad), Parsed::Malformed(_)), "{bad:?}");
    }
}

fn md(name: &[u8; 16]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x400];
    rom[0x100..0x110].copy_from_slice(name);
    rom
}

fn sega8(region: u8) -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    rom[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
    rom[0x7FFF] = region << 4 | 0x0C;
    rom
}

fn snes(at: usize, mode: u8, chip: u8) -> Vec<u8> {
    let mut rom = vec![0u8; 0x1_0000];
    rom[at + 0x15] = mode;
    rom[at + 0x16] = chip;
    rom[at + 0x1C..at + 0x20].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
    rom
}

#[test]
fn only_plain_games_of_the_machine_may_change() {
    let p = Path::new("game.bin");
    let md_ok = |n: &[u8; 16]| ContentRule::MegaDrive.allows(p, &md(n));
    assert!(md_ok(b"SEGA MEGA DRIVE ") && md_ok(b"SEGA GENESIS    "));
    for other in [
        b"SEGA 32X        ",
        b"SEGA PICO       ",
        b"SEGADISCSYSTEM  ",
        b"SEGA SSF        ",
        b"SEGA            ",
        b" SEGA MEGA DRIVE",
        b"SEGA MEGA DRIVE4",
    ] {
        assert!(!md_ok(other), "{other:?}");
    }
    assert!(!ContentRule::MegaDrive.allows(p, &md(b"SEGA GENESIS    ")[..0x110]));
    assert!(!ContentRule::MegaDrive.allows(p, &vec![0; 0x40_0001]));

    for region in 0..16u8 {
        let rom = sega8(region);
        assert_eq!(
            ContentRule::MasterSystem.allows(p, &rom),
            matches!(region, 3 | 4)
        );
        assert_eq!(
            ContentRule::GameGear.allows(p, &rom),
            matches!(region, 5..=7)
        );
        let mut no_name = rom.clone();
        no_name[0x7FF0] = b't';
        assert!(!ContentRule::MasterSystem.allows(p, &no_name));
        assert!(!ContentRule::GameGear.allows(p, &no_name));
        let mut copier = vec![0u8; 512];
        copier.extend(rom);
        assert!(!ContentRule::MasterSystem.allows(p, &copier));
    }

    let s = |rom: &[u8]| ContentRule::Snes.allows(p, rom);
    for (at, mode) in [
        (0x7FC0, 0x20),
        (0x7FC0, 0x30),
        (0xFFC0, 0x21),
        (0xFFC0, 0x31),
    ] {
        for chip in 0..=255u8 {
            assert_eq!(
                s(&snes(at, mode, chip)),
                chip <= 2,
                "{at:#x} {mode:#x} {chip}"
            );
        }
    }
    // SA-1, SuperFX-style and ExHiROM modes, or the mode of the other place.
    for (at, mode) in [
        (0x7FC0, 0x23),
        (0x7FC0, 0x21),
        (0xFFC0, 0x20),
        (0xFFC0, 0x25),
    ] {
        assert!(!s(&snes(at, mode, 0)));
    }
    let mut copier = vec![0u8; 512];
    copier.extend(snes(0x7FC0, 0x20, 0));
    assert!(!s(&copier));
    let mut broken = snes(0x7FC0, 0x20, 0);
    broken[0x7FDC] ^= 1;
    assert!(!s(&broken));
    let mut both = snes(0x7FC0, 0x20, 0);
    both[0xFFC0..0xFFE0].copy_from_slice(&snes(0xFFC0, 0x21, 0)[0xFFC0..0xFFE0]);
    assert!(!s(&both));

    let mut card = vec![0u8; 0x4_0000];
    card[0x1FFE..0x2000].copy_from_slice(&[0x00, 0xE0]);
    let pce = |name: &str, rom: &[u8]| ContentRule::PcEngine.allows(Path::new(name), rom);
    assert!(pce("a.pce", &card) && pce("A.PCE", &card));
    assert!(!pce("a.sgx", &card) && !pce("a.cue", &card) && !pce("pce", &card));
    assert!(!pce("a.pce", &card[..0x3_FFFF]));
    assert!(
        !pce("a.pce", &vec![0xFF; 0x28_0000]),
        "a 2.5 MiB mapper card"
    );
    card[0x1FFF] = 0xDF;
    assert!(!pce("a.pce", &card));
}

/// CALIBURN: a 16- or 32-bit value is ONE aligned run of RetroArch offsets,
/// sent in RetroArch's order; anything else is refused, never split.
#[test]
fn a_wide_value_is_one_aligned_run_or_refused() {
    // Identity (SNES, NDS): same order.
    let snes = map("snes-snes9x");
    let w = snes.write_bytes(0x7E_0010, &[0x34, 0x12]).unwrap();
    assert_eq!(w.line(), "WRITE_CORE_RAM 10 34 12\n");
    assert_eq!(w.machine_order(&[0x34, 0x12]).unwrap(), [0x34, 0x12]);
    let nds = map("nintendo-ds-melonds");
    let w = nds
        .write_bytes(0x13_ABCC, &[0x9F, 0x86, 0x01, 0x00])
        .unwrap();
    assert_eq!(w.line(), "WRITE_CORE_RAM 13abcc 9f 86 01 00\n");
    // Swap32 (N64): a big-endian word is reversed on the wire, as measured
    // (Super Mario 64 health 0x0880 at 0x33B21E).
    let n64 = map("nintendo-64-parallel-n64");
    let w = n64.write_bytes(0x33_B21E, &[0x08, 0x80]).unwrap();
    assert_eq!(w.line(), "WRITE_CORE_RAM 33b21c 80 08\n");
    assert_eq!(w.machine_order(&[0x80, 0x08]).unwrap(), [0x08, 0x80]);
    let w = n64
        .write_bytes(0x33_B21C, &[0x01, 0x02, 0x03, 0x04])
        .unwrap();
    assert_eq!(w.line(), "WRITE_CORE_RAM 33b21c 04 03 02 01\n");
    assert_eq!(w.machine_order(&[4, 3, 2, 1]).unwrap(), [1, 2, 3, 4]);
    // Swap16 (Mega Drive): a word is one reversed run, a long is not.
    let md = map("mega-drive-genesis-plus-gx");
    assert_eq!(
        md.write_bytes(0xFF_0000, &[0x12, 0x34]).unwrap().line(),
        "WRITE_CORE_RAM 0 34 12\n"
    );
    assert!(
        md.write_bytes(0xFF_0000, &[1, 2, 3, 4]).is_err(),
        "split run"
    );
    // Natural alignment, widths 1/2/4, inside the span.
    assert!(snes.write_bytes(0x7E_0011, &[1, 2]).is_err());
    assert!(nds.write_bytes(0x13_ABCE, &[1, 2, 3, 4]).is_err());
    assert!(nds.write_bytes(0x13_ABCC, &[1, 2, 3]).is_err());
    assert!(nds.write_bytes(0x13_ABCC, &[]).is_err());
    assert!(nds.write_bytes(0x3F_FFFC, &[1, 2, 3, 4]).is_ok());
    assert!(snes.write_bytes(0x7F_FFFE, &[1, 2]).is_ok());
    assert!(snes.write_bytes(0x7F_FFFF, &[1]).is_ok());
    // The batch reads every byte of the run and its two neighbours.
    let w = nds.write_bytes(0x13_ABCC, &[1, 2, 3, 4]).unwrap();
    let b = RamBatch::build(&nds, w).unwrap();
    let at: Vec<u32> = b.reads().iter().map(|r| r.offset()).collect();
    assert_eq!(
        at,
        [
            0x13_ABCC, 0x13_ABCD, 0x13_ABCE, 0x13_ABCF, 0x13_ABCB, 0x13_ABD0
        ]
    );
    check_batch_text(b.text(), &nds, &w).unwrap();
}

#[test]
fn home_computer_files_are_known_by_their_own_header() {
    let ok = |rule: ContentRule, name: &str, bytes: &[u8]| rule.allows(Path::new(name), bytes);
    use ContentRule::{AmstradCpc, Atari8Bit, Commodore64, Msx};
    assert!(ok(Commodore64, "a.crt", b"C64 CARTRIDGE   "));
    assert!(ok(Commodore64, "a.D64", &vec![0; 174_848]));
    assert!(!ok(Commodore64, "a.d64", &vec![0; 174_849]));
    assert!(ok(Commodore64, "a.prg", &[1, 8, 0]));
    assert!(!ok(Commodore64, "a.m3u", b"a.d64"));
    assert!(ok(AmstradCpc, "a.dsk", b"EXTENDED CPC DSK File"));
    assert!(ok(AmstradCpc, "a.cdt", b"ZXTape!\x1a"));
    assert!(!ok(AmstradCpc, "a.dsk", &vec![0; 737_280]));
    let mut rom = vec![0xFF; 0x8000];
    assert!(!ok(Msx, "a.rom", &rom));
    rom[..2].copy_from_slice(b"AB");
    assert!(ok(Msx, "a.rom", &rom));
    assert!(ok(Msx, "a.dsk", &vec![0; 737_280]));
    assert!(!ok(Msx, "a.dsk", b"EXTENDED CPC DSK File"));
    assert!(ok(Atari8Bit, "a.atr", &[0x96, 0x02, 0]));
    assert!(ok(Atari8Bit, "a.xex", &[0xFF, 0xFF, 0]));
    assert!(!ok(Atari8Bit, "a.bin", &vec![0; 0x4000]));
    for rule in [Commodore64, AmstradCpc, Msx, Atari8Bit] {
        for name in ["", "a", "a.rom", "a.crt", "a.dsk", "a.atr"] {
            assert!(!ok(rule, name, &[]));
        }
    }
}

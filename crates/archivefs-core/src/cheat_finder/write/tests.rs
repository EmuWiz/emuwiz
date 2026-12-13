use super::*;

const SESSION: &str = "session-0123456789abcdef";
const PROFILE: &str = "spectrum-48k-fuse";

/// A stand-in core record: each check answers as set.
struct FakeCore {
    stamp: bool,
    hash: bool,
    options: bool,
}

impl CoreCheck for FakeCore {
    fn core_unchanged(&self) -> bool {
        self.stamp
    }
    fn core_hash_unchanged(&self) -> bool {
        self.hash
    }
    fn options_unchanged(&self) -> bool {
        self.options
    }
}

static SAME_CORE: FakeCore = FakeCore {
    stamp: true,
    hash: true,
    options: true,
};

fn identity() -> SessionIdentity {
    SessionIdentity {
        session: SESSION.into(),
        system: "zx_spectrum".into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    }
}

fn canary() -> Canary {
    Canary {
        address: 0x0000,
        bytes: vec![0xf3, 0xaf, 0x11, 0xff],
    }
}

fn request(address: u32, value: Value, kind: WriteKind) -> WriteRequest {
    WriteRequest {
        session: SESSION.into(),
        address,
        value,
        kind,
    }
}

fn le(value: u16) -> Value {
    Value::U16 {
        value,
        order: Order::Little,
    }
}

fn gate<'a>(lock: &'a WriteLock, active: &'a [ActiveEntry], paused: bool) -> WriteGate<'a> {
    WriteGate {
        session: SESSION,
        state: SessionState::Active,
        profile_id: PROFILE,
        core: Some(&SAME_CORE),
        byte_order: Some(Order::Little),
        lock,
        active,
        pause_confirmed: paused,
    }
}

/// A batch with the test canary standing in for the (not yet measured)
/// profile canary.
fn batch(req: WriteRequest) -> Result<Batch, Refusal> {
    let c = canary();
    let span = Span::of(c.address, c.bytes.len() as u32);
    let bytes = c.bytes.clone();
    Batch::build_with_canary(GateOk::for_test(req, PROFILE), identity(), c, span, &bytes)
}

fn status(paused: bool) -> Status {
    Status::Content(ContentStatus {
        paused,
        system: "zx_spectrum".into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    })
}

fn good_replies(address: u32, before: Vec<u8>, written: Vec<u8>) -> BatchReplies {
    BatchReplies {
        status_before: status(true),
        canary: MemoryReply::Bytes {
            address: 0,
            bytes: canary().bytes,
        },
        pre_read: MemoryReply::Bytes {
            address,
            bytes: before,
        },
        write: WriteReply::Written {
            address,
            count: written.len() as u32,
        },
        read_back: MemoryReply::Bytes {
            address,
            bytes: written,
        },
        status_after: status(true),
    }
}

#[test]
fn the_write_command_is_exactly_these_bytes() {
    assert_eq!(render_write(0x5c78, &[0x03]), "WRITE_CORE_MEMORY 5c78 03\n");
    assert_eq!(
        render_write(0xfffe, &[0x0a, 0xff]),
        "WRITE_CORE_MEMORY fffe 0a ff\n"
    );
    assert_eq!(render_write(0, &[0]), "WRITE_CORE_MEMORY 0 00\n");
    for b in 0..=255u8 {
        let line = render_write(0x4000, &[b]);
        let token = line.strip_prefix("WRITE_CORE_MEMORY 4000 ").unwrap();
        let token = token.strip_suffix('\n').unwrap();
        assert_eq!(token.len(), 2);
        assert!(
            token
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        );
        assert_eq!(u8::from_str_radix(token, 16).unwrap(), b);
    }
    let line = render_write(0x4000, &[1, 2]);
    assert!(!line.contains('\r') && !line.contains("  ") && line.ends_with(" 02\n"));
}

#[test]
fn values_render_in_their_byte_order() {
    assert_eq!(Value::U8(7).bytes(), [7]);
    let be = Value::U16 {
        value: 0x1234,
        order: Order::Big,
    };
    assert_eq!(le(0x1234).bytes(), [0x34, 0x12]);
    assert_eq!(be.bytes(), [0x12, 0x34]);
    assert_eq!(le(1).width(), 2);
    assert_eq!(
        Value::from_bytes(ValueType::U16(Order::Little), &[0x34, 0x12]),
        Some(le(0x1234))
    );
    assert_eq!(Value::from_bytes(ValueType::U8, &[1, 2]), None);
    assert_eq!(Order::from_memscan(ByteOrder::Unknown), None);
}

#[test]
fn typed_values_are_digits_only_and_in_range() {
    assert_eq!(parse_value(" 3 ", ValueType::U8), Ok(Value::U8(3)));
    assert_eq!(parse_value("255", ValueType::U8), Ok(Value::U8(255)));
    assert_eq!(
        parse_value("65535", ValueType::U16(Order::Big)),
        Ok(Value::U16 {
            value: 65535,
            order: Order::Big
        })
    );
    for bad in [
        "", " ", "256", "-1", "+1", "0x10", "1e2", "1.0", "1 2", "3a", "１", "99999999",
    ] {
        assert!(parse_value(bad, ValueType::U8).is_err(), "{bad:?}");
    }
    assert!(parse_value("65536", ValueType::U16(Order::Little)).is_err());
}

#[test]
fn write_replies_are_parsed_strictly() {
    assert_eq!(
        parse_write("WRITE_CORE_MEMORY 5c78 1"),
        Parsed::Reply(WriteReply::Written {
            address: 0x5c78,
            count: 1
        })
    );
    assert_eq!(
        parse_write("WRITE_CORE_MEMORY 0 -1 descriptor data is readonly"),
        Parsed::Reply(WriteReply::Refused {
            address: 0,
            message: "descriptor data is readonly".into()
        })
    );
    assert_eq!(parse_write("READ_CORE_MEMORY 0 00"), Parsed::NotThisReply);
    for bad in [
        "WRITE_CORE_MEMORY 5C78 1",
        "WRITE_CORE_MEMORY 05c78 1",
        "WRITE_CORE_MEMORY 5c78",
        "WRITE_CORE_MEMORY 5c78 01",
        "WRITE_CORE_MEMORY 5c78 1 ",
        "WRITE_CORE_MEMORY 5c78  1",
        "WRITE_CORE_MEMORY 5c78 -1 ",
        "WRITE_CORE_MEMORY 5c78 -1",
        "WRITE_CORE_MEMORY 5c78 x",
        "WRITE_CORE_MEMORY 5c78 4294967296",
        "WRITE_CORE_MEMORY 123456789 1",
    ] {
        assert!(matches!(parse_write(bad), Parsed::Malformed(_)), "{bad:?}");
    }
}

#[test]
fn spans_are_half_open() {
    let pages = write_allowlist(PROFILE);
    let inside = |s: Span| pages.iter().any(|r| r.contains(&s));
    assert!(inside(Span::of(0x4000, 1)));
    assert!(inside(Span::of(0xffff, 1)));
    assert!(inside(Span::of(0xfffe, 2)));
    assert!(!inside(Span::of(0xffff, 2)));
    assert!(!inside(Span::of(0x3fff, 1)));
    assert!(!inside(Span::of(0x3fff, 2)));
    // Across a 16 KiB page: refused until the descriptors are measured.
    assert!(!inside(Span::of(0x7fff, 2)));
    assert!(!inside(Span::of(0xbfff, 2)));
    assert!(!inside(Span::of(0x4000, 0)));
    assert!(Span::of(0x5000, 2).overlaps(&Span::of(0x5001, 1)));
    assert!(!Span::of(0x5000, 2).overlaps(&Span::of(0x5002, 1)));
    assert!(!Span::of(0x5000, 2).overlaps(&Span::of(0x4fff, 1)));
    assert_eq!(Span::of(u32::MAX, 2).end, 0x1_0000_0001);
    assert_eq!(Span { start: 10, end: 5 }.len(), 0);
}

#[test]
fn only_measured_profiles_write_and_only_into_their_ram() {
    assert!(profile_may_write(PROFILE));
    for id in ["game-boy-mgba", "amiga-puae", "atari-st-hatari", "unknown"] {
        assert!(!profile_may_write(id), "{id}");
        assert!(profile_canary(id).is_none(), "{id}");
        assert!(profile_ram_fact(id).is_none(), "{id}");
    }
    // 128K: the three fixed pages, never the ROM; its check is one of two
    // whole ROMs, so it has no single canary and no RAM fact.
    assert!(profile_may_write(SPECTRUM_128K));
    assert!(!profile_may_savestate(SPECTRUM_128K));
    assert_eq!(write_allowlist(SPECTRUM_128K), write_allowlist(PROFILE));
    assert!(profile_canary(SPECTRUM_128K).is_none());
    assert!(profile_ram_fact(SPECTRUM_128K).is_none());
    // Work RAM bank 0 and (original Game Boy, measured map only) bank 1.
    assert_eq!(
        write_allowlist("game-boy-gambatte"),
        [Span::of(0xC000, 0x1000), Span::of(0xD000, 0x1000)]
    );
}

/// W7 (owner 2026-11-28): the original Game Boy on gambatte writes single
/// bytes in fixed WRAM 0xC000-0xCFFF only; its machine check is the whole
/// logo, its game check the cartridge header; no scratch states.
#[test]
fn game_boy_writes_single_bytes_in_fixed_wram_only_and_has_no_states() {
    const GB: &str = "game-boy-gambatte";
    assert!(profile_may_write(GB));
    assert!(!profile_may_savestate(GB));
    assert!(profile_may_savestate("spectrum-48k-fuse"));
    assert_eq!(profile_max_width(GB), 1);
    assert_eq!(profile_max_width("spectrum-48k-fuse"), 2);
    // Wider only where a real game showed it through the gate.
    assert_eq!(profile_max_width("nintendo-64-parallel-n64"), 2);
    assert_eq!(profile_max_width("nintendo-ds-melonds"), 4);
    for one in [
        "snes-snes9x",
        "mega-drive-genesis-plus-gx",
        "nintendo-ds-noods",
        "nintendo-ds-desmume2015",
    ] {
        assert_eq!(profile_max_width(one), 1, "{one}");
    }
    assert_eq!(profile_system(GB), Some("game_boy"));
    let (span, logo) = profile_canary(GB).unwrap();
    assert_eq!((span.start, span.end, logo.len()), (0x104, 0x134, 48));
    assert_eq!(&logo[..4], &[0xce, 0xed, 0x66, 0x66]);
    let header = profile_content_header(GB).unwrap();
    assert_eq!((header.start, header.end), (0x134, 0x150));
    assert!(profile_content_header("spectrum-48k-fuse").is_none());
    assert!(profile_ram_fact(GB).is_none());
    // Neither check lies in writable memory.
    for s in [span, header] {
        assert!(!write_allowlist(GB).iter().any(|w| w.overlaps(&s)));
    }
    let lock = WriteLock::Open;
    let g = WriteGate {
        profile_id: GB,
        ..gate(&lock, &[], true)
    };
    let set = |a: u32, v: Value| g.check(&request(a, v, WriteKind::SetOnce));
    // Banks 0 and 1 of work RAM (bank 1 fixed on the original Game Boy;
    // the session adds the map condition, game_boy_wram1_mapped).
    for a in [0xc000, 0xcfff, 0xd000, 0xdfff] {
        assert!(set(a, Value::U8(1)).is_ok(), "{a:#x}");
    }
    for a in [0xbfff, 0xa000, 0xe000, 0xfe00, 0xff80, 0x0134] {
        let why = set(a, Value::U8(1)).unwrap_err().0;
        assert!(
            why.contains("not in the machine's writable memory"),
            "{a:#x}: {why}"
        );
    }
    let wide = Value::U16 {
        value: 1,
        order: Order::Little,
    };
    assert!(
        set(0xc000, wide)
            .unwrap_err()
            .0
            .contains("single bytes only")
    );
    // The Spectrum keeps its 16-bit writes.
    let spectrum = gate(&lock, &[], true);
    assert!(
        spectrum
            .check(&request(0x5c78, wide, WriteKind::SetOnce))
            .is_ok()
    );
}

/// CALIBURN (owner 2026-12-03): Game Boy work RAM bank 1 is written only
/// when the map is the measured one; otherwise bank 0 alone, as before.
#[test]
fn game_boy_bank_1_is_written_only_with_the_measured_map() {
    const GB: &str = "game-boy-gambatte";
    // Measured (Gambatte v0.5.0, Pokemon Red with #689): ROM, VRAM, cart
    // RAM window, then bank 0 and bank 1 as their own descriptors.
    let measured = [
        (0x0000, 0x4000),
        (0x4000, 0x4000),
        (0x8000, 0x2000),
        (0xA000, 0x2000),
        (0xC000, 0x1000),
        (0xD000, 0x1000),
    ];
    assert!(game_boy_wram1_mapped(&measured));
    // Uncertain maps: work RAM as one descriptor, bank 1 missing, moved or
    // of another size.
    for uncertain in [
        vec![(0x0000, 0xA000), (0xC000, 0x2000)],
        vec![(0xC000, 0x1000)],
        vec![(0xC000, 0x1000), (0xD000, 0x800)],
        vec![(0xC000, 0x1000), (0xD000, 0x2000)],
        vec![],
    ] {
        assert!(!game_boy_wram1_mapped(&uncertain), "{uncertain:x?}");
    }
    let one = |a: u32| Span::of(a, 1);
    // With the measured map nothing is refused here.
    for a in [0xc000, 0xd000, 0xdfff] {
        assert_eq!(game_boy_wram1_refusal(GB, true, &one(a)), None);
    }
    // Without it, bank 1 is refused and bank 0 keeps working.
    assert_eq!(game_boy_wram1_refusal(GB, false, &one(0xcfff)), None);
    for a in [0xd000, 0xd347, 0xdfff] {
        assert!(
            game_boy_wram1_refusal(GB, false, &one(a)).is_some(),
            "{a:#x}"
        );
    }
    // A value reaching into bank 1 from bank 0 counts as touching it.
    assert!(game_boy_wram1_refusal(GB, false, &Span::of(0xcfff, 2)).is_some());
    // Other machines are not affected by this rule.
    assert_eq!(
        game_boy_wram1_refusal("spectrum-48k-fuse", false, &one(0xd000)),
        None
    );
}

/// W7: only a whole header for the original Game Boy (Color flag clear) with
/// the Nintendo logo is a game whose values may change.
#[test]
fn only_original_game_boy_games_with_the_logo_and_a_whole_header_qualify() {
    let mut rom = vec![0u8; 0x8000];
    rom[0x104..0x134].copy_from_slice(&crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO);
    rom[0x134..0x139].copy_from_slice(b"P-MAN");
    assert!(content_is_original_game_boy(&rom));
    assert!(!content_is_game_boy_color(&rom));
    for flag in [0x80, 0xc0, 0x84, 0xff] {
        let mut colour = rom.clone();
        colour[0x143] = flag;
        assert!(!content_is_original_game_boy(&colour), "{flag:#x}");
        assert!(content_is_game_boy_color(&colour), "{flag:#x}");
    }
    // A 16-character title ends in 0x143; it is not a Color flag.
    let mut long_title = rom.clone();
    long_title[0x134..0x144].copy_from_slice(b"CASTLEVANIA ADVE");
    assert!(content_is_original_game_boy(&long_title));
    assert!(!content_is_game_boy_color(&long_title));
    let mut no_logo = rom.clone();
    no_logo[0x110] ^= 1;
    assert!(!content_is_original_game_boy(&no_logo));
    no_logo[0x143] = 0xc0;
    assert!(!content_is_game_boy_color(&no_logo));
    assert!(!content_is_original_game_boy(&rom[..0x14f]));
    assert!(!content_is_original_game_boy(&[]));
}

#[test]
fn the_gate_refuses_everything_r2_lists() {
    let open = WriteLock::Open;
    let g = gate(&open, &[], true);
    let ok = request(0x5c78, Value::U8(3), WriteKind::SetOnce);
    let passed = g.check(&ok).unwrap();
    assert_eq!(passed.span(), Span::of(0x5c78, 1));
    assert_eq!(passed.request(), &ok);
    // Another session.
    let mut other = ok.clone();
    other.session = "session-ffffffffffffffff".into();
    assert!(g.check(&other).is_err());
    // Not active (owner O1: nothing after a cancellation), core or settings changed.
    for state in [
        SessionState::Cancelling,
        SessionState::Closing,
        SessionState::Ended,
    ] {
        let g = WriteGate {
            state,
            ..gate(&open, &[], true)
        };
        assert!(g.check(&ok).is_err(), "{state:?}");
    }
    // Review S4: the gate asks the core record itself; none = no writes.
    let reason = |g: &WriteGate, r: &WriteRequest| g.check(r).unwrap_err().0;
    let none = WriteGate {
        core: None,
        ..gate(&open, &[], true)
    };
    assert!(reason(&none, &ok).contains("not recorded"));
    let stamp = FakeCore {
        stamp: false,
        hash: true,
        options: true,
    };
    let g2 = WriteGate {
        core: Some(&stamp),
        ..gate(&open, &[], true)
    };
    assert!(reason(&g2, &ok).contains("core changed"));
    // A changed hash with the same stamp: refused for set-once and restore
    // (full re-hash), not looked at for a freeze tick (stamp only).
    let hash = FakeCore {
        stamp: true,
        hash: false,
        options: true,
    };
    let held = [ActiveEntry {
        span: Span::of(0x5c78, 1),
    }];
    let g3 = WriteGate {
        core: Some(&hash),
        ..gate(&open, &held, true)
    };
    let restore = request(0x5c78, Value::U8(3), WriteKind::Restore);
    let tick = request(0x5c78, Value::U8(3), WriteKind::FreezeTick);
    assert!(reason(&g3, &restore).contains("core changed"));
    assert!(g3.check(&tick).is_ok());
    let options = FakeCore {
        stamp: true,
        hash: true,
        options: false,
    };
    let g4 = WriteGate {
        core: Some(&options),
        ..gate(&open, &[], true)
    };
    assert!(reason(&g4, &ok).contains("settings changed"));
    // ROM, the end of RAM, past 2^32, across a page.
    assert!(
        g.check(&request(0x0000, Value::U8(3), WriteKind::SetOnce))
            .is_err()
    );
    assert!(g.check(&request(0xfffe, le(1), WriteKind::SetOnce)).is_ok());
    assert!(
        g.check(&request(0xffff, le(1), WriteKind::SetOnce))
            .is_err()
    );
    assert!(
        g.check(&request(u32::MAX, le(1), WriteKind::SetOnce))
            .is_err()
    );
    assert!(
        g.check(&request(0x7fff, le(1), WriteKind::SetOnce))
            .is_err()
    );
    // The wrong or an unknown byte order.
    let big = Value::U16 {
        value: 1,
        order: Order::Big,
    };
    assert!(g.check(&request(0x6000, big, WriteKind::SetOnce)).is_err());
    let unknown = WriteGate {
        byte_order: None,
        ..gate(&open, &[], true)
    };
    assert!(
        unknown
            .check(&request(0x6000, le(1), WriteKind::SetOnce))
            .is_err()
    );
    // Not paused: set-once and restore refused.
    let running = gate(&open, &[], false);
    assert!(running.check(&ok).is_err());
    assert!(
        running
            .check(&request(0x5c78, Value::U8(3), WriteKind::Restore))
            .is_err()
    );
    // A freeze tick may run while playing, but only for a held entry.
    let tick = request(0x5c78, Value::U8(3), WriteKind::FreezeTick);
    assert!(running.check(&tick).is_err());
    let held = [ActiveEntry {
        span: Span::of(0x5c78, 1),
    }];
    assert!(gate(&open, &held, false).check(&tick).is_ok());
    // A set-once write onto a held value is an overlap.
    assert!(gate(&open, &held, true).check(&ok).is_err());
    // Overlap with another held entry.
    let near = [ActiveEntry {
        span: Span::of(0x5c77, 2),
    }];
    assert!(gate(&open, &near, true).check(&ok).is_err());
    // A closed lock refuses all, with its first reason.
    let mut closed = WriteLock::Open;
    closed.close("read-back differed");
    closed.close("a later reason");
    let e = gate(&closed, &[], true).check(&ok).unwrap_err();
    assert!(e.0.contains("read-back differed"), "{e:?}");
}

#[test]
fn at_most_four_entries_are_held() {
    let active: Vec<ActiveEntry> = (0..4)
        .map(|i| ActiveEntry {
            span: Span::of(0x6000 + i * 4, 1),
        })
        .collect();
    assert!(may_hold(&active[..3], Span::of(0x7000, 1)).is_ok());
    assert!(may_hold(&active, Span::of(0x7000, 1)).is_err());
    assert!(may_hold(&active[..3], Span::of(0x6004, 1)).is_err());
    // A paused set-once write elsewhere is not limited by the held count.
    let open = WriteLock::Open;
    let g = gate(&open, &active, true);
    assert!(
        g.check(&request(0x7000, Value::U8(1), WriteKind::SetOnce))
            .is_ok()
    );
}

#[test]
fn the_batch_is_one_text_in_the_designed_order() {
    let b = batch(request(0x5c78, Value::U8(3), WriteKind::SetOnce)).unwrap();
    assert_eq!(
        b.text,
        "GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5c78 1\n\
         WRITE_CORE_MEMORY 5c78 03\nREAD_CORE_MEMORY 5c78 1\nGET_STATUS\n"
    );
    let be = Value::U16 {
        value: 0x1234,
        order: Order::Big,
    };
    let b = batch(request(0x6000, be, WriteKind::SetOnce)).unwrap();
    assert!(b.text.contains("WRITE_CORE_MEMORY 6000 12 34\n"));
    assert!(b.text.contains("READ_CORE_MEMORY 6000 2\n"));
}

#[test]
fn a_batch_needs_the_profiles_measured_canary_and_a_known_crc() {
    let req = || request(0x5c78, Value::U8(3), WriteKind::SetOnce);
    // The measured Fuse 48K canary: the test canary (another span) is
    // refused, the measured one is accepted.
    let e = Batch::build(GateOk::for_test(req(), PROFILE), identity(), canary()).unwrap_err();
    assert!(e.0.contains("not this machine's"), "{e:?}");
    let measured = Canary {
        address: 0x3868,
        bytes: FUSE_48K_CANARY.to_vec(),
    };
    let b = Batch::build(
        GateOk::for_test(req(), PROFILE),
        identity(),
        measured.clone(),
    )
    .unwrap();
    assert!(b.text.contains("READ_CORE_MEMORY 3868 16\n"), "{}", b.text);
    // One wrong byte, or the 128K ROM 1 bytes at that span, are refused.
    let mut wrong = measured.clone();
    wrong.bytes[15] = 0xC9;
    assert!(Batch::build(GateOk::for_test(req(), PROFILE), identity(), wrong).is_err());
    // Not the ROM alone: the 48K profile also needs P-RAMT = 0xFFFF (a 16K
    // machine, measured, has 0x7FFF there).
    assert_eq!(profile_ram_fact(PROFILE), Some((0x5cb4, &[0xff, 0xff][..])));
    // Any other profile has no canary at all.
    let e = Batch::build(
        GateOk::for_test(req(), "atari-st-hatari"),
        identity(),
        measured,
    )
    .unwrap_err();
    assert!(e.0.contains("not measured"), "{e:?}");
    let c = canary();
    let span = Span::of(0, 4);
    let build = |id: SessionIdentity, c: Canary, span: Span, bytes: &[u8]| {
        Batch::build_with_canary(GateOk::for_test(req(), PROFILE), id, c, span, bytes)
    };
    let mut zero = identity();
    zero.crc32 = 0;
    assert!(build(zero, c.clone(), span, &c.bytes).is_err());
    // Not the profile's span, other bytes, empty, or in writable RAM.
    assert!(build(identity(), c.clone(), Span::of(0, 5), &c.bytes).is_err());
    assert!(build(identity(), c.clone(), span, &[0, 0, 0, 0]).is_err());
    let empty = Canary {
        address: 0,
        bytes: vec![],
    };
    assert!(build(identity(), empty, Span::of(0, 0), &[]).is_err());
    let long = Canary {
        address: 0,
        bytes: vec![1; 65],
    };
    assert!(build(identity(), long, Span::of(0, 65), &[1; 65]).is_err());
    let ram = Canary {
        address: 0x4000,
        bytes: vec![1],
    };
    assert!(build(identity(), ram, Span::of(0x4000, 1), &[1]).is_err());
}

#[test]
fn a_batch_passes_only_when_every_reply_is_exact() {
    let b = batch(request(0x5c78, Value::U8(3), WriteKind::SetOnce)).unwrap();
    let good = good_replies(0x5c78, vec![9], vec![3]);
    assert_eq!(
        b.verify(&good),
        Ok(BatchOk {
            before: vec![9],
            paused: true
        })
    );
    let mut cases: Vec<(&str, BatchReplies)> = Vec::new();
    let mut with = |what: &'static str, change: &dyn Fn(&mut BatchReplies)| {
        let mut r = good.clone();
        change(&mut r);
        cases.push((what, r));
    };
    let content = |s: &mut Status, f: &dyn Fn(&mut ContentStatus)| {
        if let Status::Content(c) = s {
            f(c);
        }
    };
    with("not paused before", &|r| r.status_before = status(false));
    with("playing after a set-once write", &|r| {
        r.status_after = status(false)
    });
    with("no game before", &|r| r.status_before = Status::Contentless);
    with("no game after", &|r| r.status_after = Status::Contentless);
    with("other crc", &|r| {
        content(&mut r.status_before, &|c| c.crc32 = 0x5f82_7fbd)
    });
    with("zero crc", &|r| {
        content(&mut r.status_after, &|c| c.crc32 = 0)
    });
    with("other game", &|r| {
        content(&mut r.status_after, &|c| c.basename = "other".into())
    });
    with("other core", &|r| {
        content(&mut r.status_before, &|c| c.system = "other".into())
    });
    with("canary changed", &|r| {
        r.canary = MemoryReply::Bytes {
            address: 0,
            bytes: vec![0xf3, 0xaf, 0x11, 0xfe],
        }
    });
    with("canary truncated", &|r| {
        r.canary = MemoryReply::Bytes {
            address: 0,
            bytes: vec![0xf3, 0xaf],
        }
    });
    with("canary other address", &|r| {
        r.canary = MemoryReply::Bytes {
            address: 1,
            bytes: canary().bytes,
        }
    });
    with("canary refused", &|r| {
        r.canary = MemoryReply::Refused {
            address: 0,
            message: "no descriptor for address".into(),
        }
    });
    with("pre-read other address", &|r| {
        r.pre_read = MemoryReply::Bytes {
            address: 0x5c79,
            bytes: vec![9],
        }
    });
    with("short write", &|r| {
        r.write = WriteReply::Written {
            address: 0x5c78,
            count: 0,
        }
    });
    with("write count 2 for a byte", &|r| {
        r.write = WriteReply::Written {
            address: 0x5c78,
            count: 2,
        }
    });
    with("write refused", &|r| {
        r.write = WriteReply::Refused {
            address: 0x5c78,
            message: "descriptor data is readonly".into(),
        }
    });
    with("write other address", &|r| {
        r.write = WriteReply::Written {
            address: 0x5c79,
            count: 1,
        }
    });
    with("read-back differs", &|r| {
        r.read_back = MemoryReply::Bytes {
            address: 0x5c78,
            bytes: vec![4],
        }
    });
    with("read-back truncated", &|r| {
        r.read_back = MemoryReply::Bytes {
            address: 0x5c78,
            bytes: vec![],
        }
    });
    with("read-back other address", &|r| {
        r.read_back = MemoryReply::Bytes {
            address: 0x5c79,
            bytes: vec![3],
        }
    });
    with("read-back refused", &|r| {
        r.read_back = MemoryReply::Refused {
            address: 0x5c78,
            message: "no descriptor for address".into(),
        }
    });
    for (what, replies) in cases {
        assert!(b.verify(&replies).is_err(), "{what} passed");
    }
}

#[test]
fn a_freeze_tick_may_run_while_playing_but_must_still_read_back_exactly() {
    let b = batch(request(0x6000, Value::U8(5), WriteKind::FreezeTick)).unwrap();
    let mut r = good_replies(0x6000, vec![4], vec![5]);
    r.status_before = status(false);
    r.status_after = status(false);
    assert_eq!(
        b.verify(&r),
        Ok(BatchOk {
            before: vec![4],
            paused: false
        })
    );
    r.read_back = MemoryReply::Bytes {
        address: 0x6000,
        bytes: vec![4],
    };
    assert!(b.verify(&r).is_err());
}

#[test]
fn evidence_keeps_the_request_the_bytes_and_the_replies() {
    let b = batch(request(0x5c78, Value::U8(3), WriteKind::SetOnce)).unwrap();
    let f = SeriousFailure {
        reason: "read-back differs".into(),
    };
    let e = b.evidence("WRITE_CORE_MEMORY 5c78 1\n", &f);
    assert_eq!(e.session, SESSION);
    assert_eq!(e.identity, identity());
    assert_eq!(e.profile_id, PROFILE);
    assert_eq!(e.command_text, b.text);
    assert_eq!(e.canary, canary());
    assert!(e.replies.contains("5c78") && e.reason == "read-back differs");
    let text = e.render("2026-11-27T10:00:00Z");
    for part in [
        "time: 2026-11-27T10:00:00Z",
        "session: session-0123456789abcdef",
        "crc32 5f827fbc",
        "SetOnce at 0x5c78",
        "reason: read-back differs",
        "write lock is closed",
        "  WRITE_CORE_MEMORY 5c78 03\n",
        "replies:\n  WRITE_CORE_MEMORY 5c78 1\n",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // Control characters from RetroArch are shown escaped.
    let e = b.evidence("GET_STATUS PAUSED x\r\u{1b}[2Jfake: line\n", &f);
    let text = e.render("t");
    assert!(!text.contains('\r') && !text.contains('\u{1b}'), "{text}");
    assert!(
        text.contains("  GET_STATUS PAUSED x\\r\\u{1b}[2Jfake: line\n"),
        "{text}"
    );
}

#[test]
fn only_a_content_file_that_fixes_48k_skips_the_per_write_memory_size() {
    use std::path::Path;
    let mut v1 = vec![0u8; 30 + 100];
    v1[6] = 0x34; // a program counter: version 1, always 48K
    assert!(content_fixes_48k(Path::new("Jet Set Willy.z80"), &v1));
    assert!(content_fixes_48k(Path::new("JSW.Z80"), &v1));
    let mut v3 = vec![0u8; 86 + 100];
    v3[30] = 54;
    for (hw, yes) in [(0, true), (1, true), (3, false), (4, false), (9, false)] {
        v3[34] = hw;
        assert_eq!(content_fixes_48k(Path::new("g.z80"), &v3), yes, "hw {hw}");
    }
    v3[30] = 99; // an unknown header length: not trusted
    v3[34] = 0;
    assert!(!content_fixes_48k(Path::new("g.z80"), &v3));
    assert!(content_fixes_48k(Path::new("g.sna"), &vec![0; 49_179]));
    assert!(!content_fixes_48k(Path::new("g.sna"), &vec![0; 131_103]));
    assert!(!content_fixes_48k(Path::new("g.tap"), &v1));
    assert!(!content_fixes_48k(Path::new("g.tzx"), &v1));
    assert!(!content_fixes_48k(Path::new("g.z80"), &[0; 10]));
}

/// A 128K batch carries one of the two measured ROMs' bytes, and the fact
/// must be of the same ROM.
#[test]
fn a_spectrum_128k_write_needs_the_bytes_of_one_measured_rom() {
    let req = || request(0x5c78, Value::U8(3), WriteKind::SetOnce);
    for rom in &FUSE_128K_ROMS {
        let canary = Canary {
            address: ROM_128K_CANARY.start,
            bytes: rom.canary.to_vec(),
        };
        let b = Batch::build(
            GateOk::for_test(req(), SPECTRUM_128K),
            identity(),
            canary.clone(),
        )
        .unwrap();
        assert!(b.text.contains("READ_CORE_MEMORY 3868 16\n"), "{}", b.text);
        for other in &FUSE_128K_ROMS {
            let fact = |address: u32, may_differ: bool| MachineFact {
                address,
                bytes: other.start.to_vec(),
                may_differ,
                what: "ROM",
            };
            let same = std::ptr::eq(rom, other);
            assert_eq!(
                fact_is_profiles(SPECTRUM_128K, &canary, &fact(0, false)),
                same
            );
            assert!(!fact_is_profiles(SPECTRUM_128K, &canary, &fact(0, true)));
            assert!(!fact_is_profiles(SPECTRUM_128K, &canary, &fact(16, false)));
        }
    }
    // The 48K ROM's bytes are another machine's.
    let e = Batch::build(
        GateOk::for_test(req(), SPECTRUM_128K),
        identity(),
        Canary {
            address: 0x3868,
            bytes: FUSE_48K_CANARY.to_vec(),
        },
    )
    .unwrap_err();
    assert!(e.0.contains("not this machine's"), "{e:?}");
}

#[test]
fn only_a_whole_128k_rom_binds_a_128k_session() {
    // A +2 ROM 1 has the same short check bytes; the whole ROM decides.
    let mut like_plus2 = vec![0u8; 0x4000];
    like_plus2[..16].copy_from_slice(&FUSE_128K_ROMS[1].start);
    like_plus2[0x3868..0x3878].copy_from_slice(&FUSE_128K_ROMS[1].canary);
    let e = rom_128k(
        &like_plus2,
        std::path::Path::new("g.sna"),
        &vec![0; 131_103],
    )
    .unwrap_err();
    assert!(e.contains("another machine's"), "{e}");
    assert!(rom_128k(&[], std::path::Path::new("g.sna"), &vec![0; 131_103]).is_err());
}

/// Manic Miner's snapshot already holds other bytes at P-RAMT when it is
/// loaded; its format allows only a 48K. A tape proves nothing by itself.
#[test]
fn a_48k_snapshot_may_have_used_the_memory_size_variable() {
    let fact = |may_differ| MachineFact {
        address: 0x5CB4,
        bytes: vec![0xFF, 0xFF],
        may_differ,
        what: "memory size",
    };
    assert!(fact(true).holds(&[0xFF, 0xFF]) && fact(false).holds(&[0xFF, 0xFF]));
    assert!(fact(true).holds(&[0x02, 0x02]));
    assert!(!fact(false).holds(&[0x02, 0x02]) && !fact(false).holds(&[0xFF, 0x7F]));
    assert!(!fact(true).holds(&[]), "an answer is still needed");
}

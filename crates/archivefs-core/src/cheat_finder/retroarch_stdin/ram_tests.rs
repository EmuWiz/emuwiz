//! Stage A: the verified CORE_RAM route and the live log (R1, N6), against a
//! mock that behaves like RetroArch 1.21.0, its lack of checks included.

use std::io::Write;
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::backend::{RetroArchStdinBackend, StdinOptions};
use super::link::Link;
use super::mock::{MockHandle, MockRam, MockRamSeen, MockRetroArch};
use super::registrations::{BARRIER_BYTES, ErrorLog, MAX_LOG_LINE};
use crate::cheat_finder::core_ram::{RegionKind, Row, binding};
use crate::cheat_finder::{finder, profiles};

const ROW: &str =
    "[INFO] [RCHEEVOS]: Registered 0x20000 bytes of SYSTEM RAM at $000000 (offset 0x000000)\n";

fn snes() -> MockRam {
    MockRam {
        system: "super_nes",
        regions: vec![(
            "SYSTEM RAM",
            (0..0x2_0000u32).map(|i| (i % 251) as u8).collect(),
        )],
        ..MockRam::default()
    }
}

fn mega_drive() -> MockRam {
    MockRam {
        system: "mega_drive",
        regions: vec![
            (
                "SYSTEM RAM",
                (0..0x1_0000u32).map(|i| (i % 251) as u8).collect(),
            ),
            ("SRAM", vec![0; 0x1_0000]),
        ],
        ..MockRam::default()
    }
}

type Connected = (
    RetroArchStdinBackend,
    MockHandle,
    std::sync::Arc<std::sync::Mutex<MockRamSeen>>,
);

fn connect(profile: &str, ram: MockRam) -> Result<Connected, String> {
    let mock = MockRetroArch::spectrum().with_ram(ram);
    let seen = mock.ram_seen();
    let mut handle = mock.start();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let log = ErrorLog::new(handle.stderr.take().unwrap().into(), 1024).unwrap();
    let mut options: StdinOptions = finder::stdin_options(profiles::by_id(profile).unwrap(), true);
    options.startup_timeout = Duration::from_secs(5);
    let link = Link::new(handle.stdin.try_clone().unwrap(), stdout);
    RetroArchStdinBackend::connect_with_log(link, options, Some(log))
        .map(|b| (b, handle, seen))
        .map_err(|e| e.to_string())
}

fn refused(profile: &str, ram: MockRam) -> String {
    match connect(profile, ram) {
        Ok(_) => panic!("accepted"),
        Err(why) => why,
    }
}

#[test]
fn verified_memory_is_read_at_the_machines_addresses() {
    let (mut b, _h, seen) = connect("snes-snes9x", snes()).unwrap();
    assert_eq!(b.segments(), &[(0x7E_0000, 0x2_0000)]);
    let r = b.read(0x7E_0005, 4).unwrap();
    assert_eq!((r.echoed_addr, r.bytes), (0x7E_0005, vec![5, 6, 7, 8]));
    // Longer than one command may be, and clipped at the end of the memory.
    let all = b.read(0x7E_0000, 65_521).unwrap().bytes;
    assert!(all.len() == 65_521 && all[65_520] == (65_520 % 251) as u8);
    assert_eq!(b.read(0x7F_FFFE, 16).unwrap().bytes.len(), 2);
    for outside in [
        0,
        0x7D_FFFF,
        0x80_0000,
        u64::from(u32::MAX),
        1 << 32,
        u64::MAX,
    ] {
        assert!(b.read(outside, 1).is_err(), "{outside:#x}");
    }
    assert_eq!(seen.lock().unwrap().overruns, 0);
    assert!(seen.lock().unwrap().writes.is_empty());
}

#[test]
fn mega_drive_words_are_put_in_the_machines_order() {
    let (mut b, _h, seen) = connect("mega-drive-genesis-plus-gx", mega_drive()).unwrap();
    // RetroArch's bytes are 0 1 2 3 4 5: the machine sees 1 0 3 2 5 4.
    for (at, n, want) in [
        (0u64, 6usize, vec![1u8, 0, 3, 2, 5, 4]),
        (1, 1, vec![0]),
        (1, 2, vec![0, 3]),
        (3, 4, vec![2, 5, 4, 7]),
    ] {
        assert_eq!(b.read(0xFF_0000 + at, n).unwrap().bytes, want, "{at} {n}");
    }
    assert_eq!(b.read(0xFF_FFFF, 8).unwrap().bytes.len(), 1);
    assert_eq!(seen.lock().unwrap().overruns, 0);
}

fn nintendo_64() -> MockRam {
    MockRam {
        system: "nintendo_64",
        regions: vec![
            (
                "SYSTEM RAM",
                (0..0x80_0000u32).map(|i| (i % 251) as u8).collect(),
            ),
            ("SRAM", vec![0; 0x4_8800]),
        ],
        ..MockRam::default()
    }
}

#[test]
fn nintendo_64_words_are_reversed_into_the_machines_order() {
    let (mut b, _h, seen) = connect("nintendo-64-parallel-n64", nintendo_64()).unwrap();
    assert_eq!(b.segments(), &[(0, 0x80_0000)]);
    // RetroArch's bytes are 0 1 2 3 4 5 6 7: the machine sees 3 2 1 0 7 6 5 4.
    for (at, n, want) in [
        (0u64, 8usize, vec![3u8, 2, 1, 0, 7, 6, 5, 4]),
        (1, 1, vec![2]),
        // Unaligned, across a word boundary.
        (2, 4, vec![1, 0, 7, 6]),
        (3, 2, vec![0, 7]),
    ] {
        assert_eq!(b.read(at, n).unwrap().bytes, want, "{at} {n}");
    }
    // Every machine byte is RetroArch's byte at wire(address).
    let n64 = binding("nintendo-64-parallel-n64").unwrap();
    let raw = |o: u32| (o % 251) as u8;
    for a in [0u64, 5, 0x33_B21D, 0x33_B21E, 0x7F_FFFC, 0x7F_FFFF] {
        let w = n64.wire(a).unwrap();
        assert_eq!(b.read(a, 1).unwrap().bytes, vec![raw(w)], "{a:#x}");
    }
    // Clipped at the end of the work memory, never into save RAM.
    assert_eq!(
        b.read(0x7F_FFFE, 8).unwrap().bytes,
        vec![raw(0x7F_FFFD), raw(0x7F_FFFC)]
    );
    assert!(b.read(0x80_0000, 1).is_err());
    assert_eq!(seen.lock().unwrap().overruns, 0);
    assert!(seen.lock().unwrap().writes.is_empty());
}

#[test]
fn only_the_proved_part_is_searched() {
    let pce = MockRam {
        system: "pc_engine",
        regions: vec![("SYSTEM RAM", vec![7; 0x8000]), ("SRAM", vec![0; 0x800])],
        ..MockRam::default()
    };
    let (mut b, _h, _) = connect("pc-engine-mednafen-pce-fast", pce).unwrap();
    assert_eq!(b.segments(), &[(0x1F_0000, 0x2000)]);
    assert!(b.read(0x1F_2000, 1).is_err());
}

/// N6: anything but one plain registration set, at the right moment, refuses
/// the session.
/// RetroArch 1.22 drops the colon after `[RCHEEVOS]` (measured 2026-12-13);
/// its version alone refuses nothing.
#[test]
fn the_memory_report_of_retroarch_1_22_is_read() {
    let newer = ROW.replace("[RCHEEVOS]:", "[RCHEEVOS]");
    assert_ne!(newer, ROW);
    let ram = MockRam {
        log_instead: Some(vec![newer]),
        ..snes()
    };
    let (b, _h, _seen) = connect("snes-snes9x", ram).unwrap();
    assert!(b.ram_map().is_some());
}

#[test]
fn a_session_is_refused_unless_the_memory_report_is_exact() {
    let instead = |lines: &[&str]| MockRam {
        log_instead: Some(lines.iter().map(|l| l.to_string()).collect()),
        ..snes()
    };
    let off = |n: usize| MockRam {
        regions: vec![("SYSTEM RAM", vec![0; n])],
        ..snes()
    };
    let cases = [
        // Forged before the first read; missing; repeated; unreadable.
        MockRam {
            log_before: vec![ROW.into()],
            ..snes()
        },
        MockRam {
            log_before: vec![ROW.into()],
            log_instead: Some(vec![]),
            ..snes()
        },
        instead(&[]),
        instead(&[ROW, ROW]),
        instead(&[
            "noise\n",
            "[RCHEEVOS]: Registered 0x20000 bytes of SYSTEM RAM\n",
        ]),
        // A split line: another thread's text between RetroArch's two writes.
        instead(&["[INFO] [INFO] hello\n", &ROW[7..]]),
        // A core's own line at that exact moment, with a line break in it.
        instead(&[ROW, "game said:\n", ROW]),
        // Out of order, or save RAM first.
        MockRam {
            regions: vec![("SRAM", vec![0; 0x100]), ("SYSTEM RAM", vec![0; 0x2_0000])],
            ..snes()
        },
        // One byte off, both ways; nothing at all.
        off(0x1_FFFF),
        off(0x2_0001),
        off(0),
        // Memory the report names but that is not there (a NULL region).
        MockRam {
            refuse: Some(0),
            ..snes()
        },
        MockRam {
            refuse: Some(0x1_FFFF),
            ..snes()
        },
        // The report says less than there is: the byte after it answers.
        MockRam {
            regions: vec![("SYSTEM RAM", vec![0; 0x2_0000]), ("SRAM", vec![0; 0x100])],
            log_instead: Some(vec![ROW.into()]),
            ..snes()
        },
        // A line no barrier should see again; the log ends; a reset.
        MockRam {
            log_after_first_reply: vec![ROW.into()],
            ..snes()
        },
        MockRam {
            close_log_after_reads: Some(1),
            ..snes()
        },
        MockRam {
            reset_after_reads: Some(1),
            ..snes()
        },
        MockRam {
            reset_after_reads: Some(3),
            ..snes()
        },
        // A line that is too long to be read.
        MockRam {
            log_before: vec!["x".repeat(MAX_LOG_LINE + 1) + "\n"],
            ..snes()
        },
    ];
    for (i, ram) in cases.into_iter().enumerate() {
        let why = refused("snes-snes9x", ram);
        assert!(!why.is_empty(), "case {i}");
    }
    // Another machine than the profile's, and another memory size.
    assert!(refused("mega-drive-picodrive", snes()).contains("system"));
    let sms = MockRam {
        regions: vec![("SYSTEM RAM", vec![0; 0x2000]), ("SRAM", vec![0; 0x2000])],
        ..mega_drive()
    };
    assert!(refused("mega-drive-genesis-plus-gx", sms).contains("not the measured one"));
}

#[test]
fn without_a_live_log_nothing_is_read() {
    let mock = MockRetroArch::spectrum().with_ram(snes());
    let mut handle = mock.start();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let options = finder::stdin_options(profiles::by_id("snes-snes9x").unwrap(), true);
    let link = Link::new(handle.stdin.try_clone().unwrap(), stdout);
    assert!(RetroArchStdinBackend::connect(link, options).is_err());
}

#[test]
fn a_reset_in_the_session_ends_reading() {
    let ram = MockRam {
        reset_after_reads: Some(8),
        ..snes()
    };
    let (mut b, _h, seen) = connect("snes-snes9x", ram).unwrap();
    // Four reads verified the memory; three more are fine.
    for _ in 0..3 {
        b.read(0x7E_0000, 1).unwrap();
    }
    // The eighth answers after the reset was logged: not trusted.
    assert!(b.read(0x7E_0000, 1).is_err());
    let before = seen.lock().unwrap().memory.len();
    assert!(b.read(0x7E_0000, 1).is_err(), "and none after it");
    assert_eq!(before, 0x2_0000);
}

#[test]
fn a_lost_log_in_the_session_ends_reading() {
    let ram = MockRam {
        close_log_after_reads: Some(6),
        ..snes()
    };
    let (mut b, _h, _) = connect("snes-snes9x", ram).unwrap();
    b.read(0x7E_0000, 1).unwrap();
    let _ = b.read(0x7E_0000, 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while b.read(0x7E_0000, 1).is_ok() {
        assert!(Instant::now() < deadline, "the closed log was not noticed");
    }
}

/// The live log itself: nothing is lost whoever reads it, partial lines wait,
/// and a flood or an end is an end.
#[test]
fn the_log_is_counted_whoever_reads_it() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let log = ErrorLog::new(reader.into(), 16).unwrap();
    assert_eq!(log.barrier(), Default::default());
    writer.write_all(&ROW.as_bytes()[..20]).unwrap();
    assert_eq!(log.barrier().lines, 0, "half a line is not a line");
    writer.write_all(&ROW.as_bytes()[20..]).unwrap();
    let seen = log.barrier();
    assert_eq!(seen.lines, 1);
    assert_eq!(
        seen.rows,
        [Row {
            len: 0x2_0000,
            kind: RegionKind::SystemRam,
            start: 0
        }]
    );
    // A thread draining at the same time loses nothing.
    let thread = {
        let log = log.clone();
        std::thread::spawn(move || log.drain_to_end())
    };
    for i in 0..500u64 {
        writer.write_all(b"[INFO] noise\n").unwrap();
        writer.write_all(ROW.as_bytes()).unwrap();
        assert_eq!(log.barrier().lines, i + 2);
    }
    assert!(log.barrier().closed.is_none());
    drop(writer);
    assert_eq!(thread.join().unwrap(), &ROW.as_bytes()[..16]);
    assert!(log.barrier().closed.is_some());
}

#[test]
fn a_flooded_log_fails_closed() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let log = ErrorLog::new(reader.into(), 0).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let flood = std::thread::spawn(move || {
        let chunk = b"noise\n".repeat(4096);
        let mut sent = 0;
        while !flag.load(std::sync::atomic::Ordering::SeqCst) && sent < 64 * BARRIER_BYTES {
            if writer.write_all(&chunk).is_err() {
                break;
            }
            sent += chunk.len();
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let closed = loop {
        let seen = log.barrier();
        if seen.closed.is_some() || Instant::now() > deadline {
            break seen.closed;
        }
    };
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    // Let a writer blocked on a full pipe finish.
    while !flood.is_finished() {
        log.barrier();
    }
    assert!(closed.is_some());
}

#[test]
fn every_binding_has_its_profile_and_the_same_range() {
    for b in crate::cheat_finder::core_ram::BINDINGS {
        let p = profiles::by_id(b.profile_id).unwrap();
        assert_eq!(
            p.required_map,
            [(u64::from(b.base), u64::from(b.proved_len))],
            "{}",
            p.id
        );
        assert!(p.areas_cover_map());
        assert_eq!(finder::stdin_options(p, false).core_ram, binding(p.id));
    }
}

// ---- Guarded writes (W1, W2, N2, N4, N6).

use crate::cheat_finder::core_ram::RamMap;
use crate::cheat_finder::write::{
    ActiveEntry, CoreCheck, SessionIdentity, SessionState, Span, Value, WriteKind, WriteLock,
    WriteRequest,
};
use crate::cheat_finder::write_op::{GateInputs, RamProof, WriteOutcome, ram_write_once};

struct Core(bool);
impl CoreCheck for Core {
    fn core_unchanged(&self) -> bool {
        self.0
    }
    fn core_hash_unchanged(&self) -> bool {
        self.0
    }
    fn options_unchanged(&self) -> bool {
        self.0
    }
}

struct Rig {
    b: RetroArchStdinBackend,
    _h: MockHandle,
    seen: std::sync::Arc<std::sync::Mutex<MockRamSeen>>,
    lock: WriteLock,
    proved: bool,
    core: bool,
    crc: u32,
    active: Vec<ActiveEntry>,
    profile: &'static str,
}

fn rig(profile: &'static str, ram: MockRam) -> Rig {
    let mock = MockRetroArch::spectrum().with_ram(ram);
    let seen = mock.ram_seen();
    let mut handle = mock.start();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let log = ErrorLog::new(handle.stderr.take().unwrap().into(), 1024).unwrap();
    let options = finder::stdin_options(profiles::by_id(profile).unwrap(), true);
    let pipe = super::link::BoundedPipe::new(
        handle.stdin.try_clone().unwrap(),
        super::link::BATCH_TIMEOUT,
    );
    let mut b = RetroArchStdinBackend::connect_with_log(
        Link::new_bounded(pipe, stdout),
        options,
        Some(log),
    )
    .unwrap();
    b.pause().unwrap();
    Rig {
        b,
        _h: handle,
        seen,
        lock: WriteLock::Open,
        proved: false,
        core: true,
        crc: 0x5f82_7fbc,
        active: vec![],
        profile,
    }
}

impl Rig {
    fn write(&mut self, address: u32, value: u8, kind: WriteKind) -> WriteOutcome {
        let core = Core(self.core);
        let inputs = GateInputs {
            session: "s",
            state: SessionState::Active,
            profile_id: self.profile,
            core: Some(&core),
            byte_order: None,
            active: &self.active,
            pause_confirmed: true,
            wram1: false,
        };
        let request = WriteRequest {
            session: "s".into(),
            address,
            value: Value::U8(value),
            kind,
        };
        let identity = SessionIdentity {
            session: "s".into(),
            system: binding(self.profile).unwrap().system.into(),
            basename: "frogger".into(),
            crc32: self.crc,
        };
        let (link, map, log) = self.b.ram_parts().unwrap();
        let out = ram_write_once(
            link,
            &mut self.lock,
            &inputs,
            &request,
            identity,
            RamProof {
                map,
                log,
                proved: self.proved,
            },
            Duration::from_secs(2),
        );
        self.proved |= matches!(out, WriteOutcome::Written(_));
        out
    }

    fn set(&mut self, address: u32, value: u8) -> WriteOutcome {
        self.write(address, value, WriteKind::SetOnce)
    }

    fn writes(&self) -> Vec<String> {
        self.seen.lock().unwrap().writes.clone()
    }

    fn at(&self, offset: usize) -> u8 {
        self.seen.lock().unwrap().memory[offset]
    }

    fn nothing_was_written(&self) {
        assert!(self.writes().is_empty(), "{:?}", self.writes());
        assert_eq!(self.seen.lock().unwrap().overruns, 0);
    }
}

#[test]
fn one_byte_is_written_at_the_machines_address() {
    let mut r = rig("snes-snes9x", snes());
    let WriteOutcome::Written(ok) = r.set(0x7E_0010, 200) else {
        panic!()
    };
    assert_eq!(ok.before, [0x10]);
    assert_eq!(r.writes(), ["WRITE_CORE_RAM 10 c8"]);
    assert_eq!((r.at(0x0f), r.at(0x10), r.at(0x11)), (0x0f, 200, 0x11));
    // Both ends of the memory: one neighbour, nothing beyond it.
    for (address, offset) in [(0x7E_0000, 0), (0x7F_FFFF, 0x1_FFFF)] {
        assert!(matches!(r.set(address, 77), WriteOutcome::Written(_)));
        assert_eq!(r.at(offset), 77);
    }
    assert_eq!(r.seen.lock().unwrap().overruns, 0);

    let mut md = rig("mega-drive-genesis-plus-gx", mega_drive());
    assert!(matches!(md.set(0xFF_0000, 99), WriteOutcome::Written(_)));
    assert_eq!(
        (md.at(0), md.at(1)),
        (0, 99),
        "the swapped byte of the word"
    );
    assert_eq!(md.b.read(0xFF_0000, 2).unwrap().bytes, [99, 0]);
}

#[test]
fn a_refusal_sends_nothing_and_keeps_the_lock() {
    let mut r = rig("snes-snes9x", snes());
    for address in [0, 0x7D_FFFF, 0x80_0000, u32::MAX] {
        assert!(matches!(r.set(address, 1), WriteOutcome::Refused(_)));
    }
    // The first change must change something.
    assert!(matches!(r.set(0x7E_0010, 0x10), WriteOutcome::Refused(_)));
    // A held value is not written before one is held.
    assert!(matches!(
        r.write(0x7E_0010, 1, WriteKind::FreezeTick),
        WriteOutcome::Refused(_)
    ));
    // Another core, or another program (the live check is part of it).
    r.core = false;
    assert!(matches!(r.set(0x7E_0010, 1), WriteOutcome::Refused(_)));
    r.core = true;
    r.nothing_was_written();
    assert!(r.lock.is_open());
    assert!(matches!(r.set(0x7E_0010, 1), WriteOutcome::Written(_)));
    // Once a change arrived, the same value may be written again.
    assert!(matches!(r.set(0x7E_0010, 1), WriteOutcome::Written(_)));
    // CALIBURN: 16-bit values are written now, as one aligned run; a value
    // the map refuses (here: not aligned) still sends nothing and keeps the
    // lock open.
    let core = Core(true);
    let inputs = GateInputs {
        session: "s",
        state: SessionState::Active,
        profile_id: "snes-snes9x",
        core: Some(&core),
        byte_order: Some(crate::cheat_finder::write::Order::Little),
        active: &[],
        pause_confirmed: true,
        wram1: false,
    };
    let request = WriteRequest {
        session: "s".into(),
        address: 0x7E_0011,
        value: Value::U16 {
            value: 1,
            order: crate::cheat_finder::write::Order::Little,
        },
        kind: WriteKind::SetOnce,
    };
    let (link, map, log) = r.b.ram_parts().unwrap();
    let identity = SessionIdentity {
        session: "s".into(),
        system: "super_nes".into(),
        basename: "frogger".into(),
        crc32: 1,
    };
    let proof = RamProof {
        map,
        log,
        proved: true,
    };
    let out = ram_write_once(
        link,
        &mut r.lock,
        &inputs,
        &request,
        identity,
        proof,
        Duration::from_secs(1),
    );
    assert!(matches!(out, WriteOutcome::Refused(_)), "{out:?}");
    assert!(r.lock.is_open());
}

#[test]
fn a_game_with_a_save_chip_has_its_work_memory_written_never_its_save() {
    // Save RAM after the measured work memory (Chrono Trigger's 8 KiB): the
    // work memory is written as on a game without one; save RAM never is.
    let mut ram = snes();
    ram.regions.push(("SRAM", vec![0xAA; 0x2000]));
    let mut r = rig("snes-snes9x", ram);
    assert!(r.b.read(0x7E_0000, 4).is_ok());
    let WriteOutcome::Written(ok) = r.set(0x7E_0010, 200) else {
        panic!()
    };
    assert_eq!(ok.before, [0x10]);
    assert_eq!(r.writes(), ["WRITE_CORE_RAM 10 c8"]);
    // The last work-memory byte, whose neighbour check stops at the end.
    assert!(matches!(r.set(0x7F_FFFF, 77), WriteOutcome::Written(_)));
    assert_eq!(r.at(0x1_FFFF), 77);
    // Past the work memory is not writable, whatever follows it.
    assert!(matches!(r.set(0x80_0000, 1), WriteOutcome::Refused(_)));
    assert_eq!(r.writes().len(), 2);
    assert!(
        (0x2_0000..0x2_2000).all(|o| r.at(o) == 0xAA),
        "save RAM untouched"
    );
    assert_eq!(r.seen.lock().unwrap().overruns, 0);
}

/// N2, N4: whatever happened before the check, nothing is written.
#[test]
fn an_event_before_a_write_stops_it() {
    // Four reads verify the memory; the fifth is the check's own.
    for ram in [
        MockRam {
            reset_after_reads: Some(5),
            ..snes()
        },
        MockRam {
            close_log_after_reads: Some(5),
            ..snes()
        },
        MockRam {
            refuse: Some(0x10),
            ..snes()
        },
        MockRam {
            other_game_after_reads: Some(4),
            ..snes()
        },
    ] {
        let mut r = rig("snes-snes9x", ram);
        let out = r.set(0x7E_0010, 1);
        assert!(matches!(out, WriteOutcome::NotVerified { .. }), "{out:?}");
        r.nothing_was_written();
        assert!(!r.lock.is_open());
        assert!(matches!(r.set(0x7E_0011, 1), WriteOutcome::Refused(_)));
        r.nothing_was_written();
    }
    // Another game by its CRC.
    let mut r = rig("snes-snes9x", snes());
    r.crc ^= 1;
    assert!(matches!(
        r.set(0x7E_0010, 1),
        WriteOutcome::NotVerified { .. }
    ));
    r.nothing_was_written();
    // A running game (a set-once write needs a pause).
    let mut r = rig("snes-snes9x", snes());
    r.b.resume().unwrap();
    assert!(matches!(
        r.set(0x7E_0010, 1),
        WriteOutcome::NotVerified { .. }
    ));
    r.nothing_was_written();
}

/// N2: an event between the check and the batch, the accepted remainder, is
/// seen after it: one byte, then no more.
#[test]
fn an_event_after_the_check_ends_writing() {
    let mut r = rig(
        "snes-snes9x",
        MockRam {
            reset_after_reads: Some(6),
            ..snes()
        },
    );
    let out = r.set(0x7E_0010, 1);
    let WriteOutcome::Failed { evidence, .. } = out else {
        panic!("{out:?}")
    };
    assert!(evidence.command_text.contains("WRITE_CORE_RAM 10 01\n"));
    assert!(!evidence.replies.is_empty());
    assert!(!evidence.render("now").is_empty());
    assert!(!r.lock.is_open());
    assert!(matches!(r.set(0x7E_0011, 1), WriteOutcome::Refused(_)));
    assert_eq!(r.writes().len(), 1);
    assert_eq!(r.seen.lock().unwrap().overruns, 0);
}

#[test]
fn a_write_that_did_not_arrive_ends_writing() {
    let mut r = rig(
        "snes-snes9x",
        MockRam {
            stuck: Some(0x10),
            ..snes()
        },
    );
    assert!(matches!(r.set(0x7E_0010, 1), WriteOutcome::Failed { .. }));
    assert!(!r.lock.is_open());
    assert_eq!(r.writes().len(), 1);
}

#[test]
fn a_held_value_is_checked_on_every_tick() {
    let mut r = rig(
        "snes-snes9x",
        MockRam {
            // Four verify; each write is one check and six batch reads.
            reset_after_reads: Some(4 + 3 * 7 + 1),
            ..snes()
        },
    );
    assert!(matches!(r.set(0x7E_0010, 5), WriteOutcome::Written(_)));
    r.active = vec![ActiveEntry {
        span: Span::of(0x7E_0010, 1),
    }];
    r.b.resume().unwrap();
    for _ in 0..2 {
        assert!(matches!(
            r.write(0x7E_0010, 5, WriteKind::FreezeTick),
            WriteOutcome::Written(_)
        ));
    }
    let n = r.writes().len();
    let out = r.write(0x7E_0010, 5, WriteKind::FreezeTick);
    assert!(matches!(out, WriteOutcome::NotVerified { .. }), "{out:?}");
    assert_eq!(r.writes().len(), n, "the reset was seen before the write");
    assert!(!r.lock.is_open());
}

#[test]
fn the_verified_map_is_the_profiles_own() {
    let mut r = rig("snes-snes9x", snes());
    r.profile = "mega-drive-picodrive";
    assert!(matches!(r.set(0xFF_0010, 1), WriteOutcome::Refused(_)));
    r.nothing_was_written();
    let map: &RamMap = r.b.ram_map().unwrap();
    assert_eq!(map.binding().profile_id, "snes-snes9x");
}

impl Rig {
    /// One freeze tick of the session's own loop ([`super::session::tick_held`])
    /// through the real CORE_RAM write, in `order`.
    fn tick(
        &mut self,
        held: &[super::session::Held],
        order: Option<crate::cheat_finder::write::Order>,
    ) -> (Vec<(super::session::Held, WriteOutcome)>, bool) {
        let core = Core(self.core);
        let profile = self.profile;
        let system = binding(profile).unwrap().system;
        let crc = self.crc;
        let (b, lock, proved) = (&mut self.b, &mut self.lock, &mut self.proved);
        super::session::tick_held(held, "s", order, |request, o, active| {
            let inputs = GateInputs {
                session: "s",
                state: SessionState::Active,
                profile_id: profile,
                core: Some(&core),
                byte_order: o,
                active,
                pause_confirmed: false,
                wram1: false,
            };
            let identity = SessionIdentity {
                session: "s".into(),
                system: system.into(),
                basename: "frogger".into(),
                crc32: crc,
            };
            let (link, map, log) = b.ram_parts().unwrap();
            let out = ram_write_once(
                link,
                lock,
                &inputs,
                request,
                identity,
                RamProof {
                    map,
                    log,
                    proved: *proved,
                },
                Duration::from_secs(2),
            );
            *proved |= matches!(out, WriteOutcome::Written(_));
            out
        })
    }
}

/// CALIBURN #667: a held 16-bit N64 value (big-endian machine) was refused
/// on every tick, because the tick assumed a little-endian machine, and
/// every hold was released. Found on Super Mario 64; this is its regression.
#[test]
fn a_held_16_bit_n64_value_is_put_back_in_the_machines_order() {
    use crate::cheat_finder::write::Order;
    let mut r = rig("nintendo-64-parallel-n64", nintendo_64());
    // A fresh CORE_RAM session holds only after a checked change (the
    // workshop's proving write).
    assert!(matches!(r.set(0x100, 1), WriteOutcome::Written(_)));
    let held = [super::session::Held {
        address: 0x200,
        value: Value::U16 {
            value: 0x1234,
            order: Order::Big,
        },
    }];
    let machine = |r: &mut Rig| r.b.read(0x200, 2).unwrap().bytes;
    for round in 0..3 {
        // The game changes the value (RetroArch offsets of machine 0x200
        // and 0x201 are 0x203 and 0x202: words are reversed).
        {
            let mut seen = r.seen.lock().unwrap();
            seen.memory[0x203] = round;
            seen.memory[0x202] = 0x77;
        }
        assert_ne!(machine(&mut r), [0x12, 0x34]);
        let (out, clean) = r.tick(&held, Some(Order::Big));
        assert!(clean, "round {round}: {out:?}");
        assert!(
            matches!(out[..], [(_, WriteOutcome::Written(_))]),
            "{out:?}"
        );
        assert_eq!(machine(&mut r), [0x12, 0x34], "put back, high byte first");
        assert!(r.lock.is_open());
    }
    // The defect: a tick in the wrong order is refused, nothing is written,
    // and the loop reports it so the session releases every hold.
    r.seen.lock().unwrap().memory[0x202] = 0x66;
    let (out, clean) = r.tick(&held, Some(Order::Little));
    assert!(!clean, "{out:?}");
    assert!(
        matches!(&out[..], [(_, WriteOutcome::Refused(why))] if why.0.contains("byte order")),
        "{out:?}"
    );
    assert_eq!(machine(&mut r), [0x12, 0x66]);
    // Released: no tick runs, and the game's next change stays.
    r.seen.lock().unwrap().memory[0x202] = 0x55;
    let (out, clean) = r.tick(&[], Some(Order::Big));
    assert!(clean && out.is_empty());
    assert_eq!(machine(&mut r), [0x12, 0x55]);
    assert_eq!(r.seen.lock().unwrap().overruns, 0);
}

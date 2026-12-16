use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::testing::run_contract;
use archivefs_memscan::*;

use super::backend::{
    DiscoveryPlan, FrameWitness, RetroArchStdinBackend, StdinOptions, StepVerdict,
    UnverifiedReason, WitnessSource, WitnessState,
};
use super::backend::{InputPolling, MAX_REQUEST};
use super::bus::{
    MAX_SOCKET_PATH, PrivateBus, RUNTIME_PREFIX, Removed, bus_address, bus_config,
    check_runtime_dir, create_runtime_folder, prepare_bus,
};
use super::child::{
    CLOSED_NOTICE, CRASHED_NOTICE, FORCE_CLOSED_NOTICE, FinderChild, NOT_CLOSED_NOTICE,
    STOPPED_UNEXPECTEDLY_NOTICE, StopOutcome,
};
use super::link::Link;
use super::mock::{MockFaults, MockHandle, MockRetroArch};
use super::protocol::*;
use super::session::{
    CoreOption, FinderEnvironment, FuseMachine, SEED_KEYS, SEED_PLAYER_KEYS, SEED_PLAYERS,
    SeedCheck, core_options_text, generated_config, is_credential_key, is_seed_key, read_seed_once,
    resolve_core_info_in, seed_fingerprint,
};

// ---------------- protocol ----------------

#[test]
fn request_lines_are_exact() {
    assert_eq!(
        Request::ReadCoreMemory {
            address: 0x5c78,
            len: 2
        }
        .line(),
        "READ_CORE_MEMORY 5c78 2\n"
    );
    assert_eq!(Request::GetStatus.line(), "GET_STATUS\n");
    assert_eq!(Request::FrameAdvance.line(), "FRAMEADVANCE\n");
    assert_eq!(Request::PauseToggle.line(), "PAUSE_TOGGLE\n");
    assert_eq!(Request::Version.line(), "VERSION\n");
    assert_eq!(Request::Quit.line(), "QUIT\n");
}

#[test]
fn memory_replies_parse_strictly() {
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 5c78 3A 00 FF"),
        Parsed::Reply(MemoryReply::Bytes {
            address: 0x5c78,
            bytes: vec![0x3a, 0, 0xff]
        })
    );
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 0"),
        Parsed::Reply(MemoryReply::Bytes {
            address: 0,
            bytes: vec![]
        })
    );
    assert_eq!(
        parse_memory("READ_CORE_MEMORY 10000 -1 no descriptor for address"),
        Parsed::Reply(MemoryReply::Refused {
            address: 0x10000,
            message: "no descriptor for address".into()
        })
    );
    for bad in [
        "READ_CORE_MEMORY 5C78 00",   // upper-case address
        "READ_CORE_MEMORY 05c78 00",  // leading zero
        "READ_CORE_MEMORY 0x5c78 00", // prefix
        "READ_CORE_MEMORY 5c78 0a",   // lower-case byte
        "READ_CORE_MEMORY 5c78  00",  // double space
        "READ_CORE_MEMORY 5c78 000",  // three digits
        "READ_CORE_MEMORY 5c78 00 ",  // trailing space
        "READ_CORE_MEMORY 5c78 -1 ",  // refusal without message
        "READ_CORE_MEMORY 123456789 00",
        "READ_CORE_MEMORY ",
    ] {
        assert!(matches!(parse_memory(bad), Parsed::Malformed(_)), "{bad:?}");
    }
    assert_eq!(
        parse_memory("fuse: READ_CORE_MEMORY 0 00"),
        Parsed::NotThisReply
    );
    assert_eq!(
        parse_memory("GET_STATUS PAUSED a,b,crc32=1"),
        Parsed::NotThisReply
    );
}

#[test]
fn status_replies_parse_strictly() {
    assert_eq!(
        parse_status("GET_STATUS PAUSED zx_spectrum,frogger,crc32=5f827fbc"),
        Parsed::Reply(Status::Content(ContentStatus {
            paused: true,
            system: "zx_spectrum".into(),
            basename: "frogger".into(),
            crc32: 0x5f82_7fbc
        }))
    );
    // A content name with commas keeps them.
    assert!(matches!(
        parse_status("GET_STATUS PLAYING game_boy,Mario, Land,crc32=0"),
        Parsed::Reply(Status::Content(ContentStatus { ref basename, paused: false, .. })) if basename == "Mario, Land"
    ));
    assert_eq!(
        parse_status(CONTENTLESS),
        Parsed::Reply(Status::Contentless)
    );
    for bad in [
        "GET_STATUS RUNNING a,b,crc32=0",
        "GET_STATUS PAUSED a,b",
        "GET_STATUS PAUSED a,,crc32=0",
        "GET_STATUS PAUSED a,b,crc32=00",
        "GET_STATUS PAUSED a,b,crc32=XYZ",
        "GET_STATUS PAUSED nocomma",
    ] {
        assert!(matches!(parse_status(bad), Parsed::Malformed(_)), "{bad:?}");
    }
    assert_eq!(parse_status("1.21.0"), Parsed::NotThisReply);
}

#[test]
fn versions_are_bare_numbers_only() {
    assert_eq!(parse_version("1.21.0"), Some("1.21.0".into()));
    assert_eq!(parse_version("1.21"), Some("1.21".into()));
    for bad in ["1", "v1.21.0", "1.21.0-dev", "1..0", "Fuse 1.6.0", ""] {
        assert_eq!(parse_version(bad), None, "{bad:?}");
    }
}

// ---------------- link ----------------

fn scripted_link(output: &'static [u8]) -> (Link, std::io::PipeWriter) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(output).unwrap();
    (Link::new(std::io::sink(), reader), writer)
}

use std::io::Write;

#[test]
fn link_skips_noise_and_counts_it() {
    let (mut link, _w) =
        scripted_link(b"Fuse banner\n\xff\xfe binary\nGET_STATUS PAUSED zx_spectrum,f,crc32=1\n");
    let s = link.expect_status(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        s,
        Status::Content(ContentStatus { paused: true, .. })
    ));
    let noise = link.noise();
    assert_eq!((noise.lines, noise.unreadable), (1, 1));
    assert_eq!(noise.sample, ["Fuse banner"]);
}

#[test]
fn link_breaks_on_out_of_order_and_stays_broken() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 0 00\nGET_STATUS PAUSED a,b,crc32=1\n");
    let err = link.expect_status(Duration::from_secs(2)).unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.contains("out of order")),
        "{err:?}"
    );
    assert!(link.broken().is_some());
    // The following, valid status is not trusted any more.
    assert!(matches!(
        link.expect_status(Duration::from_secs(1)),
        Err(BackendError::Protocol(_))
    ));
    assert!(link.send(&[Request::GetStatus]).is_err());
}

#[test]
fn link_checks_the_echoed_address() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 10 00\n");
    let err = link
        .expect_memory(Duration::from_secs(2), 0x11)
        .unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.contains("0x11")),
        "{err:?}"
    );
}

#[test]
fn link_timeout_and_close_break_it() {
    let (mut link, w) = scripted_link(b"");
    assert_eq!(
        link.expect_status(Duration::from_millis(50)),
        Err(BackendError::Timeout)
    );
    assert!(link.broken().is_some(), "a timeout breaks the link");
    drop(w);
    let (mut closed, w2) = scripted_link(b"");
    drop(w2);
    assert_eq!(
        closed.expect_status(Duration::from_secs(2)),
        Err(BackendError::NotRunning)
    );
}

#[test]
fn contentless_without_newline_is_recognised() {
    let (mut link, _w) = scripted_link(b"GET_STATUS CONTENTLESS");
    assert_eq!(
        link.expect_status(Duration::from_secs(2)),
        Ok(Status::Contentless)
    );
}

#[test]
fn malformed_reply_breaks_the_link() {
    let (mut link, _w) = scripted_link(b"READ_CORE_MEMORY 0 0a\n");
    assert!(matches!(
        link.expect_memory(Duration::from_secs(2), 0),
        Err(BackendError::Protocol(_))
    ));
    assert!(link.broken().is_some());
}

#[test]
fn a_dropped_reply_line_breaks_the_link() {
    // More status replies than the queue holds arrive before anyone reads.
    // Status replies carry no request identity, so after a drop no reply
    // may be trusted: every call fails, none returns a shifted reply.
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut link = Link::new(std::io::sink(), reader);
    let writer_thread = std::thread::spawn(move || {
        for i in 0..super::link::QUEUE_LIMIT + 8 {
            writeln!(writer, "GET_STATUS PAUSED zx_spectrum,frogger,crc32={i:x}").unwrap();
        }
        writer
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while link.noise().dropped == 0 {
        assert!(Instant::now() < deadline, "the reader never dropped a line");
        std::thread::sleep(Duration::from_millis(5));
    }
    let err = link.expect_status(Duration::from_secs(1)).unwrap_err();
    assert!(err.to_string().contains("reply line was dropped"), "{err}");
    assert_eq!(link.broken(), Some(super::link::DROPPED_REPLY));
    // Still broken: queued replies are never handed out afterwards.
    assert!(link.expect_status(Duration::from_secs(1)).is_err());
    assert!(link.send(&[Request::GetStatus]).is_err());
    drop(writer_thread.join().unwrap());
}

#[test]
fn reader_drains_continuously_and_drops_overlong_lines() {
    // Several MiB of noise and one overlong line, written before anyone
    // reads replies: the writer must never block, and the reply after it
    // must still arrive.
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut link = Link::new(std::io::sink(), reader);
    let writer_thread = std::thread::spawn(move || {
        let line = vec![b'x'; 1000];
        for _ in 0..4000 {
            writer.write_all(&line).unwrap();
            writer.write_all(b"\n").unwrap();
        }
        writer
            .write_all(&vec![b'y'; super::link::MAX_LINE + 10])
            .unwrap();
        writer
            .write_all(b"\nGET_STATUS PLAYING a,b,crc32=2\n")
            .unwrap();
        writer
    });
    let started = Instant::now();
    let _w = writer_thread.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(
        link.expect_status(Duration::from_secs(5)),
        Ok(Status::Content(ContentStatus { paused: false, .. }))
    ));
    let noise = link.noise();
    assert_eq!(noise.lines, 4000);
    assert_eq!(noise.overlong, 1);
    assert!(noise.sample.len() <= 16);
}

// ---------------- backend over the mock ----------------

fn options() -> StdinOptions {
    let mut o = StdinOptions::new("fuse (mock)", DiscoveryPlan::SIXTY_FOUR_K);
    o.startup_timeout = Duration::from_secs(5);
    // The mock reads commands once per pass and never inside a frame.
    o.input_polling = InputPolling::OncePerFrameObserved;
    o
}

/// Profile witness as given; no witness search (see `connect_searching`).
fn connect(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    connect_with(mock, witness, false)
}

fn connect_searching(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    connect_with(mock, witness, true)
}

fn connect_with(
    mock: MockRetroArch,
    witness: Option<FrameWitness>,
    search: bool,
) -> Result<(RetroArchStdinBackend, MockHandle), BackendError> {
    let mut handle = mock.start();
    let stdin = handle.stdin.try_clone().unwrap();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let mut o = options();
    o.frame_witness = witness;
    if !search {
        o.witness_search = None;
    }
    RetroArchStdinBackend::connect(Link::new(stdin, stdout), o).map(|b| (b, handle))
}

#[test]
fn connects_discovers_and_leaves_the_game_paused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert_eq!(b.segments().len(), 32);
    assert!(b.segments().iter().all(|&(_, len)| len == 2048));
    assert_eq!(b.regions().len(), 1);
    assert_eq!(b.regions()[0].len, 0x10000);
    assert_eq!(b.regions()[0].kind.provenance, Provenance::NotReported);
    assert!(b.is_paused().unwrap());
    let report = b.report().clone();
    assert_eq!(report.frontend_version.as_deref(), Some("1.21.0"));
    assert_eq!(report.system_label.as_deref(), Some("zx_spectrum"));
    assert_eq!(report.identity.content_crc32, Some(0x5f82_7fbc));
    let caps = *b.capabilities();
    assert_eq!(caps.scan, CapabilityStatus::Measured);
    assert_eq!(caps.pause, CapabilityStatus::Measured);
    assert_eq!(
        caps.frame_advance,
        CapabilityStatus::Untested,
        "no witness, no search"
    );
    for c in [
        caps.write,
        caps.freeze,
        caps.savestate,
        caps.export,
        caps.debugger,
    ] {
        assert_eq!(c, CapabilityStatus::Unsupported);
    }
    assert!(b.noise().lines >= 2, "the banner lines are noise");
}

#[test]
fn passes_the_contract() {
    for check in [None, Some(FrameWitness::SPECTRUM_FRAMES)] {
        let (mut b, _h) = connect(MockRetroArch::spectrum(), check).unwrap();
        let report = run_contract(&mut b, &ReadOptions::default());
        assert!(report.passed(), "{check:?}: {:?}", report.failures());
    }
}

#[test]
fn frame_steps_are_counted_and_verified() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Measured);
    let start = b.frame_count().unwrap().unwrap();
    assert_eq!(start.basis, FrameBasis::CountedVerified);
    let frames_at = |b: &mut RetroArchStdinBackend| {
        let r = b.read(0x5C78, 2).unwrap();
        u16::from_le_bytes([r.bytes[0], r.bytes[1]])
    };
    let before = frames_at(&mut b);
    for _ in 0..10 {
        b.frame_advance().unwrap();
    }
    let after = b.frame_count().unwrap().unwrap();
    assert_eq!(after.value, start.value + 10);
    assert_eq!(after.epoch, start.epoch);
    assert_eq!(frames_at(&mut b), before.wrapping_add(10));
    // Resuming ends the count; pausing starts a new epoch.
    b.resume().unwrap();
    assert_eq!(b.frame_count().unwrap(), None);
    b.pause().unwrap();
    let next = b.frame_count().unwrap().unwrap();
    assert_eq!((next.value, next.epoch), (0, start.epoch + 1));
}

#[test]
fn unverified_counts_without_a_witness() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    b.frame_advance().unwrap();
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn verified_steps_with_the_profile_witness() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Trusted {
            source: WitnessSource::Profile,
            ..
        }
    ));
    b.frame_advance().unwrap();
    assert_eq!(b.last_step(), Some(StepVerdict::Verified));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedVerified
    );
}

#[test]
fn frozen_frames_is_unverified_and_stepping_still_works() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Candidate { exact_ticks: 0, .. }
    ));
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Untested);
    for _ in 0..5 {
        b.frame_advance().unwrap();
        assert_eq!(
            b.last_step(),
            Some(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
        );
    }
    let count = b.frame_count().unwrap().unwrap();
    assert_eq!(
        (count.value, count.basis),
        (5, FrameBasis::CountedUnverified)
    );
}

#[test]
fn no_witness_at_all_is_unverified() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::NoWitness))
    );
}

#[test]
fn witness_search_finds_the_games_own_counter() {
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect_searching(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => {
            assert_eq!((witness.address, witness.width), (0x9123, 1));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(b.capabilities().frame_advance, CapabilityStatus::Measured);
    b.frame_advance().unwrap();
    assert_eq!(b.last_step(), Some(StepVerdict::Verified));
}

#[test]
fn witness_search_without_a_counter_falls_to_unverified() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) =
        connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::NoWitness))
    );
}

#[test]
fn a_trusted_witness_that_disagrees_contradicts_and_is_refused() {
    // FRAMES ticks once per frame through the 3 setup steps, then twice.
    let faults = MockFaults {
        frames_jump_after_steps: Some(3),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(b.witness(), WitnessState::Trusted { .. }));
    let mut result = Ok(());
    for _ in 0..200 {
        result = b.frame_advance();
        if result.is_err() {
            break;
        }
    }
    let err = result.unwrap_err();
    assert!(
        matches!(err, BackendError::Protocol(ref m) if m.starts_with("contradicted")),
        "{err:?}"
    );
    assert_eq!(b.frame_count().unwrap(), None, "the count ends");
    // Sticky: the witness stays rejected for the rest of the session.
    assert!(matches!(b.witness(), WitnessState::Rejected { .. }));
    for _ in 0..(super::TRUST_AFTER * 3) {
        b.frame_advance().unwrap();
        assert_eq!(
            b.last_step(),
            Some(StepVerdict::Unverified(UnverifiedReason::WitnessRejected))
        );
    }
    assert!(matches!(b.witness(), WitnessState::Rejected { .. }));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn a_count_the_game_moved_away_from_ends() {
    // Something outside the adapter (a hotkey, say) steps the game.
    let (mut b, h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    b.frame_advance().unwrap();
    let before = b.frame_count().unwrap().unwrap();
    assert_eq!(before.basis, FrameBasis::CountedVerified);
    let mut outside = h.stdin.try_clone().unwrap();
    outside.write_all(b"FRAMEADVANCE\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(b.frame_count().unwrap(), None, "the moved count ends");
    // The next step starts a fresh, verified count.
    b.frame_advance().unwrap();
    let next = b.frame_count().unwrap().unwrap();
    assert_eq!((next.value, next.basis), (1, FrameBasis::CountedVerified));
    assert!(next.epoch > before.epoch);
}

#[test]
fn an_error_after_a_step_ends_the_count() {
    // Reads inside the map are refused after the setup steps, so the
    // witness read after the next FRAMEADVANCE fails.
    let faults = MockFaults {
        refuse_reads_after_steps: Some(3),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(b.frame_advance().is_err());
    assert_eq!(b.frame_count().unwrap(), None);
}

#[test]
fn unknown_input_polling_never_verifies() {
    let mut handle = MockRetroArch::spectrum().start();
    let stdin = handle.stdin.try_clone().unwrap();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let mut o = options();
    o.input_polling = InputPolling::Unknown;
    o.frame_witness = Some(FrameWitness::SPECTRUM_FRAMES);
    o.witness_search = None;
    let mut b = RetroArchStdinBackend::connect(Link::new(stdin, stdout), o).unwrap();
    b.frame_advance().unwrap();
    assert_eq!(b.last_step(), Some(StepVerdict::Verified));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn request_size_is_capped() {
    let mut handle = MockRetroArch::spectrum().start();
    let stdin = handle.stdin.try_clone().unwrap();
    let stdout = std::mem::replace(&mut handle.stdout, std::io::pipe().unwrap().0);
    let mut o = options();
    o.request_cap = MAX_REQUEST + 1;
    let err = RetroArchStdinBackend::connect(Link::new(stdin, stdout), o)
        .err()
        .unwrap();
    assert!(matches!(err, BackendError::Refused(_)), "{err:?}");
    assert_eq!(MAX_REQUEST, 87_360);
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    let cap = options().request_cap;
    assert!(matches!(b.read(0, cap + 1), Err(BackendError::Refused(_))));
    assert!(matches!(
        b.read(0, usize::MAX),
        Err(BackendError::Refused(_))
    ));
    assert!(b.read(0, cap).is_ok());
}

#[test]
fn quit_works_with_quit_press_twice_on() {
    let faults = MockFaults {
        quit_press_twice: true,
        ..MockFaults::default()
    };
    let (mut b, h) = connect(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    // One QUIT is ignored with the setting on ...
    let mut outside = h.stdin.try_clone().unwrap();
    outside.write_all(b"QUIT\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!h.thread.is_finished());
    // ... wait out the 3 s window would be slow; the session's double QUIT
    // (a fresh edge within 3 s) ends it at once.
    b.send_quit_twice();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !h.thread.is_finished() {
        assert!(Instant::now() < deadline, "the mock did not quit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn one_quit_is_enough_with_the_finder_config() {
    // MockFaults::default() is quit_press_twice off, as the finder sets it.
    let (_b, h) = connect(MockRetroArch::spectrum(), None).unwrap();
    let mut outside = h.stdin.try_clone().unwrap();
    outside.write_all(b"QUIT\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !h.thread.is_finished() {
        assert!(Instant::now() < deadline, "the mock did not quit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn witness_search_takes_the_lowest_address() {
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        second_counter: Some(0x8000),
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => assert_eq!(witness.address, 0x8000),
        other => panic!("{other:?}"),
    }
}

fn found_witness(at_pause: Vec<(u32, u8)>, second_counter: Option<u32>) -> Option<u64> {
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        second_counter,
        at_pause,
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => Some(witness.address),
        _ => None,
    }
}

/// A one-byte counter goes from 255 to 0 somewhere in the search for some of
/// its starting values; every one of the 256 is found.
#[test]
fn witness_search_finds_a_counter_from_every_starting_value() {
    let missed: Vec<u8> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8u8)
            .map(|worker| {
                scope.spawn(move || {
                    (0..=255u8)
                        .filter(|value| value % 8 == worker)
                        .filter(|value| found_witness(vec![(0x9123, *value)], None) != Some(0x9123))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });
    assert_eq!(missed, Vec::<u8>::new());
}

/// The counter that wraps during the search is the lower one, or the higher.
#[test]
fn witness_search_takes_the_lowest_address_when_a_counter_wraps() {
    for (low, high) in [(254, 10), (10, 254)] {
        let at_pause = vec![(0x8000, low), (0x9123, high)];
        assert_eq!(
            found_witness(at_pause, Some(0x8000)),
            Some(0x8000),
            "low {low}, high {high}"
        );
    }
}

#[test]
fn a_found_witness_that_disagrees_is_only_unverified() {
    // Setup takes 3 (profile trial) + 4 (search) + 3 (trust) = 10 steps.
    let faults = MockFaults {
        frozen_frames: true,
        game_counter: Some(0x9123),
        game_counter_jump_after_steps: Some(10),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect_searching(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(
        b.witness(),
        WitnessState::Trusted {
            source: WitnessSource::FoundByScan,
            ..
        }
    ));
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(
            UnverifiedReason::WitnessIrregular { moved: 2 }
        ))
    );
    assert!(matches!(
        b.witness(),
        WitnessState::Candidate {
            source: WitnessSource::FoundByScan,
            exact_ticks: 0,
            ..
        }
    ));
    assert_eq!(
        b.frame_count().unwrap().unwrap().basis,
        FrameBasis::CountedUnverified
    );
}

#[test]
fn a_search_candidate_that_changes_while_paused_is_rejected() {
    // 0x0100 rises by one per step (one read per snapshot) but also moves
    // between two paused snapshots; it is lower than the real counter.
    let faults = MockFaults {
        frozen_frames: true,
        read_ticker: Some(0x0100),
        game_counter: Some(0x9123),
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    match b.witness() {
        WitnessState::Trusted {
            witness,
            source: WitnessSource::FoundByScan,
        } => assert_eq!(witness.address, 0x9123),
        other => panic!("{other:?}"),
    }
    // Without the real counter nothing qualifies.
    let faults = MockFaults {
        frozen_frames: true,
        read_ticker: Some(0x0100),
        ..MockFaults::default()
    };
    let (b, _h) = connect_searching(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    assert_eq!(b.witness(), WitnessState::None);
}

#[test]
fn an_untrusted_witness_that_moves_irregularly_is_only_unverified() {
    let faults = MockFaults {
        frames_jump_after_steps: Some(0),
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    assert!(matches!(b.witness(), WitnessState::Candidate { .. }));
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(
            UnverifiedReason::WitnessIrregular { moved: 2 }
        ))
    );
}

#[test]
fn a_step_that_did_not_run_looks_frozen() {
    // Documented limit: indistinguishable from a frozen witness.
    let faults = MockFaults {
        frame_advance_stuck: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(
        MockRetroArch::spectrum().with_faults(faults),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    b.frame_advance().unwrap();
    assert_eq!(
        b.last_step(),
        Some(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
    );
}

#[test]
fn differential_on_unverified_intervals_runs_with_the_lower_confidence_label() {
    let faults = MockFaults {
        frozen_frames: true,
        ..MockFaults::default()
    };
    let (mut b, _h) = connect(MockRetroArch::spectrum().with_faults(faults), None).unwrap();
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend, steps: u32| {
        for _ in 0..steps {
            b.frame_advance().unwrap();
        }
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let a1 = take(&mut b, 0);
    let a2 = take(&mut b, 2);
    let bb = take(&mut b, 2);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &ScanSpec::new(ValueType::U8),
        &Narrow::Changed,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(r.frames_per_interval, 2);
    assert_eq!(r.interval_evidence, IntervalEvidence::StatedUnverified);
    assert!(r.interval_evidence.is_lower_confidence());
    assert_eq!(r.interval_evidence.label(), "stated, unverified");
}

#[test]
fn frame_step_while_running_is_refused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    b.resume().unwrap();
    assert!(matches!(b.frame_advance(), Err(BackendError::Refused(_))));
}

#[test]
fn reply_lengths_are_checked_exactly() {
    // Discovery itself sees the short replies as boundaries; reads after it
    // must match the discovered map exactly.
    let (mut b, h) = connect(MockRetroArch::spectrum(), None).unwrap();
    let r = b.read(0x7f0, 0x100).unwrap();
    assert_eq!(r.bytes.len(), 0x10, "stops at the 2 KiB descriptor end");
    drop(h);
    let faults = MockFaults {
        short_by_one: true,
        ..MockFaults::default()
    };
    // With every reply one byte short the map is discovered wrongly-sized
    // blocks; reading across what discovery saw still has to match exactly.
    if let Ok((mut b, _h)) = connect(MockRetroArch::spectrum().with_faults(faults), None) {
        let seg = b.segments()[0];
        let err = b.read(seg.0, seg.1 as usize).unwrap_err();
        assert!(
            matches!(err, BackendError::Protocol(ref m) if m.contains("expected exactly")),
            "{err:?}"
        );
    }
}

#[test]
fn a_descriptor_running_over_others_is_cut_where_they_start() {
    // Pokemon Red under Gambatte: 32 KiB of cart RAM published at 0xA000
    // made one run 0x0000-0x11FFF, so work RAM addresses would have been
    // read as cart RAM and the profile refused the game.
    let (mut b, _h) = connect(MockRetroArch::game_boy_big_cart_ram(), None).unwrap();
    assert_eq!(
        b.segments(),
        &[
            (0x0000, 0x4000),
            (0x4000, 0x4000),
            (0x8000, 0x2000),
            (0xA000, 0x2000),
            (0xC000, 0x1000),
            (0xD000, 0x1000),
        ]
    );
    let runs: Vec<(u64, u64)> = b.regions().iter().map(|r| (r.start, r.len)).collect();
    let gb = crate::cheat_finder::profiles::by_id("game-boy-gambatte").unwrap();
    assert!(gb.map_matches(&runs), "{runs:x?}");
    // 0xC000 reads work RAM, not the cart RAM bytes that followed 0xA000.
    let wram = b.read(0xC000, 4).unwrap();
    assert_eq!(
        wram.bytes,
        [0xC000u32, 0xC001, 0xC002, 0xC003].map(|a| (a % 249) as u8)
    );
    // A read stops at the cut: cart RAM's last byte only, never the
    // descriptor's bytes behind it nor work RAM.
    let last = b.read(0xBFFF, 2).unwrap();
    assert_eq!(last.bytes, [((0xBFFFu32 + 7) % 249) as u8]);
    let cart = b.read(0xA000, 0x4000).unwrap();
    assert_eq!(cart.bytes.len(), 0x2000);
}

#[test]
fn reads_outside_the_map_are_refused() {
    let (mut b, _h) = connect(MockRetroArch::spectrum(), None).unwrap();
    assert!(matches!(b.read(0x10000, 1), Err(BackendError::Refused(_))));
    assert!(matches!(
        b.read(0x1_0000_0000, 1),
        Err(BackendError::Refused(_))
    ));
    assert!(matches!(b.read(0, 0), Err(BackendError::Refused(_))));
}

#[test]
fn contentless_retroarch_is_refused() {
    let faults = MockFaults {
        contentless: true,
        ..MockFaults::default()
    };
    let err = connect(MockRetroArch::spectrum().with_faults(faults), None)
        .err()
        .unwrap();
    assert!(
        matches!(err, BackendError::Refused(ref m) if m.contains("without a game")),
        "{err:?}"
    );
}

#[test]
fn noise_glued_to_a_reply_is_never_parsed() {
    let faults = MockFaults {
        glue_noise: true,
        ..MockFaults::default()
    };
    let err = connect(MockRetroArch::spectrum().with_faults(faults), None)
        .err()
        .unwrap();
    assert_eq!(
        err,
        BackendError::Timeout,
        "the glued line is noise, so no reply came"
    );
}

#[test]
fn unknown_value_scan_finds_frames_through_the_adapter() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend| {
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let spec = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..ScanSpec::new(ValueType::U16)
    };
    let s0 = take(&mut b);
    let mut set = initial_scan(
        &s0,
        &spec,
        &InitialScan::Unknown,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    let mut prev = s0;
    for _ in 0..3 {
        b.frame_advance().unwrap();
        let cur = take(&mut b);
        set = narrow(
            &set,
            &prev,
            &cur,
            &Narrow::IncreasedBy(Value::U16(1)),
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .unwrap();
        prev = cur;
    }
    assert_eq!(set.iter().map(|c| c.address).collect::<Vec<_>>(), [0x5C78]);
}

#[test]
fn differential_with_counted_frames_is_verified() {
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    let idn = b.identity().unwrap();
    // The mock's frame counter is two bytes: the low one wraps every 256
    // frames and the high one then changes once. How many frames ran while
    // connecting depends on load, so a wrap could fall in the second
    // interval only and the high byte would rightly survive. Step (paused,
    // one frame each) until the 6 frames below cannot reach a wrap.
    while b.read(0x5C78, 1).unwrap().bytes[0] > 0xF0 {
        b.frame_advance().unwrap();
    }
    let take = |b: &mut RetroArchStdinBackend, steps: u32| {
        for _ in 0..steps {
            b.frame_advance().unwrap();
        }
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let a1 = take(&mut b, 0);
    let a2 = take(&mut b, 3);
    let bb = take(&mut b, 3);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &ScanSpec::new(ValueType::U8),
        &Narrow::Changed,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(r.frames_per_interval, 3);
    assert_eq!(r.interval_evidence, IntervalEvidence::Verified);
    // The frame counter changes in both intervals, so it is noise; nothing
    // else changed, so nothing survives.
    assert!(r.candidates.is_empty());
}

#[test]
fn a_counter_wrap_in_the_second_interval_only_is_found() {
    // What made differential_with_counted_frames_is_verified intermittent:
    // when the low counter byte wraps between a2 and b, the high byte
    // changes in that interval only and is (rightly) the one candidate.
    let (mut b, _h) = connect(
        MockRetroArch::spectrum(),
        Some(FrameWitness::SPECTRUM_FRAMES),
    )
    .unwrap();
    let idn = b.identity().unwrap();
    // Low byte at 0xFB: +3 frames reaches 0xFE, the next +3 wraps.
    while b.read(0x5C78, 1).unwrap().bytes[0] != 0xFB {
        b.frame_advance().unwrap();
    }
    let take = |b: &mut RetroArchStdinBackend, steps: u32| {
        for _ in 0..steps {
            b.frame_advance().unwrap();
        }
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let a1 = take(&mut b, 0);
    let a2 = take(&mut b, 3);
    let bb = take(&mut b, 3);
    let r = differential(
        AabSnapshots {
            a1: &a1,
            a2: &a2,
            b: &bb,
            stated: None,
        },
        &ScanSpec::new(ValueType::U8),
        &Narrow::Changed,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    let at: Vec<u64> = r.candidates.iter().map(|c| c.address).collect();
    assert_eq!(at, [0x5C79]);
}

// ---------------- child (local stop) ----------------

fn sh(
    script: &str,
) -> (
    FinderChild,
    std::process::ChildStdin,
    std::process::ChildStdout,
) {
    FinderChild::spawn(
        Path::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from(script)],
        &[(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))],
    )
    .unwrap()
}

#[test]
fn a_child_runs_in_its_own_process_group() {
    let (mut child, mut stdin, _out) = sh("read line; exit 0");
    let pid = child.pid() as libc::pid_t;
    // SAFETY: getpgid on our own unreaped child; getpgrp has no preconditions.
    let (group, ours) = unsafe { (libc::getpgid(pid), libc::getpgrp()) };
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    assert_eq!(group, pid, "the child leads its own group");
    assert_ne!(group, ours, "not the finder's (terminal) group");
    assert!(
        matches!(outcome, StopOutcome::ClosedOnQuit(_)),
        "{outcome:?}"
    );
}

/// The thread that started the child ends without the close step (as when
/// the finder dies): the kernel sends the child its one SIGTERM.
#[test]
fn a_child_gets_one_sigterm_when_the_thread_that_started_it_ends() {
    let pid = std::thread::spawn(|| {
        let (child, stdin, out) = sh("trap 'exit 42' TERM; sleep 30 & wait");
        let pid = child.pid();
        // Never stopped and never dropped: nothing of ours stops it.
        std::mem::forget((child, stdin, out));
        pid
    })
    .join()
    .unwrap();
    let start = Instant::now();
    let mut status = 0;
    // SAFETY: waitpid on our own child, which nothing else reaps (forgotten).
    let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
    assert_eq!(rc, pid as libc::pid_t);
    // SIGTERM, whether it came before the shell set its trap (ended by the
    // signal) or after (the trap's exit 42). Never SIGKILL.
    let by_term = libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGTERM;
    let trapped = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 42;
    assert!(by_term || trapped, "status {status:#x}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn stop_closes_on_quit() {
    let (mut child, mut stdin, _out) = sh("read line; [ \"$line\" = QUIT ] && exit 0; exit 9");
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    assert!(
        matches!(outcome, StopOutcome::ClosedOnQuit(s) if s.success()),
        "{outcome:?}"
    );
    assert_eq!(outcome.notice(), CLOSED_NOTICE);
}

/// Waits (up to 5 s) until `child` has exited but is not yet reaped, so
/// `stop` sees it as `AlreadyExited` without racing a fixed sleep.
fn wait_until_exited(child: &FinderChild) {
    let stat = format!("/proc/{}/stat", child.pid());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let text = std::fs::read_to_string(&stat).unwrap_or_default();
        // The state follows the ")" that closes the command name.
        if text
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z'))
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("child {} did not exit within 5 s", child.pid());
}

#[test]
fn only_exit_code_zero_is_a_clean_close() {
    // Exited by itself with a non-zero code.
    let (mut child, _stdin, _out) = sh("exit 3");
    wait_until_exited(&child);
    let o = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert!(matches!(o, StopOutcome::AlreadyExited(_)), "{o:?}");
    assert_eq!(o.notice(), STOPPED_UNEXPECTEDLY_NOTICE);
    // Ended by a crash signal (the shell aborts itself): a crash, never
    // a clean close (see the crash tests below).
    let (mut child, _stdin, _out) = sh("kill -ABRT $$");
    wait_until_exited(&child);
    let o = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert!(
        matches!(o, StopOutcome::Crashed { status, after_sigterm: false } if status.code().is_none()),
        "{o:?}"
    );
    assert_eq!(o.notice(), CRASHED_NOTICE);
    // Exited on QUIT, but with a non-zero code.
    let (mut child, mut stdin, _out) = sh("read line; exit 9");
    let o = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    assert!(
        matches!(o, StopOutcome::ClosedOnQuit(s) if s.code() == Some(9)),
        "{o:?}"
    );
    assert_eq!(o.notice(), STOPPED_UNEXPECTEDLY_NOTICE);
    // Exit code 0 by itself is clean.
    let (mut child, _stdin, _out) = sh("exit 0");
    wait_until_exited(&child);
    let o = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert_eq!(o.notice(), CLOSED_NOTICE);
}

/// Practical acceptance 2026-11-26: RetroArch died of SIGSEGV by itself and
/// was reported as `ForceClosed`. An independent SIGSEGV is `Crashed`.
#[test]
fn an_independent_sigsegv_is_a_crash_not_a_force_close() {
    let (mut child, _stdin, _out) = sh("kill -SEGV $$");
    wait_until_exited(&child);
    let o = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert!(
        matches!(
            o,
            StopOutcome::Crashed {
                after_sigterm: false,
                ..
            }
        ),
        "{o:?}"
    );
    assert_eq!(o.notice(), CRASHED_NOTICE);
    let text = o.describe();
    assert!(
        text.contains("signal 11 (segmentation fault)") && text.contains("had not asked"),
        "{text}"
    );
    assert!(o.exited());
}

/// The failed-connect path: output closed, then a crash while the finder
/// waits. The wait lets it end by itself, so no SIGTERM is sent at all.
#[test]
fn a_crash_after_output_closed_is_waited_for_and_gets_no_sigterm() {
    let (mut child, _stdin, _out) = sh("exec 1>&-; sleep 0.2; kill -SEGV $$");
    let o = child.stop(None, Duration::from_secs(4), Duration::from_secs(3));
    assert!(
        matches!(
            o,
            StopOutcome::Crashed {
                after_sigterm: false,
                ..
            }
        ),
        "{o:?}"
    );
}

/// A crash signal after the finder's one SIGTERM is still the process's
/// own crash (the finder sends SIGTERM only), and says the SIGTERM was sent.
#[test]
fn a_crash_signal_after_the_one_sigterm_is_still_a_crash() {
    // "ready" is printed only once the TERM trap is set, so the one SIGTERM
    // can never arrive before it (that race ended the shell with SIGTERM:
    // correctly ForceClosed, but not what this test checks).
    let (mut child, _stdin, out) =
        sh("trap 'trap - SEGV; kill -SEGV $$' TERM; echo ready; while :; do sleep 0.05; done");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line);
        let _ = tx.send(line);
    });
    let ready = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(line) => line,
        Err(e) => {
            // Stop our own child (one SIGTERM, never SIGKILL) before failing.
            let stopped = child.stop(None, Duration::ZERO, Duration::from_secs(3));
            panic!("the shell did not set its trap within 5 s ({e}); stopped: {stopped:?}");
        }
    };
    assert_eq!(ready, "ready\n");
    let o = child.stop(None, Duration::ZERO, Duration::from_secs(3));
    assert!(
        matches!(
            o,
            StopOutcome::Crashed {
                after_sigterm: true,
                ..
            }
        ),
        "{o:?}"
    );
    assert!(o.describe().contains("one SIGTERM"), "{}", o.describe());
}

#[test]
fn stop_sends_one_sigterm_when_quit_is_ignored() {
    let (mut child, mut stdin, _out) = sh("while read line; do :; done");
    let started = Instant::now();
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_millis(300),
        Duration::from_secs(3),
    );
    assert!(
        matches!(outcome, StopOutcome::ForceClosed(_)),
        "{outcome:?}"
    );
    assert_eq!(outcome.notice(), FORCE_CLOSED_NOTICE);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn stop_never_sends_more_than_one_signal() {
    // bash: every SIGTERM it receives is written to stderr as "T"; it
    // survives them and ends only when its stdin closes. A second SIGTERM
    // would show as a second "T".
    let (mut child, mut stdin, _out) = FinderChild::spawn(
        Path::new("/bin/bash"),
        &[
            OsString::from("-c"),
            OsString::from(
                "trap 'echo T >&2' TERM; while :; do read -t 0.1 line; [ $? -eq 1 ] && exit 0; done",
            ),
        ],
        &[(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))],
    )
    .unwrap();
    let outcome = child.stop(
        Some(&mut stdin),
        Duration::from_millis(200),
        Duration::from_millis(500),
    );
    assert!(
        matches!(outcome, StopOutcome::StillRunning { .. }),
        "{outcome:?}"
    );
    assert_eq!(outcome.notice(), NOT_CLOSED_NOTICE);
    // A second stop sends nothing more and still reports it running.
    let again = child.stop(None, Duration::ZERO, Duration::from_millis(500));
    assert!(
        matches!(again, StopOutcome::StillRunning { .. }),
        "{again:?}"
    );
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let o = child.stop(None, Duration::ZERO, Duration::from_millis(100));
        if matches!(o, StopOutcome::AlreadyExited(_)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the test child did not exit on EOF"
        );
    }
    let stderr = String::from_utf8(child.take_stderr()).unwrap();
    assert_eq!(
        stderr.lines().filter(|l| *l == "T").count(),
        1,
        "{stderr:?}"
    );
}

#[test]
fn inherited_descriptors_are_closed_at_exec() {
    // A descriptor this process holds without close-on-exec.
    let (reader, writer) = std::io::pipe().unwrap();
    use std::os::fd::AsRawFd;
    let fd = writer.as_raw_fd();
    // SAFETY: clearing FD_CLOEXEC on a descriptor this test owns.
    unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    let (mut child, mut stdin, mut out) = sh(&format!(
        "if [ -e /proc/self/fd/{fd} ]; then echo LEAKED; else echo CLOSED; fi; read x"
    ));
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut out), &mut line).unwrap();
    let _ = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    drop((reader, writer));
    assert_eq!(line.trim(), "CLOSED");
}

#[test]
fn stop_reports_an_already_exited_child() {
    let (mut child, _stdin, _out) = sh("exit 3");
    std::thread::sleep(Duration::from_millis(200));
    let outcome = child.stop(None, Duration::ZERO, Duration::ZERO);
    assert!(
        matches!(outcome, StopOutcome::AlreadyExited(s) if s.code() == Some(3)),
        "{outcome:?}"
    );
}

#[test]
fn child_gets_exactly_the_given_environment_and_never_a_proxy() {
    let env = [
        (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
        (
            OsString::from("HOME"),
            OsString::from("/nonexistent-scratch"),
        ),
        (
            OsString::from("https_proxy"),
            OsString::from("http://proxy.invalid:1"),
        ),
        (
            OsString::from("ALL_PROXY"),
            OsString::from("socks://proxy.invalid:1"),
        ),
    ];
    let (mut child, mut stdin, mut out) = FinderChild::spawn(
        Path::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from("env; read x")],
        &env,
    )
    .unwrap();
    let mut text = String::new();
    // `env` prints, then waits on stdin; read what it printed.
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let _ = child.stop(
        Some(&mut stdin),
        Duration::from_secs(5),
        Duration::from_secs(3),
    );
    drop(stdin);
    text.push_str(&reader.join().unwrap());
    let names: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    // `sh` may add its own PWD/SHLVL/_; nothing else and never a proxy.
    assert!(
        sorted
            .iter()
            .all(|n| ["PATH", "HOME", "PWD", "SHLVL", "_", "OLDPWD"].contains(n)),
        "{names:?}"
    );
    assert!(!text.to_lowercase().contains("proxy"), "{text}");
}

#[test]
fn relative_program_is_refused() {
    let err = FinderChild::spawn(Path::new("sh"), &[], &[]).err().unwrap();
    assert_eq!(err.error.kind(), std::io::ErrorKind::InvalidInput);
    // Nothing was started, so nothing can still run.
    assert!(err.stop.is_none() && !err.may_still_run());
}

/// Sets the test-only seam for this thread only, and always clears it.
fn with_no_stderr_thread<T>(f: impl FnOnce() -> T) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            super::child::FAIL_STDERR_READER.with(|fail| fail.set(false));
        }
    }
    super::child::FAIL_STDERR_READER.with(|fail| fail.set(true));
    let _clear = Clear;
    f()
}

#[test]
fn a_failure_after_the_child_started_stops_it_and_reports_how() {
    // The process starts, then the reader thread "cannot be created": the
    // child is stopped (no QUIT channel yet, so the one SIGTERM) and the
    // error says how, so the caller can decide whether to keep its folder.
    let err = with_no_stderr_thread(|| {
        FinderChild::spawn(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from("exec sleep 30")],
            &[(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))],
        )
        .err()
        .unwrap()
    });
    assert!(
        err.error
            .to_string()
            .contains("reader for its error output"),
        "{err}"
    );
    assert!(
        matches!(
            err.stop,
            Some(StopOutcome::ForceClosed(_) | StopOutcome::AlreadyExited(_))
        ),
        "{err}"
    );
    assert!(!err.may_still_run());
    // The seam is gone again: a normal start works.
    let (mut child, _stdin, _out) = FinderChild::spawn(
        Path::new("/bin/sh"),
        &[OsString::from("-c"), OsString::from("exit 0")],
        &[],
    )
    .unwrap();
    let stop = child.stop(None, Duration::ZERO, Duration::from_secs(5));
    assert!(
        !matches!(stop, StopOutcome::StillRunning { .. }),
        "{stop:?}"
    );
}

#[test]
fn a_started_child_not_confirmed_stopped_may_still_run() {
    let err = super::SpawnError {
        error: std::io::Error::other("x"),
        stop: Some(StopOutcome::StillRunning { pid: 1 }),
    };
    assert!(err.may_still_run());
    let err = super::SpawnError {
        error: std::io::Error::other("x"),
        stop: Some(StopOutcome::Failed("wait".into())),
    };
    assert!(err.may_still_run());
}

// ---------------- session config and environment ----------------

#[test]
fn xauthority_is_passed_through_only_as_an_absolute_path() {
    let mut env = FinderEnvironment {
        display: Some(":0".into()),
        xauthority: Some("/run/user/1000/.mutter-Xwaylandauth.ABC123".into()),
        wayland_display: Some("wayland-0".into()),
        xdg_runtime_dir: Some("/run/user/1000".into()),
        path: "/usr/bin".into(),
    };
    let pairs = env.pairs(Path::new("/scratch/s1/home"), "unix:path=/b/s");
    assert_eq!(
        pairs[..2],
        [
            (OsString::from("DISPLAY"), OsString::from(":0")),
            (
                OsString::from("XAUTHORITY"),
                OsString::from("/run/user/1000/.mutter-Xwaylandauth.ABC123")
            ),
        ]
    );
    // A relative cookie path would be looked up inside scratch: dropped.
    env.xauthority = Some(".Xauthority".into());
    let pairs = env.pairs(Path::new("/scratch/s1/home"), "unix:path=/b/s");
    assert!(pairs.iter().all(|(k, _)| k != "XAUTHORITY"));
    env.xauthority = None;
    let pairs = env.pairs(Path::new("/scratch/s1/home"), "unix:path=/b/s");
    assert!(pairs.iter().all(|(k, _)| k != "XAUTHORITY"));
}

#[test]
fn environment_is_exactly_the_seven_names() {
    let env = FinderEnvironment {
        display: Some(":77".into()),
        xauthority: None,
        wayland_display: None,
        xdg_runtime_dir: Some("/run/user/1000".into()),
        path: "/usr/bin:/bin".into(),
    };
    let pairs = env.pairs(Path::new("/scratch/s1/home"), "unix:path=/scratch/s1/bus/s");
    let names: Vec<OsString> = pairs.iter().map(|(k, _)| k.clone()).collect();
    assert_eq!(
        names,
        [
            "DISPLAY",
            "XDG_RUNTIME_DIR",
            "HOME",
            "PATH",
            "DBUS_SESSION_BUS_ADDRESS"
        ]
        .map(OsString::from)
    );
    assert_eq!(pairs[2].1, "/scratch/s1/home", "HOME is always scratch");
    assert_eq!(
        pairs[4].1, "unix:path=/scratch/s1/bus/s",
        "only the private bus"
    );
    assert_eq!(
        FinderEnvironment::NAMES,
        [
            "DISPLAY",
            "XAUTHORITY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "HOME",
            "PATH",
            "DBUS_SESSION_BUS_ADDRESS"
        ]
    );
}

#[test]
fn bus_config_listens_only_on_our_socket_and_activates_nothing() {
    let socket = Path::new("/scratch/s1/bus/s");
    let text = bus_config(socket).unwrap();
    assert_eq!(text.matches("<listen>").count(), 1);
    assert!(text.contains("<listen>unix:path=/scratch/s1/bus/s</listen>"));
    assert!(text.contains("<auth>EXTERNAL</auth>"));
    assert!(text.contains(r#"<allow receive_sender="*"/>"#));
    assert!(!text.contains("eavesdrop"));
    for absent in [
        "servicedir",
        "standard_session_servicedirs",
        "include",
        "<user>",
        "tcp:",
    ] {
        assert!(!text.contains(absent), "{absent}");
    }
    assert_eq!(bus_address(socket), "unix:path=/scratch/s1/bus/s");
    for bad in ["/s/a,b", "/s/a;b", "/s/a=b", "/s/<x>", "/s/a&b"] {
        assert!(bus_config(Path::new(bad)).is_err(), "{bad}");
    }
}

/// A private 0700 folder standing in for `XDG_RUNTIME_DIR`.
fn runtime_dir() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[test]
fn the_bus_socket_is_short_even_when_the_scratch_path_is_long() {
    use std::os::unix::fs::PermissionsExt;
    let runtime = runtime_dir();
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s".repeat(200));
    std::fs::create_dir(&scratch).unwrap();
    let (config, folder) = prepare_bus(&scratch, runtime.path()).unwrap();
    assert!(config.starts_with(&scratch), "config stays in scratch");
    assert_eq!(folder.dir.parent(), Some(runtime.path()));
    assert_eq!(folder.socket, folder.dir.join("s"));
    assert!(folder.socket.as_os_str().len() <= MAX_SOCKET_PATH);
    let name = folder.dir.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with(RUNTIME_PREFIX) && name.len() == RUNTIME_PREFIX.len() + 8);
    assert!(
        name[RUNTIME_PREFIX.len()..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    );
    let mode = std::fs::metadata(&folder.dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains(&format!(
        "<listen>unix:path={}</listen>",
        folder.socket.display()
    )));
    // A second session gets its own folder.
    let scratch2 = root.path().join("second");
    std::fs::create_dir(&scratch2).unwrap();
    let (_, second) = prepare_bus(&scratch2, runtime.path()).unwrap();
    assert_ne!(second.dir, folder.dir);
    // A prepare that fails (its scratch is missing) removes only its own
    // new folder: the two earlier ones stay.
    assert!(prepare_bus(&root.path().join("missing"), runtime.path()).is_err());
    assert_eq!(std::fs::read_dir(runtime.path()).unwrap().count(), 2);
    assert!(folder.dir.exists() && second.dir.exists());
}

#[test]
fn a_bus_socket_path_that_does_not_fit_is_refused() {
    assert_eq!(MAX_SOCKET_PATH, 99, "libdbus's limit, not the kernel's 107");
    let root = tempfile::tempdir().unwrap();
    let long = root.path().join("a".repeat(MAX_SOCKET_PATH));
    std::fs::create_dir(&long).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&long, std::fs::Permissions::from_mode(0o700)).unwrap();
    let err = create_runtime_folder(&long).unwrap_err();
    assert!(err.contains("at most 99"), "{err}");
    assert_eq!(
        std::fs::read_dir(&long).unwrap().count(),
        0,
        "nothing is created"
    );
}

#[test]
fn a_runtime_dir_with_unsafe_characters_is_refused_clearly() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    for name in [
        "run dir", "run+dir", "run~dir", "run@dir", "run,dir", "run=dir",
    ] {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = create_runtime_folder(&dir).unwrap_err();
        assert!(err.contains("D-Bus address cannot carry"), "{name}: {err}");
        assert!(err.contains("Set XDG_RUNTIME_DIR"), "{name}: {err}");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "{name}: nothing created"
        );
    }
}

#[test]
fn an_unsafe_runtime_dir_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    assert!(check_runtime_dir(Path::new("relative/run")).is_err());
    let open = tempfile::tempdir().unwrap();
    std::fs::set_permissions(open.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(
        check_runtime_dir(open.path())
            .unwrap_err()
            .contains("group or others")
    );
    let real = runtime_dir();
    let root = tempfile::tempdir().unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    assert!(
        check_runtime_dir(&link)
            .unwrap_err()
            .contains("not a real directory")
    );
    assert!(check_runtime_dir(real.path()).is_ok());
}

#[test]
fn cleanup_removes_only_our_own_socket_and_folder() {
    let runtime = runtime_dir();
    let neighbour = runtime.path().join("someone-else");
    std::fs::create_dir(&neighbour).unwrap();
    std::fs::write(neighbour.join("keep"), b"x").unwrap();
    std::fs::write(runtime.path().join("bus"), b"not ours").unwrap();

    // Normal case: our socket and our empty folder go; nothing else.
    let folder = create_runtime_folder(runtime.path()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&folder.socket).unwrap();
    assert_eq!(
        folder.remove(),
        Removed {
            socket: true,
            folder: true
        }
    );
    drop(listener);
    assert!(!folder.dir.exists());
    assert!(neighbour.join("keep").exists() && runtime.path().join("bus").exists());

    // Something else in our folder: socket removed, the rest and the folder stay.
    let folder = create_runtime_folder(runtime.path()).unwrap();
    let _l = std::os::unix::net::UnixListener::bind(&folder.socket).unwrap();
    std::fs::write(folder.dir.join("foreign"), b"x").unwrap();
    assert_eq!(
        folder.remove(),
        Removed {
            socket: true,
            folder: false
        }
    );
    assert!(folder.dir.join("foreign").exists());

    // `s` is not a socket: it is not removed.
    let folder = create_runtime_folder(runtime.path()).unwrap();
    std::fs::write(&folder.socket, b"regular file").unwrap();
    assert_eq!(
        folder.remove(),
        Removed {
            socket: false,
            folder: false
        }
    );
    assert!(folder.socket.exists());

    // The folder was replaced by another one with the same name: untouched.
    let folder = create_runtime_folder(runtime.path()).unwrap();
    std::fs::remove_dir(&folder.dir).unwrap();
    std::fs::create_dir(&folder.dir).unwrap();
    let _l = std::os::unix::net::UnixListener::bind(&folder.socket).unwrap();
    assert_eq!(
        folder.remove(),
        Removed {
            socket: false,
            folder: false
        }
    );
    assert!(folder.socket.exists());
    assert!(neighbour.join("keep").exists());
}

/// Starts a real `dbus-daemon` (our own child), stops it with one SIGTERM
/// and checks the cleanup. `EMUWIZ_FINDER_BUS_DIR` stands in for
/// `XDG_RUNTIME_DIR` (a 0700 folder in the sandbox's private `/tmp`).
#[test]
#[ignore = "starts dbus-daemon; run in the sandbox with EMUWIZ_FINDER_BUS_DIR"]
fn private_bus_starts_listens_and_stops() {
    use std::os::unix::fs::PermissionsExt;
    let runtime =
        PathBuf::from(std::env::var_os("EMUWIZ_FINDER_BUS_DIR").expect("EMUWIZ_FINDER_BUS_DIR"));
    let scratch = tempfile::tempdir().unwrap();
    let bus =
        PrivateBus::start(Path::new(super::bus::DBUS_DAEMON), scratch.path(), &runtime).unwrap();
    let dir = bus.folder().to_path_buf();
    let socket = dir.join("s");
    assert_eq!(dir.parent(), Some(runtime.as_path()));
    assert_eq!(bus.address(), bus_address(&socket));
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert!(std::os::unix::net::UnixStream::connect(&socket).is_ok());
    let outcome = bus.stop();
    eprintln!("BUS stop: {outcome:?}");
    assert!(
        matches!(outcome, StopOutcome::ForceClosed(_)),
        "{outcome:?}"
    );
    assert!(!dir.exists(), "our socket folder is removed after stop");
    assert_eq!(
        std::fs::read_dir(&runtime).unwrap().count(),
        0,
        "nothing else touched or left"
    );
}

#[test]
fn generated_config_keeps_everything_in_scratch_and_off_the_network() {
    let scratch = PathBuf::from("/scratch/s1");
    let text = generated_config(&scratch, &scratch.join("system")).unwrap();
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key} = ")))
            .unwrap_or_else(|| panic!("{key} missing"))
            .to_string()
    };
    for key in [
        "savefile_directory",
        "savestate_directory",
        "system_directory",
        "log_dir",
        "cheat_database_path",
        "cache_directory",
        "core_options_path",
        "core_assets_directory",
        "runtime_log_directory",
        "recording_output_directory",
        "content_favorites_path",
        "content_history_path",
        "content_image_history_path",
        "content_music_history_path",
        "content_video_history_path",
    ] {
        assert!(value(key).starts_with("\"/scratch/s1/"), "{key}");
    }
    for key in [
        "quit_press_twice",
        "cloud_sync_enable",
        "ai_service_enable",
        "menu_show_online_updater",
        "netplay_nat_traversal",
        "netplay_use_mitm_server",
        "core_info_cache_enable",
        "rewind_enable",
        "run_ahead_enabled",
        "preemptive_frames_enable",
        "quick_menu_show_save_load_state",
        "quick_menu_show_cheats",
        "content_show_netplay",
        "settings_show_network",
    ] {
        assert_eq!(value(key), "\"false\"", "{key}");
    }
    for key in [
        "input_pause_toggle",
        "input_frame_advance",
        "input_frame_advance_btn",
        "input_load_state",
        "input_load_state_axis",
        "input_save_state_mbtn",
        "input_rewind",
        "input_reset",
        "input_cheat_toggle",
        "input_netplay_host_toggle",
        "input_toggle_fullscreen",
        "input_shader_next",
        "input_shader_prev",
        "input_shader_toggle",
        "input_exit_emulator",
        "input_exit_emulator_btn",
    ] {
        assert_eq!(value(key), "\"nul\"", "{key}");
    }
    for key in [
        "network_cmd_enable",
        "config_save_on_exit",
        "cheevos_enable",
        "network_on_demand_thumbnails",
        "savestate_auto_load",
        "savestate_auto_save",
        "savestates_in_content_dir",
        "savefiles_in_content_dir",
        "auto_overrides_enable",
        "pause_nonactive",
        "apply_cheats_after_load",
    ] {
        assert_eq!(value(key), "\"false\"", "{key}");
    }
    assert_eq!(value("stdin_cmd_enable"), "\"true\"");
    assert_eq!(value("frontend_log_level"), "\"1\"");
    assert!(generated_config(Path::new("/bad\"path"), Path::new("/s")).is_err());
}

#[test]
fn session_prepare_seeds_overrides_and_refuses_reuse() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(&seed, "video_driver = \"gl\"\nsavestate_directory = \"/real/states\"\nnetwork_cmd_enable = \"true\"\n").unwrap();
    let launch = test_launch(root.path(), &scratch, Some(seed.clone()));
    let (config, args, _) = super::session::prepare(&launch).unwrap();
    // RetroArch gets the scratch copy of the game, never the original.
    let copy = PathBuf::from(&args[4]);
    assert_eq!(copy, scratch.join("content/frogger.tzx"));
    assert_eq!(std::fs::read(&copy).unwrap(), b"game bytes");
    assert_eq!(
        std::fs::read(scratch.join("system/48.rom")).unwrap(),
        b"rom bytes"
    );
    assert_eq!(
        std::fs::read(root.path().join("frogger.tzx")).unwrap(),
        b"game bytes"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("video_driver = \"gl\""));
    assert!(!text.contains("/real/states"));
    assert!(!text.contains("network_cmd_enable = \"true\""));
    assert_eq!(args[0], "--config");
    assert_eq!(
        PathBuf::from(&args[3]),
        root.path().join("cores/fuse_libretro.so")
    );
    // The seed was only read.
    assert!(
        std::fs::read_to_string(&seed)
            .unwrap()
            .contains("/real/states")
    );
    // A used scratch folder is refused.
    assert!(matches!(
        super::session::prepare(&launch),
        Err(super::session::FinderStartError::Scratch(_))
    ));
    // linuxraw takes stdin.
    let s2 = root.path().join("s2");
    std::fs::create_dir(&s2).unwrap();
    std::fs::write(&seed, "input_driver = \"linuxraw\"\n").unwrap();
    let mut l2 = launch.clone();
    l2.scratch = s2;
    assert!(matches!(
        super::session::prepare(&l2),
        Err(super::session::FinderStartError::Config(_))
    ));
}

/// A core folder `<root>/cores` with `fuse_libretro.so` and its `.info`
/// (portable layout), so the tests never depend on the host's packages.
fn fake_core(root: &Path) -> PathBuf {
    let cores = root.join("cores");
    std::fs::create_dir_all(&cores).unwrap();
    std::fs::write(cores.join("fuse_libretro.so"), b"core").unwrap();
    std::fs::write(
        cores.join("fuse_libretro.info"),
        "corename = \"Fuse\"\nsystemid = \"zx_spectrum\"\n",
    )
    .unwrap();
    cores.join("fuse_libretro.so")
}

fn test_launch(root: &Path, scratch: &Path, seed: Option<PathBuf>) -> super::session::FinderLaunch {
    std::fs::write(root.join("frogger.tzx"), b"game bytes").unwrap();
    std::fs::write(root.join("48.rom"), b"rom bytes").unwrap();
    super::session::FinderLaunch {
        program: PathBuf::from("/usr/bin/retroarch"),
        program_args: vec![],
        core: fake_core(root),
        content: root.join("frogger.tzx"),
        seed_config: seed,
        firmware: vec![root.join("48.rom")],
        scratch: scratch.to_path_buf(),
        environment: FinderEnvironment {
            display: None,
            xauthority: None,
            wayland_display: None,
            xdg_runtime_dir: None,
            path: "/usr/bin".into(),
        },
        options: options(),
        quit_wait: Duration::from_secs(4),
        term_wait: Duration::from_secs(3),
        dbus_daemon: PathBuf::from(super::bus::DBUS_DAEMON),
        core_options: vec![],
        progress: None,
        start_code: None,
    }
}

/// A session for `content`, in a fresh empty scratch folder.
fn start_in(
    root: &Path,
    content: &Path,
) -> (
    Result<super::session::FinderSession, super::session::FinderStartError>,
    PathBuf,
) {
    let scratch = root.join("s");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir(&scratch).unwrap();
    let mut launch = test_launch(root, &scratch, None);
    launch.content = content.to_path_buf();
    (super::session::FinderSession::start(launch), scratch)
}

/// Owner 2026-12-03: Cheat Finder asks a safely prepared copy (here a CD32 disc
/// prepared from a ZIP) exactly Play's checks, by its launch file or a link to
/// it, and is no longer refused as a prepared copy.
#[test]
fn a_verified_prepared_copy_can_be_used_by_cheat_finder() {
    use super::session::FinderStartError;
    use crate::recovery::prepared_media::{FINDER_STORES, launch_refusal_in, source_refusal_in};
    let (_lab, store, cue) = crate::recovery::prepared_copy_for_tests();
    assert_eq!(launch_refusal_in(std::slice::from_ref(&store), &cue), None);
    assert_eq!(source_refusal_in(std::slice::from_ref(&store), &cue), None);
    FINDER_STORES.with(|stores| *stores.borrow_mut() = Some(vec![store]));
    let root = tempfile::tempdir().unwrap();
    let link = root.path().join("linked.cue");
    std::os::unix::fs::symlink(&cue, &link).unwrap();
    for content in [&cue, &link] {
        let (started, scratch) = start_in(root.path(), content);
        // Past the prepared-copy check. This copy is a disc (a .cue with its
        // tracks), which the finder cannot run yet for its own reason: it
        // copies one file into its scratch folder (multi-file games: Stage D).
        match started {
            Err(FinderStartError::Scratch(why)) => assert!(why.contains("multi-file"), "{why}"),
            Err(other) => panic!("{}: {other}", content.display()),
            Ok(_) => panic!("{} was started", content.display()),
        }
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
    FINDER_STORES.with(|stores| *stores.borrow_mut() = None);
}

/// What stays refused, before anything is created: a file of a prepared copy
/// that is not its launch file (directly or through a link), and a prepared
/// copy whose ZIP changed since it was prepared. The original ZIP is only read.
#[test]
fn an_unsafe_prepared_source_is_still_refused_and_nothing_is_created() {
    use super::session::FinderStartError;
    use crate::recovery::prepared_media::FINDER_STORES;
    let (_lab, store, cue, zip) = crate::recovery::prepared_copy_with_source_for_tests();
    FINDER_STORES.with(|stores| *stores.borrow_mut() = Some(vec![store]));
    let root = tempfile::tempdir().unwrap();
    let track = std::fs::read_dir(cue.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| *path != cue)
        .unwrap();
    let link = root.path().join("linked.bin");
    std::os::unix::fs::symlink(&track, &link).unwrap();
    let refused = |content: &Path| {
        let (started, scratch) = start_in(root.path(), content);
        match started {
            Err(FinderStartError::PreparedCopy(why)) => assert!(!why.is_empty()),
            Err(other) => panic!("{}: {other}", content.display()),
            Ok(_) => panic!("{} was started", content.display()),
        }
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    };
    refused(&track);
    refused(&link);
    // The ZIP is replaced by another one (a different disc): the copy no
    // longer stands for it, so neither Play nor Cheat Finder starts it.
    let mut bytes = std::fs::read(&zip).unwrap();
    bytes.extend_from_slice(b"another disc");
    std::fs::write(&zip, bytes).unwrap();
    refused(&cue);
    FINDER_STORES.with(|stores| *stores.borrow_mut() = None);
}

#[test]
fn a_hostile_seed_cannot_turn_the_network_on_or_leak_credentials() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(
        &seed,
        concat!(
            "cloud_sync_enable = \"true\"\n",
            "cloud_sync_driver = \"webdav\"\n",
            "webdav_url = \"https://dav.invalid/\"\n",
            "webdav_username = \"someone\"\n",
            "webdav_password = \"SECRET-webdav\"\n",
            "cheevos_username = \"someone\"\n",
            "cheevos_password = \"SECRET-cheevos\"\n",
            "cheevos_token = \"SECRET-token\"\n",
            "twitch_stream_key = \"SECRET-stream\"\n",
            "netplay_password = \"SECRET-netplay\"\n",
            "kiosk_mode_password = \"SECRET-kiosk\"\n",
            "ai_service_enable = \"true\"\n",
            "netplay_nat_traversal = \"true\"\n",
            "network_cmd_enable = \"true\"\n",
            "quit_press_twice = \"true\"\n",
            "run_ahead_enabled = \"true\"\n",
            "preemptive_frames_enable = \"true\"\n",
            "input_runahead_toggle = \"f9\"\n",
            "input_preempt_toggle_btn = \"7\"\n",
            "input_load_state = \"f4\"\n",
            "input_frame_advance = \"k\"\n",
            "content_history_path = \"/real/history.lpl\"\n",
            "system_directory = \"/real/bios\"\n",
            "video_driver = \"gl\"\n",
        ),
    )
    .unwrap();
    let launch = test_launch(root.path(), &scratch, Some(seed));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains("SECRET"), "{text}");
    assert!(!text.contains("someone"), "{text}");
    assert!(!text.contains("/real/"), "{text}");
    for forced in [
        "cloud_sync_enable = \"false\"",
        "ai_service_enable = \"false\"",
        "netplay_nat_traversal = \"false\"",
        "network_cmd_enable = \"false\"",
        "quit_press_twice = \"false\"",
        "run_ahead_enabled = \"false\"",
        "preemptive_frames_enable = \"false\"",
        "input_runahead_toggle = \"nul\"",
        "input_runahead_toggle_btn = \"nul\"",
        "input_preempt_toggle = \"nul\"",
        "input_preempt_toggle_btn = \"nul\"",
        "input_load_state = \"nul\"",
        "input_frame_advance = \"nul\"",
    ] {
        assert!(text.contains(forced), "{forced}");
        let key = forced.split(' ').next().unwrap();
        assert_eq!(
            text.lines()
                .filter(|l| l.starts_with(&format!("{key} ")))
                .count(),
            1,
            "{key} appears once"
        );
    }
    assert!(
        text.contains("video_driver = \"gl\""),
        "other seed settings kept"
    );
}

#[test]
fn only_allowlisted_seed_settings_with_plain_values_are_carried_over() {
    let seed = concat!(
        "# a comment\n",
        "video_driver = \"vulkan\"\n",
        "video_driver = \"gl\"\n",
        "video_fullscreen = \"true\"\n",
        "audio_driver = \"pipewire\"\n",
        "input_driver = \"x\"\n",
        "input_joypad_driver = \"udev\"\n",
        "input_player1_a = \"x\"\n",
        "input_player1_a_btn = \"0\"\n",
        "input_player2_up_btn = \"h0up\"\n",
        "input_player1_l_x_plus_axis = \"+0\"\n",
        "input_player4_joypad_index = \"3\"\n",
        // Not on the allowlist, or not a plain value:
        "input_player5_a = \"x\"\n",
        "input_player01_a = \"x\"\n",
        "input_player1_turbo = \"t\"\n",
        "input_player1_a_mbtn_extra = \"1\"\n",
        "input_menu_toggle = \"f1\"\n",
        "input_save_state = \"f2\"\n",
        "audio_device = \"hw:0\"\n",
        "video_shader = \"/real/shader.slangp\"\n",
        "video_scale = \"/etc/passwd\"\n",
        "video_monitor_index = \"0 1\"\n",
        "video_fullscreen_x = 1920\n",
        "savestate_auto_load = \"true\"\n",
        "libretro_directory = \"/real/cores\"\n",
        "cheevos_password = \"SECRET\"\n",
        "network_cmd_enable = \"true\"\n",
        "#include \"/real/other.cfg\"\n",
        "not a setting\n",
    );
    let (text, filter) = super::session::allowlisted_seed(seed);
    assert_eq!(
        text,
        concat!(
            "audio_driver = \"pipewire\"\n",
            "input_driver = \"x\"\n",
            "input_joypad_driver = \"udev\"\n",
            "input_player1_a = \"x\"\n",
            "input_player1_a_btn = \"0\"\n",
            "input_player1_l_x_plus_axis = \"+0\"\n",
            "input_player2_up_btn = \"h0up\"\n",
            "input_player4_joypad_index = \"3\"\n",
            "video_driver = \"gl\"\n",
        )
    );
    assert_eq!(filter.kept, 9);
    assert_eq!(filter.dropped, 17);
}

#[test]
fn no_allowlisted_seed_key_is_a_credential_or_a_key_the_finder_owns() {
    let generated = generated_config(Path::new("/s"), Path::new("/s/system")).unwrap();
    let owned: Vec<&str> = generated
        .lines()
        .filter_map(|l| l.split_once(" = ").map(|(k, _)| k))
        .collect();
    let mut keys: Vec<String> = SEED_KEYS.iter().map(|k| k.to_string()).collect();
    for player in 1..=SEED_PLAYERS {
        for setting in SEED_PLAYER_KEYS {
            for suffix in ["", "_btn", "_axis", "_mbtn"] {
                keys.push(format!("input_player{player}_{setting}{suffix}"));
            }
        }
    }
    let allowed: Vec<&String> = keys.iter().filter(|k| is_seed_key(k)).collect();
    assert!(allowed.len() > SEED_KEYS.len());
    for key in allowed {
        assert!(!is_credential_key(key), "{key}");
        assert!(!owned.contains(&key.as_str()), "{key} is the finder's own");
        for word in [
            "save", "state", "cheat", "record", "path", "dir", "net", "url",
        ] {
            assert!(!key.contains(word), "{key} mentions {word}");
        }
    }
}

#[test]
fn the_finder_always_runs_windowed_whatever_the_seed_says() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(
        &seed,
        concat!(
            "video_fullscreen = \"true\"\n",
            "video_windowed_fullscreen = \"true\"\n",
            "video_monitor_index = \"1\"\n",
            "video_driver = \"gl\"\n",
        ),
    )
    .unwrap();
    let launch = test_launch(root.path(), &scratch, Some(seed));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    for (key, value) in [
        ("video_fullscreen", "\"false\""),
        ("video_windowed_fullscreen", "\"false\""),
    ] {
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with(&format!("{key} ")))
            .collect();
        assert_eq!(lines, [format!("{key} = {value}")], "{key}");
    }
    assert!(!text.contains("video_monitor_index"), "{text}");
    assert!(text.contains("video_driver = \"gl\""));
    for key in [
        "video_fullscreen",
        "video_windowed_fullscreen",
        "video_monitor_index",
    ] {
        assert!(!is_seed_key(key), "{key}");
    }
}

#[test]
fn no_seed_line_can_override_a_setting_the_finder_forces() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let generated = generated_config(&scratch, &scratch.join("system")).unwrap();
    let forced: Vec<(&str, &str)> = generated
        .lines()
        .filter_map(|l| l.split_once(" = "))
        .collect();
    // Every forced key with a plain value (so only the key decides), plus
    // settings in each forced area that the finder leaves at RetroArch's
    // default: hotkeys, quit, saves, states, network, cheats, recording.
    let mut seed: String = forced
        .iter()
        .map(|(k, _)| format!("{k} = \"1\"\n"))
        .collect();
    for key in [
        "input_exit_emulator",
        "input_exit_emulator_btn",
        "input_menu_toggle",
        "input_enable_hotkey",
        "input_state_slot_increase",
        "input_recording_toggle",
        "input_streaming_toggle",
        "input_netplay_fade_chat_toggle",
        "quit_on_close_content",
        "savestate_thumbnail_enable",
        "savestate_max_keep",
        "savefile_compression",
        "sort_savefiles_enable",
        "network_buildbot_auto_extract_archive",
        "netplay_mode",
        "netplay_ip_port",
        "cheevos_hardcore_mode_enable",
        "cheat_apply_after_toggle",
        "video_record",
        "streaming_mode",
        "record_config",
        "libretro_directory",
        "libretro_info_path",
        "rgui_browser_directory",
    ] {
        seed.push_str(&format!("{key} = \"1\"\n"));
    }
    let (kept, filter) = super::session::allowlisted_seed(&seed);
    assert_eq!(kept, "", "nothing forced or nearby comes from the seed");
    assert_eq!(filter.kept, 0);
    let path = root.path().join("seed.cfg");
    std::fs::write(&path, &seed).unwrap();
    let launch = test_launch(root.path(), &scratch, Some(path));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    for (key, value) in forced {
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.split_once(" = ").is_some_and(|(k, _)| k == key))
            .collect();
        assert_eq!(lines, [format!("{key} = {value}")], "{key}");
    }
}

#[test]
fn the_seed_is_read_once_and_its_hash_is_of_the_bytes_parsed() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let seed = root.path().join("retroarch.cfg");
    let body = "video_driver = \"gl\"\ninput_player1_a = \"x\"\n";
    std::fs::write(&seed, body).unwrap();
    let read = read_seed_once(Some(&seed));
    assert_eq!(read.text.as_deref(), Some(body));
    let parsed: [u8; 32] = Sha256::digest(read.text.as_ref().unwrap().as_bytes()).into();
    assert_eq!(read.hash, Some(Ok(Some(parsed))));
    assert_eq!(seed_fingerprint(&seed), Ok(Some(parsed)));

    assert!(read_seed_once(None).hash.is_none());
    let missing = read_seed_once(Some(&root.path().join("none.cfg")));
    assert_eq!(
        missing.outcome,
        crate::launch::cheat_runtime_retroarch::SeedOutcome::NoRealConfig
    );
    assert_eq!(missing.hash, Some(Ok(None)));

    let link = root.path().join("link.cfg");
    std::os::unix::fs::symlink(&seed, &link).unwrap();
    let linked = read_seed_once(Some(&link));
    assert!(linked.text.is_none());
    assert!(matches!(linked.hash, Some(Err(_))));

    let binary = root.path().join("binary.cfg");
    std::fs::write(&binary, [0xff, 0xfe, b'\n']).unwrap();
    let not_text = read_seed_once(Some(&binary));
    assert!(not_text.text.is_none());
    assert!(matches!(not_text.hash, Some(Ok(Some(_)))));

    let big = root.path().join("big.cfg");
    std::fs::write(&big, vec![b'#'; super::session::SEED_LIMIT as usize + 1]).unwrap();
    let too_big = read_seed_once(Some(&big));
    assert!(too_big.text.is_none());
    assert!(matches!(too_big.hash, Some(Err(_))));
    assert!(read_seed_once(Some(root.path())).text.is_none());
    // Nothing was changed by reading.
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), body);
}

#[test]
fn every_retroarch_hotkey_except_game_focus_is_unbound_in_all_four_forms() {
    // RetroArch 1.21.0 configuration.c DECLARE_META_BIND names, one each.
    const ALL: [&str; 55] = [
        "ai_service",
        "audio_mute",
        "cheat_index_minus",
        "cheat_index_plus",
        "cheat_toggle",
        "close_content",
        "desktop_menu_toggle",
        "disk_eject_toggle",
        "disk_next",
        "disk_prev",
        "enable_hotkey",
        "exit_emulator",
        "fps_toggle",
        "frame_advance",
        "game_focus_toggle",
        "grab_mouse_toggle",
        "halt_replay",
        "hold_fast_forward",
        "hold_slowmotion",
        "load_state",
        "menu_toggle",
        "netplay_fade_chat_toggle",
        "netplay_game_watch",
        "netplay_host_toggle",
        "netplay_ping_toggle",
        "netplay_player_chat",
        "osk_toggle",
        "overlay_next",
        "pause_toggle",
        "play_replay",
        "preempt_toggle",
        "record_replay",
        "recording_toggle",
        "replay_slot_decrease",
        "replay_slot_increase",
        "reset",
        "rewind",
        "runahead_toggle",
        "save_state",
        "screenshot",
        "send_debug_info",
        "shader_next",
        "shader_prev",
        "shader_toggle",
        "state_slot_decrease",
        "state_slot_increase",
        "streaming_toggle",
        "toggle_fast_forward",
        "toggle_fullscreen",
        "toggle_slowmotion",
        "toggle_statistics",
        "toggle_vrr_runloop",
        "turbo_fire_toggle",
        "volume_down",
        "volume_up",
    ];
    let generated = generated_config(Path::new("/s"), Path::new("/s/system")).unwrap();
    let value = |key: &str| {
        let lines: Vec<&str> = generated
            .lines()
            .filter_map(|l| l.split_once(" = "))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v)
            .collect();
        lines
    };
    for name in ALL {
        for suffix in ["", "_btn", "_axis", "_mbtn"] {
            let key = format!("input_{name}{suffix}");
            if name == "game_focus_toggle" {
                assert!(value(&key).is_empty(), "{key} keeps RetroArch's default");
            } else {
                assert_eq!(value(&key), ["\"nul\""], "{key}");
            }
        }
    }
}

#[test]
fn the_generated_config_sets_automatic_game_focus_to_detect() {
    let generated = generated_config(Path::new("/s"), Path::new("/s/system")).unwrap();
    assert!(generated.contains("input_auto_game_focus = \"2\"\n"));
    assert_eq!(generated.matches("input_auto_game_focus").count(), 1);
}

#[test]
fn the_seed_hash_is_read_without_following_links_or_changing_the_file() {
    let root = tempfile::tempdir().unwrap();
    let seed = root.path().join("retroarch.cfg");
    std::fs::write(&seed, "video_driver = \"gl\"\n").unwrap();
    let before = std::fs::metadata(&seed).unwrap().modified().unwrap();
    let a = seed_fingerprint(&seed).unwrap().unwrap();
    assert_eq!(seed_fingerprint(&seed).unwrap(), Some(a));
    assert_eq!(std::fs::read(&seed).unwrap(), b"video_driver = \"gl\"\n");
    assert_eq!(
        std::fs::metadata(&seed).unwrap().modified().unwrap(),
        before
    );
    assert_eq!(seed_fingerprint(&root.path().join("none.cfg")), Ok(None));
    let link = root.path().join("link.cfg");
    std::os::unix::fs::symlink(&seed, &link).unwrap();
    assert!(seed_fingerprint(&link).is_err());
    assert!(seed_fingerprint(root.path()).is_err());
    std::fs::write(&seed, "video_driver = \"vulkan\"\n").unwrap();
    assert_ne!(seed_fingerprint(&seed).unwrap(), Some(a));
}

#[test]
fn a_changed_or_unreadable_seed_is_reported_after_the_session() {
    let root = tempfile::tempdir().unwrap();
    let seed = root.path().join("retroarch.cfg");
    std::fs::write(&seed, "a = \"1\"\n").unwrap();
    let before = Some(seed_fingerprint(&seed));
    assert_eq!(super::session::seed_check(None, &None), SeedCheck::NoSeed);
    assert_eq!(
        super::session::seed_check(Some(&seed), &before),
        SeedCheck::Unchanged
    );
    std::fs::write(&seed, "a = \"2\"\n").unwrap();
    let changed = super::session::seed_check(Some(&seed), &before);
    assert_eq!(changed, SeedCheck::Changed);
    assert!(
        changed
            .notice()
            .unwrap()
            .contains("changed while the finder ran")
    );
    std::fs::remove_file(&seed).unwrap();
    assert_eq!(
        super::session::seed_check(Some(&seed), &before),
        SeedCheck::Changed
    );
    let missing = Some(Ok(None));
    assert_eq!(
        super::session::seed_check(Some(&seed), &missing),
        SeedCheck::Unchanged
    );
    let unreadable = Some(Err("denied".to_string()));
    assert!(matches!(
        super::session::seed_check(Some(&seed), &unreadable),
        SeedCheck::Unreadable(_)
    ));
    assert_eq!(SeedCheck::Unchanged.notice(), None);
}

#[test]
fn prepare_writes_only_allowlisted_seed_lines_and_leaves_the_seed_as_it_was() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    let original = concat!(
        "video_driver = \"gl\"\n",
        "input_player1_a = \"x\"\n",
        "menu_driver = \"ozone\"\n",
        "video_shader_enable = \"true\"\n",
        "fps_show = \"true\"\n",
    );
    std::fs::write(&seed, original).unwrap();
    let before = seed_fingerprint(&seed).unwrap();
    let launch = test_launch(root.path(), &scratch, Some(seed.clone()));
    let (config, _, outcome) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    let (seeded, generated) = text.split_once("# --- generated").unwrap();
    assert_eq!(seeded, "input_player1_a = \"x\"\nvideo_driver = \"gl\"\n");
    assert!(!generated.contains("ozone") && !generated.contains("fps_show"));
    assert_eq!(
        outcome,
        crate::launch::cheat_runtime_retroarch::SeedOutcome::Seeded { lines: 2 }
    );
    assert_eq!(seed_fingerprint(&seed).unwrap(), before);
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), original);
}

#[test]
fn only_allowlisted_core_options_with_fixed_values_are_accepted() {
    assert_eq!(
        CoreOption::from_pair("fuse_machine", "Spectrum 48K"),
        Ok(CoreOption::FuseMachine(FuseMachine::Spectrum48K))
    );
    assert_eq!(
        CoreOption::from_pair("fuse_machine", "Spectrum 128K"),
        Ok(CoreOption::FuseMachine(FuseMachine::Spectrum128K))
    );
    // W7: gambatte pinned to the original Game Boy; its other modes refused.
    assert_eq!(
        CoreOption::from_pair("gambatte_gb_hwmode", "GB"),
        Ok(CoreOption::GambatteHwmode(
            super::session::GambatteHwmode::GameBoy
        ))
    );
    assert_eq!(
        core_options_text(&[CoreOption::from_pair("gambatte_gb_hwmode", "GB").unwrap()]).unwrap(),
        "gambatte_gb_hwmode = \"GB\"\n"
    );
    for (name, value) in [
        ("gambatte_gb_hwmode", "Auto"),
        ("gambatte_gb_hwmode", "GBA"),
        ("gambatte_gb_hwmode", "GBC"),
        ("gambatte_gb_hwmode", "gb"),
        // Values the core has, but that are not on the list.
        ("fuse_machine", "Spectrum 128Ke"),
        ("fuse_machine", "Spectrum 48K (NTSC)"),
        // Case, spacing, empty, injection.
        ("fuse_machine", "spectrum 128k"),
        ("fuse_machine", " Spectrum 48K"),
        ("fuse_machine", ""),
        (
            "fuse_machine",
            "Spectrum 48K\"\nnetwork_cmd_enable = \"true",
        ),
        // Names that are not on the list.
        ("Fuse_Machine", "Spectrum 48K"),
        ("fuse_machine ", "Spectrum 48K"),
        ("gambatte_gb_colorization", "auto"),
        ("core_options_path", "/real"),
        ("", ""),
    ] {
        assert!(
            CoreOption::from_pair(name, value).is_err(),
            "{name:?}={value:?}"
        );
    }
}

#[test]
fn n64_exploration_settings_are_exact_pairs_and_nothing_else() {
    for (name, value) in [
        ("parallel-n64-gfxplugin", "angrylion"),
        ("parallel-n64-rspplugin", "cxd4"),
        ("parallel-n64-OverrideSaveType", "Flash"),
        ("parallel-n64-OverrideSaveType", "None"),
        ("parallel-n64-pak1", "memory"),
    ] {
        let option = CoreOption::from_pair(name, value).unwrap();
        assert_eq!((option.name(), option.value()), (name, value));
    }
    for (name, value) in [
        ("parallel-n64-gfxplugin", "glide64"),
        ("parallel-n64-gfxplugin", "Angrylion"),
        ("parallel-n64-pak1", "rumble\"\nnetwork_cmd_enable = \"true"),
        ("parallel-n64-unknown", "x"),
        ("parallel-n64-", ""),
        ("parallel-n64-pak1", ""),
    ] {
        assert!(
            CoreOption::from_pair(name, value).is_err(),
            "{name:?}={value:?}"
        );
    }
}

#[test]
fn core_options_are_written_to_scratch_once_each() {
    let both = [
        CoreOption::FuseMachine(FuseMachine::Spectrum48K),
        CoreOption::FuseMachine(FuseMachine::Spectrum128K),
    ];
    assert!(core_options_text(&both).unwrap_err().contains("twice"));
    assert_eq!(core_options_text(&[]).unwrap(), "");

    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(
        &seed,
        "global_core_options = \"false\"\ncore_options_path = \"/real/opts.cfg\"\n",
    )
    .unwrap();
    let mut launch = test_launch(root.path(), &scratch, Some(seed));
    launch.core_options = vec![CoreOption::FuseMachine(FuseMachine::Spectrum128K)];
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    let opts = scratch.join("core-options/retroarch-core-options.cfg");
    assert_eq!(
        std::fs::read_to_string(&opts).unwrap(),
        "fuse_machine = \"Spectrum 128K\"\n"
    );
    let text = std::fs::read_to_string(config).unwrap();
    assert!(
        text.contains("global_core_options = \"true\""),
        "forced over the seed"
    );
    assert!(
        !text.contains("/real/"),
        "the seed's options path is not used"
    );

    // Two of one name: refused before the file is written.
    let scratch2 = root.path().join("s2");
    std::fs::create_dir(&scratch2).unwrap();
    let mut launch = test_launch(root.path(), &scratch2, None);
    launch.core_options = both.to_vec();
    assert!(super::session::prepare(&launch).is_err());
    assert!(
        !scratch2
            .join("core-options/retroarch-core-options.cfg")
            .exists()
    );
}

/// Only a Game Boy Color game loses the original Game Boy pin; it is never
/// written.
#[test]
fn the_game_boy_pin_is_for_games_that_are_not_color_games() {
    let pin = CoreOption::from_pair("gambatte_gb_hwmode", "GB").unwrap();
    let mut rom = vec![0u8; 0x8000];
    rom[0x104..0x134].copy_from_slice(&crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO);
    for (flag, pinned) in [(0x00, true), (0x45, true), (0x80, false), (0xc0, false)] {
        rom[0x143] = flag;
        let root = tempfile::tempdir().unwrap();
        let scratch = root.path().join("s");
        std::fs::create_dir(&scratch).unwrap();
        let mut launch = test_launch(root.path(), &scratch, None);
        launch.content = root.path().join("game.gb");
        std::fs::write(&launch.content, &rom).unwrap();
        launch.core_options = vec![pin];
        super::session::prepare(&launch).unwrap();
        let options = scratch.join("core-options/retroarch-core-options.cfg");
        assert_eq!(options.exists(), pinned, "{flag:#x}");
        if pinned {
            assert_eq!(
                std::fs::read_to_string(&options).unwrap(),
                "gambatte_gb_hwmode = \"GB\"\n"
            );
        }
    }
}

#[test]
fn multi_file_games_are_refused_with_a_clear_message() {
    for name in [
        "game.cue", "Game.M3U", "disc.gdi", "disc.ccd", "disc.toc", "disc.mds",
    ] {
        let root = tempfile::tempdir().unwrap();
        let scratch = root.path().join("s");
        std::fs::create_dir(&scratch).unwrap();
        let mut launch = test_launch(root.path(), &scratch, None);
        std::fs::write(root.path().join(name), b"FILE \"track1.bin\" BINARY\n").unwrap();
        launch.content = root.path().join(name);
        let err = super::session::prepare(&launch).unwrap_err().to_string();
        assert!(err.contains("multi-file game"), "{name}: {err}");
        assert!(err.contains("Stage D"), "{name}: {err}");
        assert!(
            !scratch.join("content").exists(),
            "{name}: nothing set up or copied"
        );
    }
    // A single-file game with a similar name is not refused.
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let launch = test_launch(root.path(), &scratch, None);
    assert!(super::session::prepare(&launch).is_ok());
}

/// PUAE opens files that can name a prepared copy by its full path. Whatever
/// is chosen with it, nothing is copied and no session starts, by its plain or
/// a versioned core file; a single disk image gets past this.
#[test]
fn puae_is_started_with_a_single_disk_image_only() {
    use super::session::{FinderSession, FinderStartError, PUAE_SINGLE_FILES, prepare};
    use crate::recovery::prepared_media::FINDER_STORES;
    let (_lab, store, cue) = crate::recovery::prepared_copy_for_tests();
    FINDER_STORES.with(|stores| *stores.borrow_mut() = Some(vec![store]));
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    let setup = format!("cdimage0={}\n", cue.display());
    let launch = |core: &str, name: &str| {
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir(&scratch).unwrap();
        let mut launch = test_launch(root.path(), &scratch, None);
        launch.core = root.path().join("cores").join(core);
        std::fs::write(&launch.core, b"core").unwrap();
        std::fs::write(
            root.path().join("cores/puae_libretro.info"),
            "corename = \"PUAE\"\nsystemid = \"commodore_amiga\"\n",
        )
        .unwrap();
        launch.content = root.path().join(name);
        std::fs::write(&launch.content, &setup).unwrap();
        launch
    };
    for core in [
        "puae_libretro.so",
        "puae_libretro.so.1",
        "puae_libretro.so.1.2",
    ] {
        for name in [
            "x.uae",
            "x.UAE",
            "x.zip",
            "x.7z",
            "x.rp9",
            "x.lha",
            "x.slave",
            "x.info",
            "x",
            "x.adf.uae",
        ] {
            match FinderSession::start(launch(core, name)) {
                Err(FinderStartError::Content(why)) => {
                    assert!(why.contains(name) && why.contains("disk image"), "{why}");
                }
                Err(other) => panic!("{core} {name}: {other}"),
                Ok(_) => panic!("{core} {name} was started"),
            }
            assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0, "{name}");
        }
        // Playlists and cue sheets elsewhere that name a prepared copy.
        for name in ["x.m3u", "x.M3U", "x.cue", "x.ccd", "x.mds"] {
            assert!(matches!(
                FinderSession::start(launch(core, name)),
                Err(FinderStartError::Scratch(_))
            ));
            assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0, "{name}");
        }
    }
    for ext in PUAE_SINGLE_FILES {
        prepare(&launch("puae_libretro.so", &format!("x.{ext}"))).unwrap();
        prepare(&launch(
            "puae_libretro.so",
            &format!("x.{}", ext.to_uppercase()),
        ))
        .unwrap();
    }
    // Other cores are not asked this.
    prepare(&launch("fuse_libretro.so", "x.zip")).unwrap();
    FINDER_STORES.with(|stores| *stores.borrow_mut() = None);
}

#[test]
fn only_real_files_are_copied_in() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let mut launch = test_launch(root.path(), &scratch, None);
    launch.content = root.path().to_path_buf();
    assert!(matches!(
        super::session::prepare(&launch),
        Err(super::session::FinderStartError::Scratch(_))
    ));
    let s2 = root.path().join("s2");
    std::fs::create_dir(&s2).unwrap();
    let mut launch = test_launch(root.path(), &s2, None);
    launch.content = root.path().join("missing.tzx");
    assert!(matches!(
        super::session::prepare(&launch),
        Err(super::session::FinderStartError::Scratch(_))
    ));
}

// ---------------- live, in the spike sandbox (ignored) ----------------

/// Runs only when `EMUWIZ_FINDER_LIVE_SPEC` names a spec file (key=value
/// lines: program, arg (repeatable), core, content, scratch, seed,
/// firmware (repeatable), display, xdg_runtime_dir, path). Prints a report.
/// The launch a live spec file describes (see [`live_fuse_session`]).
fn live_launch() -> super::session::FinderLaunch {
    let spec_path = std::env::var_os("EMUWIZ_FINDER_LIVE_SPEC").expect("EMUWIZ_FINDER_LIVE_SPEC");
    let spec = std::fs::read_to_string(spec_path).unwrap();
    let get = |k: &str| {
        spec.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .map(str::to_string)
    };
    let args: Vec<OsString> = spec
        .lines()
        .filter_map(|l| l.strip_prefix("arg="))
        .map(OsString::from)
        .collect();
    let mut opts = StdinOptions::new("fuse_libretro", DiscoveryPlan::SIXTY_FOUR_K);
    opts.frame_witness = Some(FrameWitness::SPECTRUM_FRAMES);
    opts.input_polling = InputPolling::OncePerFrameObserved;
    let firmware: Vec<PathBuf> = spec
        .lines()
        .filter_map(|l| l.strip_prefix("firmware="))
        .map(PathBuf::from)
        .collect();
    super::session::FinderLaunch {
        program: PathBuf::from(get("program").unwrap()),
        program_args: args,
        core: PathBuf::from(get("core").unwrap()),
        content: PathBuf::from(get("content").unwrap()),
        seed_config: get("seed").map(PathBuf::from),
        firmware,
        scratch: PathBuf::from(get("scratch").unwrap()),
        environment: FinderEnvironment {
            display: get("display").map(OsString::from),
            xauthority: get("xauthority").map(OsString::from),
            wayland_display: None,
            xdg_runtime_dir: get("xdg_runtime_dir").map(OsString::from),
            path: get("path").unwrap().into(),
        },
        options: opts,
        quit_wait: super::QUIT_WAIT,
        term_wait: super::TERM_WAIT,
        dbus_daemon: PathBuf::from(super::bus::DBUS_DAEMON),
        // `machine=128k` in the spec: the 128K core option (a tape lets the
        // option choose the machine; a snapshot chooses its own).
        core_options: vec![CoreOption::FuseMachine(
            if spec.lines().any(|l| l == "machine=128k") {
                FuseMachine::Spectrum128K
            } else {
                FuseMachine::Spectrum48K
            },
        )],
        progress: None,
        start_code: None,
    }
}

#[test]
#[ignore = "needs RetroArch and a sandbox; see EMUWIZ_FINDER_LIVE_SPEC"]
fn live_fuse_session() {
    let launch = live_launch();
    eprintln!(
        "LIVE env names: {:?}",
        launch
            .environment
            .pairs(&launch.scratch.join("home"), "(private bus)")
            .iter()
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    );
    let started = Instant::now();
    let mut session = match super::session::FinderSession::start(launch) {
        Ok(s) => s,
        Err(e) => {
            if let super::session::FinderStartError::Connect { stderr, .. } = &e {
                eprintln!("LIVE stderr: {}", String::from_utf8_lossy(stderr));
            }
            panic!("LIVE start failed: {e}");
        }
    };
    eprintln!(
        "LIVE connected in {:?}, pid {}",
        started.elapsed(),
        session.pid()
    );
    let b = session.backend();
    eprintln!("LIVE report: {:?}", b.report());
    eprintln!(
        "LIVE segments: {} (first {:?})",
        b.segments().len(),
        b.segments().first()
    );
    eprintln!("LIVE capabilities: {:?}", b.capabilities());
    eprintln!("LIVE witness: {:?}", b.witness());
    let contract = run_contract(b, &ReadOptions::default());
    eprintln!("LIVE contract failures: {:?}", contract.failures());
    let frames_at = |b: &mut RetroArchStdinBackend| {
        let r = b.read(0x5C78, 2).unwrap();
        u16::from_le_bytes([r.bytes[0], r.bytes[1]])
    };
    b.pause().unwrap();
    let f0 = frames_at(b);
    let c0 = b.frame_count().unwrap().unwrap();
    for _ in 0..20 {
        b.frame_advance().unwrap();
    }
    let f1 = frames_at(b);
    let c1 = b.frame_count().unwrap().unwrap();
    eprintln!(
        "LIVE 20 steps: FRAMES {f0} -> {f1}, count {} -> {} ({:?}), last step {:?}",
        c0.value,
        c1.value,
        c1.basis,
        b.last_step()
    );
    let idn = b.identity().unwrap();
    let take = |b: &mut RetroArchStdinBackend| {
        take_snapshot(
            b,
            &idn,
            None,
            &SnapshotOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .unwrap()
    };
    let spec_u16 = ScanSpec {
        byte_order: Some(ByteOrder::Little),
        ..ScanSpec::new(ValueType::U16)
    };
    let t = Instant::now();
    let s0 = take(b);
    let snap_time = t.elapsed();
    let mut set = initial_scan(
        &s0,
        &spec_u16,
        &InitialScan::Unknown,
        &CandidateLimits::default(),
        &Cancellation::new(),
    )
    .unwrap();
    let mut prev = s0;
    for _ in 0..3 {
        b.frame_advance().unwrap();
        let cur = take(b);
        set = narrow(
            &set,
            &prev,
            &cur,
            &Narrow::IncreasedBy(Value::U16(1)),
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .unwrap();
        prev = cur;
    }
    let found: Vec<u64> = set.iter().map(|c| c.address).collect();
    eprintln!("LIVE snapshot took {snap_time:?}; unknown-value scan survivors: {found:x?}");
    eprintln!("LIVE noise: {:?}", b.noise());
    let bus = session.bus_address().unwrap_or_default().to_string();
    eprintln!("LIVE private bus: {bus}");
    let stop = session.stop();
    eprintln!(
        "LIVE stop: {:?} notice {:?}; bus {:?}; stderr {} bytes",
        stop.retroarch,
        stop.retroarch.notice(),
        stop.bus,
        stop.stderr.len()
    );
    assert_eq!(stop.retroarch.notice(), CLOSED_NOTICE);
    assert!(
        matches!(stop.bus, StopOutcome::ForceClosed(_)),
        "{:?}",
        stop.bus
    );
    assert!(contract.passed(), "{:?}", contract.failures());
    assert_eq!(f1, f0.wrapping_add(20));
    assert_eq!(c1.value, c0.value + 20);
    assert!(found.contains(&0x5C78), "{found:x?}");
}

// ---------------- core information (practical acceptance 2026-11-26) ----------------

fn info_file(dir: &Path, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("fuse_libretro.info"), text).unwrap();
}

const INFO: &str = "systemid = \"zx_spectrum\"\n";

/// The confirmed trigger: without both `libretro_directory` and
/// `libretro_info_path` RetroArch 1.21.0 crashes on the first GET_STATUS.
/// The generated config always has both, for the launched core, whatever
/// the seed's allowlist drops; and RetroArch's own log is switched on.
#[test]
fn the_config_always_names_the_launched_cores_folder_and_its_core_info() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let seed = root.path().join("seed.cfg");
    std::fs::write(
        &seed,
        "libretro_directory = \"/elsewhere/cores/\"\nvideo_driver = \"gl\"\n",
    )
    .unwrap();
    let launch = test_launch(root.path(), &scratch, Some(seed));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    let text = std::fs::read_to_string(config).unwrap();
    let value = |key: &str| {
        let found: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("{key} = ")))
            .collect();
        assert_eq!(found.len(), 1, "{key} once: {text}");
        found[0].to_string()
    };
    let cores = format!("\"{}/\"", root.path().join("cores").display());
    assert_eq!(value("libretro_directory"), cores);
    assert_eq!(value("libretro_info_path"), cores);
    assert_eq!(value("log_verbosity"), "\"true\"");
    // Nothing is ever written into the core folders.
    assert_eq!(value("core_info_cache_enable"), "\"false\"");
}

#[test]
fn unsafe_core_folder_values_are_never_written() {
    use super::session::{CoreInfo, core_info_config};
    let good = CoreInfo {
        cores_dir: PathBuf::from("/usr/lib/libretro"),
        info_dir: PathBuf::from("/usr/share/libretro/info/"),
    };
    assert_eq!(
        core_info_config(&good).unwrap(),
        "libretro_directory = \"/usr/lib/libretro/\"\nlibretro_info_path = \"/usr/share/libretro/info/\"\n"
    );
    for bad in [
        "/a\"b",
        "/a\nlibretro_directory = \"/x\"",
        "/a\rb",
        "/a\tb",
        "relative/info",
    ] {
        let info = CoreInfo {
            cores_dir: PathBuf::from("/usr/lib/libretro"),
            info_dir: PathBuf::from(bad),
        };
        assert!(core_info_config(&info).is_err(), "{bad:?}");
    }
}

#[test]
fn core_info_is_found_in_each_install_layout() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    let find = |core: &Path, seed: Option<&str>, home: Option<&Path>, system: &[&Path]| {
        resolve_core_info_in(core, seed, home, system).map(|i| i.info_dir)
    };
    // Debian/Ubuntu: <prefix>/lib/<triplet>/libretro + <prefix>/share/libretro/info.
    let deb = r.join("deb/usr/lib/x86_64-linux-gnu/libretro/fuse_libretro.so");
    info_file(&r.join("deb/usr/share/libretro/info"), INFO);
    std::fs::create_dir_all(deb.parent().unwrap()).unwrap();
    assert_eq!(
        find(&deb, None, None, &[]),
        Ok(r.join("deb/usr/share/libretro/info"))
    );
    // Arch and Fedora: <prefix>/lib/libretro, <prefix>/lib64/libretro.
    for lib in ["lib", "lib64"] {
        let core = r.join(format!("{lib}x/usr/{lib}/libretro/fuse_libretro.so"));
        info_file(&r.join(format!("{lib}x/usr/share/libretro/info")), INFO);
        assert_eq!(
            find(&core, None, None, &[]),
            Ok(r.join(format!("{lib}x/usr/share/libretro/info"))),
            "{lib}"
        );
    }
    // Portable / Online Updater: the .info next to the core.
    let portable = r.join("portable/cores/fuse_libretro.so");
    info_file(&r.join("portable/cores"), INFO);
    assert_eq!(
        find(&portable, None, None, &[]),
        Ok(r.join("portable/cores"))
    );
    // The user's own setting comes first, `~/` against the given home.
    info_file(&r.join("home/.config/retroarch/info"), INFO);
    let seed = "libretro_info_path = \"~/.config/retroarch/info\"\n";
    assert_eq!(
        find(&deb, Some(seed), Some(&r.join("home")), &[]),
        Ok(r.join("home/.config/retroarch/info"))
    );
    // ... but a `~/` value with no known home is skipped, not guessed.
    assert_eq!(
        find(&deb, Some(seed), None, &[]),
        Ok(r.join("deb/usr/share/libretro/info"))
    );
    // A core folder matching no known layout falls back to the system list.
    let odd = r.join("odd/fuse_libretro.so");
    std::fs::create_dir_all(r.join("odd")).unwrap();
    info_file(&r.join("sys/info"), INFO);
    let sys = r.join("sys/info");
    assert_eq!(find(&odd, None, None, &[sys.as_path()]), Ok(sys.clone()));
}

#[test]
fn missing_or_unusable_core_info_is_refused_before_anything_is_made() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("s");
    std::fs::create_dir(&scratch).unwrap();
    let launch = test_launch(root.path(), &scratch, None);
    // No .info anywhere the finder looks (the system list is not used by
    // resolve_core_info_in with an empty list).
    std::fs::remove_file(root.path().join("cores/fuse_libretro.info")).unwrap();
    let err = resolve_core_info_in(&launch.core, None, None, &[]).unwrap_err();
    for part in [
        "fuse_libretro.info",
        "libretro-core-info",
        "Core Info directory",
        "Nothing was started",
        &root.path().join("cores").display().to_string(),
    ] {
        assert!(err.contains(part), "{part}: {err}");
    }
    // An .info without a systemid, or a folder in its place, is refused.
    info_file(
        &root.path().join("cores"),
        "corename = \"Fuse\"\nsystemid = \"\"\n",
    );
    let err = resolve_core_info_in(&launch.core, None, None, &[]).unwrap_err();
    assert!(err.contains("has no systemid"), "{err}");
    std::fs::remove_file(root.path().join("cores/fuse_libretro.info")).unwrap();
    std::fs::create_dir(root.path().join("cores/fuse_libretro.info")).unwrap();
    let err = resolve_core_info_in(&launch.core, None, None, &[]).unwrap_err();
    assert!(err.contains("not a regular file"), "{err}");
    std::fs::remove_dir(root.path().join("cores/fuse_libretro.info")).unwrap();
    // Through prepare: refused as CoreInfo, with scratch still empty (no
    // folder made, no game copied), so RetroArch was never started. The
    // core's name has no .info on any host, so the system list cannot help.
    let mut launch = launch;
    launch.core = root.path().join("cores/emuwiz_test_no_info_libretro.so");
    std::fs::write(&launch.core, b"core").unwrap();
    let refused = super::session::prepare(&launch);
    assert!(
        matches!(&refused, Err(super::session::FinderStartError::CoreInfo(m)) if m.contains("emuwiz_test_no_info_libretro.info")),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
}

mod controller_profiles {
    use super::super::profiles::{copy_filtered_profiles, filter_profile, profile_source};
    use super::super::session::{UNBOUND_HOTKEYS, generated_config};
    use std::path::{Path, PathBuf};

    const XBOX_ONE_S: &str = "input_driver = \"udev\"\n\
        input_device = \"Microsoft X-Box One S pad\"\n\
        input_device_display_name = \"Xbox One S Controller\"\n\
        input_vendor_id = \"1118\"\n\
        input_product_id = \"746\"\n\
        input_b_btn = \"0\"\ninput_b_btn_label = \"A\"\n\
        input_start_btn = \"7\"\ninput_up_btn = \"h0up\"\n\
        input_l_x_plus_axis = \"+0\"\ninput_l2_axis = \"+2\"\n\
        input_menu_toggle_btn = \"8\"\ninput_menu_toggle_btn_label = \"Guide\"\n";

    #[test]
    fn a_profile_keeps_its_device_and_game_buttons_and_loses_every_retroarch_action() {
        let mut text = XBOX_ONE_S.to_string();
        for name in UNBOUND_HOTKEYS.iter().chain(["game_focus_toggle"].iter()) {
            for suffix in [
                "",
                "_btn",
                "_axis",
                "_mbtn",
                "_btn_label",
                "_axis_label",
                "_label",
            ] {
                text.push_str(&format!("input_{name}{suffix} = \"3\"\n"));
            }
        }
        text.push_str(
            "input_turbo_btn = \"4\"\ninput_player1_a = \"x\"\ninput_analog_dpad_mode = \"1\"\n",
        );
        let (kept, dropped) = filter_profile(&text);
        for line in [
            "input_device = \"Microsoft X-Box One S pad\"",
            "input_vendor_id = \"1118\"",
            "input_b_btn = \"0\"",
            "input_b_btn_label = \"A\"",
            "input_start_btn = \"7\"",
            "input_up_btn = \"h0up\"",
            "input_l_x_plus_axis = \"+0\"",
            "input_l2_axis = \"+2\"",
        ] {
            assert!(kept.lines().any(|l| l == line), "{line} kept");
        }
        assert_eq!(kept.lines().count(), 11, "{kept}");
        for name in UNBOUND_HOTKEYS.iter().chain(["game_focus_toggle"].iter()) {
            assert!(!kept.contains(&format!("input_{name}")), "{name} dropped");
        }
        assert!(
            !kept.contains("turbo") && !kept.contains("player1") && !kept.contains("analog_dpad")
        );
        assert_eq!(dropped, (UNBOUND_HOTKEYS.len() + 1) * 7 + 2 + 3);
    }

    #[test]
    fn a_profile_value_that_is_not_plain_is_dropped() {
        let (kept, dropped) = filter_profile(
            "input_a_btn = 1 # comment\ninput_b_btn = \"2\" extra\ninput_x_btn = \"a\"b\"\n\
             input_y_btn = \"\"\ninput_select_btn = \"6\"\ninput_start_btn\n",
        );
        assert_eq!(kept, "input_select_btn = \"6\"\n");
        assert_eq!(dropped, 5);
    }

    #[test]
    fn quoted_hashes_comments_crlf_and_tight_spacing_are_handled() {
        let (kept, dropped) = filter_profile(
            "input_device = \"Retrode Mega Drive #1\"\r\n\
             input_vendor_id=\"1027\"\r\n\
             input_a_btn = \"1\" # A button\n\
             input_b_btn = \"2\" extra # no\n\
             #include \"/etc/evil.cfg\"\n\
             input_x_btn = 3#4\n\
             input_menu_toggle_btn=\"8\"\n",
        );
        assert_eq!(
            kept,
            "input_device = \"Retrode Mega Drive #1\"\ninput_vendor_id = \"1027\"\ninput_a_btn = \"1\"\n"
        );
        // b (text after the quote), x (bare '#'), menu_toggle; #include is a comment line.
        assert_eq!(dropped, 3);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn profiles_are_copied_filtered_and_the_originals_are_untouched() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("autoconfig");
        write(&src.join("udev/Microsoft_X-Box_One_S_pad.cfg"), XBOX_ONE_S);
        write(
            &src.join("Top.cfg"),
            "input_device = \"Pad\"\ninput_reset_btn = \"1\"\n",
        );
        write(&src.join("notes.txt"), "input_device = \"x\"\n");
        write(&src.join("a/b/c/d/Deep.cfg"), "input_device = \"Deep\"\n");
        std::os::unix::fs::symlink(src.join("Top.cfg"), src.join("udev/Link.cfg")).unwrap();
        write(
            &src.join("Big.cfg"),
            &"#".repeat(super::super::profiles::PROFILE_FILE_LIMIT as usize + 1),
        );
        let before: Vec<(PathBuf, Vec<u8>)> = walk(&src);
        let dest = root.path().join("scratch-autoconfig");
        std::fs::create_dir(&dest).unwrap();
        let copy = copy_filtered_profiles(&src, &dest).unwrap();
        assert_eq!(copy.files, 2);
        let pad = std::fs::read_to_string(dest.join("udev/Microsoft_X-Box_One_S_pad.cfg")).unwrap();
        assert!(pad.contains("input_device = \"Microsoft X-Box One S pad\""));
        assert!(!pad.contains("menu_toggle"));
        assert_eq!(
            std::fs::read_to_string(dest.join("Top.cfg")).unwrap(),
            "input_device = \"Pad\"\n"
        );
        assert!(!dest.join("udev/Link.cfg").exists());
        assert!(!dest.join("notes.txt").exists() && !dest.join("Big.cfg").exists());
        assert!(!dest.join("a/b/c/d/Deep.cfg").exists());
        // link, non-cfg, too large, too deep
        assert_eq!(copy.skipped, 4);
        assert_eq!(walk(&src), before, "the originals are only read");
    }

    fn walk(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let p = e.path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                out.extend(walk(&p));
            } else if m.is_file() {
                out.push((p.clone(), std::fs::read(&p).unwrap()));
            } else {
                out.push((
                    p.clone(),
                    std::fs::read_link(&p)
                        .unwrap()
                        .into_os_string()
                        .into_encoded_bytes(),
                ));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_missing_profile_folder_copies_nothing() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("d");
        std::fs::create_dir(&dest).unwrap();
        let copy = copy_filtered_profiles(&root.path().join("none"), &dest).unwrap();
        assert_eq!((copy.files, copy.skipped), (0, 0));
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn the_profile_folder_is_the_users_setting_or_retroarchs_default() {
        let home = Path::new("/home/u");
        let seed = "joypad_autoconfig_dir = \"~/.config/retroarch/autoconfig\"\n";
        assert_eq!(
            profile_source(Some(seed), Some(home)),
            Some(home.join(".config/retroarch/autoconfig"))
        );
        assert_eq!(
            profile_source(Some("joypad_autoconfig_dir = \"/srv/pads\"\n"), Some(home)),
            Some(PathBuf::from("/srv/pads"))
        );
        assert_eq!(
            profile_source(Some("joypad_autoconfig_dir = \"relative\"\n"), Some(home)),
            Some(home.join(".config/retroarch/autoconfig"))
        );
        assert_eq!(
            profile_source(None, Some(home)),
            Some(home.join(".config/retroarch/autoconfig"))
        );
        assert_eq!(profile_source(Some(seed), None), None);
        assert_eq!(profile_source(None, Some(Path::new("rel"))), None);
    }

    #[test]
    fn the_session_reads_only_its_filtered_profiles_and_has_no_controller_combos() {
        let generated = generated_config(Path::new("/s"), Path::new("/s/system")).unwrap();
        for line in [
            "joypad_autoconfig_dir = \"/s/autoconfig\"",
            "input_menu_toggle_gamepad_combo = \"0\"",
            "input_quit_gamepad_combo = \"0\"",
        ] {
            assert_eq!(
                generated.lines().filter(|l| *l == line).count(),
                1,
                "{line}"
            );
        }
    }
}

// ---------------- R0 lock-down and core identity (W1b) ----------------

mod r0 {
    use std::path::Path;

    use super::super::session::{CoreIdentity, UNBOUND_HOTKEYS, generated_config};
    use crate::cheat_finder::write::CoreCheck;

    /// Owner O4 / rev 3 R0: the menu, save slots and emulator actions are
    /// locked down in every session's generated config (write sessions
    /// included), with every bind form of each hotkey.
    #[test]
    fn every_r0_lock_down_key_is_in_the_session_config() {
        let generated = generated_config(Path::new("/s"), Path::new("/s/system")).unwrap();
        let has = |line: &str| generated.lines().filter(|l| *l == line).count() == 1;
        for hotkey in [
            "menu_toggle",
            "state_slot_increase",
            "state_slot_decrease",
            "save_state",
            "load_state",
            "reset",
            "cheat_toggle",
            "cheat_index_plus",
            "cheat_index_minus",
            "disk_eject_toggle",
            "disk_next",
            "disk_prev",
            "desktop_menu_toggle",
            "pause_toggle",
            "frame_advance",
            "rewind",
            "exit_emulator",
            "close_content",
            "play_replay",
            "record_replay",
            "halt_replay",
        ] {
            assert!(UNBOUND_HOTKEYS.contains(&hotkey), "{hotkey}");
            for suffix in ["", "_btn", "_axis", "_mbtn"] {
                let line = format!("input_{hotkey}{suffix} = \"nul\"");
                assert!(has(&line), "{line}");
            }
        }
        for line in [
            "savestate_auto_index = \"false\"",
            "savestate_auto_save = \"false\"",
            "savestate_auto_load = \"false\"",
            "input_menu_toggle_gamepad_combo = \"0\"",
            "input_quit_gamepad_combo = \"0\"",
            "input_overlay_enable = \"false\"",
            "ui_companion_enable = \"false\"",
            "ui_companion_start_on_boot = \"false\"",
            "kiosk_mode_enable = \"true\"",
            "menu_mouse_enable = \"false\"",
            "menu_pointer_enable = \"false\"",
            "quick_menu_show_undo_save_load_state = \"false\"",
            "quick_menu_show_savestate_submenu = \"false\"",
            "quick_menu_show_replay = \"false\"",
            "quick_menu_show_save_load_state = \"false\"",
            "quick_menu_show_cheats = \"false\"",
            "apply_cheats_after_load = \"false\"",
            "rewind_enable = \"false\"",
            "run_ahead_enabled = \"false\"",
        ] {
            assert!(has(line), "{line}");
        }
    }

    fn files() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let core = t.path().join("core.so");
        let options = t.path().join("options.cfg");
        std::fs::write(&core, b"core bytes").unwrap();
        std::fs::write(&options, b"a = \"1\"\n").unwrap();
        (t, core, options)
    }

    #[test]
    fn the_core_identity_holds_until_a_file_changes() {
        let (_t, core, options) = files();
        let id = CoreIdentity::record(&core, &options).unwrap();
        assert!(id.core_unchanged() && id.core_hash_unchanged() && id.options_unchanged());
        assert!(id.options_sha256().is_some());
        std::fs::write(&options, b"a = \"2\"\n").unwrap();
        assert!(!id.options_unchanged());
        assert!(id.core_unchanged());
    }

    #[test]
    fn a_replaced_or_rewritten_core_is_seen() {
        let (t, core, options) = files();
        let id = CoreIdentity::record(&core, &options).unwrap();
        // Replaced by rename (another inode), same bytes.
        let other = t.path().join("other.so");
        std::fs::write(&other, b"core bytes").unwrap();
        std::fs::rename(&other, &core).unwrap();
        assert!(!id.core_unchanged());
        // Rewritten in place (same inode, new change time).
        let id = CoreIdentity::record(&core, &options).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&core, b"core bytes").unwrap();
        assert!(!id.core_unchanged() && !id.core_hash_unchanged());
        // Removed.
        let id = CoreIdentity::record(&core, &options).unwrap();
        std::fs::remove_file(&core).unwrap();
        assert!(!id.core_unchanged());
    }

    #[test]
    fn options_that_were_absent_must_stay_absent_and_a_linked_core_is_refused() {
        let (t, core, _) = files();
        let none = t.path().join("none.cfg");
        let id = CoreIdentity::record(&core, &none).unwrap();
        assert_eq!(id.options_sha256(), None);
        assert!(id.options_unchanged());
        std::fs::write(&none, b"x").unwrap();
        assert!(!id.options_unchanged());
        let link = t.path().join("link.so");
        std::os::unix::fs::symlink(&core, &link).unwrap();
        assert!(CoreIdentity::record(&link, &none).is_err());
    }
}

// ---------------- write batch over the link (W1b) ----------------

mod batch_link {
    use std::io::{Read, Write};
    use std::time::Duration;

    use super::super::link::{BoundedPipe, Link};
    use super::super::protocol::{MemoryReply, Status};
    use crate::cheat_finder::write::{
        Batch, Canary, SessionIdentity, Value, WriteKind, WriteReply, WriteRequest,
    };
    use archivefs_memscan::BackendError;

    const SESSION: &str = "session-0123456789abcdef";

    fn batch() -> Batch {
        let request = WriteRequest {
            session: SESSION.into(),
            address: 0x5c78,
            value: Value::U8(3),
            kind: WriteKind::SetOnce,
        };
        let identity = SessionIdentity {
            session: SESSION.into(),
            system: "zx_spectrum".into(),
            basename: "meteor".into(),
            crc32: 0x5f82_7fbc,
        };
        let canary = Canary {
            address: 0,
            bytes: vec![0xf3, 0xaf, 0x11, 0xff],
        };
        Batch::for_test(request, "spectrum-48k-fuse", identity, canary).unwrap()
    }

    const PAUSED: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";
    const CANARY: &str = "READ_CORE_MEMORY 0 F3 AF 11 FF\n";

    /// A link whose stdout already holds `output`; returns RetroArch's stdin
    /// end so the test can read exactly what was sent.
    fn link(output: &str) -> (Link, std::io::PipeReader, std::io::PipeWriter) {
        let (stdin_r, stdin_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(output.as_bytes()).unwrap();
        let pipe = BoundedPipe::new(stdin_w, super::super::link::BATCH_TIMEOUT);
        (Link::new_bounded(pipe, out_r), stdin_r, out_w)
    }

    fn good(after_status: &str) -> String {
        format!(
            "{PAUSED}{after_status}{CANARY}READ_CORE_MEMORY 5c78 07\n\
             WRITE_CORE_MEMORY 5c78 1\nREAD_CORE_MEMORY 5c78 03\n{PAUSED}"
        )
    }

    fn sent(stdin: &mut std::io::PipeReader, len: usize) -> String {
        let mut buf = vec![0; len];
        stdin.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    /// Counts write calls, to pin "one pipe write".
    struct Counting(std::sync::Arc<std::sync::Mutex<Vec<usize>>>);
    impl Write for Counting {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().push(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_batch_is_sent_whole_and_its_six_replies_pass_verify() {
        let b = batch();
        let text = b.text().to_string();
        let (mut l, mut stdin, _out) = link(&good("core noise line\n"));
        let x = l.exchange_batch(b, Duration::from_secs(2));
        assert_eq!(sent(&mut stdin, text.len()), text);
        let r = x.replies.unwrap();
        assert_eq!(x.raw.len(), 6, "noise is not a reply: {:?}", x.raw);
        assert_eq!(
            r.write,
            WriteReply::Written {
                address: 0x5c78,
                count: 1
            }
        );
        assert!(matches!(r.status_before, Status::Content(_)));
        let ok = x.sent.verify(&r).unwrap();
        assert_eq!(ok.before, vec![7]);
        assert!(l.broken().is_none());
    }

    #[test]
    fn the_batch_is_one_write_call() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(good("").as_bytes()).unwrap();
        let mut l = Link::new(Counting(calls.clone()), out_r).assume_bounded_for_test();
        let b = batch();
        let len = b.text().len();
        assert!(l.exchange_batch(b, Duration::from_secs(2)).replies.is_ok());
        assert_eq!(*calls.lock().unwrap(), vec![len]);
    }

    #[test]
    fn a_missing_reply_times_out_and_breaks_the_link() {
        let b = batch();
        let len = b.text().len();
        let (mut l, mut stdin, _out) = link(&format!("{PAUSED}{CANARY}"));
        let x = l.exchange_batch(b, Duration::from_millis(200));
        assert!(matches!(x.replies, Err(BackendError::Timeout)));
        assert_eq!(x.raw.len(), 2);
        assert!(l.broken().is_some());
        sent(&mut stdin, len);
        // Nothing more is sent on a broken link.
        let again = l.exchange_batch(batch(), Duration::from_millis(50));
        assert!(again.replies.is_err() && again.raw.is_empty());
        drop(l);
        let mut rest = Vec::new();
        stdin.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "sent after the link broke: {rest:?}");
    }

    #[test]
    fn stdout_closing_mid_batch_breaks_the_link() {
        let (stdin_r, stdin_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(PAUSED.as_bytes()).unwrap();
        drop(out_w);
        let mut l = Link::new_bounded(BoundedPipe::new(stdin_w, Duration::from_secs(2)), out_r);
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        assert!(matches!(x.replies, Err(BackendError::NotRunning)));
        assert_eq!(x.raw.len(), 1);
        assert!(l.broken().is_some());
        drop(stdin_r);
    }

    #[test]
    fn a_failing_writer_breaks_the_link_and_nothing_is_read() {
        struct Failing;
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(good("").as_bytes()).unwrap();
        let mut l = Link::new(Failing, out_r).assume_bounded_for_test();
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        assert!(matches!(x.replies, Err(BackendError::Transport(_))));
        assert!(x.raw.is_empty());
        assert!(l.broken().is_some());
    }

    #[test]
    fn a_reply_out_of_order_or_malformed_breaks_the_link() {
        for output in [
            // A read reply where the write reply belongs.
            format!("{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\nREAD_CORE_MEMORY 5c78 03\n"),
            // A write reply with leading zeros is not RetroArch's format.
            format!("{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\nWRITE_CORE_MEMORY 05c78 1\n"),
            // A read reply where the first status belongs.
            format!("{CANARY}{PAUSED}"),
            // A status where the last read belongs.
            format!("{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\nWRITE_CORE_MEMORY 5c78 1\n{PAUSED}"),
        ] {
            let (mut l, _stdin, _out) = link(&output);
            let x = l.exchange_batch(batch(), Duration::from_secs(2));
            assert!(x.replies.is_err(), "{output}");
            assert!(l.broken().is_some());
            assert!(!x.raw.is_empty(), "the bad line is kept: {output}");
        }
    }

    #[test]
    fn a_batch_reply_for_another_address_or_length_breaks_the_link() {
        // Review S1: parsed but not this batch's, so the link is out of step.
        for (pre, write, back) in [
            (
                "READ_CORE_MEMORY 5c79 07",
                "WRITE_CORE_MEMORY 5c78 1",
                "READ_CORE_MEMORY 5c78 03",
            ),
            (
                "READ_CORE_MEMORY 5c78 07 00",
                "WRITE_CORE_MEMORY 5c78 1",
                "READ_CORE_MEMORY 5c78 03",
            ),
            (
                "READ_CORE_MEMORY 5c78 07",
                "WRITE_CORE_MEMORY 5c79 1",
                "READ_CORE_MEMORY 5c78 03",
            ),
            (
                "READ_CORE_MEMORY 5c78 07",
                "WRITE_CORE_MEMORY 5c78 1",
                "READ_CORE_MEMORY 5c77 03",
            ),
        ] {
            let (mut l, _stdin, _out) =
                link(&format!("{PAUSED}{CANARY}{pre}\n{write}\n{back}\n{PAUSED}"));
            let x = l.exchange_batch(batch(), Duration::from_secs(2));
            assert!(x.replies.is_err(), "{pre} / {write} / {back}");
            assert!(l.broken().is_some());
        }
        let (mut l, _stdin, _out) = link(&format!("{PAUSED}READ_CORE_MEMORY 1 F3 AF 11 FF\n"));
        assert!(
            l.exchange_batch(batch(), Duration::from_secs(2))
                .replies
                .is_err()
        );
        assert!(l.broken().is_some());
    }

    #[test]
    fn version_lines_inside_a_batch_are_kept_as_evidence_and_skipped() {
        let (mut l, _stdin, _out) = link(&good("1.21.0\n"));
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        assert!(x.replies.is_ok());
        assert_eq!(x.raw.len(), 7);
        assert_eq!(x.raw[1], "(version line) 1.21.0");
    }

    #[test]
    fn a_full_pipe_times_out_the_write_and_breaks_the_link() {
        // Review S2: nobody reads RetroArch's stdin; the bounded pipe gives
        // up after its wait instead of blocking the finder.
        let (stdin_r, stdin_w) = std::io::pipe().unwrap();
        let mut filler = BoundedPipe::new(stdin_w.try_clone().unwrap(), Duration::from_millis(1));
        let chunk = [b'x'; 4096];
        while filler.write(&chunk).is_ok() {}
        let (out_r, _out_w) = std::io::pipe().unwrap();
        let bounded = BoundedPipe::new(stdin_w, Duration::from_millis(150));
        let mut l = Link::new_bounded(bounded, out_r);
        let started = std::time::Instant::now();
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        assert!(matches!(x.replies, Err(BackendError::Transport(_))));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(l.broken().is_some());
        assert!(x.raw.is_empty());
        drop(stdin_r);
    }

    #[test]
    fn an_unbounded_link_refuses_a_batch_and_sends_nothing() {
        // FOLLOWUPS 83a: a plain writer is not known to be non-blocking.
        let (mut stdin_r, stdin_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(good("").as_bytes()).unwrap();
        let mut l = Link::new(stdin_w, out_r);
        assert!(!l.writes_bounded());
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        assert!(x.replies.is_err() && x.raw.is_empty());
        // A read session on it is unaffected: the link is not broken.
        assert!(l.broken().is_none());
        drop(l);
        let mut rest = Vec::new();
        stdin_r.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "sent: {rest:?}");
    }

    #[test]
    fn a_bounded_pipe_writes_whole_once_there_is_room() {
        let (mut stdin_r, stdin_w) = std::io::pipe().unwrap();
        let mut p = BoundedPipe::new(stdin_w, Duration::from_secs(2));
        p.write_all(b"GET_STATUS\n").unwrap();
        p.flush().unwrap();
        let mut buf = [0u8; 11];
        stdin_r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"GET_STATUS\n");
    }

    #[test]
    fn a_refused_write_is_a_reply_that_verify_rejects() {
        let (mut l, _stdin, _out) = link(&format!(
            "{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\n\
             WRITE_CORE_MEMORY 5c78 -1 descriptor data is readonly\n\
             READ_CORE_MEMORY 5c78 07\n{PAUSED}"
        ));
        let x = l.exchange_batch(batch(), Duration::from_secs(2));
        let r = x.replies.unwrap();
        assert!(matches!(r.write, WriteReply::Refused { .. }));
        assert!(matches!(r.read_back, MemoryReply::Bytes { .. }));
        assert!(x.sent.verify(&r).is_err());
    }

    #[test]
    fn a_stray_write_reply_in_a_read_session_is_never_taken_as_another_reply() {
        // Before W1b a WRITE_CORE_MEMORY line was noise; now it is a reply,
        // so one arriving where a read reply is expected is out of order.
        let (mut l, _stdin, _out) = link("WRITE_CORE_MEMORY 5c78 1\n");
        assert!(l.expect_memory(Duration::from_secs(1), 0x5c78).is_err());
        assert!(l.broken().is_some());
    }
}

// ---------------- W1c: one live write through the real session ----------------

/// W1c (owner 2026-11-27): the whole write path, end to end, on a real
/// Fuse 48K session in the sandbox: the measured canary binds, a set-once
/// 16-bit write and its restore go through `FinderSession::write_once`,
/// refusals send nothing, a failed batch closes the write lock and keeps
/// evidence, and the options file is unchanged until RetroArch stops.
/// Spec as for [`live_fuse_session`], plus `evidence_dir=` (absolute).
#[test]
#[ignore = "needs RetroArch and a sandbox; see EMUWIZ_FINDER_LIVE_SPEC"]
fn live_fuse_48k_write_once() {
    use crate::cheat_finder::kept_log::keep_evidence;
    use crate::cheat_finder::write::{
        CoreCheck, Order, SessionState, Value, WriteKind, WriteRequest,
    };
    use crate::cheat_finder::write_op::WriteOutcome;
    const PROFILE: &str = "spectrum-48k-fuse";
    const ID: &str = "session-0000000000w1c001";
    let req0 = |address: u32| WriteRequest {
        session: ID.into(),
        address,
        value: Value::U8(1),
        kind: WriteKind::SetOnce,
    };
    let spec =
        std::fs::read_to_string(std::env::var_os("EMUWIZ_FINDER_LIVE_SPEC").unwrap()).unwrap();
    let evidence_dir = PathBuf::from(
        spec.lines()
            .find_map(|l| l.strip_prefix("evidence_dir="))
            .expect("evidence_dir="),
    );
    let mut session = super::session::FinderSession::start(live_launch()).expect("start");
    eprintln!("LIVE pid {}", session.pid());
    let core = session.core_identity().expect("core recorded");
    assert!(core.core_unchanged() && core.core_hash_unchanged() && core.options_unchanged());
    eprintln!("LIVE core sha256 {:02x?}", &core.core_sha256()[..8]);
    session.backend().pause().unwrap();
    // Before binding, nothing can be written.
    let early = session.write_once(
        &req0(0x8000),
        SessionState::Active,
        Some(Order::Little),
        &[],
        true,
        Duration::from_secs(2),
    );
    assert!(
        matches!(&early, WriteOutcome::Refused(r) if r.0.contains("not been bound")),
        "{early:?}"
    );
    // `expect=refused`: a machine that is not a 48K Spectrum (e.g. 128K).
    if spec.lines().any(|l| l == "expect=refused") {
        let refused = session.write_binding(ID, PROFILE);
        eprintln!("LIVE binding (expected refused): {refused:?}");
        let why = refused.unwrap_err();
        assert!(
            why.contains("not the machine the profile was measured on")
                || why.contains("memory size is not the expected one"),
            "{why}"
        );
        assert!(!session.write_lock().is_open());
        session.backend().resume().unwrap();
        eprintln!("LIVE stop: {:?}", session.stop());
        return;
    }
    session.write_binding(ID, PROFILE).expect("binding");
    let identity = session.write_identity().unwrap().clone();
    eprintln!("LIVE binding {identity:?}");
    assert_ne!(identity.crc32, 0);
    assert!(session.write_binding(ID, PROFILE).is_err(), "binds once");
    let read2 =
        |s: &mut super::session::FinderSession, a: u64| s.backend().read(a, 2).unwrap().bytes;
    let req = |address: u32, value: Value, kind: WriteKind| WriteRequest {
        session: ID.into(),
        address,
        value,
        kind,
    };
    let u16le = |v: u16| Value::U16 {
        value: v,
        order: Order::Little,
    };
    let wait = Duration::from_secs(2);
    let write = |s: &mut super::session::FinderSession, r: &WriteRequest, paused: bool| {
        s.write_once(
            r,
            SessionState::Active,
            Some(Order::Little),
            &[],
            paused,
            wait,
        )
    };
    // A caller's freeze tick is refused (B3: the pre-check must not be
    // skipped by the request's own label), and nothing is written.
    let before_tick = read2(&mut session, 0x8000);
    let out = write(
        &mut session,
        &req(0x8000, u16le(0x4242), WriteKind::FreezeTick),
        true,
    );
    assert!(
        matches!(&out, WriteOutcome::Refused(r) if r.0.contains("own freeze tick")),
        "{out:?}"
    );
    assert!(session.write_lock().is_open());
    assert_eq!(read2(&mut session, 0x8000), before_tick);
    // 1. Set once, paused.
    let original = read2(&mut session, 0x8000);
    let out = write(
        &mut session,
        &req(0x8000, u16le(0x1234), WriteKind::SetOnce),
        true,
    );
    eprintln!("LIVE set-once: {out:?}");
    let WriteOutcome::Written(ok) = out else {
        panic!("set-once not written")
    };
    assert_eq!(ok.before, original);
    assert_eq!(read2(&mut session, 0x8000), vec![0x34, 0x12]);
    // 2. Restore the original value.
    let back = u16::from_le_bytes([original[0], original[1]]);
    let out = write(
        &mut session,
        &req(0x8000, u16le(back), WriteKind::Restore),
        true,
    );
    eprintln!("LIVE restore: {out:?}");
    assert!(matches!(out, WriteOutcome::Written(_)));
    assert_eq!(read2(&mut session, 0x8000), original);
    // 3. Refusals (nothing is sent: write_op unit tests check the link;
    //    here memory is checked): ROM, a page edge, not confirmed paused.
    let rom0 = read2(&mut session, 0x0000);
    for (r, paused, why) in [
        (req(0x0000, Value::U8(0), WriteKind::SetOnce), true, "ROM"),
        (req(0x7fff, u16le(1), WriteKind::SetOnce), true, "page edge"),
        (
            req(0x8000, u16le(1), WriteKind::SetOnce),
            false,
            "not paused",
        ),
    ] {
        let out = write(&mut session, &r, paused);
        eprintln!("LIVE refused ({why}): {out:?}");
        assert!(matches!(out, WriteOutcome::Refused(_)), "{why}");
    }
    assert!(session.write_lock().is_open());
    assert_eq!(read2(&mut session, 0x0000), rom0);
    assert_eq!(read2(&mut session, 0x8000), original);
    // 4. One frame step, then writing still works. (FRAMES is not checked:
    //    Jet Set Willy does not run the ROM's frame interrupt, measured.)
    let f0 = read2(&mut session, 0x5c78);
    session.backend().frame_advance().unwrap();
    let f1 = read2(&mut session, 0x5c78);
    eprintln!("LIVE FRAMES {f0:02x?} -> {f1:02x?} (not checked)");
    // 5. The bound CRC is corrupted (test hook), so this is "another
    //    game": the read-only identity check before the write fails, NOTHING
    //    is written (a real change, 0x5555, is asked for), the session's
    //    lock closes for good, the check's replies are kept, and nothing
    //    more is written. (A failure after the write, the batch's own
    //    checks, is covered by the write_op unit tests.)
    session.corrupt_bound_crc_for_test();
    let out = write(
        &mut session,
        &req(0x8000, u16le(0x5555), WriteKind::SetOnce),
        true,
    );
    let WriteOutcome::NotVerified { reason, replies } = out else {
        panic!("not refused by the check: {out:?}")
    };
    eprintln!("LIVE identity check failed: {reason}; replies {replies:?}");
    assert!(reason.contains("not the bound one"), "{reason}");
    assert!(!session.write_lock().is_open());
    assert_eq!(read2(&mut session, 0x8000), original, "nothing was written");
    let text = format!(
        "identity check failed before a write: {reason}\nreplies:\n  {}\n",
        replies.join("\n  ")
    );
    let kept = keep_evidence(&evidence_dir, ID, &text).expect("evidence kept");
    eprintln!("LIVE evidence kept: {}", kept.display());
    let out = write(
        &mut session,
        &req(0x8000, u16le(1), WriteKind::SetOnce),
        true,
    );
    eprintln!("LIVE after failure: {out:?}");
    assert!(
        matches!(&out, WriteOutcome::Refused(r) if r.0.contains("off for this session")),
        "{out:?}"
    );
    assert_eq!(read2(&mut session, 0x8000), original);
    // 6. The options file is unchanged until RetroArch stops.
    assert!(session.core_identity().unwrap().options_unchanged());
    session.backend().resume().unwrap();
    let stop = session.stop();
    eprintln!("LIVE stop: {stop:?}");
}

#[test]
fn the_load_reply_without_a_newline_carries_the_status_behind_it() {
    use super::protocol::parse_load_then_status;
    let paused = || match parse_status("GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc") {
        Parsed::Reply(s) => s,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        parse_load_then_status(
            "LOAD_STATE_SLOT 0GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc"
        ),
        Parsed::Reply((0, Some(paused())))
    );
    assert_eq!(
        parse_load_then_status("LOAD_STATE_SLOT 12"),
        Parsed::Reply((12, None))
    );
    for bad in [
        "LOAD_STATE_SLOT ",
        "LOAD_STATE_SLOT 00",
        "LOAD_STATE_SLOT 0junk",
        "LOAD_STATE_SLOT x",
    ] {
        assert!(
            matches!(parse_load_then_status(bad), Parsed::Malformed(_)),
            "{bad}"
        );
    }
    assert_eq!(
        parse_load_then_status("GET_STATUS PAUSED a,b,crc32=0"),
        Parsed::NotThisReply
    );
    assert_eq!(Request::SaveState.line(), "SAVE_STATE\n");
    assert_eq!(Request::LoadStateSlot(0).line(), "LOAD_STATE_SLOT 0\n");
}

/// Owner 2026-12-02: a session can start from the player's own progress.
/// The save is copied, named as RetroArch looks for it for the session's
/// copy of the game; a state becomes the auto-load state with auto-load on
/// for this session only. The originals are only read; links, other files
/// and two saves of one kind are refused before RetroArch could start.
#[test]
fn a_session_starts_from_a_copy_of_the_players_save_or_state() {
    use super::session::FinderProgress;
    let root = tempfile::tempdir().unwrap();
    let mine = root.path().join("mine");
    std::fs::create_dir(&mine).unwrap();
    std::fs::write(mine.join("frogger.srm"), b"battery save").unwrap();
    std::fs::write(mine.join("frogger.rtc"), b"clock").unwrap();
    std::fs::write(mine.join("frogger.state3"), b"state bytes").unwrap();
    let before: Vec<Vec<u8>> = ["frogger.srm", "frogger.rtc", "frogger.state3"]
        .iter()
        .map(|n| std::fs::read(mine.join(n)).unwrap())
        .collect();
    let auto_load = |config: &Path| {
        std::fs::read_to_string(config)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("savestate_auto_load ="))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };

    let scratch = root.path().join("a");
    std::fs::create_dir(&scratch).unwrap();
    let mut launch = test_launch(root.path(), &scratch, None);
    launch.progress = Some(FinderProgress::Save(vec![
        mine.join("frogger.srm"),
        mine.join("frogger.rtc"),
    ]));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    assert_eq!(
        std::fs::read(scratch.join("saves/frogger.srm")).unwrap(),
        b"battery save"
    );
    assert_eq!(
        std::fs::read(scratch.join("saves/frogger.rtc")).unwrap(),
        b"clock"
    );
    assert_eq!(auto_load(&config), ["savestate_auto_load = \"false\""]);

    let scratch = root.path().join("b");
    std::fs::create_dir(&scratch).unwrap();
    let mut launch = test_launch(root.path(), &scratch, None);
    launch.progress = Some(FinderProgress::State(mine.join("frogger.state3")));
    let (config, _, _) = super::session::prepare(&launch).unwrap();
    assert_eq!(
        std::fs::read(scratch.join("states/frogger.state.auto")).unwrap(),
        b"state bytes"
    );
    assert_eq!(auto_load(&config), ["savestate_auto_load = \"true\""]);
    assert_eq!(std::fs::read_dir(scratch.join("saves")).unwrap().count(), 0);

    // Refusals: a link, a file that is not a save, two saves of one kind.
    std::os::unix::fs::symlink(mine.join("frogger.srm"), mine.join("linked.srm")).unwrap();
    for (i, progress) in [
        FinderProgress::Save(vec![mine.join("linked.srm")]),
        FinderProgress::Save(vec![mine.join("frogger.state3")]),
        FinderProgress::Save(vec![mine.join("frogger.srm"), mine.join("frogger.srm")]),
        FinderProgress::Save(vec![]),
        FinderProgress::State(mine.join("missing.state")),
    ]
    .into_iter()
    .enumerate()
    {
        let scratch = root.path().join(format!("r{i}"));
        std::fs::create_dir(&scratch).unwrap();
        let mut launch = test_launch(root.path(), &scratch, None);
        launch.progress = Some(progress.clone());
        assert!(
            matches!(
                super::session::prepare(&launch),
                Err(super::session::FinderStartError::Scratch(_))
            ),
            "{progress:?}"
        );
    }
    // The player's files are exactly as they were.
    let after: Vec<Vec<u8>> = ["frogger.srm", "frogger.rtc", "frogger.state3"]
        .iter()
        .map(|n| std::fs::read(mine.join(n)).unwrap())
        .collect();
    assert_eq!(before, after);
}

/// Spectrum 128K, live 2026-12-13: the first state was never written, because
/// the session had stepped a frame. The mock's FRAMES counter moves on every
/// frame, so a state of another moment than the windows would be refused.
#[test]
fn every_ram_bank_is_read_from_one_moment_after_frames_were_stepped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.state");
    let mock = MockRetroArch::spectrum().with_state_file(path.clone());
    // With the machine's own frame counter, as every real session has: it is
    // checked at each step and must never ask for another state.
    let (mut b, _h) = connect(mock, Some(FrameWitness::SPECTRUM_FRAMES)).unwrap();
    b.frame_advance().unwrap();
    let regions = b.enable_banks(path.clone(), 0).unwrap();
    assert_eq!(regions.len(), 5);
    let frames = |b: &mut RetroArchStdinBackend| b.read(0x5C78, 1).unwrap().bytes[0];
    for round in 0..3 {
        let count = b.frame_count().unwrap().unwrap();
        let state = std::fs::read(&path).unwrap();
        let seen = frames(&mut b);
        for bank in [1u8, 3, 4, 6, 7] {
            let at = crate::cheat_finder::banked::hidden_address(bank, 0x3FFF);
            assert_eq!(b.read(at, 4).unwrap().bytes, [bank], "round {round}");
        }
        assert_eq!(frames(&mut b), seen);
        assert_eq!(b.frame_count().unwrap().unwrap(), count, "one moment");
        assert_eq!(std::fs::read(&path).unwrap(), state, "one state");
        // Anything that uses the link (a change) asks for a new state.
        b.link_mut();
        let next = b.frame_count().unwrap().unwrap();
        assert_eq!(next.value, count.value + 2, "both frames are counted");
        assert_eq!(frames(&mut b), seen.wrapping_add(2));
        b.resume().unwrap();
        b.pause().unwrap();
    }
}

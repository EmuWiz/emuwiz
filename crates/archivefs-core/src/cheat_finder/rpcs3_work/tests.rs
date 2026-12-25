use std::time::Duration;

use archivefs_memscan::MemoryBackend;

use super::super::gdb_remote::GdbRemote;
use super::super::retroarch_stdin::session::Held;
use super::super::rpcs3_backend::Rpcs3Backend;
use super::super::rpcs3_backend::fake::{Fake, game};
use super::super::work_session::WorkSession;
use super::super::write::{Order, SessionState, Value, WriteKind, WriteRequest};
use super::super::write_op::WriteOutcome;
use super::{PROFILE_ID, Rpcs3Work};

const WAIT: Duration = Duration::from_secs(1);
/// Inside the PS3 write allowlist (the heap); the pretend game holds 100 here.
const GOLD: u32 = 0x3000_0010;

fn work() -> Rpcs3Work<Fake> {
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(game()).unwrap(), "TEST00001");
    backend.probe().unwrap();
    Rpcs3Work::new(backend, "TEST00001", "build-1")
}

fn bound() -> Rpcs3Work<Fake> {
    let mut w = work();
    w.write_binding("s1", PROFILE_ID).unwrap();
    w
}

fn set(address: u32, value: Value) -> WriteRequest {
    WriteRequest {
        session: "s1".into(),
        address,
        value,
        kind: WriteKind::SetOnce,
    }
}

fn once(w: &mut Rpcs3Work<Fake>, request: &WriteRequest) -> WriteOutcome {
    w.write_once(
        request,
        SessionState::Active,
        Some(Order::Big),
        &[],
        true,
        WAIT,
    )
}

fn u32be(value: u32) -> Value {
    Value::U32 {
        value,
        order: Order::Big,
    }
}

#[test]
fn a_change_is_written_read_back_and_the_game_is_left_as_it_was() {
    let mut w = bound();
    w.resume().unwrap();
    match once(&mut w, &set(GOLD, u32be(150))) {
        WriteOutcome::Written(ok) => {
            assert_eq!(ok.before, 100u32.to_be_bytes());
            assert!(!ok.paused, "it was running and runs again");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        w.read(u64::from(GOLD), 4).unwrap().bytes,
        150u32.to_be_bytes()
    );
}

#[test]
fn nothing_is_written_before_binding() {
    let mut w = work();
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(1))),
        WriteOutcome::Refused(_)
    ));
    assert_eq!(
        w.read(u64::from(GOLD), 4).unwrap().bytes,
        100u32.to_be_bytes()
    );
}

#[test]
fn binding_a_running_game_stops_it_for_the_look_and_lets_it_run_again() {
    // Found by the live run: the check used to read while the game ran.
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(game()).unwrap(), "TEST00001");
    backend.probe().unwrap();
    backend.resume().unwrap();
    let mut w = Rpcs3Work::new(backend, "TEST00001", "build-1");
    w.write_binding("s1", PROFILE_ID).unwrap();
    assert!(!w.is_paused().unwrap(), "it runs again");
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(1))),
        WriteOutcome::Written(_)
    ));
}

#[test]
fn binding_a_running_game_with_the_wrong_program_leaves_it_running_and_says_which() {
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(game()).unwrap(), "TEST00001");
    backend.probe().unwrap();
    backend.resume().unwrap();
    backend.pretend_other_program();
    let mut w = Rpcs3Work::new(backend, "TEST00001", "build-1");
    let why = w.write_binding("s1", PROFILE_ID).unwrap_err();
    assert!(
        why.contains("not running the game this session started"),
        "{why}"
    );
    assert!(!w.is_paused().unwrap(), "the game runs on");
}

#[test]
fn a_lost_reply_during_the_binding_look_ends_with_the_game_told_to_run_and_a_true_message() {
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(game()).unwrap(), "TEST00001");
    backend.probe().unwrap();
    backend.resume().unwrap();
    let mut w = Rpcs3Work::new(backend, "TEST00001", "build-1");
    w.backend_mut().stream_mut().lose_reply_to = Some("m10000");
    let why = w.write_binding("s1", PROFILE_ID).unwrap_err();
    assert!(why.contains("press Resume"), "{why}");
    assert!(!w.is_paused().unwrap(), "the game was told to run");
}

#[test]
fn only_the_games_memory_big_endian_and_at_most_32_bits_is_changed() {
    let mut w = bound();
    // A stack, memory above the heap, and a gap: outside the allowlist.
    for address in [0xD000_0000u32, 0x4000_0000, 0x2000_0000] {
        assert!(
            matches!(
                once(&mut w, &set(address, Value::U8(1))),
                WriteOutcome::Refused(_)
            ),
            "{address:#x}"
        );
    }
    let little = Value::U32 {
        value: 1,
        order: Order::Little,
    };
    assert!(matches!(
        once(&mut w, &set(GOLD, little)),
        WriteOutcome::Refused(_)
    ));
    assert_eq!(
        w.read(u64::from(GOLD), 4).unwrap().bytes,
        100u32.to_be_bytes()
    );
}

#[test]
fn program_code_is_inside_the_list_but_rpcs3_refuses_and_writing_stays_open() {
    let mut w = bound();
    assert!(matches!(
        once(&mut w, &set(0x1_0100, Value::U8(1))),
        WriteOutcome::Refused(_)
    ));
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(1))),
        WriteOutcome::Written(_)
    ));
}

#[test]
fn another_game_in_the_machine_writes_nothing_and_closes_writing() {
    let mut w = bound();
    let mut other = game();
    other.memory[0].1[8] = 0x55;
    w.backend().replace_connection(other);
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(1))),
        WriteOutcome::NotVerified { .. }
    ));
    // Closed for good: even the right game would now be refused.
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(2))),
        WriteOutcome::Refused(_)
    ));
}

#[test]
fn a_connection_lost_after_a_write_is_a_serious_failure_that_keeps_the_old_value() {
    let mut fake = game();
    fake.close_after_write = true;
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(fake).unwrap(), "TEST00001");
    backend.probe().unwrap();
    let mut w = Rpcs3Work::new(backend, "TEST00001", "build-1");
    w.write_binding("s1", PROFILE_ID).unwrap();
    match once(&mut w, &set(GOLD, u32be(150))) {
        WriteOutcome::Failed { evidence, .. } => {
            assert!(
                evidence.replies.contains(&format!("{:02x}", 100u8)),
                "{}",
                evidence.replies
            );
        }
        other => panic!("{other:?}"),
    }
    // Closed for the rest of the session.
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(2))),
        WriteOutcome::Refused(_)
    ));
}

#[test]
fn a_value_is_held_only_after_one_change_arrived_and_the_tick_writes_it() {
    let mut w = bound();
    assert!(w.needs_first_write());
    assert!(w.hold(GOLD, u32be(999)).is_err());
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(150))),
        WriteOutcome::Written(_)
    ));
    assert!(!w.needs_first_write());
    w.hold(GOLD, u32be(999)).unwrap();
    // Overlapping another held place is refused.
    assert!(w.hold(GOLD + 2, Value::U8(1)).is_err());
    let out = w.freeze_tick(WAIT, Some(Order::Big));
    assert_eq!(out.len(), 1);
    assert!(matches!(out[0].1, WriteOutcome::Written(_)));
    assert_eq!(
        w.read(u64::from(GOLD), 4).unwrap().bytes,
        999u32.to_be_bytes()
    );
    assert_eq!(w.release_all(), 1);
    assert!(w.held().is_empty());
    let _ = Held {
        address: 0,
        value: Value::U8(0),
    };
}

#[test]
fn a_freeze_tick_cannot_be_sent_through_the_ordinary_write() {
    let mut w = bound();
    let mut request = set(GOLD, u32be(1));
    request.kind = WriteKind::FreezeTick;
    assert!(matches!(once(&mut w, &request), WriteOutcome::Refused(_)));
}

#[test]
fn save_points_are_refused_in_plain_words() {
    let mut w = bound();
    let why = format!("{:?}", w.save_state(WAIT).unwrap_err());
    assert!(why.contains("not available"), "{why}");
}

// ---- Live journey against a real RPCS3 (ignored; run by the sandbox script) ----
// `EMUWIZ_RPCS3_GDB=<socket> EMUWIZ_RPCS3_BOOT_SECS=<n> EMUWIZ_RPCS3_TITLE=<id>`
// Prints every step so the run's log is the evidence.

fn live_work() -> Rpcs3Work<std::os::unix::net::UnixStream> {
    use std::os::unix::net::UnixStream;
    let path = std::env::var("EMUWIZ_RPCS3_GDB").unwrap();
    let boot: u64 = std::env::var("EMUWIZ_RPCS3_BOOT_SECS")
        .unwrap()
        .parse()
        .unwrap();
    let title = std::env::var("EMUWIZ_RPCS3_TITLE").unwrap();
    std::thread::sleep(Duration::from_secs(boot));
    let stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(stream).unwrap(), &title);
    // The game is running after the connection's first resume.
    backend.resume().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    let at = std::time::Instant::now();
    backend.probe().unwrap();
    println!("probe+map: {:?}", at.elapsed());
    backend.remember_program().unwrap();
    let mut w = Rpcs3Work::new(backend, &title, "live");
    w.write_binding("s1", PROFILE_ID).unwrap();
    w
}

fn live_set<S: std::io::Read + std::io::Write>(
    w: &mut Rpcs3Work<S>,
    address: u32,
    value: Value,
) -> WriteOutcome {
    let at = std::time::Instant::now();
    let out = w.write_once(
        &set(address, value),
        SessionState::Active,
        Some(Order::Big),
        &[],
        true,
        Duration::from_secs(5),
    );
    println!(
        "write {address:#x} -> {:?} in {:?}",
        short(&out),
        at.elapsed()
    );
    out
}

fn short(out: &WriteOutcome) -> String {
    match out {
        WriteOutcome::Written(ok) => {
            format!("written (before {:02x?}, paused {})", ok.before, ok.paused)
        }
        WriteOutcome::Refused(why) => format!("refused: {why:?}"),
        WriteOutcome::NotVerified { reason, .. } => format!("not verified: {reason}"),
        WriteOutcome::Failed { failure, .. } => format!("FAILED: {}", failure.reason),
    }
}

/// A heap word that is the same across two stops a second apart and takes a
/// write (found by trying; the old value is put back at once).
fn live_candidate<S: std::io::Read + std::io::Write>(w: &mut Rpcs3Work<S>) -> u32 {
    let start = 0x3000_0000u64;
    let len = 256 * 1024;
    let a = w.read(start, len).unwrap().bytes;
    std::thread::sleep(Duration::from_secs(1));
    let b = w.read(start, len).unwrap().bytes;
    for i in (0..len).step_by(4) {
        let (x, y) = (&a[i..i + 4], &b[i..i + 4]);
        if x == y && x != [0, 0, 0, 0] && x.iter().any(|v| *v != 0xff) {
            let address = start as u32 + i as u32;
            let old = u32::from_be_bytes(x.try_into().unwrap());
            if let WriteOutcome::Written(_) = live_set(w, address, u32be(old ^ 0x0101_0101)) {
                live_set(w, address, u32be(old));
                return address;
            }
        }
    }
    panic!("no stable writable heap word found");
}

#[test]
#[ignore = "needs a sandboxed RPCS3 with a game booting"]
fn live_rpcs3_change_see_undo_and_refusals() {
    let mut w = live_work();
    let address = live_candidate(&mut w);
    let old = w.read(u64::from(address), 4).unwrap().bytes;
    println!("candidate {address:#x} holds {old:02x?}");
    // 32, 16 and 8 bits: change, read back, undo.
    for (value, width) in [
        (u32be(0x1234_5678), 4),
        (
            Value::U16 {
                value: 0x4321,
                order: Order::Big,
            },
            2,
        ),
        (Value::U8(0x7e), 1),
    ] {
        assert!(matches!(
            live_set(&mut w, address, value),
            WriteOutcome::Written(_)
        ));
        let now = w.read(u64::from(address), width).unwrap().bytes;
        println!("read back {now:02x?}");
        println!("HOLD-FOR-SCREENSHOT {width}-bit change in place");
        std::thread::sleep(Duration::from_secs(3));
        let back = u32::from_be_bytes(old[..4].try_into().unwrap());
        let undo = match width {
            4 => u32be(back),
            2 => Value::U16 {
                value: u16::from_be_bytes(old[..2].try_into().unwrap()),
                order: Order::Big,
            },
            _ => Value::U8(old[0]),
        };
        assert!(matches!(
            live_set(&mut w, address, undo),
            WriteOutcome::Written(_)
        ));
        assert_eq!(w.read(u64::from(address), 4).unwrap().bytes, old, "undone");
    }
    // Refusals change nothing and writing stays open.
    let code_before = w.read(0x1_0100, 4).unwrap().bytes;
    for refused in [0x1_0100u32, 0xD000_0000, 0x2000_0000] {
        let out = live_set(&mut w, refused, u32be(1));
        assert!(matches!(out, WriteOutcome::Refused(_)), "{}", short(&out));
    }
    assert_eq!(w.read(0x1_0100, 4).unwrap().bytes, code_before);
    assert!(matches!(
        live_set(&mut w, address, u32be(5)),
        WriteOutcome::Written(_)
    ));
    live_set(
        &mut w,
        address,
        u32be(u32::from_be_bytes(old[..4].try_into().unwrap())),
    );
    assert!(!w.is_paused().unwrap(), "the game runs");
}

/// Writes every 300 ms until something fails; the runner closes or freezes
/// RPCS3 meanwhile. Prints how long the failure took.
#[test]
#[ignore = "needs a sandboxed RPCS3; the runner closes or freezes it"]
fn live_rpcs3_closed_in_the_middle_gives_a_clear_failure_in_bounded_time() {
    let mut w = live_work();
    let address = live_candidate(&mut w);
    let old = u32::from_be_bytes(
        w.read(u64::from(address), 4).unwrap().bytes[..4]
            .try_into()
            .unwrap(),
    );
    println!("READY-FOR-CLOSE");
    let began = std::time::Instant::now();
    loop {
        let out = live_set(&mut w, address, u32be(old));
        if !matches!(out, WriteOutcome::Written(_)) {
            println!("ENDED after {:?}: {}", began.elapsed(), short(&out));
            assert!(began.elapsed() < Duration::from_secs(120));
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(300),
            "RPCS3 was never closed"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// How long the look stops the game, and every way out leaves it running,
/// except a game the player had stopped themself, which stays stopped.
#[test]
#[ignore = "needs a sandboxed RPCS3 with a game booting"]
fn live_rpcs3_the_look_is_short_and_every_way_out_runs_the_game() {
    use std::os::unix::net::UnixStream;
    let path = std::env::var("EMUWIZ_RPCS3_GDB").unwrap();
    let boot: u64 = std::env::var("EMUWIZ_RPCS3_BOOT_SECS")
        .unwrap()
        .parse()
        .unwrap();
    std::thread::sleep(Duration::from_secs(boot));
    let stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut b = Rpcs3Backend::new(GdbRemote::connect(stream).unwrap(), "LIVE");
    b.resume().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    b.probe().unwrap();
    b.remember_program().unwrap();
    // 1. How long the stop lasts, 30 looks.
    let mut ms = Vec::new();
    for _ in 0..30 {
        let at = std::time::Instant::now();
        b.confirm_program().unwrap();
        ms.push(at.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(200));
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "LOOK-MS min {:.1} median {:.1} max {:.1}",
        ms[0], ms[15], ms[29]
    );
    assert!(!b.is_paused().unwrap(), "runs after the look");
    // 2. The wrong program: refused, and the game runs on.
    b.pretend_other_program();
    assert!(b.confirm_program().is_err());
    assert!(!b.is_paused().unwrap(), "runs after a wrong program");
    println!("WRONG-PROGRAM: refused, game runs");
    // 3. A game stopped through the debugger stays stopped after a look.
    b.pause().unwrap();
    b.confirm_program().unwrap_err();
    assert!(
        b.is_paused().unwrap(),
        "it was stopped before and stays stopped"
    );
    println!("PAUSED-STAYS-PAUSED: yes (debugger stop)");
    b.resume().unwrap();
}

/// EmuWiz dying in the middle of a look: the process stops the game and
/// exits without letting go. A second test then says what is left.
#[test]
#[ignore = "needs a sandboxed RPCS3 with a game booting"]
fn live_rpcs3_emuwiz_dies_in_the_middle_of_the_look() {
    use std::os::unix::net::UnixStream;
    let path = std::env::var("EMUWIZ_RPCS3_GDB").unwrap();
    let boot: u64 = std::env::var("EMUWIZ_RPCS3_BOOT_SECS")
        .unwrap()
        .parse()
        .unwrap();
    std::thread::sleep(Duration::from_secs(boot));
    let stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut b = Rpcs3Backend::new(GdbRemote::connect(stream).unwrap(), "LIVE");
    b.resume().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    b.probe().unwrap();
    b.pause().unwrap();
    println!("STOPPED-THEN-DYING");
    std::process::abort();
}

/// After the death above: can EmuWiz connect again, and is the game stopped?
#[test]
#[ignore = "needs a sandboxed RPCS3 after the death test"]
fn live_rpcs3_after_the_death_what_is_left() {
    use std::os::unix::net::UnixStream;
    let path = std::env::var("EMUWIZ_RPCS3_GDB").unwrap();
    let stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(e) => {
            println!("AFTER-DEATH: cannot connect at all: {e}");
            return;
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    match GdbRemote::connect(stream) {
        Err(e) => println!("AFTER-DEATH: connected but no answer: {e}"),
        Ok(g) => {
            let mut b = Rpcs3Backend::new(g, "LIVE");
            match b.probe() {
                Err(e) => println!("AFTER-DEATH: connected, probe failed: {e}"),
                Ok(_) => {
                    let a = b.read(0x3000_0000, 4096).unwrap().bytes;
                    b.resume().unwrap();
                    std::thread::sleep(Duration::from_secs(3));
                    b.pause().unwrap();
                    let c = b.read(0x3000_0000, 4096).unwrap().bytes;
                    println!(
                        "AFTER-DEATH: reconnected; game {} after a resume",
                        if a != c {
                            "ADVANCED (was runnable)"
                        } else {
                            "did not change"
                        }
                    );
                    b.resume().unwrap();
                }
            }
        }
    }
}

#[test]
fn a_game_paused_in_the_emulators_own_window_is_not_changed_or_started() {
    let mut fake = game();
    fake.still = true;
    let mut backend = Rpcs3Backend::new(GdbRemote::connect(fake).unwrap(), "TEST00001");
    backend.probe().unwrap();
    let mut w = Rpcs3Work::new(backend, "TEST00001", "build-1");
    w.write_binding("s1", PROFILE_ID).unwrap();
    w.resume().unwrap();
    match once(&mut w, &set(GOLD, u32be(7))) {
        WriteOutcome::Refused(why) => assert_eq!(why.0, super::NOT_MOVING),
        other => panic!("{}", short(&other)),
    }
    // Nothing was changed, and writing is still open for when it runs.
    assert_eq!(
        w.read(u64::from(GOLD), 4).unwrap().bytes,
        100u32.to_be_bytes()
    );
}

#[test]
fn a_running_game_is_changed_as_before_the_check_was_added() {
    let mut w = bound();
    w.resume().unwrap();
    assert!(matches!(
        once(&mut w, &set(GOLD, u32be(7))),
        WriteOutcome::Written(_)
    ));
}

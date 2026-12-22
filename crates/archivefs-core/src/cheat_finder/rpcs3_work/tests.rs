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

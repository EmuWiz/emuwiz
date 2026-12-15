use std::io::{Read, Write};
use std::time::Duration;

use super::*;
use crate::cheat_finder::retroarch_stdin::link::BoundedPipe;
use crate::cheat_finder::write::{TEST_PROFILE, Value, WriteKind};

const SESSION: &str = "session-0123456789abcdef";
const PAUSED: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";
const CANARY: &str = "READ_CORE_MEMORY 0 F3 AF 11 FF\n";
/// The read-only identity check's replies (before every one-off write).
const PRE: &str = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n\
                   READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n";

struct SameCore;
impl CoreCheck for SameCore {
    fn core_unchanged(&self) -> bool {
        true
    }
    fn core_hash_unchanged(&self) -> bool {
        true
    }
    fn options_unchanged(&self) -> bool {
        true
    }
}

fn inputs<'a>(profile_id: &'a str, core: &'a SameCore) -> GateInputs<'a> {
    GateInputs {
        session: SESSION,
        state: SessionState::Active,
        profile_id,
        core: Some(core),
        byte_order: Some(Order::Little),
        active: &[],
        pause_confirmed: true,
        wram1: false,
    }
}

fn request() -> WriteRequest {
    WriteRequest {
        session: SESSION.into(),
        address: 0x5c78,
        value: Value::U8(3),
        kind: WriteKind::SetOnce,
    }
}

fn identity() -> SessionIdentity {
    SessionIdentity {
        session: SESSION.into(),
        system: "zx_spectrum".into(),
        basename: "meteor".into(),
        crc32: 0x5f82_7fbc,
    }
}

fn fact(may_differ: bool) -> MachineFact {
    MachineFact {
        address: 0x5cb4,
        bytes: vec![0xff, 0xff],
        may_differ,
        what: "memory size",
    }
}

fn canary() -> Canary {
    Canary {
        address: 0,
        bytes: vec![0xf3, 0xaf, 0x11, 0xff],
    }
}

/// A bounded link whose stdout holds `output`, and RetroArch's stdin end.
fn link(output: &str) -> (Link, std::io::PipeReader, std::io::PipeWriter) {
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, mut out_w) = std::io::pipe().unwrap();
    out_w.write_all(output.as_bytes()).unwrap();
    let l = Link::new_bounded(BoundedPipe::new(stdin_w, BATCH_TIMEOUT), out_r);
    (l, stdin_r, out_w)
}

fn replies(back: &str) -> String {
    format!(
        "{PRE}{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\nWRITE_CORE_MEMORY 5c78 1\n\
         READ_CORE_MEMORY 5c78 {back}\n{PAUSED}"
    )
}

fn nothing_sent(l: Link, mut stdin: std::io::PipeReader) {
    drop(l);
    let mut rest = Vec::new();
    stdin.read_to_end(&mut rest).unwrap();
    assert!(
        rest.is_empty(),
        "sent: {:?}",
        String::from_utf8_lossy(&rest)
    );
}

fn run(l: &mut Link, lock: &mut WriteLock, profile: &str) -> WriteOutcome {
    let core = SameCore;
    write_once(
        l,
        lock,
        &inputs(profile, &core),
        &request(),
        identity(),
        canary(),
        &fact(false),
        Duration::from_secs(2),
    )
}

#[test]
fn a_good_write_is_sent_once_and_verified() {
    let (mut l, mut stdin, _out) = link(&replies("03"));
    let mut lock = WriteLock::Open;
    let WriteOutcome::Written(ok) = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not written");
    };
    assert_eq!(ok.before, vec![7]);
    assert!(lock.is_open());
    // First the read-only check, then the batch.
    let mut sent = vec![0; 67];
    stdin.read_exact(&mut sent).unwrap();
    assert!(
        sent.starts_with(
            b"GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5cb4 2\nGET_STATUS\n"
        ),
        "{}",
        String::from_utf8_lossy(&sent)
    );
}

#[test]
fn every_other_profile_and_a_wrong_canary_are_refused_and_nothing_is_sent() {
    // The Spectrums: the test canary is not a measured one.
    for profile in [
        "spectrum-48k-fuse",
        "spectrum-128k-fuse",
        "game-boy-gambatte",
        "nes-fceumm",
    ] {
        let (mut l, stdin, _out) = link(&replies("03"));
        let mut lock = WriteLock::Open;
        assert!(
            matches!(run(&mut l, &mut lock, profile), WriteOutcome::Refused(_)),
            "{profile}"
        );
        assert!(lock.is_open());
        nothing_sent(l, stdin);
    }
}

#[test]
fn an_unbounded_link_or_a_gate_refusal_sends_nothing() {
    // 83a: not bounded.
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, mut out_w) = std::io::pipe().unwrap();
    out_w.write_all(replies("03").as_bytes()).unwrap();
    let mut l = Link::new(stdin_w, out_r);
    let mut lock = WriteLock::Open;
    let WriteOutcome::Refused(r) = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not refused");
    };
    assert!(r.0.contains("bounded"), "{r:?}");
    assert!(lock.is_open());
    nothing_sent(l, stdin_r);
    // The gate: another session's request.
    let (mut l, stdin, _out) = link(&replies("03"));
    let core = SameCore;
    let mut other = request();
    other.session = "session-ffffffffffffffff".into();
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(TEST_PROFILE, &core),
        &other,
        identity(),
        canary(),
        &fact(false),
        Duration::from_secs(2),
    );
    assert!(matches!(out, WriteOutcome::Refused(_)));
    nothing_sent(l, stdin);
}

#[test]
fn a_wrong_read_back_closes_the_lock_and_keeps_the_evidence() {
    let (mut l, _stdin, _out) = link(&replies("00"));
    let mut lock = WriteLock::Open;
    let WriteOutcome::Failed { failure, evidence } = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not failed");
    };
    assert!(failure.reason.contains("read-back"), "{failure:?}");
    assert!(!lock.is_open());
    assert!(evidence.replies.contains("READ_CORE_MEMORY 5c78 00"));
    assert_eq!(evidence.profile_id, TEST_PROFILE);
    // Nothing more is written in this session.
    let (mut l2, stdin2, _out2) = link(&replies("03"));
    assert!(matches!(
        run(&mut l2, &mut lock, TEST_PROFILE),
        WriteOutcome::Refused(_)
    ));
    nothing_sent(l2, stdin2);
}

#[test]
fn a_batch_cut_short_closes_the_lock_and_breaks_the_link() {
    // Only the first three replies arrive (a partial batch).
    let (mut l, _stdin, _out) = link(&format!("{PRE}{PAUSED}{CANARY}READ_CORE_MEMORY 5c78 07\n"));
    let mut lock = WriteLock::Open;
    let core = SameCore;
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(TEST_PROFILE, &core),
        &request(),
        identity(),
        canary(),
        &fact(false),
        Duration::from_millis(200),
    );
    let WriteOutcome::Failed { failure, evidence } = out else {
        panic!("not failed");
    };
    assert!(failure.reason.contains("did not complete"), "{failure:?}");
    assert!(!lock.is_open());
    assert!(l.broken().is_some());
    assert_eq!(evidence.replies.lines().count(), 3);
    // A broken link refuses before the gate is even asked.
    let mut open = WriteLock::Open;
    assert!(matches!(
        run(&mut l, &mut open, TEST_PROFILE),
        WriteOutcome::Refused(_)
    ));
}

/// What was sent: the whole stdin text once the link is gone.
fn sent_text(l: Link, mut stdin: std::io::PipeReader) -> String {
    drop(l);
    let mut rest = Vec::new();
    stdin.read_to_end(&mut rest).unwrap();
    String::from_utf8(rest).unwrap()
}

#[test]
fn a_failed_identity_check_writes_nothing_and_closes_the_lock() {
    let other_game = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbd\n\
                      READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n";
    let running = "GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbc\n\
                   READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n";
    let wrong_rom = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n\
                     READ_CORE_MEMORY 0 F3 AF 11 FE\nREAD_CORE_MEMORY 5cb4 FF FF\n";
    let ram_16k = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n\
                   READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF 7F\n";
    // Only the status: the next line (the batch replies queued behind it in
    // this test) is out of order for the canary read.
    let short = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";
    for (pre, why) in [
        (other_game, "not the bound one"),
        (running, "not paused"),
        (wrong_rom, "machine check"),
        (ram_16k, "memory size"),
        (short, "out of order"),
    ] {
        let (mut l, stdin, _out) = link(&format!("{pre}{}", replies("03")));
        let mut lock = WriteLock::Open;
        let core = SameCore;
        let out = write_once(
            &mut l,
            &mut lock,
            &inputs(TEST_PROFILE, &core),
            &request(),
            identity(),
            canary(),
            &fact(false),
            Duration::from_millis(300),
        );
        let WriteOutcome::NotVerified { reason, .. } = out else {
            panic!("{why}: {out:?}");
        };
        assert!(reason.contains(why), "{why}: {reason}");
        assert!(!lock.is_open(), "{why}");
        if why != "out of order" {
            // Every check reply was taken: the link is in step, and the next
            // reply is the one queued after them.
            assert!(l.broken().is_none(), "{why}");
            assert!(
                matches!(
                    l.expect_status(Duration::from_millis(300)),
                    Ok(Status::Content(_))
                ),
                "{why}"
            );
        }
        let sent = sent_text(l, stdin);
        assert!(!sent.contains("WRITE"), "{why}: sent {sent:?}");
        assert_eq!(
            sent, "GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5cb4 2\n",
            "{why}"
        );
    }
}

#[test]
fn an_identity_check_that_times_out_writes_nothing() {
    // Only the status arrives; the two reads never answer.
    let (mut l, stdin, _out) = link("GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n");
    let mut lock = WriteLock::Open;
    let core = SameCore;
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(TEST_PROFILE, &core),
        &request(),
        identity(),
        canary(),
        &fact(false),
        Duration::from_millis(200),
    );
    assert!(matches!(out, WriteOutcome::NotVerified { .. }), "{out:?}");
    assert!(!lock.is_open());
    assert!(l.broken().is_some());
    assert_eq!(
        sent_text(l, stdin),
        "GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5cb4 2\n"
    );
}

#[test]
fn a_failed_check_keeps_every_reply_it_read() {
    let other = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbd\n\
                 READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n";
    let (mut l, _stdin, _out) = link(other);
    let mut lock = WriteLock::Open;
    let WriteOutcome::NotVerified { replies, .. } = run(&mut l, &mut lock, TEST_PROFILE) else {
        panic!("not refused");
    };
    assert_eq!(replies.len(), 3, "{replies:?}");
}

/// W2 live finding: Jet Set Willy uses the system-variable area for itself
/// while it plays, so P-RAMT no longer holds 0xFFFF there. When the content
/// fixed the 48K machine at binding, the fact's value is evidence only;
/// every other check still refuses, and without that the fact must match.
#[test]
fn a_game_owned_memory_size_is_accepted_only_when_the_content_fixed_the_machine() {
    let batch = "READ_CORE_MEMORY 5c78 07\nWRITE_CORE_MEMORY 5c78 1\nREAD_CORE_MEMORY 5c78 03\n";
    let used = "READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 3A 5E\n";
    let ok_status = "GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbc\n";
    let core = SameCore;
    for (from_content, pre, written) in [
        (true, format!("{ok_status}{used}"), true),
        (false, format!("{ok_status}{used}"), false),
        // The content-fixed machine never excuses the game, the pause or the ROM.
        (
            true,
            format!("GET_STATUS PAUSED zx_spectrum,meteor,crc32=5f827fbd\n{used}"),
            false,
        ),
        (
            true,
            format!("GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbc\n{used}"),
            false,
        ),
        (
            true,
            format!("{ok_status}READ_CORE_MEMORY 0 F3 AF 11 FE\nREAD_CORE_MEMORY 5cb4 3A 5E\n"),
            false,
        ),
    ] {
        let (mut l, stdin, _out) = link(&format!("{pre}{PAUSED}{CANARY}{batch}{PAUSED}"));
        let mut lock = WriteLock::Open;
        let out = write_once(
            &mut l,
            &mut lock,
            &inputs(TEST_PROFILE, &core),
            &request(),
            identity(),
            canary(),
            &fact(from_content),
            Duration::from_millis(300),
        );
        if written {
            assert!(matches!(out, WriteOutcome::Written(_)), "{pre}: {out:?}");
            assert!(lock.is_open());
        } else {
            assert!(
                matches!(out, WriteOutcome::NotVerified { .. }),
                "{pre}: {out:?}"
            );
            assert!(!lock.is_open());
            assert!(!sent_text(l, stdin).contains("WRITE"), "{pre}");
        }
    }
}

#[test]
fn a_freeze_tick_has_the_identity_check_too_and_may_find_the_game_playing() {
    use crate::cheat_finder::write::Span;
    let playing = "GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbc\n";
    let pre = format!("{playing}READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n");
    let batch = format!(
        "{playing}{CANARY}READ_CORE_MEMORY 5c78 02\nWRITE_CORE_MEMORY 5c78 1\n\
         READ_CORE_MEMORY 5c78 03\n{playing}"
    );
    let held = [ActiveEntry {
        span: Span::of(0x5c78, 1),
    }];
    let core = SameCore;
    let mut inp = inputs(TEST_PROFILE, &core);
    inp.active = &held;
    inp.pause_confirmed = false;
    let mut tick = request();
    tick.kind = WriteKind::FreezeTick;
    let (mut l, stdin, _out) = link(&format!("{pre}{batch}"));
    let mut lock = WriteLock::Open;
    let out = write_once(
        &mut l,
        &mut lock,
        &inp,
        &tick,
        identity(),
        canary(),
        &fact(false),
        Duration::from_secs(2),
    );
    let WriteOutcome::Written(ok) = out else {
        panic!("{out:?}")
    };
    // The game had changed it to 2 (logged, not a failure); now 3 again.
    assert_eq!(ok.before, vec![2]);
    assert!(!ok.paused);
    let sent = sent_text(l, stdin);
    assert!(
        sent.starts_with("GET_STATUS\nREAD_CORE_MEMORY 0 4\nREAD_CORE_MEMORY 5cb4 2\n"),
        "the identity check comes first: {sent:?}"
    );
    assert_eq!(sent.matches("WRITE_CORE_MEMORY").count(), 1);
    // Another game, or another machine, while frozen: nothing is written
    // and writing is off for the session.
    for (pre, why) in [
        (
            "GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbd\n\
             READ_CORE_MEMORY 0 F3 AF 11 FF\nREAD_CORE_MEMORY 5cb4 FF FF\n",
            "not the bound one",
        ),
        (
            "GET_STATUS PLAYING zx_spectrum,meteor,crc32=5f827fbc\n\
             READ_CORE_MEMORY 0 F3 AF 11 FE\nREAD_CORE_MEMORY 5cb4 FF FF\n",
            "machine check",
        ),
    ] {
        let (mut l, stdin, _out) = link(&format!("{pre}{batch}"));
        let mut lock = WriteLock::Open;
        let out = write_once(
            &mut l,
            &mut lock,
            &inp,
            &tick,
            identity(),
            canary(),
            &fact(false),
            Duration::from_millis(300),
        );
        assert!(
            matches!(&out, WriteOutcome::NotVerified { reason, .. } if reason.contains(why)),
            "{why}: {out:?}"
        );
        assert!(!lock.is_open(), "{why}");
        assert!(!sent_text(l, stdin).contains("WRITE"), "{why}");
    }
    // A one-off write still needs the pause: the same playing game fails.
    let (mut l, stdin, _out) = link(&format!("{pre}{batch}"));
    let mut lock = WriteLock::Open;
    let out = run(&mut l, &mut lock, TEST_PROFILE);
    assert!(
        matches!(&out, WriteOutcome::NotVerified { reason, .. } if reason.contains("not paused")),
        "{out:?}"
    );
    assert!(!sent_text(l, stdin).contains("WRITE"));
}

/// W7 (owner 2026-11-28): before every Game Boy write, the live cartridge
/// header must equal the one bound from the session's own game copy, in
/// addition to the game's name and CRC and the logo. It is never excused,
/// and only the profile's own kind of fact is accepted.
#[test]
fn a_game_boy_write_needs_the_bound_header_and_it_is_never_excused() {
    use crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO;
    const GB: &str = "game-boy-gambatte";
    let hex = |b: &[u8]| {
        b.iter()
            .map(|x| format!("{x:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut header = vec![0u8; 28];
    header[..5].copy_from_slice(b"P-MAN");
    let mut other = header.clone();
    other[0] = b'Q';
    let status = "GET_STATUS PAUSED game_boy,pman,crc32=727d5509\n";
    let logo = format!("READ_CORE_MEMORY 104 {}\n", hex(&GAME_BOY_HEADER_LOGO));
    let batch = "READ_CORE_MEMORY c080 02\nWRITE_CORE_MEMORY c080 1\nREAD_CORE_MEMORY c080 09\n";
    let bound = MachineFact {
        address: 0x134,
        bytes: header.clone(),
        may_differ: false,
        what: "game header",
    };
    let identity = SessionIdentity {
        session: SESSION.into(),
        system: "game_boy".into(),
        basename: "pman".into(),
        crc32: 0x727d_5509,
    };
    let canary = Canary {
        address: 0x104,
        bytes: GAME_BOY_HEADER_LOGO.to_vec(),
    };
    let req = WriteRequest {
        session: SESSION.into(),
        address: 0xc080,
        value: Value::U8(9),
        kind: WriteKind::SetOnce,
    };
    let core = SameCore;
    for (case, live, fact_used, written) in [
        ("bound header", &header, bound.clone(), true),
        ("another header", &other, bound.clone(), false),
        (
            "another header, fact claims it may differ",
            &other,
            MachineFact {
                may_differ: true,
                ..bound.clone()
            },
            false,
        ),
        ("the Spectrum's RAM fact", &header, fact(false), false),
    ] {
        let pre = format!("{status}{logo}READ_CORE_MEMORY 134 {}\n", hex(live));
        let (mut l, stdin, _out) = link(&format!("{pre}{status}{logo}{batch}{status}"));
        let mut lock = WriteLock::Open;
        let out = write_once(
            &mut l,
            &mut lock,
            &inputs(GB, &core),
            &req,
            identity.clone(),
            canary.clone(),
            &fact_used,
            Duration::from_millis(300),
        );
        if written {
            assert!(matches!(out, WriteOutcome::Written(_)), "{case}: {out:?}");
            assert!(lock.is_open());
        } else {
            assert!(
                matches!(out, WriteOutcome::NotVerified { .. }),
                "{case}: {out:?}"
            );
            assert!(!lock.is_open(), "{case}");
            assert!(!sent_text(l, stdin).contains("WRITE"), "{case}");
        }
    }
}

#[test]
fn game_boy_bank_1_is_refused_on_the_write_path_without_the_measured_map() {
    // Review of #715 (condition 1): the refusal lives in write_once, the one
    // path every non-RAM write and freeze tick takes, and sends nothing.
    const GB: &str = "game-boy-gambatte";
    const WHY: &str = "0xD000-0xDFFF is written only when";
    let core = SameCore;
    for (address, kind) in [
        (0xD000, WriteKind::SetOnce),
        (0xDFFF, WriteKind::FreezeTick),
        (0xD348, WriteKind::Restore),
    ] {
        let req = WriteRequest {
            session: SESSION.into(),
            address,
            value: Value::U8(0x99),
            kind,
        };
        for wram1 in [false, true] {
            let (mut l, stdin, _out) = link(&replies("03"));
            let mut lock = WriteLock::Open;
            let gate = GateInputs {
                wram1,
                ..inputs(GB, &core)
            };
            let out = write_once(
                &mut l,
                &mut lock,
                &gate,
                &req,
                identity(),
                canary(),
                &fact(false),
                Duration::from_secs(2),
            );
            let bank1 = matches!(&out, WriteOutcome::Refused(r) if r.0.starts_with(WHY));
            assert_eq!(bank1, !wram1, "{address:#x} wram1={wram1}: {out:?}");
            if !wram1 {
                assert!(lock.is_open());
                nothing_sent(l, stdin);
            }
        }
    }
    // Bank 0 is never refused for the map.
    let (mut l, _stdin, _out) = link(&replies("03"));
    let mut lock = WriteLock::Open;
    let req = WriteRequest {
        session: SESSION.into(),
        address: 0xCFFF,
        value: Value::U8(1),
        kind: WriteKind::SetOnce,
    };
    let out = write_once(
        &mut l,
        &mut lock,
        &inputs(GB, &core),
        &req,
        identity(),
        canary(),
        &fact(false),
        Duration::from_secs(2),
    );
    assert!(
        !matches!(&out, WriteOutcome::Refused(r) if r.0.starts_with(WHY)),
        "{out:?}"
    );
}

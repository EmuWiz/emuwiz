use archivefs_memscan::{BackendError, MemoryBackend};

use super::super::gdb_remote::GdbRemote;
use std::time::{Duration, Instant};

use super::fake::{Fake, game};
use super::{ChangeError, Rpcs3Backend};

fn backend(fake: Fake) -> Rpcs3Backend<Fake> {
    Rpcs3Backend::new(GdbRemote::connect(fake).unwrap(), "TEST00001")
}

#[test]
fn finds_the_memory_that_exists_and_reads_it_stopped_or_running() {
    let mut ps3 = backend(game());
    let report = ps3.probe().unwrap();
    assert_eq!(report.identity.content_name, "TEST00001");
    let spans: Vec<_> = ps3.regions().iter().map(|r| (r.start, r.len)).collect();
    assert_eq!(spans, [(0x1_0000, 0x2_0000), (0x3000_0000, 0x1_0000)]);
    assert!(ps3.is_paused().unwrap());

    ps3.resume().unwrap();
    let reply = ps3.read(0x3000_0010, 4).unwrap();
    assert_eq!(reply.bytes, 100u32.to_be_bytes());
    // The read stopped the game and set it running again.
    assert!(!ps3.is_paused().unwrap());
    assert_eq!(ps3.gdb.stream().ignored_while_running, 0);

    ps3.pause().unwrap();
    assert!(ps3.is_paused().unwrap());
    // A reply never runs past the end of its region.
    assert_eq!(ps3.read(0x3000_fffe, 64).unwrap().bytes.len(), 2);
    assert!(matches!(
        ps3.read(0x2000_0000, 1),
        Err(BackendError::Refused(_))
    ));
}

#[test]
fn refuses_when_no_program_is_loaded() {
    let mut ps3 = backend(Fake::default());
    assert!(matches!(ps3.probe(), Err(BackendError::Refused(_))));
    assert!(ps3.regions().is_empty());
}

/// Against a real RPCS3 (sandboxed by the research script):
/// `EMUWIZ_RPCS3_GDB=<socket> EMUWIZ_RPCS3_BOOT_SECS=<n>`.
#[test]
#[ignore = "needs a sandboxed RPCS3 with a game booting"]
fn live_rpcs3_probe_search_and_stop() {
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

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
    let mut ps3 = Rpcs3Backend::new(GdbRemote::connect(stream).unwrap(), "LIVE");
    ps3.resume().unwrap();
    // RPCS3 compiles the game first (about a minute); memory only holds
    // still under a stop once the game is in play.
    std::thread::sleep(Duration::from_secs(75));
    let at = Instant::now();
    ps3.probe().unwrap();
    println!("map: {:?}", at.elapsed());
    let regions: Vec<_> = ps3.regions().iter().map(|r| (r.start, r.len)).collect();
    println!(
        "regions (still running after: {}): {regions:x?}",
        !ps3.is_paused().unwrap()
    );
    ps3.pause().unwrap();
    // A fixed slice of the largest area, within the sandbox's time limit.
    let (start, len) = *regions.iter().max_by_key(|r| r.1).unwrap();
    let take = len.min(16 * 1024 * 1024);
    let snapshot = |ps3: &mut Rpcs3Backend<UnixStream>| {
        let mut all = Vec::new();
        while (all.len() as u64) < take {
            let want = usize::try_from(take - all.len() as u64)
                .unwrap()
                .min(super::MAX_READ);
            all.extend(ps3.read(start + all.len() as u64, want).unwrap().bytes);
        }
        all
    };
    let at = Instant::now();
    let first = snapshot(&mut ps3);
    println!("snapshot: {} bytes in {:?}", first.len(), at.elapsed());
    let again = snapshot(&mut ps3);
    let moved = first.iter().zip(&again).filter(|(a, b)| a != b).count();
    println!("bytes that moved while stopped: {moved}");
    assert!(moved == 0, "memory moved while stopped");
    ps3.resume().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    ps3.pause().unwrap();
    let after = snapshot(&mut ps3);
    let changed = first.iter().zip(&after).filter(|(a, b)| a != b).count();
    println!("bytes changed after 5s of play: {changed}");
    assert!(changed > 0);
    ps3.resume().unwrap();
}

fn probed(fake: Fake) -> Rpcs3Backend<Fake> {
    let mut b = backend(fake);
    b.probe().unwrap();
    b
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[test]
fn a_change_is_checked_written_read_back_and_leaves_the_game_running() {
    let mut b = probed(game());
    b.resume().unwrap();
    let before = b
        .change(0x3000_0010, &150u32.to_be_bytes(), soon())
        .unwrap();
    assert_eq!(before, 100u32.to_be_bytes());
    assert!(
        !b.is_paused().unwrap(),
        "it was running and is running again"
    );
    assert_eq!(b.read(0x3000_0010, 4).unwrap().bytes, 150u32.to_be_bytes());
}

#[test]
fn a_change_to_a_stopped_game_leaves_it_stopped() {
    let mut b = probed(game());
    b.change(0x3000_0010, &[1], soon()).unwrap();
    assert!(b.is_paused().unwrap());
}

#[test]
fn read_only_memory_is_refused_by_rpcs3_and_changes_nothing_and_writing_goes_on() {
    let mut b = probed(game());
    // Program code is inside the allowlist and RPCS3 says no (E03).
    assert!(matches!(
        b.change(0x1_0100, &[1], soon()),
        Err(ChangeError::Refused(_))
    ));
    assert_eq!(b.read(0x1_0100, 1).unwrap().bytes, [0]);
    // The connection is still in step: an ordinary change works.
    b.change(0x3000_0010, &[7], soon()).unwrap();
}

#[test]
fn another_game_is_refused_and_nothing_is_written() {
    let mut other = game();
    other.memory[0].1[8] = 0x55;
    let mut b = probed(game());
    b.replace_connection(other);
    assert!(matches!(
        b.change(0x3000_0010, &[1], soon()),
        Err(ChangeError::OtherGame(_))
    ));
    assert_eq!(b.read(0x3000_0010, 4).unwrap().bytes, 100u32.to_be_bytes());
    assert!(b.identity().is_err(), "identity checks the program too");
}

#[test]
fn a_panic_in_the_look_still_runs_the_game_again() {
    let mut b = probed(game());
    b.resume().unwrap();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = b.stopped(|_| -> Result<(), BackendError> { panic!("boom") });
    }));
    assert!(caught.is_err());
    assert!(!b.is_paused().unwrap(), "the game runs again");
}

#[test]
fn a_game_the_player_had_stopped_stays_stopped_after_the_look() {
    let mut b = probed(game());
    b.confirm_program().unwrap();
    assert!(b.is_paused().unwrap());
}

#[test]
fn a_lost_reply_stops_the_session_but_the_game_is_told_to_run() {
    let mut fake = game();
    fake.lose_reply_to = Some("m30000010");
    let mut b = probed(fake);
    b.resume().unwrap();
    let error = b.change(0x3000_0010, &[1], soon()).unwrap_err();
    assert!(matches!(error, ChangeError::Answer { .. }), "{error:?}");
    // It is running, never left frozen, and nothing more is asked of RPCS3.
    assert!(!b.is_paused().unwrap());
    assert!(b.read(0x3000_0010, 4).is_err());
}

#[test]
fn a_connection_lost_after_the_write_keeps_the_old_value() {
    let mut fake = game();
    fake.close_after_write = true;
    let mut b = probed(fake);
    match b.change(0x3000_0010, &150u32.to_be_bytes(), soon()) {
        Err(ChangeError::Answer { why, before }) => {
            assert_eq!(before, Some(100u32.to_be_bytes().to_vec()), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_stop_that_is_not_confirmed_still_ends_with_a_real_run_and_an_error() {
    let mut fake = game();
    fake.garble_stop = true;
    let mut b = probed(fake);
    b.resume().unwrap();
    let error = b.change(0x3000_0010, &[1], soon()).unwrap_err();
    assert!(matches!(error, ChangeError::Answer { .. }), "{error:?}");
    assert!(
        !b.is_paused().unwrap(),
        "unknown is never taken for stopped"
    );
}

#[test]
fn a_change_that_starts_too_late_is_refused_and_changes_nothing() {
    let mut b = probed(game());
    let past = Instant::now() - Duration::from_secs(1);
    assert!(matches!(
        b.change(0x3000_0010, &[1], past),
        Err(ChangeError::Refused(_))
    ));
    assert_eq!(b.read(0x3000_0010, 4).unwrap().bytes, 100u32.to_be_bytes());
}

#[test]
fn a_short_read_is_an_error_not_wrong_bytes() {
    let mut fake = game();
    fake.short_reads = true;
    let mut b = backend(fake);
    assert!(b.probe().is_err() || b.read(0x3000_0010, 4).is_err());
}

#[test]
fn a_mapping_that_ends_inside_a_block_is_cut_at_its_last_page() {
    // Measured on a real game: a stack ended 0x1000 bytes into its block,
    // and a read of the whole block came back short.
    let mut fake = game();
    fake.memory[1].1.truncate(0x3000);
    let mut ps3 = backend(fake);
    ps3.probe().unwrap();
    let spans: Vec<_> = ps3.regions().iter().map(|r| (r.start, r.len)).collect();
    assert_eq!(spans, [(0x1_0000, 0x2_0000), (0x3000_0000, 0x3000)]);
}

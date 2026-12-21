use archivefs_memscan::{BackendError, MemoryBackend};

use super::super::gdb_remote::GdbRemote;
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

#[test]
fn a_change_is_checked_written_read_back_and_leaves_the_game_running() {
    let mut b = probed(game());
    b.resume().unwrap();
    let before = b.change(0x3000_0010, &150u32.to_be_bytes()).unwrap();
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
    b.change(0x3000_0010, &[1]).unwrap();
    assert!(b.is_paused().unwrap());
}

#[test]
fn another_game_or_a_read_only_page_is_refused_and_nothing_is_written() {
    let mut b = probed(game());
    // Program code is not writable.
    assert!(matches!(
        b.change(0x1_0100, &[1]),
        Err(ChangeError::Answer(_))
    ));
    // The machine now holds a different program.
    let mut other = game();
    other.memory[0].1[8] = 0x55;
    let mut b2 = probed(game());
    b2.replace_connection(other);
    assert!(matches!(
        b2.change(0x3000_0010, &[1]),
        Err(ChangeError::OtherGame(_))
    ));
    assert_eq!(b2.read(0x3000_0010, 4).unwrap().bytes, 100u32.to_be_bytes());
}

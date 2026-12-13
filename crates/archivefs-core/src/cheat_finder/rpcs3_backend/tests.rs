use std::collections::VecDeque;
use std::io::{Read, Write};

use archivefs_memscan::{BackendError, MemoryBackend};

use super::super::gdb_remote::GdbRemote;
use super::Rpcs3Backend;

/// An RPCS3 as measured: packets while stopped, `vCont;c` runs it, only
/// `0x03` is heard while it runs.
#[derive(Default)]
struct Fake {
    memory: Vec<(u64, Vec<u8>)>,
    running: bool,
    packet: Vec<u8>,
    pending: VecDeque<u8>,
    ignored_while_running: usize,
}

impl Fake {
    fn answer(&mut self, body: &[u8]) {
        let sum = body.iter().fold(0u8, |s, b| s.wrapping_add(*b));
        self.pending.push_back(b'$');
        self.pending.extend(body);
        self.pending.extend(format!("#{sum:02x}").bytes());
    }

    fn command(&mut self, text: &str) {
        self.pending.push_back(b'+');
        if text == "vCont;c" {
            self.running = true;
        } else if text.starts_with("qSupported") {
            self.answer(b"PacketSize=1200");
        } else if let Some(rest) = text.strip_prefix('m') {
            let (at, len) = rest.split_once(',').unwrap();
            let at = u64::from_str_radix(at, 16).unwrap();
            let len = usize::from_str_radix(len, 16).unwrap();
            let found = self.memory.iter().find_map(|(start, bytes)| {
                let from = usize::try_from(at.checked_sub(*start)?).ok()?;
                bytes.get(from..from.checked_add(len)?)
            });
            match found.map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>()) {
                Some(hex) => self.answer(hex.as_bytes()),
                None => self.answer(b"E01"),
            }
        } else {
            self.answer(b"");
        }
    }
}

impl Read for Fake {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.pending.pop_front() {
            Some(byte) => {
                buf[0] = byte;
                Ok(1)
            }
            None => Err(std::io::ErrorKind::WouldBlock.into()),
        }
    }
}

impl Write for Fake {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for byte in buf {
            if self.running {
                if *byte == 0x03 {
                    self.running = false;
                    self.answer(b"S05");
                } else if *byte == b'$' {
                    self.ignored_while_running += 1;
                }
                continue;
            }
            if self.packet.is_empty() && *byte != b'$' {
                continue;
            }
            self.packet.push(*byte);
            let n = self.packet.len();
            if n >= 4 && self.packet[n - 3] == b'#' {
                let text = String::from_utf8_lossy(&self.packet[1..n - 3]).into_owned();
                self.packet.clear();
                self.command(&text);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn game() -> Fake {
    let mut program = vec![0u8; 0x2_0000];
    program[..4].copy_from_slice(b"\x7fELF");
    let mut heap = vec![0u8; 0x1_0000];
    heap[16..20].copy_from_slice(&100u32.to_be_bytes());
    Fake {
        memory: vec![(0x1_0000, program), (0x3000_0000, heap)],
        ..Fake::default()
    }
}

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

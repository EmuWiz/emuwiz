//! The live Dreamcast VMU screen: a small listener on this computer that
//! receives the VMU picture Flycast 2.7 sends over its local "DreamPotato"
//! device link, and keeps only the newest picture for a window to draw.
//!
//! Display only. The listener answers the one question Flycast asks (what
//! kind of device it is) and then only reads pictures. It never answers a
//! storage request, so no save data ever travels on this link and Flycast
//! keeps its own card file. A slow or absent viewer never holds the game up:
//! the reading thread keeps one picture and drops the rest.
//!
//! Protocol (from reading Flycast's `core/input/dreampotato.cpp` and
//! confirmed by a run of Flycast 2.7: 1,145 pictures received, each equal to
//! what the test program sent): text lines ending CR LF, two-digit hex bytes
//! separated by spaces: command, to, from, word count, then data. Command 01
//! asks who we are (answer within 500 ms with command 05, or Flycast hangs
//! up); command 0C with function 04000000 carries 4 position bytes and 192
//! screen bytes (48x32, one bit per dot, rotated 180 degrees).

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The first port Flycast tries for controller 1's first slot (B, C, D follow).
pub const FIRST_PORT: u16 = 37393;
/// Longest line the link may carry (a screen message is far shorter).
const MAX_LINE: usize = 3080;
const FUNCTION_LCD: u32 = 0x0400_0000;
const FUNCTION_STORAGE: u32 = 0x0200_0000;
const FUNCTION_CLOCK: u32 = 0x0800_0000;
/// A picture this recent counts as "live".
pub const LIVE_WITHIN: Duration = Duration::from_secs(2);

pub const WIDTH: usize = 48;
pub const HEIGHT: usize = 32;

/// One VMU screen picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Frame(pub [u8; 192]);

impl std::fmt::Debug for Frame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Frame({} dots lit)", self.lit())
    }
}

impl Frame {
    /// Whether the dot at (`x`, `y`) is dark (x 0..48 left to right, y 0..32
    /// top to bottom). The wire form is rotated 180 degrees.
    pub fn dot(&self, x: usize, y: usize) -> bool {
        x < WIDTH && y < HEIGHT && (self.0[6 * (HEIGHT - 1 - y) + 5 - (x >> 3)] >> (x & 7)) & 1 == 1
    }

    pub fn lit(&self) -> usize {
        self.0.iter().map(|byte| byte.count_ones() as usize).sum()
    }

    /// The picture as rows of `#` and `.`, for tests and logs.
    pub fn rows(&self) -> Vec<String> {
        (0..HEIGHT)
            .map(|y| {
                (0..WIDTH)
                    .map(|x| if self.dot(x, y) { '#' } else { '.' })
                    .collect()
            })
            .collect()
    }
}

/// One message from the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub command: u8,
    pub to: u8,
    pub from: u8,
    pub data: Vec<u8>,
}

impl Message {
    fn function(&self) -> Option<u32> {
        self.data
            .get(..4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The screen picture this message carries, when it is one.
    pub fn frame(&self) -> Option<Frame> {
        // function (4) + position (4) + 192 screen bytes
        if self.command != 12 || self.function()? != FUNCTION_LCD || self.data.len() != 200 {
            return None;
        }
        let mut dots = [0u8; 192];
        dots.copy_from_slice(&self.data[8..200]);
        Some(Frame(dots))
    }
}

/// Reads one line of the link. `None` when it is not a well-formed message
/// (the connection is then dropped: nothing is guessed).
pub fn parse_line(line: &[u8]) -> Option<Message> {
    if line.len() > MAX_LINE {
        return None;
    }
    let text = std::str::from_utf8(line).ok()?.trim();
    let mut bytes = Vec::new();
    for word in text.split_ascii_whitespace() {
        if word.len() != 2 {
            return None;
        }
        bytes.push(u8::from_str_radix(word, 16).ok()?);
    }
    if bytes.len() < 4 || bytes.len() != 4 + 4 * usize::from(bytes[3]) {
        return None;
    }
    Some(Message {
        command: bytes[0],
        to: bytes[1],
        from: bytes[2],
        data: bytes[4..].to_vec(),
    })
}

/// What to say to Flycast's "who are you": a VMU with a screen and a clock
/// (and storage that is never actually served), as one line.
pub fn device_reply(request: &Message) -> Vec<u8> {
    let le = |value: u32| value.to_le_bytes();
    let mut body = Vec::new();
    body.extend_from_slice(&le(FUNCTION_STORAGE | FUNCTION_LCD | FUNCTION_CLOCK));
    body.extend_from_slice(&le(0x403f_7e7e));
    body.extend_from_slice(&le(0x0010_0500));
    body.extend_from_slice(&le(0x0041_0f00));
    body.extend_from_slice(&[0xff, 0x00]);
    let mut name = b"EmuWiz VMU view".to_vec();
    name.resize(30, b' ');
    body.extend_from_slice(&name);
    let mut maker = b"EmuWiz".to_vec();
    maker.resize(60, b' ');
    body.extend_from_slice(&maker);
    body.extend_from_slice(&[0x7c, 0x00, 0x82, 0x00]);
    let mut message = vec![5, request.from, request.to, (body.len() / 4) as u8];
    message.extend_from_slice(&body);
    let mut line = message
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
        .into_bytes();
    line.extend_from_slice(b"\r\n");
    line
}

#[derive(Default)]
struct Shared {
    newest: Mutex<Option<(Frame, Instant)>>,
    frames: AtomicU64,
    connected: AtomicBool,
    stop: AtomicBool,
}

/// Why the live view could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// Another program (DreamPotato, DreamConn, a second EmuWiz) holds the port.
    PortInUse(u16),
    Other(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PortInUse(port) => write!(
                formatter,
                "Another program is already using port {port}, so the live VMU screen cannot \
                 start. The game can still be played without it."
            ),
            Self::Other(why) => write!(formatter, "The live VMU screen could not start: {why}"),
        }
    }
}

/// The running listener. Dropping it stops it.
pub struct VmuListener {
    shared: Arc<Shared>,
    port: u16,
    worker: Option<JoinHandle<()>>,
}

impl VmuListener {
    /// Listens on this computer only (`127.0.0.1`). `port` 0 picks a free one
    /// (tests); Flycast uses [`FIRST_PORT`] and the three after it.
    pub fn start(port: u16) -> Result<Self, StartError> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(address).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AddrInUse {
                StartError::PortInUse(port)
            } else {
                StartError::Other(error.to_string())
            }
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|error| StartError::Other(error.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|error| StartError::Other(error.to_string()))?
            .port();
        let shared = Arc::new(Shared::default());
        let worker = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("vmu-live".into())
                .spawn(move || accept_loop(&listener, &shared))
                .map_err(|error| StartError::Other(error.to_string()))?
        };
        Ok(Self {
            shared,
            port,
            worker: Some(worker),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The newest picture and when it arrived.
    pub fn newest(&self) -> Option<(Frame, Instant)> {
        *self.shared.newest.lock().ok()?
    }

    /// Pictures received since the start.
    pub fn frames_received(&self) -> u64 {
        self.shared.frames.load(Ordering::Relaxed)
    }

    /// Whether a game is connected right now.
    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    /// "Live" while a game is connected and has sent a picture (a game sets
    /// the VMU screen once and leaves it, so the last picture is what the VMU
    /// shows), or for a moment after one arrived. Never a made-up screen:
    /// with no picture received, or the game gone, it is not live.
    pub fn live(&self, now: Instant) -> bool {
        self.newest().is_some_and(|(_, at)| {
            self.connected() || now.saturating_duration_since(at) <= LIVE_WITHIN
        })
    }
}

impl Drop for VmuListener {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    let mut connections: Vec<JoinHandle<()>> = Vec::new();
    while !shared.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                connections.retain(|handle| !handle.is_finished());
                // A game connects once; a handful at most is generous.
                if connections.len() < 4 {
                    let shared = Arc::clone(shared);
                    if let Ok(handle) = std::thread::Builder::new()
                        .name("vmu-live-link".into())
                        .spawn(move || serve(stream, &shared))
                    {
                        connections.push(handle);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    for handle in connections {
        let _ = handle.join();
    }
}

fn serve(stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    shared.connected.store(true, Ordering::Relaxed);
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while !shared.stop.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // Keep any partial line and wait for the rest.
                if line.len() > MAX_LINE {
                    break;
                }
                continue;
            }
            Err(_) => break,
        }
        if line.last() != Some(&b'\n') {
            continue;
        }
        let Some(message) = parse_line(&line) else {
            break;
        };
        line.clear();
        match message.command {
            1 => {
                if writer.write_all(&device_reply(&message)).is_err() {
                    break;
                }
            }
            12 => {
                if let Some(frame) = message.frame()
                    && let Ok(mut newest) = shared.newest.lock()
                {
                    *newest = Some((frame, Instant::now()));
                    shared.frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            // Storage and anything else are deliberately never answered.
            _ => {}
        }
    }
    shared.connected.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen picture captured from Flycast 2.7 running a test program
    /// (the real link output, not a made-up frame): it spells a word on the
    /// top rows and draws a circle.
    const CAPTURED: &str = "00000000006effffffffffff000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000e00000000001f00000000003f80000000003f80000000001f00000000000e0000000000000000000000000000000000000000000000000000000000000000000000000000000003c8c47892f80048cc6492080088ca4492080108aa44927802092a44920803c93244ee080001320000080009310000f8000000000000";

    fn captured_frame() -> Frame {
        let bytes: Vec<u8> = (0..CAPTURED.len() / 2)
            .map(|i| u8::from_str_radix(&CAPTURED[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        Frame(bytes.try_into().expect("192 bytes"))
    }

    fn line_of(command: u8, function: u32, tail: &[u8]) -> Vec<u8> {
        let mut data = function.to_le_bytes().to_vec();
        data.extend_from_slice(tail);
        let mut message = vec![command, 0x20, 0x00, (data.len() / 4) as u8];
        message.extend_from_slice(&data);
        let mut line = message
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
            .into_bytes();
        line.extend_from_slice(b"\r\n");
        line
    }

    #[test]
    fn a_real_captured_picture_decodes_upright() {
        let rows = captured_frame().rows();
        assert_eq!(rows.len(), 32);
        assert_eq!(rows[1], "...#####................#...##..#..#............");
        assert_eq!(rows[8], "...#####.#..#..#...####...#...##...#..####......");
        assert_eq!(rows[17], "...............................#######..........");
        // The stripe along the bottom of the capture.
        assert_eq!(rows[30], "#".repeat(48));
        assert!(captured_frame().dot(3, 1) && !captured_frame().dot(0, 0));
        assert!(!captured_frame().dot(48, 0) && !captured_frame().dot(0, 32));
    }

    #[test]
    fn lines_are_parsed_strictly() {
        let screen = line_of(12, FUNCTION_LCD, &[0u8; 196]);
        let message = parse_line(&screen).expect("well formed");
        assert_eq!((message.command, message.data.len()), (12, 200));
        assert!(message.frame().is_some());
        // Wrong word count, a stray word, non-hex and a too-long line.
        assert!(parse_line(b"0C 20 00 02 00\r\n").is_none());
        assert!(parse_line(b"0C 20 00 00 FF\r\n").is_none());
        assert!(parse_line(b"ZZ 20 00 00\r\n").is_none());
        assert!(parse_line(&vec![b'0'; MAX_LINE + 1]).is_none());
        // A different command or function is not a screen picture.
        assert!(
            parse_line(&line_of(14, FUNCTION_CLOCK, &[0u8; 4]))
                .unwrap()
                .frame()
                .is_none()
        );
        assert!(
            parse_line(&line_of(12, FUNCTION_STORAGE, &[0u8; 196]))
                .unwrap()
                .frame()
                .is_none()
        );
    }

    #[test]
    fn the_device_reply_is_a_screen_clock_vmu_addressed_back() {
        let request = parse_line(b"01 20 00 00\r\n").unwrap();
        let reply = parse_line(&device_reply(&request)).expect("well formed");
        assert_eq!((reply.command, reply.to, reply.from), (5, 0x00, 0x20));
        let function = reply.function().unwrap();
        assert!(function & FUNCTION_LCD != 0 && function & FUNCTION_CLOCK != 0);
    }

    #[test]
    fn a_listener_answers_who_are_you_and_keeps_only_the_newest_picture() {
        let listener = VmuListener::start(0).expect("starts");
        assert!(!listener.live(Instant::now()) && listener.newest().is_none());
        let mut link = TcpStream::connect(("127.0.0.1", listener.port())).unwrap();
        link.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        link.write_all(b"01 20 00 00\r\n").unwrap();
        let mut reply = String::new();
        BufReader::new(link.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert!(reply.starts_with("05 00 20"), "{reply}");
        // A storage request is never answered; two pictures arrive, one wins.
        link.write_all(&line_of(11, FUNCTION_STORAGE, &[0u8; 8]))
            .unwrap();
        let mut first = [0u8; 196];
        first[4] = 0xff;
        link.write_all(&line_of(12, FUNCTION_LCD, &first)).unwrap();
        let mut second = captured_frame().0.to_vec();
        second.splice(0..0, [0u8; 4]);
        link.write_all(&line_of(12, FUNCTION_LCD, &second)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while listener.frames_received() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(listener.frames_received(), 2);
        let (newest, at) = listener.newest().unwrap();
        assert_eq!(newest, captured_frame());
        // A game that set the screen once and keeps running is still live.
        assert!(listener.live(at + Duration::from_secs(10)) && listener.connected());
        // Once the game is gone the picture goes stale.
        drop(link);
        let gone = Instant::now() + Duration::from_secs(5);
        while listener.connected() && Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!listener.connected());
        assert!(listener.live(at) && !listener.live(at + Duration::from_secs(10)));
    }

    #[test]
    fn a_taken_port_is_reported_in_words_and_garbage_hangs_up() {
        let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let error = VmuListener::start(port).err().expect("refused");
        assert_eq!(error, StartError::PortInUse(port));
        assert!(error.to_string().contains("already using port"));
        let listener = VmuListener::start(0).unwrap();
        let mut link = TcpStream::connect(("127.0.0.1", listener.port())).unwrap();
        link.write_all(b"not a message\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while listener.connected() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!listener.connected() && listener.frames_received() == 0);
    }

    /// Manual check against a real running emulator, never run by default:
    /// `VMU_PROBE_SECONDS=40 cargo test -p archivefs-core vmu_live::tests::real_emulator_probe -- --ignored --nocapture`
    /// inside the emulator sandbox, with the emulator started as the launch
    /// does (live screen switches on). Reports how many pictures arrived,
    /// how many were different, and prints the last one.
    #[test]
    #[ignore = "needs a real emulator running in the sandbox"]
    fn real_emulator_probe() {
        let seconds: u64 = std::env::var("VMU_PROBE_SECONDS")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(40);
        let listener = VmuListener::start(FIRST_PORT).expect("port free");
        let mut seen = std::collections::HashSet::new();
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut live_at = None;
        while Instant::now() < end {
            if let Some((frame, at)) = listener.newest() {
                seen.insert(frame.0);
                if listener.live(Instant::now()) && live_at.is_none() {
                    live_at = Some(at);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        println!(
            "PROBE frames_received={} distinct_seen={} connected={} live_now={}",
            listener.frames_received(),
            seen.len(),
            listener.connected(),
            listener.live(Instant::now()),
        );
        if let Some((frame, _)) = listener.newest() {
            println!("PROBE last picture:\n{}", frame.rows().join("\n"));
        }
        assert!(listener.frames_received() > 0, "no picture arrived");
    }
}

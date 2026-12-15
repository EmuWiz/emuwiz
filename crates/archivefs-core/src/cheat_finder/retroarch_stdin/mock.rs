//! Test-only stand-in for RetroArch 1.21.0's stdin command handling.
//!
//! It models what the adapter depends on, from the source: one main-loop
//! pass reads every complete command line available, answers data
//! commands at once, then applies `PAUSE_TOGGLE`/`FRAMEADVANCE` only on a
//! key-press edge (pressed this pass, not last pass), then runs a frame if
//! playing or frame-stepping. The reply formats are RetroArch's exactly. A
//! frame counter at 0x5C78 (little-endian) moves once per frame, like the
//! Spectrum's `FRAMES`. Faults can be switched on to test the adapter.

use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct MockFaults {
    /// Reply one byte short on every read longer than one byte.
    pub short_by_one: bool,
    /// `FRAMEADVANCE` does not run a frame.
    pub frame_advance_stuck: bool,
    /// No content loaded.
    pub contentless: bool,
    /// Ignore `QUIT`.
    pub ignore_quit: bool,
    /// RetroArch's `quit_press_twice` (default on): a `QUIT` edge quits only
    /// if another came within 3 s. The finder's config turns it off.
    pub quit_press_twice: bool,
    /// A second per-frame byte counter (to test "lowest address wins").
    pub second_counter: Option<u32>,
    /// After this many steps, every read is refused ("no data").
    pub refuse_reads_after_steps: Option<u64>,
    /// Print a banner line without a newline before each status reply.
    pub glue_noise: bool,
    /// The game never updates `FRAMES` (interrupts off / ROM routine replaced).
    pub frozen_frames: bool,
    /// The game keeps its own per-frame byte counter here.
    pub game_counter: Option<u32>,
    /// After this many `FRAMEADVANCE` steps, `FRAMES` moves by 2 per frame.
    pub frames_jump_after_steps: Option<u64>,
    /// After this many steps, `game_counter` moves by 2 per frame.
    pub game_counter_jump_after_steps: Option<u64>,
    /// A byte that changes on every read reply covering it, not on frames
    /// (like an I/O latch). With one read per snapshot it rises by one per
    /// step, yet it changes while paused.
    pub read_ticker: Option<u32>,
    /// Bytes set the first time the game is paused.
    pub at_pause: Vec<(u32, u8)>,
}

/// Stage A: a core reached through the CORE_RAM commands. Like RetroArch
/// 1.21.0: the memory is registered (and logged) on the first read and again
/// on every reset, only the first byte of a command is looked up, and a write
/// goes on for as long as there are tokens.
#[derive(Debug, Clone, Default)]
pub struct MockRam {
    pub system: &'static str,
    /// Regions as registered: name in the log, bytes.
    pub regions: Vec<(&'static str, Vec<u8>)>,
    /// Log lines written before anything is asked.
    pub log_before: Vec<String>,
    /// Replaces the registration lines.
    pub log_instead: Option<Vec<String>>,
    /// Log lines written right after the first reply.
    pub log_after_first_reply: Vec<String>,
    /// Register again (a reset) after this many `READ_CORE_RAM` commands.
    pub reset_after_reads: Option<u64>,
    /// Close standard error after this many `READ_CORE_RAM` commands.
    pub close_log_after_reads: Option<u64>,
    /// Refuse a read at exactly this offset.
    pub refuse: Option<u32>,
    /// A `GET_STATUS` system name after this many reads (another game).
    pub other_game_after_reads: Option<u64>,
    /// A byte the machine puts back after every write (never changes).
    pub stuck: Option<u32>,
}

/// What a [`MockRam`] mock saw, shared with the test.
#[derive(Debug, Default)]
pub struct MockRamSeen {
    pub writes: Vec<String>,
    /// Bytes written or read outside every region: RetroArch's own memory.
    pub overruns: u64,
    pub memory: Vec<u8>,
}

pub struct MockRetroArch {
    ram: Option<MockRam>,
    ram_seen: std::sync::Arc<std::sync::Mutex<MockRamSeen>>,
    ram_reads: u64,
    registered: bool,
    log: Option<PipeWriter>,
    /// `(start, bytes)` descriptors.
    descriptors: Vec<(u32, Vec<u8>)>,
    /// `(start, end)` addresses no descriptor answers for, although a read
    /// starting before them may return bytes past them (RetroArch resolves
    /// the start address only).
    unresolved: Vec<(u32, u32)>,
    paused: bool,
    frames: u64,
    old_pause: bool,
    old_advance: bool,
    faults: MockFaults,
    pass: u64,
    steps: u64,
    old_quit: bool,
    last_quit: Option<std::time::Instant>,
    paused_once: bool,
    /// Where `SAVE_STATE` writes a Spectrum 128K state (bank 0 paged in).
    state_file: Option<std::path::PathBuf>,
    old_save: bool,
    /// A frame was stepped since the game last ran.
    stepped: bool,
}

pub struct MockHandle {
    pub stdin: PipeWriter,
    pub stdout: PipeReader,
    pub stderr: Option<PipeReader>,
    /// Kept so the mock thread is not detached silently; tests may join it.
    #[allow(dead_code)]
    pub thread: thread::JoinHandle<u64>,
}

impl MockRetroArch {
    /// A 64 KiB Spectrum-like map in 32 descriptors of 2 KiB.
    pub fn spectrum() -> Self {
        let descriptors = (0..32u32)
            .map(|i| {
                let start = i * 2048;
                let bytes = (0..2048u32).map(|j| ((start + j) % 251) as u8).collect();
                (start, bytes)
            })
            .collect();
        Self {
            ram: None,
            ram_seen: Default::default(),
            ram_reads: 0,
            registered: false,
            log: None,
            descriptors,
            unresolved: Vec::new(),
            paused: false,
            frames: 0,
            old_pause: false,
            old_advance: false,
            faults: MockFaults::default(),
            pass: 0,
            steps: 0,
            old_quit: false,
            last_quit: None,
            paused_once: false,
            state_file: None,
            old_save: false,
            stepped: false,
        }
    }

    /// Gambatte's Game Boy map for a cartridge with 32 KiB of cart RAM, in
    /// its order (work RAM first): the cart RAM descriptor at 0xA000 runs
    /// over work RAM, and a read is answered by the first descriptor holding
    /// its start.
    pub fn game_boy_big_cart_ram() -> Self {
        let fill = |start: u32, len: u32, salt: u32| -> (u32, Vec<u8>) {
            (
                start,
                (0..len).map(|j| ((start + j + salt) % 249) as u8).collect(),
            )
        };
        let mut m = Self::spectrum();
        m.descriptors = vec![
            fill(0xC000, 0x1000, 0),
            fill(0xD000, 0x1000, 0),
            fill(0x8000, 0x2000, 0),
            fill(0x0000, 0x4000, 0),
            fill(0x4000, 0x4000, 0),
            fill(0xA000, 0x8000, 7),
        ];
        // Measured: a read at 0xA000 returns all 32 KiB, but from 0xE000 on
        // RetroArch answers "no descriptor for address".
        m.unresolved = vec![(0xE000, 0x1_2000)];
        m
    }

    pub fn with_state_file(mut self, path: std::path::PathBuf) -> Self {
        self.state_file = Some(path);
        self
    }

    /// The windows as they are now; every hidden bank holds its own number.
    fn save_state(&self) {
        use crate::cheat_finder::banked::{BANK_LEN, SZX_128K, tests::state_with};
        let Some(path) = &self.state_file else {
            return;
        };
        let window = |start: u32| -> Vec<u8> {
            self.descriptors
                .iter()
                .filter(|(s, _)| (start..start + BANK_LEN as u32).contains(s))
                .flat_map(|(_, b)| b.clone())
                .collect()
        };
        let banks: Vec<Vec<u8>> = (0..8u8)
            .map(|b| match b {
                5 => window(0x4000),
                2 => window(0x8000),
                0 => window(0xC000),
                _ => vec![b; BANK_LEN],
            })
            .collect();
        std::fs::write(path, state_with(SZX_128K, 0x10, &banks, &[])).unwrap();
    }

    pub fn with_faults(mut self, faults: MockFaults) -> Self {
        self.faults = faults;
        self
    }

    pub fn with_ram(mut self, ram: MockRam) -> Self {
        self.ram_seen.lock().unwrap().memory =
            ram.regions.iter().flat_map(|(_, b)| b.clone()).collect();
        self.ram = Some(ram);
        self
    }

    pub fn ram_seen(&self) -> std::sync::Arc<std::sync::Mutex<MockRamSeen>> {
        self.ram_seen.clone()
    }

    fn log_lines(&mut self, lines: &[String]) {
        if let Some(log) = self.log.as_mut() {
            for line in lines {
                let _ = log.write_all(line.as_bytes());
            }
        }
    }

    fn register(&mut self) {
        let Some(ram) = self.ram.clone() else { return };
        self.registered = true;
        let mut start = 0;
        let lines = ram.log_instead.unwrap_or_else(|| {
            ram.regions
                .iter()
                .map(|(name, bytes)| {
                    let line = format!(
                        "[INFO] [RCHEEVOS]: Registered 0x{:04X} bytes of {name} at ${start:06X} (offset 0x000000)\n",
                        bytes.len()
                    );
                    start += bytes.len();
                    line
                })
                .collect()
        });
        self.log_lines(&lines);
    }

    fn ram_command(&mut self, line: &str) -> Option<String> {
        let ram = self.ram.clone()?;
        if let Some(rest) = line.strip_prefix("READ_CORE_RAM ") {
            let (offset, n) = rest.split_once(' ')?;
            let offset = u32::from_str_radix(offset, 16).ok()?;
            let n: usize = n.parse().ok()?;
            if !self.registered {
                self.register();
            }
            self.ram_reads += 1;
            let mut seen = self.ram_seen.lock().unwrap();
            let total = seen.memory.len();
            let reply = if offset as usize >= total || ram.refuse == Some(offset) {
                format!("READ_CORE_RAM {offset:x} -1\n")
            } else {
                let mut out = format!("READ_CORE_RAM {offset:x}");
                for i in 0..n {
                    let at = offset as usize + i;
                    let byte = seen.memory.get(at).copied();
                    if byte.is_none() {
                        seen.overruns += 1;
                    }
                    out.push_str(&format!(" {:02X}", byte.unwrap_or(0xEE)));
                }
                out.push('\n');
                out
            };
            drop(seen);
            if ram.reset_after_reads == Some(self.ram_reads) {
                self.register();
            }
            if ram.close_log_after_reads == Some(self.ram_reads) {
                self.log = None;
            }
            return Some(reply);
        }
        if let Some(rest) = line.strip_prefix("WRITE_CORE_RAM ") {
            let mut seen = self.ram_seen.lock().unwrap();
            seen.writes.push(line.to_string());
            let mut tokens = rest.split(' ');
            let offset = u32::from_str_radix(tokens.next()?, 16).ok()? as usize;
            for (i, token) in tokens.enumerate() {
                let value = u8::from_str_radix(token, 16).unwrap_or(0);
                if ram.stuck == Some((offset + i) as u32) {
                    continue;
                }
                match seen.memory.get_mut(offset + i) {
                    Some(b) => *b = value,
                    None => seen.overruns += 1,
                }
            }
        }
        None
    }

    pub fn start(mut self) -> MockHandle {
        let stderr = self.ram.is_some().then(|| {
            let (reader, writer) = std::io::pipe().unwrap();
            self.log = Some(writer);
            reader
        });
        if let Some(ram) = self.ram.clone() {
            self.log_lines(&ram.log_before);
        }
        let (cmd_reader, stdin) = std::io::pipe().unwrap();
        let (stdout, out_writer) = std::io::pipe().unwrap();
        // SAFETY: fcntl on a descriptor this test owns.
        unsafe {
            let fd = cmd_reader.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let thread = thread::spawn(move || self.run(cmd_reader, out_writer));
        MockHandle {
            stdin,
            stdout,
            stderr,
            thread,
        }
    }

    fn byte_mut(&mut self, addr: u32) -> Option<&mut u8> {
        self.descriptors.iter_mut().find_map(|(s, b)| {
            (addr >= *s && ((addr - *s) as usize) < b.len()).then(|| &mut b[(addr - *s) as usize])
        })
    }

    fn run_frame(&mut self) {
        self.frames += 1;
        let game_ticks = match self.faults.game_counter_jump_after_steps {
            Some(after) if self.steps > after => 2,
            _ => 1,
        };
        if let Some(addr) = self.faults.game_counter
            && let Some(b) = self.byte_mut(addr)
        {
            *b = b.wrapping_add(game_ticks);
        }
        if let Some(addr) = self.faults.second_counter
            && let Some(b) = self.byte_mut(addr)
        {
            *b = b.wrapping_add(1);
        }
        if self.faults.frozen_frames {
            return;
        }
        let ticks = match self.faults.frames_jump_after_steps {
            Some(after) if self.steps > after => 2,
            _ => 1,
        };
        for _ in 0..ticks {
            let lo = self.byte_mut(0x5C78).map(|b| {
                *b = b.wrapping_add(1);
                *b
            });
            if lo == Some(0)
                && let Some(hi) = self.byte_mut(0x5C79)
            {
                *hi = hi.wrapping_add(1);
            }
        }
    }

    fn read_reply(&self, addr: u32, n: u32) -> String {
        let mut out = format!("READ_CORE_MEMORY {addr:x}");
        if self.unresolved.iter().any(|&(s, e)| (s..e).contains(&addr)) {
            out.push_str(" -1 no descriptor for address\n");
            return out;
        }
        let Some((start, bytes)) = self
            .descriptors
            .iter()
            .find(|(s, b)| addr >= *s && ((addr - *s) as usize) < b.len())
        else {
            out.push_str(" -1 no descriptor for address\n");
            return out;
        };
        if self
            .faults
            .refuse_reads_after_steps
            .is_some_and(|n| self.steps > n)
        {
            out.push_str(" -1 no data for descriptor\n");
            return out;
        }
        let off = (addr - start) as usize;
        let mut take = (n as usize).min(bytes.len() - off);
        if self.faults.short_by_one && take > 1 {
            take -= 1;
        }
        for b in &bytes[off..off + take] {
            out.push_str(&format!(" {b:02X}"));
        }
        out.push('\n');
        out
    }

    fn status(&self) -> String {
        if self.faults.contentless {
            return "GET_STATUS CONTENTLESS".into();
        }
        let state = if self.paused { "PAUSED" } else { "PLAYING" };
        let system = match &self.ram {
            Some(r)
                if r.other_game_after_reads
                    .is_some_and(|n| self.ram_reads >= n) =>
            {
                "other"
            }
            Some(r) => r.system,
            None => "zx_spectrum",
        };
        format!("GET_STATUS {state} {system},frogger,crc32=5f827fbc\n")
    }

    /// Returns the number of frames run.
    fn run(mut self, mut input: PipeReader, mut out: PipeWriter) -> u64 {
        let _ = out.write_all(b"Fuse banner: starting up\nfuse: tape loaded\n");
        let mut buf = Vec::new();
        loop {
            self.pass += 1;
            let mut chunk = [0u8; 4096];
            let mut eof = false;
            loop {
                match input.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            let mut pause_pressed = false;
            let mut advance_pressed = false;
            let mut quit_pressed = false;
            let mut save_pressed = false;
            while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line[..line.len() - 1]).to_string();
                let first_ram = self.ram_reads == 0;
                let reply = match line.as_str() {
                    l if l.contains("_CORE_RAM ") => self.ram_command(l),
                    "GET_STATUS" => {
                        if self.faults.glue_noise {
                            let _ = out.write_all(b"[core] chatter without newline ");
                        }
                        Some(self.status())
                    }
                    "VERSION" => Some("1.21.0\n".into()),
                    "PAUSE_TOGGLE" => {
                        pause_pressed = true;
                        None
                    }
                    "FRAMEADVANCE" => {
                        advance_pressed = true;
                        None
                    }
                    "SAVE_STATE" => {
                        save_pressed = true;
                        None
                    }
                    "QUIT" => {
                        quit_pressed = true;
                        None
                    }
                    l if l.starts_with("READ_CORE_MEMORY ") => {
                        let mut parts = l[17..].split(' ');
                        let addr = u32::from_str_radix(parts.next().unwrap_or(""), 16);
                        let n: Result<u32, _> = parts.next().unwrap_or("").parse();
                        match (addr, n) {
                            (Ok(a), Ok(n)) => {
                                let reply = self.read_reply(a, n);
                                if let Some(t) = self.faults.read_ticker
                                    && t >= a
                                    && u64::from(t) < u64::from(a) + u64::from(n)
                                    && let Some(b) = self.byte_mut(t)
                                {
                                    *b = b.wrapping_add(1);
                                }
                                Some(reply)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(reply) = reply {
                    let _ = out.write_all(reply.as_bytes());
                }
                if first_ram && self.ram_reads == 1 {
                    let late = self.ram.as_ref().map(|r| r.log_after_first_reply.clone());
                    self.log_lines(&late.unwrap_or_default());
                }
            }
            let _ = out.flush();
            // Like RetroArch's quit hotkey: an edge, and with
            // quit_press_twice a second edge within 3 s.
            let quit_trigger = quit_pressed && !self.old_quit;
            self.old_quit = quit_pressed;
            if quit_trigger && !self.faults.ignore_quit {
                let now = std::time::Instant::now();
                let twice = self
                    .last_quit
                    .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3));
                if !self.faults.quit_press_twice || twice {
                    return self.frames;
                }
                self.last_quit = Some(now);
            }
            let pause_trigger = pause_pressed && !self.old_pause;
            let advance_trigger = advance_pressed && !self.old_advance;
            self.old_pause = pause_pressed;
            self.old_advance = advance_pressed;
            if pause_trigger {
                self.paused = !self.paused;
            }
            if advance_trigger && !self.paused {
                self.paused = true;
            }
            let step = advance_trigger && !self.faults.frame_advance_stuck;
            if self.paused && !self.paused_once {
                self.paused_once = true;
                for (address, value) in self.faults.at_pause.clone() {
                    *self.byte_mut(address).unwrap() = value;
                }
            }
            if step {
                self.steps += 1;
            }
            // Measured 2026-12-13: after a step, the save key is looked at
            // only in frames that run, and only as a new press. The state is
            // the game before that frame.
            self.stepped = self.paused && (self.stepped || step);
            if !self.stepped || step {
                if save_pressed && !self.old_save {
                    self.save_state();
                }
                self.old_save = save_pressed;
            }
            if !self.paused || step {
                self.run_frame();
            }
            if self.pass.is_multiple_of(500) {
                let _ = out.write_all(b"fuse: periodic core message\n");
            }
            if eof {
                return self.frames;
            }
            thread::sleep(Duration::from_micros(300));
        }
    }
}

//! A pretend RPCS3 GDB server, behaving as measured: packets while stopped,
//! `vCont;c` runs it, only `0x03` is heard while it runs, program memory is
//! read-only (`E03`), the heap is writable.

use std::collections::VecDeque;
use std::io::{Read, Write};

/// An RPCS3 as measured: packets while stopped, `vCont;c` runs it, only
/// `0x03` is heard while it runs.
#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) memory: Vec<(u64, Vec<u8>)>,
    pub(crate) running: bool,
    packet: Vec<u8>,
    pending: VecDeque<u8>,
    pub(crate) ignored_while_running: usize,
    /// Faults. A command starting with this text is acknowledged but never
    /// answered (a lost reply).
    pub(crate) lose_reply_to: Option<&'static str>,
    /// The reply to a stop request is not a stop.
    pub(crate) garble_stop: bool,
    /// After a write the connection is closed.
    pub(crate) close_after_write: bool,
    /// Reads answer half of what was asked.
    pub(crate) short_reads: bool,
    /// A game paused in RPCS3's own window: running as far as the stub
    /// knows, but its memory never changes.
    pub(crate) still: bool,
    closed: bool,
}

impl Fake {
    fn answer(&mut self, body: &[u8]) {
        let sum = body.iter().fold(0u8, |s, b| s.wrapping_add(*b));
        self.pending.push_back(b'$');
        self.pending.extend(body);
        self.pending.extend(format!("#{sum:02x}").bytes());
    }

    fn command(&mut self, text: &str) {
        if self.closed {
            // The connection is gone: nothing is answered.
            return;
        }
        self.pending.push_back(b'+');
        if self.lose_reply_to.is_some_and(|p| text.starts_with(p)) {
            return;
        }
        if text == "vCont;c" {
            self.running = true;
            // A game that runs changes something: its last heap byte counts.
            if !self.still {
                for (start, data) in &mut self.memory {
                    if *start >= 0x3000_0000
                        && let Some(last) = data.last_mut()
                    {
                        *last = last.wrapping_add(1);
                    }
                }
            }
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
            let found = found.map(|b| {
                if self.short_reads {
                    &b[..b.len() / 2]
                } else {
                    b
                }
            });
            match found.map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>()) {
                Some(hex) => self.answer(hex.as_bytes()),
                None => self.answer(b"E01"),
            }
        } else if let Some(rest) = text.strip_prefix('M') {
            let (place, hex) = rest.split_once(':').unwrap();
            let (at, len) = place.split_once(',').unwrap();
            let at = u64::from_str_radix(at, 16).unwrap();
            let len = usize::from_str_radix(len, 16).unwrap();
            let bytes: Vec<u8> = (0..len)
                .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                .collect();
            let target = self.memory.iter_mut().find_map(|(start, data)| {
                let from = usize::try_from(at.checked_sub(*start)?).ok()?;
                data.get_mut(from..from.checked_add(len)?)
            });
            match target {
                Some(slot) if at >= 0x3000_0000 => {
                    slot.copy_from_slice(&bytes);
                    self.answer(b"OK");
                    self.closed = self.close_after_write;
                }
                // Program code is read-only, as measured: E03.
                _ => self.answer(b"E03"),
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
            None if self.closed => Ok(0),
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
                    self.answer(if self.garble_stop { b"OK" } else { b"S05" });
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

pub(crate) fn game() -> Fake {
    let mut program = vec![0u8; 0x2_0000];
    program[..4].copy_from_slice(b"\x7fELF");
    let mut heap = vec![0u8; 0x1_0000];
    heap[16..20].copy_from_slice(&100u32.to_be_bytes());
    Fake {
        memory: vec![(0x1_0000, program), (0x3000_0000, heap)],
        ..Fake::default()
    }
}

//! A small client for the GDB remote serial protocol, for emulators that
//! offer a GDB stub (xemu and other QEMU-based ones measured so far).
//!
//! It is emulator-neutral and does only what the Cheat Finder needs: the
//! opening exchange, memory reads and writes, QEMU's physical-address mode,
//! and detach. It decides nothing: whether a write may happen is judged by
//! the existing write gate (`write.rs`), never here.
//!
//! The stream is the caller's (a Unix socket in the Finder's own folder);
//! its read timeout is what bounds a wait here.

use std::io::{ErrorKind, Read, Write};

use archivefs_memscan::BackendError;

/// How many times a packet is sent again after the stub answers `-`.
const RESENDS: usize = 3;
/// The most bytes taken from the stream at once.
const RECEIVE: usize = 64 * 1024;
/// The most bytes read while waiting for one reply, however it is framed.
const MAX_REPLY: usize = 4 * 1024 * 1024;
/// Packet size assumed until the stub states its own.
const DEFAULT_PACKET: usize = 1024;
/// The largest packet size believed from a stub.
const MAX_PACKET: usize = 1024 * 1024;

/// What is known of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    Stopped,
    /// Resumed through this connection and not reported stopped since:
    /// nothing but an interrupt may be sent (RPCS3 throws anything else away).
    Running,
    /// A stop was asked for and not confirmed. It may be running or not.
    Unknown,
}

/// A connection to a GDB stub over `S`.
pub struct GdbRemote<S> {
    stream: S,
    packet_size: usize,
    acks: bool,
    /// Whether the machine runs. After an interrupt whose reply did not
    /// come cleanly it is not known, and is never taken for stopped.
    run: Run,
    /// A request was lost, late or garbled: a reply that arrives later could
    /// be taken for the answer to the next request, so nothing is asked on
    /// this connection again. Only a resume (which asks nothing) is still
    /// sent, so the game is never left frozen.
    out_of_step: bool,
    /// Bytes received and not yet used: a reply is read in blocks, not one
    /// system call per byte.
    received: Vec<u8>,
    used: usize,
}

impl<S: Read + Write> GdbRemote<S> {
    /// Opens the exchange: acknowledges anything pending and asks what the
    /// stub supports, keeping the packet size it states.
    pub fn connect(stream: S) -> Result<Self, BackendError> {
        let mut gdb = Self {
            stream,
            packet_size: DEFAULT_PACKET,
            acks: true,
            run: Run::Stopped,
            out_of_step: false,
            received: Vec::new(),
            used: 0,
        };
        gdb.stream.write_all(b"+").map_err(transport)?;
        let reply = gdb.exchange(b"qSupported")?;
        if let Some(size) = feature(&reply, "PacketSize") {
            let size = usize::from_str_radix(size, 16)
                .map_err(|_| BackendError::Protocol(format!("packet size {size:?}")))?;
            gdb.packet_size = size.clamp(64, MAX_PACKET);
        }
        Ok(gdb)
    }

    /// The packet size in use (the stub's own, within limits).
    pub fn packet_size(&self) -> usize {
        self.packet_size
    }

    /// Asks for `bytes` of memory per packet from now on, for a stub
    /// measured to answer more than it states (RPCS3).
    pub fn set_read_size(&mut self, bytes: usize) {
        self.packet_size = bytes.saturating_mul(2).saturating_add(16).min(MAX_PACKET);
    }

    /// Why the machine is stopped (`?`). Connecting stops it; this is the
    /// stub's own word for that, returned as it was sent.
    pub fn stop_reason(&mut self) -> Result<String, BackendError> {
        let reply = self.exchange(b"?")?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    /// Whether addresses are physical (QEMU's `PhyMemMode`). A stub without
    /// it refuses.
    pub fn set_physical(&mut self, physical: bool) -> Result<(), BackendError> {
        let body = format!("Qqemu.PhyMemMode:{}", u8::from(physical));
        let reply = self.exchange(body.as_bytes())?;
        ok(&reply, "physical addresses")?;
        let now = self.exchange(b"qqemu.PhyMemMode")?;
        if now != [b'0' + u8::from(physical)] {
            return Err(BackendError::Refused(
                "the address mode did not change".into(),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn stream(&self) -> &S {
        &self.stream
    }

    #[cfg(test)]
    pub(super) fn stream_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Whether the machine may be running: it was resumed and no stop has
    /// been confirmed since (a stop that was not confirmed counts as running).
    pub fn is_running(&self) -> bool {
        self.run != Run::Stopped
    }

    /// Whether nothing more may be asked on this connection (see
    /// `out_of_step`): the session must end.
    pub fn is_out_of_step(&self) -> bool {
        self.out_of_step
    }

    /// Lets the machine run (`vCont;c`). The stub answers only when it next
    /// stops, so this waits for no reply. Measured on RPCS3, which does not
    /// implement the older `c`. Never close the connection while running:
    /// RPCS3 then accepts no usable connection again. From an unknown state
    /// the resume is really sent: a machine that is already running throws it
    /// away, one that was stopped is freed.
    pub fn resume(&mut self) -> Result<(), BackendError> {
        if self.run == Run::Running {
            return Ok(());
        }
        // A failed send leaves it unknown: it may or may not have arrived.
        if self.run == Run::Stopped {
            self.run = Run::Unknown;
        }
        self.send(b"vCont;c")?;
        self.run = Run::Running;
        Ok(())
    }

    /// Stops a running machine (the single byte `0x03`) and waits for the
    /// stop reply. If the reply is late, garbled or not a stop, the state is
    /// unknown, the connection is out of step and an error is returned; the
    /// caller must still [`resume`](Self::resume) and then end the session.
    pub fn interrupt(&mut self) -> Result<(), BackendError> {
        match self.run {
            Run::Stopped => return Ok(()),
            // Make sure it runs, so that the interrupt has something to stop.
            Run::Unknown if !self.out_of_step => self.resume()?,
            Run::Unknown => {
                return Err(BackendError::Protocol(
                    "the connection is out of step; the machine cannot be stopped safely".into(),
                ));
            }
            Run::Running => {}
        }
        if self.out_of_step {
            return Err(BackendError::Protocol(
                "the connection is out of step; the machine cannot be stopped safely".into(),
            ));
        }
        self.run = Run::Unknown;
        let outcome = (|| {
            self.stream.write_all(&[0x03]).map_err(transport)?;
            self.stream.flush().map_err(transport)?;
            self.reply()
        })();
        match outcome {
            Ok(reply) if matches!(reply.first(), Some(b'S' | b'T')) => {
                self.run = Run::Stopped;
                Ok(())
            }
            Ok(reply) => {
                self.out_of_step = true;
                Err(BackendError::Protocol(format!(
                    "the machine did not report a stop: {:?}",
                    String::from_utf8_lossy(&reply[..reply.len().min(32)])
                )))
            }
            Err(e) => {
                self.out_of_step = true;
                Err(e)
            }
        }
    }

    /// Reads exactly `len` bytes at `addr`, in as many packets as it takes.
    /// A short or refused read is an error: nothing partial is returned.
    pub fn read_memory(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, BackendError> {
        // Two hex digits per byte, with room left for framing.
        let step = (self.packet_size.saturating_sub(16) / 2).max(1);
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let want = step.min(len - out.len());
            let at = offset(addr, out.len())?;
            let reply = self.exchange(format!("m{at:x},{want:x}").as_bytes())?;
            refusal(&reply, "read")?;
            let bytes = unhex(&reply)?;
            if bytes.len() != want {
                return Err(BackendError::Protocol(format!(
                    "asked for {want} bytes at {at:#x}, got {}",
                    bytes.len()
                )));
            }
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }

    /// Writes `bytes` at `addr`, then reads them back; anything else than
    /// the bytes written is an error.
    pub fn write_memory(&mut self, addr: u64, bytes: &[u8]) -> Result<(), BackendError> {
        let step = (self.packet_size.saturating_sub(40) / 2).max(1);
        for (n, chunk) in bytes.chunks(step).enumerate() {
            let at = offset(addr, n * step)?;
            let mut body = format!("M{at:x},{:x}:", chunk.len()).into_bytes();
            for byte in chunk {
                body.extend_from_slice(format!("{byte:02x}").as_bytes());
            }
            let reply = self.exchange(&body)?;
            ok(&reply, "write")?;
        }
        if self.read_memory(addr, bytes.len())? != bytes {
            return Err(BackendError::Protocol(format!(
                "the bytes written at {addr:#x} did not read back"
            )));
        }
        Ok(())
    }

    /// Detaches (`D`, or `D;1` for a stub in multiprocess mode). The
    /// machine stays as the stub leaves it; resuming is the caller's.
    pub fn detach(mut self) -> Result<(), BackendError> {
        let reply = self.exchange(b"D")?;
        if reply == b"OK" {
            return Ok(());
        }
        let reply = self.exchange(b"D;1")?;
        ok(&reply, "detach")
    }

    /// Sends one packet and returns the body of its reply.
    fn exchange(&mut self, body: &[u8]) -> Result<Vec<u8>, BackendError> {
        if self.out_of_step {
            return Err(BackendError::Protocol(
                "the connection is out of step after an unanswered request; nothing more is asked"
                    .into(),
            ));
        }
        if self.run != Run::Stopped {
            return Err(BackendError::Refused(
                "the machine is running; it must be stopped first".into(),
            ));
        }
        let reply = self.send(body).and_then(|()| self.reply());
        if reply.is_err() {
            // A reply that comes later would answer the next request.
            self.out_of_step = true;
        }
        reply
    }

    /// Sends one packet until the stub acknowledges it.
    fn send(&mut self, body: &[u8]) -> Result<(), BackendError> {
        let mut packet = Vec::with_capacity(body.len() + 4);
        packet.push(b'$');
        packet.extend_from_slice(body);
        packet.push(b'#');
        packet.extend_from_slice(format!("{:02x}", checksum(body)).as_bytes());
        for _ in 0..=RESENDS {
            self.stream.write_all(&packet).map_err(transport)?;
            self.stream.flush().map_err(transport)?;
            if self.acks {
                match self.next_of(b"+-")? {
                    b'+' => {}
                    _ => continue,
                }
            }
            return Ok(());
        }
        Err(BackendError::Protocol(
            "the stub kept refusing the packet".into(),
        ))
    }

    /// Reads one reply packet, checks its sum and acknowledges it.
    fn reply(&mut self) -> Result<Vec<u8>, BackendError> {
        for _ in 0..=RESENDS {
            self.next_of(b"$")?;
            let mut raw = Vec::new();
            loop {
                let byte = self.byte()?;
                if byte == b'#' {
                    break;
                }
                if raw.len() >= MAX_REPLY {
                    return Err(BackendError::Protocol("the reply is too long".into()));
                }
                raw.push(byte);
            }
            let sum = [self.byte()?, self.byte()?];
            let stated = std::str::from_utf8(&sum)
                .ok()
                .and_then(|text| u8::from_str_radix(text, 16).ok());
            if stated == Some(checksum(&raw)) {
                if self.acks {
                    self.stream.write_all(b"+").map_err(transport)?;
                }
                return expand(&raw);
            }
            if !self.acks {
                break;
            }
            self.stream.write_all(b"-").map_err(transport)?;
        }
        Err(BackendError::Protocol(
            "the reply's checksum is wrong".into(),
        ))
    }

    /// Skips to the next byte that is one of `wanted` and returns it.
    fn next_of(&mut self, wanted: &[u8]) -> Result<u8, BackendError> {
        for _ in 0..MAX_REPLY {
            let byte = self.byte()?;
            if wanted.contains(&byte) {
                return Ok(byte);
            }
        }
        Err(BackendError::Protocol(
            "no reply among what was sent".into(),
        ))
    }

    fn byte(&mut self) -> Result<u8, BackendError> {
        if self.used >= self.received.len() {
            self.received.resize(RECEIVE, 0);
            self.used = 0;
            let got = match self.stream.read(&mut self.received) {
                Ok(0) => Err(BackendError::NotRunning),
                Ok(n) => Ok(n),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    Err(BackendError::Timeout)
                }
                Err(e) => Err(transport(e)),
            };
            self.received.truncate(*got.as_ref().unwrap_or(&0));
            got?;
        }
        self.used += 1;
        Ok(self.received[self.used - 1])
    }
}

fn transport(error: std::io::Error) -> BackendError {
    BackendError::Transport(error.to_string())
}

fn checksum(body: &[u8]) -> u8 {
    body.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}

fn offset(addr: u64, by: usize) -> Result<u64, BackendError> {
    u64::try_from(by)
        .ok()
        .and_then(|by| addr.checked_add(by))
        .ok_or_else(|| BackendError::Refused("the address is out of range".into()))
}

/// The value of `name=value` among a `qSupported` reply's features.
fn feature<'a>(reply: &'a [u8], name: &str) -> Option<&'a str> {
    std::str::from_utf8(reply)
        .ok()?
        .split(';')
        .find_map(|item| item.strip_prefix(name)?.strip_prefix('='))
}

/// An `Exx` reply (or an empty one: not supported) as a refusal.
fn refusal(reply: &[u8], what: &str) -> Result<(), BackendError> {
    if reply.is_empty() {
        return Err(BackendError::Refused(format!(
            "{what} is not supported by this emulator"
        )));
    }
    if reply.len() == 3 && reply[0] == b'E' && reply[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(BackendError::Refused(format!(
            "{what} failed (error {})",
            String::from_utf8_lossy(&reply[1..])
        )));
    }
    Ok(())
}

fn ok(reply: &[u8], what: &str) -> Result<(), BackendError> {
    refusal(reply, what)?;
    if reply == b"OK" {
        return Ok(());
    }
    Err(BackendError::Protocol(format!(
        "{what}: unexpected reply {:?}",
        String::from_utf8_lossy(&reply[..reply.len().min(32)])
    )))
}

fn unhex(text: &[u8]) -> Result<Vec<u8>, BackendError> {
    let bad = || BackendError::Protocol("the reply is not hex bytes".into());
    if !text.len().is_multiple_of(2) {
        return Err(bad());
    }
    text.chunks(2)
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(bad)
        })
        .collect()
}

/// Undoes the protocol's escaping (`}` then the byte xor 0x20) and its
/// run-length form (`*` then a count byte: repeat the byte before it).
fn expand(raw: &[u8]) -> Result<Vec<u8>, BackendError> {
    let bad = |why: &str| BackendError::Protocol(format!("the reply is malformed ({why})"));
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'}' => out.push(bytes.next().ok_or_else(|| bad("escape"))? ^ 0x20),
            b'*' => {
                let count = bytes.next().ok_or_else(|| bad("repeat"))?;
                let last = *out.last().ok_or_else(|| bad("repeat"))?;
                let times = usize::from(count.checked_sub(29).ok_or_else(|| bad("repeat"))?);
                if out.len() + times > MAX_REPLY {
                    return Err(bad("too long"));
                }
                out.extend(std::iter::repeat_n(last, times));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;

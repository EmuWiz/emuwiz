//! The Cheat Finder's view of a PlayStation 3 game running in RPCS3. Memory
//! is read and, for a checked change, written through RPCS3's own GDB
//! server; whether a change may happen is judged by the write gate
//! ([`super::rpcs3_work`]), never here. Measured on RPCS3 0.0.42 with a real
//! game, 2026-12-13.
//!
//! RPCS3 stops the game when the connection opens, `vCont;c` lets it run and
//! the byte `0x03` stops it again (3 to 15 ms). Memory is only answered
//! while stopped, so a read of a running game stops it for that read. There
//! is no frame number and no frame step, and the server serves one
//! connection per run.
//!
//! Which parts of memory exist changes as a game loads, so the map is found
//! by asking: one byte every 64 KiB, the console's smallest mapping.

use std::io::{Read, Write};
use std::time::Instant;

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Capabilities, CapabilityStatus,
    ContentIdentity, FrameCount, MemoryBackend, MemoryDomain, MemoryKind, Provenance, ReadReply,
    Region, RegionId, Writability,
};

use super::gdb_remote::GdbRemote;

/// Where a game's memory can be: the program and its data, the heap, and the
/// threads' stacks. Video memory is not searched.
pub const SEARCHED: [(u64, u64); 3] = [
    (0x0001_0000, 0x1000_0000),
    (0x3000_0000, 0x5000_0000),
    (0xD000_0000, 0xE000_0000),
];
/// The console's smallest memory mapping.
const GRAIN: u64 = 0x1_0000;
/// What [`Rpcs3Backend::moves`] compares, per place.
const MOVE_SAMPLE: usize = 4096;
/// How long the game runs between the two samples.
const MOVE_GAP: std::time::Duration = std::time::Duration::from_millis(250);
/// A page: a mapping can end at any of these.
const PAGE: u64 = 0x1000;
/// The most memory believed: the console has 256 MiB of main memory.
const MAX_MAPPED: u64 = 320 * 1024 * 1024;
/// Memory asked for in one packet. RPCS3 states a 4.6 KiB packet but was
/// measured answering 64 KiB, which spares most of the round trips.
const PACKET_READ: usize = 64 * 1024;
/// The most one read returns.
pub const MAX_READ: usize = 1024 * 1024;
/// Where a PS3 program is loaded, and how it begins.
/// The longest the game may be stopped for one look at its program.
const LOOK_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);
const PROGRAM_BASE: u64 = 0x0001_0000;
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";

/// Shown with every search on this backend.
pub const FRAME_NOTE: &str = "RPCS3 does not report frames and cannot step one frame at a time, \
                              so searches compare the game between one stop and the next";

/// A running RPCS3, reached over its GDB server.
impl<S: Read + Write> Rpcs3Backend<S> {
    /// The debugger gave an answer out of step: nothing more can be trusted.
    pub fn out_of_step(&self) -> bool {
        self.gdb.is_out_of_step()
    }
}

pub struct Rpcs3Backend<S: Read + Write> {
    gdb: GdbRemote<S>,
    /// The title id of the game the session started (for example
    /// `NPEB00526`). The session boots exactly that program.
    title_id: String,
    regions: Vec<Region>,
    capabilities: Capabilities,
    /// The start of the game's program as first seen: proof, before every
    /// change, that the machine still holds the game that was started.
    program: Option<Vec<u8>>,
}

/// How much of the program's start identifies it (the ELF and program headers).
const PROGRAM_PROOF: usize = 0x100;

/// Why a change did not end cleanly.
#[derive(Debug, PartialEq, Eq)]
pub enum ChangeError {
    /// The machine no longer holds the game that was started.
    OtherGame(String),
    /// RPCS3 refused cleanly (for example read-only memory) and the bytes
    /// there are what they were: nothing changed.
    Refused(String),
    /// RPCS3 did not take the change as expected, or did not run again. The
    /// change may or may not have landed. `before` is what was there before,
    /// when it was read: the caller keeps and shows it so it can be put back.
    Answer {
        why: String,
        before: Option<Vec<u8>>,
    },
}

impl ChangeError {
    fn answer(why: impl Into<String>, before: Option<Vec<u8>>) -> Self {
        Self::Answer {
            why: why.into(),
            before,
        }
    }
}

impl<S: Read + Write> Rpcs3Backend<S> {
    pub fn new(mut gdb: GdbRemote<S>, title_id: &str) -> Self {
        gdb.set_read_size(PACKET_READ);
        Self {
            gdb,
            title_id: title_id.to_string(),
            regions: Vec::new(),
            capabilities: Capabilities::untested(),
            program: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn stream_mut(&mut self) -> &mut S {
        self.gdb.stream_mut()
    }

    /// Pretends another program was recorded (a test of the wrong-game path).
    #[cfg(test)]
    pub(crate) fn pretend_other_program(&mut self) {
        if let Some(p) = self.program.as_mut() {
            p[8] ^= 0xff;
        }
    }

    /// Swaps the connection (a test pretends another machine answers).
    #[cfg(test)]
    pub(crate) fn replace_connection(&mut self, stream: S) {
        self.gdb = GdbRemote::connect(stream).expect("a pretend RPCS3 answers");
    }

    /// Tells the game to run, whatever is known of its state, and ignores a
    /// failure (the caller is closing, or the connection is already gone).
    /// Used before the session lets go of the connection, so that a game is
    /// never left stopped behind it.
    pub fn let_run(&mut self) {
        if !self.gdb.is_running() {
            let _ = self.gdb.resume();
        }
    }

    /// Remembers the program's start, once a game is loaded; later changes
    /// are refused unless it is unchanged.
    pub fn remember_program(&mut self) -> Result<(), BackendError> {
        if self.program.is_some() {
            return Ok(());
        }
        let proof = self.stopped(|this| {
            this.check_loaded()?;
            this.gdb.read_memory(PROGRAM_BASE, PROGRAM_PROOF)
        })?;
        self.program = Some(proof);
        Ok(())
    }

    /// Whether the game now running is the one first seen. Stops a running
    /// game for the look and lets it run again.
    ///
    /// The whole look is limited to [`LOOK_LIMIT`]: a look that took longer
    /// is reported (the game has been told to run again by then).
    pub fn confirm_program(&mut self) -> Result<(), ChangeError> {
        let began = Instant::now();
        let answer = match self.stopped(|this| Ok(this.holds_game())) {
            Ok(answer) => answer,
            Err(e) => return Err(ChangeError::answer(e.to_string(), None)),
        };
        if began.elapsed() > LOOK_LIMIT {
            return Err(ChangeError::answer(
                format!("the look at the game took {:?}", began.elapsed()),
                None,
            ));
        }
        answer
    }

    /// Whether a game is loaded and is the one first seen.
    pub fn holds_game(&mut self) -> Result<(), ChangeError> {
        let Some(expected) = self.program.clone() else {
            return Err(ChangeError::OtherGame("no game was recorded".into()));
        };
        match self.gdb.read_memory(PROGRAM_BASE, PROGRAM_PROOF) {
            Ok(now) if now == expected => Ok(()),
            Ok(_) => Err(ChangeError::OtherGame("the game's program changed".into())),
            Err(BackendError::Refused(_)) => {
                Err(ChangeError::OtherGame("the game's program is gone".into()))
            }
            Err(other) => Err(ChangeError::answer(other.to_string(), None)),
        }
    }

    /// Changes `bytes` at `address` in the game, stopping it for the change
    /// and leaving it running or stopped as it was found. Returns the bytes
    /// that were there. The game is checked first, and the new bytes are
    /// read back. Nothing is started after `deadline`. If the game cannot be
    /// stopped, or does not run again, it is told to run and the error says
    /// so; the caller ends the session.
    pub fn change(
        &mut self,
        address: u64,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>, ChangeError> {
        let ran = self.gdb.is_running();
        if let Err(e) = self.gdb.interrupt() {
            let said = match self.gdb.resume() {
                Ok(()) => "it was told to run again".to_string(),
                Err(r) => format!("it could not be told to run again ({r}); its state is unknown"),
            };
            return Err(ChangeError::answer(
                format!("RPCS3 did not stop for the change ({e}); {said}"),
                None,
            ));
        }
        let done = self.change_stopped(address, bytes, deadline);
        if ran && let Err(e) = self.gdb.resume() {
            return Err(match done {
                Ok(before) => ChangeError::answer(
                    format!("the change was made but RPCS3 did not run again ({e})"),
                    Some(before),
                ),
                Err(ChangeError::Answer { why, before }) => ChangeError::answer(
                    format!("{why}; RPCS3 also did not run again ({e})"),
                    before,
                ),
                // Refused or another game: nothing changed, but the game is
                // not known to run, which the caller must hear.
                Err(other) => ChangeError::answer(
                    format!("{other:?}; and RPCS3 did not run again ({e}); its state is unknown"),
                    None,
                ),
            });
        }
        done
    }

    fn change_stopped(
        &mut self,
        address: u64,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>, ChangeError> {
        let late = || Instant::now() > deadline;
        self.holds_game()?;
        let before = self
            .gdb
            .read_memory(address, bytes.len())
            .map_err(|e| ChangeError::answer(e.to_string(), None))?;
        if late() {
            return Err(ChangeError::Refused(
                "the change took too long to start; nothing was changed".into(),
            ));
        }
        // Writes, then reads the bytes back and refuses anything else.
        if let Err(e) = self.gdb.write_memory(address, bytes) {
            let now = if self.gdb.is_out_of_step() {
                None
            } else {
                self.gdb.read_memory(address, bytes.len()).ok()
            };
            if matches!(e, BackendError::Refused(_)) && now.as_deref() == Some(&before[..]) {
                return Err(ChangeError::Refused(e.to_string()));
            }
            return Err(ChangeError::answer(
                format!(
                    "{e}{}",
                    match now.as_deref() {
                        Some(n) if n == bytes => "; the new bytes are in place",
                        Some(n) if n == &before[..] =>
                            "; the write was ignored, the old bytes are still there",
                        Some(_) => "; the bytes there are neither the old nor the new ones",
                        None => "; what is there now could not be read",
                    }
                ),
                Some(before),
            ));
        }
        Ok(before)
    }

    /// Whether the game moves on between two stops [`MOVE_GAP`] apart: some
    /// of its memory (the first [`MOVE_SAMPLE`] bytes of up to eight places,
    /// stacks and heap included) is different the second time. A game
    /// paused in RPCS3's own window cannot be told apart from a running one
    /// by the debugger, but its memory does not change. A game that changes
    /// nothing at all for a moment also reads as "not moving", so a no answer
    /// is a warning, never proof.
    pub fn moves(&mut self) -> Result<bool, BackendError> {
        let places: Vec<u64> = self
            .regions
            .iter()
            .map(|r| r.start)
            .chain(
                self.regions
                    .iter()
                    .filter(|r| r.len > 2 * MOVE_SAMPLE as u64)
                    .map(|r| r.start + r.len - MOVE_SAMPLE as u64),
            )
            .take(8)
            .collect();
        let take = |this: &mut Self| {
            this.stopped(|t| {
                places
                    .iter()
                    .map(|at| t.gdb.read_memory(*at, MOVE_SAMPLE))
                    .collect::<Result<Vec<_>, _>>()
            })
        };
        let first = take(self)?;
        std::thread::sleep(MOVE_GAP);
        let second = take(self)?;
        Ok(first != second)
    }

    /// Runs `with` on the stopped game and leaves it as it was found. If the
    /// game cannot be stopped it is told to run again before the error is
    /// returned.
    fn stopped<T>(
        &mut self,
        with: impl FnOnce(&mut Self) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let ran = self.gdb.is_running();
        if let Err(e) = self.gdb.interrupt() {
            if ran {
                let _ = self.gdb.resume();
            }
            return Err(e);
        }
        // A panic in the look must not leave the game stopped: it is told to
        // run (only if this look stopped it) and the panic goes on.
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with(self)));
        let out = match out {
            Ok(out) => out,
            Err(panic) => {
                if ran {
                    let _ = self.gdb.resume();
                }
                std::panic::resume_unwind(panic);
            }
        };
        if ran {
            self.gdb.resume()?;
        }
        out
    }

    /// Whether the byte at `addr` exists now.
    fn mapped(&mut self, addr: u64) -> Result<bool, BackendError> {
        match self.gdb.read_memory(addr, 1) {
            Ok(_) => Ok(true),
            Err(BackendError::Refused(_)) => Ok(false),
            Err(other) => Err(other),
        }
    }

    /// The parts of the searched ranges that exist now.
    fn map(&mut self) -> Result<Vec<Region>, BackendError> {
        let mut spans: Vec<(u64, u64)> = Vec::new();
        let mut total = 0u64;
        for (low, high) in SEARCHED {
            let mut at = low;
            // The last block found mapped, while the next one is not known yet.
            let mut last: Option<u64> = None;
            while at <= high {
                let here = at < high && self.mapped(at)?;
                if here {
                    match spans.last_mut() {
                        Some((start, len)) if *start + *len == at => *len += GRAIN,
                        _ => spans.push((at, GRAIN)),
                    }
                    total += GRAIN;
                    if total > MAX_MAPPED {
                        return Err(BackendError::Protocol(
                            "RPCS3 reports more memory than the console has".into(),
                        ));
                    }
                    last = Some(at);
                } else if let Some(block) = last.take() {
                    // The span ended in that block, and a mapping can end
                    // inside a block (measured: a stack ended 0x1000 bytes
                    // into one): keep only the pages that exist.
                    let mut pages = 1u64;
                    while pages < GRAIN / PAGE && self.mapped(block + pages * PAGE)? {
                        pages += 1;
                    }
                    if let Some((_, len)) = spans.last_mut() {
                        let cut = GRAIN - pages * PAGE;
                        *len -= cut;
                        total -= cut;
                    }
                }
                at += GRAIN;
            }
        }
        Ok(spans
            .into_iter()
            .zip(0..)
            .map(|((start, len), id)| Region {
                id: RegionId(id),
                start,
                len,
                domain: Attr::new(MemoryDomain::SystemRam, Provenance::Measured),
                bank: Attr::new(BankIdentity::Fixed, Provenance::Measured),
                kind: Attr::new(MemoryKind::Ram, Provenance::Measured),
                byte_order: Attr::new(ByteOrder::Big, Provenance::Source),
                writable: Attr::new(Writability::Unknown, Provenance::NotReported),
                block_size: Some(MAX_READ as u64),
            })
            .collect())
    }

    fn content(&self) -> ContentIdentity {
        ContentIdentity {
            content_name: self.title_id.clone(),
            content_crc32: None,
        }
    }

    /// A program must be loaded where a PS3 program lives.
    fn check_loaded(&mut self) -> Result<(), BackendError> {
        match self.gdb.read_memory(PROGRAM_BASE, ELF_MAGIC.len()) {
            Ok(bytes) if bytes == ELF_MAGIC => Ok(()),
            Ok(_) | Err(BackendError::Refused(_)) => Err(BackendError::Refused(
                "no game is loaded in RPCS3 yet".into(),
            )),
            Err(other) => Err(other),
        }
    }
}

impl<S: Read + Write> Drop for Rpcs3Backend<S> {
    /// However the session ends, the game is told to run before the
    /// connection closes: a game left stopped behind a closed connection
    /// stays frozen.
    fn drop(&mut self) {
        self.let_run();
    }
}

impl<S: Read + Write> MemoryBackend for Rpcs3Backend<S> {
    /// Checks a game is loaded and finds which memory exists now. A game
    /// still loading has less of it: probe again once it is in play.
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.regions = self.stopped(|this| {
            this.check_loaded()?;
            this.map()
        })?;
        self.remember_program()?;
        self.capabilities.scan = CapabilityStatus::Measured;
        self.capabilities.pause = CapabilityStatus::Measured;
        self.capabilities.frame_advance = CapabilityStatus::Unsupported;
        self.capabilities.freeze = CapabilityStatus::Unsupported;
        Ok(BackendReport {
            frontend: "RPCS3".into(),
            frontend_version: None,
            core: "rpcs3".into(),
            system_label: Some(format!("PlayStation 3: {}", self.title_id)),
            identity: self.content(),
        })
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.stopped(|this| match this.program {
            // Once a program was recorded, it must still be the one.
            Some(_) => this
                .holds_game()
                .map_err(|e| BackendError::Refused(format!("{e:?}"))),
            None => this.check_loaded(),
        })?;
        Ok(self.content())
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let left = self
            .regions
            .iter()
            .find(|r| addr >= r.start && addr - r.start < r.len)
            .map(|r| r.len - (addr - r.start))
            .ok_or_else(|| {
                BackendError::Refused("the address is not in the game's memory".into())
            })?;
        let len = max_len
            .min(MAX_READ)
            .min(usize::try_from(left).unwrap_or(MAX_READ));
        Ok(ReadReply {
            echoed_addr: addr,
            bytes: self.stopped(|this| this.gdb.read_memory(addr, len))?,
        })
    }

    /// Not known: RPCS3 reports none.
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(!self.gdb.is_running())
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        self.gdb.interrupt()
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.gdb.resume()
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Refused(FRAME_NOTE.into()))
    }
}

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

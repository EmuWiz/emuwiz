//! The Cheat Finder's view of a PlayStation 3 game running in RPCS3: search
//! only. Memory is read through RPCS3's own GDB server; nothing here writes
//! guest memory. Measured on RPCS3 0.0.42 with a real game, 2026-12-13.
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
/// The most memory believed: the console has 256 MiB of main memory.
const MAX_MAPPED: u64 = 320 * 1024 * 1024;
/// Memory asked for in one packet. RPCS3 states a 4.6 KiB packet but was
/// measured answering 64 KiB, which spares most of the round trips.
const PACKET_READ: usize = 64 * 1024;
/// The most one read returns.
pub const MAX_READ: usize = 1024 * 1024;
/// Where a PS3 program is loaded, and how it begins.
const PROGRAM_BASE: u64 = 0x0001_0000;
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";

/// Shown with every search on this backend.
pub const FRAME_NOTE: &str = "RPCS3 does not report frames and cannot step one frame at a time, \
                              so searches compare the game between one stop and the next";

/// A running RPCS3, reached over its GDB server.
pub struct Rpcs3Backend<S: Read + Write> {
    gdb: GdbRemote<S>,
    /// The title id of the game the session started (for example
    /// `NPEB00526`). The session boots exactly that program.
    title_id: String,
    regions: Vec<Region>,
    capabilities: Capabilities,
}

impl<S: Read + Write> Rpcs3Backend<S> {
    pub fn new(mut gdb: GdbRemote<S>, title_id: &str) -> Self {
        gdb.set_read_size(PACKET_READ);
        Self {
            gdb,
            title_id: title_id.to_string(),
            regions: Vec::new(),
            capabilities: Capabilities::untested(),
        }
    }

    /// Runs `with` on the stopped game and leaves it as it was found.
    fn stopped<T>(
        &mut self,
        with: impl FnOnce(&mut Self) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let ran = self.gdb.is_running();
        self.gdb.interrupt()?;
        let out = with(self);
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
            while at < high {
                if self.mapped(at)? {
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

impl<S: Read + Write> MemoryBackend for Rpcs3Backend<S> {
    /// Checks a game is loaded and finds which memory exists now. A game
    /// still loading has less of it: probe again once it is in play.
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.regions = self.stopped(|this| {
            this.check_loaded()?;
            this.map()
        })?;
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
        self.stopped(Self::check_loaded)?;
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
mod tests;

//! All eight RAM banks of a Spectrum 128K for a search (read only).
//!
//! RetroArch shows three 16 KiB windows of RAM; the other five banks are only
//! in a saved state ([`crate::cheat_finder::banked`]). While the game is
//! paused, ONE scratch state holds every bank at the same moment, so a search
//! reads that instead of the windows piece by piece (Fuse publishes 2 KiB at
//! a time, one answer per frame).
//!
//! - The windows are proved once, when the session starts: each is compared,
//!   whole, with its bank in a state of the same paused moment. The bank at
//!   0xC000 is the one the game file itself had paged in; a file that does
//!   not say, or a window that differs, leaves the search on the windows.
//! - A state is the game one frame before the moment it is paused at now.
//! - A state serves reads only for the paused moment it was taken in: the
//!   frame count it was taken at must still be the current one, and any use
//!   of the link by others (a write, a state load) drops it.
//! - Banks without a window get addresses above the machine's own
//!   ([`banked::HIDDEN_BASE`]). They are searched, never written here: the
//!   write allowlist ends at 0xFFFF.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::{
    Attr, BackendError, BankIdentity, ByteOrder, MemoryDomain, MemoryKind, Provenance, Region,
    RegionId,
};

use super::backend::RetroArchStdinBackend;
use super::protocol::{MemoryReply, Request};
use crate::cheat_finder::banked::{self, BANK_LEN, Snapshot};

/// How long one state may take to appear whole (measured: 0.01 to 0.15 s).
const STATE_WAIT: Duration = Duration::from_secs(3);
const STATE_POLL: Duration = Duration::from_millis(5);
/// Fuse publishes its memory in 2 KiB pieces; a read stops at each.
const PIECE: u32 = 0x800;

#[derive(Debug)]
pub(super) struct Banks {
    path: PathBuf,
    /// The bank behind 0xC000.
    high: u8,
    /// The state of the current paused moment, with its frame count.
    taken: Option<((u32, u64), Snapshot)>,
}

impl Banks {
    pub(super) fn forget(&mut self) {
        self.taken = None;
    }

    /// The bank and offset behind an address: a window, or a hidden bank.
    fn place(&self, address: u64) -> Option<(usize, usize)> {
        let offset = (address & 0x3FFF) as usize;
        match address {
            0x4000..=0x7FFF => Some((5, offset)),
            0x8000..=0xBFFF => Some((2, offset)),
            0xC000..=0xFFFF => Some((self.high.into(), offset)),
            _ => banked::hidden_bank(address)
                .filter(|b| ![5, 2, self.high].contains(b))
                .map(|b| (b.into(), offset)),
        }
    }
}

impl RetroArchStdinBackend {
    /// Proves the windows and adds the other five banks to the search.
    /// `path` is this session's own slot file. The game is paused after it.
    pub(crate) fn enable_banks(
        &mut self,
        path: PathBuf,
        high: u8,
    ) -> Result<Vec<Region>, BackendError> {
        use archivefs_memscan::MemoryBackend as _;
        self.pause()?;
        self.frame_advance()?;
        // The state below holds exactly this moment.
        let mut windows = Vec::new();
        for (window, bank) in [(0x4000u32, 5u8), (0x8000, 2), (0xC000, high)] {
            let mut live = Vec::with_capacity(BANK_LEN);
            while live.len() < BANK_LEN {
                let at = window + live.len() as u32;
                match self.raw_read(at.into(), PIECE)? {
                    MemoryReply::Bytes { bytes, .. } if bytes.len() == PIECE as usize => {
                        live.extend(bytes);
                    }
                    _ => {
                        return Err(BackendError::Protocol(format!(
                            "the memory at {at:#x} could not be read whole"
                        )));
                    }
                }
            }
            windows.push((window, bank, live));
        }
        let snapshot = self.save_on_next_frame(&path)?;
        for (window, bank, live) in windows {
            if live != snapshot.banks[usize::from(bank)] {
                return Err(BackendError::Refused(format!(
                    "the memory at {window:#x} is not RAM bank {bank}"
                )));
            }
        }
        let taken = self.paused_moment().map(|now| (now, snapshot));
        self.set_banks(Banks { path, high, taken });
        let label = |v| Attr::new(v, Provenance::VerifiedProfile);
        Ok((0..banked::BANKS as u8)
            .filter(|b| ![5, 2, high].contains(b))
            .map(|b| {
                let mut r =
                    Region::unknown(RegionId(0), banked::hidden_address(b, 0), BANK_LEN as u64);
                r.domain = Attr::new(MemoryDomain::SystemRam, Provenance::VerifiedProfile);
                r.kind = Attr::new(MemoryKind::Ram, Provenance::VerifiedProfile);
                r.byte_order = Attr::new(ByteOrder::Little, Provenance::VerifiedProfile);
                r.bank = label(BankIdentity::Banked {
                    selector_known: true,
                    bank: Some(b.into()),
                });
                r
            })
            .collect())
    }

    /// Takes the state of this paused moment, unless it is already here. A
    /// search asks for the frame count before it reads anything, so this
    /// runs first and the whole search is one moment.
    ///
    /// Costs two frames of the game (measured on RetroArch 1.21.0,
    /// 2026-12-13): after a `FRAMEADVANCE` it looks at `SAVE_STATE` only in a
    /// frame that runs, and only as a new key press, so a frame without it
    /// goes before. Both frames are counted.
    pub(super) fn take_banks(&mut self) -> Result<(), BackendError> {
        use archivefs_memscan::MemoryBackend as _;
        let Some(moment) = self.paused_moment() else {
            return Ok(());
        };
        let Some(banks) = self.banks_mut() else {
            return Ok(());
        };
        if banks.taken.as_ref().is_some_and(|(at, _)| *at == moment) {
            return Ok(());
        }
        banks.taken = None;
        let path = banks.path.clone();
        self.frame_advance()?;
        let snapshot = self.save_on_next_frame(&path)?;
        let taken = self.paused_moment().map(|now| (now, snapshot));
        if let Some(banks) = self.banks_mut() {
            banks.taken = taken;
        }
        Ok(())
    }

    /// Runs one frame and saves the game as it was before that frame, to the
    /// session's own slot file. The old file is removed first, so what is
    /// read is this save.
    fn save_on_next_frame(&mut self, path: &Path) -> Result<Snapshot, BackendError> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_file() => {
                fs::remove_file(path).map_err(|e| refused(e.to_string()))?;
            }
            Ok(_) => return Err(refused("the slot path is not a plain file".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(refused(e.to_string())),
        }
        self.uncounted_step(&[
            Request::FrameAdvance,
            Request::SaveState,
            Request::GetStatus,
        ])?;
        arrived(path)
    }

    /// Bytes of RAM from the state of this paused moment. `Ok(None)`: not a
    /// place this serves now (ROM, or a window while the game may be
    /// running), so the caller reads it live.
    pub(super) fn banked_read(
        &mut self,
        address: u64,
        max_len: usize,
    ) -> Result<Option<Vec<u8>>, BackendError> {
        let moment = self.paused_moment();
        let Some(banks) = self.banks_mut() else {
            return Ok(None);
        };
        let Some((bank, offset)) = banks.place(address) else {
            return Ok(None);
        };
        let Some(moment) = moment else {
            if address < banked::HIDDEN_BASE {
                return Ok(None);
            }
            return Err(BackendError::Refused(
                "pause the game first: this RAM bank can be read only while it is paused".into(),
            ));
        };
        if banks.taken.as_ref().is_none_or(|(at, _)| *at != moment) {
            self.take_banks()?;
        }
        Ok(self
            .banks_mut()
            .and_then(|b| b.taken.as_ref())
            .map(|(_, s)| {
                let end = (offset + max_len).min(BANK_LEN);
                s.banks[bank][offset..end].to_vec()
            }))
    }
}

/// The state RetroArch is writing to `path`, once it is whole: when every
/// bank of it parses.
fn arrived(path: &Path) -> Result<Snapshot, BackendError> {
    let deadline = Instant::now() + STATE_WAIT;
    loop {
        std::thread::sleep(STATE_POLL);
        let whole = fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_type().is_file() && m.len() <= banked::MAX_STATE as u64)
            .and_then(|_| fs::read(path).ok())
            .map(|bytes| banked::parse(&bytes));
        match whole {
            Some(Ok(snapshot)) => return Ok(snapshot),
            _ if Instant::now() < deadline => {}
            Some(Err(why)) => return Err(refused(why.0)),
            None => {
                return Err(refused(
                    "RetroArch did not save the state; try the search again".into(),
                ));
            }
        }
    }
}

fn refused(why: String) -> BackendError {
    BackendError::Refused(format!("the RAM banks: {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bank_is_reached_by_exactly_one_address() {
        let banks = Banks {
            path: PathBuf::new(),
            high: 6,
            taken: None,
        };
        assert_eq!(banks.place(0x3FFF), None, "ROM is read live");
        assert_eq!(banks.place(0x4001), Some((5, 1)));
        assert_eq!(banks.place(0xBFFF), Some((2, 0x3FFF)));
        assert_eq!(banks.place(0xC000), Some((6, 0)));
        for b in 0..8u8 {
            let hidden = banks.place(banked::hidden_address(b, 7));
            let windowed = [5, 2, 6].contains(&b);
            assert_eq!(hidden, (!windowed).then_some((b.into(), 7)), "bank {b}");
        }
    }
}

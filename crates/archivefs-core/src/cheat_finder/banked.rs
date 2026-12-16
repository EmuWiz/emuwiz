//! CALIBURN: bank-aware memory for the ZX Spectrum 128K on the Fuse core.
//! The pure part (no I/O, no process, no clock).
//!
//! Measured on RetroArch 1.21.0 with Fuse and three real 128K games (ledger
//! `2026-12-01-excalibur-phase4/caliburn/FINDINGS.md` §2):
//!
//! - Fuse publishes four fixed 16 KiB descriptors (0x0000 ROM, 0x4000,
//!   0x8000, 0xC000) and no SYSTEM_RAM. 0x4000 is always physical bank 5 and
//!   0x8000 bank 2. **0xC000 is the bank that was paged in when the content
//!   loaded, not the CPU's current one**: with bank 0 paged by the game, the
//!   window still equals bank 6 byte for byte, and a write there changes
//!   exactly one byte of bank 6. So a window is a physical bank, identified
//!   once per session, by exact comparison.
//! - A RetroArch savestate of Fuse is `RASTATE` (optionally RZIP-compressed)
//!   holding the core's SZX snapshot: all eight RAM banks (`RAMP`) and the
//!   live paging byte 0x7FFD (`SPCR`). Taken while paused (~0.14 s).
//! - A paused state patch (one byte of one bank changed in the SZX, loaded
//!   back, saved again) changed exactly that byte of all 128 KiB.
//!
//! What this allows, and nothing more:
//! - Search: every bank, from paused states, with the bank's identity.
//! - Live writes and freezes: only into a bank that has a window (5, 2 and
//!   the load-time bank), at that window's address.
//! - One-time changes in any other bank: a paused state patch, confirmed by
//!   saving again and finding exactly the patched bytes changed. Labelled
//!   experimental; never a freeze.

use std::io::Read as _;

use sha2::{Digest, Sha256};

/// One 16 KiB RAM bank.
pub const BANK_LEN: usize = 0x4000;
/// The 128K machine's RAM banks.
pub const BANKS: usize = 8;
/// The largest state accepted, compressed or not.
pub const MAX_STATE: usize = 4 << 20;
/// SZX machine id of the Spectrum 128K.
pub const SZX_128K: u8 = 2;

/// SHA-256 of the two 16 KiB ROMs of the Spectrum 128K, as Fuse pages them at
/// 0x0000 (ROM 0, the 128 editor; ROM 1, 48 BASIC). Measured live. The +2
/// ROM 1 (`ae6d95f1…`) has the same 16 bytes at 0x3868 as 128K ROM 1, so
/// only the whole ROM tells them apart; +2A/+3 differ (`6d6ccab2…`).
pub const ROM_128K: [&str; 2] = [
    "3ba308f23b9471d13d9ba30c23030059a9ce5d4b317b85b86274b132651d1425",
    "8d93c3342321e9d1e51d60afcd7d15f6a7afd978c231b43435a7c0757c60b9a3",
];

/// The machine addresses of the three RAM windows, in order.
pub const WINDOWS: [u16; 3] = [0x4000, 0x8000, 0xC000];

/// Where banks without a window are numbered for a search: above the
/// machine's own 64 KiB, bank by bank. Not a machine address.
pub const HIDDEN_BASE: u64 = 0x1_0000;

/// The search address of a byte in a bank that has no window.
pub const fn hidden_address(bank: u8, offset: u16) -> u64 {
    HIDDEN_BASE + bank as u64 * BANK_LEN as u64 + offset as u64
}

/// The bank a search address above the machine's own belongs to.
pub fn hidden_bank(address: u64) -> Option<u8> {
    let bank = address.checked_sub(HIDDEN_BASE)? / BANK_LEN as u64;
    (bank < BANKS as u64).then_some(bank as u8)
}

/// For people: the bank behind such an address.
pub fn hidden_name(address: u64) -> Option<&'static str> {
    const NAMES: [&str; BANKS] = [
        "RAM bank 0",
        "RAM bank 1",
        "RAM bank 2",
        "RAM bank 3",
        "RAM bank 4",
        "RAM bank 5",
        "RAM bank 6",
        "RAM bank 7",
    ];
    hidden_bank(address).map(|b| NAMES[usize::from(b)])
}

/// Why something was refused. Every refusal changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

fn no<T>(why: &str) -> Result<T, Refused> {
    Err(Refused(why.to_string()))
}

/// What a Fuse 128K state holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub machine: u8,
    /// The last value written to port 0x7FFD.
    pub paging: u8,
    pub banks: [Vec<u8>; BANKS],
}

impl Snapshot {
    /// The bank the CPU has paged in at 0xC000 now.
    pub fn cpu_bank(&self) -> u8 {
        self.paging & 7
    }
}

/// Undoes RetroArch's RZIP (`#RZIPv\x01#`, chunk size, total size, then
/// zlib chunks with their lengths). A file without the header is returned as
/// it is. Bounded by [`MAX_STATE`].
pub fn unrzip(file: &[u8]) -> Result<Vec<u8>, Refused> {
    const MAGIC: &[u8; 8] = b"#RZIPv\x01#";
    if file.len() > MAX_STATE {
        return no("the state is too large");
    }
    if !file.starts_with(MAGIC) {
        return Ok(file.to_vec());
    }
    let u32_at = |i: usize| {
        file.get(i..i + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let total = match file.get(12..20) {
        Some(b) => u64::from_le_bytes(b.try_into().unwrap()),
        None => return no("the compressed state is cut short"),
    };
    if total > MAX_STATE as u64 {
        return no("the state is too large");
    }
    let mut out = Vec::with_capacity(total as usize);
    let mut at = 20;
    while (out.len() as u64) < total {
        let Some(n) = u32_at(at) else {
            return no("the compressed state is cut short");
        };
        let start = at + 4;
        let Some(chunk) = start
            .checked_add(n as usize)
            .and_then(|end| file.get(start..end))
        else {
            return no("the compressed state is cut short");
        };
        let room = total - out.len() as u64;
        let mut part = Vec::new();
        flate2::read::ZlibDecoder::new(chunk)
            .take(room + 1)
            .read_to_end(&mut part)
            .map_err(|_| Refused("the compressed state is damaged".into()))?;
        if part.is_empty() || part.len() as u64 > room {
            return no("the compressed state does not match its size");
        }
        out.extend(part);
        at = start + n as usize;
    }
    Ok(out)
}

/// The core's own data inside a `RASTATE` container (its `MEM ` block).
/// Returns the block's start and length in `raw`.
pub fn mem_block(raw: &[u8]) -> Result<(usize, usize), Refused> {
    if !raw.starts_with(b"RASTATE\x01") {
        return no("not a RetroArch state");
    }
    let mut at = 8;
    let mut found = None;
    while at + 8 <= raw.len() {
        let tag = &raw[at..at + 4];
        let n = u32::from_le_bytes(raw[at + 4..at + 8].try_into().unwrap()) as usize;
        let start = at + 8;
        if start.checked_add(n).is_none_or(|end| end > raw.len()) {
            return no("a state block runs past the end");
        }
        match tag {
            b"MEM " if found.is_none() => found = Some((start, n)),
            b"MEM " => return no("two core blocks"),
            b"END " => return found.ok_or(Refused("no core block".into())),
            _ => {}
        }
        at = start + n.next_multiple_of(8);
    }
    no("the state has no end")
}

/// The SZX chunks of the core block: `(tag, body start, body length)`, in
/// order, positions in `raw`.
fn szx_chunks(raw: &[u8]) -> Result<Vec<([u8; 4], usize, usize)>, Refused> {
    let (start, len) = mem_block(raw)?;
    let mem = &raw[start..start + len];
    if mem.len() < 8 || &mem[..4] != b"ZXST" {
        return no("the core block is not an SZX snapshot");
    }
    let mut chunks = vec![(*b"ZXST", start, 8)];
    let mut at = 8;
    while at + 8 <= mem.len() {
        let tag: [u8; 4] = mem[at..at + 4].try_into().unwrap();
        let n = u32::from_le_bytes(mem[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = at + 8;
        if body.checked_add(n).is_none_or(|end| end > mem.len()) {
            return no("an SZX chunk runs past the end");
        }
        chunks.push((tag, start + body, n));
        at = body + n;
    }
    if at != mem.len() {
        return no("the SZX snapshot ends inside a chunk header");
    }
    Ok(chunks)
}

/// Reads a whole Fuse state. Refused unless it is a 128K machine with
/// exactly one paging byte and each of the eight banks exactly once, each
/// 16 KiB (stored plain or zlib-compressed).
pub fn parse(file: &[u8]) -> Result<Snapshot, Refused> {
    let raw = unrzip(file)?;
    let chunks = szx_chunks(&raw)?;
    let machine = raw[chunks[0].1 + 6];
    if machine != SZX_128K {
        return no("the state is not of a Spectrum 128K");
    }
    let mut paging = None;
    let mut banks: [Option<Vec<u8>>; BANKS] = Default::default();
    for &(tag, body, n) in &chunks[1..] {
        let b = &raw[body..body + n];
        match &tag {
            b"SPCR" => {
                if n < 2 || paging.replace(b[1]).is_some() {
                    return no("the paging record is missing or repeated");
                }
            }
            b"RAMP" => {
                if n < 3 {
                    return no("a RAM page record is cut short");
                }
                let flags = u16::from_le_bytes([b[0], b[1]]);
                let page = usize::from(b[2]);
                let data = if flags & 1 == 1 {
                    let mut out = Vec::new();
                    flate2::read::ZlibDecoder::new(&b[3..])
                        .take(BANK_LEN as u64 + 1)
                        .read_to_end(&mut out)
                        .map_err(|_| Refused("a RAM page is damaged".into()))?;
                    out
                } else {
                    b[3..].to_vec()
                };
                if page >= BANKS || data.len() != BANK_LEN || banks[page].is_some() {
                    return no("a RAM page is unknown, the wrong size or repeated");
                }
                banks[page] = Some(data);
            }
            _ => {}
        }
    }
    let Some(paging) = paging else {
        return no("the state has no paging record");
    };
    let mut out: [Vec<u8>; BANKS] = Default::default();
    for (i, b) in banks.into_iter().enumerate() {
        out[i] = b.ok_or(Refused(format!("RAM bank {i} is missing")))?;
    }
    Ok(Snapshot {
        machine,
        paging,
        banks: out,
    })
}

/// Which physical bank each window shows, proved for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowMap {
    /// The bank at 0xC000 (the one paged when the content loaded).
    pub high: u8,
}

impl WindowMap {
    /// Identifies the windows from one paused moment: the three windows read
    /// through the memory map and a state saved at the same moment. 0x4000
    /// must be bank 5 and 0x8000 bank 2, and 0xC000 exactly one bank. A
    /// window equal to two banks (two empty banks, say) is not identified:
    /// refused, so nothing is written through it.
    pub fn identify(snap: &Snapshot, windows: [&[u8]; 3]) -> Result<Self, Refused> {
        let banks_equal = |w: &[u8]| -> Vec<u8> {
            (0..BANKS as u8)
                .filter(|&b| snap.banks[usize::from(b)] == w)
                .collect()
        };
        if banks_equal(windows[0]) != [5] || banks_equal(windows[1]) != [2] {
            return no("the 0x4000 and 0x8000 windows are not banks 5 and 2 alone");
        }
        match banks_equal(windows[2]).as_slice() {
            [b] => Ok(Self { high: *b }),
            [] => no("the 0xC000 window is not any bank of the state"),
            _ => no("the 0xC000 window matches more than one bank, so its bank is not known"),
        }
    }

    /// The machine address where `bank`'s byte `offset` can be read and
    /// written live, if the bank has a window.
    pub fn window_address(&self, at: BankAddress) -> Option<u16> {
        let base = match at.bank {
            5 => 0x4000,
            2 => 0x8000,
            b if b == self.high => 0xC000,
            _ => return None,
        };
        Some(base + at.offset)
    }

    /// The physical bank behind a machine address in a RAM window.
    pub fn bank_of(&self, address: u16) -> Option<BankAddress> {
        let bank = match address {
            0x4000..=0x7FFF => 5,
            0x8000..=0xBFFF => 2,
            0xC000..=0xFFFF => self.high,
            _ => return None,
        };
        Some(BankAddress {
            bank,
            offset: address & 0x3FFF,
        })
    }
}

/// A byte of physical RAM: bank 0-7, offset inside it (the `.pok` model,
/// [`crate::classic_poke_family`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BankAddress {
    pub bank: u8,
    pub offset: u16,
}

impl BankAddress {
    pub fn new(bank: u8, offset: u16) -> Result<Self, Refused> {
        if usize::from(bank) >= BANKS || usize::from(offset) >= BANK_LEN {
            return no("no such bank or offset");
        }
        Ok(Self { bank, offset })
    }
}

/// A state with one byte of one bank changed, for a paused
/// `LOAD_STATE`. Written back uncompressed (RetroArch reads both forms;
/// measured). The bank must be stored plain in the state, as Fuse stores
/// them; a compressed page is refused rather than re-compressed.
pub fn patch(file: &[u8], at: BankAddress, value: u8) -> Result<Vec<u8>, Refused> {
    let mut raw = unrzip(file)?;
    parse(&raw)?;
    let chunks = szx_chunks(&raw)?;
    let mut target = None;
    for &(tag, body, n) in &chunks {
        if &tag == b"RAMP" && raw[body + 2] == at.bank {
            if u16::from_le_bytes([raw[body], raw[body + 1]]) & 1 == 1 || n != 3 + BANK_LEN {
                return no("this bank is stored compressed, so it is not patched");
            }
            target = Some(body + 3 + usize::from(at.offset));
        }
    }
    let Some(i) = target else {
        return no("the bank is not in the state");
    };
    raw[i] = value;
    Ok(raw)
}

/// After a patched state was loaded and a new one saved: exactly the
/// patched byte differs, holding the new value, and the paging is the same.
/// Anything else means the load did not do only what was asked.
pub fn confirm_patch(
    before: &Snapshot,
    after: &Snapshot,
    at: BankAddress,
    value: u8,
) -> Result<(), Refused> {
    if after.paging != before.paging || after.machine != before.machine {
        return no("the machine or its paging changed");
    }
    for b in 0..BANKS {
        for (o, (x, y)) in before.banks[b].iter().zip(&after.banks[b]).enumerate() {
            let here = b == usize::from(at.bank) && o == usize::from(at.offset);
            if here && *y != value {
                return no("the patched byte does not hold the new value");
            }
            if !here && x != y {
                return no("another byte changed as well");
            }
        }
    }
    Ok(())
}

/// The ROM paged at 0x0000 is one of the two 128K ROMs (whole 16 KiB).
pub fn is_128k_rom(rom: &[u8]) -> bool {
    let hash = Sha256::digest(rom);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    rom.len() == BANK_LEN && ROM_128K.contains(&hex.as_str())
}

/// The RAM bank paged in at 0xC000 when this game file starts: the paging
/// byte a 128K snapshot carries, or bank 0 after the reset a tape starts
/// from. `None`: the file does not say.
pub fn loaded_bank(name: &std::path::Path, bytes: &[u8]) -> Option<u8> {
    let ext = name.extension()?.to_str()?.to_ascii_lowercase();
    let paging = match ext.as_str() {
        "tap" | "tzx" => 0,
        "z80" if content_fixes_128k(name, bytes) => *bytes.get(35)?,
        // 27 bytes of header, 48 KiB, PC, then the paging byte.
        "sna" if content_fixes_128k(name, bytes) => *bytes.get(49_181)?,
        _ => return None,
    };
    Some(paging & 7)
}

/// Whether the content file itself fixes a Spectrum 128K (as
/// [`super::write::content_fixes_48k`] does for the 48K): a version 2
/// `.z80` with hardware mode 3 or 4, a version 3 `.z80` with mode 4 or 5, or
/// a 128K `.sna` (131,103 or 147,487 bytes). Measured: the snapshot, not the
/// core option, chooses the machine.
pub fn content_fixes_128k(name: &std::path::Path, bytes: &[u8]) -> bool {
    let ext = name
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("z80") => {
            if bytes.len() < 35 || bytes[6] != 0 || bytes[7] != 0 {
                return false;
            }
            match u16::from_le_bytes([bytes[30], bytes[31]]) {
                23 => matches!(bytes[34], 3 | 4),
                54 | 55 => matches!(bytes[34], 4 | 5),
                _ => false,
            }
        }
        Some("sna") => matches!(bytes.len(), 131_103 | 147_487),
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests;

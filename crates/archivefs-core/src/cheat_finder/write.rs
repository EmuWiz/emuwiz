//! Phase 2 write path, W1a: the pure part (no I/O, no process, no clock).
//!
//! **Tier A, for the reviewer.** Design: ledger
//! `PHASE2-CHEAT-WORKSHOP-DESIGN-rev3.md` §4 (R1-R4) and §5, accepted by the
//! owner 2026-11-26 with O1-O4. Nothing here sends anything: W1b wires it to
//! the session. What this module guarantees:
//!
//! - **R1, one renderer.** The only command text that can write memory is
//!   made by [`render_write`] from a typed [`WriteRequest`]:
//!   `WRITE_CORE_MEMORY <addr lowercase hex>` then each byte as two hex
//!   digits, single spaces, one `\n`, nothing else. In RetroArch 1.21.0 a
//!   further hex token is written as its own byte, and trailing whitespace,
//!   `\r` or a non-hex token makes it write 0x00 on every pass until the end
//!   of the memory descriptor (command.c:1059-1064, `max_bytes`), so the
//!   renderer is the protection. A value people type is parsed by
//!   [`parse_value`] (decimal digits only) before any request exists.
//! - **R2, checks before a batch.** [`WriteGate::check`], in one place: the
//!   session is the current one and still active (not cancelling, closing or
//!   ended: owner O1, no write after cancellation); the write lock is open;
//!   the core file and the generated core-options file are unchanged (the
//!   hashing is I/O, done by the caller just before; the gate takes the
//!   result); the profile may write; the half-open range lies inside one
//!   allowlisted RAM region; the width and byte order are supported; no
//!   overlap with another active entry; a freeze tick writes only an entry
//!   that is still held; a set-once write or restore has a confirmed pause.
//! - **R0, canary bound to the profile.** [`profile_canary`] names the
//!   read-only bytes that prove the mapping; a batch is refused while a
//!   profile has none (until W1c measures them) or when the bytes recorded
//!   at session start are not exactly that span.
//! - **§5.2, freeze ticks.** One [`Batch`] holds one write. A tick for
//!   several held entries is sent as one batch per entry, in sequence, with
//!   only one batch in flight at a time (decision for W1b/W3; the 50 ms tick
//!   bound is global, so at most 4 x 20 writes per second).
//! - **R2, one atomic batch.** [`Batch`] holds, as one text for one pipe write:
//!   `GET_STATUS`, canary read, pre-read, write, read-back, `GET_STATUS`.
//!   [`Batch::verify`] accepts the replies only if every one is present, in
//!   order, for the right address and exactly as expected; anything else is a
//!   [`SeriousFailure`].
//! - **R3.** A serious failure closes the [`WriteLock`] for the rest of the
//!   session and returns an [`Evidence`] record; nothing reopens it.
//! - **R4.** Only the allowlists in [`write_allowlist`] are writable; every
//!   other address, ROM, banked or unmapped, is refused.

use archivefs_memscan::ByteOrder;

use super::retroarch_stdin::protocol::{ContentStatus, MemoryReply, Parsed, Request, Status, clip};

/// Largest batch text: RetroArch reads at most 4095 bytes of stdin per poll
/// (command.c, `CMD_BUF_SIZE - ptr - 1`), and one pipe write stays atomic.
pub const BATCH_TEXT_LIMIT: usize = 4095;
/// At most this many active (frozen or pending) entries (D2).
pub const MAX_ACTIVE_ENTRIES: usize = 4;

/// A value of a supported type. Phase 2 enables `U8` and `U16` only; the
/// width is carried by the type so wider types can be added later behind
/// their own measured profile and review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    U8(u8),
    U16 {
        value: u16,
        order: Order,
    },
    /// CALIBURN: 32-bit values (published codes, e.g. DS Action Replay
    /// `0XXXXXXX`), written as one aligned run on RetroArch work-RAM machines.
    U32 {
        value: u32,
        order: Order,
    },
}

/// Byte order of a multi-byte value: known, never `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Little,
    Big,
}

impl Order {
    /// `None` for an unknown byte order: no multi-byte write is possible.
    pub fn from_memscan(order: ByteOrder) -> Option<Self> {
        match order {
            ByteOrder::Little => Some(Self::Little),
            ByteOrder::Big => Some(Self::Big),
            ByteOrder::Unknown => None,
        }
    }
}

/// The kind of value a person is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    U8,
    U16(Order),
    U32(Order),
}

impl Value {
    pub fn width(&self) -> u32 {
        match self {
            Self::U8(_) => 1,
            Self::U16 { .. } => 2,
            Self::U32 { .. } => 4,
        }
    }

    /// The bytes in memory order.
    pub fn bytes(&self) -> Vec<u8> {
        match *self {
            Self::U8(v) => vec![v],
            Self::U16 {
                value,
                order: Order::Little,
            } => value.to_le_bytes().to_vec(),
            Self::U16 {
                value,
                order: Order::Big,
            } => value.to_be_bytes().to_vec(),
            Self::U32 {
                value,
                order: Order::Little,
            } => value.to_le_bytes().to_vec(),
            Self::U32 {
                value,
                order: Order::Big,
            } => value.to_be_bytes().to_vec(),
        }
    }

    /// The value read back from memory bytes of the same type.
    pub fn from_bytes(ty: ValueType, bytes: &[u8]) -> Option<Self> {
        match (ty, bytes) {
            (ValueType::U8, [b]) => Some(Self::U8(*b)),
            (ValueType::U16(order), [a, b]) => Some(Self::U16 {
                value: match order {
                    Order::Little => u16::from_le_bytes([*a, *b]),
                    Order::Big => u16::from_be_bytes([*a, *b]),
                },
                order,
            }),
            (ValueType::U32(order), [a, b, c, d]) => Some(Self::U32 {
                value: match order {
                    Order::Little => u32::from_le_bytes([*a, *b, *c, *d]),
                    Order::Big => u32::from_be_bytes([*a, *b, *c, *d]),
                },
                order,
            }),
            _ => None,
        }
    }
}

/// A value as people type it: decimal digits only (surrounding spaces
/// trimmed), inside the type's range. Signs, hex, separators, decimals and
/// anything else are refused.
pub fn parse_value(text: &str, ty: ValueType) -> Result<Value, String> {
    let t = text.trim();
    if t.is_empty() || t.len() > 10 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "type a whole number from 0 to {}, digits only",
            max_of(ty)
        ));
    }
    let n: u64 = t.parse().map_err(|_| "not a number".to_string())?;
    if n > u64::from(max_of(ty)) {
        return Err(format!("{n} is more than {}", max_of(ty)));
    }
    Ok(match ty {
        ValueType::U8 => Value::U8(n as u8),
        ValueType::U16(order) => Value::U16 {
            value: n as u16,
            order,
        },
        ValueType::U32(order) => Value::U32 {
            value: n as u32,
            order,
        },
    })
}

fn max_of(ty: ValueType) -> u32 {
    match ty {
        ValueType::U8 => u8::MAX.into(),
        ValueType::U16(_) => u16::MAX.into(),
        ValueType::U32(_) => u32::MAX,
    }
}

/// A half-open address range `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    /// Exclusive; `u64` so a range may end at 2^32.
    pub end: u64,
}

impl Span {
    pub fn of(address: u32, width: u32) -> Self {
        Self {
            start: address,
            end: u64::from(address) + u64::from(width),
        }
    }

    pub fn len(&self) -> u64 {
        self.end.saturating_sub(u64::from(self.start))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, inner: &Span) -> bool {
        inner.start >= self.start && inner.end <= self.end && !inner.is_empty()
    }

    pub fn overlaps(&self, other: &Span) -> bool {
        u64::from(self.start) < other.end && u64::from(other.start) < self.end
    }
}

/// Writable RAM for a profile (R4), an EmuWiz allowlist, not RetroArch's
/// CONST flag. Empty: the profile cannot write. Phase 2 W1 enables the
/// Spectrum 48K (Fuse) RAM. W7 (owner 2026-11-28) enables the Game Boy
/// (gambatte) fixed WRAM bank 0, 0xC000-0xCFFF; CALIBURN (owner 2026-12-03)
/// adds bank 1, 0xD000-0xDFFF, which is fixed on the original Game Boy: only
/// original Game Boy games are bound (Color games are refused), gambatte is
/// pinned to Game Boy hardware, and the session writes it only where the
/// map is the measured one ([`game_boy_wram1_mapped`]). Cartridge RAM, echo
/// RAM and high RAM stay refused (measured W7: 0xA000 with no cartridge RAM,
/// 0xE000, 0xFE00 and 0xFF80 are not readable at all).
///
/// A write must lie inside ONE region. Fuse 48K: measured in W1c (ledger
/// W1C-MEASUREMENTS-20261127.md) as one memory descriptor per 16 KiB page
/// (0x0000 ROM, 0x4000, 0x8000, 0xC000 RAM; nothing from 0x10000). RetroArch
/// stops a write at a descriptor's end (measured: a 2-byte write at 0x7FFF
/// wrote only 0x7FFF and replied with count 1), so each page is its own
/// region and a value may not cross a page edge. ROM is never allowed: the
/// write command CAN change it (measured), the core's CPU cannot.
pub fn write_allowlist(profile_id: &str) -> &'static [Span] {
    const FUSE_48K: [Span; 3] = [
        Span {
            start: 0x4000,
            end: 0x8000,
        },
        Span {
            start: 0x8000,
            end: 0xC000,
        },
        Span {
            start: 0xC000,
            end: 0x1_0000,
        },
    ];
    const GAMBATTE_WRAM: [Span; 2] = [
        Span {
            start: 0xC000,
            end: 0xD000,
        },
        GAME_BOY_WRAM1,
    ];
    // Standalone PCSX2 (PINE): the game's part of main memory. The first
    // megabyte is the console's kernel, which no game value lives in.
    const PS2_GAME: [Span; 1] = [Span {
        start: 0x0010_0000,
        end: 0x0200_0000,
    }];
    // xemu (PHOENIX, agreed with CALIBURN 2026-12-04): the Xbox's 64 MiB by
    // physical address, without the kernel's first megabyte and the top
    // megabyte, where the graphics chip keeps its own memory.
    const XBOX_GAME: [Span; 1] = [Span {
        start: 0x0010_0000,
        end: 0x03F0_0000,
    }];
    // RPCS3 (CALIBURN 2026-12-21): the program's range and the game's heap;
    // the stacks and everything else stay out. The program's range includes
    // its code, which RPCS3 refuses to write (measured: E03, nothing changes),
    // so the refusal, not this list, protects it.
    const PS3_GAME: [Span; 2] = [
        Span {
            start: 0x0001_0000,
            end: 0x1000_0000,
        },
        Span {
            start: 0x3000_0000,
            end: 0x4000_0000,
        },
    ];
    match profile_id {
        "playstation-2-pcsx2" => &PS2_GAME,
        "playstation-3-rpcs3" => &PS3_GAME,
        "xbox-xemu" => &XBOX_GAME,
        // 128K: the same three pages. Each is ONE physical bank for the whole
        // session (5, 2 and the bank paged in when the game file loaded), not
        // whatever the game has paged now (measured: [`super::banked`]).
        "spectrum-48k-fuse" | SPECTRUM_128K => &FUSE_48K,
        "game-boy-gambatte" => &GAMBATTE_WRAM,
        #[cfg(test)]
        TEST_PROFILE => &FUSE_48K,
        // Stage A: the part of the work RAM that calibration proved.
        id => super::core_ram::binding(id).map_or(&[], |b| &b.writable),
    }
}

/// A profile that exists only in test builds, with a test canary, so the
/// whole write path can be tested before any real profile is measured.
#[cfg(test)]
pub(crate) const TEST_PROFILE: &str = "test-only-writable";

/// Write is measured [M] and enabled for this profile (R2.2). Only the
/// Spectrum 48K on Fuse in W1; Game Boy (original, not Color) on gambatte
/// in W7 (owner 2026-11-28, measured: see [`profile_content_header`]).
/// W4 (§7): scratch savestates are offered per core only after a measured
/// round trip with the verification bytes serialized by the core. Measured
/// for Fuse 48K (RetroArch 1.21.0, 2026-11-27); nothing else yet: Game Boy
/// scratch states stay off (owner 2026-11-28).
pub fn profile_may_savestate(profile_id: &str) -> bool {
    #[cfg(test)]
    if profile_id == TEST_PROFILE {
        return true;
    }
    profile_id == "spectrum-48k-fuse"
}

/// The widest value a profile may write, in bytes. Game Boy: single bytes
/// only (owner 2026-11-28; its byte order is not measured).
pub const MEASURED_N64_WIDTH: u32 = 2;
pub const MEASURED_NDS_WIDTH: u32 = 4;

pub fn profile_max_width(profile_id: &str) -> u32 {
    match profile_id {
        "game-boy-gambatte" => 1,
        // CALIBURN: a wider value is one aligned run per command, allowed
        // only where it was shown through this gate on a real game (review
        // 2026-12-02): the N64, 16-bit (Super Mario 64 coins, demo
        // n64-published-code). Every other RetroArch work-RAM row changes
        // one byte, as measured in Stage A.
        "nintendo-64-parallel-n64" => MEASURED_N64_WIDTH,
        // Owner-approved DS extension (2026-12-02): 16- and 32-bit Action
        // Replay writes, shown through this gate in New Super Mario Bros.
        // (demo nds-wide-code). melonDS only; the other DS cores stay at a
        // byte until shown.
        "nintendo-ds-melonds" => MEASURED_NDS_WIDTH,
        // Standalone PCSX2: a value's bytes are written and read back in
        // one PINE message (measured 2026-12-04), up to 32 bits.
        "playstation-2-pcsx2" => 4,
        // xemu: written and read back over its GDB stub (measured
        // 2026-12-04), up to 32 bits.
        "xbox-xemu" => 4,
        // RPCS3: written and read back over its GDB server, up to 32 bits.
        "playstation-3-rpcs3" => 4,
        id if super::core_ram::binding(id).is_some() => 1,
        _ => 2,
    }
}

pub fn profile_may_write(profile_id: &str) -> bool {
    #[cfg(test)]
    if profile_id == TEST_PROFILE {
        return true;
    }
    matches!(
        profile_id,
        "spectrum-48k-fuse"
            | SPECTRUM_128K
            | "game-boy-gambatte"
            | "playstation-2-pcsx2"
            | "xbox-xemu"
            | "playstation-3-rpcs3"
    ) || super::core_ram::binding(profile_id).is_some()
}

/// Read-only bytes whose values prove the memory mapping (R0). Recorded at
/// session start from the profile's [`profile_canary`] span; every batch
/// reads them again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canary {
    pub address: u32,
    pub bytes: Vec<u8>,
}

/// The span a profile's canary must be read from, and the bytes it must
/// hold (they prove the machine). `None`: not measured, so no batch can be
/// built: every profile but `spectrum-48k-fuse` (owner 2026-11-27: no
/// extrapolation to other machines).
///
/// Fuse 48K (W1c, ledger W1C-MEASUREMENTS-20261127.md): 16 bytes at 0x3868,
/// `01 05 02 A1 38 C9` then ten `FF`, in the genuine 48K ROM (CRC32
/// ddee531f, read live in four sessions, identical each time). Of the six
/// other 16 KiB ROM images built into this core (128K ROM 0 and its 48 BASIC
/// ROM 1, the +2 and +3 ROMs and two other 48K variants) none has these
/// bytes there: the span crosses the end of the 48K ROM's code at 0x386E,
/// where every other image has code. The live sessions also showed that the
/// content, not the core option, chose the machine (a 48K snapshot ran a 48K
/// machine with the option set to 128K or 16K), so this check, not the
/// options hash, proves the ROM. It does NOT tell a 16K machine (same ROM)
/// apart, and neither does the read-back: on a real 16K machine (a tape
/// with the 16K option) RetroArch wrote 0x8000 and read it back as written,
/// although that RAM does not exist for the CPU. [`profile_ram_fact`] does
/// (owner 2026-11-27: not the ROM signature alone). No 128K content was
/// available, so no 128K machine was tested live.
pub const FUSE_48K_CANARY: [u8; 16] = [
    0x01, 0x05, 0x02, 0xA1, 0x38, 0xC9, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// A RAM fact the machine sets itself, checked when writing starts
/// ([`crate::cheat_finder::retroarch_stdin::session::FinderSession::write_binding`]):
/// the address and the bytes it must hold. `None`: no writes.
///
/// Fuse 48K: the system variable P-RAMT (0x5CB4, little-endian), which the
/// ROM's RAM test sets at power-on to the last byte of physical RAM:
/// measured 0xFFFF on a 48K machine (two games) and 0x7FFF on a 16K one.
/// A game that overwrites it with 0xFFFF on a 16K machine would pass: low
/// likelihood (the ROM and BASIC rely on it), recorded as a known limit.
/// A tape's game that has overwritten it before binding gets no writes
/// (safe); a file that fixes the 48K machine needs no such proof.
/// Before each one-off write the fact is read again; once the game has used
/// that memory for itself (Jet Set Willy does, live W2), it may differ only
/// when the content fixed the machine at binding ([`content_fixes_48k`]):
/// the per-write status check (game name and CRC, unchanged) then proves
/// the machine. For a tape the fact must still hold at every write.
pub fn profile_ram_fact(profile_id: &str) -> Option<(u32, &'static [u8])> {
    match profile_id {
        "spectrum-48k-fuse" => Some((0x5CB4, &[0xFF, 0xFF])),
        #[cfg(test)]
        TEST_PROFILE => Some((0x5CB4, &[0xFF, 0xFF])),
        _ => None,
    }
}

/// Whether the content file itself fixes a 48K Spectrum (read from the
/// session's own copy, once, at binding). Measured (W1c): for a snapshot the
/// content, not the core option, chooses the machine. A version 1 `.z80`
/// (program counter in the header not 0) is always 48K; a version 2 or 3
/// `.z80` is 48K only for hardware mode 0 or 1 (48K, 48K + Interface 1); a
/// `.sna` of exactly 49,179 bytes is a 48K snapshot. Anything else (a tape,
/// another mode, a short or unreadable file) is `false`: the machine then
/// comes from the core option and the RAM fact is checked before every
/// write.
pub fn content_fixes_48k(name: &std::path::Path, bytes: &[u8]) -> bool {
    let ext = name
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("z80") if bytes.len() >= 30 => {
            if bytes[6] != 0 || bytes[7] != 0 {
                return true;
            }
            if bytes.len() < 35 {
                return false;
            }
            let extra = u16::from_le_bytes([bytes[30], bytes[31]]);
            matches!(extra, 23 | 54 | 55) && matches!(bytes[34], 0 | 1)
        }
        Some("sna") => bytes.len() == 49_179,
        _ => false,
    }
}

/// W7 (owner 2026-11-28): the cartridge header span whose live bytes must
/// equal the session's own game copy, at binding and before every write.
/// It supplements, never replaces, the game identity (GET_STATUS system,
/// name and CRC) and the logo check. Game Boy: 0x0134-0x014F (title,
/// Color flag, cartridge type, sizes, header checksum).
pub fn profile_content_header(profile_id: &str) -> Option<Span> {
    match profile_id {
        "game-boy-gambatte" => Some(Span {
            start: 0x0134,
            end: 0x0150,
        }),
        _ => None,
    }
}

/// Game Boy work RAM bank 1: fixed on the original Game Boy, switchable on
/// the Game Boy Color.
pub const GAME_BOY_WRAM1: Span = Span {
    start: 0xD000,
    end: 0xE000,
};

/// True when discovery found the Game Boy's work RAM as gambatte publishes
/// it in Game Boy mode (measured, Gambatte v0.5.0): bank 0 at 0xC000 and
/// bank 1 at 0xD000, each its own 4 KiB descriptor. Any other map is
/// uncertain, and bank 1 is then not written.
pub fn game_boy_wram1_mapped(segments: &[(u64, u64)]) -> bool {
    segments.contains(&(0xC000, 0x1000)) && segments.contains(&(0xD000, 0x1000))
}

/// Why a write touching Game Boy work RAM bank 1 is refused in this session,
/// if it is: only with the measured map ([`game_boy_wram1_mapped`]).
pub fn game_boy_wram1_refusal(profile_id: &str, mapped: bool, span: &Span) -> Option<&'static str> {
    (profile_id == "game-boy-gambatte" && !mapped && span.overlaps(&GAME_BOY_WRAM1)).then_some(
        "0xD000-0xDFFF is written only when this game's memory map is the measured one, \
         and it is not here, so nothing is changed",
    )
}

/// W7: a Game Boy game for the original Game Boy only, with a whole header
/// and the Nintendo logo. The Color flag is the top bit of 0x143 (0x80 and
/// 0xC0 are Color games); below it the byte is 0x00 or the last character of
/// a 16-character title, which is an original Game Boy game. Colour games are refused for writes: the finder pins
/// gambatte to Game Boy hardware ([`crate::cheat_finder::retroarch_stdin::session::GambatteHwmode`]),
/// and the measured contrast (a copy with the flag set ran Color hardware
/// under Auto, original hardware under the pin) proves the pin, but only
/// original Game Boy games are enabled.
pub fn content_is_original_game_boy(bytes: &[u8]) -> bool {
    bytes.len() >= 0x150
        && bytes[0x104..0x134] == crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO
        && bytes[0x143] & 0x80 == 0
}

/// A whole Game Boy header with the logo and the Color flag (top bit of
/// 0x143) set. Never true for a file that is not a Game Boy cartridge.
pub fn content_is_game_boy_color(bytes: &[u8]) -> bool {
    bytes.len() >= 0x150
        && bytes[0x104..0x134] == crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO
        && bytes[0x143] & 0x80 != 0
}

/// The machine fact checked before every write, kept in the session's
/// binding (never supplied by a caller): Spectrum 48K the RAM fact
/// ([`profile_ram_fact`]), which may differ later only when the content
/// fixed the machine ([`content_fixes_48k`]); Game Boy the cartridge header
/// of the session's own copy ([`profile_content_header`]), which must
/// always match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineFact {
    pub address: u32,
    pub bytes: Vec<u8>,
    /// The value may differ once bound (kept as evidence only).
    pub may_differ: bool,
    /// For people: what this fact checks.
    pub what: &'static str,
}

impl MachineFact {
    /// Whether what the machine holds now is accepted: the fact itself, or
    /// anything when the game file already fixes the machine (a 48K snapshot
    /// whose game used that memory before it was saved: Manic Miner, live
    /// 2026-12-13).
    pub fn holds(&self, now: &[u8]) -> bool {
        now == self.bytes || (self.may_differ && now.len() == self.bytes.len())
    }
}

/// The system name RetroArch's GET_STATUS must report for the profile.
pub fn profile_system(profile_id: &str) -> Option<&'static str> {
    match profile_id {
        "spectrum-48k-fuse" | SPECTRUM_128K => Some("zx_spectrum"),
        "game-boy-gambatte" => Some("game_boy"),
        #[cfg(test)]
        TEST_PROFILE => Some("zx_spectrum"),
        id => super::core_ram::binding(id).map(|b| b.system),
    }
}

pub fn profile_canary(profile_id: &str) -> Option<(Span, &'static [u8])> {
    #[cfg(test)]
    if profile_id == TEST_PROFILE {
        return Some((Span { start: 0, end: 4 }, &[0xf3, 0xaf, 0x11, 0xff]));
    }
    match profile_id {
        "spectrum-48k-fuse" => Some((
            Span {
                start: 0x3868,
                end: 0x3878,
            },
            &FUSE_48K_CANARY,
        )),
        // W7: the whole Nintendo logo in the cartridge header, read live at
        // binding and in every batch (measured 2026-11-28 on gambatte,
        // three hardware modes: identical to the game file).
        "game-boy-gambatte" => Some((
            Span {
                start: 0x0104,
                end: 0x0134,
            },
            &crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO,
        )),
        _ => None,
    }
}

/// The ZX Spectrum 128K on Fuse.
pub const SPECTRUM_128K: &str = "spectrum-128k-fuse";

/// One of the 128K's two ROMs, as the bytes read again before every write.
#[derive(Debug, PartialEq, Eq)]
pub struct Rom128 {
    /// SHA-256 of the whole 16 KiB ROM ([`super::banked::ROM_128K`]).
    pub sha256: &'static str,
    /// The 16 bytes at [`ROM_128K_CANARY`] (the canary).
    pub canary: [u8; 16],
    /// The 16 bytes at 0x0000 (the machine fact).
    pub start: [u8; 16],
}

/// Where a 128K session's canary is read.
pub const ROM_128K_CANARY: Span = Span {
    start: 0x3868,
    end: 0x3878,
};

/// The 128K's ROM 0 and ROM 1. Measured 2026-12-13 on four games: the page at
/// 0x0000 is the ROM that was paged in when the game file loaded and stays
/// that one while the game pages the other, so one ROM serves a whole
/// session. These 32 bytes do NOT tell 128K ROM 1 from the +2's (identical
/// there): the whole ROM is hashed once when writing is bound
/// ([`rom_128k`]), and these then show that nothing moved.
pub const FUSE_128K_ROMS: [Rom128; 2] = [
    Rom128 {
        sha256: super::banked::ROM_128K[0],
        canary: [
            0xFC, 0x21, 0xEC, 0x37, 0xCD, 0x33, 0x37, 0x01, 0x00, 0x15, 0xCD, 0x2B, 0x37, 0xD1,
            0xCD, 0x7D,
        ],
        start: [
            0xF3, 0x01, 0x2B, 0x69, 0x0B, 0x78, 0xB1, 0x20, 0xFB, 0xC3, 0xC7, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ],
    },
    Rom128 {
        sha256: super::banked::ROM_128K[1],
        canary: [
            0x01, 0x05, 0x02, 0xA1, 0x38, 0xC9, 0xDD, 0xE5, 0xFD, 0xCB, 0x01, 0x66, 0x28, 0x03,
            0xCD, 0x42,
        ],
        start: [
            0xF3, 0xAF, 0x11, 0xFF, 0xFF, 0xC3, 0xCB, 0x11, 0x2A, 0x5D, 0x5C, 0x22, 0x5F, 0x5C,
            0x18, 0x43,
        ],
    },
];

/// The ROM a 128K session is bound to, from the whole ROM read live and the
/// session's own game copy. A snapshot must itself fix a 128K machine. A
/// tape starts the machine the core option names, and only a 128K that has
/// just been reset shows ROM 0. Anything else (+2, +3, 48K, another clone's
/// snapshot) is refused.
pub fn rom_128k(
    rom: &[u8],
    name: &std::path::Path,
    content: &[u8],
) -> Result<&'static Rom128, &'static str> {
    use sha2::{Digest, Sha256};
    let hash: String = Sha256::digest(rom)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let found = FUSE_128K_ROMS
        .iter()
        .position(|r| r.sha256 == hash)
        .ok_or("this is not a Spectrum 128K (its ROM is another machine's)")?;
    let tape = name
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tap") || e.eq_ignore_ascii_case("tzx"));
    if !super::banked::content_fixes_128k(name, content) && !(tape && found == 0) {
        return Err("this game file does not start a Spectrum 128K");
    }
    Ok(&FUSE_128K_ROMS[found])
}

/// Whether `canary` is exactly one the profile was measured with.
fn canary_is_profiles(profile_id: &str, canary: &Canary) -> Option<bool> {
    let at = Span::of(canary.address, canary.bytes.len() as u32);
    if profile_id == SPECTRUM_128K {
        return Some(
            at == ROM_128K_CANARY && FUSE_128K_ROMS.iter().any(|r| r.canary[..] == canary.bytes),
        );
    }
    profile_canary(profile_id).map(|(span, bytes)| at == span && canary.bytes == bytes)
}

/// Whether `fact` is the profile's own kind of machine fact, for a session
/// bound to `canary`.
pub(crate) fn fact_is_profiles(profile_id: &str, canary: &Canary, fact: &MachineFact) -> bool {
    if fact.bytes.is_empty() {
        return false;
    }
    if profile_id == SPECTRUM_128K {
        // Both reads must be of the SAME ROM, and neither may ever differ.
        return fact.address == 0
            && !fact.may_differ
            && FUSE_128K_ROMS
                .iter()
                .any(|r| r.canary[..] == canary.bytes && r.start[..] == fact.bytes);
    }
    match profile_content_header(profile_id) {
        Some(span) => {
            span.start == fact.address
                && u64::from(span.start) + fact.bytes.len() as u64 == span.end
                && !fact.may_differ
        }
        None => profile_ram_fact(profile_id)
            .is_some_and(|(at, bytes)| at == fact.address && bytes == fact.bytes.as_slice()),
    }
}

/// The identity a batch's two `GET_STATUS` replies must show (R2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    /// The finder's own session id (never sent; ties evidence to a session).
    pub session: String,
    /// The core's `system_id` as GET_STATUS reported it at session start.
    pub system: String,
    pub basename: String,
    /// Never 0: a zero CRC is an identity failure.
    pub crc32: u32,
}

/// The only way to ask for a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRequest {
    pub session: String,
    pub address: u32,
    pub value: Value,
    pub kind: WriteKind,
}

/// §5.1: a set-once write (and a restore) needs a confirmed pause; a freeze
/// tick may run while the game plays, best effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    SetOnce,
    Restore,
    FreezeTick,
}

impl WriteKind {
    fn needs_pause(self) -> bool {
        matches!(self, Self::SetOnce | Self::Restore)
    }
}

/// R1: the write command text, exactly.
pub fn render_write(address: u32, bytes: &[u8]) -> String {
    let mut line = format!("WRITE_CORE_MEMORY {address:x}");
    for b in bytes {
        line.push_str(&format!(" {b:02x}"));
    }
    line.push('\n');
    line
}

/// RetroArch's reply to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteReply {
    /// `WRITE_CORE_MEMORY <addr %x> <count %u>`.
    Written { address: u32, count: u32 },
    /// `WRITE_CORE_MEMORY <addr %x> -1 <message>`.
    Refused { address: u32, message: String },
}

const WRITE_PREFIX: &str = "WRITE_CORE_MEMORY ";

/// `%x` as RetroArch prints it: lowercase, no prefix, no leading zeros.
fn printf_hex(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 8
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

/// `%u`: decimal digits, no leading zeros.
fn printf_unsigned(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 10
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().ok()).flatten()
}

/// Parses one stdout line (newline already removed) as a write reply.
pub fn parse_write(line: &str) -> Parsed<WriteReply> {
    let Some(rest) = line.strip_prefix(WRITE_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let malformed = |why: &str| Parsed::Malformed(format!("{why}: {}", clip(line)));
    let Some((addr, tail)) = rest.split_once(' ') else {
        return malformed("no byte count");
    };
    let Some(address) = printf_hex(addr) else {
        return malformed("address is not in RetroArch's format");
    };
    if let Some(message) = tail.strip_prefix("-1 ") {
        if message.is_empty() || message.trim() != message {
            return malformed("refusal without a message");
        }
        return Parsed::Reply(WriteReply::Refused {
            address,
            message: message.to_string(),
        });
    }
    match printf_unsigned(tail) {
        Some(count) => Parsed::Reply(WriteReply::Written { address, count }),
        None => malformed("byte count is not in RetroArch's format"),
    }
}

/// An active (frozen or pending) entry's range, for the overlap rule (R2.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveEntry {
    pub span: Span,
}

/// The session's write lock (R3). Open until a serious failure; never
/// reopened in the same session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteLock {
    Open,
    Closed { reason: String },
}

impl WriteLock {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open)
    }

    /// Closes for good; a second close keeps the first reason.
    pub fn close(&mut self, reason: &str) {
        if self.is_open() {
            *self = Self::Closed {
                reason: reason.to_string(),
            };
        }
    }
}

/// Where the session is in its life (R2.1, R5, owner O1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Running; writes may be asked for.
    Active,
    /// Freezes are being cancelled (Unfreeze all, Stop, Back, a savestate):
    /// nothing new is written.
    Cancelling,
    /// R5 step 3: Stop is putting back original values (restores only,
    /// after any held values were confirmed released).
    Restoring,
    /// Stop or Back is closing the session.
    Closing,
    Ended,
}

/// R0/R2.2: the session's recorded core identity, checked by the gate
/// itself (review S4 of W1b), so a session without one cannot write. The
/// I/O lives in the implementation
/// ([`crate::cheat_finder::retroarch_stdin::session::CoreIdentity`]); this
/// module stays pure.
pub trait CoreCheck {
    /// Cheap check for every batch: the core file is the one stamped at
    /// session start (device, inode, size, times).
    fn core_unchanged(&self) -> bool;
    /// Full re-hash: the core file's SHA-256 is the one recorded. Used for
    /// set-once writes and restores (paused, rare), not freeze ticks.
    fn core_hash_unchanged(&self) -> bool;
    /// The generated core-options file hashes as recorded.
    fn options_unchanged(&self) -> bool;
}

/// What a write gate knows about the session (R2 items 1-6).
pub struct WriteGate<'a> {
    pub session: &'a str,
    pub state: SessionState,
    pub profile_id: &'a str,
    /// The core identity recorded at session start; `None` (not recorded)
    /// refuses every write.
    pub core: Option<&'a dyn CoreCheck>,
    /// The profile's measured byte order, if known.
    pub byte_order: Option<Order>,
    pub lock: &'a WriteLock,
    /// Every held (frozen) or pending entry, the one being ticked included.
    pub active: &'a [ActiveEntry],
    /// The last exchange confirmed the game paused.
    pub pause_confirmed: bool,
}

/// Why a request was refused before any command existed. Not a serious
/// failure: nothing was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

/// Proof that [`WriteGate::check`] passed for one request (review S3 of
/// W1b): [`Batch::build`] needs it, and consumes it. Not `Clone`; made only
/// by the gate (and a test-only constructor).
#[derive(Debug, PartialEq, Eq)]
pub struct GateOk {
    request: WriteRequest,
    span: Span,
    /// The profile the gate checked; the batch is built for exactly this
    /// one (FOLLOWUPS 83b).
    profile_id: String,
}

impl GateOk {
    pub fn span(&self) -> Span {
        self.span
    }

    pub fn request(&self) -> &WriteRequest {
        &self.request
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    #[cfg(test)]
    pub(crate) fn for_test(request: WriteRequest, profile_id: &str) -> Self {
        let span = Span::of(request.address, request.value.width());
        Self {
            request,
            span,
            profile_id: profile_id.to_string(),
        }
    }
}

impl WriteGate<'_> {
    /// R2 items 1-6. `Ok` carries the proof a batch is built from.
    pub fn check(&self, req: &WriteRequest) -> Result<GateOk, Refusal> {
        let refuse = |why: &str| Err(Refusal(why.to_string()));
        if req.session != self.session {
            return refuse("this request belongs to another session");
        }
        match self.state {
            SessionState::Active => {}
            SessionState::Cancelling => return refuse("held values are being released"),
            // R5 step 3: Stop puts back the originals; nothing else is written.
            SessionState::Restoring if req.kind != WriteKind::Restore => {
                return refuse("the session is putting back original values");
            }
            SessionState::Restoring => {}
            SessionState::Closing | SessionState::Ended => {
                return refuse("this session is closing");
            }
        }
        if let WriteLock::Closed { reason } = self.lock {
            return Err(Refusal(format!(
                "writes are off for this session: {reason}"
            )));
        }
        let Some(core) = self.core else {
            return refuse("this session's core was not recorded, so nothing is written");
        };
        let core_same = if req.kind == WriteKind::FreezeTick {
            core.core_unchanged()
        } else {
            core.core_unchanged() && core.core_hash_unchanged()
        };
        if !core_same {
            return refuse("the core changed since the session started");
        }
        if !core.options_unchanged() {
            return refuse("the core settings changed since the session started");
        }
        if !profile_may_write(self.profile_id) {
            return refuse("writing is not available for this machine and core yet");
        }
        if req.value.width() > profile_max_width(self.profile_id) {
            return refuse(if profile_max_width(self.profile_id) == 1 {
                "this machine changes single bytes only"
            } else {
                "a value this wide cannot be changed on this machine"
            });
        }
        if let Value::U16 { order, .. } | Value::U32 { order, .. } = req.value
            && self.byte_order != Some(order)
        {
            return refuse("this machine's byte order is not the one the value uses");
        }
        let span = Span::of(req.address, req.value.width());
        if !write_allowlist(self.profile_id)
            .iter()
            .any(|r| r.contains(&span))
        {
            return refuse("this address is not in the machine's writable memory");
        }
        // A freeze tick writes exactly one held entry (so a released entry
        // can never be written again) and overlaps no other; any other write
        // overlaps no held entry at all.
        let (own, others): (Vec<&ActiveEntry>, Vec<&ActiveEntry>) = self
            .active
            .iter()
            .partition(|e| req.kind == WriteKind::FreezeTick && e.span == span);
        if req.kind == WriteKind::FreezeTick && own.len() != 1 {
            return refuse("this value is not being held");
        }
        if others.iter().any(|e| e.span.overlaps(&span)) {
            return refuse("this overlaps another value that is being changed");
        }
        if self.active.len() > MAX_ACTIVE_ENTRIES {
            return refuse("at most 4 values can be held at once");
        }
        if req.kind.needs_pause() && !self.pause_confirmed {
            return refuse("pause the game first");
        }
        Ok(GateOk {
            request: req.clone(),
            span,
            profile_id: self.profile_id.to_string(),
        })
    }
}

/// One atomic batch (R2): the exact text and what each reply must be.
/// Not `Clone`: [`crate::cheat_finder::retroarch_stdin::link::Link::exchange_batch`]
/// consumes it, so one built batch is sent at most once (review S3); what
/// comes back is a [`SentBatch`], which can be verified but not sent.
#[derive(Debug, PartialEq, Eq)]
pub struct Batch {
    // Private: a batch exists only through [`Batch::build`], so the link,
    // which sends only a `Batch`, can send no write text the gate and the
    // renderer did not make.
    request: WriteRequest,
    profile_id: String,
    identity: SessionIdentity,
    canary: Canary,
    /// The whole batch, sent as one pipe write.
    text: String,
}

/// A batch the link has sent. Verifies its replies and gives evidence.
#[derive(Debug, PartialEq, Eq)]
pub struct SentBatch(Batch);

impl SentBatch {
    pub fn verify(&self, replies: &BatchReplies) -> Result<BatchOk, SeriousFailure> {
        self.0.verify(replies)
    }

    pub fn evidence(&self, replies: &str, failure: &SeriousFailure) -> Evidence {
        self.0.evidence(replies, failure)
    }

    pub fn batch(&self) -> &Batch {
        &self.0
    }
}

/// The six replies of a batch, in order, as the link parsed them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplies {
    pub status_before: Status,
    pub canary: MemoryReply,
    pub pre_read: MemoryReply,
    pub write: WriteReply,
    pub read_back: MemoryReply,
    pub status_after: Status,
}

/// A batch whose replies all passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchOk {
    /// The target's bytes just before the write (the original, §6).
    pub before: Vec<u8>,
    pub paused: bool,
}

/// Whether a new entry may be held (frozen): at most
/// [`MAX_ACTIVE_ENTRIES`], none overlapping (R2.5, D2).
pub fn may_hold(active: &[ActiveEntry], span: Span) -> Result<(), Refusal> {
    if active.len() >= MAX_ACTIVE_ENTRIES {
        return Err(Refusal("at most 4 values can be held at once".into()));
    }
    if active.iter().any(|e| e.span.overlaps(&span)) {
        return Err(Refusal(
            "this overlaps another value that is being changed".into(),
        ));
    }
    Ok(())
}

/// R3: everything kept about a serious failure. The caller adds the time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub session: String,
    pub identity: SessionIdentity,
    pub profile_id: String,
    pub request: WriteRequest,
    pub command_text: String,
    pub replies: String,
    pub canary: Canary,
    pub reason: String,
}

impl Evidence {
    /// The kept text ([`crate::cheat_finder::kept_log::keep_evidence`]).
    /// `at` is the caller's time stamp. Plain lines, one field each; the
    /// command text and replies are shown exactly, one line per line.
    pub fn render(&self, at: &str) -> String {
        // Text from RetroArch (replies, names) may hold `\r` or terminal
        // escapes: shown escaped, so the file reads as what was received.
        let plain = |text: &str| -> String {
            text.chars()
                .map(|c| {
                    if c.is_control() {
                        c.escape_default().to_string()
                    } else {
                        c.to_string()
                    }
                })
                .collect()
        };
        let indent =
            |text: &str| -> String { text.lines().map(|l| format!("  {}\n", plain(l))).collect() };
        format!(
            "EmuWiz Cheat Workshop: a write was stopped (serious failure)\n\
             time: {at}\nsession: {}\nprofile: {}\n\
             game: system {}, basename {}, crc32 {:08x}\n\
             request: {:?} at {:#x}, value {:?}\n\
             machine check: {:#x} {:02x?}\nreason: {}\n\
             The write lock is closed for the rest of this session.\n\
             command text:\n{}replies:\n{}",
            plain(&self.session),
            plain(&self.profile_id),
            plain(&self.identity.system),
            plain(&self.identity.basename),
            self.identity.crc32,
            self.request.kind,
            self.request.address,
            self.request.value,
            self.canary.address,
            self.canary.bytes,
            plain(&self.reason),
            indent(&self.command_text),
            indent(&self.replies),
        )
    }
}

/// A serious failure: the write lock must close (R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriousFailure {
    pub reason: String,
}

impl Batch {
    /// Builds the batch for a request that passed [`WriteGate::check`]
    /// (its [`GateOk`], consumed). Refused while the profile's canary is not
    /// measured ([`profile_canary`]), or when `canary` is not exactly that
    /// span with those bytes.
    ///
    /// Built for the profile the gate checked (carried in `gate`), never
    /// another. Only [`crate::cheat_finder::write_op::write_once`] calls it.
    pub(crate) fn build(
        gate: GateOk,
        identity: SessionIdentity,
        canary: Canary,
    ) -> Result<Self, Refusal> {
        match canary_is_profiles(&gate.profile_id, &canary) {
            None => {
                return Err(Refusal(
                    "the machine check for this machine is not measured yet, so nothing is written"
                        .into(),
                ));
            }
            Some(false) => {
                return Err(Refusal(
                    "the machine check bytes are not this machine's".into(),
                ));
            }
            Some(true) => {}
        }
        let span = Span::of(canary.address, canary.bytes.len() as u32);
        let bytes = canary.bytes.clone();
        Self::build_with_canary(gate, identity, canary, span, &bytes)
    }

    fn build_with_canary(
        gate: GateOk,
        identity: SessionIdentity,
        canary: Canary,
        canary_span: Span,
        canary_bytes: &[u8],
    ) -> Result<Self, Refusal> {
        let GateOk {
            request,
            profile_id,
            ..
        } = gate;
        let profile_id = profile_id.as_str();
        if Span::of(canary.address, canary.bytes.len() as u32) != canary_span
            || canary.bytes != canary_bytes
        {
            return Err(Refusal(
                "the machine check bytes are not this machine's".into(),
            ));
        }
        if write_allowlist(profile_id)
            .iter()
            .any(|r| r.overlaps(&canary_span))
        {
            return Err(Refusal("the machine check lies in writable memory".into()));
        }
        if identity.crc32 == 0 {
            return Err(Refusal(
                "the game's identity (CRC) is not known, so nothing is written".into(),
            ));
        }
        if canary.bytes.is_empty() || canary.bytes.len() > 64 {
            return Err(Refusal("the machine check bytes are not set".into()));
        }
        let width = request.value.width();
        let read = |address: u32, len: u32| Request::ReadCoreMemory { address, len }.line();
        let mut text = String::new();
        text.push_str(&Request::GetStatus.line());
        text.push_str(&read(canary.address, canary.bytes.len() as u32));
        text.push_str(&read(request.address, width));
        text.push_str(&render_write(request.address, &request.value.bytes()));
        text.push_str(&read(request.address, width));
        text.push_str(&Request::GetStatus.line());
        if text.len() > BATCH_TEXT_LIMIT {
            return Err(Refusal("the batch is too long".into()));
        }
        Ok(Self {
            request,
            profile_id: profile_id.to_string(),
            identity,
            canary,
            text,
        })
    }

    /// The whole batch text, for the one pipe write.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn request(&self) -> &WriteRequest {
        &self.request
    }

    /// A batch with a given canary span and bytes, for tests outside this
    /// module (the real profiles have none until W1c).
    #[cfg(test)]
    pub(crate) fn for_test(
        request: WriteRequest,
        profile_id: &str,
        identity: SessionIdentity,
        canary: Canary,
    ) -> Result<Self, Refusal> {
        let span = Span::of(canary.address, canary.bytes.len() as u32);
        let bytes = canary.bytes.clone();
        let gate = GateOk::for_test(request, profile_id);
        Self::build_with_canary(gate, identity, canary, span, &bytes)
    }

    pub fn canary(&self) -> &Canary {
        &self.canary
    }

    /// The bound game this batch checks for.
    pub fn identity(&self) -> &SessionIdentity {
        &self.identity
    }

    /// The profile the gate approved this batch for (83b).
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Marks the batch as sent (by the link only): a [`SentBatch`] can be
    /// verified and give evidence, but never be sent again.
    pub(crate) fn into_sent(self) -> SentBatch {
        SentBatch(self)
    }

    /// R2: every reply exactly as expected, else a serious failure.
    pub fn verify(&self, replies: &BatchReplies) -> Result<BatchOk, SeriousFailure> {
        let fail = |why: String| Err(SeriousFailure { reason: why });
        let need_pause = self.request.kind.needs_pause();
        let status = |s: &Status, which: &str| -> Result<bool, String> {
            match s {
                Status::Contentless => Err(format!("{which}: RetroArch reports no game")),
                Status::Content(ContentStatus {
                    paused,
                    system,
                    basename,
                    crc32,
                }) => {
                    if *system != self.identity.system {
                        return Err(format!("{which}: another core is reporting"));
                    }
                    if *crc32 == 0 || *crc32 != self.identity.crc32 {
                        return Err(format!(
                            "{which}: game CRC {crc32:08x} is not {:08x}",
                            self.identity.crc32
                        ));
                    }
                    if *basename != self.identity.basename {
                        return Err(format!("{which}: another game is loaded"));
                    }
                    if need_pause && !paused {
                        return Err(format!("{which}: the game is not paused"));
                    }
                    Ok(*paused)
                }
            }
        };
        let paused = match status(&replies.status_before, "status before") {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        let width = self.request.value.width() as usize;
        let bytes_at = |r: &MemoryReply, address: u32, len: usize, which: &str| match r {
            MemoryReply::Bytes { address: a, bytes } if *a == address && bytes.len() == len => {
                Ok(bytes.clone())
            }
            MemoryReply::Bytes { address: a, bytes } if *a == address => {
                Err(format!("{which}: {} bytes instead of {len}", bytes.len()))
            }
            MemoryReply::Bytes { address: a, .. } | MemoryReply::Refused { address: a, .. }
                if *a != address =>
            {
                Err(format!("{which}: reply for {a:#x}, not {address:#x}"))
            }
            MemoryReply::Refused { message, .. } => Err(format!("{which}: refused: {message}")),
            MemoryReply::Bytes { .. } => Err(format!("{which}: unexpected reply")),
        };
        match bytes_at(
            &replies.canary,
            self.canary.address,
            self.canary.bytes.len(),
            "machine check",
        ) {
            Ok(b) if b == self.canary.bytes => {}
            Ok(_) => return fail("machine check: the check bytes changed".into()),
            Err(e) => return fail(e),
        }
        let before = match bytes_at(&replies.pre_read, self.request.address, width, "pre-read") {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        match &replies.write {
            WriteReply::Written { address, count }
                if *address == self.request.address && *count as usize == width => {}
            WriteReply::Written { address, count } => {
                return fail(format!(
                    "write: reply {address:#x} {count}, not {:#x} {width}",
                    self.request.address
                ));
            }
            WriteReply::Refused { address, message } => {
                return fail(format!("write {address:#x} refused: {message}"));
            }
        }
        match bytes_at(&replies.read_back, self.request.address, width, "read-back") {
            Ok(b) if b == self.request.value.bytes() => {}
            Ok(b) => {
                return fail(format!(
                    "read-back: {b:02x?}, not the written {:02x?}",
                    self.request.value.bytes()
                ));
            }
            Err(e) => return fail(e),
        }
        if let Err(e) = status(&replies.status_after, "status after") {
            return fail(e);
        }
        Ok(BatchOk { before, paused })
    }

    /// The evidence record for a serious failure.
    pub fn evidence(&self, replies: &str, failure: &SeriousFailure) -> Evidence {
        Evidence {
            session: self.identity.session.clone(),
            identity: self.identity.clone(),
            profile_id: self.profile_id.clone(),
            request: self.request.clone(),
            command_text: self.text.clone(),
            replies: replies.to_string(),
            canary: self.canary.clone(),
            reason: failure.reason.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
